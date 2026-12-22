import test, { describe, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_PG_SQL,
  DEFAULT_REDIS_CMD,
  ERROR_KINDS,
  REDIS_LIST_ITEM_CHANGED_CODE,
  applyRedisMutationError,
  applyRedisMutationOutcome,
  buildPgTableChangesInput,
  buildTreeGroups,
  canSaveGuardedTab,
  computeContainerOrders,
  countPgDirtyChanges,
  ensurePgDatabases,
  ensureRedisDatabases,
  errorLabel,
  findTabsDroppedOnReconnect,
  formatErrorCode,
  formatSslCertTag,
  formatSslModeBadge,
  formatTtl,
  formatTtlShort,
  invokeTauri,
  isEditableRedisStringPreview,
  isLocalHost,
  isMacPlatform,
  isRedisDraftCompatibleWithPreview,
  isSameReconnectTarget,
  migrateTabsOnReconnect,
  normalizeError,
  quoteIdent,
  reconcileRedisDbChange,
  redisCurrentDb,
  redisExecute,
  redisGet,
  redisMutateKey,
  redisScan,
  resolveFkNavigationTargets,
  sanitizeErrorMessage,
  scriptMayChangeRedisDb,
  shouldReconcileRedisDbOnConsoleError,
  sortFolders,
  sortProfiles,
  sslCertIndicators,
  sslCertSummaryTooltip,
  sslModeTitle,
  tabDatabaseLabel,
  tlsStatusTooltip,
} from '../../src/ipc.js';
import { setLocale } from '../../src/i18n.js';
import {
  detachedRedisDraftEntries,
  hasChanges,
  preservedRedisDraftEntries,
  redisSaveInput,
} from '../../src/workspaceChanges.js';

const origWindowDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'window');
const origNavigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');

afterEach(() => {
  setLocale('ko');
  if (origWindowDescriptor) {
    Object.defineProperty(globalThis, 'window', origWindowDescriptor);
  } else {
    delete globalThis.window;
  }
  if (origNavigatorDescriptor) {
    Object.defineProperty(globalThis, 'navigator', origNavigatorDescriptor);
  } else {
    delete globalThis.navigator;
  }
});

describe('ipc.js — constants, error labels, codes, and sanitization', () => {
  test('ERROR_KINDS contains all 12 canonical Rust ErrorKind snake_case variants', () => {
    assert.deepEqual(
      [...ERROR_KINDS].sort(),
      [
        'auth',
        'connection',
        'connection_closed',
        'redis_command',
        'sql',
        'ssh_auth',
        'ssh_connection',
        'ssh_host_key',
        'timeout',
        'tls_certificate',
        'tls_connection',
        'validation',
      ],
    );
    assert.ok(DEFAULT_PG_SQL.includes('SELECT'));
    assert.equal(DEFAULT_REDIS_CMD, 'PING');

    for (const kind of ERROR_KINDS) {
      assert.ok(errorLabel(kind, 'ko').length > 0);
      assert.ok(errorLabel(kind, 'en').length > 0);
    }
    assert.equal(errorLabel('unknown_kind', 'en'), 'Connection failed');
  });

  test('formatErrorCode prefixes SQLSTATE for Postgres and keeps raw code for Redis', () => {
    assert.equal(formatErrorCode({ kind: 'sql', code: '22012' }, 'postgres'), 'SQLSTATE 22012');
    assert.equal(formatErrorCode({ kind: 'redis_command', code: 'WRONGTYPE' }, 'postgres'), 'WRONGTYPE');
    assert.equal(formatErrorCode({ kind: 'auth', code: 'WRONGPASS' }, 'redis'), 'WRONGPASS');
    assert.equal(formatErrorCode({ kind: 'sql', code: null }, 'postgres'), '');
    assert.equal(formatErrorCode(null), '');
  });

  test('isLocalHost, isMacPlatform, and quoteIdent', () => {
    for (const local of ['', 'localhost', 'LOCALHOST.', '127.0.0.1', '::1', '[::1]']) {
      assert.equal(isLocalHost(local), true, `expected local for ${local}`);
    }
    for (const remote of ['db.prod.internal', '10.0.0.12', '192.168.1.5']) {
      assert.equal(isLocalHost(remote), false, `expected remote for ${remote}`);
    }

    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: { platform: 'MacIntel', userAgent: 'Mozilla/5.0' },
    });
    assert.equal(isMacPlatform(), true);
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: { platform: 'Linux x86_64', userAgent: 'Mozilla/5.0' },
    });
    assert.equal(isMacPlatform(), false);

    assert.equal(quoteIdent('order items'), '"order items"');
    assert.equal(quoteIdent('a"b'), '"a""b"');
    assert.equal(quoteIdent('한글_테이블'), '"한글_테이블"');
  });

  test('sanitizeErrorMessage redacts PG/Redis URIs and PEM private keys', () => {
    const rawUri = 'failed connecting to postgresql://admin:SuperSecret!@db.example.com:5432/prod?sslmode=require';
    const redEn = sanitizeErrorMessage(rawUri, 'en');
    assert.ok(!redEn.includes('SuperSecret!'));
    assert.ok(!redEn.includes('db.example.com'));
    assert.ok(redEn.includes('[connection string redacted]'));

    const rawRedis = 'error on rediss://:RedisPass99@redis.internal:6380/0';
    const redKo = sanitizeErrorMessage(rawRedis, 'ko');
    assert.ok(!redKo.includes('RedisPass99'));
    assert.ok(redKo.includes('[연결 문자열 숨김]'));

    const rawPem =
      'parse failed:\n-----BEGIN OPENSSH PRIVATE KEY-----\nSECRET_KEY_BODY\n-----END OPENSSH PRIVATE KEY-----\ndone';
    const redPem = sanitizeErrorMessage(rawPem, 'en');
    assert.ok(!redPem.includes('SECRET_KEY_BODY'));
    assert.ok(redPem.includes('[private key redacted]'));

    assert.equal(sanitizeErrorMessage('   ', 'en'), 'An unexpected error occurred.');
  });
});

describe('ipc.js — normalizeError & invokeTauri', () => {
  test('normalizeError handles structured CommandError objects and JSON-encoded strings', () => {
    const structured = normalizeError(
      {
        kind: 'sql',
        code: ' 23505 ',
        message: 'duplicate key on postgres://u:pw@host/db',
        disconnected: false,
      },
      'execute',
      'postgres',
      'en',
    );
    assert.equal(structured.kind, 'sql');
    assert.equal(structured.code, '23505');
    assert.equal(structured.disconnected, false);
    assert.ok(!structured.message.includes('pw'));

    const jsonStr = normalizeError(
      JSON.stringify({ kind: 'ssh_auth', code: null, message: 'bad key', disconnected: true }),
      'connect',
      'postgres',
      'en',
    );
    assert.deepEqual(jsonStr, { kind: 'ssh_auth', code: null, message: 'bad key', disconnected: true });

    const unknownKind = normalizeError(
      { kind: 'future_kind', message: 'oops', disconnected: false },
      'connect',
      'postgres',
      'en',
    );
    assert.equal(unknownKind.kind, 'connection');
  });

  test('normalizeError classifies plain string and Error fallbacks across commands and engines', () => {
    assert.equal(normalizeError('SSH host key mismatch', 'connect', 'postgres', 'en').kind, 'ssh_host_key');
    assert.equal(normalizeError('SSH key passphrase failed', 'connect', 'postgres', 'en').kind, 'ssh_auth');
    assert.equal(normalizeError('SSH tunnel broken', 'connect', 'postgres', 'en').kind, 'ssh_connection');
    assert.equal(normalizeError('query timed out', 'execute', 'postgres', 'en').kind, 'timeout');
    assert.equal(normalizeError('connection closed by peer', 'execute', 'postgres', 'en').kind, 'connection_closed');
    assert.equal(normalizeError('invalid certificate chain', 'connect', 'postgres', 'en').kind, 'tls_certificate');
    assert.equal(normalizeError('TLS handshake failed', 'connect', 'postgres', 'en').kind, 'tls_connection');
    assert.equal(normalizeError('WRONGPASS invalid password', 'connect', 'redis', 'en').kind, 'auth');
    assert.equal(normalizeError('syntax error', 'execute', 'postgres', 'en').kind, 'sql');
    assert.equal(normalizeError('WRONGTYPE op', 'redis_execute', 'redis', 'en').kind, 'redis_command');
    assert.equal(normalizeError('bad path', 'save_connection', 'postgres', 'en').kind, 'validation');

    // Desktop-only error never disconnects
    const desktopOnly = normalizeError(
      new Error('Open this screen in the DbGate.rs desktop app.'),
      'connect',
      'postgres',
      'en',
    );
    assert.equal(desktopOnly.kind, 'validation');
    assert.equal(desktopOnly.disconnected, false);

    // Korean localized heuristic keywords map to matching ErrorKinds
    assert.equal(normalizeError('알 수 없는 호스트 키입니다', 'connect', 'postgres', 'ko').kind, 'ssh_host_key');
    assert.equal(normalizeError('SSH 개인 키를 읽지 못했습니다', 'connect', 'postgres', 'ko').kind, 'ssh_auth');
    assert.equal(normalizeError('터널 연결이 끊김', 'connect', 'postgres', 'ko').kind, 'ssh_connection');
    assert.equal(normalizeError('요청 시간 초과', 'execute', 'postgres', 'ko').kind, 'timeout');
    assert.equal(normalizeError('서버 연결이 끊어졌습니다', 'execute', 'postgres', 'ko').kind, 'connection_closed');
    assert.equal(normalizeError('신뢰할 수 없는 인증서', 'connect', 'postgres', 'ko').kind, 'tls_certificate');
    assert.equal(normalizeError('비밀번호가 올바르지 않습니다', 'connect', 'postgres', 'ko').kind, 'auth');
  });

  test('invokeTauri propagates backend CommandError rejections intact', async () => {
    const backendErr = {
      kind: 'auth',
      code: '28P01',
      message: '인증 실패',
      disconnected: true,
    };
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __TAURI__: {
          core: {
            async invoke() {
              throw backendErr;
            },
          },
        },
      },
    });
    await assert.rejects(() => invokeTauri('connect', { input: {} }), err => {
      assert.deepEqual(err, backendErr);
      return true;
    });
  });

  test('invokeTauri forwards command and camelCase args to window.__TAURI__.core.invoke', async () => {
    const calls = [];
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __TAURI__: {
          core: {
            async invoke(cmd, args) {
              calls.push({ cmd, args });
              return { ok: true, connectionId: 'conn-1' };
            },
          },
        },
      },
    });

    const result = await invokeTauri('pg_load_table_data', {
      connectionId: 'conn-1',
      schema: 'public',
      name: 'order items',
      limit: 100,
      quickFilter: '한글',
    });
    assert.deepEqual(result, { ok: true, connectionId: 'conn-1' });
    assert.deepEqual(calls, [
      {
        cmd: 'pg_load_table_data',
        args: {
          connectionId: 'conn-1',
          schema: 'public',
          name: 'order items',
          limit: 100,
          quickFilter: '한글',
        },
      },
    ]);
  });

  test('invokeTauri throws localized desktopOnly error when Tauri runtime is absent', async () => {
    Object.defineProperty(globalThis, 'window', { configurable: true, value: {} });
    setLocale('en');
    await assert.rejects(() => invokeTauri('list_workspace_layout'), {
      message: 'Open this screen in the DbGate.rs desktop app.',
    });
    setLocale('ko');
    await assert.rejects(() => invokeTauri('list_workspace_layout'), {
      message: 'DbGate.rs 데스크톱 앱에서 이 화면을 열어 주세요.',
    });
  });
});

