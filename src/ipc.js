import { get } from 'svelte/store';
import { locale, t } from './i18n.js';
import {
  detachRedisListDraft,
  hasActiveInlineEditTargetInPreview,
  remainingRedisDraft,
} from './workspaceChanges.js';

export const DEFAULT_PG_SQL = 'SELECT current_database(), current_user, version();';
export const DEFAULT_REDIS_CMD = 'PING';
export const REDIS_LIST_ITEM_CHANGED_CODE = 'REDIS_LIST_ITEM_CHANGED';

export const ERROR_KINDS = new Set([
  'validation',
  'auth',
  'tls_certificate',
  'tls_connection',
  'connection_closed',
  'timeout',
  'sql',
  'connection',
  'ssh_auth',
  'ssh_host_key',
  'ssh_connection',
  'redis_command',
]);

export function errorLabel(kind, lang = get(locale)) {
  const normalized = ERROR_KINDS.has(kind) ? kind : 'connection';
  return t(lang, `error.${normalized}`);
}

export function formatErrorCode(error, engine = 'postgres') {
  if (!error || !error.code) return '';
  if (engine === 'redis' || error.kind === 'redis_command') {
    return error.code;
  }
  return `SQLSTATE ${error.code}`;
}

export function isLocalHost(value) {
  const normalized = String(value || '')
    .trim()
    .toLowerCase()
    .replace(/\.$/, '');
  return (
    normalized === '' ||
    normalized === 'localhost' ||
    normalized === '127.0.0.1' ||
    normalized === '::1' ||
    normalized === '[::1]'
  );
}

export function isMacPlatform() {
  if (typeof navigator === 'undefined') return false;
  return /mac/i.test(navigator.platform || navigator.userAgent || '');
}

export function quoteIdent(name) {
  return '"' + String(name).replaceAll('"', '""') + '"';
}

export function sanitizeErrorMessage(raw, lang = get(locale)) {
  const text = String(raw || '').trim();
  if (!text) return t(lang, 'app.unexpectedError');
  return text
    .replace(
      /(?:postgres(?:ql)?|rediss?):\/\/(?:[^\s'"`<>]*@[^\s'"`<>]*|[a-z0-9_~:@/\[%-][^\s'"`<>]*|\?[^\s'"`<>)\]}.,;:][^\s'"`<>]*|\.[a-z0-9][^\s'"`<>]*)/gi,
      t(lang, 'app.redactedUri'),
    )
    .replace(
      /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g,
      t(lang, 'app.redactedKey'),
    );
}

export function ensurePgDatabases(list, currentDb) {
  const out = [];
  const seen = new Set();
  for (const db of list || []) {
    if (typeof db === 'string' && db && !seen.has(db)) {
      seen.add(db);
      out.push(db);
    }
  }
  if (currentDb && !seen.has(currentDb)) {
    out.unshift(currentDb);
  }
  return out;
}

export function ensureRedisDatabases(list, currentDb) {
  const set = new Set();
  for (const item of list || []) {
    const n = Number(item);
    if (Number.isInteger(n) && n >= 0) set.add(n);
  }
  const cur = Number(currentDb);
  if (Number.isInteger(cur) && cur >= 0) set.add(cur);
  return Array.from(set).sort((a, b) => a - b);
}

