//! Pure-Rust tabular export formatting (CSV, TSV, JSON, SQL INSERT, Markdown) and filename helpers.
//!
//! Designed for 100% parity with `src/exportFormat.js`, while fixing pre-GPUI finding **F-06**
//! by disambiguating duplicate or empty column names in `INSERT INTO` column lists (e.g. from
//! ad-hoc `JOIN` queries returning multiple `"id"` columns).

use crate::error::CommandError;
use crate::postgres::{PgTableDataResponse, QueryResult};
use crate::service::write_utf8_text_file;
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Supported tabular export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Csv,
    Tsv,
    Json,
    SqlInsert,
    Markdown,
}

impl ExportFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::SqlInsert => "sql",
            Self::Markdown => "md",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Json => "JSON",
            Self::SqlInsert => "SQL INSERT",
            Self::Markdown => "Markdown",
        }
    }
}

/// Target metadata and column type hints for SQL `INSERT` generation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlInsertOptions {
    #[serde(default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub column_types: Vec<String>,
    #[serde(default)]
    pub overriding_system_value: bool,
    #[serde(default)]
    pub identity_columns: Vec<String>,
}

/// Tri-state cell representation for tabular exports that must distinguish an explicit
/// string value, SQL `NULL`, and SQL `DEFAULT` (for example, staged table inserts or
/// `GENERATED ALWAYS AS IDENTITY` columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlExportCell {
    Value(String),
    Null,
    Default,
}

fn sql_insert_column_indices(table: &PgTableDataResponse) -> Vec<usize> {
    table
        .columns
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| (!col.is_generated).then_some(idx))
        .collect()
}

impl SqlInsertOptions {
    /// Builds `SqlInsertOptions` directly from a `PgTableDataResponse` (schema, table,
    /// non-generated PG type names, non-generated identity column names, and
    /// `OVERRIDING SYSTEM VALUE` when any non-generated identity column is included).
    pub fn from_pg_table(table: &PgTableDataResponse) -> Self {
        let kept = sql_insert_column_indices(table);
        let column_types = kept
            .iter()
            .map(|&idx| table.columns[idx].type_name.clone())
            .collect();
        let identity_columns: Vec<String> = kept
            .iter()
            .filter(|&&idx| table.columns[idx].is_identity)
            .map(|&idx| table.columns[idx].name.clone())
            .collect();
        let overriding_system_value = !identity_columns.is_empty();
        Self {
            schema: Some(table.schema.clone()),
            table: Some(table.name.clone()),
            column_types,
            overriding_system_value,
            identity_columns,
        }
    }
}

/// Quotes a PostgreSQL SQL identifier with double quotes, doubling embedded `"` characters.
pub fn quote_sql_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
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

fn normalize_type_base(type_name: &str) -> String {
    let raw = type_name.trim().to_ascii_lowercase();
    if raw.is_empty() || raw.contains('[') || raw.starts_with('_') || has_word_array(&raw) {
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

fn is_pg_integer_base_type(base: &str) -> bool {
    matches!(
        base,
        "smallint"
            | "integer"
            | "bigint"
            | "int"
            | "int2"
            | "int4"
            | "int8"
            | "smallserial"
            | "serial"
            | "bigserial"
            | "serial2"
            | "serial4"
            | "serial8"
    )
}

fn is_pg_numeric_base_type(base: &str) -> bool {
    is_pg_integer_base_type(base)
        || matches!(
            base,
            "decimal" | "numeric" | "real" | "float4" | "float8" | "double precision" | "oid"
        )
}

fn is_pg_boolean_base_type(base: &str) -> bool {
    matches!(base, "bool" | "boolean")
}

/// Matches JS `NUMERIC_LITERAL_RE = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/`.
fn is_valid_sql_numeric_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
        if i >= bytes.len() {
            return false;
        }
    }

    // Integer part: `0` or `[1-9]\d*`
    match bytes[i] {
        b'0' => {
            i += 1;
        }
        b'1'..=b'9' => {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        _ => return false,
    }

    // Optional fractional part: `\.\d+`
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }

    // Optional exponent part: `[eE][+-]?\d+`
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

/// Disambiguates duplicate and empty column names (`["id", "id"]` -> `["id", "id_2"]`,
/// `[""]` -> `["col_1"]`), avoiding collisions with already-present names.
pub fn disambiguate_columns(columns: &[String]) -> Vec<String> {
    let mut used = HashSet::with_capacity(columns.len());
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(columns.len());
    columns
        .iter()
        .enumerate()
        .map(|(idx, raw)| {
            let base = if raw.is_empty() {
                format!("col_{}", idx + 1)
            } else {
                raw.clone()
            };
            if used.insert(base.clone()) {
                counts.insert(base.clone(), 1);
                return base;
            }
            let mut suffix = counts.get(&base).copied().unwrap_or(1) + 1;
            let mut candidate = format!("{base}_{suffix}");
            while used.contains(&candidate) {
                suffix += 1;
                candidate = format!("{base}_{suffix}");
            }
            used.insert(candidate.clone());
            counts.insert(base, suffix);
            candidate
        })
        .collect()
}

fn push_escaped_csv_cell(out: &mut String, value: Option<&str>) {
    let Some(str_val) = value else {
        return;
    };
    if str_val.contains([',', '"', '\r', '\n']) {
        out.push('"');
        for ch in str_val.chars() {
            if ch == '"' {
                out.push('"');
                out.push('"');
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(str_val);
    }
}

/// Formats tabular string/NULL rows as RFC 4180 CSV (`\r\n` line endings).
pub fn format_csv(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    if columns.is_empty() && rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut has_line = false;

    if !columns.is_empty() {
        for (idx, col) in columns.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_escaped_csv_cell(&mut out, Some(col.as_str()));
        }
        has_line = true;
    }

    for row in rows {
        if has_line {
            out.push_str("\r\n");
        }
        has_line = true;
        let width = if !columns.is_empty() {
            columns.len()
        } else {
            row.len()
        };
        for idx in 0..width {
            if idx > 0 {
                out.push(',');
            }
            let cell = row.get(idx).and_then(|c| c.as_deref());
            push_escaped_csv_cell(&mut out, cell);
        }
    }

    out
}

fn json_value_to_opt_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            Some(serde_json::to_string(value).unwrap_or_default())
        }
    }
}

/// Formats tabular `serde_json::Value` rows as RFC 4180 CSV (`\r\n` line endings).
pub fn format_csv_values(columns: &[String], rows: &[Vec<serde_json::Value>]) -> String {
    let string_rows: Vec<Vec<Option<String>>> = rows
        .iter()
        .map(|row| row.iter().map(json_value_to_opt_string).collect())
        .collect();
    format_csv(columns, &string_rows)
}

fn push_escaped_tsv_cell(out: &mut String, value: Option<&str>) {
    let Some(str_val) = value else {
        return;
    };
    let mut chars = str_val.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
}

/// Formats a single row as TSV, flattening tabs and CR/LF newlines to spaces.
pub fn format_row_tsv(row: &[Option<String>]) -> String {
    let mut out = String::new();
    for (idx, cell) in row.iter().enumerate() {
        if idx > 0 {
            out.push('\t');
        }
        push_escaped_tsv_cell(&mut out, cell.as_deref());
    }
    out
}

/// Formats tabular rows as TSV (`\n` line endings), flattening tabs and newlines to spaces.
pub fn format_tsv(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    if columns.is_empty() && rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut has_line = false;

    if !columns.is_empty() {
        for (idx, col) in columns.iter().enumerate() {
            if idx > 0 {
                out.push('\t');
            }
            push_escaped_tsv_cell(&mut out, Some(col.as_str()));
        }
        has_line = true;
    }

    for row in rows {
        if has_line {
            out.push('\n');
        }
        has_line = true;
        let width = if !columns.is_empty() {
            columns.len()
        } else {
            row.len()
        };
        for idx in 0..width {
            if idx > 0 {
                out.push('\t');
            }
            let cell = row.get(idx).and_then(|c| c.as_deref());
            push_escaped_tsv_cell(&mut out, cell);
        }
    }

    out
}

struct OrderedOptionRow<'a> {
    keys: &'a [String],
    cells: &'a [Option<String>],
}

impl Serialize for OrderedOptionRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.keys.len()))?;
        for (idx, key) in self.keys.iter().enumerate() {
            let val = self.cells.get(idx).and_then(|c| c.as_deref());
            map.serialize_entry(key, &val)?;
        }
        map.end()
    }
}

struct OrderedJsonValueRow<'a> {
    keys: &'a [String],
    cells: &'a [serde_json::Value],
}

impl Serialize for OrderedJsonValueRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.keys.len()))?;
        for (idx, key) in self.keys.iter().enumerate() {
            let val = self.cells.get(idx).unwrap_or(&serde_json::Value::Null);
            map.serialize_entry(key, val)?;
        }
        map.end()
    }
}

/// Formats a single row as a pretty-printed JSON object, disambiguating duplicate columns
/// and preserving original column order and `NULL` vs `""`.
pub fn format_row_json(columns: &[String], row: &[Option<String>]) -> String {
    let keys = disambiguate_columns(columns);
    let obj = OrderedOptionRow {
        keys: &keys,
        cells: row,
    };
    serde_json::to_string_pretty(&obj).unwrap_or_else(|_| "{}".to_owned())
}

/// Formats tabular rows as a pretty-printed JSON array of objects, disambiguating duplicate
/// columns and preserving exact column order and `NULL` vs `""`.
pub fn format_json(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    let keys = disambiguate_columns(columns);
    let objects: Vec<OrderedOptionRow<'_>> = rows
        .iter()
        .map(|row| OrderedOptionRow {
            keys: &keys,
            cells: row,
        })
        .collect();
    serde_json::to_string_pretty(&objects).unwrap_or_else(|_| "[]".to_owned())
}

/// Formats tabular `serde_json::Value` rows as a pretty-printed JSON array of objects,
/// disambiguating duplicate columns and preserving exact column order and native JSON value types.
pub fn format_json_values(columns: &[String], rows: &[Vec<serde_json::Value>]) -> String {
    let keys = disambiguate_columns(columns);
    let objects: Vec<OrderedJsonValueRow<'_>> = rows
        .iter()
        .map(|row| OrderedJsonValueRow {
            keys: &keys,
            cells: row,
        })
        .collect();
    serde_json::to_string_pretty(&objects).unwrap_or_else(|_| "[]".to_owned())
}

fn format_sql_str_value(
    value: Option<&str>,
    col_type: Option<&str>,
    is_identity: bool,
) -> String {
    let Some(str_val) = value else {
        return "NULL".to_owned();
    };
    let base_type = col_type.map(normalize_type_base).unwrap_or_default();

    if !base_type.is_empty() && is_pg_boolean_base_type(&base_type) {
        let lower = str_val.trim().to_ascii_lowercase();
        if lower == "true" || lower == "t" {
            return "TRUE".to_owned();
        }
        if lower == "false" || lower == "f" {
            return "FALSE".to_owned();
        }
    }

    if is_identity || (!base_type.is_empty() && is_pg_integer_base_type(&base_type)) {
        return match parse_sql_integer_literal(str_val) {
            Some(int_val) => int_val.to_string(),
            None => format!("'{}'", str_val.replace('\'', "''")),
        };
    }

    if !base_type.is_empty() && is_pg_numeric_base_type(&base_type) {
        let trimmed = str_val.trim();
        if is_valid_sql_numeric_literal(trimmed) {
            return trimmed.to_owned();
        }
    }

    format!("'{}'", str_val.replace('\'', "''"))
}

fn format_sql_json_value(
    value: Option<&serde_json::Value>,
    col_type: Option<&str>,
    is_identity: bool,
) -> String {
    let Some(val) = value else {
        return "NULL".to_owned();
    };
    match val {
        serde_json::Value::Null => "NULL".to_owned(),
        serde_json::Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        serde_json::Value::Number(n) => {
            let rendered = n.to_string();
            let base_type = col_type.map(normalize_type_base).unwrap_or_default();
            if is_identity || (!base_type.is_empty() && is_pg_integer_base_type(&base_type)) {
                return match parse_sql_integer_literal(&rendered) {
                    Some(int_val) => int_val.to_string(),
                    None => format!("'{}'", rendered),
                };
            }
            rendered
        }
        serde_json::Value::String(s) => format_sql_str_value(Some(s.as_str()), col_type, is_identity),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            let serialized = serde_json::to_string(val).unwrap_or_default();
            format!("'{}'", serialized.replace('\'', "''"))
        }
    }
}

fn resolve_sql_target(options: &SqlInsertOptions) -> String {
    let schema = options.schema.as_deref().map(str::trim).unwrap_or("");
    let table = options.table.as_deref().map(str::trim).unwrap_or("");
    if !table.is_empty() {
        if !schema.is_empty() {
            format!("{}.{}", quote_sql_ident(schema), quote_sql_ident(table))
        } else {
            quote_sql_ident(table)
        }
    } else {
        quote_sql_ident("query_result")
    }
}

fn escape_sql_string_literal(s: &str) -> String {
    s.replace('\'', "''")
}

fn format_sql_bigint_literal(value: i64) -> String {
    if value < 0 {
        format!("({value})::bigint")
    } else {
        format!("{value}::bigint")
    }
}

