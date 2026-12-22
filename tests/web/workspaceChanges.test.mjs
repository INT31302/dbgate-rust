import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import {
  detachedRedisDraftEntries,
  detachRedisListDraft,
  hasActiveInlineEditTargetInPreview,
  hasChanges,
  initialRedisValues,
  pgChanges,
  preservedRedisDraftEntries,
  redisChanges,
  redisSaveInput,
  remainingRedisDraft,
  switchInlineRedisEdit,
} from '../../src/workspaceChanges.js';
import { MESSAGES, t } from '../../src/i18n.js';

function makePgTableData(identityMode = 'primary_key') {
  return {
    schema: 'public',
    name: 'order items',
    identityMode,
    columns: [
      { name: 'id', editable: true },
      { name: 'label', editable: true },
      { name: 'upper_label', editable: false },
    ],
    rows: [
      {
        rowId: 'r1',
        identity: identityMode === 'ctid' ? { kind: 'ctid', ctid: '(0,1)' } : { kind: 'primary_key', values: ['1'] },
        cells: ['1', '첫 번째', '첫 번째'],
      },
      {
        rowId: 'r2',
        identity: identityMode === 'ctid' ? { kind: 'ctid', ctid: '(0,2)' } : { kind: 'primary_key', values: ['2'] },
        cells: ['2', null, ''],
      },
    ],
  };
}

describe('workspaceChanges.js — PostgreSQL tab dirty tracking & payload generation', () => {
  test('hasChanges distinguishes clean vs dirty PG and Redis tabs', () => {
    assert.equal(hasChanges(null), false);
    assert.equal(hasChanges(undefined), false);

    const cleanPg = {
      type: 'pg-preview',
      stagedInserts: [],
      stagedDeletes: [],
      stagedUpdates: {},
    };
    assert.equal(hasChanges(cleanPg), false);
    assert.equal(hasChanges({ ...cleanPg, stagedInserts: [{ tempId: 'ins-1', values: {} }] }), true);
    assert.equal(hasChanges({ ...cleanPg, stagedDeletes: ['r1'] }), true);
    assert.equal(
      hasChanges({ ...cleanPg, stagedUpdates: { r1: { label: { kind: 'value', value: '수정' } } } }),
      true,
    );

    assert.equal(hasChanges({ type: 'redis-key', redisDraft: null }), false);
    assert.equal(hasChanges({ type: 'redis-key', redisDraft: { stringDraft: 'new' } }), true);
  });

  test('undo/discard transitions restore clean state and highlight empty-map divergence', () => {
    const tableData = makePgTableData('primary_key');
    // Stage an update, delete, and insert, then discard all three
    const dirtyTab = {
      type: 'pg-preview',
      tableData,
      stagedInserts: [{ tempId: 'ins-1', values: { id: { kind: 'value', value: '9' } } }],
      stagedDeletes: ['r1'],
      stagedUpdates: { r2: { label: { kind: 'value', value: '변경' } } },
    };
    assert.equal(hasChanges(dirtyTab), true);
    assert.equal(pgChanges(dirtyTab).inserts.length, 1);
    assert.equal(pgChanges(dirtyTab).updates.length, 1);
    assert.equal(pgChanges(dirtyTab).deletes.length, 1);

    // Undo delete of r1 & remove staged insert & discard r2 update -> fully clean
    const discardedTab = {
      ...dirtyTab,
      stagedInserts: [],
      stagedDeletes: [],
      stagedUpdates: {},
    };
    assert.equal(hasChanges(discardedTab), false);
    assert.deepEqual(pgChanges(discardedTab), {
      schema: 'public',
      name: 'order items',
      identityMode: 'primary_key',
      inserts: [],
      updates: [],
      deletes: [],
    });

    // Baseline finding F-03: an empty per-row stagedUpdates map `{ r1: {} }` causes
    // `hasChanges()` to return `true` even though `pgChanges()` emits zero updates.
    const emptyRowMapTab = { ...discardedTab, stagedUpdates: { r1: {} } };
    assert.equal(hasChanges(emptyRowMapTab), true);
    assert.deepEqual(pgChanges(emptyRowMapTab).updates, []);
  });

  test('pgChanges generates canonical PgTableChangesInput for PK and ctid modes', () => {
    const pkTab = {
      type: 'pg-preview',
      tableData: makePgTableData('primary_key'),
      stagedInserts: [
        {
          tempId: 'ins-1',
          values: {
            id: { kind: 'value', value: '3' },
            label: { kind: 'default' },
            upper_label: { kind: 'value', value: 'IGNORED_READONLY' },
          },
        },
      ],
      stagedUpdates: {
        r1: {
          label: { kind: 'value', value: '수정됨' },
          upper_label: { kind: 'value', value: 'IGNORED_READONLY' },
        },
        // r2 is also deleted, so delete takes precedence and update must be skipped
        r2: {
          label: { kind: 'value', value: 'never_applied' },
        },
      },
      stagedDeletes: ['r2'],
    };

    const payload = pgChanges(pkTab);
    assert.equal(payload.schema, 'public');
    assert.equal(payload.name, 'order items');
    assert.equal(payload.identityMode, 'primary_key');
    assert.deepEqual(payload.inserts, [
      { values: { id: { kind: 'value', value: '3' }, label: { kind: 'default' } } },
    ]);
    assert.deepEqual(payload.updates, [
      {
        identity: { kind: 'primary_key', values: ['1'] },
        expectedCells: { label: '첫 번째' },
        changes: { label: { kind: 'value', value: '수정됨' } },
      },
    ]);
    assert.deepEqual(payload.deletes, [
      {
        identity: { kind: 'primary_key', values: ['2'] },
        expectedCells: { id: '2', label: null, upper_label: '' },
      },
    ]);

    // In ctid mode, updates MUST include all columns in expectedCells for optimistic concurrency
    const ctidTab = {
      type: 'pg-preview',
      tableData: makePgTableData('ctid'),
      stagedInserts: [],
      stagedDeletes: [],
      stagedUpdates: {
        r1: { label: { kind: 'null' } },
      },
    };
    const ctidPayload = pgChanges(ctidTab);
    assert.deepEqual(ctidPayload.updates[0].expectedCells, {
      id: '1',
      label: '첫 번째',
      upper_label: '첫 번째',
    });
  });
});