export function normalizeError(err, command, engine = 'postgres', lang = get(locale)) {
  let payload = err;
  if (typeof payload === 'string') {
    const trimmed = payload.trim();
    if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
      try {
        payload = JSON.parse(trimmed);
      } catch {
        // Treat as plain string below.
      }
    }
  }

  if (
    payload &&
    typeof payload === 'object' &&
    typeof payload.kind === 'string' &&
    typeof payload.message === 'string'
  ) {
    const kind = ERROR_KINDS.has(payload.kind) ? payload.kind : 'connection';
    const code = typeof payload.code === 'string' && payload.code.trim() ? payload.code.trim() : null;
    return {
      kind,
      code,
      message: sanitizeErrorMessage(payload.message, lang),
      disconnected: Boolean(payload.disconnected),
    };
  }

  const rawMessage = payload instanceof Error ? payload.message : String(payload || '');
  const message = sanitizeErrorMessage(rawMessage, lang);
  const lower = message.toLowerCase();

  const isConnectCmd =
    command === 'connect' || command === 'connect_saved_connection' || command === 'test_connection';
  const isLocalCmd =
    command === 'pick_ssl_file' ||
    command === 'pick_ssh_private_key' ||
    command === 'save_text_file' ||
    command === 'list_saved_connections' ||
    command === 'list_workspace_layout' ||
    command === 'save_connection' ||
    command === 'delete_saved_connection' ||
    command === 'save_connection_folder' ||
    command === 'delete_connection_folder' ||
    command === 'reorder_connections' ||
    command === 'get_app_version' ||
    command === 'check_for_update' ||
    command === 'install_update' ||
    command === 'restart_app';

  let kind = isConnectCmd
    ? 'connection'
    : isLocalCmd
      ? 'validation'
      : engine === 'redis'
        ? 'redis_command'
        : 'sql';
  let disconnected = isConnectCmd;
  if (message === t('en', 'app.desktopOnly') || message === t('ko', 'app.desktopOnly')) {
    kind = 'validation';
    disconnected = false;
  } else if (lower.includes('host key') || message.includes('호스트 키')) {
    kind = 'ssh_host_key';
    disconnected = true;
  } else if (
    lower.includes('ssh') &&
    (lower.includes('auth') ||
      lower.includes('passphrase') ||
      lower.includes('key') ||
      message.includes('인증') ||
      message.includes('개인 키'))
  ) {
    kind = 'ssh_auth';
    disconnected = true;
  } else if (lower.includes('ssh') || lower.includes('tunnel') || message.includes('터널')) {
    kind = 'ssh_connection';
    disconnected = true;
  } else if (lower.includes('timed out') || lower.includes('timeout') || message.includes('시간 초과')) {
    kind = 'timeout';
    disconnected = true;
  } else if (
    lower.includes('closed') ||
    lower.includes('not connected') ||
    lower.includes('terminated') ||
    message.includes('종료') ||
    message.includes('끊어')
  ) {
    kind = 'connection_closed';
    disconnected = true;
  } else if (lower.includes('certificate') || message.includes('인증서')) {
    kind = 'tls_certificate';
    disconnected = true;
  } else if (lower.includes('tls') || lower.includes('ssl')) {
    kind = 'tls_connection';
    disconnected = true;
  } else if (
    isConnectCmd &&
    (lower.includes('authentication') ||
      lower.includes('password') ||
      lower.includes('wrongpass') ||
      lower.includes('noauth') ||
      message.includes('인증') ||
      message.includes('비밀번호'))
  ) {
    kind = 'auth';
    disconnected = true;
  }

  return {
    kind,
    code: null,
    message,
    disconnected,
  };
}

export async function invokeTauri(command, args) {
  if (!window.__TAURI__ || !window.__TAURI__.core || typeof window.__TAURI__.core.invoke !== 'function') {
    throw new Error(t(get(locale), 'app.desktopOnly'));
  }
  return await window.__TAURI__.core.invoke(command, args);
}

export async function redisScan(connectionId, options = {}) {
  const { pattern, cursor, count, expectedDb } = options || {};
  const args = { connectionId };
  if (pattern !== undefined) args.pattern = pattern;
  if (cursor !== undefined) args.cursor = cursor;
  if (count !== undefined) args.count = count;
  if (expectedDb !== undefined && expectedDb !== null) {
    args.expectedDb = expectedDb;
  }
  return await invokeTauri('redis_scan', args);
}

export async function redisGet(connectionId, key, expectedDb = undefined) {
  const args = { connectionId, key };
  if (expectedDb !== undefined && expectedDb !== null) {
    args.expectedDb = expectedDb;
  }
  return await invokeTauri('redis_get', args);
}

export async function redisMutateKey(connectionId, input, expectedDb = undefined) {
  const args = { connectionId, input };
  if (expectedDb !== undefined && expectedDb !== null) {
    args.expectedDb = expectedDb;
  }
  return await invokeTauri('redis_mutate_key', args);
}

export async function redisExecute(connectionId, command, expectedDb = undefined) {
  const args = { connectionId, command };
  if (expectedDb !== undefined && expectedDb !== null) {
    args.expectedDb = expectedDb;
  }
  return await invokeTauri('redis_execute', args);
}

export async function redisCurrentDb(connectionId) {
  return await invokeTauri('redis_current_db', { connectionId });
}

function tokenizeRedisCommandLine(line) {
  const tokens = [];
  let current = '';
  let inToken = false;
  let quote = null;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (quote !== null) {
      if (ch === quote) {
        quote = null;
      } else if (quote === '"' && ch === '\\') {
        if (i + 1 >= line.length) return null;
        const escaped = line[++i];
        if (escaped === 'n') current += '\n';
        else if (escaped === 'r') current += '\r';
        else if (escaped === 't') current += '\t';
        else if (escaped === '"') current += '"';
        else if (escaped === '\\') current += '\\';
        else current += '\\' + escaped;
      } else {
        current += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      inToken = true;
    } else if (/\s/.test(ch)) {
      if (inToken) {
        tokens.push(current);
        current = '';
        inToken = false;
      }
    } else if (ch === '\\') {
      inToken = true;
      if (i + 1 < line.length) {
        current += line[++i];
      }
    } else {
      inToken = true;
      current += ch;
    }
  }
  if (quote !== null) return null;
  if (inToken) tokens.push(current);
  return tokens;
}

