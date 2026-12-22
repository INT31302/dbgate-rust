import test, { describe, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import {
  buildExportFilename,
  copyTextToClipboard,
  disambiguateColumns,
  formatCsv,
  formatJson,
  formatMarkdown,
  formatRowJson,
  formatRowTsv,
  formatSqlInsert,
  formatTsv,
} from '../../src/exportFormat.js';

const origNavigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
const origDocumentDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'document');

afterEach(() => {
  if (origNavigatorDescriptor) {
    Object.defineProperty(globalThis, 'navigator', origNavigatorDescriptor);
  } else {
    delete globalThis.navigator;
  }
  if (origDocumentDescriptor) {
    Object.defineProperty(globalThis, 'document', origDocumentDescriptor);
  } else {
    delete globalThis.document;
  }
});

describe('exportFormat.js — disambiguateColumns', () => {
  test('handles duplicates, suffix collisions, empty/null names, and non-arrays', () => {
    assert.deepEqual(disambiguateColumns(['id', 'name', 'id']), ['id', 'name', 'id_2']);
    assert.deepEqual(disambiguateColumns(['id', 'id_2', 'id']), ['id', 'id_2', 'id_3']);
    assert.deepEqual(disambiguateColumns(['', null, undefined, 'col_1']), ['col_1', 'col_2', 'col_3', 'col_1_2']);
    assert.deepEqual(disambiguateColumns(null), []);
  });
});

describe('exportFormat.js — CSV and TSV formatting', () => {
  test('formatCsv quotes commas, double quotes, CR/LF, handles NULL and Korean UTF-8', () => {
    assert.equal(formatCsv([], []), '');
    const csv = formatCsv(
      ['id', '상품명', '비고'],
      [
        [1, '사과, "특품"', '첫 줄\n둘째 줄'],
        [2, null, ''],
        [3, '한글 🚀', undefined],
      ],
    );
    assert.equal(
      csv,
      [
        'id,상품명,비고',
        '1,"사과, ""특품""","첫 줄\n둘째 줄"',
        '2,,',
        '3,한글 🚀,',
      ].join('\r\n'),
    );
  });

  test('formatRowTsv and formatTsv flatten tabs and newlines to spaces', () => {
    assert.equal(formatTsv([], []), '');
    assert.equal(formatRowTsv(['a\tb', 'c\r\nd', null, '한글']), 'a b\tc d\t\t한글');
    assert.equal(
      formatTsv(
        ['col1', 'col2'],
        [
          ['hello\nworld', 'x\ty'],
          [null, '끝'],
        ],
      ),
      'col1\tcol2\nhello world\tx y\n\t끝',
    );
  });
});

describe('exportFormat.js — JSON formatting', () => {
  test('formatRowJson and formatJson disambiguate duplicate columns and preserve NULL vs empty string', () => {
    const rowJson = formatRowJson(['id', 'id', '이름'], ['1', '2', '홍길동']);
    assert.deepEqual(JSON.parse(rowJson), { id: '1', id_2: '2', 이름: '홍길동' });

    const allJson = formatJson(
      ['id', 'label', 'note'],
      [
        ['9007199254740993', null, ''],
        ['2', '한글', undefined],
      ],
    );
    assert.deepEqual(JSON.parse(allJson), [
      { id: '9007199254740993', label: null, note: '' },
      { id: '2', label: '한글', note: null },
    ]);
    assert.equal(formatJson(['a'], []), '[]');
  });
});

