const PG_DATE_RE = /^(\d{4}-\d{2}-\d{2})$/;
const PG_TIME_RE = /^(\d{2}:\d{2})(?::(\d{2}))?(\.\d+)?([Zz]|[+-]\d{2}(?::?\d{2}(?::?\d{2})?)?)?$/;
const PG_TIMESTAMP_RE =
  /^(\d{4}-\d{2}-\d{2})([ T])(\d{2}:\d{2})(?::(\d{2}))?(\.\d+)?([Zz]|[+-]\d{2}(?::?\d{2}(?::?\d{2})?)?)?$/;
const PICKER_DATETIME_RE = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2})(?::(\d{2}))?(?:\.(\d+))?$/;
const PICKER_TIME_RE = /^(\d{2}:\d{2})(?::(\d{2}))?(?:\.(\d+))?$/;

function pad2(n) {
  return String(n).padStart(2, '0');
}

function normalizePgTypeName(typeName) {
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

export function detectPgEditorKind(typeName) {
  const base = normalizePgTypeName(typeName);
  if (!base) return 'text';
  if (base === 'bool' || base === 'boolean') return 'boolean';
  if (base === 'date') return 'date';
  if (base === 'timestamptz' || base === 'timestamp with time zone') return 'timestamptz';
  if (base === 'timestamp' || base === 'timestamp without time zone') return 'timestamp';
  if (base === 'time' || base === 'timetz' || base === 'time without time zone' || base === 'time with time zone') {
    return 'time';
  }
  if (base === 'json' || base === 'jsonb') return 'json';
  return 'text';
}

export function isPgTextColumnType(typeName) {
  return normalizePgTypeName(typeName) === 'text';
}

export function isPgTimeWithTz(typeName) {
  const base = normalizePgTypeName(typeName);
  return base === 'timetz' || base === 'time with time zone';
}

export function isPgTemporalKind(kind) {
  return kind === 'date' || kind === 'time' || kind === 'timestamp' || kind === 'timestamptz';
}

export function normalizePgBoolean(val) {
  if (val === null || val === undefined) return null;
  if (typeof val === 'boolean') return val ? 'true' : 'false';
  const s = String(val).trim().toLowerCase();
  if (s === 'true' || s === 't' || s === '1' || s === 'yes' || s === 'y' || s === 'on') return 'true';
  if (s === 'false' || s === 'f' || s === '0' || s === 'no' || s === 'n' || s === 'off') return 'false';
  return null;
}

export function formatLocalTzOffset(date = new Date()) {
  const offsetMinutes = -date.getTimezoneOffset();
  const sign = offsetMinutes >= 0 ? '+' : '-';
  const abs = Math.abs(offsetMinutes);
  const hours = Math.floor(abs / 60);
  const minutes = abs % 60;
  return `${sign}${pad2(hours)}:${pad2(minutes)}`;
}

export function parsePgDateTimeForPicker(raw, kind) {
  if (raw === null || raw === undefined) return '';
  const text = String(raw).trim();
  if (!text) return '';

  if (kind === 'date') {
    const match = text.match(PG_DATE_RE);
    return match ? match[1] : '';
  }

  if (kind === 'time') {
    const match = text.match(PG_TIME_RE);
    if (!match) return '';
    return `${match[1]}:${match[2] || '00'}`;
  }

  if (kind === 'timestamp' || kind === 'timestamptz') {
    const match = text.match(PG_TIMESTAMP_RE);
    if (match) {
      return `${match[1]}T${match[3]}:${match[4] || '00'}`;
    }
    const dateMatch = text.match(PG_DATE_RE);
    if (dateMatch) {
      return `${dateMatch[1]}T00:00:00`;
    }
    return '';
  }

  return '';
}

export function applyPickerValueToPgString(pickerVal, originalRaw, kind, options = {}) {
  const picker = String(pickerVal ?? '').trim();
  if (!picker) return '';
  const orig = originalRaw === null || originalRaw === undefined ? '' : String(originalRaw).trim();

  if (kind === 'date') {
    return picker;
  }

  if (kind === 'time') {
    const pMatch = picker.match(PICKER_TIME_RE);
    if (!pMatch) return picker;
    const hm = pMatch[1];
    const sec = pMatch[2] || '00';
    const pickerFrac = pMatch[3] ? `.${pMatch[3]}` : '';
    const origMatch = orig.match(PG_TIME_RE);
    const frac = pickerFrac || origMatch?.[3] || '';
    const tz = origMatch?.[4] || (options.withTimeZone ? formatLocalTzOffset(options.now) : '');
    return `${hm}:${sec}${frac}${tz}`;
  }

  if (kind === 'timestamp' || kind === 'timestamptz') {
    const pMatch = picker.match(PICKER_DATETIME_RE);
    if (!pMatch) return picker;
    const datePart = pMatch[1];
    const hm = pMatch[2];
    const sec = pMatch[3] || '00';
    const pickerFrac = pMatch[4] ? `.${pMatch[4]}` : '';
    const origMatch = orig.match(PG_TIMESTAMP_RE);
    const sep = origMatch?.[2] || ' ';
    const frac = pickerFrac || origMatch?.[5] || '';
    if (kind === 'timestamptz') {
      const tz = origMatch?.[6] || formatLocalTzOffset(options.now);
      return `${datePart}${sep}${hm}:${sec}${frac}${tz}`;
    }
    return `${datePart}${sep}${hm}:${sec}${frac}`;
  }

  return picker;
}

export function formatNowForPgKind(kind, now = new Date(), options = {}) {
  const d = now instanceof Date ? now : new Date();
  const y = d.getFullYear();
  const m = pad2(d.getMonth() + 1);
  const day = pad2(d.getDate());
  const hh = pad2(d.getHours());
  const mm = pad2(d.getMinutes());
  const ss = pad2(d.getSeconds());

  if (kind === 'date') {
    return `${y}-${m}-${day}`;
  }
  if (kind === 'time') {
    const tz = options.withTimeZone ? formatLocalTzOffset(d) : '';
    return `${hh}:${mm}:${ss}${tz}`;
  }
  if (kind === 'timestamp') {
    return `${y}-${m}-${day} ${hh}:${mm}:${ss}`;
  }
  if (kind === 'timestamptz') {
    return `${y}-${m}-${day} ${hh}:${mm}:${ss}${formatLocalTzOffset(d)}`;
  }
  return '';
}

export function validateAndFormatJson(raw) {
  const text = typeof raw === 'string' ? raw : String(raw ?? '');
  try {
    const parsed = JSON.parse(text);
    // Compute `pretty` and `minify` lazily on demand so per-keystroke validation never
    // allocates two full serialized copies of multi-hundred-KB JSON payloads.
    let cachedPretty = null;
    let cachedMinify = null;
    return {
      valid: true,
      error: null,
      get pretty() {
        if (cachedPretty === null) cachedPretty = JSON.stringify(parsed, null, 2);
        return cachedPretty;
      },
      get minify() {
        if (cachedMinify === null) cachedMinify = JSON.stringify(parsed);
        return cachedMinify;
      },
    };
  } catch (err) {
    return {
      valid: false,
      error: err instanceof Error ? err.message : String(err),
      pretty: null,
      minify: null,
    };
  }
}

export function formatByteSize(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 1024) {
    return `${Math.max(0, Math.round(Number.isFinite(n) ? n : 0))} B`;
  }
  if (n < 1024 * 1024) {
    const kb = n / 1024;
    return kb >= 10 ? `${Math.round(kb)} KB` : `${kb.toFixed(1)} KB`;
  }
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

const utf8Encoder = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null;
const utf8Scratch = utf8Encoder && typeof utf8Encoder.encodeInto === 'function' ? new Uint8Array(32768) : null;

// Zero-allocation SIMD UTF-8 byte length counter using a reusable scratch buffer.
export function getUtf8ByteLength(val) {
  if (val === null || val === undefined) return 0;
  const str = typeof val === 'string' ? val : String(val);
  const len = str.length;
  if (!len) return 0;
  if (utf8Scratch) {
    let total = 0;
    let offset = 0;
    while (offset < len) {
      const chunk = offset === 0 ? str : str.slice(offset);
      const { read, written } = utf8Encoder.encodeInto(chunk, utf8Scratch);
      total += written;
      if (read === 0) break;
      offset += read;
    }
    return total;
  }
  if (utf8Encoder) return utf8Encoder.encode(str).length;
  return len;
}

const EMPTY_CELL_DISPLAY = Object.freeze({ text: '', truncated: false, sizeLabel: '' });
const NEEDS_WHITESPACE_COMPACT_RE = /[\r\n\t]/;

export function formatCellDisplay(val, maxChars = 320) {
  if (val === null || val === undefined) {
    return EMPTY_CELL_DISPLAY;
  }
  const str = typeof val === 'string' ? val : String(val);
  const len = str.length;
  if (len === 0) return EMPTY_CELL_DISPLAY;
  const limit = maxChars > 0 ? maxChars : 320;
  const truncated = len > limit;
  const slice = truncated ? str.slice(0, limit) : str;
  const compact = NEEDS_WHITESPACE_COMPACT_RE.test(slice)
    ? slice.replace(/\r\n|\r|\n/g, ' ↵ ').replace(/\t/g, ' ')
    : slice;
  return {
    text: truncated ? `${compact}…` : compact,
    truncated,
    sizeLabel: truncated ? formatByteSize(len) : '',
  };
}

export function isLongOrMultilineText(val, threshold = 200) {
  if (typeof val !== 'string' || val.length === 0) return false;
  if (val.length > threshold) return true;
  return val.includes('\n') || val.includes('\r');
}