export function scriptMayChangeRedisDb(script) {
  const lines = String(script || '').split(/\r?\n/);
  for (const rawLine of lines) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#') || trimmed.startsWith('//')) continue;
    const tokens = tokenizeRedisCommandLine(trimmed);
    if (!tokens || tokens.length === 0) continue;
    const cmd = tokens[0].toUpperCase();
    if (cmd === 'SELECT' || cmd === 'RESET') {
      return true;
    }
  }
  return false;
}

export function shouldReconcileRedisDbOnConsoleError(err) {
  return Boolean(err && !err.disconnected);
}

export function isEditableRedisStringPreview(preview) {
  return Boolean(
    preview?.exists &&
      String(preview.keyType || '').toLowerCase() === 'string' &&
      !preview.truncated &&
      !preview.isBinary,
  );
}

export function isRedisDraftCompatibleWithPreview(draft, preview) {
  if (!draft || typeof draft !== 'object' || Object.keys(draft).length === 0) {
    return true;
  }
  if (!preview?.exists) {
    return false;
  }
  const keyType = String(preview.keyType || '').toLowerCase();
  if ('stringDraft' in draft && !isEditableRedisStringPreview(preview)) {
    return false;
  }
  if (
    ('hashNewField' in draft ||
      'hashNewValue' in draft ||
      'editingHashField' in draft ||
      'hashEditField' in draft ||
      'hashEditValue' in draft) &&
    keyType !== 'hash'
  ) {
    return false;
  }
  if (
    ('listNewValue' in draft ||
      'listPushPosition' in draft ||
      'editingListIndex' in draft ||
      'editingListOriginalValue' in draft ||
      'listEditValue' in draft) &&
    keyType !== 'list'
  ) {
    return false;
  }
  if ('setNewMember' in draft && keyType !== 'set') {
    return false;
  }
  if (
    ('zsetNewMember' in draft ||
      'zsetNewScore' in draft ||
      'editingZsetMember' in draft ||
      'zsetEditScore' in draft) &&
    keyType !== 'zset'
  ) {
    return false;
  }
  if (Array.isArray(draft.detachedEdits)) {
    for (const item of draft.detachedEdits) {
      if (!item || typeof item !== 'object') continue;
      if (item.kind === 'hash' && keyType !== 'hash') return false;
      if (item.kind === 'list' && keyType !== 'list') return false;
      if (item.kind === 'zset' && keyType !== 'zset') return false;
    }
  }
  return true;
}

function formatIncompatibleReloadMessage(draft, preview, lang) {
  if (!preview?.exists) {
    return t(lang, 'redis.reloadDraftKeyMissing');
  }
  const keyType = String(preview.keyType || '').toLowerCase();
  if (draft && 'stringDraft' in draft && keyType === 'string') {
    if (preview.isBinary) {
      return t(lang, 'redis.reloadDraftKeyBinary');
    }
    if (preview.truncated) {
      return t(lang, 'redis.reloadDraftKeyTruncated');
    }
  }
  return t(lang, 'redis.reloadDraftKeyTypeChanged', {
    keyType: preview.keyType || 'unknown',
  });
}

export function applyRedisMutationOutcome(
  tab,
  input,
  outcome,
  {
    normalizeError: normalizeErr = normalizeError,
    lang = get(locale),
    elapsed = 0,
    now = Date.now(),
  } = {},
) {
  const preview = outcome?.preview ?? null;
  const rawReloadError = outcome?.reloadError ?? null;
  if (preview && !rawReloadError) {
    const rawRemaining = remainingRedisDraft(tab, input, null);
    if (rawRemaining && !isRedisDraftCompatibleWithPreview(rawRemaining, preview)) {
      const recoveryError = {
        kind: 'redis_command',
        code: null,
        message: formatIncompatibleReloadMessage(rawRemaining, preview, lang),
        disconnected: false,
      };
      return {
        reloaded: false,
        previewUpdated: true,
        preview,
        tabPatch: {
          busy: '',
          elapsed,
          keyPreview: null,
          error: recoveryError,
          redisDraft: rawRemaining,
          saveMessage: null,
        },
        reloadError: null,
        sessionLost: false,
        shouldReconcileDb: false,
      };
    }

    return {
      reloaded: true,
      previewUpdated: true,
      preview,
      tabPatch: {
        busy: '',
        elapsed,
        keyPreview: preview,
        error: null,
        redisDraft: remainingRedisDraft(tab, input, preview),
        saveMessage: { op: input?.op, at: now },
      },
      reloadError: null,
      sessionLost: false,
      shouldReconcileDb: false,
    };
  }

  const normalized = rawReloadError
    ? normalizeErr(rawReloadError, 'redis_get', 'redis', lang)
    : {
        kind: 'redis_command',
        code: null,
        message: '',
        disconnected: false,
      };
  const reloadError = {
    ...normalized,
    message: rawReloadError
      ? t(lang, 'redis.mutateReloadFailed', { message: normalized.message })
      : t(lang, 'redis.mutateReloadMissing'),
  };
  const sessionLost = Boolean(reloadError.disconnected);
  return {
    reloaded: false,
    previewUpdated: false,
    preview: null,
    tabPatch: {
      busy: '',
      elapsed,
      keyPreview: null,
      error: reloadError,
      redisDraft: remainingRedisDraft(tab, input, null),
      saveMessage: null,
    },
    reloadError,
    sessionLost,
    shouldReconcileDb: !sessionLost && reloadError.kind === 'validation',
  };
}

