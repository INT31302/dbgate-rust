import { buildPgTableChangesInput } from './ipc.js';

export function hasChanges(tab) {
  if (!tab) return false;
  if (tab.type === 'pg-preview') {
    return Boolean(tab.stagedInserts.length || tab.stagedDeletes.length || Object.keys(tab.stagedUpdates).length);
  }
  return Boolean(tab.redisDraft);
}

export function pgChanges(tab) {
  return buildPgTableChangesInput(tab.tableData, tab.stagedUpdates, tab.stagedDeletes, tab.stagedInserts);
}

export function initialRedisValues(preview) {
  return {
    ttlDraft: preview?.ttlSeconds > 0 ? String(preview.ttlSeconds) : '',
    stringDraft: preview?.stringValue ?? '',
    hashNewField: '',
    hashNewValue: '',
    editingHashField: null,
    hashEditField: '',
    hashEditValue: '',
    listNewValue: '',
    listPushPosition: 'tail',
    editingListIndex: null,
    editingListOriginalValue: null,
    listEditValue: '',
    setNewMember: '',
    zsetNewMember: '',
    zsetNewScore: '',
    editingZsetMember: null,
    zsetEditScore: '',
    detachedEdits: [],
  };
}

function cloneDetachedEdit(item) {
  if (!item || typeof item !== 'object') return null;
  if (item.kind === 'list') {
    return {
      kind: 'list',
      value: item.value === undefined || item.value === null ? '' : String(item.value),
    };
  }
  if (item.kind === 'hash') {
    return {
      kind: 'hash',
      field: item.field === undefined || item.field === null ? '' : String(item.field),
      value: item.value === undefined || item.value === null ? '' : String(item.value),
    };
  }
  if (item.kind === 'zset') {
    return {
      kind: 'zset',
      member: item.member === undefined || item.member === null ? '' : String(item.member),
      score: item.score === undefined || item.score === null ? '' : String(item.score),
    };
  }
  return null;
}

function cloneDetachedEdits(list) {
  if (!Array.isArray(list)) return [];
  const out = [];
  for (const item of list) {
    const cloned = cloneDetachedEdit(item);
    if (cloned) out.push(cloned);
  }
  return out;
}

// Retain only inputs that differ from the server snapshot, including intentional empty strings
// on string values and active inline editors, plus any accumulated detached recovery edits.
export function redisChanges(values, preview) {
  const base = initialRedisValues(preview);
  const changes = {};
  const editingHash = values.editingHashField !== null && values.editingHashField !== undefined;
  const editingList = values.editingListIndex !== null && values.editingListIndex !== undefined;
  const editingZset = values.editingZsetMember !== null && values.editingZsetMember !== undefined;

  for (const key of Object.keys(base)) {
    if (key === 'detachedEdits') {
      const cloned = cloneDetachedEdits(values.detachedEdits);
      if (cloned.length > 0) changes.detachedEdits = cloned;
      continue;
    }
    if (key.startsWith('hashEdit')) {
      if (!editingHash) continue;
      changes[key] = values[key] === undefined || values[key] === null ? '' : String(values[key]);
      continue;
    }
    if (key === 'editingListOriginalValue') {
      if (!editingList) continue;
      if (values.editingListOriginalValue !== null && values.editingListOriginalValue !== undefined) {
        changes.editingListOriginalValue = String(values.editingListOriginalValue);
      }
      continue;
    }
    if (key === 'listEditValue') {
      if (!editingList) continue;
      changes.listEditValue =
        values.listEditValue === undefined || values.listEditValue === null ? '' : String(values.listEditValue);
      continue;
    }
    if (key === 'zsetEditScore') {
      if (!editingZset) continue;
      changes.zsetEditScore =
        values.zsetEditScore === undefined || values.zsetEditScore === null ? '' : String(values.zsetEditScore);
      continue;
    }
    if (key === 'listPushPosition' && !values.listNewValue) continue;
    const value = key === 'ttlDraft' ? String(values[key] ?? '') : values[key];
    if (value !== base[key]) changes[key] = value;
  }
  return Object.keys(changes).length ? changes : null;
}

const STALE_REDIS_POSITIONAL_KEYS = [
  'editingListIndex',
  'editingListOriginalValue',
  'listEditValue',
  'editingHashField',
  'hashEditField',
  'hashEditValue',
  'editingZsetMember',
  'zsetEditScore',
];

function appendDetachedEdit(draft, entry) {
  const existing = cloneDetachedEdits(draft.detachedEdits);
  draft.detachedEdits = [...existing, entry];
}