fn trim_pg_ascii_whitespace(raw: &str) -> &str {
    raw.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'))
}

fn i64_from_sign_and_magnitude(neg: bool, mag: u64) -> Option<i64> {
    if neg {
        let min_abs = i64::MIN.unsigned_abs();
        if mag < min_abs {
            Some(-(mag as i64))
        } else if mag == min_abs {
            Some(i64::MIN)
        } else {
            None
        }
    } else if mag <= i64::MAX as u64 {
        Some(mag as i64)
    } else {
        None
    }
}

fn parse_pg_radix_prefix(rest: &str) -> Option<(u64, &str)> {
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' {
        match bytes[1] {
            b'x' | b'X' => Some((16, &rest[2..])),
            b'o' | b'O' => Some((8, &rest[2..])),
            b'b' | b'B' => Some((2, &rest[2..])),
            _ => None,
        }
    } else {
        None
    }
}

/// Parses the unsigned body after a PostgreSQL 16 radix prefix (`0x`/`0o`/`0b`).
///
/// Allows a single `_` right after the prefix (`0x_1`) or between digits (`0x1_a_f`),
/// and rejects empty bodies, trailing `_`, adjacent `__`, out-of-radix digits, and `u64` overflow.
fn parse_pg_radix_magnitude(body: &str, radix: u64) -> Option<u64> {
    let bytes = body.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut mag: u64 = 0;
    let mut has_digit = false;
    let mut prev_underscore = false;
    for &b in bytes {
        if b == b'_' {
            if prev_underscore {
                return None;
            }
            prev_underscore = true;
            continue;
        }
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u64,
            b'a'..=b'f' => (b - b'a' + 10) as u64,
            b'A'..=b'F' => (b - b'A' + 10) as u64,
            _ => return None,
        };
        if digit >= radix {
            return None;
        }
        mag = mag.checked_mul(radix)?.checked_add(digit)?;
        has_digit = true;
        prev_underscore = false;
    }
    if !has_digit || prev_underscore {
        return None;
    }
    Some(mag)
}

/// Validates a PostgreSQL 16 decimal digit group with optional `_` separators and strips `_`.
///
/// Allows ASCII digits `0-9` with single `_` separators strictly between digits (never leading,
/// trailing, or adjacent `__`).
fn strip_pg_decimal_underscores(part: &str) -> Option<Vec<u8>> {
    let bytes = part.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut prev_underscore = true;
    for &b in bytes {
        if b == b'_' {
            if prev_underscore {
                return None;
            }
            prev_underscore = true;
        } else if b.is_ascii_digit() {
            out.push(b);
            prev_underscore = false;
        } else {
            return None;
        }
    }
    if prev_underscore {
        return None;
    }
    Some(out)
}

/// Parses an exact SQL integer (including PostgreSQL 16 `0x`/`0o`/`0b` radix literals and `_`
/// digit separators), zero-fraction decimal, or scientific-notation numeric literal (e.g. `"1"`,
/// `"-2"`, `"+5"`, `"0x_1_a"`, `"0o7_7"`, `"0b1_010"`, `"1_000"`, `"1.0"`, `"-2.00"`, `"1."`,
/// `"1e0"`, `"1.5e2"`, `"100e-2"`) into an `i64`. Rejects non-integer fractions, malformed
/// literals, misplaced underscores, and out-of-`i64` overflow.
fn parse_sql_integer_literal(raw: &str) -> Option<i64> {
    let s = trim_pg_ascii_whitespace(raw);
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }

    let (neg, rest) = match bytes[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if rest.is_empty() {
        return None;
    }

    if let Some((radix, body)) = parse_pg_radix_prefix(rest) {
        let mag = parse_pg_radix_magnitude(body, radix)?;
        return i64_from_sign_and_magnitude(neg, mag);
    }

    let (mantissa, exp_part) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };

    let exp: i128 = if let Some(exp_str) = exp_part {
        let exp_bytes = exp_str.as_bytes();
        if exp_bytes.is_empty() {
            return None;
        }
        let (exp_neg, exp_digits_str) = match exp_bytes[0] {
            b'-' => (true, &exp_str[1..]),
            b'+' => (false, &exp_str[1..]),
            _ => (false, exp_str),
        };
        let exp_digits = strip_pg_decimal_underscores(exp_digits_str)?;
        let mut exp_mag: i128 = 0;
        for &b in &exp_digits {
            exp_mag = exp_mag
                .saturating_mul(10)
                .saturating_add((b - b'0') as i128)
                .min(i64::MAX as i128);
        }
        if exp_neg {
            -exp_mag
        } else {
            exp_mag
        }
    } else {
        0
    };

    let (int_str, frac_str) = match mantissa.find('.') {
        Some(dot) => (&mantissa[..dot], &mantissa[dot + 1..]),
        None => (mantissa, ""),
    };
    if int_str.is_empty() && frac_str.is_empty() {
        return None;
    }
    let int_digits = if int_str.is_empty() {
        Vec::new()
    } else {
        strip_pg_decimal_underscores(int_str)?
    };
    let frac_digits = if frac_str.is_empty() {
        Vec::new()
    } else {
        strip_pg_decimal_underscores(frac_str)?
    };

    let mut digits = Vec::with_capacity(int_digits.len() + frac_digits.len());
    digits.extend_from_slice(&int_digits);
    digits.extend_from_slice(&frac_digits);

    let first_non_zero = match digits.iter().position(|&b| b != b'0') {
        Some(idx) => idx,
        None => return Some(0),
    };
    let last_non_zero = digits
        .iter()
        .rposition(|&b| b != b'0')
        .unwrap_or(first_non_zero);
    let sig = &digits[first_non_zero..=last_non_zero];
    let trailing_zeros = (digits.len() - 1 - last_non_zero) as i128;

    let scale = exp - (frac_digits.len() as i128) + trailing_zeros;
    if scale < 0 || (sig.len() as i128) + scale > 19 {
        return None;
    }

    let mut mag: u64 = 0;
    for &b in sig {
        mag = mag.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    for _ in 0..scale {
        mag = mag.checked_mul(10)?;
    }

    i64_from_sign_and_magnitude(neg, mag)
}

fn format_identity_reachable_predicate(val_bigint: &str, val_numeric: &str) -> String {
    format!(
        "((__dbgate_seq.seqincrement > 0 AND (({val_bigint} BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax AND MOD({val_numeric} - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND {val_bigint} BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD({val_numeric} - __dbgate_seq.seqmin::numeric, __dbgate_seq.seqincrement::numeric) = 0))) OR (__dbgate_seq.seqincrement < 0 AND (({val_bigint} BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqstart AND MOD({val_numeric} - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND {val_bigint} BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD({val_numeric} - __dbgate_seq.seqmax::numeric, __dbgate_seq.seqincrement::numeric) = 0))))"
    )
}

fn format_identity_setval_sql(
    target: &str,
    col_name: &str,
    later_explicit_values: &[i64],
) -> String {
    let target_lit = escape_sql_string_literal(target);
    let col_lit = escape_sql_string_literal(col_name);
    let quoted_col = quote_sql_ident(col_name);
    let table_bigint = format!("__dbgate_tbl.{quoted_col}::bigint");
    let table_numeric = format!("__dbgate_tbl.{quoted_col}::numeric");
    let table_pred = format_identity_reachable_predicate(&table_bigint, &table_numeric);
    let batch_union = if later_explicit_values.is_empty() {
        String::new()
    } else {
        let values = later_explicit_values
            .iter()
            .map(|&v| format!("({})", format_sql_bigint_literal(v)))
            .collect::<Vec<_>>()
            .join(", ");
        let batch_pred =
            format_identity_reachable_predicate("__dbgate_b.x", "__dbgate_b.x::numeric");
        format!(
            " UNION ALL SELECT __dbgate_b.x FROM (VALUES {values}) AS __dbgate_b(x) WHERE {batch_pred}"
        )
    };
    format!(
        "WITH __dbgate_seq AS (SELECT seqrelid, seqstart, seqincrement, seqmin, seqmax, seqcycle FROM pg_catalog.pg_sequence WHERE seqrelid = pg_get_serial_sequence('{target_lit}', '{col_lit}')::regclass), \
__dbgate_occ AS (SELECT DISTINCT __dbgate_src.x FROM __dbgate_seq CROSS JOIN LATERAL (SELECT {table_bigint} AS x FROM {target} AS __dbgate_tbl WHERE __dbgate_tbl.{quoted_col} IS NOT NULL AND {table_pred}{batch_union}) AS __dbgate_src), \
__dbgate_tail AS (SELECT CASE WHEN __dbgate_seq.seqincrement > 0 THEN MAX(__dbgate_occ.x) ELSE MIN(__dbgate_occ.x) END AS tail_val FROM __dbgate_seq JOIN __dbgate_occ ON TRUE GROUP BY __dbgate_seq.seqincrement), \
__dbgate_cands AS (SELECT __dbgate_raw.prio, __dbgate_raw.g AS g FROM __dbgate_seq CROSS JOIN (SELECT 1 AS prio, (__dbgate_tail.tail_val::numeric + __dbgate_seq.seqincrement::numeric) AS g FROM __dbgate_seq JOIN __dbgate_tail ON TRUE UNION ALL SELECT 2 AS prio, __dbgate_seq.seqstart::numeric AS g FROM __dbgate_seq UNION ALL SELECT 3 AS prio, (CASE WHEN __dbgate_seq.seqincrement > 0 THEN __dbgate_seq.seqmin ELSE __dbgate_seq.seqmax END)::numeric AS g FROM __dbgate_seq WHERE __dbgate_seq.seqcycle UNION ALL SELECT 3 AS prio, (__dbgate_occ.x::numeric + __dbgate_seq.seqincrement::numeric) AS g FROM __dbgate_seq CROSS JOIN __dbgate_occ) AS __dbgate_raw WHERE __dbgate_raw.g BETWEEN __dbgate_seq.seqmin::numeric AND __dbgate_seq.seqmax::numeric), \
__dbgate_pick AS (SELECT CASE WHEN __dbgate_cands.g BETWEEN __dbgate_seq.seqmin::numeric AND __dbgate_seq.seqmax::numeric THEN __dbgate_cands.g::bigint END AS next_val FROM __dbgate_seq CROSS JOIN __dbgate_cands WHERE NOT EXISTS (SELECT 1 FROM __dbgate_occ AS __dbgate_eq WHERE __dbgate_eq.x::numeric = __dbgate_cands.g) ORDER BY __dbgate_cands.prio ASC, CASE WHEN __dbgate_seq.seqincrement > 0 THEN __dbgate_cands.g ELSE -__dbgate_cands.g END ASC LIMIT 1) \
SELECT setval(pg_get_serial_sequence('{target_lit}', '{col_lit}'), COALESCE((SELECT next_val FROM __dbgate_pick), (SELECT tail_val FROM __dbgate_tail), __dbgate_seq.seqstart), (SELECT next_val FROM __dbgate_pick) IS NULL) FROM __dbgate_seq;"
    )
}

