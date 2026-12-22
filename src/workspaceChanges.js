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

export const DETACHED_REDIS_DRAFT_KEYS = [
  'detachedHashEditField',
  'detachedHashEditValue',
  'detachedListEditValue',
  'detachedZsetEditMember',
  'detachedZsetEditScore',
];

const DETACHED_REDIS_DRAFT_KEY_SET = new Set(DETACHED_REDIS_DRAFT_KEYS);

export function initialRedisValues(preview) {
  return {
    ttlDraft: preview?.ttlSeconds > 0 ? String(preview.ttlSeconds) : '',
    stringDraft: preview?.stringValue ?? '',
    hashNewField: '',
    hashNewValue: '',
    editingHashField: null,
    hashEditField: '',
    hashEditValue: '',
    detachedHashEditField: '',
    detachedHashEditValue: '',
    listNewValue: '',
    listPushPosition: 'tail',
    editingListIndex: null,
    listEditValue: '',
    detachedListEditValue: '',
    setNewMember: '',
    zsetNewMember: '',
    zsetNewScore: '',
    editingZsetMember: null,
    zsetEditScore: '',
    detachedZsetEditMember: '',
    detachedZsetEditScore: '',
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

function hasNonEmptyDraftText(value) {
  return value !== undefined && value !== null && String(value) !== '';
}

function detachHashEdit(draft) {
  const hasActiveTarget = draft.editingHashField !== null && draft.editingHashField !== undefined;
  const field = hasActiveTarget
    ? draft.hashEditField !== undefined
      ? draft.hashEditField
      : draft.editingHashField
    : undefined;
  const value = draft.hashEditValue;
  delete draft.editingHashField;
  delete draft.hashEditField;
  delete draft.hashEditValue;
  if (!hasActiveTarget) return;
  if (hasNonEmptyDraftText(field) || hasNonEmptyDraftText(value)) {
    delete draft.detachedHashEditField;
    delete draft.detachedHashEditValue;
    if (hasNonEmptyDraftText(field)) draft.detachedHashEditField = String(field);
    if (hasNonEmptyDraftText(value)) draft.detachedHashEditValue = String(value);
  }
}

function detachListEdit(draft) {
  const hasActiveTarget = draft.editingListIndex !== null && draft.editingListIndex !== undefined;
  const value = draft.listEditValue;
  delete draft.editingListIndex;
  delete draft.listEditValue;
  if (!hasActiveTarget) return;
  if (hasNonEmptyDraftText(value)) {
    draft.detachedListEditValue = String(value);
  }
}

function detachZsetEdit(draft) {
  const hasActiveTarget = draft.editingZsetMember !== null && draft.editingZsetMember !== undefined;
  const member = draft.editingZsetMember;
  const score = draft.zsetEditScore;
  delete draft.editingZsetMember;
  delete draft.zsetEditScore;
  if (!hasActiveTarget) return;
  if (hasNonEmptyDraftText(member) || hasNonEmptyDraftText(score)) {
    delete draft.detachedZsetEditMember;
    delete draft.detachedZsetEditScore;
    if (hasNonEmptyDraftText(member)) draft.detachedZsetEditMember = String(member);
    if (hasNonEmptyDraftText(score)) draft.detachedZsetEditScore = String(score);
  }
}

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
  { key: 'detachedHashEditField', labelKey: 'redis.preservedDraftField.detachedHashEditField' },
  { key: 'detachedHashEditValue', labelKey: 'redis.preservedDraftField.detachedHashEditValue' },
  { key: 'listNewValue', labelKey: 'redis.preservedDraftField.listNewValue' },
  { key: 'listPushPosition', labelKey: 'redis.preservedDraftField.listPushPosition' },
  { key: 'detachedListEditValue', labelKey: 'redis.preservedDraftField.detachedListEditValue' },
  { key: 'setNewMember', labelKey: 'redis.preservedDraftField.setNewMember' },
  { key: 'zsetNewMember', labelKey: 'redis.preservedDraftField.zsetNewMember' },
  { key: 'zsetNewScore', labelKey: 'redis.preservedDraftField.zsetNewScore' },
  { key: 'detachedZsetEditMember', labelKey: 'redis.preservedDraftField.detachedZsetEditMember' },
  { key: 'detachedZsetEditScore', labelKey: 'redis.preservedDraftField.detachedZsetEditScore' },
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

export function detachedRedisDraftEntries(draft) {
  return preservedRedisDraftEntries(draft).filter(entry => DETACHED_REDIS_DRAFT_KEY_SET.has(entry.key));
}

// A single complete edit can be saved from the close dialog. For ambiguous or incomplete
// forms (or when detached recovery edits exist), return to the tab so the user reviews them.
export function redisSaveInput(tab) {
  const d = tab.redisDraft;
  if (!d) return null;
  if (DETACHED_REDIS_DRAFT_KEYS.some(key => key in d)) return null;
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
