import test, { describe, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { readWorkspace, rememberWorkspace } from '../../src/workspaceRestore.js';

const STORAGE_KEY = 'dbgate.tauri.openConnections';
const origLocalStorage = globalThis.localStorage;

function createMockStorage(initial = {}) {
  const store = new Map(Object.entries(initial));
  let setCalls = 0;
  return {
    get setCalls() {
      return setCalls;
    },
    getItem(k) {
      return store.has(k) ? store.get(k) : null;
    },
    setItem(k, v) {
      setCalls += 1;
      store.set(k, String(v));
    },
    removeItem(k) {
      store.delete(k);
    },
    clear() {
      store.clear();
    },
  };
}

const sampleProfiles = [
  { id: 'p-kc', saveSecrets: true },
  { id: 'p-plain', saveSecrets: false },
  { id: 'p-kc2', saveSecrets: true },
  { id: 'p-r1', saveSecrets: true },
  { id: 'p-r2', saveSecrets: true },
  { id: 'p-r3', saveSecrets: true },
  { id: 'p-r4', saveSecrets: true },
];

beforeEach(() => {
  globalThis.localStorage = createMockStorage();
  // Sync workspaceRestore's module-level lastPersistedValue cache with fresh empty storage
  readWorkspace([]);
});

afterEach(() => {
  if (origLocalStorage === undefined) {
    delete globalThis.localStorage;
  } else {
    globalThis.localStorage = origLocalStorage;
  }
});

describe('workspaceRestore.js — readWorkspace', () => {
  test('returns empty defaults when storage is empty or corrupt JSON', () => {
    assert.deepEqual(readWorkspace(sampleProfiles), {
      entries: new Map(),
      recent: [],
      active: null,
    });

    globalThis.localStorage.setItem(STORAGE_KEY, '{not-valid-json');
    assert.deepEqual(readWorkspace(sampleProfiles), {
      entries: new Map(),
      recent: [],
      active: null,
    });
  });

  test('restores only eligible profiles (saveSecrets or passwordless), caps recent to 5, validates active', () => {
    globalThis.localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        connections: [
          { id: 'p-kc', passwordless: false, database: 'mvp_primary' },
          // saveSecrets=false WITHOUT passwordless=true must be skipped
          { id: 'p-plain', passwordless: false, database: 'db1' },
          // unknown / deleted profile must be skipped
          { id: 'deleted-id', passwordless: true, database: 'gone' },
          // non-string database normalized to null
          { id: 'p-kc2', passwordless: true, database: 123 },
        ],
        recent: ['deleted-id', 'p-kc', 'p-plain', 'p-kc2', 'p-r1', 'p-r2', 'p-r3'],
        active: 'p-kc',
      }),
    );

    const res = readWorkspace(sampleProfiles);
    assert.deepEqual([...res.entries.keys()], ['p-kc', 'p-kc2']);
    assert.deepEqual(res.entries.get('p-kc'), {
      id: 'p-kc',
      passwordless: false,
      database: 'mvp_primary',
    });
    assert.deepEqual(res.entries.get('p-kc2'), {
      id: 'p-kc2',
      passwordless: true,
      database: null,
    });
    assert.deepEqual(res.recent, ['p-kc', 'p-plain', 'p-kc2', 'p-r1', 'p-r2']);
    assert.equal(res.active, 'p-kc');
  });

  test('restores saveSecrets=false profile when explicitly passwordless=true and resets stale active', () => {
    globalThis.localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        connections: [{ id: 'p-plain', passwordless: true, database: '0' }],
        recent: [],
        active: 'p-kc', // not in restored connections
      }),
    );
    const res = readWorkspace(sampleProfiles);
    assert.deepEqual(res.entries.get('p-plain'), {
      id: 'p-plain',
      passwordless: true,
      database: '0',
    });
    assert.equal(res.active, null);
  });
});

describe('workspaceRestore.js — rememberWorkspace', () => {
  test('persists eligible active & pending connections, filters unknown IDs, and deduplicates writes', () => {
    const storage = createMockStorage();
    globalThis.localStorage = storage;
    readWorkspace([]);

    const pending = new Map([
      ['p-kc2', { id: 'p-kc2', passwordless: false, database: 'analytics' }],
      ['deleted-id', { id: 'deleted-id', passwordless: false, database: null }],
    ]);

    const sessions = [
      // Eligible Keychain profile
      { profileId: 'p-kc', passwordless: false, restoreDatabase: 'mvp_primary', skipRestore: false },
      // Marked skipRestore -> must be omitted
      { profileId: 'p-r1', passwordless: false, restoreDatabase: 'db', skipRestore: true },
      // No saveSecrets and not passwordless -> must be omitted
      { profileId: 'p-plain', passwordless: false, restoreDatabase: 'db', skipRestore: false },
      // Unsaved ad-hoc session (no profileId) -> must never be persisted
      { profileId: null, passwordless: true, restoreDatabase: 'adhoc' },
    ];

    rememberWorkspace(sessions, 'p-kc', pending, sampleProfiles, ['p-kc', 'deleted-id', 'p-plain']);
    assert.equal(storage.setCalls, 1);

    const written = JSON.parse(storage.getItem(STORAGE_KEY));
    assert.deepEqual(written, {
      connections: [
        { id: 'p-kc2', passwordless: false, database: 'analytics' },
        { id: 'p-kc', passwordless: false, database: 'mvp_primary' },
      ],
      recent: ['p-kc', 'p-plain'],
      active: 'p-kc',
    });

    // Identical write is deduplicated without hitting localStorage.setItem again
    rememberWorkspace(sessions, 'p-kc', pending, sampleProfiles, ['p-kc', 'deleted-id', 'p-plain']);
    assert.equal(storage.setCalls, 1);

    // Changing active to an excluded profile writes active: null
    rememberWorkspace(sessions, 'p-r1', pending, sampleProfiles, ['p-kc', 'p-plain']);
    assert.equal(storage.setCalls, 2);
    assert.equal(JSON.parse(storage.getItem(STORAGE_KEY)).active, null);
  });

  test('degrades gracefully when localStorage throws', () => {
    globalThis.localStorage = {
      getItem() {
        throw new Error('SecurityError');
      },
      setItem() {
        throw new Error('QuotaExceededError');
      },
    };
    assert.deepEqual(readWorkspace(sampleProfiles), {
      entries: new Map(),
      recent: [],
      active: null,
    });
    assert.doesNotThrow(() => {
      rememberWorkspace(
        [{ profileId: 'p-kc', passwordless: false, restoreDatabase: 'db' }],
        'p-kc',
        new Map(),
        sampleProfiles,
        ['p-kc'],
      );
    });
  });
});