fn later_explicit_values(
    ordered_rows: &[&[SqlExportCell]],
    col_idx: usize,
    from_row_ix: usize,
) -> Vec<i64> {
    let mut values = Vec::new();
    for row in &ordered_rows[from_row_ix..] {
        if let Some(SqlExportCell::Value(raw)) = row.get(col_idx) {
            if let Some(val) = parse_sql_integer_literal(raw) {
                values.push(val);
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    values
}

fn matching_identity_columns<'a>(
    safe_cols: &'a [String],
    options: &SqlInsertOptions,
) -> Vec<(usize, &'a str)> {
    if options.identity_columns.is_empty() {
        return Vec::new();
    }
    let identity_set: HashSet<&str> = options
        .identity_columns
        .iter()
        .map(String::as_str)
        .collect();
    safe_cols
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| {
            identity_set
                .contains(col.as_str())
                .then_some((idx, col.as_str()))
        })
        .collect()
}

/// Formats tabular rows as PostgreSQL `INSERT INTO ... VALUES (...);` statements.
///
/// Duplicate and empty column names (e.g. from JOIN queries) are disambiguated via
/// [`disambiguate_columns`] so emitted SQL never repeats a column name.
/// When `options.identity_columns` contains included identity columns with explicit values, emits
/// a direction-aware, bounds-safe trailing `SELECT setval(...)` statement per identity column so
/// subsequent auto-generated inserts advance past restored explicit values without collisions or
/// out-of-bounds sequence errors.
pub fn format_sql_insert(
    columns: &[String],
    rows: &[Vec<Option<String>>],
    options: &SqlInsertOptions,
) -> String {
    if columns.is_empty() || rows.is_empty() {
        return String::new();
    }

    let target = resolve_sql_target(options);
    let safe_cols = disambiguate_columns(columns);
    let col_list = safe_cols
        .iter()
        .map(|c| quote_sql_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let overriding = if options.overriding_system_value {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };

    let identity_cols = matching_identity_columns(&safe_cols, options);
    let identity_col_indices: HashSet<usize> =
        identity_cols.iter().map(|&(idx, _)| idx).collect();

    let mut stmts: Vec<String> = rows
        .iter()
        .map(|row| {
            let values = (0..safe_cols.len())
                .map(|idx| {
                    let cell = row.get(idx).and_then(|c| c.as_deref());
                    let col_type = options.column_types.get(idx).map(String::as_str);
                    format_sql_str_value(cell, col_type, identity_col_indices.contains(&idx))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {target} ({col_list}){overriding} VALUES ({values});")
        })
        .collect();

    for (idx, col_name) in identity_cols {
        if rows
            .iter()
            .any(|row| row.get(idx).and_then(|c| c.as_deref()).is_some())
        {
            stmts.push(format_identity_setval_sql(&target, col_name, &[]));
        }
    }

    stmts.join("\n")
}

/// Formats tri-state [`SqlExportCell`] rows as PostgreSQL `INSERT INTO ... VALUES (...);`
/// statements, preserving the distinction between literal values, `NULL`, and unquoted `DEFAULT`.
///
/// When `options.identity_columns` matches included columns and at least one row supplies an
/// explicit identity value, emits rows with no identity `DEFAULT` first (in relative order)
/// followed by rows with one or more identity `DEFAULT` cells (in relative order), synchronizing
/// each identity sequence that has explicit values before every `DEFAULT` cell and once after all
/// rows (including later explicit values on cross-mixed multi-identity rows) so generated keys
/// never collide with restored explicit IDs.
pub fn format_sql_insert_cells(
    columns: &[String],
    rows: &[Vec<SqlExportCell>],
    options: &SqlInsertOptions,
) -> String {
    if columns.is_empty() || rows.is_empty() {
        return String::new();
    }

    let target = resolve_sql_target(options);
    let safe_cols = disambiguate_columns(columns);
    let col_list = safe_cols
        .iter()
        .map(|c| quote_sql_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let overriding = if options.overriding_system_value {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };

    let identity_cols = matching_identity_columns(&safe_cols, options);
    let identity_col_indices: HashSet<usize> =
        identity_cols.iter().map(|&(idx, _)| idx).collect();

    let render_row = |row: &[SqlExportCell]| -> String {
        let values = (0..safe_cols.len())
            .map(|idx| {
                let col_type = options.column_types.get(idx).map(String::as_str);
                let is_identity = identity_col_indices.contains(&idx);
                match row.get(idx) {
                    Some(SqlExportCell::Value(s)) => {
                        format_sql_str_value(Some(s.as_str()), col_type, is_identity)
                    }
                    Some(SqlExportCell::Default) => "DEFAULT".to_owned(),
                    Some(SqlExportCell::Null) | None => "NULL".to_owned(),
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("INSERT INTO {target} ({col_list}){overriding} VALUES ({values});")
    };

    if identity_cols.is_empty() {
        return rows
            .iter()
            .map(|r| render_row(r))
            .collect::<Vec<_>>()
            .join("\n");
    }

    let col_has_explicit: Vec<bool> = identity_cols
        .iter()
        .map(|&(idx, _)| {
            rows.iter()
                .any(|row| matches!(row.get(idx), Some(SqlExportCell::Value(_))))
        })
        .collect();
    if !col_has_explicit.iter().any(|&has| has) {
        return rows
            .iter()
            .map(|r| render_row(r))
            .collect::<Vec<_>>()
            .join("\n");
    }

    let mut no_default_rows: Vec<&[SqlExportCell]> = Vec::new();
    let mut with_default_rows: Vec<&[SqlExportCell]> = Vec::new();
    for row in rows {
        let has_default_identity = identity_cols
            .iter()
            .any(|&(idx, _)| matches!(row.get(idx), Some(SqlExportCell::Default)));
        if has_default_identity {
            with_default_rows.push(row.as_slice());
        } else {
            no_default_rows.push(row.as_slice());
        }
    }

    let mut ordered_rows: Vec<&[SqlExportCell]> = Vec::with_capacity(rows.len());
    ordered_rows.extend(no_default_rows);
    ordered_rows.extend(with_default_rows);

    let mut stmts: Vec<String> = Vec::with_capacity(rows.len() + identity_cols.len() * 2);

    for (row_ix, row) in ordered_rows.iter().enumerate() {
        for (k, &(col_idx, col_name)) in identity_cols.iter().enumerate() {
            if col_has_explicit[k] && matches!(row.get(col_idx), Some(SqlExportCell::Default)) {
                let later_values = later_explicit_values(&ordered_rows, col_idx, row_ix + 1);
                stmts.push(format_identity_setval_sql(&target, col_name, &later_values));
            }
        }

        stmts.push(render_row(row));
    }

    for (k, &(_, col_name)) in identity_cols.iter().enumerate() {
        if col_has_explicit[k] {
            stmts.push(format_identity_setval_sql(&target, col_name, &[]));
        }
    }

    stmts.join("\n")
}

/// Formats tabular `serde_json::Value` rows as PostgreSQL `INSERT INTO ... VALUES (...);` statements,
/// with duplicate column disambiguation.
pub fn format_sql_insert_values(
    columns: &[String],
    rows: &[Vec<serde_json::Value>],
    options: &SqlInsertOptions,
) -> String {
    if columns.is_empty() || rows.is_empty() {
        return String::new();
    }

    let target = resolve_sql_target(options);
    let safe_cols = disambiguate_columns(columns);
    let col_list = safe_cols
        .iter()
        .map(|c| quote_sql_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let overriding = if options.overriding_system_value {
        " OVERRIDING SYSTEM VALUE"
    } else {
        ""
    };

    let identity_cols = matching_identity_columns(&safe_cols, options);
    let identity_col_indices: HashSet<usize> =
        identity_cols.iter().map(|&(idx, _)| idx).collect();

    let mut stmts: Vec<String> = rows
        .iter()
        .map(|row| {
            let values = (0..safe_cols.len())
                .map(|idx| {
                    let cell = row.get(idx);
                    let col_type = options.column_types.get(idx).map(String::as_str);
                    format_sql_json_value(cell, col_type, identity_col_indices.contains(&idx))
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {target} ({col_list}){overriding} VALUES ({values});")
        })
        .collect();

    for (idx, col_name) in identity_cols {
        if rows
            .iter()
            .any(|row| !matches!(row.get(idx), None | Some(serde_json::Value::Null)))
        {
            stmts.push(format_identity_setval_sql(&target, col_name, &[]));
        }
    }

    stmts.join("\n")
}

fn push_escaped_markdown_cell(out: &mut String, value: Option<&str>) {
    let Some(str_val) = value else {
        out.push_str("NULL");
        return;
    };
    let mut chars = str_val.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            _ => out.push(ch),
        }
    }
}

/// Formats tabular rows as a GitHub-Flavored Markdown table, escaping `|`, converting
/// newlines to `<br>`, and rendering `None` as `NULL`.
pub fn format_markdown(columns: &[String], rows: &[Vec<Option<String>>]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(rows.len() + 2);

    let mut header = String::from("| ");
    for (idx, col) in columns.iter().enumerate() {
        if idx > 0 {
            header.push_str(" | ");
        }
        push_escaped_markdown_cell(&mut header, Some(col.as_str()));
    }
    header.push_str(" |");
    lines.push(header);

    let sep_cells = vec!["---"; columns.len()].join(" | ");
    lines.push(format!("| {sep_cells} |"));

    for row in rows {
        let mut line = String::from("| ");
        for idx in 0..columns.len() {
            if idx > 0 {
                line.push_str(" | ");
            }
            let cell = row.get(idx).and_then(|c| c.as_deref());
            push_escaped_markdown_cell(&mut line, cell);
        }
        line.push_str(" |");
        lines.push(line);
    }

    lines.join("\n")
}

/// Builds a filesystem-safe export filename from `base_name` and `extension`, preserving
/// Unicode/Korean characters while collapsing invalid path/punctuation runs into `_`.
pub fn build_export_filename(base_name: &str, extension: &str) -> String {
    let trimmed = base_name.trim();
    let mut collapsed = String::with_capacity(trimmed.len());
    let mut last_was_sep = false;
    for ch in trimmed.chars() {
        let is_bad = ch.is_whitespace()
            || matches!(ch, '\\' | '/' | ':' | '"' | '*' | '?' | '<' | '>' | '|');
        if is_bad {
            if !last_was_sep {
                collapsed.push('_');
                last_was_sep = true;
            }
        } else {
            collapsed.push(ch);
            last_was_sep = false;
        }
    }
    let cleaned = collapsed.trim_matches(|c| c == '.' || c == '_');
    let stem = if cleaned.is_empty() {
        "export"
    } else {
        cleaned
    };
    let ext_raw = extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let ext = if ext_raw.is_empty() {
        "txt"
    } else {
        ext_raw.as_str()
    };
    format!("{stem}.{ext}")
}

/// Formats tabular rows according to `ExportFormat`.
pub fn export_rows(
    columns: &[String],
    rows: &[Vec<Option<String>>],
    format: ExportFormat,
    sql_options: Option<&SqlInsertOptions>,
) -> String {
    match format {
        ExportFormat::Csv => format_csv(columns, rows),
        ExportFormat::Tsv => format_tsv(columns, rows),
        ExportFormat::Json => format_json(columns, rows),
        ExportFormat::SqlInsert => {
            let default_opts = SqlInsertOptions::default();
            format_sql_insert(columns, rows, sql_options.unwrap_or(&default_opts))
        }
        ExportFormat::Markdown => format_markdown(columns, rows),
    }
}

/// Exports a [`QueryResult`] into the requested [`ExportFormat`].
pub fn export_query_result(
    result: &QueryResult,
    format: ExportFormat,
    sql_options: Option<&SqlInsertOptions>,
) -> String {
    export_rows(&result.columns, &result.rows, format, sql_options)
}

/// Exports a [`PgTableDataResponse`] into the requested [`ExportFormat`].
///
/// For [`ExportFormat::SqlInsert`], excludes PostgreSQL `GENERATED` columns (while preserving exact
/// alignment across column names, PostgreSQL type hints, and row cells) and emits
/// `OVERRIDING SYSTEM VALUE` when identity columns are present so exported statements restore
/// cleanly into an identical empty table. When every column is generated and rows exist, emits one
/// `INSERT INTO ... DEFAULT VALUES;` statement per row so row count is preserved on restore.
/// Display formats (CSV, TSV, JSON, Markdown) retain all columns.
pub fn export_pg_table_data(table: &PgTableDataResponse, format: ExportFormat) -> String {
    if format == ExportFormat::SqlInsert {
        let kept = sql_insert_column_indices(table);
        let sql_opts = SqlInsertOptions::from_pg_table(table);
        if kept.is_empty() {
            if table.rows.is_empty() {
                return String::new();
            }
            let target = resolve_sql_target(&sql_opts);
            let stmt = format!("INSERT INTO {target} DEFAULT VALUES;");
            return vec![stmt; table.rows.len()].join("\n");
        }
        let columns: Vec<String> = kept
            .iter()
            .map(|&idx| table.columns[idx].name.clone())
            .collect();
        let rows: Vec<Vec<Option<String>>> = table
            .rows
            .iter()
            .map(|r| {
                kept.iter()
                    .map(|&idx| r.cells.get(idx).cloned().flatten())
                    .collect()
            })
            .collect();
        return format_sql_insert(&columns, &rows, &sql_opts);
    }

    let columns: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    let rows: Vec<Vec<Option<String>>> = table.rows.iter().map(|r| r.cells.clone()).collect();
    export_rows(&columns, &rows, format, None)
}

/// Exports tri-state [`SqlExportCell`] rows against a [`PgTableDataResponse`] schema into the
/// requested [`ExportFormat`].
///
/// For [`ExportFormat::SqlInsert`], excludes PostgreSQL `GENERATED` columns (projecting column
/// names, type hints, and row cells by the same kept indices), emits `OVERRIDING SYSTEM VALUE`
/// when kept columns include an identity column, and renders [`SqlExportCell::Default`] as
/// unquoted `DEFAULT`. For all-generated tables with non-empty rows, emits one
/// `INSERT INTO ... DEFAULT VALUES;` statement per row.
///
/// Display formats (CSV, TSV, JSON, Markdown) retain all columns and map `Value(s) -> Some(s)`
/// and `Null` / `Default` -> `None`.
pub fn export_pg_table_cells(
    table: &PgTableDataResponse,
    rows: &[Vec<SqlExportCell>],
    format: ExportFormat,
) -> String {
    if format == ExportFormat::SqlInsert {
        let kept = sql_insert_column_indices(table);
        let sql_opts = SqlInsertOptions::from_pg_table(table);
        if kept.is_empty() {
            if rows.is_empty() {
                return String::new();
            }
            let target = resolve_sql_target(&sql_opts);
            let stmt = format!("INSERT INTO {target} DEFAULT VALUES;");
            return vec![stmt; rows.len()].join("\n");
        }
        let columns: Vec<String> = kept
            .iter()
            .map(|&idx| table.columns[idx].name.clone())
            .collect();
        let projected_rows: Vec<Vec<SqlExportCell>> = rows
            .iter()
            .map(|r| {
                kept.iter()
                    .map(|&idx| r.get(idx).cloned().unwrap_or(SqlExportCell::Null))
                    .collect()
            })
            .collect();
        return format_sql_insert_cells(&columns, &projected_rows, &sql_opts);
    }

    let columns: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    let opt_rows: Vec<Vec<Option<String>>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|cell| match cell {
                    SqlExportCell::Value(s) => Some(s.clone()),
                    SqlExportCell::Null | SqlExportCell::Default => None,
                })
                .collect()
        })
        .collect();
    export_rows(&columns, &opt_rows, format, None)
}

/// Formats tabular rows and writes UTF-8 text to `path` via [`write_utf8_text_file`].
pub async fn export_rows_to_file(
    path: PathBuf,
    columns: &[String],
    rows: &[Vec<Option<String>>],
    format: ExportFormat,
    sql_options: Option<&SqlInsertOptions>,
) -> Result<String, CommandError> {
    let content = export_rows(columns, rows, format, sql_options);
    write_utf8_text_file(path, content).await
}

/// Formats a [`QueryResult`] and writes UTF-8 text to `path` via [`write_utf8_text_file`].
pub async fn export_query_result_to_file(
    path: PathBuf,
    result: &QueryResult,
    format: ExportFormat,
    sql_options: Option<&SqlInsertOptions>,
) -> Result<String, CommandError> {
    let content = export_query_result(result, format, sql_options);
    write_utf8_text_file(path, content).await
}

/// Formats a [`PgTableDataResponse`] and writes UTF-8 text to `path` via [`write_utf8_text_file`].
pub async fn export_pg_table_data_to_file(
    path: PathBuf,
    table: &PgTableDataResponse,
    format: ExportFormat,
) -> Result<String, CommandError> {
    let content = export_pg_table_data(table, format);
    write_utf8_text_file(path, content).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::{PgColumnMeta, PgDataRow, PgIdentityMode, PgRowIdentity};
    use crate::service::sanitize_export_file_name;

    fn cols(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn row(items: &[Option<&str>]) -> Vec<Option<String>> {
        items.iter().map(|s| s.map(str::to_owned)).collect()
    }

    #[test]
    fn disambiguate_columns_handles_duplicates_collisions_and_empty_names() {
        assert_eq!(
            disambiguate_columns(&cols(&["id", "name", "id"])),
            cols(&["id", "name", "id_2"])
        );
        assert_eq!(
            disambiguate_columns(&cols(&["id", "id_2", "id"])),
            cols(&["id", "id_2", "id_3"])
        );
        assert_eq!(
            disambiguate_columns(&cols(&["", "", "", "col_1"])),
            cols(&["col_1", "col_2", "col_3", "col_1_2"])
        );
        assert!(disambiguate_columns(&[]).is_empty());
    }

    #[test]
    fn format_csv_quotes_special_chars_and_handles_null_and_korean_utf8() {
        assert_eq!(format_csv(&[], &[]), "");
        let csv = format_csv(
            &cols(&["id", "상품명", "비고"]),
            &[
                row(&[Some("1"), Some("사과, \"특품\""), Some("첫 줄\n둘째 줄")]),
                row(&[Some("2"), None, Some("")]),
                row(&[Some("3"), Some("한글 🚀")]),
            ],
        );
        assert_eq!(
            csv,
            [
                "id,상품명,비고",
                "1,\"사과, \"\"특품\"\"\",\"첫 줄\n둘째 줄\"",
                "2,,",
                "3,한글 🚀,",
            ]
            .join("\r\n")
        );

        // CR-only cells are also RFC 4180 quoted
        let cr_csv = format_csv(&cols(&["note"]), &[row(&[Some("a\rb")])]);
        assert_eq!(cr_csv, "note\r\n\"a\rb\"");
    }

    #[test]
    fn format_csv_values_handles_json_scalars_and_nested_values() {
        let csv = format_csv_values(
            &cols(&["id", "active", "note", "meta"]),
            &[vec![
                serde_json::json!(1),
                serde_json::json!(true),
                serde_json::Value::Null,
                serde_json::json!({"k": "한글"}),
            ]],
        );
        assert_eq!(csv, "id,active,note,meta\r\n1,true,,\"{\"\"k\"\":\"\"한글\"\"}\"");
    }

    #[test]
    fn format_tsv_and_row_tsv_flatten_tabs_and_newlines() {
        assert_eq!(format_tsv(&[], &[]), "");
        assert_eq!(
            format_row_tsv(&row(&[Some("a\tb"), Some("c\r\nd"), None, Some("한글")])),
            "a b\tc d\t\t한글"
        );
        let tsv = format_tsv(
            &cols(&["col1", "col2"]),
            &[
                row(&[Some("hello\nworld"), Some("x\ty")]),
                row(&[None, Some("끝")]),
            ],
        );
        assert_eq!(tsv, "col1\tcol2\nhello world\tx y\n\t끝");
    }

    #[test]
    fn format_json_and_row_json_preserve_order_disambiguate_and_distinguish_null_vs_empty() {
        let row_json = format_row_json(
            &cols(&["id", "id", "이름"]),
            &row(&[Some("1"), Some("2"), Some("홍길동")]),
        );
        // Verify key order is preserved (not sorted alphabetically)
        let id_pos = row_json.find("\"id\"").unwrap();
        let id2_pos = row_json.find("\"id_2\"").unwrap();
        let kr_pos = row_json.find("\"이름\"").unwrap();
        assert!(id_pos < id2_pos && id2_pos < kr_pos);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&row_json).unwrap(),
            serde_json::json!({ "id": "1", "id_2": "2", "이름": "홍길동" })
        );

        let all_json = format_json(
            &cols(&["z_id", "a_label", "note"]),
            &[
                row(&[Some("9007199254740993"), None, Some("")]),
                row(&[Some("2"), Some("한글")]),
            ],
        );
        let z_pos = all_json.find("\"z_id\"").unwrap();
        let a_pos = all_json.find("\"a_label\"").unwrap();
        assert!(z_pos < a_pos, "column order must be preserved in JSON output");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&all_json).unwrap(),
            serde_json::json!([
                { "z_id": "9007199254740993", "a_label": null, "note": "" },
                { "z_id": "2", "a_label": "한글", "note": null },
            ])
        );
        assert_eq!(format_json(&cols(&["a"]), &[]), "[]");

        // Native serde_json::Value rows
        let typed = format_json_values(
            &cols(&["id", "id", "flag"]),
            &[vec![
                serde_json::json!(1),
                serde_json::json!(2),
                serde_json::json!(true),
            ]],
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&typed).unwrap(),
            serde_json::json!([{ "id": 1, "id_2": 2, "flag": true }])
        );
    }

    #[test]
    fn format_sql_insert_handles_types_escaping_nulls_and_fixes_f06_duplicate_columns() {
        assert_eq!(
            format_sql_insert(&[], &[row(&[Some("1")])], &SqlInsertOptions::default()),
            ""
        );
        assert_eq!(
            format_sql_insert(&cols(&["id"]), &[], &SqlInsertOptions::default()),
            ""
        );

        let opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("order items".into()),
            column_types: cols(&[
                "int4",
                "bigint",
                "numeric(12,2)",
                "pg_catalog.bool",
                "int4[]",
                "text",
            ]),
            overriding_system_value: false,
            ..Default::default()
        };

        let sql = format_sql_insert(
            &cols(&["id", "big_id", "price", "active", "tags", "label"]),
            &[
                row(&[
                    Some("1"),
                    Some("9007199254740993"),
                    Some("12345.67"),
                    Some("t"),
                    Some("{1,2}"),
                    Some("O'Reilly 한글"),
                ]),
                row(&[
                    Some("2"),
                    Some("-9007199254740993"),
                    Some("NaN"),
                    Some("false"),
                    None,
                    Some(""),
                ]),
                row(&[
                    Some("01"),
                    Some("42"),
                    Some("Infinity"),
                    Some("TRUE"),
                    None,
                    Some("'; DROP TABLE users; --"),
                ]),
            ],
            &opts,
        );
        let lines: Vec<&str> = sql.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[0],
            "INSERT INTO \"public\".\"order items\" (\"id\", \"big_id\", \"price\", \"active\", \"tags\", \"label\") VALUES (1, 9007199254740993, 12345.67, TRUE, '{1,2}', 'O''Reilly 한글');"
        );
        assert_eq!(
            lines[1],
            "INSERT INTO \"public\".\"order items\" (\"id\", \"big_id\", \"price\", \"active\", \"tags\", \"label\") VALUES (2, -9007199254740993, 'NaN', FALSE, NULL, '');"
        );
        assert_eq!(
            lines[2],
            "INSERT INTO \"public\".\"order items\" (\"id\", \"big_id\", \"price\", \"active\", \"tags\", \"label\") VALUES (1, 42, 'Infinity', TRUE, NULL, '''; DROP TABLE users; --');"
        );

        // Non-integer numeric column still quotes leading-zero non-canonical strings safely
        assert_eq!(
            format_sql_insert(
                &cols(&["price"]),
                &[row(&[Some("01")])],
                &SqlInsertOptions {
                    schema: Some("public".into()),
                    table: Some("prices".into()),
                    column_types: cols(&["numeric(12,2)"]),
                    overriding_system_value: false,
                    ..Default::default()
                }
            ),
            "INSERT INTO \"public\".\"prices\" (\"price\") VALUES ('01');"
        );

        // Default target table & double-quote identifier escaping
        assert_eq!(
            format_sql_insert(
                &cols(&["x"]),
                &[row(&[Some("1")])],
                &SqlInsertOptions::default()
            ),
            "INSERT INTO \"query_result\" (\"x\") VALUES ('1');"
        );
        assert_eq!(
            format_sql_insert(
                &cols(&["x"]),
                &[row(&[Some("1")])],
                &SqlInsertOptions {
                    schema: None,
                    table: Some("my\"tbl".into()),
                    column_types: vec![],
                    overriding_system_value: false,
                    ..Default::default()
                }
            ),
            "INSERT INTO \"my\"\"tbl\" (\"x\") VALUES ('1');"
        );

        // F-06 FIX: duplicate JOIN columns & empty column names are disambiguated in SQL INSERT
        let join_sql = format_sql_insert(
            &cols(&["id", "name", "id", ""]),
            &[row(&[Some("1"), Some("홍길동"), Some("99"), Some("note")])],
            &SqlInsertOptions {
                schema: None,
                table: None,
                column_types: cols(&["int4", "text", "int4", "text"]),
                overriding_system_value: false,
                ..Default::default()
            },
        );
        assert_eq!(
            join_sql,
            "INSERT INTO \"query_result\" (\"id\", \"name\", \"id_2\", \"col_4\") VALUES (1, '홍길동', 99, 'note');"
        );

        // Value-typed SQL INSERT also disambiguates duplicate columns
        let val_sql = format_sql_insert_values(
            &cols(&["id", "id", "ok"]),
            &[vec![
                serde_json::json!(10),
                serde_json::json!(20),
                serde_json::json!(false),
            ]],
            &SqlInsertOptions::default(),
        );
        assert_eq!(
            val_sql,
            "INSERT INTO \"query_result\" (\"id\", \"id_2\", \"ok\") VALUES (10, 20, FALSE);"
        );
    }

    #[test]
    fn format_markdown_and_build_export_filename_match_js_parity() {
        assert_eq!(format_markdown(&[], &[]), "");
        let md = format_markdown(
            &cols(&["col|1", "내용"]),
            &[
                row(&[Some("a|b"), Some("줄1\r\n줄2")]),
                row(&[None, Some("값")]),
            ],
        );
        assert_eq!(
            md,
            ["| col\\|1 | 내용 |", "| --- | --- |", "| a\\|b | 줄1<br>줄2 |", "| NULL | 값 |"]
                .join("\n")
        );

        assert_eq!(
            build_export_filename("public.order items", "CSV"),
            "public.order_items.csv"
        );
        assert_eq!(
            build_export_filename("주문/내역:*?\"<>|", ".json"),
            "주문_내역.json"
        );
        assert_eq!(build_export_filename("   ...   ", ""), "export.txt");
        assert_eq!(build_export_filename("report", "..SQL"), "report.sql");

        // Built filenames pass service::sanitize_export_file_name cleanly without modification
        let built = build_export_filename("주문/내역:*?\"<>|", "csv");
        assert_eq!(sanitize_export_file_name(&built), built);
    }

    #[test]
    fn export_query_result_and_pg_table_data_and_file_write_work_end_to_end() {
        let qr = QueryResult {
            columns: cols(&["id", "id", "label"]),
            rows: vec![row(&[Some("1"), Some("2"), Some("한글, 테스트")])],
            count: 1,
            truncated: false,
            truncation_reason: None,
            statement_count: 1,
        };
        assert_eq!(
            export_query_result(&qr, ExportFormat::SqlInsert, None),
            "INSERT INTO \"query_result\" (\"id\", \"id_2\", \"label\") VALUES ('1', '2', '한글, 테스트');"
        );
        assert_eq!(
            export_query_result(&qr, ExportFormat::Csv, None),
            "id,id,label\r\n1,2,\"한글, 테스트\""
        );

        let table = PgTableDataResponse {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            read_only_reason: None,
            columns: vec![
                PgColumnMeta {
                    name: "id".into(),
                    type_name: "integer".into(),
                    type_oid: 23,
                    nullable: false,
                    has_default: false,
                    is_primary_key: true,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "active".into(),
                    type_name: "boolean".into(),
                    type_oid: 16,
                    nullable: false,
                    has_default: true,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "label".into(),
                    type_name: "text".into(),
                    type_oid: 25,
                    nullable: true,
                    has_default: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
            ],
            foreign_keys: vec![],
            limit: 100,
            rows: vec![PgDataRow {
                row_id: "0".into(),
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["7".into()],
                },
                cells: row(&[Some("7"), Some("t"), Some("프리미엄 원두")]),
            }],
            truncated: false,
            truncation_reason: None,
        };

        assert_eq!(
            export_pg_table_data(&table, ExportFormat::SqlInsert),
            "INSERT INTO \"public\".\"order items\" (\"id\", \"active\", \"label\") VALUES (7, TRUE, '프리미엄 원두');"
        );

        crate::block_on(async {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("dbgate_export_mod_test_{unique}"));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(build_export_filename("public.order items", "sql"));
            let written = export_pg_table_data_to_file(path.clone(), &table, ExportFormat::SqlInsert)
                .await
                .unwrap();
            assert_eq!(written, path.to_string_lossy());
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "INSERT INTO \"public\".\"order items\" (\"id\", \"active\", \"label\") VALUES (7, TRUE, '프리미엄 원두');"
            );
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn export_pg_table_sql_excludes_generated_columns_and_handles_identity_columns() {
        let make_col =
            |name: &str, type_name: &str, is_generated: bool, is_identity: bool| PgColumnMeta {
                name: name.into(),
                type_name: type_name.into(),
                type_oid: 25,
                nullable: true,
                has_default: false,
                is_primary_key: name == "id",
                is_foreign_key: false,
                is_generated,
                is_identity,
                editable: !is_generated && !is_identity,
            };

        // Mix generated columns in the middle and end alongside an identity column and typed cols
        let table = PgTableDataResponse {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            read_only_reason: None,
            columns: vec![
                make_col("id", "integer", false, true),
                make_col("sku", "text", false, false),
                make_col("upper_sku", "text", true, false),
                make_col("amount", "numeric(12,2)", false, false),
                make_col("active", "boolean", false, false),
                make_col("summary", "text", true, false),
            ],
            foreign_keys: vec![],
            limit: 100,
            rows: vec![
                PgDataRow {
                    row_id: "pk:2:10".into(),
                    identity: PgRowIdentity::PrimaryKey {
                        values: vec!["10".into()],
                    },
                    cells: row(&[
                        Some("10"),
                        Some("sku-1"),
                        Some("SKU-1"),
                        Some("120.50"),
                        Some("true"),
                        Some("10:SKU-1"),
                    ]),
                },
                PgDataRow {
                    row_id: "pk:2:20".into(),
                    identity: PgRowIdentity::PrimaryKey {
                        values: vec!["20".into()],
                    },
                    cells: row(&[
                        Some("20"),
                        Some("sku-2"),
                        Some("SKU-2"),
                        None,
                        Some("false"),
                        Some("20:SKU-2"),
                    ]),
                },
            ],
            truncated: false,
            truncation_reason: None,
        };

        let opts = SqlInsertOptions::from_pg_table(&table);
        assert_eq!(opts.column_types, cols(&["integer", "text", "numeric(12,2)", "boolean"]));
        assert!(opts.overriding_system_value);
        assert_eq!(opts.identity_columns, cols(&["id"]));

        // SQL INSERT excludes generated columns, keeps type/cell alignment, adds OVERRIDING SYSTEM VALUE,
        // and appends sequence synchronization after explicit identity inserts.
        let sql = export_pg_table_data(&table, ExportFormat::SqlInsert);
        assert_eq!(
            sql,
            [
                "INSERT INTO \"public\".\"order items\" (\"id\", \"sku\", \"amount\", \"active\") OVERRIDING SYSTEM VALUE VALUES (10, 'sku-1', 120.50, TRUE);",
                "INSERT INTO \"public\".\"order items\" (\"id\", \"sku\", \"amount\", \"active\") OVERRIDING SYSTEM VALUE VALUES (20, 'sku-2', NULL, FALSE);",
                format_identity_setval_sql("\"public\".\"order items\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(!sql.contains("upper_sku"));
        assert!(!sql.contains("summary"));

        // Value-based SQL INSERT honors overriding_system_value too
        let val_sql = format_sql_insert_values(
            &cols(&["id", "sku"]),
            &[vec![serde_json::json!(10), serde_json::json!("sku-1")]],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("items".into()),
                column_types: cols(&["integer", "text"]),
                overriding_system_value: true,
                ..Default::default()
            },
        );
        assert_eq!(
            val_sql,
            "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (10, 'sku-1');"
        );

        // Non-SQL display formats keep all generated columns intact
        let csv = export_pg_table_data(&table, ExportFormat::Csv);
        assert!(csv.starts_with("id,sku,upper_sku,amount,active,summary\r\n"));
        assert!(csv.contains("SKU-1"));

        let tsv = export_pg_table_data(&table, ExportFormat::Tsv);
        assert!(tsv.starts_with("id\tsku\tupper_sku\tamount\tactive\tsummary\n"));

        let json = export_pg_table_data(&table, ExportFormat::Json);
        assert!(json.contains("\"upper_sku\": \"SKU-1\""));
        assert!(json.contains("\"summary\": \"10:SKU-1\""));

        let md = export_pg_table_data(&table, ExportFormat::Markdown);
        assert!(md.contains("| id | sku | upper_sku | amount | active | summary |"));

        // Table without identity columns omits OVERRIDING SYSTEM VALUE
        let mut no_identity_table = table.clone();
        no_identity_table.columns[0].is_identity = false;
        let sql_no_identity = export_pg_table_data(&no_identity_table, ExportFormat::SqlInsert);
        assert!(!sql_no_identity.contains("OVERRIDING SYSTEM VALUE"));
        assert!(!sql_no_identity.contains("upper_sku"));

        // Table where every column is generated emits one DEFAULT VALUES statement per row
        let mut all_generated = table.clone();
        for col in &mut all_generated.columns {
            col.is_generated = true;
        }
        assert_eq!(
            export_pg_table_data(&all_generated, ExportFormat::SqlInsert),
            [
                "INSERT INTO \"public\".\"order items\" DEFAULT VALUES;",
                "INSERT INTO \"public\".\"order items\" DEFAULT VALUES;",
            ]
            .join("\n")
        );

        // All-generated table with zero rows returns empty SQL cleanly
        all_generated.rows.clear();
        assert_eq!(export_pg_table_data(&all_generated, ExportFormat::SqlInsert), "");

        // Deserializing SqlInsertOptions without overridingSystemValue/identityColumns defaults safely
        let deserialized: SqlInsertOptions = serde_json::from_value(serde_json::json!({
            "schema": "public",
            "table": "items",
            "columnTypes": ["integer"]
        }))
        .unwrap();
        assert!(!deserialized.overriding_system_value);
        assert!(deserialized.identity_columns.is_empty());
    }

    #[test]
    fn format_sql_insert_cells_and_export_pg_table_cells_preserve_value_null_and_default() {
        assert_eq!(
            format_sql_insert_cells(
                &[],
                &[vec![SqlExportCell::Default]],
                &SqlInsertOptions::default()
            ),
            ""
        );
        assert_eq!(
            format_sql_insert_cells(&cols(&["id"]), &[], &SqlInsertOptions::default()),
            ""
        );

        let direct_sql = format_sql_insert_cells(
            &cols(&["id", "status", "note", "active"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Default,
                    SqlExportCell::Null,
                    SqlExportCell::Value("true".into()),
                ],
                vec![
                    SqlExportCell::Value("42".into()),
                    SqlExportCell::Value("DEFAULT".into()),
                    SqlExportCell::Value("O'Hara 한글".into()),
                    // Short row pads missing trailing cell as NULL
                ],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("orders".into()),
                column_types: cols(&["integer", "text", "text", "boolean"]),
                overriding_system_value: true,
                ..Default::default()
            },
        );
        assert_eq!(
            direct_sql,
            [
                "INSERT INTO \"public\".\"orders\" (\"id\", \"status\", \"note\", \"active\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, DEFAULT, NULL, TRUE);",
                "INSERT INTO \"public\".\"orders\" (\"id\", \"status\", \"note\", \"active\") OVERRIDING SYSTEM VALUE VALUES (42, 'DEFAULT', 'O''Hara 한글', NULL);",
            ]
            .join("\n")
        );

        let make_col = |name: &str,
                        type_name: &str,
                        nullable: bool,
                        has_default: bool,
                        is_generated: bool,
                        is_identity: bool| PgColumnMeta {
            name: name.into(),
            type_name: type_name.into(),
            type_oid: 25,
            nullable,
            has_default,
            is_primary_key: name == "id",
            is_foreign_key: false,
            is_generated,
            is_identity,
            editable: !is_generated && !is_identity,
        };

        let table = PgTableDataResponse {
            schema: "public".into(),
            name: "staged items".into(),
            kind: "table".into(),
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            read_only_reason: None,
            columns: vec![
                make_col("id", "integer", false, false, false, true),
                make_col("sku", "text", false, false, false, false),
                make_col("upper_sku", "text", true, false, true, false),
                make_col("status", "text", false, true, false, false),
                make_col("note", "text", true, false, false, false),
            ],
            foreign_keys: vec![],
            limit: 100,
            rows: vec![],
            truncated: false,
            truncation_reason: None,
        };

        let tri_rows = vec![
            vec![
                SqlExportCell::Value("10".into()),
                SqlExportCell::Value("sku-a".into()),
                SqlExportCell::Value("SKU-A".into()),
                SqlExportCell::Value("active".into()),
                SqlExportCell::Null,
            ],
            vec![
                SqlExportCell::Default,
                SqlExportCell::Value("sku-b".into()),
                SqlExportCell::Default,
                SqlExportCell::Default,
                SqlExportCell::Value("DEFAULT".into()),
            ],
        ];

        let sql = export_pg_table_cells(&table, &tri_rows, ExportFormat::SqlInsert);
        assert_eq!(
            sql,
            [
                "INSERT INTO \"public\".\"staged items\" (\"id\", \"sku\", \"status\", \"note\") OVERRIDING SYSTEM VALUE VALUES (10, 'sku-a', 'active', NULL);",
                format_identity_setval_sql("\"public\".\"staged items\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"staged items\" (\"id\", \"sku\", \"status\", \"note\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'sku-b', DEFAULT, 'DEFAULT');",
                format_identity_setval_sql("\"public\".\"staged items\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(!sql.contains("upper_sku"));

        // Non-SQL formats keep all columns and map Null/Default to empty/null
        let csv = export_pg_table_cells(&table, &tri_rows, ExportFormat::Csv);
        assert_eq!(
            csv,
            [
                "id,sku,upper_sku,status,note",
                "10,sku-a,SKU-A,active,",
                ",sku-b,,,DEFAULT",
            ]
            .join("\r\n")
        );

        let tsv = export_pg_table_cells(&table, &tri_rows, ExportFormat::Tsv);
        assert_eq!(
            tsv,
            [
                "id\tsku\tupper_sku\tstatus\tnote",
                "10\tsku-a\tSKU-A\tactive\t",
                "\tsku-b\t\t\tDEFAULT",
            ]
            .join("\n")
        );

        let json_val: serde_json::Value =
            serde_json::from_str(&export_pg_table_cells(&table, &tri_rows, ExportFormat::Json))
                .unwrap();
        assert_eq!(
            json_val,
            serde_json::json!([
                { "id": "10", "sku": "sku-a", "upper_sku": "SKU-A", "status": "active", "note": null },
                { "id": null, "sku": "sku-b", "upper_sku": null, "status": null, "note": "DEFAULT" },
            ])
        );

        let md = export_pg_table_cells(&table, &tri_rows, ExportFormat::Markdown);
        assert_eq!(
            md,
            [
                "| id | sku | upper_sku | status | note |",
                "| --- | --- | --- | --- | --- |",
                "| 10 | sku-a | SKU-A | active | NULL |",
                "| NULL | sku-b | NULL | NULL | DEFAULT |",
            ]
            .join("\n")
        );

        // All-generated table emits one DEFAULT VALUES statement per row
        let mut all_gen = table.clone();
        for col in &mut all_gen.columns {
            col.is_generated = true;
        }
        assert_eq!(
            export_pg_table_cells(&all_gen, &tri_rows, ExportFormat::SqlInsert),
            [
                "INSERT INTO \"public\".\"staged items\" DEFAULT VALUES;",
                "INSERT INTO \"public\".\"staged items\" DEFAULT VALUES;",
            ]
            .join("\n")
        );
        assert_eq!(
            export_pg_table_cells(&all_gen, &[], ExportFormat::SqlInsert),
            ""
        );
    }

    #[test]
    fn format_sql_insert_synchronizes_identity_sequences_across_explicit_mixed_and_default_rows() {
        let base_opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("items".into()),
            column_types: cols(&["integer", "text"]),
            overriding_system_value: true,
            identity_columns: cols(&["id"]),
        };
        let expected_setval = format_identity_setval_sql("\"public\".\"items\"", "id", &[]);
        let expected_setval = expected_setval.as_str();

        // 1. Explicit id=1 followed by DEFAULT row -> explicit insert, pre-DEFAULT setval, DEFAULT insert, trailing setval
        let explicit_then_default = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("a".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("b".into())],
            ],
            &base_opts,
        );
        assert_eq!(
            explicit_then_default,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (1, 'a');",
                expected_setval,
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'b');",
                expected_setval,
            ]
            .join("\n")
        );

        // 2. Mixed order: DEFAULT before explicit rows -> explicit rows emitted first in relative order,
        //    followed by per-DEFAULT setval before each DEFAULT row and a trailing setval
        let mixed_order = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Default, SqlExportCell::Value("def-1".into())],
                vec![SqlExportCell::Value("5".into()), SqlExportCell::Value("exp-5".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("def-2".into())],
                vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("exp-1".into())],
            ],
            &base_opts,
        );
        assert_eq!(
            mixed_order,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (5, 'exp-5');",
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (1, 'exp-1');",
                expected_setval,
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'def-1');",
                expected_setval,
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'def-2');",
                expected_setval,
            ]
            .join("\n")
        );

        // 3. Explicit-only rows -> trailing setval so subsequent auto-generated INSERTs do not collide
        let explicit_only_cells = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[vec![
                SqlExportCell::Value("1".into()),
                SqlExportCell::Value("only".into()),
            ]],
            &base_opts,
        );
        assert_eq!(
            explicit_only_cells,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (1, 'only');",
                expected_setval,
            ]
            .join("\n")
        );
        let explicit_only_plain = format_sql_insert(
            &cols(&["id", "sku"]),
            &[row(&[Some("1"), Some("only")])],
            &base_opts,
        );
        assert_eq!(explicit_only_plain, explicit_only_cells);

        // 4. All-DEFAULT rows -> no unnecessary setval emitted
        let all_default = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
            ],
            &base_opts,
        );
        assert_eq!(
            all_default,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'd1');",
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'd2');",
            ]
            .join("\n")
        );
        assert!(!all_default.contains("setval"));

        // 5. Non-identity table -> row order preserved and no setval emitted
        let non_identity = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Default, SqlExportCell::Value("first".into())],
                vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("second".into())],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("items".into()),
                column_types: cols(&["integer", "text"]),
                overriding_system_value: false,
                identity_columns: vec![],
            },
        );
        assert_eq!(
            non_identity,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") VALUES (DEFAULT, 'first');",
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") VALUES (1, 'second');",
            ]
            .join("\n")
        );
        assert!(!non_identity.contains("setval"));

        // 6. Special single and double quotes in schema, table, and identity column name
        let quoted_sql = format_sql_insert_cells(
            &cols(&["id'col\"1", "sku"]),
            &[
                vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("a".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("b".into())],
            ],
            &SqlInsertOptions {
                schema: Some("o'brien".into()),
                table: Some("a\"b'c".into()),
                column_types: cols(&["integer", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["id'col\"1"]),
            },
        );
        let quoted_setval =
            format_identity_setval_sql("\"o'brien\".\"a\"\"b'c\"", "id'col\"1", &[]);
        assert_eq!(
            quoted_sql,
            [
                "INSERT INTO \"o'brien\".\"a\"\"b'c\" (\"id'col\"\"1\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (1, 'a');",
                quoted_setval.as_str(),
                "INSERT INTO \"o'brien\".\"a\"\"b'c\" (\"id'col\"\"1\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'b');",
                quoted_setval.as_str(),
            ]
            .join("\n")
        );
        assert!(quoted_setval.contains("pg_get_serial_sequence('\"o''brien\".\"a\"\"b''c\"', 'id''col\"1')"));
        assert!(quoted_setval.contains("FROM \"o'brien\".\"a\"\"b'c\" AS __dbgate_tbl"));

        // 7. Table literally named "s" uses explicit non-colliding CTE/table aliases (__dbgate_seq / __dbgate_tbl)
        let table_s_sql = format_sql_insert_cells(
            &cols(&["id", "label"]),
            &[
                vec![SqlExportCell::Value("1".into()), SqlExportCell::Value("a".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("b".into())],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("s".into()),
                column_types: cols(&["integer", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["id"]),
            },
        );
        assert!(table_s_sql.contains("WITH __dbgate_seq AS (SELECT seqrelid, seqstart, seqincrement, seqmin, seqmax, seqcycle FROM pg_catalog.pg_sequence"));
        assert!(table_s_sql.contains("FROM \"public\".\"s\" AS __dbgate_tbl"));
        assert!(table_s_sql.contains("pg_get_serial_sequence('\"public\".\"s\"', 'id')"));
        assert!(table_s_sql.contains("__dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax"));
        assert!(!table_s_sql.contains(" s."));
    }

    #[test]
    fn format_sql_insert_cells_handles_zero_descending_and_multi_identity_columns() {
        let single_opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("items".into()),
            column_types: cols(&["integer", "text"]),
            overriding_system_value: true,
            identity_columns: cols(&["id"]),
        };

        // 1. Explicit id=0 + DEFAULT emits direction-aware lattice-filtered CTE setval before DEFAULT and at end
        let asc_zero = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Value("0".into()), SqlExportCell::Value("zero".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("next".into())],
            ],
            &single_opts,
        );
        assert_eq!(
            asc_zero,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (0, 'zero');",
                format_identity_setval_sql("\"public\".\"items\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'next');",
                format_identity_setval_sql("\"public\".\"items\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(asc_zero.contains("CROSS JOIN LATERAL"));
        assert!(asc_zero.contains("__dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax"));
        assert!(asc_zero.contains("MOD(__dbgate_tbl.\"id\"::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0"));
        assert!(asc_zero.contains("COALESCE((SELECT next_val FROM __dbgate_pick), (SELECT tail_val FROM __dbgate_tail), __dbgate_seq.seqstart), (SELECT next_val FROM __dbgate_pick) IS NULL) FROM __dbgate_seq;"));
        assert!(!asc_zero.contains("LEAST("));
        assert!(!asc_zero.contains("GREATEST("));

        // 2. Descending explicit -1, -2 + DEFAULT uses MIN tail branch and negative ordering
        let desc_rows = format_sql_insert_cells(
            &cols(&["id", "sku"]),
            &[
                vec![SqlExportCell::Value("-1".into()), SqlExportCell::Value("d1".into())],
                vec![SqlExportCell::Value("-2".into()), SqlExportCell::Value("d2".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("d3".into())],
            ],
            &single_opts,
        );
        assert_eq!(
            desc_rows,
            [
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (-1, 'd1');",
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (-2, 'd2');",
                format_identity_setval_sql("\"public\".\"items\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"items\" (\"id\", \"sku\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'd3');",
                format_identity_setval_sql("\"public\".\"items\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(desc_rows.contains("CASE WHEN __dbgate_seq.seqincrement > 0 THEN MAX(__dbgate_occ.x) ELSE MIN(__dbgate_occ.x) END AS tail_val"));
        assert!(desc_rows.contains("__dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqstart"));

        // 3. Multi-identity (a, b): (1, 1) + (DEFAULT, 2) -> sync a before row 2, trailing sync a and b
        let multi_opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("dual".into()),
            column_types: cols(&["integer", "integer", "text"]),
            overriding_system_value: true,
            identity_columns: cols(&["a", "b"]),
        };
        let multi_one_default = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("2".into()),
                    SqlExportCell::Value("r2".into()),
                ],
            ],
            &multi_opts,
        );
        assert_eq!(
            multi_one_default,
            [
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (1, 1, 'r1');",
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 2, 'r2');",
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
            ]
            .join("\n")
        );

        // 4. Cross-mixed multi-identity (a, b): (DEFAULT, 1) + (1, DEFAULT)
        //    -> pre-sync a with later explicit values &[1], insert (DEFAULT, 1), sync b, insert (1, DEFAULT), trailing sync a and b
        let cross_mixed = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
            ],
            &multi_opts,
        );
        assert_eq!(
            cross_mixed,
            [
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[1]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (1, DEFAULT, 'r2');",
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(cross_mixed.contains(
            "UNION ALL SELECT __dbgate_b.x FROM (VALUES (1::bigint)) AS __dbgate_b(x) WHERE ((__dbgate_seq.seqincrement > 0 AND ((__dbgate_b.x BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax"
        ));
        assert!(cross_mixed.contains(
            "MOD(__dbgate_b.x::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0"
        ));
        assert!(cross_mixed.contains(
            "__dbgate_seq.seqcycle AND __dbgate_b.x BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD(__dbgate_b.x::numeric - __dbgate_seq.seqmax::numeric, __dbgate_seq.seqincrement::numeric) = 0"
        ));

        // 5. Table-rename string replacement updates both FROM target and pg_get_serial_sequence target
        let renamed = cross_mixed.replace("\"public\".\"dual\"", "\"public\".\"dual_dst\"");
        assert!(!renamed.contains("\"public\".\"dual\""));
        assert!(renamed.contains("FROM \"public\".\"dual_dst\" AS __dbgate_tbl"));
        assert!(renamed.contains("pg_get_serial_sequence('\"public\".\"dual_dst\"', 'a')"));
        assert!(renamed.contains("pg_get_serial_sequence('\"public\".\"dual_dst\"', 'b')"));

        // 6. Multi-identity where column `a` has ONLY DEFAULTs while `b` has explicit values:
        //    no spurious setval is emitted for `a`; only `b` is synchronized.
        let one_col_default_only = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("5".into()),
                    SqlExportCell::Value("r3".into()),
                ],
            ],
            &multi_opts,
        );
        assert_eq!(
            one_col_default_only,
            [
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[5]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, DEFAULT, 'r2');",
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 5, 'r3');",
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
            ]
            .join("\n")
        );
        assert!(!one_col_default_only.contains("pg_get_serial_sequence('\"public\".\"dual\"', 'a')"));
    }

    #[test]
    fn parse_sql_integer_literal_parses_exact_integers_decimals_and_scientific_notation() {
        assert_eq!(parse_sql_integer_literal("1"), Some(1));
        assert_eq!(parse_sql_integer_literal("-2"), Some(-2));
        assert_eq!(parse_sql_integer_literal("+5"), Some(5));
        assert_eq!(parse_sql_integer_literal(" 42 "), Some(42));
        assert_eq!(parse_sql_integer_literal("0"), Some(0));
        assert_eq!(parse_sql_integer_literal("-0"), Some(0));
        assert_eq!(parse_sql_integer_literal("+0.00"), Some(0));
        assert_eq!(parse_sql_integer_literal("0e999999999999999999999"), Some(0));
        assert_eq!(parse_sql_integer_literal("1.0"), Some(1));
        assert_eq!(parse_sql_integer_literal("-2.00"), Some(-2));
        assert_eq!(parse_sql_integer_literal("1."), Some(1));
        assert_eq!(parse_sql_integer_literal("1e0"), Some(1));
        assert_eq!(parse_sql_integer_literal("1E+0"), Some(1));
        assert_eq!(parse_sql_integer_literal("1.5e2"), Some(150));
        assert_eq!(parse_sql_integer_literal("-1.5E2"), Some(-150));
        assert_eq!(parse_sql_integer_literal("100e-2"), Some(1));
        assert_eq!(parse_sql_integer_literal("100.00e-2"), Some(1));
        assert_eq!(parse_sql_integer_literal(".5e1"), Some(5));
        assert_eq!(parse_sql_integer_literal("9223372036854775807"), Some(i64::MAX));
        assert_eq!(parse_sql_integer_literal("-9223372036854775808"), Some(i64::MIN));
        assert_eq!(parse_sql_integer_literal("-9223372036854775808.0e0"), Some(i64::MIN));
        assert_eq!(parse_sql_integer_literal("1e18"), Some(1_000_000_000_000_000_000));

        // PostgreSQL 16 non-decimal radix literals (0x/0o/0b) and underscore digit separators
        assert_eq!(parse_sql_integer_literal("0x1"), Some(1));
        assert_eq!(parse_sql_integer_literal("+0X_1_a"), Some(26));
        assert_eq!(parse_sql_integer_literal("0x1_a_f"), Some(431));
        assert_eq!(parse_sql_integer_literal("-0x1"), Some(-1));
        assert_eq!(parse_sql_integer_literal("0x_1"), Some(1));
        assert_eq!(parse_sql_integer_literal("0x_4"), Some(4));
        assert_eq!(parse_sql_integer_literal("0x1e0"), Some(480));
        assert_eq!(parse_sql_integer_literal("0x0"), Some(0));
        assert_eq!(parse_sql_integer_literal("-0x0"), Some(0));
        assert_eq!(parse_sql_integer_literal("+0x_0"), Some(0));
        assert_eq!(
            parse_sql_integer_literal("0x00000000000000000000000001"),
            Some(1)
        );
        assert_eq!(
            parse_sql_integer_literal("0x7fff_ffff_ffff_ffff"),
            Some(i64::MAX)
        );
        assert_eq!(
            parse_sql_integer_literal("-0x8000_0000_0000_0000"),
            Some(i64::MIN)
        );
        assert_eq!(parse_sql_integer_literal("0o1"), Some(1));
        assert_eq!(parse_sql_integer_literal("0O7"), Some(7));
        assert_eq!(parse_sql_integer_literal("0o_1"), Some(1));
        assert_eq!(parse_sql_integer_literal("0o7_7"), Some(63));
        assert_eq!(parse_sql_integer_literal("-0o_7"), Some(-7));
        assert_eq!(
            parse_sql_integer_literal("0o777777777777777777777"),
            Some(i64::MAX)
        );
        assert_eq!(
            parse_sql_integer_literal("-0o1000000000000000000000"),
            Some(i64::MIN)
        );
        assert_eq!(parse_sql_integer_literal("0b1"), Some(1));
        assert_eq!(parse_sql_integer_literal("0B10"), Some(2));
        assert_eq!(parse_sql_integer_literal("0b_1"), Some(1));
        assert_eq!(parse_sql_integer_literal("0b1_010"), Some(10));
        assert_eq!(parse_sql_integer_literal("-0b11"), Some(-3));
        assert_eq!(
            parse_sql_integer_literal(
                "0b111111111111111111111111111111111111111111111111111111111111111"
            ),
            Some(i64::MAX)
        );
        assert_eq!(
            parse_sql_integer_literal(
                "-0b1000000000000000000000000000000000000000000000000000000000000000"
            ),
            Some(i64::MIN)
        );
        assert_eq!(parse_sql_integer_literal("1_000"), Some(1000));
        assert_eq!(parse_sql_integer_literal("-1_000"), Some(-1000));
        assert_eq!(parse_sql_integer_literal("+1_0"), Some(10));
        assert_eq!(parse_sql_integer_literal("-1_2_3"), Some(-123));
        assert_eq!(parse_sql_integer_literal("0_0"), Some(0));
        assert_eq!(parse_sql_integer_literal("0_1"), Some(1));
        assert_eq!(parse_sql_integer_literal("1_000.0"), Some(1000));
        assert_eq!(parse_sql_integer_literal("1_000.0_0"), Some(1000));
        assert_eq!(parse_sql_integer_literal("1_000."), Some(1000));
        assert_eq!(parse_sql_integer_literal("1_000e0"), Some(1000));
        assert_eq!(parse_sql_integer_literal("1_000e+1_0"), Some(10_000_000_000_000));
        assert_eq!(parse_sql_integer_literal("100_000e-2"), Some(1000));
        assert_eq!(parse_sql_integer_literal(".5_0e1"), Some(5));
        assert_eq!(parse_sql_integer_literal("1.5_0e2"), Some(150));
        assert_eq!(
            parse_sql_integer_literal("9_223_372_036_854_775_807"),
            Some(i64::MAX)
        );
        assert_eq!(
            parse_sql_integer_literal("-9_223_372_036_854_775_808"),
            Some(i64::MIN)
        );
        assert_eq!(parse_sql_integer_literal("\t0x1\n"), Some(1));
        assert_eq!(parse_sql_integer_literal("\x0b0o7\x0c"), Some(7));

        // Rejects non-integer fractions, malformed literals, misplaced underscores, and i64 overflow
        for bad in [
            "",
            "   ",
            "+",
            "-",
            ".",
            ".e0",
            "1.5",
            "-2.01",
            "100e-3",
            "1.5e0",
            "abc",
            "NaN",
            "Infinity",
            "1e",
            "1e+",
            "1e-",
            "1e1.5",
            "1.2.3",
            "1 0",
            "9223372036854775808",
            "-9223372036854775809",
            "1e19",
            "1e999999999999999999999",
            "1e-999999999999999999999",
            // Malformed radix literals and radix overflow
            "0x",
            "0X",
            "0x_",
            "0x1_",
            "0x__1",
            "0x1__2",
            "0x1g",
            "0x1.0",
            "00x1",
            "- 0x1",
            "+ 1",
            "0o",
            "0o_",
            "0o1_",
            "0o__1",
            "0o1__2",
            "0o8",
            "0b",
            "0b_",
            "0b1_",
            "0b__1",
            "0b1__0",
            "0b2",
            "0x8000_0000_0000_0000",
            "-0x8000_0000_0000_0001",
            "0x1_0000_0000_0000_0000",
            "0o1000000000000000000000",
            "0b1000000000000000000000000000000000000000000000000000000000000000",
            // Misplaced decimal / scientific underscores and non-ASCII whitespace
            "_",
            "_1",
            "+_1",
            "-_1",
            "1_",
            "0_",
            "_0",
            "1__0",
            "1_.0",
            "1._0",
            "1_.",
            "._5e1",
            "1e_2",
            "1_e2",
            "1e+_2",
            "1e-_2",
            ".5_e1",
            "1e2_",
            "1__0.0",
            "1.0__0",
            "1e1__0",
            "\u{00A0}1",
        ] {
            assert_eq!(
                parse_sql_integer_literal(bad),
                None,
                "expected None for {bad:?}"
            );
        }
    }

    #[test]
    fn format_sql_insert_cells_filters_out_of_range_bounded_sequences_and_parses_numeric_literals() {
        let single_opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("bounded".into()),
            column_types: cols(&["integer", "text"]),
            overriding_system_value: true,
            identity_columns: cols(&["id"]),
        };

        // 1. Bounded ascending (1..10): explicit 11 only, and explicit 3 + 11, emit in-range BETWEEN filter without clamping
        let asc_oob_only = format_sql_insert_cells(
            &cols(&["id", "label"]),
            &[
                vec![SqlExportCell::Value("11".into()), SqlExportCell::Value("oob".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
            ],
            &single_opts,
        );
        assert_eq!(
            asc_oob_only,
            [
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (11, 'oob');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'def');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        let asc_mixed = format_sql_insert_cells(
            &cols(&["id", "label"]),
            &[
                vec![SqlExportCell::Value("3".into()), SqlExportCell::Value("in".into())],
                vec![SqlExportCell::Value("11".into()), SqlExportCell::Value("oob".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
            ],
            &single_opts,
        );
        assert_eq!(
            asc_mixed,
            [
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (3, 'in');",
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (11, 'oob');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'def');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        // 2. Bounded descending (-10..-1): explicit -11 only, and explicit -2 + -11, emit in-range filter
        let desc_oob_only = format_sql_insert_cells(
            &cols(&["id", "label"]),
            &[
                vec![SqlExportCell::Value("-11".into()), SqlExportCell::Value("oob".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("def".into())],
            ],
            &single_opts,
        );
        assert_eq!(
            desc_oob_only,
            [
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (-11, 'oob');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"bounded\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'def');",
                format_identity_setval_sql("\"public\".\"bounded\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        // 3. Cross-mixed multi-identity with out-of-range + in-range later explicit values passes sorted, deduped VALUES
        let multi_opts = SqlInsertOptions {
            schema: Some("public".into()),
            table: Some("dual".into()),
            column_types: cols(&["integer", "integer", "text"]),
            overriding_system_value: true,
            identity_columns: cols(&["a", "b"]),
        };
        let cross_bounded_asc = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value("11".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
                vec![
                    SqlExportCell::Value("3".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r3".into()),
                ],
                vec![
                    SqlExportCell::Value("3.0".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r4".into()),
                ],
            ],
            &multi_opts,
        );
        assert!(cross_bounded_asc.contains(
            "UNION ALL SELECT __dbgate_b.x FROM (VALUES (3::bigint), (11::bigint)) AS __dbgate_b(x) WHERE ((__dbgate_seq.seqincrement > 0 AND ((__dbgate_b.x BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax"
        ));

        let cross_bounded_desc = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("-1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value("-2".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
                vec![
                    SqlExportCell::Value("-11".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r3".into()),
                ],
            ],
            &multi_opts,
        );
        assert!(cross_bounded_desc.contains(
            "UNION ALL SELECT __dbgate_b.x FROM (VALUES ((-11)::bigint), ((-2)::bigint)) AS __dbgate_b(x) WHERE ((__dbgate_seq.seqincrement > 0 AND ((__dbgate_b.x BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax"
        ));

        // 4. Exact integral numeric and PG 16 radix/underscore literals canonicalize consistently
        //    in INSERT VALUES and later_explicit_values
        for (literal, expected_val) in [
            ("1.0", 1i64),
            ("1.", 1i64),
            (".5e1", 5i64),
            ("+1.0", 1i64),
            ("1e0", 1i64),
            ("1.5e2", 150i64),
            ("100e-2", 1i64),
            ("0x1", 1i64),
            ("0x_1", 1i64),
            ("0o1", 1i64),
            ("0b1", 1i64),
            ("1_0", 10i64),
            ("-0x1", -1i64),
            ("0x_4", 4i64),
            ("1_000", 1000i64),
        ] {
            let sql = format_sql_insert_cells(
                &cols(&["a", "b", "label"]),
                &[
                    vec![
                        SqlExportCell::Default,
                        SqlExportCell::Value("1".into()),
                        SqlExportCell::Value("r1".into()),
                    ],
                    vec![
                        SqlExportCell::Value(literal.into()),
                        SqlExportCell::Default,
                        SqlExportCell::Value("r2".into()),
                    ],
                ],
                &multi_opts,
            );
            assert_eq!(
                sql,
                [
                    format_identity_setval_sql("\"public\".\"dual\"", "a", &[expected_val]).as_str(),
                    "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                    format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                    &format!(
                        "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES ({expected_val}, DEFAULT, 'r2');"
                    ),
                    format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                    format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                ]
                .join("\n"),
                "failed for numeric literal {literal}"
            );
        }

        // Malformed PG 16 radix/underscore literals are quoted and omitted from later_explicit_values
        for bad in ["0x1_", "1__0", "0o8", "0b2", "_1", "0x_"] {
            let sql = format_sql_insert_cells(
                &cols(&["a", "b", "label"]),
                &[
                    vec![
                        SqlExportCell::Default,
                        SqlExportCell::Value("1".into()),
                        SqlExportCell::Value("r1".into()),
                    ],
                    vec![
                        SqlExportCell::Value(bad.into()),
                        SqlExportCell::Default,
                        SqlExportCell::Value("r2".into()),
                    ],
                ],
                &multi_opts,
            );
            assert_eq!(
                sql,
                [
                    format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                    "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                    format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                    &format!(
                        "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES ('{bad}', DEFAULT, 'r2');"
                    ),
                    format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                    format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                ]
                .join("\n"),
                "failed for malformed literal {bad}"
            );
        }

        // 5. Integral numeric literal canonicalization applies to integer types (all PG integer aliases),
        //    identity columns even without column_types, and format_sql_insert, while keeping text columns quoted
        let typed_int_sql = format_sql_insert(
            &cols(&["c_int2", "c_int4", "c_int8", "c_serial", "c_text"]),
            &[row(&[
                Some("1."),
                Some(".5e1"),
                Some("+1.0"),
                Some("1e0"),
                Some("1."),
            ])],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("nums".into()),
                column_types: cols(&["smallint", "int4", "bigint", "serial", "text"]),
                overriding_system_value: false,
                identity_columns: vec![],
            },
        );
        assert_eq!(
            typed_int_sql,
            "INSERT INTO \"public\".\"nums\" (\"c_int2\", \"c_int4\", \"c_int8\", \"c_serial\", \"c_text\") VALUES (1, 5, 1, 1, '1.');"
        );

        let untyped_identity_sql = format_sql_insert_cells(
            &cols(&["id", "note"]),
            &[vec![
                SqlExportCell::Value(".5e1".into()),
                SqlExportCell::Value(".5e1".into()),
            ]],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("untyped_id".into()),
                column_types: vec![],
                overriding_system_value: true,
                identity_columns: cols(&["id"]),
            },
        );
        assert_eq!(
            untyped_identity_sql,
            [
                "INSERT INTO \"public\".\"untyped_id\" (\"id\", \"note\") OVERRIDING SYSTEM VALUE VALUES (5, '.5e1');",
                format_identity_setval_sql("\"public\".\"untyped_id\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        // 6. PG 16 radix and underscore literals in format_sql_insert and format_sql_insert_values
        //    canonicalize on integer/identity columns while staying quoted on text columns
        let pg16_typed_sql = format_sql_insert(
            &cols(&["c_hex", "c_oct", "c_bin", "c_dec", "c_bad", "c_text"]),
            &[row(&[
                Some("0x_1_a"),
                Some("0o7_7"),
                Some("0b1_010"),
                Some("1_000"),
                Some("0x1_"),
                Some("0x_1_a"),
            ])],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("pg16_nums".into()),
                column_types: cols(&["integer", "int4", "smallint", "bigint", "integer", "text"]),
                overriding_system_value: false,
                identity_columns: vec![],
            },
        );
        assert_eq!(
            pg16_typed_sql,
            "INSERT INTO \"public\".\"pg16_nums\" (\"c_hex\", \"c_oct\", \"c_bin\", \"c_dec\", \"c_bad\", \"c_text\") VALUES (26, 63, 10, 1000, '0x1_', '0x_1_a');"
        );

        let pg16_json_sql = format_sql_insert_values(
            &cols(&["id", "c_int", "c_bad", "c_text"]),
            &[vec![
                serde_json::json!("0x1"),
                serde_json::json!("1_000"),
                serde_json::json!("1__0"),
                serde_json::json!("0x1"),
            ]],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("pg16_json".into()),
                column_types: cols(&["", "integer", "bigint", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["id"]),
            },
        );
        assert_eq!(
            pg16_json_sql,
            [
                "INSERT INTO \"public\".\"pg16_json\" (\"id\", \"c_int\", \"c_bad\", \"c_text\") OVERRIDING SYSTEM VALUE VALUES (1, 1000, '1__0', '0x1');",
                format_identity_setval_sql("\"public\".\"pg16_json\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        // 7. Multi-row cross-mixed batch with mixed PG 16 radix/underscore literals reserves every
        //    later explicit value and emits canonical decimal values in INSERT statements
        let multi_radix_batch = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value("0x1".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("2".into()),
                    SqlExportCell::Value("r3".into()),
                ],
                vec![
                    SqlExportCell::Value("0o2".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r4".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("3".into()),
                    SqlExportCell::Value("r5".into()),
                ],
                vec![
                    SqlExportCell::Value("0b11".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r6".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("4".into()),
                    SqlExportCell::Value("r7".into()),
                ],
                vec![
                    SqlExportCell::Value("1_0".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r8".into()),
                ],
                vec![
                    SqlExportCell::Value("-0x1".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r9".into()),
                ],
                vec![
                    SqlExportCell::Value("0x_4".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r10".into()),
                ],
            ],
            &multi_opts,
        );
        assert!(multi_radix_batch.starts_with(
            &format_identity_setval_sql("\"public\".\"dual\"", "a", &[-1, 1, 2, 3, 4, 10])
        ));
        assert!(multi_radix_batch.contains("VALUES (1, DEFAULT, 'r2');"));
        assert!(multi_radix_batch.contains("VALUES (2, DEFAULT, 'r4');"));
        assert!(multi_radix_batch.contains("VALUES (3, DEFAULT, 'r6');"));
        assert!(multi_radix_batch.contains("VALUES (10, DEFAULT, 'r8');"));
        assert!(multi_radix_batch.contains("VALUES (-1, DEFAULT, 'r9');"));
        assert!(multi_radix_batch.contains("VALUES (4, DEFAULT, 'r10');"));
    }

    #[test]
    fn format_sql_quotes_non_integer_numeric_literals_on_integer_and_identity_columns() {
        // String values on integer and identity columns: fractional values like "1.2" must be quoted
        // so PostgreSQL rejects them with 22P02 instead of silently rounding to integer 1,
        // while exact integer-valued literals ("1.0", "1.", ".5e1", "+1.0") canonicalize to integers
        // and numeric/float8 columns keep unquoted "1.2".
        let typed_sql = format_sql_insert(
            &cols(&[
                "c_int",
                "c_big",
                "c_exact_dec",
                "c_trailing_dot",
                "c_sci",
                "c_signed",
                "c_numeric",
                "c_float8",
            ]),
            &[row(&[
                Some("1.2"),
                Some("-2.5"),
                Some("1.0"),
                Some("1."),
                Some(".5e1"),
                Some("+1.0"),
                Some("1.2"),
                Some("1.2"),
            ])],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("typed_nums".into()),
                column_types: cols(&[
                    "integer",
                    "bigint",
                    "int4",
                    "smallint",
                    "serial",
                    "int8",
                    "numeric(10,2)",
                    "float8",
                ]),
                overriding_system_value: false,
                identity_columns: vec![],
            },
        );
        assert_eq!(
            typed_sql,
            "INSERT INTO \"public\".\"typed_nums\" (\"c_int\", \"c_big\", \"c_exact_dec\", \"c_trailing_dot\", \"c_sci\", \"c_signed\", \"c_numeric\", \"c_float8\") VALUES ('1.2', '-2.5', 1, 1, 5, 1, 1.2, 1.2);"
        );

        // Untyped identity column also quotes "1.2" while canonicalizing exact integers
        let identity_cells_sql = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Value("1.2".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r2".into()),
                ],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("dual".into()),
                column_types: cols(&["integer", "integer", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["a", "b"]),
            },
        );
        assert_eq!(
            identity_cells_sql,
            [
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
                "INSERT INTO \"public\".\"dual\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES ('1.2', DEFAULT, 'r2');",
                format_identity_setval_sql("\"public\".\"dual\"", "a", &[]).as_str(),
                format_identity_setval_sql("\"public\".\"dual\"", "b", &[]).as_str(),
            ]
            .join("\n")
        );

        // JSON numeric values on integer/identity columns quote fractional numbers (e.g. 1.2 -> '1.2')
        // while keeping exact integer numbers unquoted and keeping numeric/float8 columns unquoted
        let json_sql = format_sql_insert_values(
            &cols(&["id", "c_int", "c_int_whole", "c_numeric", "c_float8"]),
            &[vec![
                serde_json::json!(1.2),
                serde_json::json!(3.4),
                serde_json::json!(1.0),
                serde_json::json!(1.2),
                serde_json::json!(1.2),
            ]],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("json_nums".into()),
                column_types: cols(&["", "integer", "bigint", "numeric", "float8"]),
                overriding_system_value: true,
                identity_columns: cols(&["id"]),
            },
        );
        assert_eq!(
            json_sql,
            [
                "INSERT INTO \"public\".\"json_nums\" (\"id\", \"c_int\", \"c_int_whole\", \"c_numeric\", \"c_float8\") OVERRIDING SYSTEM VALUE VALUES ('1.2', '3.4', 1, 1.2, 1.2);",
                format_identity_setval_sql("\"public\".\"json_nums\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );
    }

    #[test]
    fn format_identity_setval_sql_uses_exact_lattice_split_and_single_slot_selection() {
        let sql_single = format_identity_setval_sql("\"public\".\"stepped\"", "id", &[]);
        assert!(sql_single.contains("WITH __dbgate_seq AS (SELECT seqrelid, seqstart, seqincrement, seqmin, seqmax, seqcycle FROM pg_catalog.pg_sequence"));
        assert!(sql_single.contains("FROM \"public\".\"stepped\" AS __dbgate_tbl"));
        assert!(sql_single.contains("__dbgate_occ AS ("));
        assert!(sql_single.contains("__dbgate_tail AS ("));
        assert!(sql_single.contains("__dbgate_cands AS ("));
        assert!(sql_single.contains("__dbgate_pick AS ("));
        // Ascending exact pre-wrap and post-wrap CYCLE lattice split (without dropping boundary values)
        assert!(sql_single.contains(
            "__dbgate_seq.seqincrement > 0 AND ((__dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax AND MOD(__dbgate_tbl.\"id\"::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND __dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD(__dbgate_tbl.\"id\"::numeric - __dbgate_seq.seqmin::numeric, __dbgate_seq.seqincrement::numeric) = 0))"
        ));
        // Descending exact pre-wrap and post-wrap CYCLE lattice split (without dropping boundary values)
        assert!(sql_single.contains(
            "__dbgate_seq.seqincrement < 0 AND ((__dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqstart AND MOD(__dbgate_tbl.\"id\"::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND __dbgate_tbl.\"id\"::bigint BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD(__dbgate_tbl.\"id\"::numeric - __dbgate_seq.seqmax::numeric, __dbgate_seq.seqincrement::numeric) = 0))"
        ));
        // Terminal values are retained in __dbgate_occ (never dropped by val + inc <= seqmax filter)
        assert!(!sql_single.contains("__dbgate_tbl.\"id\"::numeric + __dbgate_seq.seqincrement::numeric <= __dbgate_seq.seqmax::numeric"));
        assert!(!sql_single.contains("__dbgate_tbl.\"id\"::numeric + __dbgate_seq.seqincrement::numeric >= __dbgate_seq.seqmin::numeric"));
        // Candidate priorities: prio 1 = tail + inc, prio 2 = seqstart (driven from __dbgate_seq),
        // prio 3 = cycle wrap / occ + inc
        assert!(sql_single.contains(
            "SELECT 1 AS prio, (__dbgate_tail.tail_val::numeric + __dbgate_seq.seqincrement::numeric) AS g FROM __dbgate_seq JOIN __dbgate_tail ON TRUE UNION ALL SELECT 2 AS prio, __dbgate_seq.seqstart::numeric AS g FROM __dbgate_seq UNION ALL SELECT 3 AS prio, (CASE WHEN __dbgate_seq.seqincrement > 0 THEN __dbgate_seq.seqmin ELSE __dbgate_seq.seqmax END)::numeric AS g FROM __dbgate_seq WHERE __dbgate_seq.seqcycle UNION ALL SELECT 3 AS prio, (__dbgate_occ.x::numeric + __dbgate_seq.seqincrement::numeric) AS g FROM __dbgate_seq CROSS JOIN __dbgate_occ"
        ));
        // Exact single-slot selection (no multi-slot window scan), driven from __dbgate_seq so empty __dbgate_occ
        // resets exhausted sequences to seqstart while exhausted tables fall back to tail_val with is_called = true
        assert!(sql_single.contains(
            "WHERE NOT EXISTS (SELECT 1 FROM __dbgate_occ AS __dbgate_eq WHERE __dbgate_eq.x::numeric = __dbgate_cands.g) ORDER BY __dbgate_cands.prio ASC, CASE WHEN __dbgate_seq.seqincrement > 0 THEN __dbgate_cands.g ELSE -__dbgate_cands.g END ASC LIMIT 1"
        ));
        assert!(sql_single.contains(
            "SELECT setval(pg_get_serial_sequence('\"public\".\"stepped\"', 'id'), COALESCE((SELECT next_val FROM __dbgate_pick), (SELECT tail_val FROM __dbgate_tail), __dbgate_seq.seqstart), (SELECT next_val FROM __dbgate_pick) IS NULL) FROM __dbgate_seq;"
        ));
        assert!(!sql_single.contains("DIV("));

        // Batch VALUES branch preserves the exact lattice split predicate
        let sql_batch = format_identity_setval_sql("\"public\".\"stepped\"", "id", &[3, 10]);
        assert!(sql_batch.contains("FROM (VALUES (3::bigint), (10::bigint)) AS __dbgate_b(x) WHERE "));
        assert!(sql_batch.contains(
            "__dbgate_seq.seqincrement > 0 AND ((__dbgate_b.x BETWEEN __dbgate_seq.seqstart AND __dbgate_seq.seqmax AND MOD(__dbgate_b.x::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND __dbgate_b.x BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD(__dbgate_b.x::numeric - __dbgate_seq.seqmin::numeric, __dbgate_seq.seqincrement::numeric) = 0))"
        ));
        assert!(sql_batch.contains(
            "__dbgate_seq.seqincrement < 0 AND ((__dbgate_b.x BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqstart AND MOD(__dbgate_b.x::numeric - __dbgate_seq.seqstart::numeric, __dbgate_seq.seqincrement::numeric) = 0) OR (__dbgate_seq.seqcycle AND __dbgate_b.x BETWEEN __dbgate_seq.seqmin AND __dbgate_seq.seqmax AND MOD(__dbgate_b.x::numeric - __dbgate_seq.seqmax::numeric, __dbgate_seq.seqincrement::numeric) = 0))"
        ));

        // format_sql_insert_cells emits setval before EVERY DEFAULT row AND a trailing setval
        let two_defaults_sql = format_sql_insert_cells(
            &cols(&["id", "label"]),
            &[
                vec![SqlExportCell::Value("7".into()), SqlExportCell::Value("e".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("d1".into())],
                vec![SqlExportCell::Default, SqlExportCell::Value("d2".into())],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("stepped".into()),
                column_types: cols(&["integer", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["id"]),
            },
        );
        assert_eq!(
            two_defaults_sql,
            [
                "INSERT INTO \"public\".\"stepped\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (7, 'e');",
                format_identity_setval_sql("\"public\".\"stepped\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"stepped\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'd1');",
                format_identity_setval_sql("\"public\".\"stepped\"", "id", &[]).as_str(),
                "INSERT INTO \"public\".\"stepped\" (\"id\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 'd2');",
                format_identity_setval_sql("\"public\".\"stepped\"", "id", &[]).as_str(),
            ]
            .join("\n")
        );

        // Multi-identity consecutive DEFAULT run before later explicit value emits setval before EACH DEFAULT
        // with the remaining later explicit values, plus trailing setval for both identity columns
        let multi_run_sql = format_sql_insert_cells(
            &cols(&["a", "b", "label"]),
            &[
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("1".into()),
                    SqlExportCell::Value("r1".into()),
                ],
                vec![
                    SqlExportCell::Default,
                    SqlExportCell::Value("2".into()),
                    SqlExportCell::Value("r2".into()),
                ],
                vec![
                    SqlExportCell::Value("7".into()),
                    SqlExportCell::Default,
                    SqlExportCell::Value("r3".into()),
                ],
            ],
            &SqlInsertOptions {
                schema: Some("public".into()),
                table: Some("dual_step".into()),
                column_types: cols(&["integer", "integer", "text"]),
                overriding_system_value: true,
                identity_columns: cols(&["a", "b"]),
            },
        );
        assert_eq!(
            multi_run_sql,
            [
                format_identity_setval_sql("\"public\".\"dual_step\"", "a", &[7]).as_str(),
                "INSERT INTO \"public\".\"dual_step\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 1, 'r1');",
                format_identity_setval_sql("\"public\".\"dual_step\"", "a", &[7]).as_str(),
                "INSERT INTO \"public\".\"dual_step\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (DEFAULT, 2, 'r2');",
                format_identity_setval_sql("\"public\".\"dual_step\"", "b", &[]).as_str(),
                "INSERT INTO \"public\".\"dual_step\" (\"a\", \"b\", \"label\") OVERRIDING SYSTEM VALUE VALUES (7, DEFAULT, 'r3');",
                format_identity_setval_sql("\"public\".\"dual_step\"", "a", &[]).as_str(),
                format_identity_setval_sql("\"public\".\"dual_step\"", "b", &[]).as_str(),
            ]
            .join("\n")
        );
    }
}