export function applyRedisMutationError(tab, input, err) {
  if (input?.op === 'list_set' && err?.code === REDIS_LIST_ITEM_CHANGED_CODE) {
    const currentDraft = tab?.redisDraft;
    const hasActiveListEdit =
      currentDraft &&
      currentDraft.editingListIndex !== null &&
      currentDraft.editingListIndex !== undefined;
    const sourceDraft = hasActiveListEdit
      ? currentDraft
      : input && 'value' in input
        ? {
            ...(currentDraft && typeof currentDraft === 'object' ? currentDraft : {}),
            editingListIndex: input.index ?? 0,
            listEditValue: input.value ?? '',
          }
        : currentDraft;
    const nextDraft = detachRedisListDraft(sourceDraft);
    return {
      tabPatch: { busy: '', error: err, redisDraft: nextDraft },
      detached: true,
    };
  }
  return {
    tabPatch: { busy: '', error: err },
    detached: false,
  };
}

export function reconcileRedisDbChange(
  session,
  workTabs,
  nextDb,
  { originConsoleTabId = null, preserveError = null, hasTabChanges = () => false } = {},
) {
  const targetDb = Number(nextDb);
  if (
    !session ||
    session.engine !== 'redis' ||
    !Number.isInteger(targetDb) ||
    targetDb < 0 ||
    session.info?.db === targetDb
  ) {
    return { changed: false, session, workTabs };
  }

  const nextSession = {
    ...session,
    info: { ...session.info, db: targetDb, dbSize: 0, dbSizeKnown: false },
    databases: ensureRedisDatabases(session.databases, targetDb),
    keys: [],
    cursor: 0,
    hasMore: false,
    pattern: '*',
    typeFilter: 'all',
    restoreDatabase: String(targetDb),
    busy: session.busy === 'scan' ? '' : session.busy,
    scanSeq: (session.scanSeq || 0) + 1,
    error: preserveError ?? null,
  };

  const nextTabs = [];
  for (const tab of workTabs || []) {
    if (tab.connectionId !== session.id) {
      nextTabs.push(tab);
      continue;
    }
    if (tab.type === 'redis-key' && tab.db !== targetDb) {
      if (!hasTabChanges(tab)) {
        continue;
      }
      // Keep dirty old-DB key tabs so unsaved drafts are not silently lost,
      // while preserving original tab.db and clearing stale save banners/errors.
      nextTabs.push({
        ...tab,
        saveMessage: null,
        error: null,
      });
      continue;
    }
    if (tab.type === 'redis-console' && tab.id !== originConsoleTabId) {
      nextTabs.push({
        ...tab,
        commandResult: null,
        elapsed: 0,
        sourceMeta: null,
        columnWidths: {},
        columnSignature: '',
        error: null,
      });
      continue;
    }
    nextTabs.push(tab);
  }

  return { changed: true, session: nextSession, workTabs: nextTabs };
}

export function isSameReconnectTarget(priorSession, incomingResponse) {
  if (
    !priorSession ||
    !incomingResponse ||
    priorSession.engine !== incomingResponse.engine ||
    !priorSession.info ||
    !incomingResponse.info
  ) {
    return false;
  }
  if (incomingResponse.engine === 'postgres') {
    return (
      priorSession.info.host === incomingResponse.info.host &&
      priorSession.info.port === incomingResponse.info.port &&
      priorSession.info.database === incomingResponse.info.database
    );
  }
  return (
    priorSession.info.host === incomingResponse.info.host &&
    priorSession.info.port === incomingResponse.info.port &&
    priorSession.info.db === incomingResponse.info.db
  );
}

export function findTabsDroppedOnReconnect(priorSession, incomingResponse, workTabs) {
  if (!priorSession || !incomingResponse || priorSession.engine !== incomingResponse.engine) {
    return [];
  }
  const priorTabs = (workTabs || []).filter(tab => tab && tab.connectionId === priorSession.id);
  if (priorTabs.length === 0) {
    return [];
  }
  if (!isSameReconnectTarget(priorSession, incomingResponse)) {
    return priorTabs;
  }
  const incomingInfo = incomingResponse.info;
  return priorTabs.filter(tab => {
    if (tab.type === 'pg-preview') {
      return tab.database !== incomingInfo?.database;
    }
    if (tab.type === 'redis-key') {
      return tab.db !== incomingInfo?.db;
    }
    return false;
  });
}

