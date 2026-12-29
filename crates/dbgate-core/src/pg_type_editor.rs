use crate::error::CommandError;
use crate::postgres::{
    PgCellValue, PgColumnMeta, PgInsertRowInput, PgTableChangesInput, PgUpdateRowInput,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_CELL_DISPLAY_MAX_CHARS: usize = 320;
pub const DEFAULT_LONG_TEXT_THRESHOLD: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgEditorKind {
    Boolean,
    Date,
    Time,
    Timestamp,
    Timestamptz,
    Json,
    Text,
}

impl PgEditorKind {
    pub const fn is_temporal(self) -> bool {
        matches!(
            self,
            Self::Date | Self::Time | Self::Timestamp | Self::Timestamptz
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgTypeClass {
    SmallInt,
    Integer,
    BigInt,
    Numeric,
    Float,
    Boolean,
    Json,
    Jsonb,
    Array,
    Date,
    Time,
    TimeTz,
    Timestamp,
    Timestamptz,
    Bytea,
    Uuid,
    Text,
}

impl PgTypeClass {
    pub const fn editor_kind(self) -> PgEditorKind {
        match self {
            Self::Boolean => PgEditorKind::Boolean,
            Self::Date => PgEditorKind::Date,
            Self::Time | Self::TimeTz => PgEditorKind::Time,
            Self::Timestamp => PgEditorKind::Timestamp,
            Self::Timestamptz => PgEditorKind::Timestamptz,
            Self::Json | Self::Jsonb => PgEditorKind::Json,
            Self::SmallInt
            | Self::Integer
            | Self::BigInt
            | Self::Numeric
            | Self::Float
            | Self::Array
            | Self::Bytea
            | Self::Uuid
            | Self::Text => PgEditorKind::Text,
        }
    }

    pub const fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::SmallInt | Self::Integer | Self::BigInt | Self::Numeric | Self::Float
        )
    }

    pub const fn is_temporal(self) -> bool {
        matches!(
            self,
            Self::Date | Self::Time | Self::TimeTz | Self::Timestamp | Self::Timestamptz
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonValidationResult {
    pub valid: bool,
    pub error: Option<String>,
    pub pretty: Option<String>,
    pub minify: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CellDisplay {
    pub text: String,
    pub truncated: bool,
    pub size_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CellValidationError {
    pub column: Option<String>,
    pub type_class: PgTypeClass,
    pub message: String,
}

impl CellValidationError {
    fn new(type_class: PgTypeClass, message: impl Into<String>) -> Self {
        Self {
            column: None,
            type_class,
            message: message.into(),
        }
    }

    pub fn with_column(mut self, column: impl Into<String>) -> Self {
        self.column = Some(column.into());
        self
    }
}

impl fmt::Display for CellValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ref col) = self.column {
            write!(f, "열 '{col}': {}", self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for CellValidationError {}

impl From<CellValidationError> for CommandError {
    fn from(err: CellValidationError) -> Self {
        CommandError::validation(err.to_string(), false)
    }
}

fn has_word_array(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = b"array";
    if bytes.len() < needle.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for start in 0..=(bytes.len() - needle.len()) {
        if &bytes[start..start + needle.len()] == needle {
            let left_ok = start == 0 || !is_word(bytes[start - 1]);
            let end = start + needle.len();
            let right_ok = end == bytes.len() || !is_word(bytes[end]);
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

pub fn is_pg_array_type(type_name: &str) -> bool {
    let raw = type_name.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return false;
    }
    let without_catalog = raw.strip_prefix("pg_catalog.").unwrap_or(&raw);
    without_catalog.contains('[')
        || without_catalog.starts_with('_')
        || has_word_array(without_catalog)
}

pub fn normalize_pg_type_name(type_name: &str) -> String {
    let raw = type_name.trim().to_ascii_lowercase();
    if raw.is_empty() || is_pg_array_type(&raw) {
        return String::new();
    }
    let without_catalog = raw.strip_prefix("pg_catalog.").unwrap_or(&raw);
    let mut no_parens = String::with_capacity(without_catalog.len());
    let mut depth = 0usize;
    for ch in without_catalog.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => no_parens.push(ch),
            _ => {}
        }
    }
    no_parens.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn classify_pg_type(type_name: &str) -> PgTypeClass {
    if is_pg_array_type(type_name) {
        return PgTypeClass::Array;
    }
    let base = normalize_pg_type_name(type_name);
    match base.as_str() {
        "int2" | "smallint" | "smallserial" | "serial2" => PgTypeClass::SmallInt,
        "int" | "int4" | "integer" | "serial" | "serial4" | "oid" => PgTypeClass::Integer,
        "int8" | "bigint" | "bigserial" | "serial8" => PgTypeClass::BigInt,
        "numeric" | "decimal" => PgTypeClass::Numeric,
        "real" | "float4" | "double precision" | "float8" => PgTypeClass::Float,
        "bool" | "boolean" => PgTypeClass::Boolean,
        "json" => PgTypeClass::Json,
        "jsonb" => PgTypeClass::Jsonb,
        "date" => PgTypeClass::Date,
        "time" | "time without time zone" => PgTypeClass::Time,
        "timetz" | "time with time zone" => PgTypeClass::TimeTz,
        "timestamp" | "timestamp without time zone" => PgTypeClass::Timestamp,
        "timestamptz" | "timestamp with time zone" => PgTypeClass::Timestamptz,
        "bytea" => PgTypeClass::Bytea,
        "uuid" => PgTypeClass::Uuid,
        _ => PgTypeClass::Text,
    }
}

pub fn detect_pg_editor_kind(type_name: &str) -> PgEditorKind {
    classify_pg_type(type_name).editor_kind()
}

pub fn is_pg_text_column_type(type_name: &str) -> bool {
    normalize_pg_type_name(type_name) == "text"
}

pub fn is_pg_time_with_tz(type_name: &str) -> bool {
    matches!(classify_pg_type(type_name), PgTypeClass::TimeTz)
}

pub const fn is_pg_temporal_kind(kind: PgEditorKind) -> bool {
    kind.is_temporal()
}

pub fn normalize_pg_boolean(val: &str) -> Option<&'static str> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "t" | "1" | "yes" | "y" | "on" => Some("true"),
        "false" | "f" | "0" | "no" | "n" | "off" => Some("false"),
        _ => None,
    }
}

pub fn format_tz_offset_minutes(offset_minutes_east: i32) -> String {
    let sign = if offset_minutes_east >= 0 { '+' } else { '-' };
    let abs = offset_minutes_east.unsigned_abs();
    let hours = abs / 60;
    let minutes = abs % 60;
    format!("{sign}{hours:02}:{minutes:02}")
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_u32_exact(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_calendar_date(s: &str) -> Option<(i32, u8, u8)> {
    if !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_u32_exact(&s[0..4])? as i32;
    let month = parse_u32_exact(&s[5..7])? as u8;
    let day = parse_u32_exact(&s[8..10])? as u8;
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return None;
    }
    Some((year, month, day))
}

#[derive(Debug, Clone, Copy)]
struct ParsedTimeParts<'a> {
    hm: &'a str,
    sec: Option<&'a str>,
    frac: Option<&'a str>,
    tz: Option<&'a str>,
}

fn validate_tz_suffix(tz: &str) -> bool {
    if !tz.is_ascii() {
        return false;
    }
    if tz == "Z" || tz == "z" {
        return true;
    }
    let Some(rest) = tz.strip_prefix('+').or_else(|| tz.strip_prefix('-')) else {
        return false;
    };
    let bytes = rest.as_bytes();
    let (hh_str, mm_str, ss_str) = match bytes.len() {
        2 => (rest, None, None),
        4 => (&rest[0..2], Some(&rest[2..4]), None),
        5 if bytes[2] == b':' => (&rest[0..2], Some(&rest[3..5]), None),
        6 => (&rest[0..2], Some(&rest[2..4]), Some(&rest[4..6])),
        8 if bytes[2] == b':' && bytes[5] == b':' => {
            (&rest[0..2], Some(&rest[3..5]), Some(&rest[6..8]))
        }
        _ => return false,
    };

    let Some(hh) = parse_u32_exact(hh_str) else {
        return false;
    };
    if hh > 15 {
        return false;
    }
    if let Some(mm_s) = mm_str {
        let Some(mm) = parse_u32_exact(mm_s) else {
            return false;
        };
        if mm > 59 {
            return false;
        }
    }
    if let Some(ss_s) = ss_str {
        let Some(ss) = parse_u32_exact(ss_s) else {
            return false;
        };
        if ss > 59 {
            return false;
        }
    }
    true
}

fn parse_pg_time_parts(s: &str, allow_tz: bool) -> Option<ParsedTimeParts<'_>> {
    if !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() < 5 || bytes[2] != b':' {
        return None;
    }
    let hh = parse_u32_exact(&s[0..2])?;
    let mm = parse_u32_exact(&s[3..5])?;
    let hm = &s[0..5];
    let mut pos = 5;

    let mut sec_num: u32 = 0;
    let sec = if pos < bytes.len() && bytes[pos] == b':' {
        if pos + 3 > bytes.len() {
            return None;
        }
        let sec_slice = &s[pos + 1..pos + 3];
        sec_num = parse_u32_exact(sec_slice)?;
        pos += 3;
        Some(sec_slice)
    } else {
        None
    };

    let frac = if pos < bytes.len() && bytes[pos] == b'.' {
        let frac_start = pos;
        pos += 1;
        let digits_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == digits_start {
            return None;
        }
        Some(&s[frac_start..pos])
    } else {
        None
    };

    let tz = if pos < bytes.len() {
        if !allow_tz {
            return None;
        }
        let tz_slice = &s[pos..];
        if !validate_tz_suffix(tz_slice) {
            return None;
        }
        Some(tz_slice)
    } else {
        None
    };

    let valid_clock = if hh == 24 {
        mm == 0
            && sec_num == 0
            && frac.is_none_or(|f| f[1..].bytes().all(|b| b == b'0'))
    } else {
        hh <= 23 && mm <= 59 && sec_num <= 59
    };
    if !valid_clock {
        return None;
    }

    Some(ParsedTimeParts { hm, sec, frac, tz })
}

#[derive(Debug, Clone, Copy)]
struct ParsedTimestampParts<'a> {
    date: &'a str,
    sep: char,
    time: ParsedTimeParts<'a>,
}

fn parse_pg_timestamp_parts(s: &str, allow_tz: bool) -> Option<ParsedTimestampParts<'_>> {
    if !s.is_ascii() || s.len() < 16 {
        return None;
    }
    let date_part = &s[0..10];
    parse_calendar_date(date_part)?;
    let sep = s.as_bytes()[10] as char;
    if sep != ' ' && sep != 'T' {
        return None;
    }
    let time = parse_pg_time_parts(&s[11..], allow_tz)?;
    Some(ParsedTimestampParts {
        date: date_part,
        sep,
        time,
    })
}

pub fn parse_pg_datetime_for_picker(raw: Option<&str>, kind: PgEditorKind) -> String {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };

    match kind {
        PgEditorKind::Date => {
            if parse_calendar_date(text).is_some() {
                text.to_owned()
            } else {
                String::new()
            }
        }
        PgEditorKind::Time => match parse_pg_time_parts(text, true) {
            Some(parts) => format!("{}:{}", parts.hm, parts.sec.unwrap_or("00")),
            None => String::new(),
        },
        PgEditorKind::Timestamp | PgEditorKind::Timestamptz => {
            if let Some(parts) = parse_pg_timestamp_parts(text, true) {
                return format!(
                    "{}T{}:{}",
                    parts.date,
                    parts.time.hm,
                    parts.time.sec.unwrap_or("00")
                );
            }
            if parse_calendar_date(text).is_some() {
                return format!("{text}T00:00:00");
            }
            String::new()
        }
        _ => String::new(),
    }
}

pub fn apply_picker_value_to_pg_string(
    picker_val: &str,
    original_raw: Option<&str>,
    kind: PgEditorKind,
    with_time_zone: bool,
    fallback_tz_offset: Option<&str>,
) -> String {
    let picker = picker_val.trim();
    if picker.is_empty() {
        return String::new();
    }
    let orig = original_raw.map(str::trim).unwrap_or("");
    let default_tz = fallback_tz_offset
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("+00:00");

    match kind {
        PgEditorKind::Date => picker.to_owned(),
        PgEditorKind::Time => {
            let Some(p_parts) = parse_pg_time_parts(picker, false) else {
                return picker.to_owned();
            };
            let orig_parts = parse_pg_time_parts(orig, true);
            let sec = p_parts.sec.unwrap_or("00");
            let frac = p_parts
                .frac
                .or_else(|| orig_parts.and_then(|o| o.frac))
                .unwrap_or("");
            let tz = orig_parts
                .and_then(|o| o.tz)
                .or(if with_time_zone {
                    Some(default_tz)
                } else {
                    None
                })
                .unwrap_or("");
            format!("{}:{sec}{frac}{tz}", p_parts.hm)
        }
        PgEditorKind::Timestamp | PgEditorKind::Timestamptz => {
            let Some(p_ts) = parse_pg_timestamp_parts(picker, false) else {
                return picker.to_owned();
            };
            if p_ts.sep != 'T' {
                return picker.to_owned();
            }
            let orig_ts = parse_pg_timestamp_parts(orig, true);
            let sep = orig_ts.map_or(' ', |o| o.sep);
            let sec = p_ts.time.sec.unwrap_or("00");
            let frac = p_ts
                .time
                .frac
                .or_else(|| orig_ts.and_then(|o| o.time.frac))
                .unwrap_or("");
            if kind == PgEditorKind::Timestamptz {
                let tz = orig_ts.and_then(|o| o.time.tz).unwrap_or(default_tz);
                format!("{}{sep}{}:{sec}{frac}{tz}", p_ts.date, p_ts.time.hm)
            } else {
                format!("{}{sep}{}:{sec}{frac}", p_ts.date, p_ts.time.hm)
            }
        }
        _ => picker.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn format_pg_datetime_parts(
    kind: PgEditorKind,
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    with_time_zone: bool,
    tz_offset: &str,
) -> String {
    match kind {
        PgEditorKind::Date => format!("{year:04}-{month:02}-{day:02}"),
        PgEditorKind::Time => {
            if with_time_zone {
                format!("{hour:02}:{minute:02}:{second:02}{tz_offset}")
            } else {
                format!("{hour:02}:{minute:02}:{second:02}")
            }
        }
        PgEditorKind::Timestamp => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
        }
        PgEditorKind::Timestamptz => {
            format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}{tz_offset}")
        }
        _ => String::new(),
    }
}

pub fn validate_json(raw: &str) -> Result<(), String> {
    serde_json::from_str::<serde_json::Value>(raw)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Formats an already-validated JSON document while preserving raw numeric tokens
/// (preventing f64 precision loss) and duplicate object keys.
fn format_json_preserving_tokens(raw: &str, pretty: bool) -> Option<String> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(raw.len() + if pretty { raw.len() / 2 } else { 0 });
    let mut depth = 0usize;

    let push_indent = |buf: &mut String, level: usize| {
        for _ in 0..level {
            buf.push_str("  ");
        }
    };

    let skip_ws = |idx: &mut usize| {
        while *idx < len && matches!(bytes[*idx], b' ' | b'\t' | b'\r' | b'\n') {
            *idx += 1;
        }
    };

    while i < len {
        skip_ws(&mut i);
        if i >= len {
            break;
        }
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                out.push_str(&raw[start..i]);
            }
            b'{' | b'[' => {
                let open = bytes[i] as char;
                let close_byte = if bytes[i] == b'{' { b'}' } else { b']' };
                i += 1;
                out.push(open);
                let mut peek = i;
                skip_ws(&mut peek);
                if peek < len && bytes[peek] == close_byte {
                    i = peek + 1;
                    out.push(close_byte as char);
                } else {
                    depth += 1;
                    if pretty {
                        out.push('\n');
                        push_indent(&mut out, depth);
                    }
                }
            }
            b'}' | b']' => {
                let close = bytes[i] as char;
                i += 1;
                depth = depth.saturating_sub(1);
                if pretty {
                    out.push('\n');
                    push_indent(&mut out, depth);
                }
                out.push(close);
            }
            b':' => {
                i += 1;
                if pretty {
                    out.push_str(": ");
                } else {
                    out.push(':');
                }
            }
            b',' => {
                i += 1;
                if pretty {
                    out.push_str(",\n");
                    push_indent(&mut out, depth);
                } else {
                    out.push(',');
                }
            }
            _ => {
                let start = i;
                while i < len
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b',' | b':' | b'}' | b']' | b'{' | b'['
                    )
                {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                out.push_str(&raw[start..i]);
            }
        }
    }

    Some(out)
}

pub fn validate_and_format_json(raw: &str) -> JsonValidationResult {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(parsed) => JsonValidationResult {
            valid: true,
            error: None,
            pretty: format_json_preserving_tokens(raw, true)
                .or_else(|| serde_json::to_string_pretty(&parsed).ok()),
            minify: format_json_preserving_tokens(raw, false)
                .or_else(|| serde_json::to_string(&parsed).ok()),
        },
        Err(err) => JsonValidationResult {
            valid: false,
            error: Some(err.to_string()),
            pretty: None,
            minify: None,
        },
    }
}

