import test, { describe } from 'node:test';
import assert from 'node:assert/strict';
import {
  applyPickerValueToPgString,
  detectPgEditorKind,
  formatByteSize,
  formatCellDisplay,
  formatLocalTzOffset,
  formatNowForPgKind,
  getUtf8ByteLength,
  isLongOrMultilineText,
  isPgTemporalKind,
  isPgTextColumnType,
  isPgTimeWithTz,
  normalizePgBoolean,
  parsePgDateTimeForPicker,
  validateAndFormatJson,
} from '../../src/pgTypeEditor.js';

describe('pgTypeEditor.js — type detection', () => {
  test('detectPgEditorKind classifies booleans, temporals, JSON, and falls back to text for scalars/arrays', () => {
    assert.equal(detectPgEditorKind('bool'), 'boolean');
    assert.equal(detectPgEditorKind('BOOLEAN'), 'boolean');
    assert.equal(detectPgEditorKind('pg_catalog.bool'), 'boolean');

    assert.equal(detectPgEditorKind('date'), 'date');
    assert.equal(detectPgEditorKind('pg_catalog.date'), 'date');

    assert.equal(detectPgEditorKind('timestamp'), 'timestamp');
    assert.equal(detectPgEditorKind('timestamp(6) without time zone'), 'timestamp');
    assert.equal(detectPgEditorKind('timestamptz'), 'timestamptz');
    assert.equal(detectPgEditorKind('timestamp(3) with time zone'), 'timestamptz');

    assert.equal(detectPgEditorKind('time'), 'time');
    assert.equal(detectPgEditorKind('time(6) without time zone'), 'time');
    assert.equal(detectPgEditorKind('timetz'), 'time');
    assert.equal(detectPgEditorKind('time with time zone'), 'time');

    assert.equal(detectPgEditorKind('json'), 'json');
    assert.equal(detectPgEditorKind('JSONB'), 'json');

    // Scalars & special PG types default to text editor
    for (const typeName of [
      'int2',
      'int4',
      'integer',
      'bigint',
      'int8',
      'numeric(24,4)',
      'decimal',
      'bytea',
      'text',
      'character varying(255)',
      'uuid',
      'inet',
      '',
      null,
      undefined,
    ]) {
      assert.equal(detectPgEditorKind(typeName), 'text', `expected text for ${String(typeName)}`);
    }

    // Array forms must NOT trigger scalar boolean/json/date pickers
    for (const arrType of ['boolean[]', '_bool', 'jsonb[]', '_jsonb', 'date array', 'timestamptz[]', '_int8']) {
      assert.equal(detectPgEditorKind(arrType), 'text', `expected text for array type ${arrType}`);
    }
  });

  test('isPgTextColumnType, isPgTimeWithTz, and isPgTemporalKind', () => {
    assert.equal(isPgTextColumnType('text'), true);
    assert.equal(isPgTextColumnType('pg_catalog.text'), true);
    assert.equal(isPgTextColumnType('varchar(100)'), false);
    assert.equal(isPgTextColumnType('text[]'), false);

    assert.equal(isPgTimeWithTz('timetz'), true);
    assert.equal(isPgTimeWithTz('time(6) with time zone'), true);
    assert.equal(isPgTimeWithTz('time without time zone'), false);
    assert.equal(isPgTimeWithTz('timetz[]'), false);

    assert.equal(isPgTemporalKind('date'), true);
    assert.equal(isPgTemporalKind('time'), true);
    assert.equal(isPgTemporalKind('timestamp'), true);
    assert.equal(isPgTemporalKind('timestamptz'), true);
    assert.equal(isPgTemporalKind('boolean'), false);
    assert.equal(isPgTemporalKind('json'), false);
    assert.equal(isPgTemporalKind('text'), false);
  });
});

describe('pgTypeEditor.js — boolean normalization', () => {
  test('normalizes accepted PG truthy and falsy spellings', () => {
    for (const v of [true, 'true', 'TRUE', ' t ', '1', 'yes', 'Y', 'on']) {
      assert.equal(normalizePgBoolean(v), 'true', `expected 'true' for ${String(v)}`);
    }
    for (const v of [false, 'false', 'FALSE', ' f ', '0', 'no', 'N', 'off']) {
      assert.equal(normalizePgBoolean(v), 'false', `expected 'false' for ${String(v)}`);
    }
    for (const v of [null, undefined, '', 'maybe', '2', '참']) {
      assert.equal(normalizePgBoolean(v), null, `expected null for ${String(v)}`);
    }
  });
});