export function tabDatabaseLabel(tab, owner) {
  if (tab?.type === 'redis-key' && Number.isInteger(tab.db) && tab.db >= 0) {
    return `db${tab.db}`;
  }
  if (tab?.type === 'pg-preview' && typeof tab.database === 'string' && tab.database) {
    return tab.database;
  }
  if (!owner) return '';
  return owner.engine === 'redis' ? `db${owner.info?.db ?? 0}` : owner.info?.database || '';
}

export function canSaveGuardedTab(tab, owner, hasSaveInput) {
  if (!tab || !owner) return false;
  return (
    Boolean(hasSaveInput) &&
    !owner.sessionLost &&
    !(
      tab.type === 'redis-key' &&
      (tab.db !== owner.info?.db ||
        !tab.keyPreview?.exists ||
        !isRedisDraftCompatibleWithPreview(tab.redisDraft, tab.keyPreview) ||
        !hasActiveInlineEditTargetInPreview(tab.redisDraft, tab.keyPreview))
    ) &&
    !(tab.type === 'pg-preview' && tab.database !== owner.info?.database)
  );
}

export function migrateTabsOnReconnect(priorSession, incomingResponse, workTabs) {
  const tabs = Array.isArray(workTabs) ? workTabs : [];
  if (!priorSession || !incomingResponse || priorSession.engine !== incomingResponse.engine) {
    return { migrated: [...tabs], firstMigratedId: null };
  }
  const oldId = priorSession.id;
  const nextId = incomingResponse.connectionId;
  const sameTarget = isSameReconnectTarget(priorSession, incomingResponse);
  const incomingInfo = incomingResponse.info;
  const migrated = [];
  let firstMigratedId = null;

  for (const tab of tabs) {
    if (!tab || tab.connectionId !== oldId) {
      migrated.push(tab);
      continue;
    }
    if (tab.type === 'pg-preview' && (!sameTarget || tab.database !== incomingInfo?.database)) {
      continue;
    }
    if (tab.type === 'redis-key' && (!sameTarget || tab.db !== incomingInfo?.db)) {
      continue;
    }
    const staleResultReset = !sameTarget
      ? tab.type === 'pg-query'
        ? { result: null, elapsed: 0, sourceMeta: null }
        : tab.type === 'redis-console'
          ? { commandResult: null, elapsed: 0, sourceMeta: null }
          : {}
      : {};
    const nextTab = {
      ...tab,
      ...staleResultReset,
      connectionId: nextId,
      busy: '',
      error: null,
      ...(tab.type === 'pg-preview' ? { dataError: null, ddlError: null } : {}),
    };
    if (!firstMigratedId) firstMigratedId = nextTab.id;
    migrated.push(nextTab);
  }

  return { migrated, firstMigratedId };
}

export function formatSslModeBadge(selectedMode, lang = get(locale)) {
  if (
    selectedMode === 'require' ||
    selectedMode === 'verify-full' ||
    selectedMode === 'verify-ca' ||
    selectedMode === 'prefer' ||
    selectedMode === 'disable'
  ) {
    return t(lang, `sslMode.badge.${selectedMode}`);
  }
  return t(lang, 'sslMode.badge.other', { mode: selectedMode || 'unknown' });
}

export function sslModeTitle(selectedMode, sslActive, lang = get(locale)) {
  if (selectedMode === 'verify-full') return t(lang, 'sslMode.title.verify-full');
  if (selectedMode === 'verify-ca') return t(lang, 'sslMode.title.verify-ca');
  if (selectedMode === 'require') return t(lang, 'sslMode.title.require');
  if (selectedMode === 'prefer') {
    return t(lang, sslActive ? 'sslMode.title.preferTls' : 'sslMode.title.preferPlain');
  }
  if (selectedMode === 'disable') return t(lang, 'sslMode.title.disable');
  return t(lang, 'sslMode.title.other', { mode: selectedMode || 'unknown' });
}

export function sslCertIndicators(sslCerts, caVerified = true) {
  const hasCa = Boolean(caVerified && sslCerts?.caCertPath);
  const hasMtls = Boolean(sslCerts?.clientCertPath && sslCerts?.clientKeyPath);
  return { hasCa, hasMtls };
}

export function formatSslCertTag(sslCerts, caVerified = true) {
  const { hasCa, hasMtls } = sslCertIndicators(sslCerts, caVerified);
  if (hasCa && hasMtls) return 'CA · mTLS';
  if (hasMtls) return 'mTLS';
  if (hasCa) return 'CA';
  return '';
}