pub fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb >= 10.0 {
            return format!("{} KB", kb.round() as u64);
        }
        return format!("{kb:.1} KB");
    }
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

pub fn get_utf8_byte_length(val: Option<&str>) -> usize {
    val.map_or(0, str::len)
}

pub fn format_cell_display(val: Option<&str>, max_chars: usize) -> CellDisplay {
    let Some(str_val) = val else {
        return CellDisplay {
            text: String::new(),
            truncated: false,
            size_label: String::new(),
        };
    };
    if str_val.is_empty() {
        return CellDisplay {
            text: String::new(),
            truncated: false,
            size_label: String::new(),
        };
    }

    let limit = if max_chars > 0 {
        max_chars
    } else {
        DEFAULT_CELL_DISPLAY_MAX_CHARS
    };

    let (slice, truncated) = match str_val.char_indices().nth(limit) {
        Some((byte_idx, _)) => (&str_val[..byte_idx], true),
        None => (str_val, false),
    };

    let mut compact = if slice.contains(['\r', '\n', '\t']) {
        let mut buf = String::with_capacity(slice.len() + 16);
        let mut chars = slice.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        let _ = chars.next();
                    }
                    buf.push_str(" ↵ ");
                }
                '\n' => buf.push_str(" ↵ "),
                '\t' => buf.push(' '),
                _ => buf.push(ch),
            }
        }
        buf
    } else {
        slice.to_owned()
    };

    if truncated {
        compact.push('…');
    }

    CellDisplay {
        text: compact,
        truncated,
        size_label: if truncated {
            format_byte_size(str_val.len())
        } else {
            String::new()
        },
    }
}