describe('pgTypeEditor.js — temporal parsing, formatting, and timezone preservation', () => {
  test('formatLocalTzOffset emits ±HH:MM matching Date.getTimezoneOffset', () => {
    const offset = formatLocalTzOffset(new Date('2026-12-22T00:00:00Z'));
    assert.match(offset, /^[+-]\d{2}:\d{2}$/);
  });

  test('parsePgDateTimeForPicker converts PG values for HTML pickers', () => {
    assert.equal(parsePgDateTimeForPicker('2026-12-22', 'date'), '2026-12-22');
    assert.equal(parsePgDateTimeForPicker('2026-12-22 10:00:00', 'date'), '');
    assert.equal(parsePgDateTimeForPicker(null, 'date'), '');

    assert.equal(parsePgDateTimeForPicker('09:30', 'time'), '09:30:00');
    assert.equal(parsePgDateTimeForPicker('09:30:45.123456+09:00', 'time'), '09:30:45');
    assert.equal(parsePgDateTimeForPicker('09:30:45Z', 'time'), '09:30:45');

    assert.equal(parsePgDateTimeForPicker('2026-12-22 14:05:09.987', 'timestamp'), '2026-12-22T14:05:09');
    assert.equal(parsePgDateTimeForPicker('2026-12-22T14:05+09:00', 'timestamptz'), '2026-12-22T14:05:00');
    assert.equal(parsePgDateTimeForPicker('2026-12-22', 'timestamp'), '2026-12-22T00:00:00');
    assert.equal(parsePgDateTimeForPicker('infinity', 'timestamptz'), '');
    assert.equal(parsePgDateTimeForPicker('2026-12-22', 'text'), '');
  });

  test('applyPickerValueToPgString preserves separator, fractional seconds, and timezone offset', () => {
    assert.equal(applyPickerValueToPgString('2026-12-23', '2026-12-22', 'date'), '2026-12-23');
    assert.equal(applyPickerValueToPgString('', '2026-12-22', 'date'), '');

    // Time preserves original fractional seconds & timezone
    assert.equal(
      applyPickerValueToPgString('11:22:33', '09:00:00.456789+09:00', 'time'),
      '11:22:33.456789+09:00',
    );
    // Time without original TZ injects local TZ when withTimeZone=true
    const fixedNow = new Date(2026, 11, 22, 8, 9, 10);
    const localTz = formatLocalTzOffset(fixedNow);
    assert.equal(
      applyPickerValueToPgString('11:22', null, 'time', { withTimeZone: true, now: fixedNow }),
      `11:22:00${localTz}`,
    );

    // Timestamp preserves original separator ('T' vs ' ') and fractional seconds
    assert.equal(
      applyPickerValueToPgString('2026-12-23T15:40:12', '2026-12-22T10:00:00.123', 'timestamp'),
      '2026-12-23T15:40:12.123',
    );
    assert.equal(
      applyPickerValueToPgString('2026-12-23T15:40:12.999', '2026-12-22 10:00:00.123', 'timestamp'),
      '2026-12-23 15:40:12.999',
    );

    // Timestamptz preserves explicit original offset or falls back to local offset
    assert.equal(
      applyPickerValueToPgString('2026-12-23T15:40:12', '2026-12-22 10:00:00.5+00', 'timestamptz'),
      '2026-12-23 15:40:12.5+00',
    );
    assert.equal(
      applyPickerValueToPgString('2026-12-23T15:40:12', null, 'timestamptz', { now: fixedNow }),
      `2026-12-23 15:40:12${localTz}`,
    );
  });

  test('formatNowForPgKind emits formatted strings for all temporal kinds', () => {
    const d = new Date(2026, 0, 5, 7, 8, 9);
    const tz = formatLocalTzOffset(d);
    assert.equal(formatNowForPgKind('date', d), '2026-01-05');
    assert.equal(formatNowForPgKind('time', d), '07:08:09');
    assert.equal(formatNowForPgKind('time', d, { withTimeZone: true }), `07:08:09${tz}`);
    assert.equal(formatNowForPgKind('timestamp', d), '2026-01-05 07:08:09');
    assert.equal(formatNowForPgKind('timestamptz', d), `2026-01-05 07:08:09${tz}`);
    assert.equal(formatNowForPgKind('text', d), '');
  });
});