function detachHashEdit(draft) {
  const hasActiveTarget = draft.editingHashField !== null && draft.editingHashField !== undefined;
  const field = hasActiveTarget
    ? draft.hashEditField !== undefined && draft.hashEditField !== null
      ? draft.hashEditField
      : draft.editingHashField
    : undefined;
  const value = draft.hashEditValue;
  delete draft.editingHashField;
  delete draft.hashEditField;
  delete draft.hashEditValue;
  if (!hasActiveTarget) return;
  appendDetachedEdit(draft, {
    kind: 'hash',
    field: field === undefined || field === null ? '' : String(field),
    value: value === undefined || value === null ? '' : String(value),
  });
}

function detachListEdit(draft) {
  const hasActiveTarget = draft.editingListIndex !== null && draft.editingListIndex !== undefined;
  const value = draft.listEditValue;
  delete draft.editingListIndex;
  delete draft.editingListOriginalValue;
  delete draft.listEditValue;
  if (!hasActiveTarget) return;
  appendDetachedEdit(draft, {
    kind: 'list',
    value: value === undefined || value === null ? '' : String(value),
  });
}

export function detachRedisListDraft(draft) {
  if (!draft || typeof draft !== 'object') return null;
  const next = { ...draft };
  if ('detachedEdits' in next) {
    const cloned = cloneDetachedEdits(next.detachedEdits);
    if (cloned.length > 0) {
      next.detachedEdits = cloned;
    } else {
      delete next.detachedEdits;
    }
  }
  detachListEdit(next);
  return Object.keys(next).length ? next : null;
}

function detachZsetEdit(draft) {
  const hasActiveTarget = draft.editingZsetMember !== null && draft.editingZsetMember !== undefined;
  const member = draft.editingZsetMember;
  const score = draft.zsetEditScore;
  delete draft.editingZsetMember;
  delete draft.zsetEditScore;
  if (!hasActiveTarget) return;
  appendDetachedEdit(draft, {
    kind: 'zset',
    member: member === undefined || member === null ? '' : String(member),
    score: score === undefined || score === null ? '' : String(score),
  });
}

function isHashTargetInPreview(editingHashField, preview) {
  return (
    String(preview?.keyType || '').toLowerCase() === 'hash' &&
    Array.isArray(preview?.rows) &&
    preview.rows.some(row => (row?.[0] ?? '') === editingHashField)
  );
}

function isZsetTargetInPreview(editingZsetMember, preview) {
  return (
    String(preview?.keyType || '').toLowerCase() === 'zset' &&
    Array.isArray(preview?.rows) &&
    preview.rows.some(row => (row?.[0] ?? '') === editingZsetMember)
  );
}

function parseNonNegativeListIndex(raw) {
  if (typeof raw === 'number') {
    return Number.isInteger(raw) && raw >= 0 ? raw : null;
  }
  if (raw === null || raw === undefined) return null;
  const trimmed = String(raw).trim();
  if (!trimmed) return null;
  const parsed = Number(trimmed);
  return Number.isInteger(parsed) && parsed >= 0 ? parsed : null;
}

function findListRowValue(index, preview) {
  const targetIdx = parseNonNegativeListIndex(index);
  if (targetIdx === null) return { found: false };
  if (
    preview?.exists === false ||
    String(preview?.keyType || '').toLowerCase() !== 'list' ||
    !Array.isArray(preview?.rows)
  ) {
    return { found: false };
  }
  const row = preview.rows.find(entry => parseNonNegativeListIndex(entry?.[0]) === targetIdx);
  if (!row) return { found: false };
  return {
    found: true,
    value: row[1] === undefined || row[1] === null ? '' : String(row[1]),
  };
}

function findHashRowValue(field, preview) {
  if (
    field === null ||
    field === undefined ||
    preview?.exists === false ||
    String(preview?.keyType || '').toLowerCase() !== 'hash' ||
    !Array.isArray(preview?.rows)
  ) {
    return { found: false };
  }
  const row = preview.rows.find(entry => (entry?.[0] ?? '') === field);
  if (!row) return { found: false };
  return {
    found: true,
    value: row[1] === undefined || row[1] === null ? '' : String(row[1]),
  };
}

function findZsetRowScore(member, preview) {
  if (
    member === null ||
    member === undefined ||
    preview?.exists === false ||
    String(preview?.keyType || '').toLowerCase() !== 'zset' ||
    !Array.isArray(preview?.rows)
  ) {
    return { found: false };
  }
  const row = preview.rows.find(entry => (entry?.[0] ?? '') === member);
  if (!row) return { found: false };
  return {
    found: true,
    score: row[1] === undefined || row[1] === null ? '' : String(row[1]),
  };
}