export function sslCertSummaryTooltip(sslCerts, caVerified = true, lang = get(locale)) {
  const { hasCa, hasMtls } = sslCertIndicators(sslCerts, caVerified);
  const parts = [];
  if (hasCa) parts.push(t(lang, 'tls.certCaDetail', { path: sslCerts.caCertPath }));
  if (hasMtls) parts.push(t(lang, 'tls.certMtlsDetail', { cert: sslCerts.clientCertPath }));
  return parts.join(' · ');
}

export function tlsStatusTooltip(tlsActive, sslCerts, caVerified = true, lang = get(locale)) {
  const base = t(lang, tlsActive ? 'tls.activeTitle' : 'tls.plainTitle');
  if (!tlsActive) return base;
  const detail = sslCertSummaryTooltip(sslCerts, caVerified, lang);
  return detail ? `${base} (${detail})` : base;
}

export function formatTtl(ttlSeconds, lang = get(locale)) {
  if (ttlSeconds === null || ttlSeconds === undefined || ttlSeconds < 0) return t(lang, 'ttl.noExpiry');
  const secs = Math.floor(Number(ttlSeconds));
  if (!Number.isFinite(secs) || secs < 0) return t(lang, 'ttl.noExpiry');
  if (secs < 60) return t(lang, 'ttl.seconds', { s: secs });
  if (secs < 3600) {
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return s > 0 ? t(lang, 'ttl.minutesSeconds', { m, s }) : t(lang, 'ttl.minutes', { m });
  }
  if (secs < 86400) {
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    return m > 0 ? t(lang, 'ttl.hoursMinutes', { h, m }) : t(lang, 'ttl.hours', { h });
  }
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  return h > 0 ? t(lang, 'ttl.daysHours', { d, h }) : t(lang, 'ttl.days', { d });
}

export function formatTtlShort(ttlSeconds, lang = get(locale)) {
  if (ttlSeconds === null || ttlSeconds === undefined || ttlSeconds < 0) return '∞';
  const secs = Math.floor(Number(ttlSeconds));
  if (!Number.isFinite(secs) || secs < 0) return '∞';
  if (secs < 60) return t(lang, 'ttl.shortSeconds', { s: secs });
  if (secs < 3600) return t(lang, 'ttl.shortMinutes', { m: Math.floor(secs / 60) });
  if (secs < 86400) return t(lang, 'ttl.shortHours', { h: Math.floor(secs / 3600) });
  return t(lang, 'ttl.shortDays', { d: Math.floor(secs / 86400) });
}

export function buildPgTableChangesInput(tableData, stagedUpdates, stagedDeletes, stagedInserts) {
  if (!tableData) {
    return { schema: '', name: '', identityMode: 'none', inserts: [], updates: [], deletes: [] };
  }
  const columns = tableData.columns || [];
  const rowById = new Map((tableData.rows || []).map(r => [r.rowId, r]));
  const colIndexByName = new Map(columns.map((c, idx) => [c.name, idx]));
  const editableColNames = new Set(columns.filter(c => c.editable).map(c => c.name));
  const deleteSet = new Set(stagedDeletes || []);

  const deletes = [];
  for (const rowId of deleteSet) {
    const row = rowById.get(rowId);
    if (!row) continue;
    const expectedCells = {};
    for (let i = 0; i < columns.length; i += 1) {
      expectedCells[columns[i].name] = row.cells[i];
    }
    deletes.push({
      identity: row.identity,
      expectedCells,
    });
  }

  const updates = [];
  for (const [rowId, colMap] of Object.entries(stagedUpdates || {})) {
    if (deleteSet.has(rowId) || !colMap) continue;
    const row = rowById.get(rowId);
    if (!row) continue;
    const changes = {};
    const expectedCells = {};
    for (const [colName, cellVal] of Object.entries(colMap)) {
      if (!editableColNames.has(colName)) continue;
      const idx = colIndexByName.get(colName);
      if (idx === undefined) continue;
      changes[colName] = cellVal;
      expectedCells[colName] = row.cells[idx];
    }
    if (Object.keys(changes).length > 0) {
      if (tableData.identityMode === 'ctid') {
        for (let i = 0; i < columns.length; i += 1) {
          expectedCells[columns[i].name] = row.cells[i];
        }
      }
      updates.push({
        identity: row.identity,
        expectedCells,
        changes,
      });
    }
  }

  const inserts = [];
  for (const ins of stagedInserts || []) {
    const values = {};
    for (const col of columns) {
      if (!col.editable) continue;
      const entry = ins.values?.[col.name];
      if (!entry) continue;
      values[col.name] = entry;
    }
    inserts.push({ values });
  }

  return {
    schema: tableData.schema,
    name: tableData.name,
    identityMode: tableData.identityMode,
    inserts,
    updates,
    deletes,
  };
}

