import test, { describe, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import {
  colors,
  connectionColor,
  connectionName,
  loadAppearance,
  saveAppearance,
} from '../../src/connectionAppearance.js';

const origLocalStorage = globalThis.localStorage;

function createMockStorage() {
  const map = new Map();
  return {
    map,
    getItem(k) {
      return map.has(k) ? map.get(k) : null;
    },
    setItem(k, v) {
      map.set(k, String(v));
    },
    removeItem(k) {
      map.delete(k);
    },
  };
}

let mockStorage;

beforeEach(() => {
  mockStorage = createMockStorage();
  globalThis.localStorage = mockStorage;
});

afterEach(() => {
  if (origLocalStorage === undefined) {
    delete globalThis.localStorage;
  } else {
    globalThis.localStorage = origLocalStorage;
  }
});

describe('connectionAppearance.js — palette & display helpers', () => {
  test('exports 6 valid hex palette colors', () => {
    assert.equal(colors.length, 6);
    for (const hex of colors) {
      assert.match(hex, /^#[0-9a-f]{6}$/i);
    }
  });

  test('connectionName prefers profileName and falls back to host:port', () => {
    assert.equal(
      connectionName({ profileName: '운영 PG', info: { host: '127.0.0.1', port: 5432 } }),
      '운영 PG',
    );
    assert.equal(
      connectionName({ profileName: '', info: { host: 'db.local', port: 55432 } }),
      'db.local:55432',
    );
  });

  test('connectionColor prioritizes explicit color > production > engine default', () => {
    assert.equal(connectionColor({ color: '#60d6b0', production: true, engine: 'redis' }), '#60d6b0');
    assert.equal(connectionColor({ color: '', production: true, engine: 'postgres' }), '#ff8585');
    assert.equal(connectionColor({ color: '', production: false, engine: 'redis' }), '#ff9d70');
    assert.equal(connectionColor({ color: '', production: false, engine: 'postgres' }), '#74baff');
  });
});

describe('connectionAppearance.js — loadAppearance & saveAppearance persistence', () => {
  test('returns fallback when profileId is missing or not stored', () => {
    assert.deepEqual(loadAppearance(null, { color: '#74baff', production: 1 }), {
      color: '#74baff',
      production: true,
    });
    assert.deepEqual(loadAppearance('missing-profile-1', {}), { color: '', production: false });
  });

  test('saves, caches, sanitizes invalid colors, and deletes appearance entries', () => {
    const id = 'prof-appear-1';
    saveAppearance(id, { color: colors[1], production: true });
    assert.deepEqual(loadAppearance(id), { color: colors[1], production: true });
    assert.equal(
      mockStorage.getItem('dbgate.appearance.' + id),
      JSON.stringify({ color: colors[1], production: true }),
    );

    // Invalid color outside palette is sanitized to ''
    saveAppearance(id, { color: '#000000', production: 'yes' });
    assert.deepEqual(loadAppearance(id), { color: '', production: false });

    // Removing appearance clears cache and localStorage
    saveAppearance(id, null);
    assert.equal(mockStorage.getItem('dbgate.appearance.' + id), null);
    assert.deepEqual(loadAppearance(id, { color: colors[2], production: false }), {
      color: colors[2],
      production: false,
    });
  });

  test('reads persisted appearance from localStorage and ignores corrupt JSON', () => {
    const validId = 'prof-stored-valid';
    mockStorage.setItem(
      'dbgate.appearance.' + validId,
      JSON.stringify({ color: colors[4], production: true }),
    );
    assert.deepEqual(loadAppearance(validId), { color: colors[4], production: true });

    const corruptId = 'prof-stored-corrupt';
    mockStorage.setItem('dbgate.appearance.' + corruptId, '{bad-json');
    assert.deepEqual(loadAppearance(corruptId, { color: colors[0], production: true }), {
      color: colors[0],
      production: true,
    });
  });

  test('tolerates throwing localStorage during saveAppearance', () => {
    globalThis.localStorage = {
      getItem() {
        throw new Error('blocked');
      },
      setItem() {
        throw new Error('blocked');
      },
      removeItem() {
        throw new Error('blocked');
      },
    };
    const id = 'prof-throw-1';
    assert.doesNotThrow(() => saveAppearance(id, { color: colors[0], production: true }));
    // In-memory cache still serves the saved appearance for the current session
    assert.deepEqual(loadAppearance(id), { color: colors[0], production: true });
  });
});