pub fn is_long_or_multiline_text(val: Option<&str>, threshold: usize) -> bool {
    let Some(s) = val else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    let effective = if threshold > 0 {
        threshold
    } else {
        DEFAULT_LONG_TEXT_THRESHOLD
    };
    s.chars().nth(effective).is_some() || s.contains(['\n', '\r'])
}

fn is_valid_pg_numeric_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if matches!(bytes[i], b'+' | b'-') {
        i += 1;
        if i >= bytes.len() {
            return false;
        }
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int_digits = i > int_start;

    let mut has_frac_digits = false;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        has_frac_digits = i > frac_start;
    }

    if !has_int_digits && !has_frac_digits {
        return false;
    }

    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }

    i == bytes.len()
}

fn validate_pg_array_literal(s: &str) -> Result<(), &'static str> {
    let mut body = s;
    let mut saw_dim = false;
    let mut saw_eq = false;
    while body.starts_with('[') {
        saw_dim = true;
        let Some(end_bracket) = body.find(']') else {
            return Err("배열 차원 표기('[...]')가 닫히지 않았습니다.");
        };
        let dims = &body[1..end_bracket];
        let Some((lo, hi)) = dims.split_once(':') else {
            return Err("배열 차원 표기는 '[시작:끝]' 형식이어야 합니다.");
        };
        if lo.trim().parse::<i32>().is_err() || hi.trim().parse::<i32>().is_err() {
            return Err("배열 차원 경계값이 올바른 정수가 아닙니다.");
        }
        body = &body[end_bracket + 1..];
        if let Some(after_eq) = body.strip_prefix('=') {
            body = after_eq;
            saw_eq = true;
            break;
        }
    }
    if saw_dim && !saw_eq {
        return Err("배열 차원 표기 뒤에는 '='이 필요합니다 (예: [1:2]={10,20}).");
    }

    if !body.starts_with('{') || !body.ends_with('}') {
        return Err("PostgreSQL 배열 리터럴은 '{...}' 형식이어야 합니다.");
    }

    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut closed_root = false;
    let mut expect_element = false;
    let mut has_token_in_elem = false;
    let mut just_opened_brace = false;

    for ch in body.chars() {
        if closed_root {
            return Err("배열 닫는 중괄호('}') 뒤에 예기치 않은 문자가 있습니다.");
        }
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }

        if !in_quotes && escaped {
            escaped = false;
            continue;
        }

        match ch {
            '{' => {
                if has_token_in_elem {
                    return Err("배열 원소 사이에 쉼표(',')가 필요합니다.");
                }
                depth += 1;
                expect_element = false;
                just_opened_brace = true;
                has_token_in_elem = false;
            }
            '}' => {
                if depth == 0 {
                    return Err("배열 중괄호('{}') 짝이 맞지 않습니다.");
                }
                if expect_element {
                    return Err("배열의 마지막 쉼표(',') 뒤에 원소가 비어 있습니다.");
                }
                depth -= 1;
                just_opened_brace = false;
                if depth == 0 {
                    closed_root = true;
                } else {
                    has_token_in_elem = true;
                }
            }
            ',' => {
                if depth == 0 || just_opened_brace || expect_element {
                    return Err("배열에 비어 있는 원소(',,')가 포함되어 있습니다.");
                }
                expect_element = true;
                has_token_in_elem = false;
            }
            '"' => {
                if has_token_in_elem {
                    return Err("따옴표로 묶인 배열 원소 앞에 예기치 않은 문자가 있습니다.");
                }
                in_quotes = true;
                expect_element = false;
                just_opened_brace = false;
                has_token_in_elem = true;
            }
            '\\' => {
                escaped = true;
                expect_element = false;
                just_opened_brace = false;
                has_token_in_elem = true;
            }
            c if c.is_whitespace() => {}
            _ => {
                expect_element = false;
                just_opened_brace = false;
                has_token_in_elem = true;
            }
        }
    }

    if in_quotes || escaped || depth != 0 || !closed_root {
        return Err("배열 리터럴의 따옴표 또는 중괄호가 올바르게 닫히지 않았습니다.");
    }
    Ok(())
}