describe('exportFormat.js — SQL INSERT formatting', () => {
  test('quotes identifiers, formats NULL/bool/numeric/bigint/strings safely, and escapes single quotes', () => {
    assert.equal(formatSqlInsert([], [['1']]), '');
    assert.equal(formatSqlInsert(['id'], []), '');

    const sql = formatSqlInsert(
      ['id', 'big_id', 'price', 'active', 'tags', 'label'],
      [
        ['1', '9007199254740993', '12345.67', 't', '{1,2}', "O'Reilly 한글"],
        ['2', '-9007199254740993', 'NaN', 'false', null, ''],
        [3, 42, Infinity, true, undefined, "'; DROP TABLE users; --"],
      ],
      {
        schema: 'public',
        table: 'order items',
        columnTypes: ['int4', 'bigint', 'numeric(12,2)', 'pg_catalog.bool', 'int4[]', 'text'],
      },
    );

    const lines = sql.split('\n');
    assert.equal(lines.length, 3);
    assert.equal(
      lines[0],
      `INSERT INTO "public"."order items" ("id", "big_id", "price", "active", "tags", "label") VALUES (1, 9007199254740993, 12345.67, TRUE, '{1,2}', 'O''Reilly 한글');`,
    );
    // 'NaN' is safely quoted rather than emitted as bare identifier
    assert.equal(
      lines[1],
      `INSERT INTO "public"."order items" ("id", "big_id", "price", "active", "tags", "label") VALUES (2, -9007199254740993, 'NaN', FALSE, NULL, '');`,
    );
    assert.equal(
      lines[2],
      `INSERT INTO "public"."order items" ("id", "big_id", "price", "active", "tags", "label") VALUES (3, 42, 'Infinity', TRUE, NULL, '''; DROP TABLE users; --');`,
    );
  });

  test('defaults target table name when schema/table are omitted', () => {
    assert.equal(
      formatSqlInsert(['x'], [['1']]),
      `INSERT INTO "query_result" ("x") VALUES ('1');`,
    );
    assert.equal(
      formatSqlInsert(['x'], [['1']], { table: 'my"tbl' }),
      `INSERT INTO "my""tbl" ("x") VALUES ('1');`,
    );
  });
});

describe('exportFormat.js — Markdown, filename sanitization, and clipboard', () => {
  test('formatMarkdown escapes pipes, turns newlines into <br>, renders NULL', () => {
    assert.equal(formatMarkdown([], []), '');
    assert.equal(
      formatMarkdown(
        ['col|1', '내용'],
        [
          ['a|b', '줄1\r\n줄2'],
          [null, '값'],
        ],
      ),
      [
        '| col\\|1 | 내용 |',
        '| --- | --- |',
        '| a\\|b | 줄1<br>줄2 |',
        '| NULL | 값 |',
      ].join('\n'),
    );
  });

  test('buildExportFilename sanitizes path separators, punctuation, and preserves Korean', () => {
    assert.equal(buildExportFilename('public.order items', 'CSV'), 'public.order_items.csv');
    assert.equal(buildExportFilename('주문/내역:*?"<>|', '.json'), '주문_내역.json');
    assert.equal(buildExportFilename('   ...   ', ''), 'export.txt');
    assert.equal(buildExportFilename('report', '..SQL'), 'report.sql');
  });

  test('copyTextToClipboard uses navigator.clipboard, falls back to execCommand, or returns false', async () => {
    let copied = null;
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: {
        clipboard: {
          async writeText(txt) {
            copied = txt;
          },
        },
      },
    });
    assert.equal(await copyTextToClipboard('한글 클립보드'), true);
    assert.equal(copied, '한글 클립보드');

    // When clipboard API rejects, falls back to document.execCommand('copy')
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: {
        clipboard: {
          async writeText() {
            throw new Error('NotAllowedError');
          },
        },
      },
    });
    let appended = null;
    let removed = null;
    let selected = false;
    Object.defineProperty(globalThis, 'document', {
      configurable: true,
      value: {
        body: {
          appendChild(el) {
            appended = el;
          },
          removeChild(el) {
            removed = el;
          },
        },
        createElement() {
          return {
            value: '',
            style: {},
            setAttribute() {},
            select() {
              selected = true;
            },
          };
        },
        execCommand(cmd) {
          return cmd === 'copy';
        },
      },
    });
    assert.equal(await copyTextToClipboard('fallback text'), true);
    assert.equal(appended?.value, 'fallback text');
    assert.equal(selected, true);
    assert.equal(removed, appended);

    // Neither navigator.clipboard nor document.body available -> false
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: {} });
    Object.defineProperty(globalThis, 'document', { configurable: true, value: undefined });
    assert.equal(await copyTextToClipboard('no env'), false);
  });
});