export function switchInlineRedisEdit(values, preview, target) {
  const next = {
    ...values,
    detachedEdits: cloneDetachedEdits(values?.detachedEdits),
  };
  if (!target || typeof target !== 'object') return next;

  if (target.kind === 'list') {
    const activeIdx = values?.editingListIndex;
    const hasActive = activeIdx !== null && activeIdx !== undefined;
    if (hasActive && activeIdx === target.index) {
      return next;
    }
    if (hasActive) {
      const origVal =
        values.editingListOriginalValue !== null && values.editingListOriginalValue !== undefined
          ? String(values.editingListOriginalValue)
          : (findListRowValue(activeIdx, preview).value ?? '');
      const currentVal = String(values.listEditValue ?? '');
      if (currentVal !== origVal) {
        next.detachedEdits.push({ kind: 'list', value: currentVal });
      }
    }
    const nextVal = target.value === undefined || target.value === null ? '' : String(target.value);
    next.editingListIndex = target.index;
    next.editingListOriginalValue = nextVal;
    next.listEditValue = nextVal;
    return next;
  }

  if (target.kind === 'hash') {
    const activeField = values?.editingHashField;
    const hasActive = activeField !== null && activeField !== undefined;
    if (hasActive && activeField === target.field) {
      return next;
    }
    if (hasActive) {
      const origVal = findHashRowValue(activeField, preview).value;
      const currentField = String(values.hashEditField ?? '');
      const currentVal = String(values.hashEditValue ?? '');
      if (currentField !== String(activeField) || currentVal !== String(origVal ?? '')) {
        next.detachedEdits.push({
          kind: 'hash',
          field: String(values.hashEditField || activeField),
          value: currentVal,
        });
      }
    }
    const nextField = target.field === undefined || target.field === null ? '' : String(target.field);
    const nextVal = target.value === undefined || target.value === null ? '' : String(target.value);
    next.editingHashField = nextField;
    next.hashEditField = nextField;
    next.hashEditValue = nextVal;
    return next;
  }

  if (target.kind === 'zset') {
    const activeMember = values?.editingZsetMember;
    const hasActive = activeMember !== null && activeMember !== undefined;
    if (hasActive && activeMember === target.member) {
      return next;
    }
    if (hasActive) {
      const origScore = findZsetRowScore(activeMember, preview).score;
      const currentScore = String(values.zsetEditScore ?? '');
      if (currentScore !== String(origScore ?? '')) {
        next.detachedEdits.push({
          kind: 'zset',
          member: String(activeMember),
          score: currentScore,
        });
      }
    }
    const nextMember = target.member === undefined || target.member === null ? '' : String(target.member);
    const nextScore = target.score === undefined || target.score === null ? '' : String(target.score);
    next.editingZsetMember = nextMember;
    next.zsetEditScore = nextScore;
    return next;
  }

  return next;
}

export function hasActiveInlineEditTargetInPreview(draft, preview) {
  if (!draft || typeof draft !== 'object') return true;
  const hasHash = draft.editingHashField !== null && draft.editingHashField !== undefined;
  const hasZset = draft.editingZsetMember !== null && draft.editingZsetMember !== undefined;
  const hasList = draft.editingListIndex !== null && draft.editingListIndex !== undefined;
  if (!hasHash && !hasZset && !hasList) return true;
  if (!preview?.exists || !Array.isArray(preview.rows)) return false;
  if (hasHash && !isHashTargetInPreview(draft.editingHashField, preview)) return false;
  if (hasZset && !isZsetTargetInPreview(draft.editingZsetMember, preview)) return false;
  if (hasList) {
    const row = findListRowValue(draft.editingListIndex, preview);
    if (!row.found) return false;
    if (
      draft.editingListOriginalValue !== null &&
      draft.editingListOriginalValue !== undefined &&
      row.value !== String(draft.editingListOriginalValue)
    ) {
      return false;
    }
  }
  return true;
}