describe('ipc.js — databases, SSL badges, TTL formatting', () => {
  test('ensurePgDatabases and ensureRedisDatabases deduplicate and sort', () => {
    assert.deepEqual(ensurePgDatabases(['a', 'b', 'a', '', null], 'c'), ['c', 'a', 'b']);
    assert.deepEqual(ensurePgDatabases(['a', 'b'], 'b'), ['a', 'b']);
    assert.deepEqual(ensureRedisDatabases([2, '0', -1, 1.5, 2], 1), [0, 1, 2]);
  });

  test('SSL badge, cert indicators, and tooltip helpers', () => {
    assert.equal(formatSslModeBadge('verify-full', 'en'), 'Mode: verify-full');
    assert.equal(formatSslModeBadge('custom', 'en'), 'Mode: custom');
    assert.ok(sslModeTitle('prefer', true, 'en').includes('TLS active'));
    assert.ok(sslModeTitle('prefer', false, 'en').includes('plaintext'));

    const certs = { caCertPath: '/tmp/ca.crt', clientCertPath: '/tmp/c.crt', clientKeyPath: '/tmp/c.key' };
    assert.deepEqual(sslCertIndicators(certs, true), { hasCa: true, hasMtls: true });
    assert.equal(formatSslCertTag(certs, true), 'CA · mTLS');
    assert.equal(formatSslCertTag(certs, false), 'mTLS');
    assert.equal(formatSslCertTag({ caCertPath: '/tmp/ca.crt' }, true), 'CA');
    assert.equal(formatSslCertTag(null, true), '');

    assert.ok(sslCertSummaryTooltip(certs, true, 'en').includes('/tmp/ca.crt'));
    assert.ok(tlsStatusTooltip(true, certs, true, 'en').includes('mTLS: /tmp/c.crt'));
    assert.equal(tlsStatusTooltip(false, certs, true, 'en'), 'Active transport: Plaintext (no TLS)');
  });

  test('formatTtl and formatTtlShort cover no-expiry, seconds, minutes, hours, and days', () => {
    assert.equal(formatTtl(-1, 'en'), 'No expiry');
    assert.equal(formatTtl(null, 'ko'), '만료 없음');
    assert.equal(formatTtl(45, 'en'), '45s');
    assert.equal(formatTtl(120, 'en'), '2m');
    assert.equal(formatTtl(125, 'en'), '2m 5s');
    assert.equal(formatTtl(7200, 'en'), '2h');
    assert.equal(formatTtl(7320, 'en'), '2h 2m');
    assert.equal(formatTtl(86400 * 2, 'en'), '2d');
    assert.equal(formatTtl(86400 * 2 + 3600 * 3, 'ko'), '2일 3시간');

    assert.equal(formatTtlShort(-1, 'en'), '∞');
    assert.equal(formatTtlShort(30, 'en'), '30s');
    assert.equal(formatTtlShort(90, 'en'), '1m');
    assert.equal(formatTtlShort(3700, 'en'), '1h');
    assert.equal(formatTtlShort(90000, 'ko'), '1일');
  });
});

describe('ipc.js — dirty counting, tree grouping, ordering, and FK navigation', () => {
  test('countPgDirtyChanges matches buildPgTableChangesInput counts across edge cases', () => {
    assert.equal(countPgDirtyChanges(null, {}, [], []), 0);
    const tableData = {
      schema: 'public',
      name: 't',
      identityMode: 'primary_key',
      columns: [
        { name: 'id', editable: true },
        { name: 'gen', editable: false },
      ],
      rows: [
        { rowId: 'r1', identity: { kind: 'primary_key', values: ['1'] }, cells: ['1', 'g1'] },
        { rowId: 'r2', identity: { kind: 'primary_key', values: ['2'] }, cells: ['2', 'g2'] },
      ],
    };
    const stagedUpdates = {
      r1: { id: { kind: 'value', value: '10' } },
      // r2 is deleted, plus r_missing doesn't exist, plus non-editable-only map
      r2: { id: { kind: 'value', value: '20' } },
      r_missing: { id: { kind: 'value', value: '99' } },
    };
    const stagedDeletes = ['r2', 'r2', 'r_missing'];
    const stagedInserts = [{ tempId: 'i1', values: {} }];

    const payload = buildPgTableChangesInput(tableData, stagedUpdates, stagedDeletes, stagedInserts);
    const total = payload.inserts.length + payload.updates.length + payload.deletes.length;
    assert.equal(total, 3);
    assert.equal(countPgDirtyChanges(tableData, stagedUpdates, stagedDeletes, stagedInserts), 3);

    // Non-editable-only staged update yields 0 dirty changes
    assert.equal(
      countPgDirtyChanges(tableData, { r1: { gen: { kind: 'value', value: 'x' } } }, [], []),
      0,
    );
  });

  test('sortFolders, sortProfiles, buildTreeGroups, and computeContainerOrders', () => {
    const folders = [
      { id: 'f2', name: 'Staging', sortOrder: 1, updatedAt: 10 },
      { id: 'f1', name: 'Prod', sortOrder: 0, updatedAt: 20 },
    ];
    assert.deepEqual(sortFolders(folders).map(f => f.id), ['f1', 'f2']);

    const profiles = [
      { id: 'p2', folderId: 'f1', sortOrder: 1, updatedAt: 10 },
      { id: 'p1', folderId: 'f1', sortOrder: 0, updatedAt: 10 },
      { id: 'p3', folderId: 'deleted-folder', sortOrder: 0, updatedAt: 5 },
    ];
    assert.deepEqual(sortProfiles(profiles).map(p => p.id), ['p3', 'p1', 'p2']);

    const sessions = [
      { id: 'conn-1', profileId: 'p1' },
      { id: 'conn-adhoc', profileId: null, folderId: null, sortOrder: 0.5 },
    ];
    const groups = buildTreeGroups(sessions, profiles, folders);
    assert.equal(groups.length, 3); // f1, f2, root
    // p1 is connected so it appears once as 'connected', NOT duplicated as 'saved'
    assert.deepEqual(
      groups[0].entries.map(e => `${e.kind}:${e.id}`),
      ['connected:conn-1', 'saved:p2'],
    );
    assert.deepEqual(groups[1].entries, []);
    // p3 had orphaned folderId so it lands in root alongside conn-adhoc
    assert.deepEqual(
      groups[2].entries.map(e => `${e.kind}:${e.id}`),
      ['saved:p3', 'connected:conn-adhoc'],
    );

    // computeContainerOrders assigns fractional orders to unsaved sessions between saved profiles
    const { savedPlacements, unsavedOrders } = computeContainerOrders(
      [
        { id: 's-top', profileId: null },
        { id: 'conn-1', profileId: 'p1' },
        { id: 's-mid1', profileId: null },
        { id: 's-mid2', profileId: null },
        { id: 'p2', profileId: 'p2' },
        { id: 's-tail', profileId: null },
      ],
      'f1',
    );
    assert.deepEqual(savedPlacements, [
      { id: 'p1', folderId: 'f1', sortOrder: 0 },
      { id: 'p2', folderId: 'f1', sortOrder: 1 },
    ]);
    assert.equal(unsavedOrders.get('s-top'), -0.5);
    assert.ok(unsavedOrders.get('s-mid1') > 0 && unsavedOrders.get('s-mid1') < unsavedOrders.get('s-mid2'));
    assert.ok(unsavedOrders.get('s-mid2') < 1);
    assert.equal(unsavedOrders.get('s-tail'), 2);
  });

  test('resolveFkNavigationTargets supports composite FKs, staged updates, and NULL values', () => {
    const tableData = {
      columns: [{ name: 'tenant_id' }, { name: 'sku_code' }, { name: 'note' }],
      foreignKeys: [
        {
          direction: 'outgoing',
          constraintName: 'fk_comp',
          localColumns: ['tenant_id', 'sku_code'],
          targetSchema: 'public',
          targetTable: 'composite_allocations',
          targetColumns: ['tenant_id', 'sku_code'],
        },
      ],
    };
    const row = { rowId: 'r1', cells: ['10', 'SKU-1', 'ok'] };

    // No FK on 'note'
    assert.deepEqual(resolveFkNavigationTargets(tableData, row, 'note'), {
      status: 'no_links',
      links: [],
    });

    // Composite FK resolved with exact ordinality
    const ready = resolveFkNavigationTargets(tableData, row, 'sku_code');
    assert.equal(ready.status, 'ready');
    assert.deepEqual(ready.links[0].filters, [
      { column: 'tenant_id', operator: 'equals', value: '10' },
      { column: 'sku_code', operator: 'equals', value: 'SKU-1' },
    ]);

    // Staged update overrides cell value
    const staged = resolveFkNavigationTargets(tableData, row, 'tenant_id', {
      r1: { sku_code: { kind: 'value', value: 'SKU-NEW' } },
    });
    assert.equal(staged.status, 'ready');
    assert.equal(staged.links[0].filters[1].value, 'SKU-NEW');

    // Staged NULL blocks navigation with null_value status
    const nullRes = resolveFkNavigationTargets(tableData, row, 'tenant_id', {
      r1: { sku_code: { kind: 'null' } },
    });
    assert.deepEqual(nullRes, { status: 'null_value', links: [] });
  });
});