const tableMetaIndexCache = new WeakMap();

function getTableMetaIndex(tableData) {
  let cached = tableMetaIndexCache.get(tableData);
  if (cached) return cached;
  const rowIds = new Set();
  const rows = tableData.rows || [];
  for (let i = 0; i < rows.length; i += 1) {
    rowIds.add(rows[i].rowId);
  }
  const editableCols = new Set();
  const cols = tableData.columns || [];
  for (let i = 0; i < cols.length; i += 1) {
    if (cols[i].editable) editableCols.add(cols[i].name);
  }
  cached = { rowIds, editableCols };
  tableMetaIndexCache.set(tableData, cached);
  return cached;
}

export function countPgDirtyChanges(tableData, stagedUpdates, stagedDeletes, stagedInserts) {
  if (!tableData) return 0;
  const insertCount = stagedInserts ? stagedInserts.length : 0;
  const hasDeletes = Boolean(stagedDeletes && stagedDeletes.length > 0);
  const updateEntries = stagedUpdates ? Object.entries(stagedUpdates) : [];
  if (!hasDeletes && insertCount === 0 && updateEntries.length === 0) {
    return 0;
  }

  // O(dirtyCount) fast path using WeakMap-cached rowId/editableCol Sets instead of rebuilding
  // a 5,000-row Map and full expectedCells payload on every render/keystroke.
  const { rowIds, editableCols } = getTableMetaIndex(tableData);
  let deleteCount = 0;
  let deleteSet = null;
  if (hasDeletes) {
    deleteSet = new Set();
    for (let i = 0; i < stagedDeletes.length; i += 1) {
      const rowId = stagedDeletes[i];
      if (!deleteSet.has(rowId) && rowIds.has(rowId)) {
        deleteSet.add(rowId);
        deleteCount += 1;
      }
    }
  }

  let updateCount = 0;
  for (let i = 0; i < updateEntries.length; i += 1) {
    const [rowId, colMap] = updateEntries[i];
    if (!colMap || (deleteSet && deleteSet.has(rowId)) || !rowIds.has(rowId)) continue;
    for (const colName in colMap) {
      if (Object.prototype.hasOwnProperty.call(colMap, colName) && editableCols.has(colName)) {
        updateCount += 1;
        break;
      }
    }
  }

  return insertCount + deleteCount + updateCount;
}

export function sortFolders(folders) {
  return (folders || []).slice().sort((a, b) => {
    const orderDiff = (a.sortOrder ?? 0) - (b.sortOrder ?? 0);
    if (orderDiff !== 0) return orderDiff;
    const updDiff = (a.updatedAt ?? 0) - (b.updatedAt ?? 0);
    if (updDiff !== 0) return updDiff;
    return String(a.id || '').localeCompare(String(b.id || ''));
  });
}

export function sortProfiles(profiles) {
  return (profiles || []).slice().sort((a, b) => {
    const orderDiff = (a.sortOrder ?? 0) - (b.sortOrder ?? 0);
    if (orderDiff !== 0) return orderDiff;
    const updDiff = (a.updatedAt ?? 0) - (b.updatedAt ?? 0);
    if (updDiff !== 0) return updDiff;
    return String(a.id || '').localeCompare(String(b.id || ''));
  });
}