pub fn generate_uuid_v7() -> String {
    static STATE: OnceLock<Mutex<(u64, u16)>> = OnceLock::new();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        & 0x0000_FFFF_FFFF_FFFF;

    let mut rand_buf = [0u8; 10];
    if openssl::rand::rand_bytes(&mut rand_buf).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let fallback = nanos.to_be_bytes();
        rand_buf.copy_from_slice(&fallback[6..16]);
    }

    let seed_seq = u16::from_be_bytes([rand_buf[0], rand_buf[1]]) & 0x07FF;
    let state = STATE.get_or_init(|| Mutex::new((0, 0)));
    let (ts_ms, seq) = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if now_ms > guard.0 {
            guard.0 = now_ms;
            guard.1 = seed_seq;
        } else {
            guard.1 = guard.1.wrapping_add(1);
            if guard.1 > 0x0FFF {
                guard.0 = (guard.0 + 1) & 0x0000_FFFF_FFFF_FFFF;
                guard.1 = seed_seq;
            }
        }
        *guard
    };

    let ts_bytes = ts_ms.to_be_bytes();
    let mut b = [0u8; 16];
    b[0..6].copy_from_slice(&ts_bytes[2..8]);
    b[6] = 0x70 | (((seq >> 8) as u8) & 0x0F);
    b[7] = (seq & 0xFF) as u8;
    b[8] = 0x80 | (rand_buf[2] & 0x3F);
    b[9..16].copy_from_slice(&rand_buf[3..10]);

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}
fn normalize_pg_uuid(raw: &str) -> Result<String, &'static str> {
    let mut s = raw.trim();
    if let Some(stripped) = s
        .strip_prefix("urn:uuid:")
        .or_else(|| s.strip_prefix("URN:UUID:"))
    {
        s = stripped;
    } else if s.starts_with('{') && s.ends_with('}') && s.len() >= 2 {
        s = &s[1..s.len() - 1];
    }

    let hex_only: String = if s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        s.to_ascii_lowercase()
    } else if s.len() == 36 {
        let bytes = s.as_bytes();
        if bytes[8] != b'-' || bytes[13] != b'-' || bytes[18] != b'-' || bytes[23] != b'-' {
            return Err("UUID 하이픈 위치가 올바르지 않습니다 (8-4-4-4-12 형식).");
        }
        let mut hex = String::with_capacity(32);
        for (idx, b) in bytes.iter().enumerate() {
            if matches!(idx, 8 | 13 | 18 | 23) {
                continue;
            }
            if !b.is_ascii_hexdigit() {
                return Err("UUID는 16진수(0-9, a-f) 문자만 포함해야 합니다.");
            }
            hex.push((*b as char).to_ascii_lowercase());
        }
        hex
    } else {
        return Err("유효한 UUID 형식이 아닙니다 (예: 550e8400-e29b-41d4-a716-446655440000).");
    };

    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex_only[0..8],
        &hex_only[8..12],
        &hex_only[12..16],
        &hex_only[16..20],
        &hex_only[20..32]
    ))
}

fn validate_pg_bytea(raw: &str) -> Result<(), &'static str> {
    if let Some(hex) = raw.strip_prefix("\\x").or_else(|| raw.strip_prefix("\\X")) {
        if !hex.len().is_multiple_of(2) {
            return Err("bytea 16진수('\\x...')는 짝수 개의 16진수 자리여야 합니다.");
        }
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("bytea 16진수('\\x...')에 유효하지 않은 문자가 포함되어 있습니다.");
        }
        return Ok(());
    }

    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 1 >= bytes.len() {
                return Err("bytea 이스케이프 시퀀스가 불완전합니다.");
            }
            if bytes[i + 1] == b'\\' {
                i += 2;
                continue;
            }
            if i + 3 < bytes.len()
                && (b'0'..=b'3').contains(&bytes[i + 1])
                && (b'0'..=b'7').contains(&bytes[i + 2])
                && (b'0'..=b'7').contains(&bytes[i + 3])
            {
                i += 4;
                continue;
            }
            return Err("bytea 이스케이프 형식은 '\\\\' 또는 3자리 8진수('\\000'..'\\377')여야 합니다.");
        }
        i += 1;
    }
    Ok(())
}

