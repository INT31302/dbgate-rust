import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import {
  hasChanges,
  initialRedisValues,
  pgChanges,
  redisChanges,
  redisSaveInput,
  remainingRedisDraft,
} from '../../src/workspaceChanges.js';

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

  test('initialRedisValues seeds TTL and string snapshot cleanly', () => {
    const init = initialRedisValues(samplePreview);
    assert.equal(init.ttlDraft, '300');
    assert.equal(init.stringDraft, '안녕하세요');
    assert.equal(init.listPushPosition, 'tail');
    assert.equal(init.editingHashField, null);

    const noExpiry = initialRedisValues({ ttlSeconds: -1, stringValue: '' });
    assert.equal(noExpiry.ttlDraft, '');
    assert.equal(noExpiry.stringDraft, '');

    const empty = initialRedisValues(null);
    assert.equal(empty.ttlDraft, '');
    assert.equal(empty.stringDraft, '');
  });

  test('redisChanges returns null when unchanged and preserves intentional empty-string edits', () => {
    const base = initialRedisValues(samplePreview);
    assert.equal(redisChanges(base, samplePreview), null);

    // Clearing stringValue to '' MUST be retained as a real dirty change
    assert.deepEqual(redisChanges({ ...base, stringDraft: '' }, samplePreview), {
      stringDraft: '',
    });

    // Editing fields for inactive inline editors and listPushPosition without listNewValue are ignored
    assert.equal(
      redisChanges(
        {
          ...base,
          hashEditField: 'stale',
          hashEditValue: 'stale',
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

    // list_push clears both new push inputs and stale list index editing state on normal reload
    const listTab = {
      key: 'queue:jobs',
      redisDraft: {
        listNewValue: 'job-new',
        listPushPosition: 'head',
        editingListIndex: 0,
        listEditValue: 'edited-zero',
      },
    };
    assert.equal(
      remainingRedisDraft(
        listTab,
        { op: 'list_push', value: 'job-new', position: 'head' },
        { ttlSeconds: -1, stringValue: null },
      ),
      null,
    );

    // hash_delete clears inline edit state when deleting the currently edited field,
    // without disturbing an edit on another field or a new-field draft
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
    assert.deepEqual(
      remainingRedisDraft(hashDeleteTab, { op: 'hash_delete', field: 'name' }, samplePreview),
      { hashNewField: 'extra', hashNewValue: 'val' },
    );
    assert.deepEqual(
      remainingRedisDraft(hashDeleteTab, { op: 'hash_delete', field: 'other' }, samplePreview),
      hashDeleteTab.redisDraft,
    );
  });

  test('remainingRedisDraft handles write-success + reload-failure (preview === null) safely', () => {
    // 1. LPUSH write committed + reload failed -> clears listNewValue, listPushPosition, AND editingListIndex
    const listTab = {
      key: 'queue:jobs',
      redisDraft: {
        listNewValue: 'new-head',
        listPushPosition: 'head',
        editingListIndex: 0,
        listEditValue: 'stale-item',
      },
    };
    assert.equal(
      remainingRedisDraft(listTab, { op: 'list_push', value: 'new-head', position: 'head' }, null),
      null,
    );

    // 2. set_ttl write committed + reload failed -> clears ttlDraft & all positional targets,
    //    preserves unrelated stringDraft (including intentional empty string '')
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
    assert.deepEqual(preservedText, { stringDraft: 'unsaved text' });
    assert.equal(hasChanges({ type: 'redis-key', keyPreview: null, redisDraft: preservedText }), true);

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

    // List push & set
    assert.deepEqual(
      redisSaveInput({ key: 'k:l', redisDraft: { listNewValue: 'item', listPushPosition: 'head' } }),
      { op: 'list_push', value: 'item', position: 'head', key: 'k:l' },
    );
    assert.deepEqual(
      redisSaveInput({ key: 'k:l', redisDraft: { editingListIndex: 2, listEditValue: '수정' } }),
      { op: 'list_set', index: 2, value: '수정', key: 'k:l' },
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
  });
});