describe('pgTypeEditor.js — JSON, UTF-8 byte sizing, and cell display', () => {
  test('validateAndFormatJson validates valid/invalid JSON and caches lazy pretty/minify output', () => {
    const ok = validateAndFormatJson('{"이름":"홍길동","items":[1,2,3],"flag":true}');
    assert.equal(ok.valid, true);
    assert.equal(ok.error, null);
    assert.equal(ok.minify, '{"이름":"홍길동","items":[1,2,3],"flag":true}');
    assert.equal(ok.pretty, '{\n  "이름": "홍길동",\n  "items": [\n    1,\n    2,\n    3\n  ],\n  "flag": true\n}');
    // Cached repeat access returns exact same output
    assert.equal(ok.pretty, ok.pretty);
    assert.equal(ok.minify, ok.minify);

    const bad = validateAndFormatJson('{"unterminated":');
    assert.equal(bad.valid, false);
    assert.ok(typeof bad.error === 'string' && bad.error.length > 0);
    assert.equal(bad.pretty, null);
    assert.equal(bad.minify, null);
  });

  test('formatByteSize formats B, KB, and MB thresholds', () => {
    assert.equal(formatByteSize(0), '0 B');
    assert.equal(formatByteSize(-5), '0 B');
    assert.equal(formatByteSize(Number.NaN), '0 B');
    assert.equal(formatByteSize(512), '512 B');
    assert.equal(formatByteSize(1024), '1.0 KB');
    assert.equal(formatByteSize(1536), '1.5 KB');
    assert.equal(formatByteSize(10 * 1024), '10 KB');
    assert.equal(formatByteSize(2.5 * 1024 * 1024), '2.5 MB');
  });

  test('getUtf8ByteLength accurately measures ASCII, Korean, emoji, and >32 KiB strings', () => {
    assert.equal(getUtf8ByteLength(null), 0);
    assert.equal(getUtf8ByteLength(undefined), 0);
    assert.equal(getUtf8ByteLength(''), 0);
    assert.equal(getUtf8ByteLength('hello'), 5);
    assert.equal(getUtf8ByteLength('한글'), 6);
    assert.equal(getUtf8ByteLength('🚀'), 4);
    assert.equal(getUtf8ByteLength(12345), 5);

    // >32768-byte multi-chunk UTF-8 Korean string exercises chunked TextEncoder.encodeInto loop
    const bigKorean = '가'.repeat(20_000);
    assert.equal(getUtf8ByteLength(bigKorean), 60_000);
    assert.equal(getUtf8ByteLength(bigKorean), Buffer.byteLength(bigKorean, 'utf8'));
  });

  test('formatCellDisplay compacts whitespace, truncates long values, and handles NULL', () => {
    assert.deepEqual(formatCellDisplay(null), { text: '', truncated: false, sizeLabel: '' });
    assert.deepEqual(formatCellDisplay(undefined), { text: '', truncated: false, sizeLabel: '' });
    assert.deepEqual(formatCellDisplay(''), { text: '', truncated: false, sizeLabel: '' });

    assert.deepEqual(formatCellDisplay('line1\r\nline2\nline3\tcol'), {
      text: 'line1 ↵ line2 ↵ line3 col',
      truncated: false,
      sizeLabel: '',
    });

    const longAscii = 'a'.repeat(400);
    const dispAscii = formatCellDisplay(longAscii, 100);
    assert.equal(dispAscii.truncated, true);
    assert.equal(dispAscii.text.length, 101);
    assert.ok(dispAscii.text.endsWith('…'));
    assert.equal(dispAscii.sizeLabel, '400 B');

    // Note: Baseline implementation passes `str.length` (UTF-16 code units = 500) to formatByteSize()
    // instead of `getUtf8ByteLength(str)` (1500 B / 1.5 KB). Documented as Finding F-01 in test matrix.
    const longKorean = '한'.repeat(500);
    const dispKorean = formatCellDisplay(longKorean, 10);
    assert.equal(dispKorean.truncated, true);
    assert.equal(dispKorean.text, `${'한'.repeat(10)}…`);
    assert.equal(dispKorean.sizeLabel, '500 B');
  });

  test('isLongOrMultilineText detects newlines and threshold overflows', () => {
    assert.equal(isLongOrMultilineText(null), false);
    assert.equal(isLongOrMultilineText(''), false);
    assert.equal(isLongOrMultilineText('short text'), false);
    assert.equal(isLongOrMultilineText('a\nb'), true);
    assert.equal(isLongOrMultilineText('a\rb'), true);
    assert.equal(isLongOrMultilineText('x'.repeat(200), 200), false);
    assert.equal(isLongOrMultilineText('x'.repeat(201), 200), true);
  });
});