pub fn validate_and_normalize_cell_str(
    type_name: &str,
    raw: &str,
) -> Result<String, CellValidationError> {
    let class = classify_pg_type(type_name);
    let base = normalize_pg_type_name(type_name);

    match class {
        PgTypeClass::SmallInt => {
            let trimmed = raw.trim();
            let parsed = trimmed.parse::<i16>().map_err(|_| {
                CellValidationError::new(
                    class,
                    "smallint(int2) 범위(-32768 ~ 32767)의 유효한 정수를 입력하세요.",
                )
            })?;
            Ok(parsed.to_string())
        }
        PgTypeClass::Integer => {
            let trimmed = raw.trim();
            if base == "oid" {
                let parsed = trimmed.parse::<u32>().map_err(|_| {
                    CellValidationError::new(
                        class,
                        "oid 범위(0 ~ 4294967295)의 유효한 정수를 입력하세요.",
                    )
                })?;
                Ok(parsed.to_string())
            } else {
                let parsed = trimmed.parse::<i32>().map_err(|_| {
                    CellValidationError::new(
                        class,
                        "integer(int4) 범위(-2147483648 ~ 2147483647)의 유효한 정수를 입력하세요.",
                    )
                })?;
                Ok(parsed.to_string())
            }
        }
        PgTypeClass::BigInt => {
            let trimmed = raw.trim();
            let parsed = trimmed.parse::<i64>().map_err(|_| {
                CellValidationError::new(
                    class,
                    "bigint(int8) 범위의 유효한 64비트 정수를 입력하세요.",
                )
            })?;
            Ok(parsed.to_string())
        }
        PgTypeClass::Numeric => {
            let trimmed = raw.trim();
            match trimmed.to_ascii_lowercase().as_str() {
                "nan" => return Ok("NaN".to_owned()),
                "infinity" | "+infinity" | "inf" | "+inf" => return Ok("Infinity".to_owned()),
                "-infinity" | "-inf" => return Ok("-Infinity".to_owned()),
                _ => {}
            }
            if !is_valid_pg_numeric_literal(trimmed) {
                return Err(CellValidationError::new(
                    class,
                    "유효한 numeric/decimal 숫자 형식을 입력하세요.",
                ));
            }
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Float => {
            let trimmed = raw.trim();
            match trimmed.to_ascii_lowercase().as_str() {
                "nan" => return Ok("NaN".to_owned()),
                "infinity" | "+infinity" | "inf" | "+inf" => return Ok("Infinity".to_owned()),
                "-infinity" | "-inf" => return Ok("-Infinity".to_owned()),
                _ => {}
            }
            if trimmed.is_empty() || trimmed.parse::<f64>().is_err() {
                return Err(CellValidationError::new(
                    class,
                    "유효한 부동소수점(real/double precision) 값을 입력하세요.",
                ));
            }
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Boolean => {
            let normalized = normalize_pg_boolean(raw).ok_or_else(|| {
                CellValidationError::new(
                    class,
                    "boolean 값은 true/false (또는 t/f, 1/0, yes/no, on/off)여야 합니다.",
                )
            })?;
            Ok(normalized.to_owned())
        }
        PgTypeClass::Json | PgTypeClass::Jsonb => {
            let trimmed = raw.trim();
            validate_json(trimmed).map_err(|err| {
                CellValidationError::new(class, format!("유효하지 않은 JSON 형식입니다: {err}"))
            })?;
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Array => {
            let trimmed = raw.trim();
            validate_pg_array_literal(trimmed)
                .map_err(|msg| CellValidationError::new(class, msg))?;
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Date => {
            let trimmed = raw.trim();
            let lower = trimmed.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "infinity" | "-infinity" | "epoch" | "today" | "tomorrow" | "yesterday"
            ) {
                return Ok(lower);
            }
            if parse_calendar_date(trimmed).is_none() {
                return Err(CellValidationError::new(
                    class,
                    "유효한 날짜(YYYY-MM-DD)를 입력하세요.",
                ));
            }
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Time | PgTypeClass::TimeTz => {
            let trimmed = raw.trim();
            if parse_pg_time_parts(trimmed, true).is_none() {
                return Err(CellValidationError::new(
                    class,
                    "유효한 시간(HH:MM 또는 HH:MM:SS[.fff][±HH:MM])을 입력하세요.",
                ));
            }
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Timestamp | PgTypeClass::Timestamptz => {
            let trimmed = raw.trim();
            let lower = trimmed.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "infinity" | "-infinity" | "epoch" | "now" | "today" | "tomorrow" | "yesterday"
            ) {
                return Ok(lower);
            }
            if parse_pg_timestamp_parts(trimmed, true).is_none()
                && parse_calendar_date(trimmed).is_none()
            {
                return Err(CellValidationError::new(
                    class,
                    "유효한 타임스탬프(YYYY-MM-DD HH:MM:SS[.fff][±HH:MM])를 입력하세요.",
                ));
            }
            Ok(trimmed.to_owned())
        }
        PgTypeClass::Bytea => {
            validate_pg_bytea(raw).map_err(|msg| CellValidationError::new(class, msg))?;
            Ok(raw.to_owned())
        }
        PgTypeClass::Uuid => normalize_pg_uuid(raw)
            .map_err(|msg| CellValidationError::new(class, msg)),
        PgTypeClass::Text => {
            if raw.contains('\0') {
                return Err(CellValidationError::new(
                    class,
                    "PostgreSQL 텍스트 값에는 NUL(\\0) 문자를 포함할 수 없습니다.",
                ));
            }
            if let Some(max_len) = parse_pg_char_max_len(type_name) {
                let char_len = raw.chars().count();
                if char_len > max_len {
                    return Err(CellValidationError::new(
                        class,
                        format!(
                            "최대 {max_len}자까지 입력할 수 있습니다 (현재 {char_len}자)."
                        ),
                    ));
                }
            }
            Ok(raw.to_owned())
        }
    }
}

fn parse_pg_char_max_len(type_name: &str) -> Option<usize> {
    let trimmed = type_name.trim();
    if trimmed.ends_with("[]") {
        return None;
    }
    let (base, rest) = trimmed.split_once('(')?;
    let len_str = rest.strip_suffix(')')?.trim();
    let is_char_type = matches!(
        base.trim().to_ascii_lowercase().as_str(),
        "character varying" | "varchar" | "character" | "char" | "bpchar"
    );
    if !is_char_type {
        return None;
    }
    len_str.parse::<usize>().ok()
}

pub fn validate_pg_cell_value(
    type_name: &str,
    nullable: bool,
    cell: &PgCellValue,
) -> Result<PgCellValue, CellValidationError> {
    let class = classify_pg_type(type_name);
    match cell {
        PgCellValue::Null => {
            if !nullable {
                return Err(CellValidationError::new(
                    class,
                    "NOT NULL 제약 조건으로 인해 NULL 값을 저장할 수 없습니다.",
                ));
            }
            Ok(PgCellValue::Null)
        }
        PgCellValue::Default => Ok(PgCellValue::Default),
        PgCellValue::Value { value } => {
            let normalized = validate_and_normalize_cell_str(type_name, value)?;
            Ok(PgCellValue::Value { value: normalized })
        }
    }
}

pub fn validate_and_normalize_pg_cell(
    column: &PgColumnMeta,
    cell: &PgCellValue,
) -> Result<PgCellValue, CellValidationError> {
    let class = classify_pg_type(&column.type_name);
    if !column.editable {
        return Err(CellValidationError::new(
            class,
            "읽기 전용 또는 생성 열(GENERATED/IDENTITY ALWAYS)은 수정할 수 없습니다.",
        )
        .with_column(&column.name));
    }

    if matches!(cell, PgCellValue::Default)
        && !column.has_default
        && !column.nullable
        && !column.is_identity
    {
        return Err(CellValidationError::new(
            class,
            "기본값이 없는 NOT NULL 열에는 DEFAULT를 사용할 수 없습니다.",
        )
        .with_column(&column.name));
    }

    validate_pg_cell_value(&column.type_name, column.nullable, cell)
        .map_err(|err| err.with_column(&column.name))
}

pub fn validate_and_normalize_table_changes(
    columns: &[PgColumnMeta],
    input: &PgTableChangesInput,
) -> Result<PgTableChangesInput, Vec<CellValidationError>> {
    let col_map: HashMap<&str, &PgColumnMeta> =
        columns.iter().map(|c| (c.name.as_str(), c)).collect();
    let mut errors: Vec<CellValidationError> = Vec::new();

    let mut normalized_inserts = Vec::with_capacity(input.inserts.len());
    for ins in &input.inserts {
        let mut values = HashMap::with_capacity(ins.values.len());
        for (col_name, cell) in &ins.values {
            match col_map.get(col_name.as_str()) {
                Some(col) => match validate_and_normalize_pg_cell(col, cell) {
                    Ok(norm) => {
                        values.insert(col_name.clone(), norm);
                    }
                    Err(err) => errors.push(err),
                },
                None => errors.push(
                    CellValidationError::new(
                        PgTypeClass::Text,
                        "테이블 메타데이터에 존재하지 않는 열입니다.",
                    )
                    .with_column(col_name),
                ),
            }
        }
        normalized_inserts.push(PgInsertRowInput { values });
    }

    let mut normalized_updates = Vec::with_capacity(input.updates.len());
    for upd in &input.updates {
        let mut changes = HashMap::with_capacity(upd.changes.len());
        for (col_name, cell) in &upd.changes {
            match col_map.get(col_name.as_str()) {
                Some(col) => match validate_and_normalize_pg_cell(col, cell) {
                    Ok(norm) => {
                        changes.insert(col_name.clone(), norm);
                    }
                    Err(err) => errors.push(err),
                },
                None => errors.push(
                    CellValidationError::new(
                        PgTypeClass::Text,
                        "테이블 메타데이터에 존재하지 않는 열입니다.",
                    )
                    .with_column(col_name),
                ),
            }
        }
        normalized_updates.push(PgUpdateRowInput {
            identity: upd.identity.clone(),
            expected_cells: upd.expected_cells.clone(),
            changes,
        });
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(PgTableChangesInput {
        schema: input.schema.clone(),
        name: input.name.clone(),
        identity_mode: input.identity_mode,
        primary_key_columns: input.primary_key_columns.clone(),
        inserts: normalized_inserts,
        updates: normalized_updates,
        deletes: input.deletes.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::{PgIdentityMode, PgRowIdentity};

    fn col_meta(name: &str, type_name: &str, nullable: bool, has_default: bool) -> PgColumnMeta {
        PgColumnMeta {
            name: name.into(),
            type_name: type_name.into(),
            type_oid: 0,
            nullable,
            has_default,
            is_primary_key: false,
            is_foreign_key: false,
            is_generated: false,
            is_identity: false,
            editable: true,
        }
    }

    #[test]
    fn classify_pg_type_and_detect_editor_kind_cover_all_pg_types_and_arrays() {
        let expected_classes = [
            ("int2", PgTypeClass::SmallInt, PgEditorKind::Text),
            ("smallint", PgTypeClass::SmallInt, PgEditorKind::Text),
            ("smallserial", PgTypeClass::SmallInt, PgEditorKind::Text),
            ("int4", PgTypeClass::Integer, PgEditorKind::Text),
            ("integer", PgTypeClass::Integer, PgEditorKind::Text),
            ("pg_catalog.int", PgTypeClass::Integer, PgEditorKind::Text),
            ("oid", PgTypeClass::Integer, PgEditorKind::Text),
            ("bigint", PgTypeClass::BigInt, PgEditorKind::Text),
            ("int8", PgTypeClass::BigInt, PgEditorKind::Text),
            ("numeric(24,4)", PgTypeClass::Numeric, PgEditorKind::Text),
            ("decimal", PgTypeClass::Numeric, PgEditorKind::Text),
            ("real", PgTypeClass::Float, PgEditorKind::Text),
            ("double precision", PgTypeClass::Float, PgEditorKind::Text),
            ("bool", PgTypeClass::Boolean, PgEditorKind::Boolean),
            ("BOOLEAN", PgTypeClass::Boolean, PgEditorKind::Boolean),
            ("pg_catalog.bool", PgTypeClass::Boolean, PgEditorKind::Boolean),
            ("json", PgTypeClass::Json, PgEditorKind::Json),
            ("JSONB", PgTypeClass::Jsonb, PgEditorKind::Json),
            ("date", PgTypeClass::Date, PgEditorKind::Date),
            ("pg_catalog.date", PgTypeClass::Date, PgEditorKind::Date),
            ("time", PgTypeClass::Time, PgEditorKind::Time),
            (
                "time(6) without time zone",
                PgTypeClass::Time,
                PgEditorKind::Time,
            ),
            ("timetz", PgTypeClass::TimeTz, PgEditorKind::Time),
            (
                "time(6) with time zone",
                PgTypeClass::TimeTz,
                PgEditorKind::Time,
            ),
            ("timestamp", PgTypeClass::Timestamp, PgEditorKind::Timestamp),
            (
                "timestamp(6) without time zone",
                PgTypeClass::Timestamp,
                PgEditorKind::Timestamp,
            ),
            (
                "timestamptz",
                PgTypeClass::Timestamptz,
                PgEditorKind::Timestamptz,
            ),
            (
                "timestamp(3) with time zone",
                PgTypeClass::Timestamptz,
                PgEditorKind::Timestamptz,
            ),
            ("bytea", PgTypeClass::Bytea, PgEditorKind::Text),
            ("uuid", PgTypeClass::Uuid, PgEditorKind::Text),
            ("text", PgTypeClass::Text, PgEditorKind::Text),
            (
                "character varying(255)",
                PgTypeClass::Text,
                PgEditorKind::Text,
            ),
            ("inet", PgTypeClass::Text, PgEditorKind::Text),
            ("", PgTypeClass::Text, PgEditorKind::Text),
        ];

        for (raw, expected_class, expected_kind) in expected_classes {
            assert_eq!(
                classify_pg_type(raw),
                expected_class,
                "classify_pg_type({raw:?})"
            );
            assert_eq!(
                detect_pg_editor_kind(raw),
                expected_kind,
                "detect_pg_editor_kind({raw:?})"
            );
        }

        for arr in [
            "boolean[]",
            "_bool",
            "jsonb[]",
            "_jsonb",
            "date array",
            "timestamptz[]",
            "_int8",
            "pg_catalog._text",
            "integer[]",
        ] {
            assert_eq!(classify_pg_type(arr), PgTypeClass::Array, "for {arr}");
            assert_eq!(detect_pg_editor_kind(arr), PgEditorKind::Text, "for {arr}");
        }

        assert!(is_pg_text_column_type("text"));
        assert!(is_pg_text_column_type("pg_catalog.text"));
        assert!(!is_pg_text_column_type("varchar(100)"));
        assert!(!is_pg_text_column_type("text[]"));

        assert!(is_pg_time_with_tz("timetz"));
        assert!(is_pg_time_with_tz("time(6) with time zone"));
        assert!(!is_pg_time_with_tz("time without time zone"));
        assert!(!is_pg_time_with_tz("timetz[]"));

        assert!(is_pg_temporal_kind(PgEditorKind::Date));
        assert!(is_pg_temporal_kind(PgEditorKind::Time));
        assert!(is_pg_temporal_kind(PgEditorKind::Timestamp));
        assert!(is_pg_temporal_kind(PgEditorKind::Timestamptz));
        assert!(!is_pg_temporal_kind(PgEditorKind::Boolean));
        assert!(!is_pg_temporal_kind(PgEditorKind::Json));
        assert!(!is_pg_temporal_kind(PgEditorKind::Text));
    }

    #[test]
    fn boolean_normalization_matches_pg_spellings() {
        for v in ["true", "TRUE", " t ", "1", "yes", "Y", "on"] {
            assert_eq!(normalize_pg_boolean(v), Some("true"), "for {v:?}");
        }
        for v in ["false", "FALSE", " f ", "0", "no", "N", "off"] {
            assert_eq!(normalize_pg_boolean(v), Some("false"), "for {v:?}");
        }
        for v in ["", "maybe", "2", "참"] {
            assert_eq!(normalize_pg_boolean(v), None, "for {v:?}");
        }
    }

    #[test]
    fn temporal_picker_parsing_formatting_and_tz_preservation() {
        assert_eq!(format_tz_offset_minutes(540), "+09:00");
        assert_eq!(format_tz_offset_minutes(-300), "-05:00");
        assert_eq!(format_tz_offset_minutes(0), "+00:00");

        assert_eq!(
            parse_pg_datetime_for_picker(Some("2026-12-22"), PgEditorKind::Date),
            "2026-12-22"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("2026-12-22 10:00:00"), PgEditorKind::Date),
            ""
        );
        assert_eq!(parse_pg_datetime_for_picker(None, PgEditorKind::Date), "");

        assert_eq!(
            parse_pg_datetime_for_picker(Some("09:30"), PgEditorKind::Time),
            "09:30:00"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("09:30:45.123456+09:00"), PgEditorKind::Time),
            "09:30:45"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("09:30:45Z"), PgEditorKind::Time),
            "09:30:45"
        );

        assert_eq!(
            parse_pg_datetime_for_picker(
                Some("2026-12-22 14:05:09.987"),
                PgEditorKind::Timestamp
            ),
            "2026-12-22T14:05:09"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(
                Some("2026-12-22T14:05+09:00"),
                PgEditorKind::Timestamptz
            ),
            "2026-12-22T14:05:00"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("2026-12-22"), PgEditorKind::Timestamp),
            "2026-12-22T00:00:00"
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("infinity"), PgEditorKind::Timestamptz),
            ""
        );
        assert_eq!(
            parse_pg_datetime_for_picker(Some("2026-12-22"), PgEditorKind::Text),
            ""
        );

        assert_eq!(
            apply_picker_value_to_pg_string(
                "2026-12-23",
                Some("2026-12-22"),
                PgEditorKind::Date,
                false,
                None
            ),
            "2026-12-23"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "",
                Some("2026-12-22"),
                PgEditorKind::Date,
                false,
                None
            ),
            ""
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "11:22:33",
                Some("09:00:00.456789+09:00"),
                PgEditorKind::Time,
                false,
                None
            ),
            "11:22:33.456789+09:00"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "11:22",
                None,
                PgEditorKind::Time,
                true,
                Some("+09:00")
            ),
            "11:22:00+09:00"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "2026-12-23T15:40:12",
                Some("2026-12-22T10:00:00.123"),
                PgEditorKind::Timestamp,
                false,
                None
            ),
            "2026-12-23T15:40:12.123"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "2026-12-23T15:40:12.999",
                Some("2026-12-22 10:00:00.123"),
                PgEditorKind::Timestamp,
                false,
                None
            ),
            "2026-12-23 15:40:12.999"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "2026-12-23T15:40:12",
                Some("2026-12-22 10:00:00.5+00"),
                PgEditorKind::Timestamptz,
                false,
                None
            ),
            "2026-12-23 15:40:12.5+00"
        );
        assert_eq!(
            apply_picker_value_to_pg_string(
                "2026-12-23T15:40:12",
                None,
                PgEditorKind::Timestamptz,
                false,
                Some("+09:00")
            ),
            "2026-12-23 15:40:12+09:00"
        );

        assert_eq!(
            format_pg_datetime_parts(PgEditorKind::Date, 2026, 1, 5, 7, 8, 9, false, "+09:00"),
            "2026-01-05"
        );
        assert_eq!(
            format_pg_datetime_parts(PgEditorKind::Time, 2026, 1, 5, 7, 8, 9, true, "+09:00"),
            "07:08:09+09:00"
        );
        assert_eq!(
            format_pg_datetime_parts(PgEditorKind::Timestamptz, 2026, 1, 5, 7, 8, 9, true, "+09:00"),
            "2026-01-05 07:08:09+09:00"
        );
    }

    #[test]
    fn json_validation_and_utf8_byte_size_and_f01_cell_display_fix() {
        let ok = validate_and_format_json(r#"{"이름":"홍길동","items":[1,2,3],"flag":true}"#);
        assert!(ok.valid);
        assert!(ok.error.is_none());
        assert!(ok.pretty.as_deref().unwrap().contains("\"이름\": \"홍길동\""));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(ok.minify.as_deref().unwrap()).unwrap(),
            serde_json::json!({"이름": "홍길동", "items": [1, 2, 3], "flag": true})
        );

        let bad = validate_and_format_json(r#"{"unterminated":"#);
        assert!(!bad.valid);
        assert!(bad.error.is_some());
        assert!(bad.pretty.is_none());
        assert!(bad.minify.is_none());

        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(1024), "1.0 KB");
        assert_eq!(format_byte_size(1500), "1.5 KB");
        assert_eq!(format_byte_size(1536), "1.5 KB");
        assert_eq!(format_byte_size(10 * 1024), "10 KB");
        assert_eq!(format_byte_size((2.5 * 1024.0 * 1024.0) as usize), "2.5 MB");

        assert_eq!(get_utf8_byte_length(None), 0);
        assert_eq!(get_utf8_byte_length(Some("")), 0);
        assert_eq!(get_utf8_byte_length(Some("hello")), 5);
        assert_eq!(get_utf8_byte_length(Some("한글")), 6);
        assert_eq!(get_utf8_byte_length(Some("🚀")), 4);
        let big_korean = "가".repeat(20_000);
        assert_eq!(get_utf8_byte_length(Some(&big_korean)), 60_000);

        assert_eq!(
            format_cell_display(None, 320),
            CellDisplay {
                text: String::new(),
                truncated: false,
                size_label: String::new(),
            }
        );
        assert_eq!(
            format_cell_display(Some(""), 320),
            CellDisplay {
                text: String::new(),
                truncated: false,
                size_label: String::new(),
            }
        );
        assert_eq!(
            format_cell_display(Some("line1\r\nline2\nline3\tcol"), 320),
            CellDisplay {
                text: "line1 ↵ line2 ↵ line3 col".into(),
                truncated: false,
                size_label: String::new(),
            }
        );

        let long_ascii = "a".repeat(400);
        let disp_ascii = format_cell_display(Some(&long_ascii), 100);
        assert!(disp_ascii.truncated);
        assert_eq!(disp_ascii.text.chars().count(), 101);
        assert!(disp_ascii.text.ends_with('…'));
        assert_eq!(disp_ascii.size_label, "400 B");

        let long_korean = "한".repeat(500);
        let disp_korean = format_cell_display(Some(&long_korean), 10);
        assert!(disp_korean.truncated);
        assert_eq!(disp_korean.text, format!("{}…", "한".repeat(10)));
        assert_eq!(disp_korean.size_label, "1.5 KB");

        let emojis = "🚀".repeat(300);
        let disp_emoji = format_cell_display(Some(&emojis), 5);
        assert!(disp_emoji.truncated);
        assert_eq!(disp_emoji.text, "🚀🚀🚀🚀🚀…");
        assert_eq!(disp_emoji.size_label, "1.2 KB");

        assert!(!is_long_or_multiline_text(None, 200));
        assert!(!is_long_or_multiline_text(Some(""), 200));
        assert!(!is_long_or_multiline_text(Some("short text"), 200));
        assert!(is_long_or_multiline_text(Some("a\nb"), 200));
        assert!(is_long_or_multiline_text(Some("a\rb"), 200));
        assert!(!is_long_or_multiline_text(Some(&"한".repeat(200)), 200));
        assert!(is_long_or_multiline_text(Some(&"한".repeat(201)), 200));
    }

    #[test]
    fn cell_validation_and_normalization_covers_all_pg_types_and_rejects_invalid_inputs() {
        assert_eq!(
            validate_and_normalize_cell_str("int2", " -32768 ").unwrap(),
            "-32768"
        );
        assert!(validate_and_normalize_cell_str("int2", "40000").is_err());
        assert_eq!(
            validate_and_normalize_cell_str("integer", " +42 ").unwrap(),
            "42"
        );
        assert!(validate_and_normalize_cell_str("integer", "9007199254740993").is_err());
        assert_eq!(
            validate_and_normalize_cell_str("oid", "3000000000").unwrap(),
            "3000000000"
        );
        assert!(validate_and_normalize_cell_str("oid", "-1").is_err());
        assert_eq!(
            validate_and_normalize_cell_str("bigint", " 9007199254740993 ").unwrap(),
            "9007199254740993"
        );
        assert_eq!(
            validate_and_normalize_cell_str("int8", "-9007199254740993").unwrap(),
            "-9007199254740993"
        );
        assert!(validate_and_normalize_cell_str("bigint", "12.5").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("numeric(24,4)", " 12345678901234.5678 ").unwrap(),
            "12345678901234.5678"
        );
        assert_eq!(
            validate_and_normalize_cell_str("numeric", "0.0000").unwrap(),
            "0.0000"
        );
        assert_eq!(
            validate_and_normalize_cell_str("numeric", "nan").unwrap(),
            "NaN"
        );
        assert_eq!(
            validate_and_normalize_cell_str("numeric", "-inf").unwrap(),
            "-Infinity"
        );
        assert!(validate_and_normalize_cell_str("numeric", "not-a-num").is_err());
        assert!(validate_and_normalize_cell_str("numeric", "").is_err());
        assert_eq!(
            validate_and_normalize_cell_str("double precision", " 3.14159e2 ").unwrap(),
            "3.14159e2"
        );
        assert!(validate_and_normalize_cell_str("float4", "abc").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("boolean", " Y ").unwrap(),
            "true"
        );
        assert_eq!(
            validate_and_normalize_cell_str("bool", "off").unwrap(),
            "false"
        );
        assert!(validate_and_normalize_cell_str("bool", "참").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("jsonb", r#" {"이름":"홍길동","ok":true} "#).unwrap(),
            r#"{"이름":"홍길동","ok":true}"#
        );
        assert!(validate_and_normalize_cell_str("json", "{invalid}").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("text[]", r#" {"인기","roast,dark"} "#).unwrap(),
            r#"{"인기","roast,dark"}"#
        );
        assert_eq!(
            validate_and_normalize_cell_str("integer[]", "{}").unwrap(),
            "{}"
        );
        assert_eq!(
            validate_and_normalize_cell_str("int4[]", "[1:2]={10,20}").unwrap(),
            "[1:2]={10,20}"
        );
        assert_eq!(
            validate_and_normalize_cell_str("int4[]", "[1:2][1:2]={{1,2},{3,4}}").unwrap(),
            "[1:2][1:2]={{1,2},{3,4}}"
        );
        assert_eq!(
            validate_and_normalize_cell_str("int4[]", "{{1,2},{3,4}}").unwrap(),
            "{{1,2},{3,4}}"
        );
        assert_eq!(
            validate_and_normalize_cell_str("text[]", r#"{a\,b,c\}d}"#).unwrap(),
            r#"{a\,b,c\}d}"#
        );
        assert!(validate_and_normalize_cell_str("int4[]", "[1:2]{1,2}").is_err());
        assert!(validate_and_normalize_cell_str("text[]", "not-an-array").is_err());
        assert!(validate_and_normalize_cell_str("text[]", "{1,,2}").is_err());
        assert!(validate_and_normalize_cell_str("text[]", r#"{"unterminated}"#).is_err());

        let multibyte_inputs = [
            "한글날짜입력테스트",
            "2026-12-한",
            "12:한",
            "12:34:한",
            "12:34:56+한a",
            "12:34:56+ab:한",
            "2026-12-22 12:34:56+한a",
            "한글🚀테스트문자열입니다",
        ];
        for sample in multibyte_inputs {
            for ty in ["date", "time", "timetz", "timestamp", "timestamptz", "uuid"] {
                assert!(
                    validate_and_normalize_cell_str(ty, sample).is_err(),
                    "expected Err (not panic) for ({ty}, {sample:?})"
                );
            }
            for kind in [
                PgEditorKind::Date,
                PgEditorKind::Time,
                PgEditorKind::Timestamp,
                PgEditorKind::Timestamptz,
            ] {
                assert_eq!(
                    parse_pg_datetime_for_picker(Some(sample), kind),
                    "",
                    "picker parse must not panic for ({kind:?}, {sample:?})"
                );
                let _ = apply_picker_value_to_pg_string(sample, Some(sample), kind, true, Some("+09:00"));
            }
        }

        assert_eq!(
            validate_and_normalize_cell_str("date", "2024-02-29").unwrap(),
            "2024-02-29"
        );
        assert_eq!(
            validate_and_normalize_cell_str("date", "INFINITY").unwrap(),
            "infinity"
        );
        assert!(validate_and_normalize_cell_str("date", "2026-02-29").is_err());
        assert!(validate_and_normalize_cell_str("date", "2026-13-01").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("time", "09:30:15.123456").unwrap(),
            "09:30:15.123456"
        );
        assert_eq!(
            validate_and_normalize_cell_str("timetz", "09:30:15.123456+09:00").unwrap(),
            "09:30:15.123456+09:00"
        );
        assert!(validate_and_normalize_cell_str("time", "25:00:00").is_err());
        assert!(validate_and_normalize_cell_str("timetz", "12:00:00+99:00").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("timestamp", "2026-12-22 09:30:15.123456").unwrap(),
            "2026-12-22 09:30:15.123456"
        );
        assert_eq!(
            validate_and_normalize_cell_str("timestamptz", "2026-12-22T09:30:15Z").unwrap(),
            "2026-12-22T09:30:15Z"
        );
        assert!(validate_and_normalize_cell_str("timestamptz", "not-a-ts").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("bytea", "\\xdeadbeef00ff").unwrap(),
            "\\xdeadbeef00ff"
        );
        assert_eq!(
            validate_and_normalize_cell_str("bytea", "\\x").unwrap(),
            "\\x"
        );
        assert_eq!(
            validate_and_normalize_cell_str("bytea", "hello\\\\\\000").unwrap(),
            "hello\\\\\\000"
        );
        assert!(validate_and_normalize_cell_str("bytea", "\\xabc").is_err());
        assert!(validate_and_normalize_cell_str("bytea", "\\xzzzz").is_err());
        assert!(validate_and_normalize_cell_str("bytea", "\\q").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("uuid", "550E8400E29B41D4A716446655440000").unwrap(),
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(
            validate_and_normalize_cell_str("uuid", "{550E8400-e29b-41d4-a716-446655440000}")
                .unwrap(),
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert!(validate_and_normalize_cell_str("uuid", "not-a-uuid").is_err());

        let mut prev = String::new();
        for _ in 0..64 {
            let id = generate_uuid_v7();
            assert_eq!(id.len(), 36);
            assert_eq!(&id[14..15], "7", "UUIDv7 must have version nibble 7: {id}");
            assert!(
                matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
                "UUIDv7 must have RFC 9562 variant nibble: {id}"
            );
            assert_eq!(validate_and_normalize_cell_str("uuid", &id).unwrap(), id);
            if !prev.is_empty() {
                assert!(id > prev, "UUIDv7 must be strictly monotonic: {prev} -> {id}");
            }
            prev = id;
        }
        assert_eq!(
            validate_and_normalize_cell_str("text", "  프리미엄 원두 \n ").unwrap(),
            "  프리미엄 원두 \n "
        );
        assert_eq!(validate_and_normalize_cell_str("text", "").unwrap(), "");
        assert!(validate_and_normalize_cell_str("text", "abc\0def").is_err());
    }

    #[test]
    fn validate_pg_cell_and_table_changes_enforces_nullability_editability_and_normalization() {
        let cols = vec![
            col_meta("id", "integer", false, false),
            col_meta("active", "boolean", false, true),
            col_meta("label", "text", true, false),
            PgColumnMeta {
                name: "upper_sku".into(),
                type_name: "text".into(),
                type_oid: 25,
                nullable: true,
                has_default: false,
                is_primary_key: false,
                is_foreign_key: false,
                is_generated: true,
                is_identity: false,
                editable: false,
            },
        ];

        assert!(validate_and_normalize_pg_cell(&cols[0], &PgCellValue::Null).is_err());
        assert_eq!(
            validate_and_normalize_pg_cell(&cols[2], &PgCellValue::Null).unwrap(),
            PgCellValue::Null
        );

        assert!(validate_and_normalize_pg_cell(&cols[0], &PgCellValue::Default).is_err());
        assert_eq!(
            validate_and_normalize_pg_cell(&cols[1], &PgCellValue::Default).unwrap(),
            PgCellValue::Default
        );

        let gen_err = validate_and_normalize_pg_cell(
            &cols[3],
            &PgCellValue::Value { value: "X".into() },
        )
        .unwrap_err();
        assert_eq!(gen_err.column.as_deref(), Some("upper_sku"));
        let cmd_err: CommandError = gen_err.into();
        assert!(!cmd_err.disconnected);

        let mut ins_vals = HashMap::new();
        ins_vals.insert("id".into(), PgCellValue::Value { value: " 42 ".into() });
        ins_vals.insert(
            "active".into(),
            PgCellValue::Value {
                value: "YES".into(),
            },
        );
        ins_vals.insert("label".into(), PgCellValue::Null);

        let mut upd_vals = HashMap::new();
        upd_vals.insert("active".into(), PgCellValue::Value { value: "0".into() });

        let raw_changes = PgTableChangesInput {
            schema: "public".into(),
            name: "order items".into(),
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec![],
            inserts: vec![PgInsertRowInput { values: ins_vals }],
            updates: vec![PgUpdateRowInput {
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                expected_cells: HashMap::new(),
                changes: upd_vals,
            }],
            deletes: vec![],
        };

        let normalized = validate_and_normalize_table_changes(&cols, &raw_changes).unwrap();
        assert_eq!(
            normalized.inserts[0].values.get("id"),
            Some(&PgCellValue::Value { value: "42".into() })
        );
        assert_eq!(
            normalized.inserts[0].values.get("active"),
            Some(&PgCellValue::Value {
                value: "true".into()
            })
        );
        assert_eq!(
            normalized.updates[0].changes.get("active"),
            Some(&PgCellValue::Value {
                value: "false".into()
            })
        );

        let mut bad_vals = HashMap::new();
        bad_vals.insert("id".into(), PgCellValue::Value { value: "abc".into() });
        bad_vals.insert("unknown_col".into(), PgCellValue::Value { value: "1".into() });
        let bad_changes = PgTableChangesInput {
            schema: "public".into(),
            name: "order items".into(),
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec![],
            inserts: vec![PgInsertRowInput { values: bad_vals }],
            updates: vec![],
            deletes: vec![],
        };
        let errs = validate_and_normalize_table_changes(&cols, &bad_changes).unwrap_err();
        assert_eq!(errs.len(), 2);
    }

    #[test]
    fn validate_json_and_clock_24h_and_tz_offsets_and_bytea_octal_bounds() {
        assert!(validate_json(r#"{"a":1,"b":[true,null,"한글"]}"#).is_ok());
        assert!(validate_json("{unclosed").is_err());

        assert_eq!(
            validate_and_normalize_cell_str("time", "24:00:00").unwrap(),
            "24:00:00"
        );
        assert_eq!(
            validate_and_normalize_cell_str("time", "24:00:00.000000").unwrap(),
            "24:00:00.000000"
        );
        assert!(validate_and_normalize_cell_str("time", "24:00:01").is_err());
        assert!(validate_and_normalize_cell_str("time", "24:01:00").is_err());
        assert!(validate_and_normalize_cell_str("time", "24:00:00.1").is_err());

        for offset in ["+09", "+0900", "+09:00", "+090000", "+09:00:00", "-05:30"] {
            let sample = format!("12:34:56{offset}");
            assert_eq!(
                validate_and_normalize_cell_str("timetz", &sample).unwrap(),
                sample
            );
        }

        assert_eq!(
            validate_and_normalize_cell_str("bytea", r"\000\377\\").unwrap(),
            r"\000\377\\"
        );
        assert!(validate_and_normalize_cell_str("bytea", r"\400").is_err());
        assert!(validate_and_normalize_cell_str("bytea", r"\77").is_err());
        assert!(validate_and_normalize_cell_str("bytea", r"abc\").is_err());
    }

    #[test]
    fn bounded_char_and_varchar_enforce_character_length_limit() {
        assert_eq!(
            validate_and_normalize_cell_str("character varying(3)", "가나다").unwrap(),
            "가나다"
        );
        assert!(validate_and_normalize_cell_str("character varying(3)", "abcd").is_err());
        assert!(validate_and_normalize_cell_str("varchar(3)", "가나다라").is_err());
        assert!(validate_and_normalize_cell_str("character(2)", "abc").is_err());
        assert_eq!(
            validate_and_normalize_cell_str("character varying(3)[]", "{abcd}").unwrap(),
            "{abcd}"
        );
    }

    #[test]
    fn json_formatting_preserves_high_precision_numbers_and_duplicate_keys() {
        let raw = r#"{"big":90071992547409931234567890,"dec":1.200,"dup":1,"dup":2}"#;
        let res = validate_and_format_json(raw);
        assert!(res.valid, "valid JSON must pass validation: {:?}", res.error);
        let pretty = res.pretty.expect("pretty output expected");
        assert!(pretty.contains("90071992547409931234567890"));
        assert!(pretty.contains("1.200"));
        assert_eq!(pretty.matches("\"dup\"").count(), 2);

        let compact = res.minify.expect("minify output expected");
        assert_eq!(compact, raw);
    }
}