export function remainingRedisDraft(tab, input, preview) {
  if (!tab?.redisDraft) return null;
  const draft = { ...tab.redisDraft };
  if ('detachedEdits' in draft) {
    const cloned = cloneDetachedEdits(draft.detachedEdits);
    if (cloned.length > 0) {
      draft.detachedEdits = cloned;
    } else {
      delete draft.detachedEdits;
    }
  }
  const clear = {
    string_set: ['stringDraft'],
    set_ttl: ['ttlDraft'],
    hash_set: input?.editing
      ? ['editingHashField', 'hashEditField', 'hashEditValue']
      : ['hashNewField', 'hashNewValue'],
    list_set: ['editingListIndex', 'editingListOriginalValue', 'listEditValue'],
    list_push: ['listNewValue', 'listPushPosition'],
    set_add: ['setNewMember'],
    zset_add: input?.editing
      ? ['editingZsetMember', 'zsetEditScore']
      : ['zsetNewMember', 'zsetNewScore'],
  };
  for (const key of clear[input?.op] || []) delete draft[key];
  if (input?.op === 'list_push' && draft.editingListIndex !== null && draft.editingListIndex !== undefined) {
    detachListEdit(draft);
  }
  if (input?.op === 'hash_delete' && draft.editingHashField === input.field) {
    detachHashEdit(draft);
  }
  if (input?.op === 'zset_remove' && draft.editingZsetMember === input.member) {
    detachZsetEdit(draft);
  }
  if (preview === null || preview === undefined) {
    detachListEdit(draft);
    detachHashEdit(draft);
    detachZsetEdit(draft);
    for (const key of STALE_REDIS_POSITIONAL_KEYS) delete draft[key];
    return Object.keys(draft).length ? draft : null;
  }
  if (preview.exists && Array.isArray(preview.rows)) {
    if (
      draft.editingHashField !== null &&
      draft.editingHashField !== undefined &&
      !isHashTargetInPreview(draft.editingHashField, preview)
    ) {
      detachHashEdit(draft);
    }
    if (
      draft.editingZsetMember !== null &&
      draft.editingZsetMember !== undefined &&
      !isZsetTargetInPreview(draft.editingZsetMember, preview)
    ) {
      detachZsetEdit(draft);
    }
    if (draft.editingListIndex !== null && draft.editingListIndex !== undefined) {
      const reloadedListRow = findListRowValue(draft.editingListIndex, preview);
      const hasRecordedOriginal =
        draft.editingListOriginalValue !== null && draft.editingListOriginalValue !== undefined;
      const expectedOriginal = hasRecordedOriginal
        ? { found: true, value: String(draft.editingListOriginalValue) }
        : findListRowValue(draft.editingListIndex, tab?.keyPreview);
      if (
        !reloadedListRow.found ||
        (expectedOriginal.found && expectedOriginal.value !== reloadedListRow.value)
      ) {
        detachListEdit(draft);
      }
    }
  }
  return redisChanges({ ...initialRedisValues(preview), ...draft }, preview);
}

const PRESERVED_REDIS_DRAFT_FIELDS = [
  {
    key: 'stringDraft',
    labelKey: 'redis.preservedDraftField.stringDraft',
    allowEmpty: true,
    alwaysMultiline: true,
  },
  { key: 'ttlDraft', labelKey: 'redis.preservedDraftField.ttlDraft' },
  { key: 'hashNewField', labelKey: 'redis.preservedDraftField.hashNewField' },
  { key: 'hashNewValue', labelKey: 'redis.preservedDraftField.hashNewValue' },
  { key: 'listNewValue', labelKey: 'redis.preservedDraftField.listNewValue' },
  { key: 'listPushPosition', labelKey: 'redis.preservedDraftField.listPushPosition' },
  { key: 'setNewMember', labelKey: 'redis.preservedDraftField.setNewMember' },
  { key: 'zsetNewMember', labelKey: 'redis.preservedDraftField.zsetNewMember' },
  { key: 'zsetNewScore', labelKey: 'redis.preservedDraftField.zsetNewScore' },
];

export function detachedRedisDraftEntries(draft) {
  if (!draft || typeof draft !== 'object') return [];
  const items = cloneDetachedEdits(draft.detachedEdits);
  if (items.length === 0) return [];
  const multiple = items.length > 1;
  const entries = [];
  for (let idx = 0; idx < items.length; idx += 1) {
    const item = items[idx];
    const suffix = multiple ? { labelSuffix: `#${idx + 1}` } : {};
    if (item.kind === 'list') {
      entries.push({
        key: `detached_${idx}_list_value`,
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        ...suffix,
        value: item.value,
        multiline: item.value.includes('\n'),
      });
    } else if (item.kind === 'hash') {
      entries.push({
        key: `detached_${idx}_hash_field`,
        labelKey: 'redis.preservedDraftField.detachedHashEditField',
        ...suffix,
        value: item.field,
        multiline: item.field.includes('\n'),
      });
      entries.push({
        key: `detached_${idx}_hash_value`,
        labelKey: 'redis.preservedDraftField.detachedHashEditValue',
        ...suffix,
        value: item.value,
        multiline: item.value.includes('\n'),
      });
    } else if (item.kind === 'zset') {
      entries.push({
        key: `detached_${idx}_zset_member`,
        labelKey: 'redis.preservedDraftField.detachedZsetEditMember',
        ...suffix,
        value: item.member,
        multiline: item.member.includes('\n'),
      });
      entries.push({
        key: `detached_${idx}_zset_score`,
        labelKey: 'redis.preservedDraftField.detachedZsetEditScore',
        ...suffix,
        value: item.score,
        multiline: item.score.includes('\n'),
      });
    }
  }
  return entries;
}

