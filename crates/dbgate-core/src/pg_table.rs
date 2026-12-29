use super::{classify_pg_error, Database};
use crate::error::{CommandError, TruncationReason, MAX_PREVIEW_BYTES};
use futures_util::future::{try_join, try_join3, try_join4};
use futures_util::stream::{FuturesOrdered, StreamExt};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use tokio_postgres::types::{ToSql, Type};

const DEFAULT_TABLE_DATA_LIMIT: usize = 100;
const MAX_TABLE_DATA_LIMIT: usize = 5000;
const ROLLBACK_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgDdlResponse {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub ddl: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgIdentityMode {
    PrimaryKey,
    Ctid,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PgRowIdentity {
    PrimaryKey { values: Vec<String> },
    Ctid { ctid: String },
    None,
}

impl PgRowIdentity {
    pub fn stable_row_id(&self, fallback_index: usize) -> String {
        match self {
            Self::PrimaryKey { values } => {
                let mut out = String::from("pk:");
                for (i, val) in values.iter().enumerate() {
                    if i > 0 {
                        out.push('|');
                    }
                    use std::fmt::Write as _;
                    let _ = write!(out, "{}:{val}", val.len());
                }
                out
            }
            Self::Ctid { ctid } => format!("ctid:{ctid}"),
            Self::None => format!("row:{fallback_index}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PgForeignKeyDirection {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgForeignKeyLink {
    pub constraint_name: String,
    pub direction: PgForeignKeyDirection,
    pub local_columns: Vec<String>,
    pub target_schema: String,
    pub target_table: String,
    pub target_columns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgFilterOperator {
    Contains,
    Equals,
    NotEquals,
    StartsWith,
    EndsWith,
    Gt,
    Gte,
    Lt,
    Lte,
    IsNull,
    IsNotNull,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgTableFilterInput {
    pub column: String,
    pub operator: PgFilterOperator,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgSortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgTableSortInput {
    pub column: String,
    pub direction: PgSortDirection,
}

#[derive(Debug, Clone, Default)]
pub struct PgTableDataQueryOptions {
    pub limit: Option<usize>,
    pub quick_filter: Option<String>,
    pub where_clause: Option<String>,
    pub filters: Vec<PgTableFilterInput>,
    pub sort: Vec<PgTableSortInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgColumnMeta {
    pub name: String,
    pub type_name: String,
    pub type_oid: u32,
    pub nullable: bool,
    pub has_default: bool,
    pub is_primary_key: bool,
    pub is_foreign_key: bool,
    pub is_generated: bool,
    pub is_identity: bool,
    pub editable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgDataRow {
    pub row_id: String,
    pub identity: PgRowIdentity,
    pub cells: Vec<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgTableDataResponse {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub editable: bool,
    pub identity_mode: PgIdentityMode,
    pub primary_key_columns: Vec<String>,
    #[serde(default)]
    pub serial_columns: Vec<String>,
    pub read_only_reason: Option<String>,
    pub columns: Vec<PgColumnMeta>,
    pub foreign_keys: Vec<PgForeignKeyLink>,
    pub limit: usize,
    pub rows: Vec<PgDataRow>,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PgCellValue {
    Value { value: String },
    Null,
    Default,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgInsertRowInput {
    #[serde(default)]
    pub values: HashMap<String, PgCellValue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgUpdateRowInput {
    pub identity: PgRowIdentity,
    #[serde(default)]
    pub expected_cells: HashMap<String, Option<String>>,
    #[serde(default)]
    pub changes: HashMap<String, PgCellValue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgDeleteRowInput {
    pub identity: PgRowIdentity,
    #[serde(default)]
    pub expected_cells: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PgTableChangesInput {
    pub schema: String,
    pub name: String,
    pub identity_mode: PgIdentityMode,
    #[serde(default)]
    pub primary_key_columns: Vec<String>,
    #[serde(default)]
    pub inserts: Vec<PgInsertRowInput>,
    #[serde(default)]
    pub updates: Vec<PgUpdateRowInput>,
    #[serde(default)]
    pub deletes: Vec<PgDeleteRowInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgApplyChangesResult {
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone)]
pub(super) struct RelationMeta {
    schema: String,
    name: String,
    kind: String,
    is_partitioned: bool,
    editable: bool,
    identity_mode: PgIdentityMode,
    primary_key_columns: Vec<String>,
    serial_columns: Vec<String>,
    read_only_reason: Option<String>,
    columns: Vec<PgColumnMeta>,
    foreign_keys: Vec<PgForeignKeyLink>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedStatement {
    sql: String,
    params: Vec<Option<String>>,
}

pub(crate) fn quote_pg_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn quote_pg_literal(val: &str) -> String {
    format!("'{}'", val.replace('\'', "''"))
}

fn qualified_ident(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_pg_ident(schema), quote_pg_ident(name))
}

fn relkind_to_kind(relkind: &str) -> &'static str {
    match relkind {
        "v" => "view",
        "m" => "materialized_view",
        "f" => "foreign_table",
        _ => "table",
    }
}

fn clamp_table_data_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_TABLE_DATA_LIMIT)
        .clamp(1, MAX_TABLE_DATA_LIMIT)
}

fn lacks_equality_operator(type_name: &str) -> bool {
    let base = type_name
        .trim()
        .trim_end_matches("[]")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "json" | "xml" | "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle"
    )
}

fn is_native_text_type(type_name: &str) -> bool {
    let trimmed = type_name.trim();
    if trimmed.ends_with("[]") || trimmed.to_ascii_lowercase().contains("array") {
        return false;
    }
    let base = trimmed
        .split('(')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "text" | "character varying" | "varchar" | "character" | "bpchar" | "citext" | "name"
    )
}

fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn text_match_expr(col: &PgColumnMeta) -> String {
    let col_ref = format!("_dbgate_t.{}", quote_pg_ident(&col.name));
    if is_native_text_type(&col.type_name) {
        col_ref
    } else {
        format!("{col_ref}::text")
    }
}

/// Normalizes and validates a user-supplied SQL `WHERE` expression for table data filtering.
///
/// - Trims whitespace and strips an optional leading `WHERE` keyword (when followed by whitespace
///   or `(`).
/// - Strips a single trailing `;` (optionally followed only by whitespace/comments), while
///   rejecting multi-statement semicolons outside quotes and comments.
/// - Rejects unquoted positional parameters (`$1`, `$2`, ...) so user expressions cannot collide
///   with internal bind parameters used by `quick_filter` / structured filters.
fn is_bounded_char_type(type_name: &str) -> bool {
    let trimmed = type_name.trim();
    if trimmed.ends_with("[]") {
        return false;
    }
    let Some((base, rest)) = trimmed.split_once('(') else {
        return false;
    };
    let Some(len_str) = rest.strip_suffix(')') else {
        return false;
    };
    if len_str.trim().parse::<usize>().is_err() {
        return false;
    }
    matches!(
        base.trim().to_ascii_lowercase().as_str(),
        "character varying" | "varchar" | "character" | "char" | "bpchar"
    )
}

fn format_typed_value_expr(idx: usize, type_name: &str) -> String {
    if is_bounded_char_type(type_name) {
        // Explicit `CAST($1::text AS varchar(N))` silently truncates in PostgreSQL;
        // passing `$1::text` applies assignment-cast rules and raises SQLSTATE 22001 on overflow.
        format!("${idx}::text")
    } else {
        format!("CAST(${idx}::text AS {type_name})")
    }
}

pub fn normalize_custom_where_clause(raw: &str) -> Result<Option<String>, CommandError> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }

    if s.as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"where"))
    {
        let rest = &s[5..];
        let is_keyword_boundary = rest
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_whitespace() || c == '(' || c == ';');
        if is_keyword_boundary {
            s = rest.trim_start();
            if s.is_empty() {
                return Ok(None);
            }
        }
    }

    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut first_semicolon: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        // Line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Single-quoted string (supports '' and E'...' backslash escapes)
        if b == b'\'' {
            let is_escape_str = i > 0
                && matches!(bytes[i - 1], b'e' | b'E')
                && (i == 1
                    || !(bytes[i - 2].is_ascii_alphanumeric()
                        || bytes[i - 2] == b'_'
                        || bytes[i - 2] == b'$'));
            i += 1;
            while i < len {
                if is_escape_str && bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Double-quoted identifier (supports "")
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Dollar-quoted string ($tag$...$tag$) or positional parameter ($1)
        if b == b'$' {
            let prev_is_ident =
                i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if !prev_is_ident {
                if i + 1 < len && bytes[i + 1].is_ascii_digit() {
                    return Err(CommandError::validation(
                        "WHERE 조건에는 위치 매개변수($1 등) 대신 리터럴 값을 직접 입력하세요.",
                        false,
                    ));
                }
                if let Some(tag_end) = parse_dollar_quote_tag(bytes, i) {
                    let tag = &s[i..tag_end];
                    i = tag_end;
                    if let Some(rel_end) = s[i..].find(tag) {
                        i += rel_end + tag.len();
                    } else {
                        // Unclosed dollar quote — let PostgreSQL report exact syntax error.
                        i = len;
                    }
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if b == b';' {
            if first_semicolon.is_none() {
                first_semicolon = Some(i);
                i += 1;
                continue;
            }
            return Err(CommandError::validation(
                "WHERE 조건에는 하나의 조건식만 입력할 수 있습니다 (세미콜론 이후 추가 구문 불가).",
                false,
            ));
        }
        if first_semicolon.is_some() && !b.is_ascii_whitespace() {
            return Err(CommandError::validation(
                "WHERE 조건에는 하나의 조건식만 입력할 수 있습니다 (세미콜론 이후 추가 구문 불가).",
                false,
            ));
        }
        i += 1;
    }

    let cleaned = match first_semicolon {
        Some(pos) => s[..pos].trim(),
        None => s.trim(),
    };
    if cleaned.is_empty() {
        Ok(None)
    } else {
        Ok(Some(cleaned.to_owned()))
    }
}

fn parse_dollar_quote_tag(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if start + 1 >= len || bytes[start] != b'$' {
        return None;
    }
    if bytes[start + 1] == b'$' {
        return Some(start + 2);
    }
    if !(bytes[start + 1].is_ascii_alphabetic() || bytes[start + 1] == b'_') {
        return None;
    }
    let mut j = start + 2;
    while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    if j < len && bytes[j] == b'$' {
        Some(j + 1)
    } else {
        None
    }
}

fn build_table_data_where_clause(
    columns: &[PgColumnMeta],
    quick_filter: Option<&str>,
    custom_where: Option<&str>,
    filters: &[PgTableFilterInput],
) -> Result<(String, Vec<String>), CommandError> {
    let col_map: HashMap<&str, &PgColumnMeta> = columns
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();

    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();

    if let Some(quick) = quick_filter.map(str::trim).filter(|q| !q.is_empty())
        && !columns.is_empty()
    {
        params.push(format!("%{}%", escape_like_pattern(quick)));
        let idx = params.len();
        let or_parts: Vec<String> = columns
            .iter()
            .map(|c| format!("{} ILIKE ${idx} ESCAPE '\\'", text_match_expr(c)))
            .collect();
        clauses.push(format!("({})", or_parts.join(" OR ")));
    }

    if let Some(raw_where) = custom_where
        && let Some(cleaned) = normalize_custom_where_clause(raw_where)?
    {
        clauses.push(format!("({cleaned}\n)"));
    }

    for filter in filters {
        let col = col_map.get(filter.column.as_str()).copied().ok_or_else(|| {
            CommandError::validation(
                format!("테이블에 존재하지 않는 필터 열 '{}'입니다.", filter.column),
                false,
            )
        })?;
        let col_ref = format!("_dbgate_t.{}", quote_pg_ident(&col.name));

        match filter.operator {
            PgFilterOperator::IsNull => {
                clauses.push(format!("{col_ref} IS NULL"));
            }
            PgFilterOperator::IsNotNull => {
                clauses.push(format!("{col_ref} IS NOT NULL"));
            }
            op => {
                let val = filter.value.as_ref().ok_or_else(|| {
                    CommandError::validation(
                        format!("필터 열 '{}'에 비교 값이 필요합니다.", filter.column),
                        false,
                    )
                })?;
                let pred = match op {
                    PgFilterOperator::Contains => {
                        params.push(format!("%{}%", escape_like_pattern(val)));
                        let idx = params.len();
                        format!("{} ILIKE ${idx} ESCAPE '\\'", text_match_expr(col))
                    }
                    PgFilterOperator::StartsWith => {
                        params.push(format!("{}%", escape_like_pattern(val)));
                        let idx = params.len();
                        format!("{} ILIKE ${idx} ESCAPE '\\'", text_match_expr(col))
                    }
                    PgFilterOperator::EndsWith => {
                        params.push(format!("%{}", escape_like_pattern(val)));
                        let idx = params.len();
                        format!("{} ILIKE ${idx} ESCAPE '\\'", text_match_expr(col))
                    }
                    PgFilterOperator::Equals => {
                        params.push(val.clone());
                        let idx = params.len();
                        if lacks_equality_operator(&col.type_name) {
                            format!("{col_ref}::text = ${idx}::text")
                        } else {
                            format!("{col_ref} = CAST(${idx}::text AS {})", col.type_name)
                        }
                    }
                    PgFilterOperator::NotEquals => {
                        params.push(val.clone());
                        let idx = params.len();
                        if lacks_equality_operator(&col.type_name) {
                            format!("{col_ref}::text <> ${idx}::text")
                        } else {
                            format!("{col_ref} <> CAST(${idx}::text AS {})", col.type_name)
                        }
                    }
                    PgFilterOperator::Gt => {
                        params.push(val.clone());
                        let idx = params.len();
                        format!("{col_ref} > CAST(${idx}::text AS {})", col.type_name)
                    }
                    PgFilterOperator::Gte => {
                        params.push(val.clone());
                        let idx = params.len();
                        format!("{col_ref} >= CAST(${idx}::text AS {})", col.type_name)
                    }
                    PgFilterOperator::Lt => {
                        params.push(val.clone());
                        let idx = params.len();
                        format!("{col_ref} < CAST(${idx}::text AS {})", col.type_name)
                    }
                    PgFilterOperator::Lte => {
                        params.push(val.clone());
                        let idx = params.len();
                        format!("{col_ref} <= CAST(${idx}::text AS {})", col.type_name)
                    }
                    PgFilterOperator::IsNull | PgFilterOperator::IsNotNull => unreachable!(),
                };
                clauses.push(pred);
            }
        }
    }

    if clauses.is_empty() {
        Ok((String::new(), params))
    } else {
        Ok((format!(" WHERE {}", clauses.join(" AND ")), params))
    }
}

fn build_table_data_order_clause(
    meta: &RelationMeta,
    sort: &[PgTableSortInput],
    has_where: bool,
) -> Result<String, CommandError> {
    if sort.is_empty() {
        if meta.identity_mode == PgIdentityMode::PrimaryKey
            && meta.kind == "table"
            && !meta.is_partitioned
            && meta.primary_key_columns.len() == 1
            && !has_where
        {
            return Ok(format!(
                " ORDER BY _dbgate_t.{}",
                quote_pg_ident(&meta.primary_key_columns[0])
            ));
        }
        return Ok(String::new());
    }

    let col_map: HashMap<&str, &PgColumnMeta> = meta
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();

    let mut order_parts: Vec<String> = Vec::new();
    let mut sorted_cols: HashSet<&str> = HashSet::new();

    for spec in sort {
        let col = col_map.get(spec.column.as_str()).copied().ok_or_else(|| {
            CommandError::validation(
                format!("테이블에 존재하지 않는 정렬 열 '{}'입니다.", spec.column),
                false,
            )
        })?;
        if !sorted_cols.insert(col.name.as_str()) {
            continue;
        }
        let dir = match spec.direction {
            PgSortDirection::Asc => "ASC",
            PgSortDirection::Desc => "DESC",
        };
        let expr = if lacks_equality_operator(&col.type_name) {
            format!("_dbgate_t.{}::text", quote_pg_ident(&col.name))
        } else {
            format!("_dbgate_t.{}", quote_pg_ident(&col.name))
        };
        order_parts.push(format!("{expr} {dir} NULLS LAST"));
    }

    match meta.identity_mode {
        PgIdentityMode::PrimaryKey => {
            for pk in &meta.primary_key_columns {
                if !sorted_cols.contains(pk.as_str()) {
                    order_parts.push(format!("_dbgate_t.{}", quote_pg_ident(pk)));
                }
            }
        }
        PgIdentityMode::Ctid => {
            order_parts.push("_dbgate_t.ctid".to_owned());
        }
        PgIdentityMode::None => {}
    }

    Ok(format!(" ORDER BY {}", order_parts.join(", ")))
}

fn build_col_map(meta: &RelationMeta) -> HashMap<&str, &PgColumnMeta> {
    meta.columns
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect()
}

#[cfg(test)]
fn build_delete_statement(
    meta: &RelationMeta,
    del: &PgDeleteRowInput,
) -> Result<PreparedStatement, CommandError> {
    let col_map = build_col_map(meta);
    build_delete_statement_with_map(meta, &col_map, del)
}

fn build_delete_statement_with_map(
    meta: &RelationMeta,
    col_map: &HashMap<&str, &PgColumnMeta>,
    del: &PgDeleteRowInput,
) -> Result<PreparedStatement, CommandError> {
    let mut params: Vec<Option<String>> = Vec::new();
    let where_clause = build_where_clause(
        meta,
        col_map,
        &del.identity,
        &del.expected_cells,
        &mut params,
    )?;

    let sql = format!(
        "DELETE FROM {} WHERE {}",
        qualified_ident(&meta.schema, &meta.name),
        where_clause
    );
    Ok(PreparedStatement { sql, params })
}

#[cfg(test)]
fn build_update_statement(
    meta: &RelationMeta,
    upd: &PgUpdateRowInput,
) -> Result<PreparedStatement, CommandError> {
    let col_map = build_col_map(meta);
    build_update_statement_with_map(meta, &col_map, upd)
}

fn build_update_statement_with_map(
    meta: &RelationMeta,
    col_map: &HashMap<&str, &PgColumnMeta>,
    upd: &PgUpdateRowInput,
) -> Result<PreparedStatement, CommandError> {
    if upd.changes.is_empty() {
        return Err(CommandError::validation(
            "수정할 열이 비어 있는 행 변경 요청입니다.",
            false,
        ));
    }

    let sorted_changes: BTreeMap<&str, &PgCellValue> = upd
        .changes
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();

    let mut params: Vec<Option<String>> = Vec::new();
    let mut set_parts: Vec<String> = Vec::with_capacity(sorted_changes.len());

    for (col_name, cell_val) in sorted_changes {
        let col = col_map.get(col_name).copied().ok_or_else(|| {
            CommandError::validation(
                format!("테이블에 존재하지 않는 열 '{col_name}'입니다."),
                false,
            )
        })?;
        if !col.editable {
            return Err(CommandError::validation(
                format!("열 '{col_name}'은(는) 생성 열 또는 읽기 전용 열이므로 수정할 수 없습니다."),
                false,
            ));
        }

        let rhs = match cell_val {
            PgCellValue::Null => "NULL".to_owned(),
            PgCellValue::Default => "DEFAULT".to_owned(),
            PgCellValue::Value { value } => {
                params.push(Some(value.clone()));
                let idx = params.len();
                format_typed_value_expr(idx, &col.type_name)
            }
        };
        set_parts.push(format!("{} = {rhs}", quote_pg_ident(&col.name)));
    }

    let where_clause = build_where_clause(
        meta,
        col_map,
        &upd.identity,
        &upd.expected_cells,
        &mut params,
    )?;

    let sql = format!(
        "UPDATE {} SET {} WHERE {}",
        qualified_ident(&meta.schema, &meta.name),
        set_parts.join(", "),
        where_clause
    );
    Ok(PreparedStatement { sql, params })
}

#[cfg(test)]
fn build_insert_statement(
    meta: &RelationMeta,
    ins: &PgInsertRowInput,
) -> Result<PreparedStatement, CommandError> {
    let col_map = build_col_map(meta);
    build_insert_statement_with_map(meta, &col_map, ins)
}

fn build_insert_statement_with_map(
    meta: &RelationMeta,
    col_map: &HashMap<&str, &PgColumnMeta>,
    ins: &PgInsertRowInput,
) -> Result<PreparedStatement, CommandError> {
    let sorted_values: BTreeMap<&str, &PgCellValue> = ins
        .values
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();

    if sorted_values.is_empty() {
        return Ok(PreparedStatement {
            sql: format!(
                "INSERT INTO {} DEFAULT VALUES",
                qualified_ident(&meta.schema, &meta.name)
            ),
            params: Vec::new(),
        });
    }

    let mut params: Vec<Option<String>> = Vec::new();
    let mut col_idents: Vec<String> = Vec::with_capacity(sorted_values.len());
    let mut val_exprs: Vec<String> = Vec::with_capacity(sorted_values.len());

    for (col_name, cell_val) in sorted_values {
        let col = col_map.get(col_name).copied().ok_or_else(|| {
            CommandError::validation(
                format!("테이블에 존재하지 않는 열 '{col_name}'입니다."),
                false,
            )
        })?;
        if !col.editable {
            if matches!(cell_val, PgCellValue::Default) {
                continue;
            }
            return Err(CommandError::validation(
                format!("열 '{col_name}'은(는) 생성 열 또는 ALWAYS IDENTITY 열이므로 값을 직접 입력할 수 없습니다."),
                false,
            ));
        }

        col_idents.push(quote_pg_ident(&col.name));
        let expr = match cell_val {
            PgCellValue::Null => "NULL".to_owned(),
            PgCellValue::Default => "DEFAULT".to_owned(),
            PgCellValue::Value { value } => {
                params.push(Some(value.clone()));
                let idx = params.len();
                format_typed_value_expr(idx, &col.type_name)
            }
        };
        val_exprs.push(expr);
    }

    if col_idents.is_empty() {
        return Ok(PreparedStatement {
            sql: format!(
                "INSERT INTO {} DEFAULT VALUES",
                qualified_ident(&meta.schema, &meta.name)
            ),
            params: Vec::new(),
        });
    }

    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        qualified_ident(&meta.schema, &meta.name),
        col_idents.join(", "),
        val_exprs.join(", ")
    );
    Ok(PreparedStatement { sql, params })
}

fn build_where_clause(
    meta: &RelationMeta,
    col_map: &HashMap<&str, &PgColumnMeta>,
    identity: &PgRowIdentity,
    expected_cells: &HashMap<String, Option<String>>,
    params: &mut Vec<Option<String>>,
) -> Result<String, CommandError> {
    let sorted_expected: BTreeMap<&str, &Option<String>> = expected_cells
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    for col_name in sorted_expected.keys() {
        if !col_map.contains_key(col_name) {
            return Err(CommandError::validation(
                format!("테이블에 존재하지 않는 검증 열 '{col_name}'입니다."),
                false,
            ));
        }
    }

    match (meta.identity_mode, identity) {
        (PgIdentityMode::PrimaryKey, PgRowIdentity::PrimaryKey { values }) => {
            if values.len() != meta.primary_key_columns.len() || values.is_empty() {
                return Err(CommandError::validation(
                    "기본 키 값이 테이블의 기본 키 정의와 일치하지 않습니다. 데이터를 새로고침하세요.",
                    false,
                ));
            }
            let mut predicates = Vec::with_capacity(values.len() + sorted_expected.len());
            for (pk_col_name, pk_val) in meta.primary_key_columns.iter().zip(values.iter()) {
                let col = col_map.get(pk_col_name.as_str()).copied().ok_or_else(|| {
                    CommandError::validation(
                        format!("기본 키 열 '{pk_col_name}' 메타데이터를 찾을 수 없습니다."),
                        false,
                    )
                })?;
                params.push(Some(pk_val.clone()));
                let idx = params.len();
                predicates.push(format!(
                    "{} = CAST(${idx}::text AS {})",
                    quote_pg_ident(&col.name),
                    col.type_name
                ));
            }
            for (col_name, expected_val) in sorted_expected {
                if meta.primary_key_columns.iter().any(|pk| pk == col_name) {
                    continue;
                }
                let col = col_map[col_name];
                params.push(expected_val.clone());
                let idx = params.len();
                predicates.push(format!(
                    "{}::text IS NOT DISTINCT FROM ${idx}::text",
                    quote_pg_ident(&col.name)
                ));
            }
            Ok(predicates.join(" AND "))
        }
        (PgIdentityMode::Ctid, PgRowIdentity::Ctid { ctid }) => {
            let trimmed_ctid = ctid.trim();
            if trimmed_ctid.is_empty() {
                return Err(CommandError::validation(
                    "행 식별자(ctid)가 비어 있습니다. 데이터를 새로고침하세요.",
                    false,
                ));
            }
            if sorted_expected.is_empty() {
                return Err(CommandError::validation(
                    "기본 키가 없는 테이블을 안전하게 수정/삭제하려면 원본 셀 값(expectedCells)이 필요합니다.",
                    false,
                ));
            }
            let mut predicates = Vec::with_capacity(1 + sorted_expected.len());
            params.push(Some(trimmed_ctid.to_owned()));
            let ctid_idx = params.len();
            predicates.push(format!("ctid = CAST(${ctid_idx}::text AS tid)"));

            for (col_name, expected_val) in sorted_expected {
                let col = col_map[col_name];
                params.push(expected_val.clone());
                let idx = params.len();
                predicates.push(format!(
                    "{}::text IS NOT DISTINCT FROM ${idx}::text",
                    quote_pg_ident(&col.name)
                ));
            }
            Ok(predicates.join(" AND "))
        }
        _ => Err(CommandError::validation(
            "행 식별 방식이 테이블 메타데이터와 일치하지 않습니다. 데이터를 새로고침한 뒤 다시 시도하세요.",
            false,
        )),
    }
}

fn format_identity_sequence_options(
    col_type: &str,
    seq_start: Option<i64>,
    seq_inc: Option<i64>,
    seq_min: Option<i64>,
    seq_max: Option<i64>,
    seq_cache: Option<i64>,
    seq_cycle: Option<bool>,
) -> Option<String> {
    let inc = seq_inc?;
    let start = seq_start?;
    let min = seq_min?;
    let max = seq_max?;
    let cache = seq_cache.unwrap_or(1);
    let cycle = seq_cycle.unwrap_or(false);

    let (type_min, type_max) = match col_type.trim().to_ascii_lowercase().as_str() {
        "smallint" | "int2" => (i16::MIN as i64, i16::MAX as i64),
        "integer" | "int4" | "int" => (i32::MIN as i64, i32::MAX as i64),
        _ => (i64::MIN, i64::MAX),
    };
    let (default_min, default_max, default_start) = if inc > 0 {
        (1i64, type_max, 1i64)
    } else {
        (type_min, -1i64, -1i64)
    };

    let mut parts = Vec::new();
    if inc != 1 {
        parts.push(format!("INCREMENT BY {inc}"));
    }
    if min != default_min {
        parts.push(format!("MINVALUE {min}"));
    }
    if max != default_max {
        parts.push(format!("MAXVALUE {max}"));
    }
    if start != default_start {
        parts.push(format!("START WITH {start}"));
    }
    if cache != 1 {
        parts.push(format!("CACHE {cache}"));
    }
    if cycle {
        parts.push("CYCLE".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn format_foreign_options(options: Option<&[String]>) -> Option<String> {
    let opts = options?;
    if opts.is_empty() {
        return None;
    }
    let formatted: Vec<String> = opts
        .iter()
        .filter_map(|item| {
            let (k, v) = item.split_once('=')?;
            Some(format!("{} {}", quote_pg_ident(k), quote_pg_literal(v)))
        })
        .collect();
    if formatted.is_empty() {
        None
    } else {
        Some(format!("OPTIONS ({})", formatted.join(", ")))
    }
}

fn resolve_relation_editability(
    relkind: &str,
    has_columns: bool,
    has_primary_key: bool,
    has_children: bool,
) -> (bool, PgIdentityMode, Option<String>) {
    if !has_columns {
        return (
            false,
            PgIdentityMode::None,
            Some("표시할 열이 없는 개체입니다.".into()),
        );
    }
    match relkind {
        "r" if has_children => (
            false,
            PgIdentityMode::None,
            Some(
                "상속 부모 테이블은 인라인 편집을 지원하지 않습니다. 자식 테이블에서 편집하거나 SQL 탭을 사용하세요.".into(),
            ),
        ),
        "r" if has_primary_key => (true, PgIdentityMode::PrimaryKey, None),
        "r" => (true, PgIdentityMode::Ctid, None),
        "p" if has_primary_key => (true, PgIdentityMode::PrimaryKey, None),
        "p" => (
            false,
            PgIdentityMode::None,
            Some(
                "기본 키가 없는 파티션 테이블은 인라인 편집을 지원하지 않습니다.".into(),
            ),
        ),
        "v" => (
            false,
            PgIdentityMode::None,
            Some("뷰(view)는 읽기 전용으로 표시됩니다. SQL 탭에서 수정하세요.".into()),
        ),
        "m" => (
            false,
            PgIdentityMode::None,
            Some("구체화된 뷰(materialized view)는 읽기 전용입니다.".into()),
        ),
        "f" => (
            false,
            PgIdentityMode::None,
            Some("외부 테이블(foreign table)은 읽기 전용으로 표시됩니다.".into()),
        ),
        _ => (
            false,
            PgIdentityMode::None,
            Some("이 개체는 읽기 전용으로 표시됩니다.".into()),
        ),
    }
}

impl Database {
    async fn introspect_relation_meta(
        &self,
        schema: &str,
        name: &str,
        include_fks: bool,
    ) -> Result<RelationMeta, CommandError> {
        if schema.trim().is_empty() || name.trim().is_empty() {
            return Err(CommandError::validation(
                "스키마와 테이블/뷰 이름이 필요합니다.",
                false,
            ));
        }

        let rel_row = self
            .bounded(self.client.query_typed_opt(
                "SELECT c.oid,
                        c.relkind::text,
                        EXISTS (
                            SELECT 1
                            FROM pg_catalog.pg_inherits
                            WHERE inhparent = c.oid
                        )
                 FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = $1
                   AND c.relname = $2
                   AND c.relkind IN ('r', 'p', 'v', 'm', 'f')",
                &[(&schema, Type::TEXT), (&name, Type::TEXT)],
            ))
            .await?;

        let Some(rel_row) = rel_row else {
            return Err(CommandError::validation(
                format!("개체 '{schema}.{name}'을(를) 찾을 수 없습니다."),
                false,
            ));
        };

        let rel_oid: u32 = rel_row.get(0);
        let relkind: String = rel_row.get(1);
        let has_children: bool = rel_row.get(2);
        let kind = relkind_to_kind(&relkind).to_owned();
        let is_partitioned = relkind == "p";

        const COL_META_SQL: &str = "SELECT a.attname::text,
                        pg_catalog.format_type(a.atttypid, a.atttypmod)::text,
                        a.atttypid,
                        NOT a.attnotnull,
                        a.atthasdef,
                        a.attgenerated::text,
                        a.attidentity::text,
                        EXISTS (
                            SELECT 1
                            FROM pg_catalog.pg_depend d
                            JOIN pg_catalog.pg_class s ON s.oid = d.objid
                            WHERE d.refobjid = a.attrelid
                              AND d.refobjsubid = a.attnum
                              AND d.deptype = 'a'
                              AND s.relkind = 'S'
                        )
                 FROM pg_catalog.pg_attribute a
                 WHERE a.attrelid = $1
                   AND a.attnum > 0
                   AND NOT a.attisdropped
                 ORDER BY a.attnum";

        const PK_SQL: &str = "SELECT a.attname::text
                         FROM pg_catalog.pg_constraint con
                         JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) ON true
                         JOIN pg_catalog.pg_attribute a
                           ON a.attrelid = con.conrelid AND a.attnum = k.attnum
                         WHERE con.conrelid = $1
                           AND con.contype = 'p'
                         ORDER BY k.ord";

        let (pk_rows, outgoing_fk_rows, incoming_fk_rows, col_rows) =
            if matches!(relkind.as_str(), "r" | "p") && include_fks {
                self.bounded(try_join4(
                    self.client.query_typed(PK_SQL, &[(&rel_oid, Type::OID)]),
                    self.client.query_typed(
                        "SELECT con.conname::text,
                                tn.nspname::text,
                                tc.relname::text,
                                ARRAY(
                                  SELECT la.attname::text
                                  FROM unnest(con.conkey) WITH ORDINALITY AS lk(attnum, ord)
                                  JOIN pg_catalog.pg_attribute la
                                    ON la.attrelid = con.conrelid AND la.attnum = lk.attnum
                                  ORDER BY lk.ord
                                ),
                                ARRAY(
                                  SELECT ta.attname::text
                                  FROM unnest(con.confkey) WITH ORDINALITY AS tk(attnum, ord)
                                  JOIN pg_catalog.pg_attribute ta
                                    ON ta.attrelid = con.confrelid AND ta.attnum = tk.attnum
                                  ORDER BY tk.ord
                                )
                         FROM pg_catalog.pg_constraint con
                         JOIN pg_catalog.pg_class tc ON tc.oid = con.confrelid
                         JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace
                         WHERE con.conrelid = $1
                           AND con.contype = 'f'
                         ORDER BY con.conname, tn.nspname, tc.relname",
                        &[(&rel_oid, Type::OID)],
                    ),
                    self.client.query_typed(
                        "SELECT con.conname::text,
                                cn.nspname::text,
                                cc.relname::text,
                                ARRAY(
                                  SELECT la.attname::text
                                  FROM unnest(con.confkey) WITH ORDINALITY AS lk(attnum, ord)
                                  JOIN pg_catalog.pg_attribute la
                                    ON la.attrelid = con.confrelid AND la.attnum = lk.attnum
                                  ORDER BY lk.ord
                                ),
                                ARRAY(
                                  SELECT ta.attname::text
                                  FROM unnest(con.conkey) WITH ORDINALITY AS tk(attnum, ord)
                                  JOIN pg_catalog.pg_attribute ta
                                    ON ta.attrelid = con.conrelid AND ta.attnum = tk.attnum
                                  ORDER BY tk.ord
                                )
                         FROM pg_catalog.pg_constraint con
                         JOIN pg_catalog.pg_class cc ON cc.oid = con.conrelid
                         JOIN pg_catalog.pg_namespace cn ON cn.oid = cc.relnamespace
                         WHERE con.confrelid = $1
                           AND con.contype = 'f'
                           AND con.conparentid = 0
                         ORDER BY cn.nspname, cc.relname, con.conname",
                        &[(&rel_oid, Type::OID)],
                    ),
                    self.client
                        .query_typed(COL_META_SQL, &[(&rel_oid, Type::OID)]),
                ))
                .await?
            } else if matches!(relkind.as_str(), "r" | "p") {
                let (pk_rows, col_rows) = self
                    .bounded(try_join(
                        self.client.query_typed(PK_SQL, &[(&rel_oid, Type::OID)]),
                        self.client
                            .query_typed(COL_META_SQL, &[(&rel_oid, Type::OID)]),
                    ))
                    .await?;
                (pk_rows, Vec::new(), Vec::new(), col_rows)
            } else {
                let col_rows = self
                    .bounded(
                        self.client
                            .query_typed(COL_META_SQL, &[(&rel_oid, Type::OID)]),
                    )
                    .await?;
                (Vec::new(), Vec::new(), Vec::new(), col_rows)
            };

        let primary_key_columns: Vec<String> = pk_rows.iter().map(|r| r.get(0)).collect();

        let mut foreign_keys: Vec<PgForeignKeyLink> =
            Vec::with_capacity(outgoing_fk_rows.len() + incoming_fk_rows.len());
        let mut outgoing_fk_cols: HashSet<String> = HashSet::new();

        for row in outgoing_fk_rows {
            let local_columns: Vec<String> = row.get(3);
            let target_columns: Vec<String> = row.get(4);
            if local_columns.is_empty() || local_columns.len() != target_columns.len() {
                continue;
            }
            for col in &local_columns {
                outgoing_fk_cols.insert(col.clone());
            }
            foreign_keys.push(PgForeignKeyLink {
                constraint_name: row.get(0),
                direction: PgForeignKeyDirection::Outgoing,
                local_columns,
                target_schema: row.get(1),
                target_table: row.get(2),
                target_columns,
            });
        }

        for row in incoming_fk_rows {
            let local_columns: Vec<String> = row.get(3);
            let target_columns: Vec<String> = row.get(4);
            if local_columns.is_empty() || local_columns.len() != target_columns.len() {
                continue;
            }
            foreign_keys.push(PgForeignKeyLink {
                constraint_name: row.get(0),
                direction: PgForeignKeyDirection::Incoming,
                local_columns,
                target_schema: row.get(1),
                target_table: row.get(2),
                target_columns,
            });
        }

        let (editable, identity_mode, read_only_reason) = resolve_relation_editability(
            relkind.as_str(),
            !col_rows.is_empty(),
            !primary_key_columns.is_empty(),
            has_children,
        );

        let mut serial_columns: Vec<String> = Vec::new();
        let columns: Vec<PgColumnMeta> = col_rows
            .iter()
            .map(|r| {
                let col_name: String = r.get(0);
                let type_name: String = r.get(1);
                let type_oid: u32 = r.get(2);
                let nullable: bool = r.get(3);
                let atthasdef: bool = r.get(4);
                let attgenerated: String = r.get(5);
                let attidentity: String = r.get(6);
                let has_owned_sequence: bool = r.get(7);

                let is_generated = !attgenerated.is_empty();
                let is_identity = !attidentity.is_empty();
                if !is_identity && has_owned_sequence {
                    serial_columns.push(col_name.clone());
                }
                let is_primary_key = primary_key_columns.iter().any(|pk| pk == &col_name);
                let is_foreign_key = outgoing_fk_cols.contains(&col_name);
                let col_editable = editable && !is_generated && attidentity != "a";

                PgColumnMeta {
                    name: col_name,
                    type_name,
                    type_oid,
                    nullable,
                    has_default: atthasdef || attidentity == "d",
                    is_primary_key,
                    is_foreign_key,
                    is_generated,
                    is_identity,
                    editable: col_editable,
                }
            })
            .collect();

        Ok(RelationMeta {
            schema: schema.to_owned(),
            name: name.to_owned(),
            kind,
            is_partitioned,
            editable,
            identity_mode,
            primary_key_columns,
            serial_columns,
            read_only_reason,
            columns,
            foreign_keys,
        })
    }

    pub async fn get_ddl(&self, schema: &str, name: &str) -> Result<PgDdlResponse, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        if schema.trim().is_empty() || name.trim().is_empty() {
            return Err(CommandError::validation(
                "스키마와 개체 이름이 필요합니다.",
                false,
            ));
        }

        let rel_row = self
            .bounded(self.client.query_typed_opt(
                "SELECT c.oid,
                        c.relkind::text,
                        obj_description(c.oid, 'pg_class')::text,
                        CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) ELSE NULL END,
                        CASE WHEN c.relkind IN ('v', 'm') THEN pg_catalog.pg_get_viewdef(c.oid, true) ELSE NULL END,
                        c.relpersistence::text
                 FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = $1
                   AND c.relname = $2
                   AND c.relkind IN ('r', 'p', 'v', 'm', 'f')",
                &[(&schema, Type::TEXT), (&name, Type::TEXT)],
            ))
            .await?;

        let Some(rel_row) = rel_row else {
            return Err(CommandError::validation(
                format!("개체 '{schema}.{name}'을(를) 찾을 수 없습니다."),
                false,
            ));
        };

        let rel_oid: u32 = rel_row.get(0);
        let relkind: String = rel_row.get(1);
        let rel_comment: Option<String> = rel_row.get(2);
        let partkey_def: Option<String> = rel_row.get(3);
        let view_def: Option<String> = rel_row.get(4);
        let rel_persistence: String = rel_row.get(5);

        let kind = relkind_to_kind(&relkind).to_owned();
        let qualified = qualified_ident(schema, name);
        let mut statements: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();

        const DDL_COLS_SQL: &str = "SELECT a.attname::text,
                        pg_catalog.format_type(a.atttypid, a.atttypmod)::text,
                        a.attnotnull,
                        a.attidentity::text,
                        a.attgenerated::text,
                        pg_catalog.pg_get_expr(ad.adbin, ad.adrelid)::text,
                        col_description(a.attrelid, a.attnum)::text,
                        seq.seqstart,
                        seq.seqincrement,
                        seq.seqmin,
                        seq.seqmax,
                        seq.seqcache,
                        seq.seqcycle
                 FROM pg_catalog.pg_attribute a
                 LEFT JOIN pg_catalog.pg_attrdef ad
                   ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
                 LEFT JOIN pg_catalog.pg_depend dep
                   ON dep.refobjid = a.attrelid
                  AND dep.refobjsubid = a.attnum
                  AND dep.deptype = 'i'
                  AND dep.classid = 'pg_catalog.pg_class'::regclass
                 LEFT JOIN pg_catalog.pg_sequence seq
                   ON seq.seqrelid = dep.objid
                 WHERE a.attrelid = $1
                   AND a.attnum > 0
                   AND NOT a.attisdropped
                 ORDER BY a.attnum";

        const DDL_CONS_SQL: &str = "SELECT conname::text,
                                pg_catalog.pg_get_constraintdef(oid, true)::text
                         FROM pg_catalog.pg_constraint
                         WHERE conrelid = $1
                           AND contype IN ('p', 'u', 'f', 'c', 'x')
                         ORDER BY CASE contype
                                    WHEN 'p' THEN 1
                                    WHEN 'u' THEN 2
                                    WHEN 'c' THEN 3
                                    WHEN 'f' THEN 4
                                    ELSE 5
                                  END,
                                  conname";

        const DDL_TABLE_IDX_SQL: &str = "SELECT pg_catalog.pg_get_indexdef(i.indexrelid)::text
                         FROM pg_catalog.pg_index i
                         LEFT JOIN pg_catalog.pg_constraint c
                           ON c.conindid = i.indexrelid AND c.conrelid = i.indrelid
                         WHERE i.indrelid = $1
                           AND c.oid IS NULL
                         ORDER BY i.indexrelid";

        const DDL_MATVIEW_IDX_SQL: &str = "SELECT pg_catalog.pg_get_indexdef(i.indexrelid)::text
                         FROM pg_catalog.pg_index i
                         WHERE i.indrelid = $1
                         ORDER BY i.indexrelid";

        const DDL_FOREIGN_SQL: &str = "SELECT fs.srvname::text, ft.ftoptions::text[]
                         FROM pg_catalog.pg_foreign_table ft
                         JOIN pg_catalog.pg_foreign_server fs ON fs.oid = ft.ftserver
                         WHERE ft.ftrelid = $1";

        let (col_rows, con_rows, idx_rows, ft_row) = match relkind.as_str() {
            "r" | "p" => {
                let (cols, cons, idxs) = self
                    .bounded(try_join3(
                        self.client
                            .query_typed(DDL_COLS_SQL, &[(&rel_oid, Type::OID)]),
                        self.client
                            .query_typed(DDL_CONS_SQL, &[(&rel_oid, Type::OID)]),
                        self.client
                            .query_typed(DDL_TABLE_IDX_SQL, &[(&rel_oid, Type::OID)]),
                    ))
                    .await?;
                (cols, cons, idxs, None)
            }
            "m" => {
                let (cols, idxs) = self
                    .bounded(try_join(
                        self.client
                            .query_typed(DDL_COLS_SQL, &[(&rel_oid, Type::OID)]),
                        self.client
                            .query_typed(DDL_MATVIEW_IDX_SQL, &[(&rel_oid, Type::OID)]),
                    ))
                    .await?;
                (cols, Vec::new(), idxs, None)
            }
            "f" => {
                let (cols, ft) = self
                    .bounded(try_join(
                        self.client
                            .query_typed(DDL_COLS_SQL, &[(&rel_oid, Type::OID)]),
                        self.client
                            .query_typed_opt(DDL_FOREIGN_SQL, &[(&rel_oid, Type::OID)]),
                    ))
                    .await?;
                (cols, Vec::new(), Vec::new(), ft)
            }
            _ => {
                let cols = self
                    .bounded(
                        self.client
                            .query_typed(DDL_COLS_SQL, &[(&rel_oid, Type::OID)]),
                    )
                    .await?;
                (cols, Vec::new(), Vec::new(), None)
            }
        };

        let mut col_comments: Vec<(String, String)> = Vec::new();
        for r in &col_rows {
            if let Some(comment) = r.get::<_, Option<String>>(6) {
                col_comments.push((r.get(0), comment));
            }
        }

        match relkind.as_str() {
            "r" | "p" => {
                let mut entries: Vec<String> = Vec::with_capacity(col_rows.len() + con_rows.len());
                for r in &col_rows {
                    let col_name: String = r.get(0);
                    let col_type: String = r.get(1);
                    let not_null: bool = r.get(2);
                    let attidentity: String = r.get(3);
                    let attgenerated: String = r.get(4);
                    let default_expr: Option<String> = r.get(5);

                    let mut line = format!("    {} {col_type}", quote_pg_ident(&col_name));
                    if !attgenerated.is_empty() {
                        if let Some(expr) = default_expr {
                            let storage = if attgenerated == "v" {
                                "VIRTUAL"
                            } else {
                                "STORED"
                            };
                            line.push_str(&format!(" GENERATED ALWAYS AS ({expr}) {storage}"));
                        }
                    } else if attidentity == "a" || attidentity == "d" {
                        let mode = if attidentity == "a" {
                            "ALWAYS"
                        } else {
                            "BY DEFAULT"
                        };
                        line.push_str(&format!(" GENERATED {mode} AS IDENTITY"));
                        let seq_start: Option<i64> = r.get(7);
                        let seq_inc: Option<i64> = r.get(8);
                        let seq_min: Option<i64> = r.get(9);
                        let seq_max: Option<i64> = r.get(10);
                        let seq_cache: Option<i64> = r.get(11);
                        let seq_cycle: Option<bool> = r.get(12);
                        if let Some(opts) = format_identity_sequence_options(
                            &col_type, seq_start, seq_inc, seq_min, seq_max, seq_cache, seq_cycle,
                        ) {
                            line.push_str(&format!(" ({opts})"));
                        }
                    } else if let Some(expr) = default_expr {
                        line.push_str(&format!(" DEFAULT {expr}"));
                    }
                    if not_null {
                        line.push_str(" NOT NULL");
                    }
                    entries.push(line);
                }

                for r in &con_rows {
                    let conname: String = r.get(0);
                    let condef: String = r.get(1);
                    entries.push(format!(
                        "    CONSTRAINT {} {condef}",
                        quote_pg_ident(&conname)
                    ));
                }

                let table_kw = if rel_persistence == "u" {
                    "CREATE UNLOGGED TABLE"
                } else {
                    "CREATE TABLE"
                };

                let mut create_stmt = if entries.is_empty() {
                    format!("{table_kw} {qualified} ()")
                } else {
                    format!("{table_kw} {qualified} (\n{}\n)", entries.join(",\n"))
                };

                if relkind == "p" {
                    if let Some(partkey) = partkey_def.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        create_stmt.push_str(&format!("\nPARTITION BY {partkey}"));
                    }
                    notes.push("파티션 테이블의 개별 하위 파티션 정의는 포함되지 않습니다.".into());
                }
                create_stmt.push(';');
                statements.push(create_stmt);

                for r in idx_rows {
                    let idx_def: String = r.get(0);
                    let trimmed = idx_def.trim().trim_end_matches(';');
                    statements.push(format!("{trimmed};"));
                }
            }
            "v" => {
                let body = view_def
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';');
                statements.push(format!("CREATE OR REPLACE VIEW {qualified} AS\n{body};"));
            }
            "m" => {
                let body = view_def
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';');
                statements.push(format!("CREATE MATERIALIZED VIEW {qualified} AS\n{body};"));

                for r in idx_rows {
                    let idx_def: String = r.get(0);
                    let trimmed = idx_def.trim().trim_end_matches(';');
                    statements.push(format!("{trimmed};"));
                }
            }
            "f" => {
                let mut entries: Vec<String> = Vec::with_capacity(col_rows.len());
                for r in &col_rows {
                    let col_name: String = r.get(0);
                    let col_type: String = r.get(1);
                    let not_null: bool = r.get(2);
                    let default_expr: Option<String> = r.get(5);
                    let mut line = format!("    {} {col_type}", quote_pg_ident(&col_name));
                    if let Some(expr) = default_expr {
                        line.push_str(&format!(" DEFAULT {expr}"));
                    }
                    if not_null {
                        line.push_str(" NOT NULL");
                    }
                    entries.push(line);
                }

                let mut create_stmt = if entries.is_empty() {
                    format!("CREATE FOREIGN TABLE {qualified} ()")
                } else {
                    format!("CREATE FOREIGN TABLE {qualified} (\n{}\n)", entries.join(",\n"))
                };
                if let Some(ft_row) = ft_row {
                    let srvname: String = ft_row.get(0);
                    let ftoptions: Option<Vec<String>> = ft_row.get(1);
                    create_stmt.push_str(&format!("\nSERVER {}", quote_pg_ident(&srvname)));
                    if let Some(opts_sql) = format_foreign_options(ftoptions.as_deref()) {
                        create_stmt.push_str(&format!("\n{opts_sql}"));
                    }
                }
                create_stmt.push(';');
                statements.push(create_stmt);
            }
            _ => {}
        }

        if let Some(comment) = rel_comment {
            let target_kw = match relkind.as_str() {
                "v" => "VIEW",
                "m" => "MATERIALIZED VIEW",
                "f" => "FOREIGN TABLE",
                _ => "TABLE",
            };
            statements.push(format!(
                "COMMENT ON {target_kw} {qualified} IS {};",
                quote_pg_literal(&comment)
            ));
        }

        for (col_name, comment) in col_comments {
            statements.push(format!(
                "COMMENT ON COLUMN {qualified}.{} IS {};",
                quote_pg_ident(&col_name),
                quote_pg_literal(&comment)
            ));
        }

        Ok(PgDdlResponse {
            schema: schema.to_owned(),
            name: name.to_owned(),
            kind,
            ddl: statements.join("\n\n"),
            notes,
        })
    }

    pub async fn load_table_data(
        &self,
        schema: &str,
        name: &str,
        options: &PgTableDataQueryOptions,
    ) -> Result<PgTableDataResponse, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        // Always re-introspect relation metadata on load/refresh so altered column types
        // (e.g. integer -> text), primary keys, and serial sequences never go stale.
        let fresh = Arc::new(self.introspect_relation_meta(schema, name, true).await?);
        {
            let mut cache = self.meta_cache.write().await;
            cache.insert((schema.to_owned(), name.to_owned()), Arc::clone(&fresh));
        }
        self.load_table_data_with_meta(&fresh, options).await
    }

    async fn load_table_data_with_meta(
        &self,
        meta: &RelationMeta,
        options: &PgTableDataQueryOptions,
    ) -> Result<PgTableDataResponse, CommandError> {
        let effective_limit = clamp_table_data_limit(options.limit);

        if meta.columns.is_empty() {
            return Ok(PgTableDataResponse {
                schema: meta.schema.clone(),
                name: meta.name.clone(),
                kind: meta.kind.clone(),
                editable: false,
                identity_mode: PgIdentityMode::None,
                primary_key_columns: Vec::new(),
                serial_columns: Vec::new(),
                read_only_reason: meta.read_only_reason.clone(),
                columns: Vec::new(),
                foreign_keys: meta.foreign_keys.clone(),
                limit: effective_limit,
                rows: Vec::new(),
                truncated: false,
                truncation_reason: None,
            });
        }

        let (where_clause, filter_params) = build_table_data_where_clause(
            &meta.columns,
            options.quick_filter.as_deref(),
            options.where_clause.as_deref(),
            &options.filters,
        )?;
        let order_clause =
            build_table_data_order_clause(meta, &options.sort, !where_clause.is_empty())?;

        let include_ctid = meta.identity_mode == PgIdentityMode::Ctid;
        let mut select_items: Vec<String> = Vec::with_capacity(meta.columns.len() + 1);
        if include_ctid {
            select_items.push("_dbgate_t.ctid::text".into());
        }
        for col in &meta.columns {
            select_items.push(format!("_dbgate_t.{}::text", quote_pg_ident(&col.name)));
        }

        let query = format!(
            "SELECT {} FROM {} AS _dbgate_t{}{} LIMIT {}",
            select_items.join(", "),
            qualified_ident(&meta.schema, &meta.name),
            where_clause,
            order_clause,
            effective_limit + 1
        );

        let pk_indices: Vec<usize> = meta
            .primary_key_columns
            .iter()
            .filter_map(|pk| meta.columns.iter().position(|c| &c.name == pk))
            .collect();

        let (rows, truncated, truncation_reason) = self
            .bounded(async {
                let stream = self
                    .client
                    .query_typed_raw(
                        &query,
                        filter_params.iter().map(|p| (p as &(dyn ToSql + Sync), Type::TEXT)),
                    )
                    .await?;
                tokio::pin!(stream);

                let mut rows: Vec<PgDataRow> = Vec::with_capacity(effective_limit.min(256));
                let mut remaining_bytes = MAX_PREVIEW_BYTES;
                let mut truncated = false;
                let mut truncation_reason = None;
                let mut idx = 0usize;

                while let Some(row) = stream.try_next().await? {
                    if rows.len() >= effective_limit {
                        truncated = true;
                        truncation_reason = Some(TruncationReason::Rows);
                        break;
                    }

                    let col_offset = usize::from(include_ctid);
                    let mut cells: Vec<Option<String>> = Vec::with_capacity(meta.columns.len());
                    let mut row_bytes: usize = 16;
                    let mut exceeded_bytes = false;
                    for c_idx in 0..meta.columns.len() {
                        let val: Option<String> = row.get(col_offset + c_idx);
                        row_bytes += 8 + val.as_deref().map_or(0, str::len);
                        if row_bytes > remaining_bytes {
                            exceeded_bytes = true;
                            break;
                        }
                        cells.push(val);
                    }

                    if exceeded_bytes {
                        truncated = true;
                        truncation_reason = Some(TruncationReason::Bytes);
                        break;
                    }
                    remaining_bytes -= row_bytes;

                    let identity = match meta.identity_mode {
                        PgIdentityMode::PrimaryKey => {
                            let values: Vec<String> = pk_indices
                                .iter()
                                .map(|&ci| cells[ci].clone().unwrap_or_default())
                                .collect();
                            PgRowIdentity::PrimaryKey { values }
                        }
                        PgIdentityMode::Ctid => {
                            let ctid: String = row.get(0);
                            PgRowIdentity::Ctid { ctid }
                        }
                        PgIdentityMode::None => PgRowIdentity::None,
                    };

                    let row_id = identity.stable_row_id(idx);
                    rows.push(PgDataRow {
                        row_id,
                        identity,
                        cells,
                    });
                    idx += 1;
                }

                Ok((rows, truncated, truncation_reason))
            })
            .await?;

        Ok(PgTableDataResponse {
            schema: meta.schema.clone(),
            name: meta.name.clone(),
            kind: meta.kind.clone(),
            editable: meta.editable,
            identity_mode: meta.identity_mode,
            primary_key_columns: meta.primary_key_columns.clone(),
            serial_columns: meta.serial_columns.clone(),
            read_only_reason: meta.read_only_reason.clone(),
            columns: meta.columns.clone(),
            foreign_keys: meta.foreign_keys.clone(),
            limit: effective_limit,
            rows,
            truncated,
            truncation_reason,
        })
    }

    async fn rollback_best_effort(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        matches!(
            timeout(
                Duration::from_secs(ROLLBACK_TIMEOUT_SECS),
                self.client.batch_execute("ROLLBACK")
            )
            .await,
            Ok(Ok(()))
        )
    }

    pub async fn apply_table_changes(
        &self,
        input: &PgTableChangesInput,
    ) -> Result<PgApplyChangesResult, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        if input.inserts.is_empty() && input.updates.is_empty() && input.deletes.is_empty() {
            return Err(CommandError::validation("저장할 변경 사항이 없습니다.", false));
        }

        // Guard against committing/rolling back an explicit transaction opened in a SQL tab
        // on this shared connection. `SAVEPOINT` fails with 25P01 when no transaction is open,
        // succeeds inside an active transaction, and fails with 25P02 inside an aborted transaction.
        match timeout(
            self.query_timeout,
            self.client.batch_execute("SAVEPOINT _dbgate_tx_probe"),
        )
        .await
        {
            Ok(Ok(())) => {
                let _ = timeout(
                    Duration::from_secs(ROLLBACK_TIMEOUT_SECS),
                    self.client
                        .batch_execute("RELEASE SAVEPOINT _dbgate_tx_probe"),
                )
                .await;
                return Err(CommandError::validation(
                    "현재 연결에 SQL 편집기에서 시작한 미완료 트랜잭션이 열려 있습니다. 먼저 COMMIT 또는 ROLLBACK을 실행한 뒤 테이블 변경 사항을 저장하세요.",
                    false,
                ));
            }
            Ok(Err(err)) => match err.code().map(|c| c.code()) {
                Some("25P01") => {}
                Some("25P02") => {
                    return Err(CommandError::validation(
                        "현재 연결에 오류로 중단된 트랜잭션이 남아 있습니다. SQL 편집기에서 ROLLBACK을 실행한 뒤 다시 시도하세요.",
                        false,
                    ));
                }
                _ => {
                    let cmd_err = classify_pg_error(&err, self.tls, false);
                    if cmd_err.disconnected {
                        self.driver.abort();
                    }
                    return Err(cmd_err);
                }
            },
            Err(_) => {
                self.driver.abort();
                return Err(CommandError::timeout(format!(
                    "쿼리가 {}초를 초과하여 연결을 종료했습니다. 다시 연결한 뒤 실행하세요.",
                    self.query_timeout.as_secs()
                )));
            }
        }

        let meta = self
            .introspect_relation_meta(&input.schema, &input.name, false)
            .await?;
        if !meta.editable {
            return Err(CommandError::validation(
                meta.read_only_reason
                    .unwrap_or_else(|| "이 개체는 편집할 수 없습니다.".into()),
                false,
            ));
        }
        if input.identity_mode != meta.identity_mode {
            return Err(CommandError::validation(
                "테이블의 행 식별 방식이 변경되었습니다. 데이터를 새로고침한 뒤 다시 시도하세요.",
                false,
            ));
        }
        if input.identity_mode == PgIdentityMode::PrimaryKey
            && !input.primary_key_columns.is_empty()
            && input.primary_key_columns != meta.primary_key_columns
        {
            return Err(CommandError::validation(
                "테이블의 기본 키 정의가 변경되었습니다. 데이터를 새로고침한 뒤 다시 시도하세요.",
                false,
            ));
        }

        #[derive(Clone, Copy)]
        enum StmtAction {
            Delete,
            Update,
            Insert,
        }
        let col_map = build_col_map(&meta);
        let total_stmts = input.deletes.len() + input.updates.len() + input.inserts.len();
        let mut all_stmts: Vec<(StmtAction, PreparedStatement)> = Vec::with_capacity(total_stmts);
        for del in &input.deletes {
            all_stmts.push((
                StmtAction::Delete,
                build_delete_statement_with_map(&meta, &col_map, del)?,
            ));
        }
        for upd in &input.updates {
            all_stmts.push((
                StmtAction::Update,
                build_update_statement_with_map(&meta, &col_map, upd)?,
            ));
        }
        for ins in &input.inserts {
            all_stmts.push((
                StmtAction::Insert,
                build_insert_statement_with_map(&meta, &col_map, ins)?,
            ));
        }

        let tx_outcome = timeout(self.query_timeout, async {
            self.client
                .batch_execute("BEGIN")
                .await
                .map_err(|err| (classify_pg_error(&err, self.tls, false), false))?;

            let mut pipeline = FuturesOrdered::new();
            for (action, stmt) in &all_stmts {
                let action = *action;
                let client = &self.client;
                pipeline.push_back(async move {
                    let typed_params: Vec<(&(dyn ToSql + Sync), Type)> = stmt
                        .params
                        .iter()
                        .map(|p| (p as &(dyn ToSql + Sync), Type::TEXT))
                        .collect();
                    (action, client.execute_typed(&stmt.sql, &typed_params).await)
                });
            }

            let mut deleted = 0usize;
            let mut updated = 0usize;
            let mut inserted = 0usize;
            let mut first_err: Option<CommandError> = None;

            while let Some((action, res)) = pipeline.next().await {
                if first_err.is_some() {
                    continue;
                }
                match res {
                    Ok(1) => match action {
                        StmtAction::Delete => deleted += 1,
                        StmtAction::Update => updated += 1,
                        StmtAction::Insert => inserted += 1,
                    },
                    Ok(affected) => {
                        let label = match action {
                            StmtAction::Delete => "삭제",
                            StmtAction::Update => "수정",
                            StmtAction::Insert => "추가",
                        };
                        first_err = Some(conflict_error(affected, label));
                    }
                    Err(err) => {
                        first_err = Some(classify_pg_error(&err, self.tls, false));
                    }
                }
            }

            if let Some(err) = first_err {
                return Err((err, true));
            }

            self.client
                .batch_execute("COMMIT")
                .await
                .map_err(|err| (classify_pg_error(&err, self.tls, false), true))?;

            Ok(PgApplyChangesResult {
                inserted,
                updated,
                deleted,
            })
        })
        .await;

        match tx_outcome {
            Ok(Ok(result)) => Ok(result),
            Ok(Err((mut err, needs_rollback))) => {
                if needs_rollback {
                    if err.disconnected {
                        self.driver.abort();
                    } else if !self.rollback_best_effort().await {
                        self.driver.abort();
                        err.disconnected = true;
                    }
                }
                Err(err)
            }
            Err(_) => {
                self.cancel_best_effort().await;
                self.driver.abort();
                Err(CommandError::timeout(format!(
                    "데이터 저장이 {}초를 초과하여 세션 연결을 종료했습니다. 미커밋 변경 사항은 롤백되며 자동으로 재실행되지 않습니다.",
                    self.query_timeout.as_secs()
                )))
            }
        }
    }
}

fn conflict_error(affected: u64, action: &str) -> CommandError {
    if affected == 0 {
        CommandError::sql(
            None,
            format!(
                "대상 행이 다른 작업에 의해 변경되었거나 삭제되어 {action} 작업을 포함한 모든 변경을 취소(ROLLBACK)했습니다. 데이터를 새로고침한 뒤 다시 시도하세요."
            ),
        )
    } else {
        CommandError::sql(
            None,
            format!(
                "단일 행 대신 {affected}개 행이 {action} 대상으로 일치하여 안전을 위해 모든 변경을 취소(ROLLBACK)했습니다."
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    fn sample_pk_meta() -> RelationMeta {
        RelationMeta {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            is_partitioned: false,
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            serial_columns: Vec::new(),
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
                PgColumnMeta {
                    name: "computed".into(),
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
            ],
            foreign_keys: Vec::new(),
        }
    }

    fn sample_ctid_meta() -> RelationMeta {
        RelationMeta {
            schema: "analytics".into(),
            name: "raw_events".into(),
            kind: "table".into(),
            is_partitioned: false,
            editable: true,
            identity_mode: PgIdentityMode::Ctid,
            primary_key_columns: Vec::new(),
            serial_columns: Vec::new(),
            read_only_reason: None,
            columns: vec![
                PgColumnMeta {
                    name: "payload".into(),
                    type_name: "json".into(),
                    type_oid: 114,
                    nullable: true,
                    has_default: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "note".into(),
                    type_name: "text".into(),
                    type_oid: 25,
                    nullable: true,
                    has_default: true,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
            ],
            foreign_keys: Vec::new(),
        }
    }

    #[test]
    fn resolve_relation_editability_marks_all_inherited_parents_read_only() {
        let inherited_parent_reason = Some(
            "상속 부모 테이블은 인라인 편집을 지원하지 않습니다. 자식 테이블에서 편집하거나 SQL 탭을 사용하세요."
                .into(),
        );
        assert_eq!(
            resolve_relation_editability("r", true, true, false),
            (true, PgIdentityMode::PrimaryKey, None)
        );
        assert_eq!(
            resolve_relation_editability("r", true, true, true),
            (false, PgIdentityMode::None, inherited_parent_reason.clone())
        );
        assert_eq!(
            resolve_relation_editability("r", true, false, false),
            (true, PgIdentityMode::Ctid, None)
        );
        assert_eq!(
            resolve_relation_editability("r", true, false, true),
            (false, PgIdentityMode::None, inherited_parent_reason)
        );
        assert_eq!(
            resolve_relation_editability("p", true, true, true),
            (true, PgIdentityMode::PrimaryKey, None)
        );
        assert_eq!(
            resolve_relation_editability("p", true, false, true),
            (
                false,
                PgIdentityMode::None,
                Some(
                    "기본 키가 없는 파티션 테이블은 인라인 편집을 지원하지 않습니다.".into()
                )
            )
        );
        assert_eq!(
            resolve_relation_editability("r", false, false, false),
            (
                false,
                PgIdentityMode::None,
                Some("표시할 열이 없는 개체입니다.".into())
            )
        );
    }

    #[test]
    fn stable_row_id_is_deterministic_and_collision_free() {
        let single_pk = PgRowIdentity::PrimaryKey {
            values: vec!["42".into()],
        };
        assert_eq!(single_pk.stable_row_id(0), "pk:2:42");
        assert_eq!(single_pk.stable_row_id(99), "pk:2:42");

        let split_a = PgRowIdentity::PrimaryKey {
            values: vec!["a|b".into(), "c".into()],
        };
        let split_b = PgRowIdentity::PrimaryKey {
            values: vec!["a".into(), "b|c".into()],
        };
        let single_encoded = PgRowIdentity::PrimaryKey {
            values: vec!["a|1:b".into()],
        };
        let pair_ab = PgRowIdentity::PrimaryKey {
            values: vec!["a".into(), "b".into()],
        };
        assert_eq!(split_a.stable_row_id(0), "pk:3:a|b|1:c");
        assert_eq!(split_b.stable_row_id(0), "pk:1:a|3:b|c");
        assert_ne!(split_a.stable_row_id(0), split_b.stable_row_id(0));
        assert_ne!(single_encoded.stable_row_id(0), pair_ab.stable_row_id(0));

        let one_empty = PgRowIdentity::PrimaryKey {
            values: vec!["".into()],
        };
        let two_empty = PgRowIdentity::PrimaryKey {
            values: vec!["".into(), "".into()],
        };
        let pipe_zero = PgRowIdentity::PrimaryKey {
            values: vec!["|0:".into()],
        };
        assert_eq!(one_empty.stable_row_id(0), "pk:0:");
        assert_eq!(two_empty.stable_row_id(0), "pk:0:|0:");
        assert_eq!(pipe_zero.stable_row_id(0), "pk:3:|0:");
        assert_ne!(one_empty.stable_row_id(0), two_empty.stable_row_id(0));
        assert_ne!(two_empty.stable_row_id(0), pipe_zero.stable_row_id(0));

        let kr_a = PgRowIdentity::PrimaryKey {
            values: vec!["한글|값".into(), "2".into()],
        };
        let kr_b = PgRowIdentity::PrimaryKey {
            values: vec!["한글".into(), "값|2".into()],
        };
        assert_ne!(kr_a.stable_row_id(0), kr_b.stable_row_id(0));

        let ctid = PgRowIdentity::Ctid {
            ctid: "(0,3)".into(),
        };
        let pk_imitating_ctid = PgRowIdentity::PrimaryKey {
            values: vec!["ctid:(0,3)".into()],
        };
        assert_eq!(ctid.stable_row_id(0), "ctid:(0,3)");
        assert_ne!(ctid.stable_row_id(0), pk_imitating_ctid.stable_row_id(0));

        let none_0 = PgRowIdentity::None;
        let pk_imitating_none = PgRowIdentity::PrimaryKey {
            values: vec!["row:0".into()],
        };
        assert_eq!(none_0.stable_row_id(0), "row:0");
        assert_eq!(none_0.stable_row_id(7), "row:7");
        assert_ne!(none_0.stable_row_id(0), pk_imitating_none.stable_row_id(0));
    }

    #[test]
    fn sql_builders_parameterize_values_quote_identifiers_and_block_injection() {
        let meta = sample_pk_meta();
        let injection = "'; DROP TABLE \"order items\"; --";

        let mut changes = HashMap::new();
        changes.insert(
            "label".into(),
            PgCellValue::Value {
                value: injection.into(),
            },
        );
        changes.insert("id".into(), PgCellValue::Value { value: "99".into() });
        let upd = build_update_statement(
            &meta,
            &PgUpdateRowInput {
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                expected_cells: HashMap::new(),
                changes,
            },
        )
        .unwrap();

        assert!(upd.sql.starts_with("UPDATE \"public\".\"order items\" SET "));
        assert!(upd.sql.contains("\"id\" = CAST($1::text AS integer)"));
        assert!(upd.sql.contains("\"label\" = CAST($2::text AS text)"));
        assert!(upd.sql.contains("WHERE \"id\" = CAST($3::text AS integer)"));
        assert!(!upd.sql.contains("DROP TABLE"));
        assert_eq!(
            upd.params,
            vec![
                Some("99".into()),
                Some(injection.into()),
                Some("1".into())
            ]
        );

        let mut ins_vals = HashMap::new();
        ins_vals.insert("id".into(), PgCellValue::Default);
        ins_vals.insert("label".into(), PgCellValue::Value { value: "".into() });
        let ins = build_insert_statement(&meta, &PgInsertRowInput { values: ins_vals }).unwrap();
        assert_eq!(
            ins.sql,
            "INSERT INTO \"public\".\"order items\" (\"id\", \"label\") VALUES (DEFAULT, CAST($1::text AS text))"
        );
        assert_eq!(ins.params, vec![Some("".into())]);

        let mut null_vals = HashMap::new();
        null_vals.insert("id".into(), PgCellValue::Value { value: "5".into() });
        null_vals.insert("label".into(), PgCellValue::Null);
        let ins_null =
            build_insert_statement(&meta, &PgInsertRowInput { values: null_vals }).unwrap();
        assert_eq!(
            ins_null.sql,
            "INSERT INTO \"public\".\"order items\" (\"id\", \"label\") VALUES (CAST($1::text AS integer), NULL)"
        );
        assert_eq!(ins_null.params, vec![Some("5".into())]);

        let mut bad_changes = HashMap::new();
        bad_changes.insert(
            "computed".into(),
            PgCellValue::Value { value: "x".into() },
        );
        let bad_err = build_update_statement(
            &meta,
            &PgUpdateRowInput {
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                expected_cells: HashMap::new(),
                changes: bad_changes,
            },
        )
        .unwrap_err();
        assert_eq!(bad_err.kind, ErrorKind::Validation);
        assert!(!bad_err.disconnected);
    }

    #[test]
    fn ctid_builder_uses_is_not_distinct_from_guard_and_requires_expected_cells() {
        let meta = sample_ctid_meta();

        let mut expected = HashMap::new();
        expected.insert("note".into(), None);
        expected.insert("payload".into(), Some("{\"k\":1}".into()));

        let mut changes = HashMap::new();
        changes.insert("note".into(), PgCellValue::Value { value: "updated".into() });

        let upd = build_update_statement(
            &meta,
            &PgUpdateRowInput {
                identity: PgRowIdentity::Ctid {
                    ctid: "(0,3)".into(),
                },
                expected_cells: expected,
                changes,
            },
        )
        .unwrap();

        assert_eq!(
            upd.sql,
            "UPDATE \"analytics\".\"raw_events\" SET \"note\" = CAST($1::text AS text) WHERE ctid = CAST($2::text AS tid) AND \"note\"::text IS NOT DISTINCT FROM $3::text AND \"payload\"::text IS NOT DISTINCT FROM $4::text"
        );
        assert_eq!(
            upd.params,
            vec![
                Some("updated".into()),
                Some("(0,3)".into()),
                None,
                Some("{\"k\":1}".into()),
            ]
        );

        let missing_guard = build_delete_statement(
            &meta,
            &PgDeleteRowInput {
                identity: PgRowIdentity::Ctid {
                    ctid: "(0,3)".into(),
                },
                expected_cells: HashMap::new(),
            },
        )
        .unwrap_err();
        assert_eq!(missing_guard.kind, ErrorKind::Validation);
        assert!(!missing_guard.disconnected);
    }

    #[test]
    fn table_data_limit_filters_and_sort_builders_validate_and_parameterize() {
        assert_eq!(clamp_table_data_limit(None), 100);
        assert_eq!(clamp_table_data_limit(Some(0)), 1);
        assert_eq!(clamp_table_data_limit(Some(250)), 250);
        assert_eq!(clamp_table_data_limit(Some(5000)), 5000);
        assert_eq!(clamp_table_data_limit(Some(99999)), 5000);

        let pk_meta = sample_pk_meta();
        let ctid_meta = sample_ctid_meta();

        let sqli = "100%_'; DROP TABLE \"order items\"; --";
        let (where_sql, params) = build_table_data_where_clause(
            &pk_meta.columns,
            Some(sqli),
            None,
            &[
                PgTableFilterInput {
                    column: "id".into(),
                    operator: PgFilterOperator::Gte,
                    value: Some("10".into()),
                },
                PgTableFilterInput {
                    column: "label".into(),
                    operator: PgFilterOperator::StartsWith,
                    value: Some("주문".into()),
                },
                PgTableFilterInput {
                    column: "label".into(),
                    operator: PgFilterOperator::EndsWith,
                    value: Some("완료".into()),
                },
                PgTableFilterInput {
                    column: "computed".into(),
                    operator: PgFilterOperator::IsNotNull,
                    value: None,
                },
            ],
        )
        .unwrap();
        assert!(!where_sql.contains("DROP TABLE"));
        assert!(where_sql.contains("_dbgate_t.\"id\"::text ILIKE $1 ESCAPE '\\'"));
        assert!(where_sql.contains("_dbgate_t.\"label\" ILIKE $1 ESCAPE '\\'"));
        assert!(where_sql.contains("_dbgate_t.\"id\" >= CAST($2::text AS integer)"));
        assert!(where_sql.contains("_dbgate_t.\"label\" ILIKE $3 ESCAPE '\\'"));
        assert!(where_sql.contains("_dbgate_t.\"label\" ILIKE $4 ESCAPE '\\'"));
        assert!(where_sql.contains("_dbgate_t.\"computed\" IS NOT NULL"));
        assert_eq!(
            params,
            vec![
                "%100\\%\\_'; DROP TABLE \"order items\"; --%",
                "10",
                "주문%",
                "%완료"
            ]
        );

        let (json_where, json_params) = build_table_data_where_clause(
            &ctid_meta.columns,
            None,
            None,
            &[
                PgTableFilterInput {
                    column: "payload".into(),
                    operator: PgFilterOperator::Equals,
                    value: Some("{\"a\":1}".into()),
                },
                PgTableFilterInput {
                    column: "note".into(),
                    operator: PgFilterOperator::IsNull,
                    value: None,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            json_where,
            " WHERE _dbgate_t.\"payload\"::text = $1::text AND _dbgate_t.\"note\" IS NULL"
        );
        assert_eq!(json_params, vec!["{\"a\":1}"]);

        assert_eq!(normalize_custom_where_clause("   ").unwrap(), None);
        assert_eq!(normalize_custom_where_clause("WHERE   ").unwrap(), None);
        assert_eq!(
            normalize_custom_where_clause("WHERE status = 'paid';").unwrap(),
            Some("status = 'paid'".into())
        );
        assert_eq!(
            normalize_custom_where_clause("where(id > 1 OR id < 0)").unwrap(),
            Some("(id > 1 OR id < 0)".into())
        );
        assert_eq!(
            normalize_custom_where_clause("warehouse = 'A'").unwrap(),
            Some("warehouse = 'A'".into())
        );
        assert_eq!(
            normalize_custom_where_clause("memo = 'it''s; $1' AND note = $$a; $2$$").unwrap(),
            Some("memo = 'it''s; $1' AND note = $$a; $2$$".into())
        );
        assert_eq!(
            normalize_custom_where_clause("status = 'paid'; -- trailing comment").unwrap(),
            Some("status = 'paid'".into())
        );
        assert_eq!(
            normalize_custom_where_clause("status = 'paid'; DROP TABLE orders")
                .unwrap_err()
                .kind,
            ErrorKind::Validation
        );
        assert_eq!(
            normalize_custom_where_clause("id = $1").unwrap_err().kind,
            ErrorKind::Validation
        );

        let (custom_where, custom_params) = build_table_data_where_clause(
            &pk_meta.columns,
            Some("abc"),
            Some("WHERE id >= 10 OR label = 'x' -- keep comment safe"),
            &[],
        )
        .unwrap();
        assert!(custom_where.contains("ILIKE $1"));
        assert!(custom_where.contains("AND (id >= 10 OR label = 'x' -- keep comment safe\n)"));
        assert_eq!(custom_params, vec!["%abc%"]);
        let bad_col = build_table_data_where_clause(
            &pk_meta.columns,
            None,
            None,
            &[PgTableFilterInput {
                column: "nonexistent".into(),
                operator: PgFilterOperator::Equals,
                value: Some("1".into()),
            }],
        )
        .unwrap_err();
        assert_eq!(bad_col.kind, ErrorKind::Validation);
        assert!(!bad_col.disconnected);

        let missing_val = build_table_data_where_clause(
            &pk_meta.columns,
            None,
            None,
            &[PgTableFilterInput {
                column: "id".into(),
                operator: PgFilterOperator::Equals,
                value: None,
            }],
        )
        .unwrap_err();
        assert_eq!(missing_val.kind, ErrorKind::Validation);

        let pk_sort = build_table_data_order_clause(
            &pk_meta,
            &[PgTableSortInput {
                column: "label".into(),
                direction: PgSortDirection::Desc,
            }],
            false,
        )
        .unwrap();
        assert_eq!(
            pk_sort,
            " ORDER BY _dbgate_t.\"label\" DESC NULLS LAST, _dbgate_t.\"id\""
        );

        let pk_sort_self = build_table_data_order_clause(
            &pk_meta,
            &[PgTableSortInput {
                column: "id".into(),
                direction: PgSortDirection::Desc,
            }],
            false,
        )
        .unwrap();
        assert_eq!(pk_sort_self, " ORDER BY _dbgate_t.\"id\" DESC NULLS LAST");

        let json_sort = build_table_data_order_clause(
            &ctid_meta,
            &[PgTableSortInput {
                column: "payload".into(),
                direction: PgSortDirection::Asc,
            }],
            false,
        )
        .unwrap();
        assert_eq!(
            json_sort,
            " ORDER BY _dbgate_t.\"payload\"::text ASC NULLS LAST, _dbgate_t.ctid"
        );

        let bad_sort = build_table_data_order_clause(
            &pk_meta,
            &[PgTableSortInput {
                column: "id; DROP TABLE x".into(),
                direction: PgSortDirection::Asc,
            }],
            false,
        )
        .unwrap_err();
        assert_eq!(bad_sort.kind, ErrorKind::Validation);
    }

    #[test]
    fn multi_column_sort_preserves_priority_deduplicates_and_appends_tie_breaker() {
        let pk_meta = sample_pk_meta();
        let ctid_meta = sample_ctid_meta();

        assert_eq!(
            build_table_data_order_clause(&pk_meta, &[], false).unwrap(),
            " ORDER BY _dbgate_t.\"id\""
        );
        assert_eq!(
            build_table_data_order_clause(&pk_meta, &[], true).unwrap(),
            ""
        );
        assert_eq!(
            build_table_data_order_clause(&ctid_meta, &[], false).unwrap(),
            ""
        );
        assert_eq!(
            build_table_data_order_clause(&ctid_meta, &[], true).unwrap(),
            ""
        );
        let mut part_pk_meta = sample_pk_meta();
        part_pk_meta.is_partitioned = true;
        assert_eq!(
            build_table_data_order_clause(&part_pk_meta, &[], false).unwrap(),
            ""
        );
        let mut comp_pk_meta = sample_pk_meta();
        comp_pk_meta.primary_key_columns = vec!["label".into(), "id".into()];
        assert_eq!(
            build_table_data_order_clause(&comp_pk_meta, &[], false).unwrap(),
            ""
        );

        let two_col = build_table_data_order_clause(
            &pk_meta,
            &[
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Desc,
                },
                PgTableSortInput {
                    column: "computed".into(),
                    direction: PgSortDirection::Asc,
                },
            ],
            true,
        )
        .unwrap();
        assert_eq!(
            two_col,
            " ORDER BY _dbgate_t.\"label\" DESC NULLS LAST, _dbgate_t.\"computed\" ASC NULLS LAST, _dbgate_t.\"id\""
        );

        let three_col_with_pk = build_table_data_order_clause(
            &pk_meta,
            &[
                PgTableSortInput {
                    column: "computed".into(),
                    direction: PgSortDirection::Desc,
                },
                PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Desc,
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            three_col_with_pk,
            " ORDER BY _dbgate_t.\"computed\" DESC NULLS LAST, _dbgate_t.\"id\" ASC NULLS LAST, _dbgate_t.\"label\" DESC NULLS LAST"
        );

        let deduped = build_table_data_order_clause(
            &pk_meta,
            &[
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Desc,
                },
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "computed".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "computed".into(),
                    direction: PgSortDirection::Desc,
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            deduped,
            " ORDER BY _dbgate_t.\"label\" DESC NULLS LAST, _dbgate_t.\"computed\" ASC NULLS LAST, _dbgate_t.\"id\""
        );

        let comp_sort = build_table_data_order_clause(
            &comp_pk_meta,
            &[
                PgTableSortInput {
                    column: "computed".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Desc,
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            comp_sort,
            " ORDER BY _dbgate_t.\"computed\" ASC NULLS LAST, _dbgate_t.\"label\" DESC NULLS LAST, _dbgate_t.\"id\""
        );

        let ctid_multi = build_table_data_order_clause(
            &ctid_meta,
            &[
                PgTableSortInput {
                    column: "note".into(),
                    direction: PgSortDirection::Desc,
                },
                PgTableSortInput {
                    column: "payload".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "note".into(),
                    direction: PgSortDirection::Asc,
                },
            ],
            true,
        )
        .unwrap();
        assert_eq!(
            ctid_multi,
            " ORDER BY _dbgate_t.\"note\" DESC NULLS LAST, _dbgate_t.\"payload\"::text ASC NULLS LAST, _dbgate_t.ctid"
        );

        let mut view_meta = sample_pk_meta();
        view_meta.kind = "view".into();
        view_meta.identity_mode = PgIdentityMode::None;
        view_meta.primary_key_columns.clear();
        assert_eq!(
            build_table_data_order_clause(&view_meta, &[], false).unwrap(),
            ""
        );
        let view_multi = build_table_data_order_clause(
            &view_meta,
            &[
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "id".into(),
                    direction: PgSortDirection::Desc,
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            view_multi,
            " ORDER BY _dbgate_t.\"label\" ASC NULLS LAST, _dbgate_t.\"id\" DESC NULLS LAST"
        );

        let bad_multi = build_table_data_order_clause(
            &pk_meta,
            &[
                PgTableSortInput {
                    column: "label".into(),
                    direction: PgSortDirection::Asc,
                },
                PgTableSortInput {
                    column: "missing_col".into(),
                    direction: PgSortDirection::Desc,
                },
            ],
            false,
        )
        .unwrap_err();
        assert_eq!(bad_multi.kind, ErrorKind::Validation);
        assert!(!bad_multi.disconnected);
    }

    #[test]
    fn default_order_clause_omits_sort_for_ctid_composite_pk_filtered_and_partitioned_tables() {
        let pk_meta = sample_pk_meta();
        assert_eq!(
            build_table_data_order_clause(&pk_meta, &[], false).unwrap(),
            " ORDER BY _dbgate_t.\"id\""
        );
        assert_eq!(
            build_table_data_order_clause(&pk_meta, &[], true).unwrap(),
            ""
        );

        let mut partitioned_meta = sample_pk_meta();
        partitioned_meta.is_partitioned = true;
        assert_eq!(
            build_table_data_order_clause(&partitioned_meta, &[], false).unwrap(),
            ""
        );

        let mut composite_pk_meta = sample_pk_meta();
        composite_pk_meta.primary_key_columns = vec!["id".into(), "label".into()];
        assert_eq!(
            build_table_data_order_clause(&composite_pk_meta, &[], false).unwrap(),
            ""
        );

        let ctid_meta = sample_ctid_meta();
        assert_eq!(
            build_table_data_order_clause(&ctid_meta, &[], false).unwrap(),
            ""
        );
    }

    #[test]
    fn where_clause_rejects_unknown_expected_cells_column_names() {
        let pk_meta = sample_pk_meta();
        let col_map: HashMap<&str, &PgColumnMeta> = pk_meta
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        let mut expected = HashMap::new();
        expected.insert("nonexistent_col".into(), Some("val".into()));
        let mut params = Vec::new();
        let err = build_where_clause(
            &pk_meta,
            &col_map,
            &PgRowIdentity::PrimaryKey {
                values: vec!["1".into()],
            },
            &expected,
            &mut params,
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(!err.disconnected);
    }

    #[test]
    #[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
    fn live_pg_ddl_and_data_editing() {
        use crate::postgres::{open, PostgresConnectInput};

        crate::block_on(async {
            let base_url = std::env::var("DBGATE_TEST_URL")
                .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:5432/postgres");
            let mut url = url::Url::parse(&base_url).unwrap();
            url.set_query(Some("sslmode=require"));
            let db = open(&PostgresConnectInput::Uri {
                uri: url.to_string(),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .expect("PG connect for DDL/editing live test should succeed");

            db.execute(
                r#"DROP SCHEMA IF EXISTS dbgate_ddl_edit_test CASCADE;
                   CREATE SCHEMA dbgate_ddl_edit_test;

                   CREATE TABLE dbgate_ddl_edit_test."order items" (
                     id integer PRIMARY KEY,
                     label text DEFAULT '기본값',
                     big_id bigint NOT NULL,
                     meta jsonb,
                     upper_label text GENERATED ALWAYS AS (upper(coalesce(label, ''))) STORED
                   );
                   CREATE INDEX idx_order_items_label ON dbgate_ddl_edit_test."order items" (label);
                   COMMENT ON TABLE dbgate_ddl_edit_test."order items" IS '주문 항목 테스트';
                   COMMENT ON COLUMN dbgate_ddl_edit_test."order items".label IS '항목 이름';
                   INSERT INTO dbgate_ddl_edit_test."order items" (id, label, big_id, meta) VALUES
                     (1, '첫 번째', 9007199254740993, '{"ok":true}'::jsonb),
                     (2, NULL, -9007199254740993, NULL);

                   CREATE TABLE dbgate_ddl_edit_test.no_pk_log (
                     payload json,
                     note text
                   );
                   INSERT INTO dbgate_ddl_edit_test.no_pk_log VALUES
                     ('{"seq":1}'::json, 'alpha'),
                     ('{"seq":2}'::json, NULL);

                   CREATE VIEW dbgate_ddl_edit_test.order_items_view AS
                     SELECT id, label, big_id FROM dbgate_ddl_edit_test."order items";

                   CREATE MATERIALIZED VIEW dbgate_ddl_edit_test.order_items_mv AS
                     SELECT id, label FROM dbgate_ddl_edit_test."order items";
                   CREATE INDEX idx_mv_id ON dbgate_ddl_edit_test.order_items_mv (id);"#,
            )
            .await
            .unwrap();

            let tbl_ddl = db
                .get_ddl("dbgate_ddl_edit_test", "order items")
                .await
                .unwrap();
            assert_eq!(tbl_ddl.kind, "table");
            assert!(tbl_ddl
                .ddl
                .contains("CREATE TABLE \"dbgate_ddl_edit_test\".\"order items\""));
            assert!(tbl_ddl.ddl.contains("GENERATED ALWAYS AS"));
            assert!(tbl_ddl.ddl.contains("STORED"));
            assert!(tbl_ddl.ddl.contains("PRIMARY KEY"));
            assert!(tbl_ddl.ddl.contains("idx_order_items_label"));
            assert!(tbl_ddl.ddl.contains("COMMENT ON TABLE"));
            assert!(tbl_ddl.ddl.contains("COMMENT ON COLUMN"));

            let view_ddl = db
                .get_ddl("dbgate_ddl_edit_test", "order_items_view")
                .await
                .unwrap();
            assert_eq!(view_ddl.kind, "view");
            assert!(view_ddl
                .ddl
                .starts_with("CREATE OR REPLACE VIEW \"dbgate_ddl_edit_test\".\"order_items_view\" AS\n"));

            let mv_ddl = db
                .get_ddl("dbgate_ddl_edit_test", "order_items_mv")
                .await
                .unwrap();
            assert_eq!(mv_ddl.kind, "materialized_view");
            assert!(mv_ddl.ddl.contains("CREATE MATERIALIZED VIEW"));
            assert!(mv_ddl.ddl.contains("idx_mv_id"));

            let missing_ddl = db
                .get_ddl("dbgate_ddl_edit_test", "does_not_exist")
                .await
                .unwrap_err();
            assert_eq!(missing_ddl.kind, ErrorKind::Validation);
            assert!(!missing_ddl.disconnected);

            let default_opts = PgTableDataQueryOptions::default();
            let pk_data = db
                .load_table_data("dbgate_ddl_edit_test", "order items", &default_opts)
                .await
                .unwrap();
            assert!(pk_data.editable);
            assert_eq!(pk_data.limit, 100);
            assert_eq!(pk_data.identity_mode, PgIdentityMode::PrimaryKey);
            assert_eq!(pk_data.primary_key_columns, vec!["id"]);
            assert_eq!(pk_data.rows.len(), 2);
            let gen_col = pk_data
                .columns
                .iter()
                .find(|c| c.name == "upper_label")
                .unwrap();
            assert!(gen_col.is_generated);
            assert!(!gen_col.editable);

            let view_data = db
                .load_table_data("dbgate_ddl_edit_test", "order_items_view", &default_opts)
                .await
                .unwrap();
            assert!(!view_data.editable);
            assert_eq!(view_data.identity_mode, PgIdentityMode::None);
            assert!(view_data.read_only_reason.is_some());
            assert_eq!(view_data.rows[0].row_id, "row:0");
            assert_eq!(view_data.rows[1].row_id, "row:1");

            let pk_asc = db
                .load_table_data(
                    "dbgate_ddl_edit_test",
                    "order items",
                    &PgTableDataQueryOptions {
                        sort: vec![PgTableSortInput {
                            column: "id".into(),
                            direction: PgSortDirection::Asc,
                        }],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let pk_desc = db
                .load_table_data(
                    "dbgate_ddl_edit_test",
                    "order items",
                    &PgTableDataQueryOptions {
                        sort: vec![PgTableSortInput {
                            column: "id".into(),
                            direction: PgSortDirection::Desc,
                        }],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(pk_asc.rows[0].row_id, "pk:1:1");
            assert_eq!(pk_asc.rows[1].row_id, "pk:1:2");
            assert_eq!(pk_desc.rows[0].row_id, pk_asc.rows[1].row_id);
            assert_eq!(pk_desc.rows[1].row_id, pk_asc.rows[0].row_id);

            let sqli = "'; DROP TABLE dbgate_ddl_edit_test.\"order items\"; --";
            let mut ins1 = HashMap::new();
            ins1.insert("id".into(), PgCellValue::Value { value: "3".into() });
            ins1.insert("label".into(), PgCellValue::Default);
            ins1.insert(
                "big_id".into(),
                PgCellValue::Value {
                    value: "9007199254740995".into(),
                },
            );
            ins1.insert("meta".into(), PgCellValue::Null);

            let mut ins2 = HashMap::new();
            ins2.insert("id".into(), PgCellValue::Value { value: "4".into() });
            ins2.insert(
                "label".into(),
                PgCellValue::Value {
                    value: sqli.into(),
                },
            );
            ins2.insert(
                "big_id".into(),
                PgCellValue::Value { value: "42".into() },
            );
            ins2.insert(
                "meta".into(),
                PgCellValue::Value {
                    value: "{\"sqli\":\"safe\"}".into(),
                },
            );

            let mut upd_changes = HashMap::new();
            upd_changes.insert("id".into(), PgCellValue::Value { value: "10".into() });
            upd_changes.insert("label".into(), PgCellValue::Value { value: "".into() });

            let applied = db
                .apply_table_changes(&PgTableChangesInput {
                    schema: "dbgate_ddl_edit_test".into(),
                    name: "order items".into(),
                    identity_mode: PgIdentityMode::PrimaryKey,
                    primary_key_columns: vec![],
                    inserts: vec![
                        PgInsertRowInput { values: ins1 },
                        PgInsertRowInput { values: ins2 },
                    ],
                    updates: vec![PgUpdateRowInput {
                        identity: PgRowIdentity::PrimaryKey {
                            values: vec!["1".into()],
                        },
                        expected_cells: HashMap::new(),
                        changes: upd_changes,
                    }],
                    deletes: vec![PgDeleteRowInput {
                        identity: PgRowIdentity::PrimaryKey {
                            values: vec!["2".into()],
                        },
                        expected_cells: HashMap::new(),
                    }],
                })
                .await
                .unwrap();
            assert_eq!(
                applied,
                PgApplyChangesResult {
                    inserted: 2,
                    updated: 1,
                    deleted: 1
                }
            );

            let after_pk = db
                .load_table_data("dbgate_ddl_edit_test", "order items", &default_opts)
                .await
                .unwrap();
            assert_eq!(after_pk.rows.len(), 3);
            assert_eq!(after_pk.rows[0].cells[0].as_deref(), Some("3"));
            assert_eq!(after_pk.rows[0].cells[1].as_deref(), Some("기본값"));
            assert_eq!(after_pk.rows[0].cells[3], None);
            assert_eq!(after_pk.rows[1].cells[0].as_deref(), Some("4"));
            assert_eq!(after_pk.rows[1].cells[1].as_deref(), Some(sqli));
            assert_eq!(after_pk.rows[2].cells[0].as_deref(), Some("10"));
            assert_eq!(after_pk.rows[2].cells[1].as_deref(), Some(""));

            let mut dup_ins = HashMap::new();
            dup_ins.insert("id".into(), PgCellValue::Value { value: "4".into() });
            dup_ins.insert("big_id".into(), PgCellValue::Value { value: "1".into() });
            let dup_err = db
                .apply_table_changes(&PgTableChangesInput {
                    schema: "dbgate_ddl_edit_test".into(),
                    name: "order items".into(),
                    identity_mode: PgIdentityMode::PrimaryKey,
                    primary_key_columns: vec![],
                    inserts: vec![PgInsertRowInput { values: dup_ins }],
                    updates: vec![],
                    deletes: vec![PgDeleteRowInput {
                        identity: PgRowIdentity::PrimaryKey {
                            values: vec!["3".into()],
                        },
                        expected_cells: HashMap::new(),
                    }],
                })
                .await
                .unwrap_err();
            assert_eq!(dup_err.kind, ErrorKind::Sql);
            assert_eq!(dup_err.code.as_deref(), Some("23505"));
            assert!(!dup_err.disconnected);
            assert_eq!(
                db.execute("SELECT count(*) FROM dbgate_ddl_edit_test.\"order items\" WHERE id = 3")
                    .await
                    .unwrap()
                    .rows[0][0]
                    .as_deref(),
                Some("1")
            );

            let ctid_data = db
                .load_table_data("dbgate_ddl_edit_test", "no_pk_log", &default_opts)
                .await
                .unwrap();
            assert!(ctid_data.editable);
            assert_eq!(ctid_data.identity_mode, PgIdentityMode::Ctid);
            assert_eq!(ctid_data.rows.len(), 2);
            assert!(ctid_data.rows[0].row_id.starts_with("ctid:"));
            assert!(ctid_data.rows[1].row_id.starts_with("ctid:"));
            assert_ne!(ctid_data.rows[0].row_id, ctid_data.rows[1].row_id);

            let row0_id = ctid_data.rows[0].identity.clone();
            let row1_id = ctid_data.rows[1].identity.clone();

            let mut stale_expected = HashMap::new();
            stale_expected.insert("note".into(), Some("WRONG_VALUE".into()));
            let mut stale_chg = HashMap::new();
            stale_chg.insert("note".into(), PgCellValue::Value { value: "nope".into() });
            let mut sentinel_ins = HashMap::new();
            sentinel_ins.insert("note".into(), PgCellValue::Value { value: "should_rollback".into() });
            let conflict = db
                .apply_table_changes(&PgTableChangesInput {
                    schema: "dbgate_ddl_edit_test".into(),
                    name: "no_pk_log".into(),
                    identity_mode: PgIdentityMode::Ctid,
                    primary_key_columns: vec![],
                    inserts: vec![PgInsertRowInput {
                        values: sentinel_ins,
                    }],
                    updates: vec![PgUpdateRowInput {
                        identity: row0_id.clone(),
                        expected_cells: stale_expected,
                        changes: stale_chg,
                    }],
                    deletes: vec![],
                })
                .await
                .unwrap_err();
            assert_eq!(conflict.kind, ErrorKind::Sql);
            assert!(!conflict.disconnected);
            assert_eq!(
                db.execute("SELECT count(*) FROM dbgate_ddl_edit_test.no_pk_log")
                    .await
                    .unwrap()
                    .rows[0][0]
                    .as_deref(),
                Some("2")
            );

            let mut row0_expected = HashMap::new();
            row0_expected.insert("payload".into(), ctid_data.rows[0].cells[0].clone());
            row0_expected.insert("note".into(), ctid_data.rows[0].cells[1].clone());
            let mut row0_changes = HashMap::new();
            row0_changes.insert("note".into(), PgCellValue::Value { value: "수정됨".into() });

            let mut row1_expected = HashMap::new();
            row1_expected.insert("payload".into(), ctid_data.rows[1].cells[0].clone());
            row1_expected.insert("note".into(), ctid_data.rows[1].cells[1].clone());

            let ctid_applied = db
                .apply_table_changes(&PgTableChangesInput {
                    schema: "dbgate_ddl_edit_test".into(),
                    name: "no_pk_log".into(),
                    identity_mode: PgIdentityMode::Ctid,
                    primary_key_columns: vec![],
                    inserts: vec![],
                    updates: vec![PgUpdateRowInput {
                        identity: row0_id,
                        expected_cells: row0_expected,
                        changes: row0_changes,
                    }],
                    deletes: vec![PgDeleteRowInput {
                        identity: row1_id,
                        expected_cells: row1_expected,
                    }],
                })
                .await
                .unwrap();
            assert_eq!(
                ctid_applied,
                PgApplyChangesResult {
                    inserted: 0,
                    updated: 1,
                    deleted: 1
                }
            );

            let after_ctid = db
                .load_table_data("dbgate_ddl_edit_test", "no_pk_log", &default_opts)
                .await
                .unwrap();
            assert_eq!(after_ctid.rows.len(), 1);
            assert_eq!(after_ctid.rows[0].cells[1].as_deref(), Some("수정됨"));

            let filtered = db
                .load_table_data(
                    "dbgate_ddl_edit_test",
                    "order items",
                    &PgTableDataQueryOptions {
                        limit: Some(1500),
                        quick_filter: Some("DROP TABLE".into()),
                        where_clause: None,
                        filters: vec![
                            PgTableFilterInput {
                                column: "id".into(),
                                operator: PgFilterOperator::Gte,
                                value: Some("4".into()),
                            },
                            PgTableFilterInput {
                                column: "meta".into(),
                                operator: PgFilterOperator::IsNotNull,
                                value: None,
                            },
                        ],
                        sort: vec![PgTableSortInput {
                            column: "id".into(),
                            direction: PgSortDirection::Desc,
                        }],
                    },
                )
                .await
                .unwrap();
            assert_eq!(filtered.limit, 1500);
            assert_eq!(filtered.rows.len(), 1);
            assert_eq!(filtered.rows[0].cells[0].as_deref(), Some("4"));

            let sorted_desc = db
                .load_table_data(
                    "dbgate_ddl_edit_test",
                    "order items",
                    &PgTableDataQueryOptions {
                        limit: Some(2),
                        quick_filter: None,
                        where_clause: None,
                        filters: vec![],
                        sort: vec![PgTableSortInput {
                            column: "id".into(),
                            direction: PgSortDirection::Desc,
                        }],
                    },
                )
                .await
                .unwrap();
            assert_eq!(sorted_desc.limit, 2);
            assert!(sorted_desc.truncated);
            assert_eq!(sorted_desc.truncation_reason, Some(TruncationReason::Rows));
            assert_eq!(sorted_desc.rows[0].cells[0].as_deref(), Some("10"));
            assert_eq!(sorted_desc.rows[1].cells[0].as_deref(), Some("4"));

            db.execute(
                r#"CREATE TABLE dbgate_ddl_edit_test.parent_comp (
                     tenant_id int NOT NULL,
                     code text NOT NULL,
                     PRIMARY KEY (code, tenant_id)
                   );
                   CREATE TABLE dbgate_ddl_edit_test.child_comp (
                     id int PRIMARY KEY,
                     p_tenant int NOT NULL,
                     p_code text NOT NULL,
                     parent_self_id int REFERENCES dbgate_ddl_edit_test.child_comp(id),
                     CONSTRAINT fk_child_parent_comp
                       FOREIGN KEY (p_code, p_tenant)
                       REFERENCES dbgate_ddl_edit_test.parent_comp (code, tenant_id)
                   );"#,
            )
            .await
            .unwrap();

            let parent_meta = db
                .load_table_data("dbgate_ddl_edit_test", "parent_comp", &default_opts)
                .await
                .unwrap();
            assert_eq!(parent_meta.foreign_keys.len(), 1);
            let inc_fk = &parent_meta.foreign_keys[0];
            assert_eq!(inc_fk.direction, PgForeignKeyDirection::Incoming);
            assert_eq!(inc_fk.constraint_name, "fk_child_parent_comp");
            assert_eq!(inc_fk.local_columns, vec!["code", "tenant_id"]);
            assert_eq!(inc_fk.target_schema, "dbgate_ddl_edit_test");
            assert_eq!(inc_fk.target_table, "child_comp");
            assert_eq!(inc_fk.target_columns, vec!["p_code", "p_tenant"]);

            let child_meta = db
                .load_table_data("dbgate_ddl_edit_test", "child_comp", &default_opts)
                .await
                .unwrap();
            assert!(child_meta
                .columns
                .iter()
                .find(|c| c.name == "p_code")
                .unwrap()
                .is_foreign_key);
            assert!(child_meta
                .columns
                .iter()
                .find(|c| c.name == "parent_self_id")
                .unwrap()
                .is_foreign_key);
            assert!(!child_meta
                .columns
                .iter()
                .find(|c| c.name == "id")
                .unwrap()
                .is_foreign_key);
            assert!(child_meta.foreign_keys.iter().any(|fk| {
                fk.direction == PgForeignKeyDirection::Outgoing
                    && fk.target_table == "parent_comp"
                    && fk.local_columns == vec!["p_code", "p_tenant"]
                    && fk.target_columns == vec!["code", "tenant_id"]
            }));
            assert!(child_meta.foreign_keys.iter().any(|fk| {
                fk.direction == PgForeignKeyDirection::Outgoing
                    && fk.target_table == "child_comp"
                    && fk.local_columns == vec!["parent_self_id"]
                    && fk.target_columns == vec!["id"]
            }));
            assert!(child_meta.foreign_keys.iter().any(|fk| {
                fk.direction == PgForeignKeyDirection::Incoming
                    && fk.target_table == "child_comp"
                    && fk.local_columns == vec!["id"]
                    && fk.target_columns == vec!["parent_self_id"]
            }));

            let rels = db.relations().await.unwrap();
            if rels
                .iter()
                .any(|r| r.schema == "public" && r.name == "order_notes")
                && rels
                    .iter()
                    .any(|r| r.schema == "analytics" && r.name == "order_audit")
            {
                let order_items = db
                    .load_table_data("public", "order items", &default_opts)
                    .await
                    .unwrap();
                assert!(order_items.foreign_keys.iter().any(|fk| {
                    fk.direction == PgForeignKeyDirection::Incoming
                        && fk.target_schema == "public"
                        && fk.target_table == "order_notes"
                        && fk.local_columns == vec!["id"]
                        && fk.target_columns == vec!["item_id"]
                }));
                assert!(order_items.foreign_keys.iter().any(|fk| {
                    fk.direction == PgForeignKeyDirection::Incoming
                        && fk.target_schema == "analytics"
                        && fk.target_table == "order_audit"
                        && fk.local_columns == vec!["id"]
                        && fk.target_columns == vec!["item_id"]
                }));

                let order_notes = db
                    .load_table_data("public", "order_notes", &default_opts)
                    .await
                    .unwrap();
                assert!(order_notes
                    .columns
                    .iter()
                    .find(|c| c.name == "item_id")
                    .unwrap()
                    .is_foreign_key);
                assert!(order_notes.foreign_keys.iter().any(|fk| {
                    fk.direction == PgForeignKeyDirection::Outgoing
                        && fk.target_schema == "public"
                        && fk.target_table == "order items"
                        && fk.local_columns == vec!["item_id"]
                        && fk.target_columns == vec!["id"]
                }));
            }

            db.execute("DROP SCHEMA IF EXISTS dbgate_ddl_edit_test CASCADE")
                .await
                .unwrap();
        });
    }

    #[test]
    fn normalize_custom_where_handles_multibyte_utf8_prefix_without_panic() {
        assert_eq!(
            normalize_custom_where_clause("\"이름\" = '홍길동'").unwrap(),
            Some("\"이름\" = '홍길동'".into())
        );
        assert_eq!(
            normalize_custom_where_clause("WHERE \"이름\" = '홍길동';").unwrap(),
            Some("\"이름\" = '홍길동'".into())
        );
        assert_eq!(
            normalize_custom_where_clause("한글열 = 1").unwrap(),
            Some("한글열 = 1".into())
        );
    }

    #[test]
    fn pk_update_and_delete_include_expected_cells_and_avoid_silent_varchar_truncation() {
        let meta = RelationMeta {
            schema: "public".into(),
            name: "items".into(),
            kind: "table".into(),
            is_partitioned: false,
            editable: true,
            identity_mode: PgIdentityMode::PrimaryKey,
            primary_key_columns: vec!["id".into()],
            serial_columns: Vec::new(),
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
                    name: "code".into(),
                    type_name: "character varying(3)".into(),
                    type_oid: 1043,
                    nullable: false,
                    has_default: false,
                    is_primary_key: false,
                    is_foreign_key: false,
                    is_generated: false,
                    is_identity: false,
                    editable: true,
                },
                PgColumnMeta {
                    name: "tags".into(),
                    type_name: "character varying(3)[]".into(),
                    type_oid: 1015,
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
        };

        let mut expected = HashMap::new();
        expected.insert("id".into(), Some("1".into()));
        expected.insert("code".into(), Some("abc".into()));
        let mut changes = HashMap::new();
        changes.insert("code".into(), PgCellValue::Value { value: "xyz".into() });
        changes.insert("tags".into(), PgCellValue::Value { value: "{a,b}".into() });

        let upd = build_update_statement(
            &meta,
            &PgUpdateRowInput {
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                expected_cells: expected.clone(),
                changes,
            },
        )
        .unwrap();
        assert!(
            upd.sql.contains("\"code\" = $1::text"),
            "bounded varchar must use assignment cast ($N::text) to prevent silent truncation: {}",
            upd.sql
        );
        assert!(
            upd.sql.contains("CAST($2::text AS character varying(3)[])"),
            "array type must keep explicit CAST: {}",
            upd.sql
        );
        assert!(
            upd.sql
                .contains("\"code\"::text IS NOT DISTINCT FROM $4::text"),
            "PK updates must verify expected_cells for optimistic concurrency: {}",
            upd.sql
        );

        let del = build_delete_statement(
            &meta,
            &PgDeleteRowInput {
                identity: PgRowIdentity::PrimaryKey {
                    values: vec!["1".into()],
                },
                expected_cells: expected,
            },
        )
        .unwrap();
        assert!(
            del.sql
                .contains("\"code\"::text IS NOT DISTINCT FROM $2::text"),
            "PK deletes must verify expected_cells: {}",
            del.sql
        );

        let mut ins_vals = HashMap::new();
        ins_vals.insert("id".into(), PgCellValue::Value { value: "2".into() });
        ins_vals.insert("code".into(), PgCellValue::Value { value: "abcd".into() });
        let ins = build_insert_statement(&meta, &PgInsertRowInput { values: ins_vals }).unwrap();
        assert!(
            ins.sql.contains("$1::text"),
            "bounded varchar insert must use assignment cast: {}",
            ins.sql
        );
        assert!(
            !ins.sql.contains("CAST($1::text AS character varying(3))"),
            "bounded varchar insert must not use truncating CAST: {}",
            ins.sql
        );
    }

    #[test]
    fn native_text_type_excludes_arrays_and_identity_options_format_non_defaults() {
        assert!(is_native_text_type("text"));
        assert!(is_native_text_type("character varying(10)"));
        assert!(!is_native_text_type("text[]"));
        assert!(!is_native_text_type("character varying(3)[]"));
        assert!(!is_native_text_type("varchar[]"));

        assert_eq!(
            format_identity_sequence_options(
                "integer",
                Some(1),
                Some(1),
                Some(1),
                Some(i32::MAX as i64),
                Some(1),
                Some(false),
            ),
            None
        );
        assert_eq!(
            format_identity_sequence_options(
                "integer",
                Some(20),
                Some(5),
                Some(10),
                Some(1000),
                Some(4),
                Some(true),
            ),
            Some("INCREMENT BY 5 MINVALUE 10 MAXVALUE 1000 START WITH 20 CACHE 4 CYCLE".into())
        );
    }
}