describe('ipc.js — Redis expectedDb forwarding, redisCurrentDb, and DB-change sync', () => {
  test('redisScan, redisGet, redisMutateKey, redisExecute forward expectedDb when set and omit when null/undefined', async () => {
    const calls = [];
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __TAURI__: {
          core: {
            async invoke(cmd, args) {
              calls.push({ cmd, args });
              if (cmd === 'redis_current_db') return 3;
              return { ok: true, cmd };
            },
          },
        },
      },
    });

    // Explicit expectedDb = 0 (falsy number!) must be forwarded intact
    await redisScan('conn-1', { pattern: 'user:*', cursor: 0, count: 200, expectedDb: 0 });
    await redisGet('conn-1', 'user:1', 0);
    await redisMutateKey('conn-1', { op: 'string_set', key: 'user:1', value: 'v' }, 0);
    await redisExecute('conn-1', 'SELECT 1\nPING', 0);

    // Explicit positive expectedDb = 2
    await redisScan('conn-1', { pattern: '*', cursor: 10, count: 50, expectedDb: 2 });
    await redisGet('conn-1', 'k', 2);
    await redisMutateKey('conn-1', { op: 'set_ttl', key: 'k', ttlSeconds: 30 }, 2);
    await redisExecute('conn-1', 'PING', 2);

    // Omitted or null expectedDb stays backward-compatible (key omitted from invoke payload)
    await redisScan('conn-1', { pattern: '*', cursor: 0, count: 100 });
    await redisScan('conn-1', { pattern: '*', expectedDb: null });
    await redisGet('conn-1', 'k');
    await redisGet('conn-1', 'k', null);
    await redisMutateKey('conn-1', { op: 'set_ttl', key: 'k', ttlSeconds: -1 }, undefined);
    await redisMutateKey('conn-1', { op: 'set_ttl', key: 'k', ttlSeconds: -1 }, null);
    await redisExecute('conn-1', 'PING');
    await redisExecute('conn-1', 'PING', null);

    // redisCurrentDb queries redis_current_db with connectionId
    const curDb = await redisCurrentDb('conn-1');
    assert.equal(curDb, 3);

    assert.deepEqual(calls, [
      { cmd: 'redis_scan', args: { connectionId: 'conn-1', pattern: 'user:*', cursor: 0, count: 200, expectedDb: 0 } },
      { cmd: 'redis_get', args: { connectionId: 'conn-1', key: 'user:1', expectedDb: 0 } },
      {
        cmd: 'redis_mutate_key',
        args: { connectionId: 'conn-1', input: { op: 'string_set', key: 'user:1', value: 'v' }, expectedDb: 0 },
      },
      { cmd: 'redis_execute', args: { connectionId: 'conn-1', command: 'SELECT 1\nPING', expectedDb: 0 } },
      { cmd: 'redis_scan', args: { connectionId: 'conn-1', pattern: '*', cursor: 10, count: 50, expectedDb: 2 } },
      { cmd: 'redis_get', args: { connectionId: 'conn-1', key: 'k', expectedDb: 2 } },
      {
        cmd: 'redis_mutate_key',
        args: { connectionId: 'conn-1', input: { op: 'set_ttl', key: 'k', ttlSeconds: 30 }, expectedDb: 2 },
      },
      { cmd: 'redis_execute', args: { connectionId: 'conn-1', command: 'PING', expectedDb: 2 } },
      { cmd: 'redis_scan', args: { connectionId: 'conn-1', pattern: '*', cursor: 0, count: 100 } },
      { cmd: 'redis_scan', args: { connectionId: 'conn-1', pattern: '*' } },
      { cmd: 'redis_get', args: { connectionId: 'conn-1', key: 'k' } },
      { cmd: 'redis_get', args: { connectionId: 'conn-1', key: 'k' } },
      { cmd: 'redis_mutate_key', args: { connectionId: 'conn-1', input: { op: 'set_ttl', key: 'k', ttlSeconds: -1 } } },
      { cmd: 'redis_mutate_key', args: { connectionId: 'conn-1', input: { op: 'set_ttl', key: 'k', ttlSeconds: -1 } } },
      { cmd: 'redis_execute', args: { connectionId: 'conn-1', command: 'PING' } },
      { cmd: 'redis_execute', args: { connectionId: 'conn-1', command: 'PING' } },
      { cmd: 'redis_current_db', args: { connectionId: 'conn-1' } },
    ]);
  });

  test('scriptMayChangeRedisDb detects SELECT and RESET including adjacent quotes and escapes', () => {
    assert.equal(scriptMayChangeRedisDb('PING\nGET foo'), false);
    assert.equal(scriptMayChangeRedisDb('# SELECT 1\n// RESET\nGET bar'), false);
    assert.equal(scriptMayChangeRedisDb('# SE"LE"CT 1\n// \'SE\'"LE"CT 1\nGET "SELECT"'), false);
    assert.equal(scriptMayChangeRedisDb('select 2\nHGETALL bad'), true);
    assert.equal(scriptMayChangeRedisDb('MULTI\n"SELECT" 1\nEXEC'), true);
    assert.equal(scriptMayChangeRedisDb('SE"LE"CT 1\nBADCMD'), true);
    assert.equal(scriptMayChangeRedisDb('\'SE\'"LE"CT 1\nBADCMD'), true);
    assert.equal(scriptMayChangeRedisDb('""select 3'), true);
    assert.equal(scriptMayChangeRedisDb('\\s\\e\\l\\e\\c\\t 1'), true);
    assert.equal(scriptMayChangeRedisDb('"RE"S\'ET\''), true);
    assert.equal(scriptMayChangeRedisDb('  reset  '), true);
    assert.equal(scriptMayChangeRedisDb('"SELECT 1'), false);
    assert.equal(scriptMayChangeRedisDb(''), false);
  });

  test('console error DB reconciliation queries redis_current_db for non-disconnected errors regardless of parser syntax', async () => {
    const calls = [];
    let serverDb = 0;
    Object.defineProperty(globalThis, 'window', {
      configurable: true,
      value: {
        __TAURI__: {
          core: {
            async invoke(cmd, args) {
              calls.push({ cmd, args });
              if (cmd === 'redis_execute') {
                if (args.command.includes('SE"LE"CT 1')) {
                  serverDb = 1;
                }
                throw {
                  kind: 'redis_command',
                  code: 'ERR',
                  message: "ERR unknown command 'BADCMD'",
                  disconnected: false,
                };
              }
              if (cmd === 'redis_current_db') {
                return serverDb;
              }
              throw new Error(`unexpected command ${cmd}`);
            },
          },
        },
      },
    });

    const initialSession = {
      id: 'conn-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0, dbSize: 3 },
      databases: [0, 1],
      keys: [{ key: 'db0:key', keyType: 'string', ttlSeconds: null }],
      cursor: 0,
      hasMore: false,
      pattern: '*',
      typeFilter: 'all',
      busy: '',
      scanSeq: 1,
      error: null,
      sessionLost: false,
    };
    const initialTabs = [
      { id: 't-console', connectionId: 'conn-1', type: 'redis-console', commandText: 'SE"LE"CT 1\nBADCMD' },
      { id: 't-db0-clean', connectionId: 'conn-1', type: 'redis-key', db: 0, key: 'db0:key', redisDraft: null },
      {
        id: 't-db0-dirty',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 0,
        key: 'db0:dirty',
        keyPreview: { key: 'db0:dirty', exists: true, keyType: 'string', stringValue: 'old' },
        redisDraft: { stringDraft: 'new' },
      },
    ];

    // 1. Plain BADCMD (DB stays 0): non-disconnected error still triggers redis_current_db, which is a no-op
    try {
      await redisExecute('conn-1', 'BADCMD', 0);
      assert.fail('expected BADCMD to reject');
    } catch (rawErr) {
      const err = normalizeError(rawErr, 'redis_execute', 'redis', 'en');
      assert.equal(shouldReconcileRedisDbOnConsoleError(err), true);
      const queriedDb = await redisCurrentDb('conn-1');
      assert.equal(queriedDb, 0);
      const noop = reconcileRedisDbChange(initialSession, initialTabs, queriedDb, {
        originConsoleTabId: 't-console',
        hasTabChanges: hasChanges,
      });
      assert.equal(noop.changed, false);
    }

    // 2. Quoted SE"LE"CT 1 followed by BADCMD: server moved to DB 1; error path reconciles to DB 1
    try {
      await redisExecute('conn-1', 'SE"LE"CT 1\nBADCMD', 0);
      assert.fail('expected BADCMD to reject after SE"LE"CT 1');
    } catch (rawErr) {
      const err = normalizeError(rawErr, 'redis_execute', 'redis', 'en');
      assert.equal(shouldReconcileRedisDbOnConsoleError(err), true);
      const queriedDb = await redisCurrentDb('conn-1');
      assert.equal(queriedDb, 1);
      const reconciled = reconcileRedisDbChange(initialSession, initialTabs, queriedDb, {
        originConsoleTabId: 't-console',
        hasTabChanges: hasChanges,
      });
      assert.equal(reconciled.changed, true);
      assert.equal(reconciled.session.info.db, 1);
      assert.deepEqual(
        reconciled.workTabs.map(t => t.id),
        ['t-console', 't-db0-dirty'],
      );
      assert.equal(reconciled.workTabs[1].db, 0);
    }

    // 3. Disconnected errors do not trigger redis_current_db reconciliation
    assert.equal(
      shouldReconcileRedisDbOnConsoleError({ kind: 'connection_closed', message: 'lost', disconnected: true }),
      false,
    );
    assert.equal(shouldReconcileRedisDbOnConsoleError(null), false);
    assert.deepEqual(
      calls.map(c => c.cmd),
      ['redis_execute', 'redis_current_db', 'redis_execute', 'redis_current_db'],
    );
  });

  test('applyRedisMutationOutcome handles write-success + reload-failure without stale preview or duplicate writes', () => {
    const owner = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
      sessionLost: false,
    };

    // 1. LPUSH write succeeds, follow-up reload fails with NOPERM -> clears listNewValue, editingListIndex, and keyPreview
    const listTab = {
      id: 't-list',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'jobs:queue',
      keyPreview: {
        key: 'jobs:queue',
        exists: true,
        keyType: 'list',
        ttlSeconds: null,
        rows: [['0', 'old-0']],
      },
      redisDraft: {
        listNewValue: 'pushed-head',
        listPushPosition: 'head',
        editingListIndex: 0,
        listEditValue: 'edited-old-0',
      },
      saveMessage: { op: 'list_push', at: 1 },
      error: null,
    };
    const lpushInput = { op: 'list_push', key: 'jobs:queue', value: 'pushed-head', position: 'head' };
    const lpushApplied = applyRedisMutationOutcome(
      listTab,
      lpushInput,
      {
        preview: null,
        reloadError: {
          kind: 'redis_command',
          code: 'NOPERM',
          message: "NOPERM User has no permissions to run the 'lrange' command",
          disconnected: false,
        },
      },
      { normalizeError, lang: 'en', elapsed: 14 },
    );
    assert.equal(lpushApplied.reloaded, false);
    assert.equal(lpushApplied.preview, null);
    assert.equal(lpushApplied.sessionLost, false);
    assert.equal(lpushApplied.shouldReconcileDb, false);
    assert.equal(lpushApplied.tabPatch.keyPreview, null);
    assert.deepEqual(lpushApplied.tabPatch.redisDraft, {
      detachedEdits: [{ kind: 'list', value: 'edited-old-0' }],
    });
    assert.equal(lpushApplied.tabPatch.saveMessage, null);
    assert.equal(lpushApplied.tabPatch.error.kind, 'redis_command');
    assert.equal(lpushApplied.tabPatch.error.code, 'NOPERM');
    assert.ok(lpushApplied.tabPatch.error.message.includes('lrange'));
    const nextListTab = { ...listTab, ...lpushApplied.tabPatch };
    assert.equal(hasChanges(nextListTab), true);
    assert.equal(redisSaveInput(nextListTab), null);
    assert.equal(preservedRedisDraftEntries(nextListTab.redisDraft).length, 1);
    assert.equal(canSaveGuardedTab(nextListTab, owner, { op: 'list_set', index: 0, value: 'x' }), false);

    // 2. set_ttl write succeeds, reload fails -> preserves unrelated stringDraft (including '') & blocks blind save
    for (const draftValue of ['unsaved edits', '']) {
      const strTab = {
        id: 't-str',
        connectionId: 'r-1',
        type: 'redis-key',
        db: 0,
        key: 'app:title',
        keyPreview: {
          key: 'app:title',
          exists: true,
          keyType: 'string',
          ttlSeconds: 300,
          stringValue: 'original',
        },
        redisDraft: {
          ttlDraft: '600',
          stringDraft: draftValue,
        },
      };
      const ttlApplied = applyRedisMutationOutcome(
        strTab,
        { op: 'set_ttl', key: 'app:title', ttlSeconds: 600 },
        {
          preview: null,
          reloadError: {
            kind: 'redis_command',
            code: 'NOPERM',
            message: 'NOPERM get blocked',
            disconnected: false,
          },
        },
        { normalizeError, lang: 'en', elapsed: 9 },
      );
      assert.equal(ttlApplied.reloaded, false);
      assert.equal(ttlApplied.tabPatch.keyPreview, null);
      assert.deepEqual(ttlApplied.tabPatch.redisDraft, { stringDraft: draftValue });
      const nextStrTab = { ...strTab, ...ttlApplied.tabPatch };
      assert.equal(hasChanges(nextStrTab), true);
      assert.deepEqual(redisSaveInput(nextStrTab), {
        op: 'string_set',
        value: draftValue,
        key: 'app:title',
      });
      // Missing keyPreview forces Review/Discard instead of blind save from close guard
      assert.equal(canSaveGuardedTab(nextStrTab, owner, redisSaveInput(nextStrTab)), false);
    }

    // 3. string_set write succeeds, reload fails -> clears stringDraft
    const strSetTab = {
      id: 't-str-set',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'app:title',
      keyPreview: {
        key: 'app:title',
        exists: true,
        keyType: 'string',
        ttlSeconds: 60,
        stringValue: 'before',
      },
      redisDraft: { stringDraft: 'after' },
    };
    const strSetApplied = applyRedisMutationOutcome(
      strSetTab,
      { op: 'string_set', key: 'app:title', value: 'after' },
      {
        preview: null,
        reloadError: { kind: 'connection_closed', code: null, message: 'closed after SET', disconnected: true },
      },
      { normalizeError, lang: 'en', elapsed: 11 },
    );
    assert.equal(strSetApplied.reloaded, false);
    assert.equal(strSetApplied.sessionLost, true);
    assert.equal(strSetApplied.shouldReconcileDb, false);
    assert.equal(strSetApplied.tabPatch.keyPreview, null);
    assert.equal(strSetApplied.tabPatch.redisDraft, null);
    assert.equal(hasChanges({ ...strSetTab, ...strSetApplied.tabPatch }), false);

    // 4. Validation reload error requests DB reconciliation; normal reloaded outcome sets preview + saveMessage
    const validationReload = applyRedisMutationOutcome(
      strSetTab,
      { op: 'string_set', key: 'app:title', value: 'after' },
      {
        preview: null,
        reloadError: { kind: 'validation', code: null, message: 'db changed', disconnected: false },
      },
      { normalizeError, lang: 'ko', elapsed: 5 },
    );
    assert.equal(validationReload.sessionLost, false);
    assert.equal(validationReload.shouldReconcileDb, true);

    const updatedPreview = {
      key: 'app:title',
      exists: true,
      keyType: 'string',
      ttlSeconds: 60,
      stringValue: 'after',
    };
    const normalApplied = applyRedisMutationOutcome(
      strSetTab,
      { op: 'string_set', key: 'app:title', value: 'after' },
      { preview: updatedPreview, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 7, now: 12345 },
    );
    assert.equal(normalApplied.reloaded, true);
    assert.equal(normalApplied.previewUpdated, true);
    assert.equal(normalApplied.tabPatch.keyPreview, updatedPreview);
    assert.equal(normalApplied.tabPatch.error, null);
    assert.equal(normalApplied.tabPatch.redisDraft, null);
    assert.deepEqual(normalApplied.tabPatch.saveMessage, { op: 'string_set', at: 12345 });
  });

  test('isEditableRedisStringPreview accepts only existing non-binary non-truncated strings', () => {
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: true,
        keyType: 'string',
        isBinary: false,
        truncated: false,
      }),
      true,
    );
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: true,
        keyType: 'STRING',
        isBinary: false,
        truncated: false,
      }),
      true,
    );
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: false,
        keyType: 'string',
        isBinary: false,
        truncated: false,
      }),
      false,
    );
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: true,
        keyType: 'string',
        isBinary: true,
        truncated: false,
      }),
      false,
    );
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: true,
        keyType: 'string',
        isBinary: false,
        truncated: true,
      }),
      false,
    );
    assert.equal(
      isEditableRedisStringPreview({
        key: 'k',
        exists: true,
        keyType: 'hash',
        isBinary: false,
        truncated: false,
      }),
      false,
    );
    assert.equal(isEditableRedisStringPreview(null), false);
    assert.equal(isEditableRedisStringPreview(undefined), false);
  });

  test('applyRedisMutationOutcome protects stringDraft when set_ttl reload returns missing, binary, truncated, or changed-type preview', () => {
    const owner = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
      sessionLost: false,
    };

    const incompatibleCases = [
      {
        label: 'missing/expired key',
        preview: {
          key: 'app:title',
          exists: false,
          keyType: 'none',
          ttlSeconds: -2,
          isBinary: false,
          truncated: false,
          stringValue: null,
        },
        enMatch: /expired|no longer exists/i,
        koMatch: /만료|존재하지/,
      },
      {
        label: 'binary string key',
        preview: {
          key: 'app:title',
          exists: true,
          keyType: 'string',
          ttlSeconds: 120,
          isBinary: true,
          truncated: false,
          stringValue: '<binary>',
        },
        enMatch: /binary/i,
        koMatch: /바이너리/,
      },
      {
        label: 'truncated string key',
        preview: {
          key: 'app:title',
          exists: true,
          keyType: 'string',
          ttlSeconds: 120,
          isBinary: false,
          truncated: true,
          stringValue: 'prefix...',
        },
        enMatch: /truncated|size limit/i,
        koMatch: /크기 제한|일부만/,
      },
      {
        label: 'changed key type to hash',
        preview: {
          key: 'app:title',
          exists: true,
          keyType: 'hash',
          ttlSeconds: 120,
          isBinary: false,
          truncated: false,
          stringValue: null,
          columns: ['Field', 'Value'],
          rows: [['f', 'v']],
        },
        enMatch: /hash/i,
        koMatch: /hash/,
      },
    ];

    for (const tc of incompatibleCases) {
      for (const draftValue of ['unsaved string draft', '']) {
        const strTab = {
          id: 't-str',
          connectionId: 'r-1',
          type: 'redis-key',
          db: 0,
          key: 'app:title',
          keyPreview: {
            key: 'app:title',
            exists: true,
            keyType: 'string',
            ttlSeconds: 300,
            isBinary: false,
            truncated: false,
            stringValue: 'original',
          },
          redisDraft: {
            ttlDraft: '120',
            stringDraft: draftValue,
          },
          saveMessage: { op: 'set_ttl', at: 1 },
          error: null,
        };

        const appliedEn = applyRedisMutationOutcome(
          strTab,
          { op: 'set_ttl', key: 'app:title', ttlSeconds: 120 },
          { preview: tc.preview, reloadError: null },
          { normalizeError, lang: 'en', elapsed: 18, now: 9999 },
        );
        assert.equal(appliedEn.reloaded, false, tc.label);
        assert.equal(appliedEn.previewUpdated, true, tc.label);
        assert.equal(appliedEn.preview, tc.preview, tc.label);
        assert.equal(appliedEn.reloadError, null, tc.label);
        assert.equal(appliedEn.sessionLost, false, tc.label);
        assert.equal(appliedEn.shouldReconcileDb, false, tc.label);
        assert.equal(appliedEn.tabPatch.keyPreview, null, tc.label);
        assert.equal(appliedEn.tabPatch.saveMessage, null, tc.label);
        assert.deepEqual(appliedEn.tabPatch.redisDraft, { stringDraft: draftValue }, tc.label);
        assert.equal(appliedEn.tabPatch.error.disconnected, false, tc.label);
        assert.match(appliedEn.tabPatch.error.message, tc.enMatch, tc.label);
        assert.match(appliedEn.tabPatch.error.message, /preserved/i, tc.label);

        const nextTab = { ...strTab, ...appliedEn.tabPatch };
        assert.equal(hasChanges(nextTab), true, tc.label);
        assert.deepEqual(redisSaveInput(nextTab), {
          op: 'string_set',
          value: draftValue,
          key: 'app:title',
        });
        assert.equal(canSaveGuardedTab(nextTab, owner, redisSaveInput(nextTab)), false, tc.label);

        const appliedKo = applyRedisMutationOutcome(
          strTab,
          { op: 'set_ttl', key: 'app:title', ttlSeconds: 120 },
          { preview: tc.preview, reloadError: null },
          { normalizeError, lang: 'ko', elapsed: 18, now: 9999 },
        );
        assert.equal(appliedKo.tabPatch.keyPreview, null, tc.label);
        assert.deepEqual(appliedKo.tabPatch.redisDraft, { stringDraft: draftValue }, tc.label);
        assert.match(appliedKo.tabPatch.error.message, tc.koMatch, tc.label);
        assert.match(appliedKo.tabPatch.error.message, /보존/, tc.label);
      }
    }

    // Normal editable string preview returned after set_ttl keeps normal reload behavior and retains stringDraft (including '')
    for (const draftValue of ['unsaved string draft', '']) {
      const strTab = {
        id: 't-str-ok',
        connectionId: 'r-1',
        type: 'redis-key',
        db: 0,
        key: 'app:title',
        keyPreview: {
          key: 'app:title',
          exists: true,
          keyType: 'string',
          ttlSeconds: 300,
          isBinary: false,
          truncated: false,
          stringValue: 'original',
        },
        redisDraft: {
          ttlDraft: '120',
          stringDraft: draftValue,
        },
      };
      const editablePreview = {
        key: 'app:title',
        exists: true,
        keyType: 'string',
        ttlSeconds: 120,
        isBinary: false,
        truncated: false,
        stringValue: 'original',
      };
      const applied = applyRedisMutationOutcome(
        strTab,
        { op: 'set_ttl', key: 'app:title', ttlSeconds: 120 },
        { preview: editablePreview, reloadError: null },
        { normalizeError, lang: 'en', elapsed: 6, now: 42 },
      );
      assert.equal(applied.reloaded, true);
      assert.equal(applied.previewUpdated, true);
      assert.equal(applied.tabPatch.keyPreview, editablePreview);
      assert.equal(applied.tabPatch.error, null);
      assert.deepEqual(applied.tabPatch.redisDraft, { stringDraft: draftValue });
      assert.deepEqual(applied.tabPatch.saveMessage, { op: 'set_ttl', at: 42 });
      const nextTab = { ...strTab, ...applied.tabPatch };
      assert.equal(hasChanges(nextTab), true);
      assert.equal(canSaveGuardedTab(nextTab, owner, redisSaveInput(nextTab)), true);
    }
  });

  test('isRedisDraftCompatibleWithPreview validates all residual drafts against exists and keyType', () => {
    const missing = { key: 'k', exists: false, keyType: 'none', ttlSeconds: -2 };
    const editableStr = { key: 'k', exists: true, keyType: 'string', isBinary: false, truncated: false };
    const binaryStr = { key: 'k', exists: true, keyType: 'string', isBinary: true, truncated: false };
    const hashPreview = { key: 'k', exists: true, keyType: 'hash' };
    const listPreview = { key: 'k', exists: true, keyType: 'list' };
    const setPreview = { key: 'k', exists: true, keyType: 'set' };
    const zsetPreview = { key: 'k', exists: true, keyType: 'zset' };

    assert.equal(isRedisDraftCompatibleWithPreview(null, missing), true);
    assert.equal(isRedisDraftCompatibleWithPreview({}, missing), true);
    assert.equal(isRedisDraftCompatibleWithPreview({ ttlDraft: '60' }, missing), false);
    assert.equal(isRedisDraftCompatibleWithPreview({ setNewMember: 'm' }, missing), false);
    assert.equal(
      isRedisDraftCompatibleWithPreview({ detachedEdits: [{ kind: 'list', value: 'x' }] }, missing),
      false,
    );

    assert.equal(isRedisDraftCompatibleWithPreview({ ttlDraft: '60' }, binaryStr), true);
    assert.equal(isRedisDraftCompatibleWithPreview({ stringDraft: '' }, editableStr), true);
    assert.equal(isRedisDraftCompatibleWithPreview({ stringDraft: '' }, binaryStr), false);
    assert.equal(isRedisDraftCompatibleWithPreview({ stringDraft: 'x' }, hashPreview), false);

    assert.equal(isRedisDraftCompatibleWithPreview({ hashNewField: 'f', hashNewValue: 'v' }, hashPreview), true);
    assert.equal(isRedisDraftCompatibleWithPreview({ hashNewField: 'f' }, setPreview), false);
    assert.equal(
      isRedisDraftCompatibleWithPreview({ detachedEdits: [{ kind: 'hash', field: 'f', value: '' }] }, hashPreview),
      true,
    );
    assert.equal(
      isRedisDraftCompatibleWithPreview({ detachedEdits: [{ kind: 'hash', field: 'f', value: '' }] }, listPreview),
      false,
    );

    assert.equal(isRedisDraftCompatibleWithPreview({ listNewValue: 'x', editingListIndex: 0 }, listPreview), true);
    assert.equal(
      isRedisDraftCompatibleWithPreview({ detachedEdits: [{ kind: 'list', value: 'draft' }] }, listPreview),
      true,
    );
    assert.equal(
      isRedisDraftCompatibleWithPreview({ detachedEdits: [{ kind: 'list', value: 'draft' }] }, hashPreview),
      false,
    );

    assert.equal(isRedisDraftCompatibleWithPreview({ setNewMember: 'a' }, setPreview), true);
    assert.equal(isRedisDraftCompatibleWithPreview({ setNewMember: 'a' }, zsetPreview), false);

    assert.equal(isRedisDraftCompatibleWithPreview({ zsetNewMember: 'a', zsetNewScore: '1' }, zsetPreview), true);
    assert.equal(
      isRedisDraftCompatibleWithPreview(
        { detachedEdits: [{ kind: 'zset', member: 'a', score: '2' }] },
        zsetPreview,
      ),
      true,
    );
    assert.equal(
      isRedisDraftCompatibleWithPreview(
        { detachedEdits: [{ kind: 'zset', member: 'a', score: '2' }] },
        hashPreview,
      ),
      false,
    );
    assert.equal(isRedisDraftCompatibleWithPreview({ zsetNewMember: 'a' }, hashPreview), false);
  });

  test('applyRedisMutationOutcome protects all residual drafts when reload returns exists:false or changed type', () => {
    const owner = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
      sessionLost: false,
    };
    const missingPreview = {
      key: 'k:target',
      exists: false,
      keyType: 'none',
      ttlSeconds: -2,
      isBinary: false,
      truncated: false,
      stringValue: null,
    };

    const cases = [
      {
        label: 'string_set + residual ttlDraft when key expired (exists: false)',
        keyPreview: { key: 'k:target', exists: true, keyType: 'string', ttlSeconds: 5, stringValue: 'old' },
        redisDraft: { stringDraft: 'new', ttlDraft: '300' },
        input: { op: 'string_set', key: 'k:target', value: 'new' },
        reloadedPreview: missingPreview,
        expectedDraft: { ttlDraft: '300' },
        enMatch: /expired|no longer exists/i,
      },
      {
        label: 'set_remove last member + residual setNewMember (exists: false)',
        keyPreview: { key: 'k:target', exists: true, keyType: 'set', ttlSeconds: -1, rows: [['only']] },
        redisDraft: { setNewMember: 'beta' },
        input: { op: 'set_remove', key: 'k:target', member: 'only' },
        reloadedPreview: missingPreview,
        expectedDraft: { setNewMember: 'beta' },
        enMatch: /expired|no longer exists/i,
      },
      {
        label: 'hash_delete last field + residual hashNewField/hashNewValue (exists: false)',
        keyPreview: { key: 'k:target', exists: true, keyType: 'hash', ttlSeconds: -1, rows: [['f1', 'v1']] },
        redisDraft: { hashNewField: 'f2', hashNewValue: 'v2' },
        input: { op: 'hash_delete', key: 'k:target', field: 'f1' },
        reloadedPreview: missingPreview,
        expectedDraft: { hashNewField: 'f2', hashNewValue: 'v2' },
        enMatch: /expired|no longer exists/i,
      },
      {
        label: 'zset_remove last member + residual zsetNewMember/zsetNewScore (exists: false)',
        keyPreview: { key: 'k:target', exists: true, keyType: 'zset', ttlSeconds: -1, rows: [['m1', '1']] },
        redisDraft: { zsetNewMember: 'm2', zsetNewScore: '42.5' },
        input: { op: 'zset_remove', key: 'k:target', member: 'm1' },
        reloadedPreview: missingPreview,
        expectedDraft: { zsetNewMember: 'm2', zsetNewScore: '42.5' },
        enMatch: /expired|no longer exists/i,
      },
      {
        label: 'type-changed preview (hash -> list) with residual hash draft and open inline hash edit',
        keyPreview: { key: 'k:target', exists: true, keyType: 'hash', ttlSeconds: 60, rows: [['f1', 'v1']] },
        redisDraft: {
          ttlDraft: '120',
          hashNewField: 'f2',
          hashNewValue: 'v2',
          editingHashField: 'f1',
          hashEditField: 'f1_new',
          hashEditValue: 'v1_new',
        },
        input: { op: 'set_ttl', key: 'k:target', ttlSeconds: 120 },
        reloadedPreview: {
          key: 'k:target',
          exists: true,
          keyType: 'list',
          ttlSeconds: 120,
          rows: [['0', 'item']],
        },
        expectedDraft: {
          hashNewField: 'f2',
          hashNewValue: 'v2',
          detachedEdits: [{ kind: 'hash', field: 'f1_new', value: 'v1_new' }],
        },
        enMatch: /list/i,
      },
    ];

    for (const tc of cases) {
      const tab = {
        id: 't-compat',
        connectionId: 'r-1',
        type: 'redis-key',
        db: 0,
        key: 'k:target',
        keyPreview: tc.keyPreview,
        redisDraft: tc.redisDraft,
        saveMessage: null,
        error: null,
      };
      const applied = applyRedisMutationOutcome(
        tab,
        tc.input,
        { preview: tc.reloadedPreview, reloadError: null },
        { normalizeError, lang: 'en', elapsed: 12, now: 5000 },
      );
      assert.equal(applied.reloaded, false, tc.label);
      assert.equal(applied.previewUpdated, true, tc.label);
      assert.equal(applied.preview, tc.reloadedPreview, tc.label);
      assert.equal(applied.tabPatch.keyPreview, null, tc.label);
      assert.equal(applied.tabPatch.saveMessage, null, tc.label);
      assert.deepEqual(applied.tabPatch.redisDraft, tc.expectedDraft, tc.label);
      assert.match(applied.tabPatch.error.message, tc.enMatch, tc.label);

      const nextTab = { ...tab, ...applied.tabPatch };
      assert.equal(hasChanges(nextTab), true, tc.label);
      assert.ok(preservedRedisDraftEntries(nextTab.redisDraft).length > 0, tc.label);
      assert.equal(canSaveGuardedTab(nextTab, owner, redisSaveInput(nextTab)), false, tc.label);

      // Even if a tab held a non-null missing/mismatched keyPreview directly, canSaveGuardedTab blocks blind saving
      const directStaleTab = { ...tab, keyPreview: tc.reloadedPreview, redisDraft: tc.expectedDraft };
      assert.equal(
        canSaveGuardedTab(directStaleTab, owner, redisSaveInput(directStaleTab) || { op: 'set_ttl', ttlSeconds: 60 }),
        false,
        `${tc.label} (direct stale preview guard)`,
      );
    }

    // Normal list_push on an existing list keeps live preview AND preserves detachedListEditValue
    const listTab = {
      id: 't-list-push',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'jobs:q',
      keyPreview: { key: 'jobs:q', exists: true, keyType: 'list', ttlSeconds: -1, rows: [['0', 'a'], ['1', 'b']] },
      redisDraft: {
        listNewValue: 'c',
        listPushPosition: 'tail',
        editingListIndex: 1,
        listEditValue: 'draft-b',
      },
    };
    const nextListPreview = {
      key: 'jobs:q',
      exists: true,
      keyType: 'list',
      ttlSeconds: -1,
      rows: [['0', 'a'], ['1', 'b'], ['2', 'c']],
    };
    const listApplied = applyRedisMutationOutcome(
      listTab,
      { op: 'list_push', key: 'jobs:q', value: 'c', position: 'tail' },
      { preview: nextListPreview, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 4, now: 6000 },
    );
    assert.equal(listApplied.reloaded, true);
    assert.equal(listApplied.tabPatch.keyPreview, nextListPreview);
    assert.equal(listApplied.tabPatch.error, null);
    assert.deepEqual(listApplied.tabPatch.redisDraft, {
      detachedEdits: [{ kind: 'list', value: 'draft-b' }],
    });
    const updatedListTab = { ...listTab, ...listApplied.tabPatch };
    assert.equal(hasChanges(updatedListTab), true);
    assert.equal(redisSaveInput(updatedListTab), null);
    assert.equal(canSaveGuardedTab(updatedListTab, owner, redisSaveInput(updatedListTab)), false);

    // Consecutive List edits + RPUSH accumulate both edits in detachedEdits without overwriting
    const secondListTab = {
      ...updatedListTab,
      redisDraft: {
        ...updatedListTab.redisDraft,
        listNewValue: 'd',
        listPushPosition: 'tail',
        editingListIndex: 0,
        listEditValue: 'draft-a',
      },
    };
    const nextListPreview2 = {
      key: 'jobs:q',
      exists: true,
      keyType: 'list',
      ttlSeconds: -1,
      rows: [['0', 'a'], ['1', 'b'], ['2', 'c'], ['3', 'd']],
    };
    const secondListApplied = applyRedisMutationOutcome(
      secondListTab,
      { op: 'list_push', key: 'jobs:q', value: 'd', position: 'tail' },
      { preview: nextListPreview2, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 4, now: 6100 },
    );
    assert.equal(secondListApplied.reloaded, true);
    assert.deepEqual(secondListApplied.tabPatch.redisDraft, {
      detachedEdits: [
        { kind: 'list', value: 'draft-b' },
        { kind: 'list', value: 'draft-a' },
      ],
    });
    assert.equal(detachedRedisDraftEntries(secondListApplied.tabPatch.redisDraft).length, 2);

    // 500-member ZSet editing member m500 -> adding lower-score member m0 pushes m500 out of preview.rows:
    // stays in live preview with m500 cleanly detached into detachedEdits, blocking close-dialog save
    const zsetRowsBefore = Array.from({ length: 500 }, (_, i) => [`m${i + 1}`, String(i + 1)]);
    const zsetRowsAfter = Array.from({ length: 500 }, (_, i) => [`m${i}`, String(i)]);
    const zsetTab = {
      id: 't-zset-500',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'scores:500',
      keyPreview: {
        key: 'scores:500',
        exists: true,
        keyType: 'zset',
        ttlSeconds: -1,
        truncated: true,
        totalLength: 500,
        rows: zsetRowsBefore,
      },
      redisDraft: {
        zsetNewMember: 'm0',
        zsetNewScore: '0',
        editingZsetMember: 'm500',
        zsetEditScore: '999',
      },
    };
    const zsetPreviewAfter = {
      key: 'scores:500',
      exists: true,
      keyType: 'zset',
      ttlSeconds: -1,
      truncated: true,
      totalLength: 501,
      rows: zsetRowsAfter,
    };
    const zsetApplied = applyRedisMutationOutcome(
      zsetTab,
      { op: 'zset_add', key: 'scores:500', member: 'm0', score: 0 },
      { preview: zsetPreviewAfter, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 5, now: 7000 },
    );
    assert.equal(zsetApplied.reloaded, true);
    assert.equal(zsetApplied.previewUpdated, true);
    assert.equal(zsetApplied.tabPatch.keyPreview, zsetPreviewAfter);
    assert.equal(zsetApplied.tabPatch.error, null);
    assert.deepEqual(zsetApplied.tabPatch.redisDraft, {
      detachedEdits: [{ kind: 'zset', member: 'm500', score: '999' }],
    });
    const updatedZsetTab = { ...zsetTab, ...zsetApplied.tabPatch };
    assert.equal(hasChanges(updatedZsetTab), true);
    assert.equal(redisSaveInput(updatedZsetTab), null);
    assert.equal(canSaveGuardedTab(updatedZsetTab, owner, redisSaveInput(updatedZsetTab)), false);
    assert.deepEqual(detachedRedisDraftEntries(updatedZsetTab.redisDraft), [
      {
        key: 'detached_0_zset_member',
        labelKey: 'redis.preservedDraftField.detachedZsetEditMember',
        value: 'm500',
        multiline: false,
      },
      {
        key: 'detached_0_zset_score',
        labelKey: 'redis.preservedDraftField.detachedZsetEditScore',
        value: '999',
        multiline: false,
      },
    ]);

    // Even if an un-detached active inline edit somehow references a row missing from keyPreview.rows,
    // canSaveGuardedTab strictly blocks blind saving from the close dialog
    const unDetachedMissingZset = {
      ...zsetTab,
      keyPreview: zsetPreviewAfter,
      redisDraft: { editingZsetMember: 'm500', zsetEditScore: '999' },
    };
    assert.deepEqual(redisSaveInput(unDetachedMissingZset), {
      op: 'zset_add',
      member: 'm500',
      score: 999,
      editing: true,
      key: 'scores:500',
    });
    assert.equal(
      canSaveGuardedTab(unDetachedMissingZset, owner, redisSaveInput(unDetachedMissingZset)),
      false,
    );
    const activePresentZset = {
      ...zsetTab,
      keyPreview: zsetPreviewAfter,
      redisDraft: { editingZsetMember: 'm499', zsetEditScore: '999' },
    };
    assert.equal(
      canSaveGuardedTab(activePresentZset, owner, redisSaveInput(activePresentZset)),
      true,
    );
    const unDetachedMissingHash = {
      id: 't-hash-missing',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'user:1',
      keyPreview: { key: 'user:1', exists: true, keyType: 'hash', rows: [['a', '1']] },
      redisDraft: { editingHashField: 'missing', hashEditField: 'missing', hashEditValue: '2' },
    };
    assert.equal(
      canSaveGuardedTab(unDetachedMissingHash, owner, redisSaveInput(unDetachedMissingHash)),
      false,
    );
    const unDetachedMissingList = {
      id: 't-list-missing',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'jobs:q',
      keyPreview: { key: 'jobs:q', exists: true, keyType: 'list', rows: [['0', 'a']] },
      redisDraft: { editingListIndex: 3, listEditValue: 'x' },
    };
    assert.equal(
      canSaveGuardedTab(unDetachedMissingList, owner, redisSaveInput(unDetachedMissingList)),
      false,
    );

    // Concurrent LPOP shifts [A, B] -> [B] while saving TTL with inline edit open on index 0:
    // index 0 still exists, but its value changed ('A' -> 'B'), so applyRedisMutationOutcome detaches A_edited
    const concurrentListTab = {
      id: 't-list-lpop',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'jobs:lpop',
      keyPreview: {
        key: 'jobs:lpop',
        exists: true,
        keyType: 'list',
        ttlSeconds: -1,
        rows: [
          ['0', 'A'],
          ['1', 'B'],
        ],
      },
      redisDraft: {
        ttlDraft: '60',
        editingListIndex: 0,
        listEditValue: 'A_edited',
      },
    };
    const previewAfterConcurrentLpop = {
      key: 'jobs:lpop',
      exists: true,
      keyType: 'list',
      ttlSeconds: 60,
      rows: [['0', 'B']],
    };
    const lpopApplied = applyRedisMutationOutcome(
      concurrentListTab,
      { op: 'set_ttl', key: 'jobs:lpop', ttlSeconds: 60 },
      { preview: previewAfterConcurrentLpop, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 6, now: 8000 },
    );
    assert.equal(lpopApplied.reloaded, true);
    assert.equal(lpopApplied.tabPatch.keyPreview, previewAfterConcurrentLpop);
    assert.equal(lpopApplied.tabPatch.error, null);
    assert.deepEqual(lpopApplied.tabPatch.redisDraft, {
      detachedEdits: [{ kind: 'list', value: 'A_edited' }],
    });
    const updatedLpopTab = { ...concurrentListTab, ...lpopApplied.tabPatch };
    assert.equal(hasChanges(updatedLpopTab), true);
    assert.equal(redisSaveInput(updatedLpopTab), null);
    assert.equal(canSaveGuardedTab(updatedLpopTab, owner, redisSaveInput(updatedLpopTab)), false);
    assert.deepEqual(detachedRedisDraftEntries(updatedLpopTab.redisDraft), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: 'A_edited',
        multiline: false,
      },
    ]);

    // When reloaded preview still has [0, 'A'], set_ttl keeps editingListIndex: 0 active and saveable
    const previewUnchangedIndex0 = {
      key: 'jobs:lpop',
      exists: true,
      keyType: 'list',
      ttlSeconds: 60,
      rows: [
        ['0', 'A'],
        ['1', 'B'],
      ],
    };
    const sameValApplied = applyRedisMutationOutcome(
      concurrentListTab,
      { op: 'set_ttl', key: 'jobs:lpop', ttlSeconds: 60 },
      { preview: previewUnchangedIndex0, reloadError: null },
      { normalizeError, lang: 'en', elapsed: 6, now: 8100 },
    );
    assert.equal(sameValApplied.reloaded, true);
    assert.deepEqual(sameValApplied.tabPatch.redisDraft, {
      editingListIndex: 0,
      listEditValue: 'A_edited',
    });
    const updatedSameValTab = { ...concurrentListTab, ...sameValApplied.tabPatch };
    assert.deepEqual(redisSaveInput(updatedSameValTab), {
      op: 'list_set',
      index: 0,
      value: 'A_edited',
      expectedValue: 'A',
      key: 'jobs:lpop',
    });
    assert.equal(
      canSaveGuardedTab(updatedSameValTab, owner, redisSaveInput(updatedSameValTab)),
      true,
    );
  });

  test('applyRedisMutationError detaches active list edit on REDIS_LIST_ITEM_CHANGED while preserving other drafts', () => {
    assert.equal(REDIS_LIST_ITEM_CHANGED_CODE, 'REDIS_LIST_ITEM_CHANGED');

    const owner = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
      sessionLost: false,
    };
    const casErr = {
      kind: 'validation',
      code: REDIS_LIST_ITEM_CHANGED_CODE,
      message: '편집 중이던 List 항목의 원본 값이 변경되었거나 이동되어 저장을 취소했습니다.',
      disconnected: false,
    };

    // 1. Concurrent LPOP during list_set detaches edited value, preserves ttlDraft, and blocks close-dialog save
    const listTab = {
      id: 't-list',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'jobs:q',
      keyPreview: {
        key: 'jobs:q',
        exists: true,
        keyType: 'list',
        ttlSeconds: -1,
        rows: [
          ['0', 'A'],
          ['1', 'B'],
        ],
      },
      redisDraft: {
        ttlDraft: '60',
        editingListIndex: 0,
        editingListOriginalValue: 'A',
        listEditValue: 'A_edited',
      },
    };
    const applied = applyRedisMutationError(
      listTab,
      { op: 'list_set', key: 'jobs:q', index: 0, value: 'A_edited', expectedValue: 'A' },
      casErr,
    );
    assert.equal(applied.detached, true);
    assert.equal(applied.tabPatch.busy, '');
    assert.equal(applied.tabPatch.error, casErr);
    assert.deepEqual(applied.tabPatch.redisDraft, {
      ttlDraft: '60',
      detachedEdits: [{ kind: 'list', value: 'A_edited' }],
    });
    const nextTab = { ...listTab, ...applied.tabPatch };
    assert.equal(hasChanges(nextTab), true);
    assert.equal(redisSaveInput(nextTab), null);
    assert.equal(canSaveGuardedTab(nextTab, owner, redisSaveInput(nextTab)), false);
    assert.deepEqual(detachedRedisDraftEntries(nextTab.redisDraft), [
      {
        key: 'detached_0_list_value',
        labelKey: 'redis.preservedDraftField.detachedListEditValue',
        value: 'A_edited',
        multiline: false,
      },
    ]);

    // 2. Intentional empty string '' edit is also preserved in detachedEdits and blocks close-dialog save
    const emptyEditTab = {
      ...listTab,
      redisDraft: {
        editingListIndex: 0,
        editingListOriginalValue: 'A',
        listEditValue: '',
      },
    };
    const emptyApplied = applyRedisMutationError(
      emptyEditTab,
      { op: 'list_set', key: 'jobs:q', index: 0, value: '', expectedValue: 'A' },
      casErr,
    );
    assert.equal(emptyApplied.detached, true);
    assert.deepEqual(emptyApplied.tabPatch.redisDraft, {
      detachedEdits: [{ kind: 'list', value: '' }],
    });
    const nextEmptyTab = { ...emptyEditTab, ...emptyApplied.tabPatch };
    assert.equal(hasChanges(nextEmptyTab), true);
    assert.equal(redisSaveInput(nextEmptyTab), null);
    assert.equal(canSaveGuardedTab(nextEmptyTab, owner, redisSaveInput(nextEmptyTab)), false);

    // 3. Other errors or non-list_set ops do NOT detach the active list edit
    const otherErr = {
      kind: 'redis_command',
      code: 'NOPERM',
      message: 'NOPERM lset denied',
      disconnected: false,
    };
    const nonCas = applyRedisMutationError(
      listTab,
      { op: 'list_set', key: 'jobs:q', index: 0, value: 'A_edited', expectedValue: 'A' },
      otherErr,
    );
    assert.equal(nonCas.detached, false);
    assert.deepEqual(nonCas.tabPatch, { busy: '', error: otherErr });
    assert.equal('redisDraft' in nonCas.tabPatch, false);

    const otherOp = applyRedisMutationError(
      listTab,
      { op: 'set_ttl', key: 'jobs:q', ttlSeconds: 60 },
      casErr,
    );
    assert.equal(otherOp.detached, false);
    assert.deepEqual(otherOp.tabPatch, { busy: '', error: casErr });

    // 4. editingListOriginalValue marks draft incompatible with non-list reloaded preview
    assert.equal(
      isRedisDraftCompatibleWithPreview(
        { editingListOriginalValue: 'A' },
        { exists: true, keyType: 'string', stringValue: 'x' },
      ),
      false,
    );
  });

  test('reconcileRedisDbChange updates session DB, clears stale keys/tabs, and preserves dirty key tab db binding', () => {
    const session = {
      id: 'conn-1',
      engine: 'redis',
      info: { host: 'localhost', port: 6379, db: 0, dbSize: 12, dbSizeKnown: true },
      databases: [0, 1],
      keys: [{ key: 'db0:key', keyType: 'string', ttlSeconds: null }],
      cursor: 42,
      hasMore: true,
      pattern: 'db0:*',
      typeFilter: 'string',
      busy: 'scan',
      scanSeq: 2,
      error: { kind: 'redis_command', message: 'old' },
    };
    const tabs = [
      { id: 't-console-origin', connectionId: 'conn-1', type: 'redis-console', commandResult: { formatted: 'PONG' } },
      { id: 't-console-sibling', connectionId: 'conn-1', type: 'redis-console', commandResult: { formatted: 'OLD' }, elapsed: 15 },
      { id: 't-key-clean', connectionId: 'conn-1', type: 'redis-key', db: 0, key: 'db0:clean', redisDraft: null },
      { id: 't-key-dirty', connectionId: 'conn-1', type: 'redis-key', db: 0, key: 'db0:dirty', redisDraft: { stringDraft: 'edit' }, saveMessage: { op: 'string_set' } },
      { id: 't-other-conn', connectionId: 'conn-2', type: 'redis-key', db: 0, key: 'other:key', redisDraft: null },
    ];

    // No-op when DB matches
    const same = reconcileRedisDbChange(session, tabs, 0);
    assert.equal(same.changed, false);

    // Transition from DB 0 -> DB 3
    const res = reconcileRedisDbChange(session, tabs, 3, {
      originConsoleTabId: 't-console-origin',
      hasTabChanges: tab => Boolean(tab.redisDraft),
    });
    assert.equal(res.changed, true);
    assert.equal(res.session.info.db, 3);
    assert.equal(res.session.info.dbSize, 0);
    assert.equal(res.session.info.dbSizeKnown, false);
    assert.deepEqual(res.session.databases, [0, 1, 3]);
    assert.deepEqual(res.session.keys, []);
    assert.equal(res.session.cursor, 0);
    assert.equal(res.session.hasMore, false);
    assert.equal(res.session.pattern, '*');
    assert.equal(res.session.typeFilter, 'all');
    assert.equal(res.session.busy, '');
    assert.equal(res.session.scanSeq, 3);
    assert.equal(res.session.error, null);

    // Clean old-DB key tab closed; dirty old-DB key tab keeps db=0 (never retargeted to 3!)
    assert.deepEqual(
      res.workTabs.map(t => t.id),
      ['t-console-origin', 't-console-sibling', 't-key-dirty', 't-other-conn'],
    );
    assert.deepEqual(res.workTabs[0].commandResult, { formatted: 'PONG' });
    assert.equal(res.workTabs[1].commandResult, null);
    assert.equal(res.workTabs[1].elapsed, 0);
    assert.equal(res.workTabs[2].db, 0);
    assert.equal(res.workTabs[2].saveMessage, null);
    assert.deepEqual(res.workTabs[2].redisDraft, { stringDraft: 'edit' });
  });

  test('findTabsDroppedOnReconnect guards dirty old-DB Redis tab after console SELECT 1 on same-DB reconnect', () => {
    // 1. Start on Redis DB 0 with a console tab and a dirty DB 0 key tab.
    const initialSession = {
      id: 'conn-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0, dbSize: 5 },
      databases: [0, 1],
      keys: [{ key: 'db0:draft-key', keyType: 'string', ttlSeconds: null }],
      cursor: 0,
      hasMore: false,
      pattern: '*',
      typeFilter: 'all',
      busy: '',
      scanSeq: 1,
      error: null,
    };
    const initialTabs = [
      { id: 't-console', connectionId: 'conn-1', type: 'redis-console', commandText: 'SELECT 1' },
      {
        id: 't-db0-dirty',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 0,
        key: 'db0:draft-key',
        redisDraft: { stringDraft: 'unsaved db0 draft' },
      },
      {
        id: 't-db0-clean',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 0,
        key: 'db0:clean-key',
        redisDraft: null,
      },
      {
        id: 't-other-conn',
        connectionId: 'conn-2',
        type: 'redis-key',
        db: 0,
        key: 'other:key',
        redisDraft: { stringDraft: 'other session draft' },
      },
    ];

    // 2. Console runs SELECT 1 -> session switches to DB 1 while dirty DB 0 key tab stays preserved with db: 0.
    const afterSelect1 = reconcileRedisDbChange(initialSession, initialTabs, 1, {
      originConsoleTabId: 't-console',
      hasTabChanges: hasChanges,
    });
    assert.equal(afterSelect1.changed, true);
    assert.equal(afterSelect1.session.info.db, 1);
    assert.deepEqual(
      afterSelect1.workTabs.map(tab => tab.id),
      ['t-console', 't-db0-dirty', 't-other-conn'],
    );

    // Also open a dirty DB 1 key tab on the active DB 1.
    const tabsBeforeReconnect = [
      ...afterSelect1.workTabs,
      {
        id: 't-db1-dirty',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 1,
        key: 'db1:active-key',
        redisDraft: { stringDraft: 'unsaved db1 draft' },
      },
    ];

    // 3. Reconnect to the same server on DB 1 -> sameTarget is true, yet DB 0 dirty tab would be dropped.
    const incomingSameDb1 = {
      connectionId: 'conn-reconnected',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 1, dbSize: 2 },
    };
    assert.equal(isSameReconnectTarget(afterSelect1.session, incomingSameDb1), true);

    const droppedOnSameDb1 = findTabsDroppedOnReconnect(
      afterSelect1.session,
      incomingSameDb1,
      tabsBeforeReconnect,
    );
    assert.deepEqual(
      droppedOnSameDb1.map(tab => tab.id),
      ['t-db0-dirty'],
    );
    assert.equal(hasChanges(droppedOnSameDb1[0]), true);

    // 4. After user explicitly closes the dirty DB 0 tab, reconnecting to DB 1 drops nothing
    //    (so DB 1 dirty tab and console tab migrate seamlessly without a discard prompt).
    const tabsAfterClose = tabsBeforeReconnect.filter(tab => tab.id !== 't-db0-dirty');
    assert.deepEqual(
      findTabsDroppedOnReconnect(afterSelect1.session, incomingSameDb1, tabsAfterClose),
      [],
    );

    // 5. Reconnect to a different target (DB 2 or another host) returns all prior session tabs.
    const incomingDifferentDb = {
      connectionId: 'conn-db2',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 2, dbSize: 0 },
    };
    assert.equal(isSameReconnectTarget(afterSelect1.session, incomingDifferentDb), false);
    assert.deepEqual(
      findTabsDroppedOnReconnect(afterSelect1.session, incomingDifferentDb, tabsBeforeReconnect).map(
        tab => tab.id,
      ),
      ['t-console', 't-db0-dirty', 't-db1-dirty'],
    );
  });

  test('findTabsDroppedOnReconnect handles PostgreSQL same-target, different-target, falsy db 0, and non-reconnect edge cases', () => {
    const pgSession = {
      id: 'pg-1',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_b' },
    };
    const pgTabs = [
      { id: 'q1', connectionId: 'pg-1', type: 'pg-query' },
      { id: 'p-old', connectionId: 'pg-1', type: 'pg-preview', database: 'app_a' },
      { id: 'p-cur', connectionId: 'pg-1', type: 'pg-preview', database: 'app_b' },
      { id: 'p-other', connectionId: 'pg-2', type: 'pg-preview', database: 'app_a' },
    ];

    const samePgIncoming = {
      connectionId: 'pg-new',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_b' },
    };
    assert.equal(isSameReconnectTarget(pgSession, samePgIncoming), true);
    assert.deepEqual(
      findTabsDroppedOnReconnect(pgSession, samePgIncoming, pgTabs).map(tab => tab.id),
      ['p-old'],
    );

    const diffPgIncoming = {
      connectionId: 'pg-new',
      engine: 'postgres',
      info: { host: 'db.local', port: 5433, database: 'app_b' },
    };
    assert.equal(isSameReconnectTarget(pgSession, diffPgIncoming), false);
    assert.deepEqual(
      findTabsDroppedOnReconnect(pgSession, diffPgIncoming, pgTabs).map(tab => tab.id),
      ['q1', 'p-old', 'p-cur'],
    );

    // Non-reconnect (null prior) and cross-engine reconnect drop no tabs
    assert.deepEqual(findTabsDroppedOnReconnect(null, samePgIncoming, pgTabs), []);
    assert.deepEqual(
      findTabsDroppedOnReconnect(
        pgSession,
        { connectionId: 'r-new', engine: 'redis', info: { host: 'db.local', port: 6379, db: 0 } },
        pgTabs,
      ),
      [],
    );

    // Redis falsy db 0 comparison works accurately in both directions
    const redisDb0Session = {
      id: 'r-0',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
    };
    const redisDb0Incoming = {
      connectionId: 'r-0-new',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0 },
    };
    const redisDb0Tabs = [
      { id: 'k-db0', connectionId: 'r-0', type: 'redis-key', db: 0 },
      { id: 'k-db1', connectionId: 'r-0', type: 'redis-key', db: 1 },
    ];
    assert.deepEqual(
      findTabsDroppedOnReconnect(redisDb0Session, redisDb0Incoming, redisDb0Tabs).map(tab => tab.id),
      ['k-db1'],
    );
  });

  test('tabDatabaseLabel and canSaveGuardedTab reflect each tab bound DB for Redis and PostgreSQL', () => {
    const redisOwnerDb1 = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 1 },
      sessionLost: false,
    };
    const redisTabDb0 = {
      id: 'k-0',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 0,
      key: 'shared:key',
      keyPreview: { key: 'shared:key', exists: true, keyType: 'string', stringValue: 'orig0' },
      redisDraft: { stringDraft: 'db0 edit' },
    };
    const redisTabDb1 = {
      id: 'k-1',
      connectionId: 'r-1',
      type: 'redis-key',
      db: 1,
      key: 'shared:key',
      keyPreview: { key: 'shared:key', exists: true, keyType: 'string', stringValue: 'orig1' },
      redisDraft: { stringDraft: 'db1 edit' },
    };
    const redisConsole = { id: 'c-1', connectionId: 'r-1', type: 'redis-console' };

    assert.equal(tabDatabaseLabel(redisTabDb0, redisOwnerDb1), 'db0');
    assert.equal(tabDatabaseLabel(redisTabDb1, redisOwnerDb1), 'db1');
    assert.equal(tabDatabaseLabel(redisConsole, redisOwnerDb1), 'db1');
    assert.equal(tabDatabaseLabel(null, redisOwnerDb1), 'db1');
    assert.equal(tabDatabaseLabel({ type: 'redis-key', db: null }, redisOwnerDb1), 'db1');
    assert.equal(tabDatabaseLabel(null, { engine: 'redis', info: {} }), 'db0');

    // Stale DB 0 Redis draft or missing keyPreview cannot be saved directly (forces Review/Discard); active DB 1 draft with preview can
    assert.equal(canSaveGuardedTab(redisTabDb0, redisOwnerDb1, redisSaveInput(redisTabDb0)), false);
    assert.equal(canSaveGuardedTab(redisTabDb1, redisOwnerDb1, redisSaveInput(redisTabDb1)), true);
    assert.equal(
      canSaveGuardedTab({ ...redisTabDb1, keyPreview: null }, redisOwnerDb1, redisSaveInput(redisTabDb1)),
      false,
    );
    assert.equal(
      canSaveGuardedTab(
        { ...redisTabDb1, keyPreview: undefined },
        redisOwnerDb1,
        redisSaveInput(redisTabDb1),
      ),
      false,
    );
    assert.equal(
      canSaveGuardedTab(redisTabDb1, { ...redisOwnerDb1, sessionLost: true }, redisSaveInput(redisTabDb1)),
      false,
    );
    assert.equal(canSaveGuardedTab(redisTabDb1, redisOwnerDb1, null), false);

    // PostgreSQL preview tabs report their own bound database and block saving when mismatched
    const pgOwnerAppB = {
      id: 'pg-1',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_b' },
      sessionLost: false,
    };
    const pgTabAppA = { id: 'p-a', connectionId: 'pg-1', type: 'pg-preview', database: 'app_a' };
    const pgTabAppB = { id: 'p-b', connectionId: 'pg-1', type: 'pg-preview', database: 'app_b' };
    const pgQuery = { id: 'q-1', connectionId: 'pg-1', type: 'pg-query' };

    assert.equal(tabDatabaseLabel(pgTabAppA, pgOwnerAppB), 'app_a');
    assert.equal(tabDatabaseLabel(pgTabAppB, pgOwnerAppB), 'app_b');
    assert.equal(tabDatabaseLabel(pgQuery, pgOwnerAppB), 'app_b');
    assert.equal(tabDatabaseLabel(null, pgOwnerAppB), 'app_b');
    assert.equal(tabDatabaseLabel({ type: 'pg-preview', database: '' }, pgOwnerAppB), 'app_b');
    assert.equal(tabDatabaseLabel(null, null), '');

    assert.equal(canSaveGuardedTab(pgTabAppA, pgOwnerAppB, { updates: [{}] }), false);
    assert.equal(canSaveGuardedTab(pgTabAppB, pgOwnerAppB, { updates: [{}] }), true);
    assert.equal(
      canSaveGuardedTab(pgTabAppB, { ...pgOwnerAppB, sessionLost: true }, { updates: [{}] }),
      false,
    );
  });

  test('end-to-end Redis DB 0 dirty draft -> SELECT 1 -> same-name DB 1 key -> reconnect guard and migration flow', () => {
    const initialSession = {
      id: 'conn-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 0, dbSize: 4 },
      databases: [0, 1],
      keys: [
        { key: 'shared:key', keyType: 'string', ttlSeconds: null },
        { key: 'db0:clean', keyType: 'string', ttlSeconds: null },
      ],
      cursor: 0,
      hasMore: false,
      pattern: '*',
      typeFilter: 'all',
      busy: '',
      scanSeq: 1,
      error: null,
      sessionLost: false,
    };

    const initialTabs = [
      {
        id: 't-console',
        connectionId: 'conn-1',
        type: 'redis-console',
        commandText: 'SELECT 1',
        commandResult: { formatted: 'OK' },
        elapsed: 12,
        sourceMeta: { type: 'console' },
        busy: 'exec',
        error: { kind: 'connection_closed', message: 'lost' },
      },
      {
        id: 't-db0-dirty',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 0,
        key: 'shared:key',
        keyPreview: { key: 'shared:key', exists: true, keyType: 'string', stringValue: 'orig0' },
        redisDraft: { stringDraft: 'unsaved db0 value' },
        saveMessage: null,
        error: null,
      },
      {
        id: 't-db0-clean',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 0,
        key: 'db0:clean',
        redisDraft: null,
      },
      {
        id: 't-other-conn',
        connectionId: 'conn-2',
        type: 'redis-key',
        db: 0,
        key: 'other:key',
        redisDraft: { stringDraft: 'other connection draft' },
      },
    ];

    // 1. Console runs SELECT 1 -> session switches to DB 1; clean DB 0 tab closes, dirty DB 0 tab remains bound to db 0.
    const afterSelect1 = reconcileRedisDbChange(initialSession, initialTabs, 1, {
      originConsoleTabId: 't-console',
      hasTabChanges: hasChanges,
    });
    assert.equal(afterSelect1.changed, true);
    assert.equal(afterSelect1.session.info.db, 1);

    // 2. User opens the same-name key on active DB 1 with an unsaved edit.
    const tabsBeforeReconnect = [
      ...afterSelect1.workTabs,
      {
        id: 't-db1-dirty',
        connectionId: 'conn-1',
        type: 'redis-key',
        db: 1,
        key: 'shared:key',
        keyPreview: { key: 'shared:key', exists: true, keyType: 'string', stringValue: 'orig1' },
        redisDraft: { stringDraft: 'unsaved db1 value' },
        busy: 'load',
        error: { kind: 'connection_closed', message: 'lost' },
      },
    ];

    const priorSession = afterSelect1.session;
    const incomingSameDb1 = {
      connectionId: 'conn-reconnected',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 1, dbSize: 1 },
    };

    // 3. Reconnect guard identifies ONLY the stale DB 0 draft tab, labels it as db0 (not db1), and disables Save.
    const tabsToProtect = findTabsDroppedOnReconnect(priorSession, incomingSameDb1, tabsBeforeReconnect);
    assert.deepEqual(
      tabsToProtect.map(tab => tab.id),
      ['t-db0-dirty'],
    );
    const guardedTab = tabsToProtect[0];
    const activeDb1Tab = tabsBeforeReconnect.find(tab => tab.id === 't-db1-dirty');
    assert.equal(tabDatabaseLabel(guardedTab, priorSession), 'db0');
    assert.equal(tabDatabaseLabel(activeDb1Tab, priorSession), 'db1');
    assert.equal(canSaveGuardedTab(guardedTab, priorSession, redisSaveInput(guardedTab)), false);
    assert.equal(canSaveGuardedTab(activeDb1Tab, priorSession, redisSaveInput(activeDb1Tab)), true);

    // 4. Cancel or Review aborts handleConnected before migration, keeping prior session and all tabs intact.
    const snapshotSession = structuredClone(priorSession);
    const snapshotTabs = structuredClone(tabsBeforeReconnect);
    const runReconnectGuardOutcome = action => {
      if (action === 'cancel' || action === 'review') {
        return {
          accepted: false,
          session: priorSession,
          workTabs: tabsBeforeReconnect,
          activeWorkTabId: action === 'review' ? guardedTab.id : 't-db1-dirty',
        };
      }
      const { migrated, firstMigratedId } = migrateTabsOnReconnect(
        priorSession,
        incomingSameDb1,
        tabsBeforeReconnect,
      );
      return {
        accepted: true,
        session: { ...priorSession, id: incomingSameDb1.connectionId, info: incomingSameDb1.info },
        workTabs: migrated,
        firstMigratedId,
      };
    };

    for (const abortAction of ['cancel', 'review']) {
      const aborted = runReconnectGuardOutcome(abortAction);
      assert.equal(aborted.accepted, false);
      assert.deepEqual(aborted.session, snapshotSession);
      assert.deepEqual(aborted.workTabs, snapshotTabs);
      if (abortAction === 'review') {
        assert.equal(aborted.activeWorkTabId, 't-db0-dirty');
      }
    }

    // 5. Accepting Discard drops ONLY the DB 0 draft tab and migrates ONLY the DB 1 tab + console tab to the new connectionId.
    const accepted = runReconnectGuardOutcome('discard');
    assert.equal(accepted.accepted, true);
    assert.equal(accepted.firstMigratedId, 't-console');
    assert.deepEqual(
      accepted.workTabs.map(tab => ({ id: tab.id, connectionId: tab.connectionId })),
      [
        { id: 't-console', connectionId: 'conn-reconnected' },
        { id: 't-other-conn', connectionId: 'conn-2' },
        { id: 't-db1-dirty', connectionId: 'conn-reconnected' },
      ],
    );

    const migratedConsole = accepted.workTabs.find(tab => tab.id === 't-console');
    const migratedDb1 = accepted.workTabs.find(tab => tab.id === 't-db1-dirty');
    const untouchedOther = accepted.workTabs.find(tab => tab.id === 't-other-conn');
    assert.deepEqual(migratedConsole.commandResult, { formatted: 'OK' });
    assert.equal(migratedConsole.busy, '');
    assert.equal(migratedConsole.error, null);
    assert.equal(migratedDb1.db, 1);
    assert.equal(migratedDb1.key, 'shared:key');
    assert.deepEqual(migratedDb1.redisDraft, { stringDraft: 'unsaved db1 value' });
    assert.equal(migratedDb1.busy, '');
    assert.equal(migratedDb1.error, null);
    assert.deepEqual(untouchedOther, snapshotTabs.find(tab => tab.id === 't-other-conn'));
  });

  test('migrateTabsOnReconnect handles different-target resets, PostgreSQL preview cleanup, and empty migration results', () => {
    // Redis different-target reconnect drops all key tabs and resets console results while keeping commandText
    const redisPrior = {
      id: 'r-1',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 1 },
    };
    const redisTabs = [
      {
        id: 'rc-1',
        connectionId: 'r-1',
        type: 'redis-console',
        commandText: 'GET foo',
        commandResult: { formatted: '"bar"' },
        elapsed: 9,
        sourceMeta: { type: 'console' },
        busy: 'exec',
        error: { kind: 'connection_closed' },
      },
      { id: 'rk-1', connectionId: 'r-1', type: 'redis-key', db: 1, key: 'foo' },
      { id: 'other-1', connectionId: 'r-2', type: 'redis-key', db: 0, key: 'keep' },
    ];
    const redisDiffIncoming = {
      connectionId: 'r-new',
      engine: 'redis',
      info: { host: '127.0.0.1', port: 6379, db: 2 },
    };
    const redisDiffRes = migrateTabsOnReconnect(redisPrior, redisDiffIncoming, redisTabs);
    assert.equal(redisDiffRes.firstMigratedId, 'rc-1');
    assert.deepEqual(
      redisDiffRes.migrated.map(t => t.id),
      ['rc-1', 'other-1'],
    );
    assert.equal(redisDiffRes.migrated[0].connectionId, 'r-new');
    assert.equal(redisDiffRes.migrated[0].commandText, 'GET foo');
    assert.equal(redisDiffRes.migrated[0].commandResult, null);
    assert.equal(redisDiffRes.migrated[0].elapsed, 0);
    assert.equal(redisDiffRes.migrated[0].sourceMeta, null);
    assert.equal(redisDiffRes.migrated[0].busy, '');
    assert.equal(redisDiffRes.migrated[0].error, null);

    // When all prior-connection tabs are dropped, firstMigratedId is null (signals default tab creation)
    const onlyKeysRes = migrateTabsOnReconnect(redisPrior, redisDiffIncoming, [redisTabs[1], redisTabs[2]]);
    assert.equal(onlyKeysRes.firstMigratedId, null);
    assert.deepEqual(
      onlyKeysRes.migrated.map(t => t.id),
      ['other-1'],
    );

    // PostgreSQL same-target reconnect drops mismatched-DB preview, keeps matching preview (clearing dataError/ddlError) and query results
    const pgPrior = {
      id: 'pg-1',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_b' },
    };
    const pgTabs = [
      {
        id: 'pq-1',
        connectionId: 'pg-1',
        type: 'pg-query',
        sql: 'SELECT 1;',
        result: { rows: [['1']] },
        elapsed: 5,
        sourceMeta: { type: 'query' },
        busy: 'exec',
        error: { kind: 'connection_closed' },
      },
      {
        id: 'pp-old',
        connectionId: 'pg-1',
        type: 'pg-preview',
        database: 'app_a',
        stagedDeletes: ['r1'],
      },
      {
        id: 'pp-cur',
        connectionId: 'pg-1',
        type: 'pg-preview',
        database: 'app_b',
        stagedDeletes: ['r2'],
        dataError: { kind: 'connection_closed' },
        ddlError: { kind: 'connection_closed' },
        busy: 'load',
        error: { kind: 'connection_closed' },
      },
      { id: 'pp-other', connectionId: 'pg-2', type: 'pg-preview', database: 'app_a' },
    ];
    const pgSameIncoming = {
      connectionId: 'pg-new',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_b' },
    };
    const pgSameRes = migrateTabsOnReconnect(pgPrior, pgSameIncoming, pgTabs);
    assert.equal(pgSameRes.firstMigratedId, 'pq-1');
    assert.deepEqual(
      pgSameRes.migrated.map(t => ({ id: t.id, connectionId: t.connectionId })),
      [
        { id: 'pq-1', connectionId: 'pg-new' },
        { id: 'pp-cur', connectionId: 'pg-new' },
        { id: 'pp-other', connectionId: 'pg-2' },
      ],
    );
    assert.deepEqual(pgSameRes.migrated[0].result, { rows: [['1']] });
    assert.equal(pgSameRes.migrated[1].dataError, null);
    assert.equal(pgSameRes.migrated[1].ddlError, null);
    assert.equal(pgSameRes.migrated[1].busy, '');
    assert.equal(pgSameRes.migrated[1].error, null);
    assert.deepEqual(pgSameRes.migrated[1].stagedDeletes, ['r2']);

    // PostgreSQL different-target reconnect drops all previews and resets query result
    const pgDiffIncoming = {
      connectionId: 'pg-other-db',
      engine: 'postgres',
      info: { host: 'db.local', port: 5432, database: 'app_c' },
    };
    const pgDiffRes = migrateTabsOnReconnect(pgPrior, pgDiffIncoming, pgTabs);
    assert.equal(pgDiffRes.firstMigratedId, 'pq-1');
    assert.deepEqual(
      pgDiffRes.migrated.map(t => t.id),
      ['pq-1', 'pp-other'],
    );
    assert.equal(pgDiffRes.migrated[0].sql, 'SELECT 1;');
    assert.equal(pgDiffRes.migrated[0].result, null);
    assert.equal(pgDiffRes.migrated[0].elapsed, 0);
    assert.equal(pgDiffRes.migrated[0].sourceMeta, null);

    // Non-reconnect (null prior) and cross-engine inputs leave tabs intact with null firstMigratedId
    const nullPriorRes = migrateTabsOnReconnect(null, pgSameIncoming, pgTabs);
    assert.equal(nullPriorRes.firstMigratedId, null);
    assert.deepEqual(nullPriorRes.migrated, pgTabs);
    const crossEngineRes = migrateTabsOnReconnect(pgPrior, redisDiffIncoming, pgTabs);
    assert.equal(crossEngineRes.firstMigratedId, null);
    assert.deepEqual(crossEngineRes.migrated, pgTabs);
  });
});
