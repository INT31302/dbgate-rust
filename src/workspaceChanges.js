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
    listEditValue: '',
    setNewMember: '',
    zsetNewMember: '',
    zsetNewScore: '',
    editingZsetMember: null,
    zsetEditScore: '',
  };
}

// Retain only inputs that differ from the server snapshot, including an intentionally empty string.
export function redisChanges(values, preview) {
  const base = initialRedisValues(preview);
  const changes = {};
  for (const key of Object.keys(base)) {
    if (key.startsWith('hashEdit') && values.editingHashField === null) continue;
    if (key === 'listEditValue' && values.editingListIndex === null) continue;
    if (key === 'zsetEditScore' && values.editingZsetMember === null) continue;
    if (key === 'listPushPosition' && !values.listNewValue) continue;
    const value = key === 'ttlDraft' ? String(values[key] ?? '') : values[key];
    if (value !== base[key]) changes[key] = value;
  }
  return Object.keys(changes).length ? changes : null;
}

const STALE_REDIS_POSITIONAL_KEYS = [
  'editingListIndex',
  'listEditValue',
  'editingHashField',
  'hashEditField',
  'hashEditValue',
  'editingZsetMember',
  'zsetEditScore',
];

export function remainingRedisDraft(tab, input, preview) {
  if (!tab?.redisDraft) return null;
  const draft = { ...tab.redisDraft };
  const clear = {
    string_set: ['stringDraft'],
    set_ttl: ['ttlDraft'],
    hash_set: input?.editing
      ? ['editingHashField', 'hashEditField', 'hashEditValue']
      : ['hashNewField', 'hashNewValue'],
    list_set: ['editingListIndex', 'listEditValue'],
    list_push: ['listNewValue', 'listPushPosition', 'editingListIndex', 'listEditValue'],
    set_add: ['setNewMember'],
    zset_add: input?.editing
      ? ['editingZsetMember', 'zsetEditScore']
      : ['zsetNewMember', 'zsetNewScore'],
  };
  for (const key of clear[input?.op] || []) delete draft[key];
  if (input?.op === 'hash_delete' && draft.editingHashField === input.field) {
    delete draft.editingHashField;
    delete draft.hashEditField;
    delete draft.hashEditValue;
  }
  if (input?.op === 'zset_remove' && draft.editingZsetMember === input.member) {
    delete draft.editingZsetMember;
    delete draft.zsetEditScore;
  }
  if (preview === null || preview === undefined) {
    for (const key of STALE_REDIS_POSITIONAL_KEYS) delete draft[key];
    return Object.keys(draft).length ? draft : null;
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
// forms, return to the tab so that the user chooses which operation to submit.
export function redisSaveInput(tab) {
  const d = tab.redisDraft;
  if (!d) return null;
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
  if ('editingListIndex' in d) ops.push({ op: 'list_set', index: d.editingListIndex, value: d.listEditValue ?? '' });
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
