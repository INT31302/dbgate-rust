import { quoteIdent } from './ipc.js';

const PG_NUMERIC_TYPES = new Set([
  'smallint',
  'integer',
  'bigint',
  'int',
  'int2',
  'int4',
  'int8',
  'smallserial',
  'serial',
  'bigserial',
  'serial2',
  'serial4',
  'serial8',
  'decimal',
  'numeric',
  'real',
  'float4',
  'float8',
  'double precision',
  'oid',
]);

const PG_BOOLEAN_TYPES = new Set(['bool', 'boolean']);

const NUMERIC_LITERAL_RE = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;

function normalizeTypeBase(typeName) {
  const raw = String(typeName || '').trim().toLowerCase();
  if (!raw || raw.includes('[') || raw.startsWith('_') || /\barray\b/.test(raw)) {
    return '';
  }
  return raw
    .replace(/^pg_catalog\./, '')
    .replace(/\([^)]*\)/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

export function disambiguateColumns(columns) {
  const list = Array.isArray(columns) ? columns : [];
  const used = new Set();
  const counts = new Map();
  return list.map((col, idx) => {
    const rawName = col === null || col === undefined ? '' : String(col);
    const base = rawName === '' ? `col_${idx + 1}` : rawName;
    if (!used.has(base)) {
      used.add(base);
      counts.set(base, 1);
      return base;
    }
    let suffix = (counts.get(base) || 1) + 1;
    let candidate = `${base}_${suffix}`;
    while (used.has(candidate)) {
      suffix += 1;
      candidate = `${base}_${suffix}`;
    }
    used.add(candidate);
    counts.set(base, suffix);
    return candidate;
  });
}

function escapeCsvCell(value) {
  if (value === null || value === undefined) return '';
  const str = String(value);
  if (str.includes(',') || str.includes('"') || str.includes('\r') || str.includes('\n')) {
    return '"' + str.replaceAll('"', '""') + '"';
  }
  return str;
}

export function formatCsv(columns, rows) {
  const cols = Array.isArray(columns) ? columns : [];
  const dataRows = Array.isArray(rows) ? rows : [];
  if (cols.length === 0 && dataRows.length === 0) return '';
  const lines = [];
  if (cols.length > 0) {
    lines.push(cols.map(escapeCsvCell).join(','));
  }
  for (const row of dataRows) {
    const cells = Array.isArray(row) ? row : [];
    const width = cols.length > 0 ? cols.length : cells.length;
    const out = [];
    for (let i = 0; i < width; i += 1) {
      out.push(escapeCsvCell(cells[i]));
    }
    lines.push(out.join(','));
  }
  return lines.join('\r\n');
}

function escapeTsvCell(value) {
  if (value === null || value === undefined) return '';
  return String(value)
    .replace(/\r\n|\r|\n/g, ' ')
    .replace(/\t/g, ' ');
}

export function formatRowTsv(row) {
  const cells = Array.isArray(row) ? row : [];
  return cells.map(escapeTsvCell).join('\t');
}

export function formatTsv(columns, rows) {
  const cols = Array.isArray(columns) ? columns : [];
  const dataRows = Array.isArray(rows) ? rows : [];
  if (cols.length === 0 && dataRows.length === 0) return '';
  const lines = [];
  if (cols.length > 0) {
    lines.push(cols.map(escapeTsvCell).join('\t'));
  }
  for (const row of dataRows) {
    const cells = Array.isArray(row) ? row : [];
    const width = cols.length > 0 ? cols.length : cells.length;
    const out = [];
    for (let i = 0; i < width; i += 1) {
      out.push(escapeTsvCell(cells[i]));
    }
    lines.push(out.join('\t'));
  }
  return lines.join('\n');
}

function buildRowObject(keys, row) {
  const cells = Array.isArray(row) ? row : [];
  const obj = {};
  for (let i = 0; i < keys.length; i += 1) {
    const val = cells[i];
    obj[keys[i]] = val === undefined ? null : val;
  }
  return obj;
}

export function formatRowJson(columns, row) {
  const keys = disambiguateColumns(columns);
  return JSON.stringify(buildRowObject(keys, row), null, 2);
}

export function formatJson(columns, rows) {
  const keys = disambiguateColumns(columns);
  const dataRows = Array.isArray(rows) ? rows : [];
  const objects = dataRows.map(row => buildRowObject(keys, row));
  return JSON.stringify(objects, null, 2);
}

function formatSqlValue(value, colType) {
  if (value === null || value === undefined) return 'NULL';
  if (typeof value === 'boolean') return value ? 'TRUE' : 'FALSE';
  if (typeof value === 'number') {
    return Number.isFinite(value) ? String(value) : `'${String(value)}'`;
  }

  const str = String(value);
  const baseType = normalizeTypeBase(colType);

  if (baseType && PG_BOOLEAN_TYPES.has(baseType)) {
    const lower = str.trim().toLowerCase();
    if (lower === 'true' || lower === 't') return 'TRUE';
    if (lower === 'false' || lower === 'f') return 'FALSE';
  }

  if (baseType && PG_NUMERIC_TYPES.has(baseType)) {
    const trimmed = str.trim();
    if (NUMERIC_LITERAL_RE.test(trimmed)) {
      return trimmed;
    }
  }

  return `'${str.replaceAll("'", "''")}'`;
}

export function formatSqlInsert(columns, rows, options = {}) {
  const cols = Array.isArray(columns) ? columns : [];
  const dataRows = Array.isArray(rows) ? rows : [];
  if (cols.length === 0 || dataRows.length === 0) return '';

  const schema = typeof options?.schema === 'string' ? options.schema.trim() : '';
  const table = typeof options?.table === 'string' ? options.table.trim() : '';
  const columnTypes = Array.isArray(options?.columnTypes) ? options.columnTypes : [];

  const target = table
    ? schema
      ? `${quoteIdent(schema)}.${quoteIdent(table)}`
      : quoteIdent(table)
    : quoteIdent('query_result');

  const colList = cols.map(c => quoteIdent(c)).join(', ');

  return dataRows
    .map(row => {
      const cells = Array.isArray(row) ? row : [];
      const values = cols.map((_, idx) => formatSqlValue(cells[idx], columnTypes[idx]));
      return `INSERT INTO ${target} (${colList}) VALUES (${values.join(', ')});`;
    })
    .join('\n');
}

function escapeMarkdownCell(value) {
  if (value === null || value === undefined) return 'NULL';
  return String(value)
    .replaceAll('|', '\\|')
    .replace(/\r\n|\r|\n/g, '<br>');
}

export function formatMarkdown(columns, rows) {
  const cols = Array.isArray(columns) ? columns : [];
  const dataRows = Array.isArray(rows) ? rows : [];
  if (cols.length === 0) return '';

  const header = `| ${cols.map(c => escapeMarkdownCell(c === null || c === undefined ? '' : c)).join(' | ')} |`;
  const sep = `| ${cols.map(() => '---').join(' | ')} |`;
  const body = dataRows.map(row => {
    const cells = Array.isArray(row) ? row : [];
    const formatted = cols.map((_, idx) => escapeMarkdownCell(cells[idx]));
    return `| ${formatted.join(' | ')} |`;
  });
  return [header, sep, ...body].join('\n');
}

export function buildExportFilename(baseName, extension) {
  const cleaned = String(baseName || '')
    .trim()
    .replace(/[\\/:"*?<>|\s]+/g, '_')
    .replace(/^[._]+|[._]+$/g, '');
  const stem = cleaned || 'export';
  const ext = String(extension || 'txt')
    .trim()
    .replace(/^\.+/, '')
    .toLowerCase();
  return `${stem}.${ext || 'txt'}`;
}

export async function copyTextToClipboard(text) {
  const content = String(text ?? '');
  try {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(content);
      return true;
    }
  } catch {
    // Fall back to execCommand below.
  }

  if (typeof document !== 'undefined' && document.body) {
    const ta = document.createElement('textarea');
    ta.value = content;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.top = '-9999px';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try {
      return Boolean(document.execCommand('copy'));
    } catch {
      return false;
    } finally {
      document.body.removeChild(ta);
    }
  }

  return false;
}
