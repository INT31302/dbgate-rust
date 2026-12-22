import test, { describe, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { get } from 'svelte/store';
import { MESSAGES, locale, setLocale, toggleLocale, t } from '../../src/i18n.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const srcDir = path.resolve(__dirname, '../../src');

const origDocument = globalThis.document;

function extractPlaceholders(str) {
  return [...new Set([...String(str).matchAll(/\{(\w+)\}/g)].map(m => m[1]))].sort();
}

afterEach(() => {
  setLocale('ko');
  if (origDocument === undefined) {
    delete globalThis.document;
  } else {
    globalThis.document = origDocument;
  }
});

describe('i18n.js — dictionary parity & integrity', () => {
  test('ko and en dictionaries have identical key sets', () => {
    const koKeys = Object.keys(MESSAGES.ko).sort();
    const enKeys = Object.keys(MESSAGES.en).sort();
    assert.ok(koKeys.length > 500, `expected >500 i18n keys, got ${koKeys.length}`);
    assert.deepEqual(
      koKeys.filter(k => !(k in MESSAGES.en)),
      [],
      'keys present only in ko',
    );
    assert.deepEqual(
      enKeys.filter(k => !(k in MESSAGES.ko)),
      [],
      'keys present only in en',
    );
  });

  test('no translation value in ko or en is missing, non-string, or blank', () => {
    for (const lang of ['ko', 'en']) {
      for (const [key, val] of Object.entries(MESSAGES[lang])) {
        assert.equal(typeof val, 'string', `${lang}.${key} must be a string`);
        assert.ok(val.trim().length > 0, `${lang}.${key} must not be empty or whitespace`);
      }
    }
  });

  test('interpolation placeholders match 1:1 between ko and en for every key', () => {
    for (const key of Object.keys(MESSAGES.ko)) {
      const koPh = extractPlaceholders(MESSAGES.ko[key]);
      const enPh = extractPlaceholders(MESSAGES.en[key]);
      assert.deepEqual(koPh, enPh, `placeholder mismatch on key "${key}"`);
    }
  });

  test('every static t(lang, literalKey) call in src/ resolves to a defined ko & en message', () => {
    const files = fs
      .readdirSync(srcDir)
      .filter(f => f.endsWith('.js') || f.endsWith('.svelte'));
    assert.ok(files.length > 0);

    const checked = new Set();
    const missing = [];
    // Only match string literals that are complete arguments (followed by `,` or `)`), not prefixes like `'pg.kind.' + kind`.
    const pattern = /\bt\(\s*(?:lang|\$locale|['"]ko['"]|['"]en['"])\s*,\s*'([a-zA-Z0-9_.-]+)'\s*[,)]/g;

    for (const file of files) {
      const content = fs.readFileSync(path.join(srcDir, file), 'utf8');
      for (const match of content.matchAll(pattern)) {
        const key = match[1];
        checked.add(key);
        if (!(key in MESSAGES.ko) || !(key in MESSAGES.en)) {
          missing.push(`${file}: ${key}`);
        }
      }
    }

    assert.ok(checked.size >= 400, `expected >=400 static keys checked, got ${checked.size}`);
    assert.deepEqual(missing, [], `missing i18n keys referenced in src/: ${missing.join(', ')}`);
  });
});

describe('i18n.js — t() lookup, interpolation, and fallback', () => {
  test('translates known keys in ko and en', () => {
    assert.equal(t('ko', 'error.auth'), '인증 실패');
    assert.equal(t('en', 'error.auth'), 'Authentication failed');
  });

  test('interpolates single and multiple parameters, including numeric 0 and Korean values', () => {
    assert.equal(t('ko', 'shell.connectionCount', { count: 0 }), '연결 0');
    assert.equal(t('en', 'shell.connectionCount', { count: 3 }), '3 connected');
    assert.equal(
      t('ko', 'pg.saveSuccess', { inserted: 2, updated: 0, deleted: 1 }),
      '저장 완료: 추가 2건 · 수정 0건 · 삭제 1건',
    );
    assert.equal(
      t('en', 'ux.guard', { target: '주문_항목' }),
      'Save changes to 주문_항목?',
    );
  });

  test('preserves raw placeholder token when param is omitted or undefined', () => {
    assert.equal(t('en', 'ux.guard', {}), 'Save changes to {target}?');
    assert.equal(t('ko', 'ux.guard', { target: undefined }), '{target}의 변경 사항을 저장하시겠습니까?');
    assert.equal(t('en', 'ux.guard'), 'Save changes to {target}?');
  });

  test('falls back to ko for unknown locale and returns raw key when missing everywhere', () => {
    assert.equal(t('fr', 'error.sql'), MESSAGES.ko['error.sql']);
    assert.equal(t(undefined, 'error.sql'), MESSAGES.ko['error.sql']);
    assert.equal(t('en', 'nonexistent.missing.key'), 'nonexistent.missing.key');
    assert.equal(t('ko', 'nonexistent.missing.key', { x: 1 }), 'nonexistent.missing.key');
  });
});

describe('i18n.js — locale store and document sync', () => {
  test('setLocale normalizes to ko or en and toggleLocale flips between them', () => {
    assert.equal(get(locale), 'ko');
    setLocale('en');
    assert.equal(get(locale), 'en');
    toggleLocale();
    assert.equal(get(locale), 'ko');
    toggleLocale();
    assert.equal(get(locale), 'en');
    setLocale('jp');
    assert.equal(get(locale), 'ko');
  });

  test('updates document.documentElement.lang when document exists', () => {
    globalThis.document = { documentElement: { lang: '' } };
    setLocale('en');
    assert.equal(globalThis.document.documentElement.lang, 'en');
    toggleLocale();
    assert.equal(globalThis.document.documentElement.lang, 'ko');
  });
});