export function preservedRedisDraftEntries(draft) {
  if (!draft || typeof draft !== 'object') return [];
  const entries = [];
  const seen = new Set();

  for (const field of PRESERVED_REDIS_DRAFT_FIELDS) {
    if (!Object.prototype.hasOwnProperty.call(draft, field.key)) continue;
    seen.add(field.key);
    const raw = draft[field.key];
    if (raw === null || raw === undefined) continue;
    const value = String(raw);
    if (!field.allowEmpty && value === '') continue;
    entries.push({
      key: field.key,
      labelKey: field.labelKey,
      value,
      multiline: Boolean(field.alwaysMultiline || value.includes('\n')),
    });
  }

  seen.add('detachedEdits');
  entries.push(...detachedRedisDraftEntries(draft));

  for (const key of Object.keys(draft)) {
    if (seen.has(key)) continue;
    const raw = draft[key];
    if (raw === null || raw === undefined) continue;
    const value = String(raw);
    if (value === '') continue;
    entries.push({
      key,
      labelKey: null,
      value,
      multiline: value.includes('\n'),
    });
  }

  return entries;
}

// A single complete edit can be saved from the close dialog. For ambiguous or incomplete
// forms (or when detached recovery edits exist), return to the tab so the user reviews them.
export function redisSaveInput(tab) {
  const d = tab.redisDraft;
  if (!d) return null;
  if (Array.isArray(d.detachedEdits) && d.detachedEdits.length > 0) return null;
  const ops = [];
  if ('stringDraft' in d) ops.push({ op: 'string_set', value: d.stringDraft });
  if ('ttlDraft' in d) {
    const ttlSeconds = Number(d.ttlDraft);
    if (!Number.isInteger(ttlSeconds) || ttlSeconds < 1) return null;
    ops.push({ op: 'set_ttl', ttlSeconds });
  }
  if (d.hashNewField || d.hashNewValue) {
    if (!d.hashNewField) return null;
    ops.push({ op: 'hash_set', field: d.hashNewField, value: d.hashNewValue ?? '' });
  }
  if ('editingHashField' in d) {
    if (!d.hashEditField) return null;
    ops.push({
      op: 'hash_set',
      field: d.hashEditField,
      value: d.hashEditValue ?? '',
      editing: true,
      ...(d.hashEditField !== d.editingHashField ? { originalField: d.editingHashField } : {}),
    });
  }
  if (d.listNewValue) ops.push({ op: 'list_push', value: d.listNewValue, position: d.listPushPosition || 'tail' });
  if ('editingListIndex' in d) {
    let expectedValue;
    if (d.editingListOriginalValue !== null && d.editingListOriginalValue !== undefined) {
      expectedValue = String(d.editingListOriginalValue);
    } else {
      const row = findListRowValue(d.editingListIndex, tab.keyPreview);
      if (row.found) expectedValue = row.value;
    }
    ops.push({
      op: 'list_set',
      index: d.editingListIndex,
      value: d.listEditValue ?? '',
      ...(expectedValue !== undefined ? { expectedValue } : {}),
    });
  }
  if (d.setNewMember) ops.push({ op: 'set_add', member: d.setNewMember });
  if (d.zsetNewMember || d.zsetNewScore) {
    if (!d.zsetNewMember || !String(d.zsetNewScore ?? '').trim() || !Number.isFinite(Number(d.zsetNewScore)))
      return null;
    ops.push({ op: 'zset_add', member: d.zsetNewMember, score: Number(d.zsetNewScore) });
  }
  if ('editingZsetMember' in d) {
    if (!String(d.zsetEditScore ?? '').trim() || !Number.isFinite(Number(d.zsetEditScore))) return null;
    ops.push({ op: 'zset_add', member: d.editingZsetMember, score: Number(d.zsetEditScore), editing: true });
  }
  return ops.length === 1 ? { ...ops[0], key: tab.key } : null;
}