describe('workspaceChanges.js — Redis draft tracking, partial clear, and close-dialog save', () => {
  const samplePreview = {
    ttlSeconds: 300,
    stringValue: '안녕하세요',
  };

  test('initialRedisValues seeds TTL, string snapshot, and empty detachedEdits cleanly', () => {
    const init = initialRedisValues(samplePreview);
    assert.equal(init.ttlDraft, '300');
    assert.equal(init.stringDraft, '안녕하세요');
    assert.equal(init.listPushPosition, 'tail');
    assert.equal(init.editingListIndex, null);
    assert.equal(init.editingListOriginalValue, null);
    assert.equal(init.editingHashField, null);
    assert.deepEqual(init.detachedEdits, []);

    const noExpiry = initialRedisValues({ ttlSeconds: -1, stringValue: '' });
    assert.equal(noExpiry.ttlDraft, '');
    assert.equal(noExpiry.stringDraft, '');
    assert.deepEqual(noExpiry.detachedEdits, []);

    const empty = initialRedisValues(null);
    assert.equal(empty.ttlDraft, '');
    assert.equal(empty.stringDraft, '');
    assert.deepEqual(empty.detachedEdits, []);
  });

  test('redisChanges returns null when unchanged and preserves intentional empty-string edits and detachedEdits', () => {
    const base = initialRedisValues(samplePreview);
    assert.equal(redisChanges(base, samplePreview), null);

    // Clearing stringValue to '' MUST be retained as a real dirty change
    assert.deepEqual(redisChanges({ ...base, stringDraft: '' }, samplePreview), {
      stringDraft: '',
    });

    // Clearing active inline edit values to '' MUST be retained (even though base.* is '')
    assert.deepEqual(
      redisChanges({ ...base, editingListIndex: 0, listEditValue: '' }, samplePreview),
      { editingListIndex: 0, listEditValue: '' },
    );
    assert.deepEqual(
      redisChanges(
        { ...base, editingListIndex: 0, editingListOriginalValue: '', listEditValue: 'filled' },
        samplePreview,
      ),
      { editingListIndex: 0, editingListOriginalValue: '', listEditValue: 'filled' },
    );
    assert.deepEqual(
      redisChanges(
        { ...base, editingListIndex: 1, editingListOriginalValue: 'orig-B', listEditValue: '' },
        samplePreview,
      ),
      { editingListIndex: 1, editingListOriginalValue: 'orig-B', listEditValue: '' },
    );
    assert.deepEqual(
      redisChanges({ ...base, editingHashField: 'bio', hashEditField: 'bio', hashEditValue: '' }, samplePreview),
      { editingHashField: 'bio', hashEditField: 'bio', hashEditValue: '' },
    );
    assert.deepEqual(
      redisChanges({ ...base, editingHashField: 'bio', hashEditField: '', hashEditValue: '' }, samplePreview),
      { editingHashField: 'bio', hashEditField: '', hashEditValue: '' },
    );
    assert.deepEqual(
      redisChanges({ ...base, editingZsetMember: 'alice', zsetEditScore: '' }, samplePreview),
      { editingZsetMember: 'alice', zsetEditScore: '' },
    );
    assert.deepEqual(
      redisChanges({ ...base, editingZsetMember: 'alice', zsetEditScore: 0 }, samplePreview),
      { editingZsetMember: 'alice', zsetEditScore: '0' },
    );

    // Accumulated detachedEdits are preserved across subsequent keystrokes and cloned immutably
    const existingDetached = [{ kind: 'list', value: 'val-A' }];
    const withDetached = redisChanges(
      { ...base, detachedEdits: existingDetached, editingListIndex: 1, listEditValue: 'val-B' },
      samplePreview,
    );
    assert.deepEqual(withDetached, {
      detachedEdits: [{ kind: 'list', value: 'val-A' }],
      editingListIndex: 1,
      listEditValue: 'val-B',
    });
    assert.notEqual(withDetached.detachedEdits, existingDetached);
    assert.notEqual(withDetached.detachedEdits[0], existingDetached[0]);

    // Editing fields for inactive inline editors and listPushPosition without listNewValue are ignored
    assert.equal(
      redisChanges(
        {
          ...base,
          hashEditField: 'stale',
          hashEditValue: 'stale',
          editingListOriginalValue: 'stale',
          listEditValue: 'stale',
          zsetEditScore: '99',
          listPushPosition: 'head',
        },
        samplePreview,
      ),
      null,
    );

    // Numeric ttlDraft is normalized to string before comparing
    assert.equal(redisChanges({ ...base, ttlDraft: 300 }, samplePreview), null);
    assert.deepEqual(redisChanges({ ...base, ttlDraft: 600 }, samplePreview), { ttlDraft: '600' });
  });

  test('remainingRedisDraft clears only the submitted operation and retains concurrent edits', () => {
    const tab = {
      key: 'user:1001',
      redisDraft: {
        ttlDraft: '600',
        hashNewField: 'dept',
        hashNewValue: 'engineering',
      },
    };
    const afterTtl = remainingRedisDraft(tab, { op: 'set_ttl' }, samplePreview);
    assert.deepEqual(afterTtl, { hashNewField: 'dept', hashNewValue: 'engineering' });

    const afterHash = remainingRedisDraft(
      { ...tab, redisDraft: afterTtl },
      { op: 'hash_set', editing: false },
      samplePreview,
    );
    assert.equal(afterHash, null);

    // Editing a hash field vs adding a new hash field clears distinct slices
    const dualHashTab = {
      key: 'user:1001',
      redisDraft: {
        hashNewField: 'k_new',
        hashNewValue: 'v_new',
        editingHashField: 'name',
        hashEditField: 'full_name',
        hashEditValue: '홍길동',
      },
    };
    assert.deepEqual(
      remainingRedisDraft(dualHashTab, { op: 'hash_set', editing: true }, samplePreview),
      { hashNewField: 'k_new', hashNewValue: 'v_new' },
    );

    // list_push clears new push inputs and active list index target while detaching unsubmitted list edit text
    const listTab = {
      key: 'queue:jobs',
      redisDraft: {
        listNewValue: 'job-new',
        listPushPosition: 'head',
        editingListIndex: 0,
        listEditValue: 'edited-zero',
      },
    };
    const afterListPush = remainingRedisDraft(
      listTab,
      { op: 'list_push', value: 'job-new', position: 'head' },
      { exists: true, keyType: 'list', ttlSeconds: -1, stringValue: null, rows: [['0', 'job-new'], ['1', 'old']] },
    );
    assert.deepEqual(afterListPush, {
      detachedEdits: [{ kind: 'list', value: 'edited-zero' }],
    });
    assert.equal(redisSaveInput({ key: 'queue:jobs', redisDraft: afterListPush }), null);
    assert.deepEqual(detachedRedisDraftEntries(afterListPush), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: 'edited-zero',
        multiline: false,
      },
    ]);

    // Consecutive List edits accumulate BOTH entries in detachedEdits instead of overwriting
    const secondListTab = {
      key: 'queue:jobs',
      redisDraft: {
        ...afterListPush,
        listNewValue: 'job-tail',
        listPushPosition: 'tail',
        editingListIndex: 1,
        listEditValue: 'edited-one',
      },
    };
    const afterSecondListPush = remainingRedisDraft(
      secondListTab,
      { op: 'list_push', value: 'job-tail', position: 'tail' },
      {
        exists: true,
        keyType: 'list',
        ttlSeconds: -1,
        stringValue: null,
        rows: [['0', 'job-new'], ['1', 'old'], ['2', 'job-tail']],
      },
    );
    assert.deepEqual(afterSecondListPush, {
      detachedEdits: [
        { kind: 'list', value: 'edited-zero' },
        { kind: 'list', value: 'edited-one' },
      ],
    });
    // Prior draft array was not mutated in place
    assert.deepEqual(afterListPush.detachedEdits, [{ kind: 'list', value: 'edited-zero' }]);
    assert.deepEqual(detachedRedisDraftEntries(afterSecondListPush), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        labelSuffix: '#1',
        value: 'edited-zero',
        multiline: false,
      },
      {
        key: 'detached_1_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        labelSuffix: '#2',
        value: 'edited-one',
        multiline: false,
      },
    ]);

    // Submitted inline list_set clears editing state cleanly without detaching
    assert.equal(
      remainingRedisDraft(
        { key: 'queue:jobs', redisDraft: { editingListIndex: 1, listEditValue: 'saved' } },
        { op: 'list_set', index: 1, value: 'saved' },
        { ttlSeconds: -1, stringValue: null },
      ),
      null,
    );
    assert.equal(
      remainingRedisDraft(
        { key: 'queue:jobs', redisDraft: { editingListIndex: 1, listEditValue: 'saved' } },
        { op: 'list_set', index: 1, value: 'saved' },
        null,
      ),
      null,
    );

    // hash_delete invalidates the deleted field's target binding and preserves unsubmitted text as detached,
    // without disturbing an edit on another still-present field or a new-field draft
    const hashDeleteTab = {
      key: 'user:1001',
      redisDraft: {
        hashNewField: 'extra',
        hashNewValue: 'val',
        editingHashField: 'name',
        hashEditField: 'renamed',
        hashEditValue: '홍길동',
      },
    };
    const hashPreviewWithName = {
      exists: true,
      keyType: 'hash',
      ttlSeconds: 300,
      rows: [['name', 'old']],
    };
    const afterHashDelete = remainingRedisDraft(
      hashDeleteTab,
      { op: 'hash_delete', field: 'name' },
      { exists: true, keyType: 'hash', ttlSeconds: 300, rows: [['other', 'x']] },
    );
    assert.deepEqual(afterHashDelete, {
      hashNewField: 'extra',
      hashNewValue: 'val',
      detachedEdits: [{ kind: 'hash', field: 'renamed', value: '홍길동' }],
    });
    assert.equal(redisSaveInput({ key: 'user:1001', redisDraft: afterHashDelete }), null);
    assert.deepEqual(
      remainingRedisDraft(hashDeleteTab, { op: 'hash_delete', field: 'other' }, hashPreviewWithName),
      hashDeleteTab.redisDraft,
    );

    // zset_remove detaches unsubmitted score edit when removing the edited member (including numeric 0)
    const zsetRemoveTab = {
      key: 'scores:board',
      redisDraft: {
        editingZsetMember: 'alice',
        zsetEditScore: 0,
      },
    };
    const afterZsetRemove = remainingRedisDraft(
      zsetRemoveTab,
      { op: 'zset_remove', member: 'alice' },
      { exists: true, keyType: 'zset', ttlSeconds: 300, rows: [['bob', '10']] },
    );
    assert.deepEqual(afterZsetRemove, {
      detachedEdits: [{ kind: 'zset', member: 'alice', score: '0' }],
    });
    assert.equal(redisSaveInput({ key: 'scores:board', redisDraft: afterZsetRemove }), null);
    // Submitted inline zset_add clears cleanly without detaching
    assert.equal(
      remainingRedisDraft(
        zsetRemoveTab,
        { op: 'zset_add', editing: true, member: 'alice', score: 0 },
        null,
      ),
      null,
    );
    // Resetting back to initialRedisValues clears all detached recovery fields
    assert.equal(redisChanges(initialRedisValues(samplePreview), samplePreview), null);
  });

  test('intentional empty-string inline edits survive list_push, hash_delete, disappearing target, and reload failure', () => {
    const listPreview = {
      exists: true,
      keyType: 'list',
      ttlSeconds: -1,
      rows: [['0', 'old-value']],
    };
    const baseList = initialRedisValues(listPreview);
    const emptyListDraft = redisChanges(
      { ...baseList, editingListIndex: 0, listEditValue: '', listNewValue: 'pushed', listPushPosition: 'tail' },
      listPreview,
    );
    assert.deepEqual(emptyListDraft, {
      listNewValue: 'pushed',
      editingListIndex: 0,
      listEditValue: '',
    });

    // Normal reload after RPUSH detaches intentional '' into detachedEdits and renders it in recovery panels
    const afterRpush = remainingRedisDraft(
      { key: 'queue:jobs', redisDraft: emptyListDraft },
      { op: 'list_push', value: 'pushed', position: 'tail' },
      { exists: true, keyType: 'list', ttlSeconds: -1, rows: [['0', 'old-value'], ['1', 'pushed']] },
    );
    assert.deepEqual(afterRpush, { detachedEdits: [{ kind: 'list', value: '' }] });
    assert.equal(redisSaveInput({ key: 'queue:jobs', redisDraft: afterRpush }), null);
    assert.deepEqual(detachedRedisDraftEntries(afterRpush), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: '',
        multiline: false,
      },
    ]);
    assert.deepEqual(preservedRedisDraftEntries(afterRpush), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: '',
        multiline: false,
      },
    ]);

    // Reload failure (preview === null) also preserves intentional '' list edit
    const afterRpushReloadFail = remainingRedisDraft(
      { key: 'queue:jobs', redisDraft: emptyListDraft },
      { op: 'list_push', value: 'pushed', position: 'tail' },
      null,
    );
    assert.deepEqual(afterRpushReloadFail, { detachedEdits: [{ kind: 'list', value: '' }] });

    // Intentional empty-string Hash value edit survives hash_delete and renders both field and empty value
    const hashPreview = {
      exists: true,
      keyType: 'hash',
      ttlSeconds: -1,
      rows: [['bio', 'non-empty']],
    };
    const emptyHashDraft = redisChanges(
      { ...initialRedisValues(hashPreview), editingHashField: 'bio', hashEditField: 'bio', hashEditValue: '' },
      hashPreview,
    );
    assert.deepEqual(emptyHashDraft, {
      editingHashField: 'bio',
      hashEditField: 'bio',
      hashEditValue: '',
    });
    const afterHashDel = remainingRedisDraft(
      { key: 'user:1', redisDraft: emptyHashDraft },
      { op: 'hash_delete', field: 'bio' },
      { exists: true, keyType: 'hash', ttlSeconds: -1, rows: [] },
    );
    assert.deepEqual(afterHashDel, {
      detachedEdits: [{ kind: 'hash', field: 'bio', value: '' }],
    });
    assert.deepEqual(detachedRedisDraftEntries(afterHashDel), [
      {
        key: 'detached_0_hash_field',
        labelKey: 'redis.preservedDraftField.detachedHashEditField',
        value: 'bio',
        multiline: false,
      },
      {
        key: 'detached_0_hash_value',
        labelKey: 'redis.preservedDraftField.detachedHashEditValue',
        value: '',
        multiline: false,
      },
    ]);
  });

  test('hasActiveInlineEditTargetInPreview and remainingRedisDraft detach active edits whose target disappears from preview.rows', () => {
    // No active inline edit -> always true
    assert.equal(hasActiveInlineEditTargetInPreview(null, null), true);
    assert.equal(hasActiveInlineEditTargetInPreview({ ttlDraft: '60' }, { exists: false }), true);

    // 500-member ZSet: editing m500 -> adding lower-score member pushes m500 out of preview.rows
    const zsetRowsAfter = Array.from({ length: 500 }, (_, i) => [`m${i}`, String(i)]);
    const zsetPreviewAfter = {
      key: 'scores:top',
      exists: true,
      keyType: 'zset',
      ttlSeconds: -1,
      truncated: true,
      totalLength: 501,
      rows: zsetRowsAfter,
    };
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingZsetMember: 'm499', zsetEditScore: '999' }, zsetPreviewAfter),
      true,
    );
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingZsetMember: 'm500', zsetEditScore: '999' }, zsetPreviewAfter),
      false,
    );

    const afterZsetAdd = remainingRedisDraft(
      {
        key: 'scores:top',
        redisDraft: {
          zsetNewMember: 'm0',
          zsetNewScore: '0',
          editingZsetMember: 'm500',
          zsetEditScore: '999',
        },
      },
      { op: 'zset_add', key: 'scores:top', member: 'm0', score: 0 },
      zsetPreviewAfter,
    );
    assert.deepEqual(afterZsetAdd, {
      detachedEdits: [{ kind: 'zset', member: 'm500', score: '999' }],
    });
    assert.equal(redisSaveInput({ key: 'scores:top', redisDraft: afterZsetAdd }), null);

    // Hash field disappears from reloaded preview.rows (e.g. concurrent delete or HSCAN truncation)
    const hashPreviewMissing = {
      key: 'user:1',
      exists: true,
      keyType: 'hash',
      ttlSeconds: 120,
      rows: [['other_field', 'v']],
    };
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingHashField: 'gone_field', hashEditField: 'gone_field', hashEditValue: 'v2' }, hashPreviewMissing),
      false,
    );
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingHashField: 'other_field', hashEditField: 'other_field', hashEditValue: 'v2' }, hashPreviewMissing),
      true,
    );
    assert.deepEqual(
      remainingRedisDraft(
        {
          key: 'user:1',
          redisDraft: {
            ttlDraft: '120',
            editingHashField: 'gone_field',
            hashEditField: 'renamed_gone',
            hashEditValue: 'draft-val',
          },
        },
        { op: 'set_ttl', ttlSeconds: 120 },
        hashPreviewMissing,
      ),
      {
        detachedEdits: [{ kind: 'hash', field: 'renamed_gone', value: 'draft-val' }],
      },
    );

    // List index disappears from reloaded preview.rows (e.g. concurrent LTRIM / LPOP while saving TTL)
    const listPreviewShrunk = {
      key: 'queue:jobs',
      exists: true,
      keyType: 'list',
      ttlSeconds: 60,
      rows: [['0', 'only-item']],
    };
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingListIndex: 0, listEditValue: 'x' }, listPreviewShrunk),
      true,
    );
    assert.equal(
      hasActiveInlineEditTargetInPreview({ editingListIndex: 2, listEditValue: 'x' }, listPreviewShrunk),
      false,
    );
    // Blank/non-integer row indices never falsely match index 0
    assert.equal(
      hasActiveInlineEditTargetInPreview(
        { editingListIndex: 0, listEditValue: 'x' },
        { exists: true, keyType: 'list', rows: [['', 'bad'], [null, 'bad'], ['abc', 'bad']] },
      ),
      false,
    );
    assert.deepEqual(
      remainingRedisDraft(
        {
          key: 'queue:jobs',
          redisDraft: {
            ttlDraft: '60',
            editingListIndex: 2,
            listEditValue: 'edited-third',
          },
        },
        { op: 'set_ttl', ttlSeconds: 60 },
        listPreviewShrunk,
      ),
      {
        detachedEdits: [{ kind: 'list', value: 'edited-third' }],
      },
    );

    // Concurrent LPOP shifts element B into index 0 while saving TTL:
    // index 0 still exists, but its server value changed ('A' -> 'B'), so the inline edit detaches
    const listPreviewBeforeLpop = {
      key: 'queue:jobs',
      exists: true,
      keyType: 'list',
      ttlSeconds: -1,
      rows: [
        ['0', 'A'],
        ['1', 'B'],
      ],
    };
    const listPreviewAfterLpop = {
      key: 'queue:jobs',
      exists: true,
      keyType: 'list',
      ttlSeconds: 60,
      rows: [['0', 'B']],
    };
    const afterConcurrentLpop = remainingRedisDraft(
      {
        key: 'queue:jobs',
        keyPreview: listPreviewBeforeLpop,
        redisDraft: {
          ttlDraft: '60',
          editingListIndex: 0,
          listEditValue: 'A_edited',
        },
      },
      { op: 'set_ttl', ttlSeconds: 60 },
      listPreviewAfterLpop,
    );
    assert.deepEqual(afterConcurrentLpop, {
      detachedEdits: [{ kind: 'list', value: 'A_edited' }],
    });
    assert.equal(redisSaveInput({ key: 'queue:jobs', redisDraft: afterConcurrentLpop }), null);
    assert.deepEqual(detachedRedisDraftEntries(afterConcurrentLpop), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: 'A_edited',
        multiline: false,
      },
    ]);

    // Intentional empty-string inline edit also detaches on concurrent LPOP value change,
    // and accumulates with any prior detachedEdits
    const afterConcurrentLpopEmpty = remainingRedisDraft(
      {
        key: 'queue:jobs',
        keyPreview: listPreviewBeforeLpop,
        redisDraft: {
          ttlDraft: '60',
          editingListIndex: 0,
          listEditValue: '',
          detachedEdits: [{ kind: 'list', value: 'prior-detached' }],
        },
      },
      { op: 'set_ttl', ttlSeconds: 60 },
      listPreviewAfterLpop,
    );
    assert.deepEqual(afterConcurrentLpopEmpty, {
      detachedEdits: [
        { kind: 'list', value: 'prior-detached' },
        { kind: 'list', value: '' },
      ],
    });

    // Reloading the same value at index 0 ([0, 'A']) keeps editingListIndex: 0 active
    const listPreviewSameIndex0 = {
      key: 'queue:jobs',
      exists: true,
      keyType: 'list',
      ttlSeconds: 60,
      rows: [
        ['0', 'A'],
        ['1', 'B'],
      ],
    };
    const afterSameValueTtl = remainingRedisDraft(
      {
        key: 'queue:jobs',
        keyPreview: listPreviewBeforeLpop,
        redisDraft: {
          ttlDraft: '60',
          editingListIndex: 0,
          listEditValue: 'A_edited',
        },
      },
      { op: 'set_ttl', ttlSeconds: 60 },
      listPreviewSameIndex0,
    );
    assert.deepEqual(afterSameValueTtl, {
      editingListIndex: 0,
      listEditValue: 'A_edited',
    });
    assert.deepEqual(redisSaveInput({ key: 'queue:jobs', redisDraft: afterSameValueTtl }), {
      op: 'list_set',
      index: 0,
      value: 'A_edited',
      key: 'queue:jobs',
    });

    // Submitting list_set itself clears the active edit cleanly even though the reloaded value at index 0 changed
    const afterListSet = remainingRedisDraft(
      {
        key: 'queue:jobs',
        keyPreview: listPreviewBeforeLpop,
        redisDraft: {
          editingListIndex: 0,
          listEditValue: 'A_edited',
        },
      },
      { op: 'list_set', index: 0, value: 'A_edited' },
      {
        key: 'queue:jobs',
        exists: true,
        keyType: 'list',
        ttlSeconds: -1,
        rows: [
          ['0', 'A_edited'],
          ['1', 'B'],
        ],
      },
    );
    assert.equal(afterListSet, null);
  });

  test('remainingRedisDraft handles write-success + reload-failure (preview === null) safely', () => {
    // 1. LPUSH write committed + reload failed -> clears listNewValue, listPushPosition, AND editingListIndex,
    //    while preserving unsubmitted inline listEditValue in detachedEdits
    const listTab = {
      key: 'queue:jobs',
      redisDraft: {
        listNewValue: 'new-head',
        listPushPosition: 'head',
        editingListIndex: 0,
        listEditValue: 'stale-item',
      },
    };
    const afterListPushFail = remainingRedisDraft(
      listTab,
      { op: 'list_push', value: 'new-head', position: 'head' },
      null,
    );
    assert.deepEqual(afterListPushFail, {
      detachedEdits: [{ kind: 'list', value: 'stale-item' }],
    });
    assert.equal(redisSaveInput({ key: 'queue:jobs', redisDraft: afterListPushFail }), null);

    // 2. set_ttl write committed + reload failed -> clears ttlDraft & active positional target bindings,
    //    preserves unrelated stringDraft AND detaches unsubmitted inline Hash/List/ZSet edit text
    const ttlWithNonEmptyString = {
      key: 'app:banner',
      redisDraft: {
        ttlDraft: '120',
        stringDraft: 'unsaved text',
        editingHashField: 'f1',
        hashEditField: 'f2',
        hashEditValue: 'v2',
        editingListIndex: 1,
        listEditValue: 'v',
        editingZsetMember: 'm1',
        zsetEditScore: '10',
      },
    };
    const preservedText = remainingRedisDraft(ttlWithNonEmptyString, { op: 'set_ttl', ttlSeconds: 120 }, null);
    assert.deepEqual(preservedText, {
      stringDraft: 'unsaved text',
      detachedEdits: [
        { kind: 'list', value: 'v' },
        { kind: 'hash', field: 'f2', value: 'v2' },
        { kind: 'zset', member: 'm1', score: '10' },
      ],
    });
    assert.equal(hasChanges({ type: 'redis-key', keyPreview: null, redisDraft: preservedText }), true);
    assert.equal(redisSaveInput({ key: 'app:banner', redisDraft: preservedText }), null);

    const ttlWithEmptyString = {
      key: 'app:banner',
      redisDraft: {
        ttlDraft: '60',
        stringDraft: '',
      },
    };
    const preservedEmpty = remainingRedisDraft(ttlWithEmptyString, { op: 'set_ttl', ttlSeconds: 60 }, null);
    assert.deepEqual(preservedEmpty, { stringDraft: '' });
    assert.equal(hasChanges({ type: 'redis-key', keyPreview: null, redisDraft: preservedEmpty }), true);

    // 3. string_set write committed + reload failed -> clears stringDraft cleanly
    const stringTab = {
      key: 'app:banner',
      redisDraft: { stringDraft: 'committed value' },
    };
    assert.equal(
      remainingRedisDraft(stringTab, { op: 'string_set', value: 'committed value' }, null),
      null,
    );
  });

  test('redisSaveInput builds single unambiguous mutation inputs and rejects ambiguous/invalid drafts', () => {
    assert.equal(redisSaveInput({ key: 'k', redisDraft: null }), null);

    assert.deepEqual(redisSaveInput({ key: 'k:str', redisDraft: { stringDraft: '새 값' } }), {
      op: 'string_set',
      value: '새 값',
      key: 'k:str',
    });

    assert.deepEqual(redisSaveInput({ key: 'k:ttl', redisDraft: { ttlDraft: '120' } }), {
      op: 'set_ttl',
      ttlSeconds: 120,
      key: 'k:ttl',
    });
    // Invalid TTLs (0, negative, float, blank) -> null
    for (const badTtl of ['', '0', '-5', '12.5', 'abc']) {
      assert.equal(redisSaveInput({ key: 'k:ttl', redisDraft: { ttlDraft: badTtl } }), null);
    }

    // Hash new & hash edit with rename (originalField)
    assert.deepEqual(
      redisSaveInput({ key: 'k:h', redisDraft: { hashNewField: 'f1', hashNewValue: 'v1' } }),
      { op: 'hash_set', field: 'f1', value: 'v1', key: 'k:h' },
    );
    assert.equal(redisSaveInput({ key: 'k:h', redisDraft: { hashNewField: '', hashNewValue: 'v1' } }), null);
    assert.deepEqual(
      redisSaveInput({
        key: 'k:h',
        redisDraft: { editingHashField: 'old', hashEditField: 'new', hashEditValue: 'val' },
      }),
      {
        op: 'hash_set',
        field: 'new',
        value: 'val',
        editing: true,
        originalField: 'old',
        key: 'k:h',
      },
    );
    // Same field name omits originalField
    assert.deepEqual(
      redisSaveInput({
        key: 'k:h',
        redisDraft: { editingHashField: 'same', hashEditField: 'same', hashEditValue: 'v2' },
      }),
      { op: 'hash_set', field: 'same', value: 'v2', editing: true, key: 'k:h' },
    );

    // List push & set (with explicit editingListOriginalValue, keyPreview fallback, and empty string '')
    assert.deepEqual(
      redisSaveInput({ key: 'k:l', redisDraft: { listNewValue: 'item', listPushPosition: 'head' } }),
      { op: 'list_push', value: 'item', position: 'head', key: 'k:l' },
    );
    assert.deepEqual(
      redisSaveInput({ key: 'k:l', redisDraft: { editingListIndex: 2, listEditValue: '수정' } }),
      { op: 'list_set', index: 2, value: '수정', key: 'k:l' },
    );
    assert.deepEqual(
      redisSaveInput({
        key: 'k:l',
        redisDraft: {
          editingListIndex: 0,
          editingListOriginalValue: 'A',
          listEditValue: 'A_edited',
        },
      }),
      { op: 'list_set', index: 0, value: 'A_edited', expectedValue: 'A', key: 'k:l' },
    );
    assert.deepEqual(
      redisSaveInput({
        key: 'k:l',
        redisDraft: {
          editingListIndex: 0,
          editingListOriginalValue: '',
          listEditValue: 'filled',
        },
      }),
      { op: 'list_set', index: 0, value: 'filled', expectedValue: '', key: 'k:l' },
    );
    assert.deepEqual(
      redisSaveInput({
        key: 'k:l',
        keyPreview: {
          exists: true,
          keyType: 'list',
          rows: [
            ['0', 'from-preview'],
            ['1', 'second'],
          ],
        },
        redisDraft: { editingListIndex: 0, listEditValue: 'edited' },
      }),
      { op: 'list_set', index: 0, value: 'edited', expectedValue: 'from-preview', key: 'k:l' },
    );

    // Set add
    assert.deepEqual(redisSaveInput({ key: 'k:s', redisDraft: { setNewMember: '멤버' } }), {
      op: 'set_add',
      member: '멤버',
      key: 'k:s',
    });

    // ZSet add & edit & non-finite guard
    assert.deepEqual(
      redisSaveInput({ key: 'k:z', redisDraft: { zsetNewMember: '김철수', zsetNewScore: '42.5' } }),
      { op: 'zset_add', member: '김철수', score: 42.5, key: 'k:z' },
    );
    assert.equal(
      redisSaveInput({ key: 'k:z', redisDraft: { zsetNewMember: '김철수', zsetNewScore: 'Infinity' } }),
      null,
    );
    assert.equal(
      redisSaveInput({ key: 'k:z', redisDraft: { editingZsetMember: '김철수', zsetEditScore: '   ' } }),
      null,
    );
    assert.deepEqual(
      redisSaveInput({ key: 'k:z', redisDraft: { editingZsetMember: '김철수', zsetEditScore: '-10' } }),
      { op: 'zset_add', member: '김철수', score: -10, editing: true, key: 'k:z' },
    );

    // Multiple simultaneous ops are ambiguous -> null (returns user to tab)
    assert.equal(
      redisSaveInput({ key: 'k:multi', redisDraft: { stringDraft: 'x', ttlDraft: '60' } }),
      null,
    );

    // Any detached recovery edit blocks close-dialog direct save (even alongside an otherwise valid op)
    for (const detachedItem of [
      { kind: 'list', value: 'draft' },
      { kind: 'list', value: '' },
      { kind: 'hash', field: 'f', value: 'v' },
      { kind: 'zset', member: 'm', score: '1' },
    ]) {
      assert.equal(
        redisSaveInput({ key: 'k:det', redisDraft: { detachedEdits: [detachedItem] } }),
        null,
      );
      assert.equal(
        redisSaveInput({ key: 'k:det', redisDraft: { ttlDraft: '60', detachedEdits: [detachedItem] } }),
        null,
      );
    }
  });

  test('preservedRedisDraftEntries returns ordered recovery fields for string, collection, detachedEdits, and TTL drafts', () => {
    assert.deepEqual(preservedRedisDraftEntries(null), []);
    assert.deepEqual(preservedRedisDraftEntries(undefined), []);
    assert.deepEqual(preservedRedisDraftEntries({}), []);

    // 1. String drafts (both non-empty and intentionally empty '') stay multiline and preserved
    assert.deepEqual(preservedRedisDraftEntries({ stringDraft: 'hello world' }), [
      {
        key: 'stringDraft',
        labelKey: 'redis.preservedDraftField.stringDraft',
        value: 'hello world',
        multiline: true,
      },
    ]);
    assert.deepEqual(preservedRedisDraftEntries({ stringDraft: '' }), [
      {
        key: 'stringDraft',
        labelKey: 'redis.preservedDraftField.stringDraft',
        value: '',
        multiline: true,
      },
    ]);

    // 2. Hash add draft preserved after hash_delete write-success + reload-failure (preview === null)
    const hashTab = {
      key: 'user:1001',
      redisDraft: {
        hashNewField: 'dept',
        hashNewValue: 'engineering',
        editingHashField: 'old_field',
        hashEditField: 'renamed',
        hashEditValue: 'stale',
      },
    };
    const preservedHashDraft = remainingRedisDraft(
      hashTab,
      { op: 'hash_delete', key: 'user:1001', field: 'old_field' },
      null,
    );
    assert.deepEqual(preservedHashDraft, {
      hashNewField: 'dept',
      hashNewValue: 'engineering',
      detachedEdits: [{ kind: 'hash', field: 'renamed', value: 'stale' }],
    });
    assert.deepEqual(preservedRedisDraftEntries(preservedHashDraft), [
      {
        key: 'hashNewField',
        labelKey: 'redis.preservedDraftField.hashNewField',
        value: 'dept',
        multiline: false,
      },
      {
        key: 'hashNewValue',
        labelKey: 'redis.preservedDraftField.hashNewValue',
        value: 'engineering',
        multiline: false,
      },
      {
        key: 'detached_0_hash_field',
        labelKey: 'redis.preservedDraftField.detachedHashEditField',
        value: 'renamed',
        multiline: false,
      },
      {
        key: 'detached_0_hash_value',
        labelKey: 'redis.preservedDraftField.detachedHashEditValue',
        value: 'stale',
        multiline: false,
      },
    ]);
    assert.deepEqual(detachedRedisDraftEntries(preservedHashDraft), [
      {
        key: 'detached_0_hash_field',
        labelKey: 'redis.preservedDraftField.detachedHashEditField',
        value: 'renamed',
        multiline: false,
      },
      {
        key: 'detached_0_hash_value',
        labelKey: 'redis.preservedDraftField.detachedHashEditValue',
        value: 'stale',
        multiline: false,
      },
    ]);

    // Multiline collection value flips multiline to true
    assert.deepEqual(
      preservedRedisDraftEntries({ hashNewField: 'bio', hashNewValue: 'line 1\nline 2' }),
      [
        {
          key: 'hashNewField',
          labelKey: 'redis.preservedDraftField.hashNewField',
          value: 'bio',
          multiline: false,
        },
        {
          key: 'hashNewValue',
          labelKey: 'redis.preservedDraftField.hashNewValue',
          value: 'line 1\nline 2',
          multiline: true,
        },
      ],
    );

    // 3. List push draft (value + head position)
    assert.deepEqual(
      preservedRedisDraftEntries({ listPushPosition: 'head', listNewValue: 'urgent-job' }),
      [
        {
          key: 'listNewValue',
          labelKey: 'redis.preservedDraftField.listNewValue',
          value: 'urgent-job',
          multiline: false,
        },
        {
          key: 'listPushPosition',
          labelKey: 'redis.preservedDraftField.listPushPosition',
          value: 'head',
          multiline: false,
        },
      ],
    );

    // 4. Set add draft
    assert.deepEqual(preservedRedisDraftEntries({ setNewMember: 'beta-user' }), [
      {
        key: 'setNewMember',
        labelKey: 'redis.preservedDraftField.setNewMember',
        value: 'beta-user',
        multiline: false,
      },
    ]);

    // 5. ZSet add draft (member + score in canonical order)
    assert.deepEqual(
      preservedRedisDraftEntries({ zsetNewScore: '42.5', zsetNewMember: 'alice' }),
      [
        {
          key: 'zsetNewMember',
          labelKey: 'redis.preservedDraftField.zsetNewMember',
          value: 'alice',
          multiline: false,
        },
        {
          key: 'zsetNewScore',
          labelKey: 'redis.preservedDraftField.zsetNewScore',
          value: '42.5',
          multiline: false,
        },
      ],
    );

    // 6. TTL draft (string or number)
    assert.deepEqual(preservedRedisDraftEntries({ ttlDraft: '600' }), [
      {
        key: 'ttlDraft',
        labelKey: 'redis.preservedDraftField.ttlDraft',
        value: '600',
        multiline: false,
      },
    ]);
    assert.deepEqual(preservedRedisDraftEntries({ ttlDraft: 300 }), [
      {
        key: 'ttlDraft',
        labelKey: 'redis.preservedDraftField.ttlDraft',
        value: '300',
        multiline: false,
      },
    ]);

    // 7. Unknown non-empty entries follow known fields; empty non-string / nullish entries are skipped
    const mixed = preservedRedisDraftEntries({
      customExtra: 'extra-val',
      customMultiline: 'a\nb',
      emptyExtra: '',
      nullExtra: null,
      ttlDraft: '',
      stringDraft: '',
      setNewMember: 'm1',
    });
    assert.deepEqual(mixed, [
      {
        key: 'stringDraft',
        labelKey: 'redis.preservedDraftField.stringDraft',
        value: '',
        multiline: true,
      },
      {
        key: 'setNewMember',
        labelKey: 'redis.preservedDraftField.setNewMember',
        value: 'm1',
        multiline: false,
      },
      {
        key: 'customExtra',
        labelKey: null,
        value: 'extra-val',
        multiline: false,
      },
      {
        key: 'customMultiline',
        labelKey: null,
        value: 'a\nb',
        multiline: true,
      },
    ]);

    // Every known labelKey exists and translates non-empty in both ko and en
    const allKnown = preservedRedisDraftEntries({
      stringDraft: 'v',
      ttlDraft: '60',
      hashNewField: 'f',
      hashNewValue: 'hv',
      listNewValue: 'lv',
      listPushPosition: 'head',
      setNewMember: 'sm',
      zsetNewMember: 'zm',
      zsetNewScore: '1',
      detachedEdits: [
        { kind: 'hash', field: 'df', value: 'dv' },
        { kind: 'list', value: 'dlv' },
        { kind: 'zset', member: 'dzm', score: '2' },
      ],
    });
    assert.equal(allKnown.length, 14);
    assert.equal(
      detachedRedisDraftEntries({
        stringDraft: 'v',
        detachedEdits: [
          { kind: 'hash', field: 'df', value: 'dv' },
          { kind: 'list', value: 'dlv' },
          { kind: 'zset', member: 'dzm', score: '2' },
        ],
      }).length,
      5,
    );
    for (const entry of allKnown) {
      assert.ok(entry.labelKey && entry.labelKey in MESSAGES.ko, `missing ko key ${entry.labelKey}`);
      assert.ok(entry.labelKey && entry.labelKey in MESSAGES.en, `missing en key ${entry.labelKey}`);
      assert.ok(t('ko', entry.labelKey).trim().length > 0);
      assert.ok(t('en', entry.labelKey).trim().length > 0);
    }
  });

  test('detachRedisListDraft and editingListOriginalValue tracking preserve empty strings and unrelated drafts', () => {
    assert.equal(detachRedisListDraft(null), null);
    assert.equal(detachRedisListDraft(undefined), null);
    assert.equal(detachRedisListDraft({}), null);

    // Detaches active list edit with non-empty value while keeping ttlDraft and prior detachedEdits immutably
    const prior = [{ kind: 'list', value: 'earlier' }];
    const withTtl = {
      ttlDraft: '120',
      editingListIndex: 0,
      editingListOriginalValue: 'A',
      listEditValue: 'A_edited',
      detachedEdits: prior,
    };
    const detachedWithTtl = detachRedisListDraft(withTtl);
    assert.deepEqual(detachedWithTtl, {
      ttlDraft: '120',
      detachedEdits: [
        { kind: 'list', value: 'earlier' },
        { kind: 'list', value: 'A_edited' },
      ],
    });
    assert.deepEqual(prior, [{ kind: 'list', value: 'earlier' }]);
    assert.equal(withTtl.editingListIndex, 0);

    // Preserves intentional empty string '' in detachedEdits
    assert.deepEqual(
      detachRedisListDraft({
        editingListIndex: 0,
        editingListOriginalValue: 'A',
        listEditValue: '',
      }),
      { detachedEdits: [{ kind: 'list', value: '' }] },
    );

    // No active list target leaves unrelated draft untouched and strips stray editingListOriginalValue
    assert.deepEqual(
      detachRedisListDraft({ ttlDraft: '60', editingListOriginalValue: 'stale' }),
      { ttlDraft: '60' },
    );
    assert.equal(detachRedisListDraft({ editingListOriginalValue: 'stale' }), null);

    // remainingRedisDraft uses draft.editingListOriginalValue even when tab.keyPreview is absent,
    // including when editingListOriginalValue is ''
    const shiftedFromRecorded = remainingRedisDraft(
      {
        key: 'jobs:q',
        keyPreview: null,
        redisDraft: {
          ttlDraft: '60',
          editingListIndex: 0,
          editingListOriginalValue: '',
          listEditValue: 'new-val',
        },
      },
      { op: 'set_ttl', ttlSeconds: 60 },
      { exists: true, keyType: 'list', ttlSeconds: 60, rows: [['0', 'shifted-non-empty']] },
    );
    assert.deepEqual(shiftedFromRecorded, {
      detachedEdits: [{ kind: 'list', value: 'new-val' }],
    });

    // Matching recorded empty-string original value keeps the inline edit active with editingListOriginalValue intact
    const sameRecordedEmpty = remainingRedisDraft(
      {
        key: 'jobs:q',
        keyPreview: null,
        redisDraft: {
          ttlDraft: '60',
          editingListIndex: 0,
          editingListOriginalValue: '',
          listEditValue: 'filled',
        },
      },
      { op: 'set_ttl', ttlSeconds: 60 },
      { exists: true, keyType: 'list', ttlSeconds: 60, rows: [['0', '']] },
    );
    assert.deepEqual(sameRecordedEmpty, {
      editingListIndex: 0,
      editingListOriginalValue: '',
      listEditValue: 'filled',
    });

    // hasActiveInlineEditTargetInPreview rejects mismatched editingListOriginalValue
    assert.equal(
      hasActiveInlineEditTargetInPreview(
        { editingListIndex: 0, editingListOriginalValue: 'A', listEditValue: 'A_edited' },
        { exists: true, keyType: 'list', rows: [['0', 'B']] },
      ),
      false,
    );
    assert.equal(
      hasActiveInlineEditTargetInPreview(
        { editingListIndex: 0, editingListOriginalValue: '', listEditValue: 'filled' },
        { exists: true, keyType: 'list', rows: [['0', '']] },
      ),
      true,
    );
  });

  test('switchInlineRedisEdit preserves modified List, Hash, and ZSet inline edits when switching rows', () => {
    // 1. List row switching
    const listPreview = {
      exists: true,
      keyType: 'list',
      ttlSeconds: 300,
      rows: [
        ['0', 'A'],
        ['1', 'B'],
        ['2', ''],
      ],
    };
    const baseList = initialRedisValues(listPreview);

    // Start editing row 0
    const editingRow0 = switchInlineRedisEdit(baseList, listPreview, { kind: 'list', index: 0, value: 'A' });
    assert.equal(editingRow0.editingListIndex, 0);
    assert.equal(editingRow0.editingListOriginalValue, 'A');
    assert.equal(editingRow0.listEditValue, 'A');
    assert.deepEqual(editingRow0.detachedEdits, []);

    // Unmodified row 0 -> switch to row 1 does NOT pollute detachedEdits
    const switchedUnmodified = switchInlineRedisEdit(editingRow0, listPreview, {
      kind: 'list',
      index: 1,
      value: 'B',
    });
    assert.equal(switchedUnmodified.editingListIndex, 1);
    assert.equal(switchedUnmodified.editingListOriginalValue, 'B');
    assert.equal(switchedUnmodified.listEditValue, 'B');
    assert.deepEqual(switchedUnmodified.detachedEdits, []);

    // Modified row 0 -> clicking Edit on SAME row 0 preserves in-progress edit without clobbering or detaching
    const editedRow0 = { ...editingRow0, listEditValue: 'A-edited' };
    const reclickSameList = switchInlineRedisEdit(editedRow0, listPreview, {
      kind: 'list',
      index: 0,
      value: 'A',
    });
    assert.equal(reclickSameList.editingListIndex, 0);
    assert.equal(reclickSameList.editingListOriginalValue, 'A');
    assert.equal(reclickSameList.listEditValue, 'A-edited');
    assert.deepEqual(reclickSameList.detachedEdits, []);

    // Modified row 0 -> switch to row 1 detaches row 0 edit and activates row 1
    const switchedModified = switchInlineRedisEdit(editedRow0, listPreview, {
      kind: 'list',
      index: 1,
      value: 'B',
    });
    assert.equal(switchedModified.editingListIndex, 1);
    assert.equal(switchedModified.editingListOriginalValue, 'B');
    assert.equal(switchedModified.listEditValue, 'B');
    assert.deepEqual(switchedModified.detachedEdits, [{ kind: 'list', value: 'A-edited' }]);
    // Original values object and array are not mutated in place
    assert.deepEqual(editedRow0.detachedEdits, []);

    // Modified row 1 to intentional '' -> switch to row 2 accumulates { kind: 'list', value: '' }
    const clearedRow1 = { ...switchedModified, listEditValue: '' };
    const switchedEmpty = switchInlineRedisEdit(clearedRow1, listPreview, {
      kind: 'list',
      index: 2,
      value: '',
    });
    assert.equal(switchedEmpty.editingListIndex, 2);
    assert.equal(switchedEmpty.editingListOriginalValue, '');
    assert.equal(switchedEmpty.listEditValue, '');
    assert.deepEqual(switchedEmpty.detachedEdits, [
      { kind: 'list', value: 'A-edited' },
      { kind: 'list', value: '' },
    ]);

    // Unmodified empty row 2 -> switch to row 0 does NOT add an extra detached entry
    const switchedFromEmptyUnmodified = switchInlineRedisEdit(switchedEmpty, listPreview, {
      kind: 'list',
      index: 0,
      value: 'A',
    });
    assert.equal(switchedFromEmptyUnmodified.editingListIndex, 0);
    assert.deepEqual(switchedFromEmptyUnmodified.detachedEdits, [
      { kind: 'list', value: 'A-edited' },
      { kind: 'list', value: '' },
    ]);

    // Clearing only detachedEdits preserves active row edit and TTL draft
    const withTtlAndDetached = { ...switchedFromEmptyUnmodified, ttlDraft: '600', listEditValue: 'A-v2' };
    const afterScopedDiscard = { ...withTtlAndDetached, detachedEdits: [] };
    assert.deepEqual(redisChanges(afterScopedDiscard, listPreview), {
      ttlDraft: '600',
      editingListIndex: 0,
      editingListOriginalValue: 'A',
      listEditValue: 'A-v2',
    });

    // 2. Hash row switching
    const hashPreview = {
      exists: true,
      keyType: 'hash',
      ttlSeconds: -1,
      rows: [
        ['name', 'Alice'],
        ['role', 'admin'],
        ['bio', 'hello'],
      ],
    };
    const baseHash = initialRedisValues(hashPreview);
    const editingHashName = switchInlineRedisEdit(baseHash, hashPreview, {
      kind: 'hash',
      field: 'name',
      value: 'Alice',
    });
    assert.equal(editingHashName.editingHashField, 'name');
    assert.equal(editingHashName.hashEditField, 'name');
    assert.equal(editingHashName.hashEditValue, 'Alice');

    // Unmodified hash -> switch does NOT detach
    const hashSwitchUnmodified = switchInlineRedisEdit(editingHashName, hashPreview, {
      kind: 'hash',
      field: 'role',
      value: 'admin',
    });
    assert.equal(hashSwitchUnmodified.editingHashField, 'role');
    assert.deepEqual(hashSwitchUnmodified.detachedEdits, []);

    // Same field re-click preserves in-progress edit
    const editedHashRole = { ...hashSwitchUnmodified, hashEditField: 'role_v2', hashEditValue: 'owner' };
    const reclickSameHash = switchInlineRedisEdit(editedHashRole, hashPreview, {
      kind: 'hash',
      field: 'role',
      value: 'admin',
    });
    assert.equal(reclickSameHash.editingHashField, 'role');
    assert.equal(reclickSameHash.hashEditField, 'role_v2');
    assert.equal(reclickSameHash.hashEditValue, 'owner');
    assert.deepEqual(reclickSameHash.detachedEdits, []);

    // Renamed field + modified value -> switch to 'bio' detaches hash edit
    const hashSwitchRenamed = switchInlineRedisEdit(editedHashRole, hashPreview, {
      kind: 'hash',
      field: 'bio',
      value: 'hello',
    });
    assert.equal(hashSwitchRenamed.editingHashField, 'bio');
    assert.equal(hashSwitchRenamed.hashEditField, 'bio');
    assert.equal(hashSwitchRenamed.hashEditValue, 'hello');
    assert.deepEqual(hashSwitchRenamed.detachedEdits, [
      { kind: 'hash', field: 'role_v2', value: 'owner' },
    ]);

    // Modified value to intentional '' (and cleared field falls back to editingHashField) -> switch detaches
    const clearedHashBio = { ...hashSwitchRenamed, hashEditField: '', hashEditValue: '' };
    const hashSwitchEmpty = switchInlineRedisEdit(clearedHashBio, hashPreview, {
      kind: 'hash',
      field: 'name',
      value: 'Alice',
    });
    assert.deepEqual(hashSwitchEmpty.detachedEdits, [
      { kind: 'hash', field: 'role_v2', value: 'owner' },
      { kind: 'hash', field: 'bio', value: '' },
    ]);

    // 3. ZSet row switching
    const zsetPreview = {
      exists: true,
      keyType: 'zset',
      ttlSeconds: -1,
      rows: [
        ['alice', '10'],
        ['bob', '20'],
      ],
    };
    const baseZset = initialRedisValues(zsetPreview);
    const editingAlice = switchInlineRedisEdit(baseZset, zsetPreview, {
      kind: 'zset',
      member: 'alice',
      score: '10',
    });
    assert.equal(editingAlice.editingZsetMember, 'alice');
    assert.equal(editingAlice.zsetEditScore, '10');

    // Numeric equal score (e.g. from <input type="number">) is treated as unmodified
    const zsetSwitchUnmodified = switchInlineRedisEdit({ ...editingAlice, zsetEditScore: 10 }, zsetPreview, {
      kind: 'zset',
      member: 'bob',
      score: '20',
    });
    assert.equal(zsetSwitchUnmodified.editingZsetMember, 'bob');
    assert.equal(zsetSwitchUnmodified.zsetEditScore, '20');
    assert.deepEqual(zsetSwitchUnmodified.detachedEdits, []);

    // Same member re-click preserves in-progress score edit
    const editedBob = { ...zsetSwitchUnmodified, zsetEditScore: '99.5' };
    const reclickSameZset = switchInlineRedisEdit(editedBob, zsetPreview, {
      kind: 'zset',
      member: 'bob',
      score: '20',
    });
    assert.equal(reclickSameZset.editingZsetMember, 'bob');
    assert.equal(reclickSameZset.zsetEditScore, '99.5');
    assert.deepEqual(reclickSameZset.detachedEdits, []);

    // Modified score -> switch to 'alice' detaches bob's edited score
    const zsetSwitchModified = switchInlineRedisEdit(editedBob, zsetPreview, {
      kind: 'zset',
      member: 'alice',
      score: '10',
    });
    assert.equal(zsetSwitchModified.editingZsetMember, 'alice');
    assert.equal(zsetSwitchModified.zsetEditScore, '10');
    assert.deepEqual(zsetSwitchModified.detachedEdits, [
      { kind: 'zset', member: 'bob', score: '99.5' },
    ]);

    // Cleared score ('' or null from number input) -> switch detaches intentional ''
    const clearedAlice = { ...zsetSwitchModified, zsetEditScore: null };
    const zsetSwitchCleared = switchInlineRedisEdit(clearedAlice, zsetPreview, {
      kind: 'zset',
      member: 'bob',
      score: '20',
    });
    assert.deepEqual(zsetSwitchCleared.detachedEdits, [
      { kind: 'zset', member: 'bob', score: '99.5' },
      { kind: 'zset', member: 'alice', score: '' },
    ]);
  });
});