export function buildTreeGroups(sessions, savedProfiles, savedFolders) {
  const orderedFolders = sortFolders(savedFolders);
  const validFolderIds = new Set(orderedFolders.map(f => f.id));
  const profileById = new Map((savedProfiles || []).map(p => [p.id, p]));
  const connectedProfileIds = new Set();

  const byFolder = new Map();
  for (const folder of orderedFolders) {
    byFolder.set(folder.id, []);
  }
  const rootEntries = [];

  const pushEntry = entry => {
    if (entry.folderId && validFolderIds.has(entry.folderId)) {
      byFolder.get(entry.folderId).push(entry);
    } else {
      rootEntries.push({ ...entry, folderId: null });
    }
  };

  for (const session of sessions || []) {
    const linked = session.profileId ? profileById.get(session.profileId) || null : null;
    if (linked) {
      connectedProfileIds.add(linked.id);
    }
    const rawFolderId = linked ? linked.folderId ?? null : session.folderId ?? null;
    const resolvedFolderId = rawFolderId && validFolderIds.has(rawFolderId) ? rawFolderId : null;
    const resolvedSortOrder = linked
      ? linked.sortOrder ?? 0
      : session.sortOrder !== undefined && session.sortOrder !== null
        ? session.sortOrder
        : 0;
    pushEntry({
      kind: 'connected',
      key: `session:${session.id}`,
      id: session.id,
      profileId: linked ? linked.id : null,
      folderId: resolvedFolderId,
      sortOrder: resolvedSortOrder,
      updatedAt: linked?.updatedAt ?? 0,
      session,
      profile: linked,
    });
  }

  for (const profile of savedProfiles || []) {
    if (connectedProfileIds.has(profile.id)) continue;
    const resolvedFolderId =
      profile.folderId && validFolderIds.has(profile.folderId) ? profile.folderId : null;
    pushEntry({
      kind: 'saved',
      key: `profile:${profile.id}`,
      id: profile.id,
      profileId: profile.id,
      folderId: resolvedFolderId,
      sortOrder: profile.sortOrder ?? 0,
      updatedAt: profile.updatedAt ?? 0,
      session: null,
      profile,
    });
  }

  const compareEntries = (a, b) => {
    const orderDiff = (a.sortOrder ?? 0) - (b.sortOrder ?? 0);
    if (orderDiff !== 0) return orderDiff;
    const updDiff = (a.updatedAt ?? 0) - (b.updatedAt ?? 0);
    if (updDiff !== 0) return updDiff;
    if (a.kind !== b.kind) return a.kind === 'connected' ? -1 : 1;
    return String(a.id || '').localeCompare(String(b.id || ''));
  };

  const groups = orderedFolders.map(folder => ({
    kind: 'folder',
    id: folder.id,
    folder,
    entries: (byFolder.get(folder.id) || []).sort(compareEntries),
  }));

  groups.push({
    kind: 'root',
    id: null,
    folder: null,
    entries: rootEntries.sort(compareEntries),
  });

  return groups;
}

export function computeContainerOrders(entries, folderId = null) {
  const savedPlacements = [];
  const unsavedOrders = new Map();
  let savedCount = 0;
  let pendingUnsaved = [];

  for (const entry of entries || []) {
    if (entry.profileId) {
      const n = pendingUnsaved.length;
      if (n > 0) {
        const base = savedCount - 1;
        for (let i = 0; i < n; i += 1) {
          unsavedOrders.set(pendingUnsaved[i].id, base + (i + 1) / (n + 1));
        }
        pendingUnsaved = [];
      }
      savedPlacements.push({ id: entry.profileId, folderId: folderId || null, sortOrder: savedCount });
      savedCount += 1;
    } else {
      pendingUnsaved.push(entry);
    }
  }

  for (let i = 0; i < pendingUnsaved.length; i += 1) {
    unsavedOrders.set(pendingUnsaved[i].id, savedCount + i);
  }

  return { savedPlacements, unsavedOrders };
}

export function resolveFkNavigationTargets(tableData, row, colName, stagedUpdates = null) {
  if (!tableData || !row || !colName) {
    return { status: 'no_links', links: [] };
  }
  const allLinks = Array.isArray(tableData.foreignKeys) ? tableData.foreignKeys : [];
  const matching = allLinks.filter(
    link => Array.isArray(link.localColumns) && link.localColumns.includes(colName),
  );
  if (matching.length === 0) {
    return { status: 'no_links', links: [] };
  }

  const columns = tableData.columns || [];
  const colIndexByName = new Map(columns.map((c, idx) => [c.name, idx]));
  const rowUpdates = stagedUpdates && row.rowId !== undefined ? stagedUpdates[row.rowId] || null : null;

  const resolved = [];
  let sawNull = false;

  for (const link of matching) {
    if (
      !Array.isArray(link.targetColumns) ||
      link.localColumns.length === 0 ||
      link.localColumns.length !== link.targetColumns.length
    ) {
      continue;
    }
    const localValues = [];
    let hasNull = false;
    for (const localCol of link.localColumns) {
      let val = null;
      if (rowUpdates && Object.prototype.hasOwnProperty.call(rowUpdates, localCol)) {
        const entry = rowUpdates[localCol];
        val = entry && entry.kind === 'value' ? entry.value : null;
      } else if (row.values && Object.prototype.hasOwnProperty.call(row.values, localCol)) {
        const entry = row.values[localCol];
        val = entry && entry.kind === 'value' ? entry.value : null;
      } else {
        const idx = colIndexByName.get(localCol);
        val = idx !== undefined && Array.isArray(row.cells) ? row.cells[idx] : null;
      }
      if (val === null || val === undefined) {
        hasNull = true;
        break;
      }
      localValues.push(String(val));
    }
    if (hasNull) {
      sawNull = true;
      continue;
    }
    const filters = link.targetColumns.map((targetCol, idx) => ({
      column: targetCol,
      operator: 'equals',
      value: localValues[idx],
    }));
    resolved.push({
      ...link,
      localValues,
      filters,
    });
  }

  if (resolved.length === 0) {
    return { status: sawNull ? 'null_value' : 'no_links', links: [] };
  }
  return { status: 'ready', links: resolved };
}
