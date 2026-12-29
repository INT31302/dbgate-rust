//! SQL language intelligence for `PgSqlEditorView`:
//! - Context-aware PostgreSQL autocomplete (keywords, built-in functions, schemas, tables, aliases, columns)
//! - Hover cards for schemas, relations, columns, aliases, and PostgreSQL functions
//! - Real-time SQL syntax diagnostics (deterministic lexical/structural + tree-sitter-sequel AST)
//!   merged with server-side execution error markers.

use crate::backend::{
    PgCatalogColumn, PgCatalogFunction, PgCatalogRelation, PgSchemaCatalog, SqlDiagnosticKind,
    SqlStatement, diagnose_sql_syntax, is_offset_in_comment_or_string,
    resolve_statement_at_cursor, split_sql_statements, strip_explain_prefix_offset,
};
use anyhow::Result;
use gpui::{App, Task, Window};
use gpui_component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_component::input::{CompletionProvider, HoverProvider, Rope, RopeExt as _};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    Documentation, Hover, HoverContents, MarkupContent, MarkupKind, Range as LspRange, TextEdit,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

pub type SharedPgCatalog = Rc<RefCell<Arc<PgSchemaCatalog>>>;

const MAX_COMPLETION_ITEMS: usize = 40;

#[derive(Debug, Clone, Copy)]
struct VersionedKeyword {
    text: &'static str,
    min_pg: u32,
}

#[derive(Debug, Clone, Copy)]
struct VersionedExplainOption {
    name: &'static str,
    insert: &'static str,
    min_pg: u32,
    desc: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct VersionedFunction {
    name: &'static str,
    sig: &'static str,
    desc: &'static str,
    min_pg: u32,
}

const STATEMENT_STARTER_KEYWORDS: &[VersionedKeyword] = &[
    VersionedKeyword { text: "SELECT", min_pg: 9 },
    VersionedKeyword { text: "WITH", min_pg: 9 },
    VersionedKeyword { text: "INSERT INTO", min_pg: 9 },
    VersionedKeyword { text: "UPDATE", min_pg: 9 },
    VersionedKeyword { text: "DELETE FROM", min_pg: 9 },
    VersionedKeyword { text: "MERGE INTO", min_pg: 15 },
    VersionedKeyword { text: "CREATE TABLE", min_pg: 9 },
    VersionedKeyword { text: "CREATE VIEW", min_pg: 9 },
    VersionedKeyword { text: "CREATE INDEX", min_pg: 9 },
    VersionedKeyword { text: "ALTER TABLE", min_pg: 9 },
    VersionedKeyword { text: "DROP TABLE", min_pg: 9 },
    VersionedKeyword { text: "EXPLAIN", min_pg: 9 },
    VersionedKeyword { text: "EXPLAIN ANALYZE", min_pg: 9 },
    VersionedKeyword { text: "EXPLAIN (ANALYZE, BUFFERS)", min_pg: 9 },
    VersionedKeyword { text: "EXPLAIN (FORMAT JSON)", min_pg: 9 },
    VersionedKeyword { text: "EXPLAIN (GENERIC_PLAN)", min_pg: 16 },
    VersionedKeyword { text: "EXPLAIN (ANALYZE, BUFFERS, MEMORY)", min_pg: 17 },
    VersionedKeyword { text: "BEGIN", min_pg: 9 },
    VersionedKeyword { text: "COMMIT", min_pg: 9 },
    VersionedKeyword { text: "ROLLBACK", min_pg: 9 },
    VersionedKeyword { text: "SHOW", min_pg: 9 },
    VersionedKeyword { text: "SET", min_pg: 9 },
    VersionedKeyword { text: "VALUES", min_pg: 9 },
    VersionedKeyword { text: "TABLE", min_pg: 9 },
    VersionedKeyword { text: "TRUNCATE", min_pg: 9 },
    VersionedKeyword { text: "VACUUM", min_pg: 9 },
];

const GENERAL_KEYWORDS: &[VersionedKeyword] = &[
    VersionedKeyword { text: "FROM", min_pg: 9 },
    VersionedKeyword { text: "WHERE", min_pg: 9 },
    VersionedKeyword { text: "AND", min_pg: 9 },
    VersionedKeyword { text: "OR", min_pg: 9 },
    VersionedKeyword { text: "AS", min_pg: 9 },
    VersionedKeyword { text: "ON", min_pg: 9 },
    VersionedKeyword { text: "IN", min_pg: 9 },
    VersionedKeyword { text: "NOT", min_pg: 9 },
    VersionedKeyword { text: "NOT IN", min_pg: 9 },
    VersionedKeyword { text: "IS NULL", min_pg: 9 },
    VersionedKeyword { text: "IS NOT NULL", min_pg: 9 },
    VersionedKeyword { text: "SELECT", min_pg: 9 },
    VersionedKeyword { text: "DISTINCT", min_pg: 9 },
    VersionedKeyword { text: "DISTINCT ON", min_pg: 9 },
    VersionedKeyword { text: "JOIN", min_pg: 9 },
    VersionedKeyword { text: "LEFT JOIN", min_pg: 9 },
    VersionedKeyword { text: "INNER JOIN", min_pg: 9 },
    VersionedKeyword { text: "RIGHT JOIN", min_pg: 9 },
    VersionedKeyword { text: "FULL OUTER JOIN", min_pg: 9 },
    VersionedKeyword { text: "CROSS JOIN", min_pg: 9 },
    VersionedKeyword { text: "GROUP BY", min_pg: 9 },
    VersionedKeyword { text: "ORDER BY", min_pg: 9 },
    VersionedKeyword { text: "HAVING", min_pg: 9 },
    VersionedKeyword { text: "LIMIT", min_pg: 9 },
    VersionedKeyword { text: "OFFSET", min_pg: 9 },
    VersionedKeyword { text: "DESC", min_pg: 9 },
    VersionedKeyword { text: "ASC", min_pg: 9 },
    VersionedKeyword { text: "CASE", min_pg: 9 },
    VersionedKeyword { text: "WHEN", min_pg: 9 },
    VersionedKeyword { text: "THEN", min_pg: 9 },
    VersionedKeyword { text: "ELSE", min_pg: 9 },
    VersionedKeyword { text: "END", min_pg: 9 },
    VersionedKeyword { text: "LIKE", min_pg: 9 },
    VersionedKeyword { text: "ILIKE", min_pg: 9 },
    VersionedKeyword { text: "BETWEEN", min_pg: 9 },
    VersionedKeyword { text: "EXISTS", min_pg: 9 },
    VersionedKeyword { text: "USING", min_pg: 9 },
    VersionedKeyword { text: "OVER", min_pg: 9 },
    VersionedKeyword { text: "PARTITION BY", min_pg: 9 },
    VersionedKeyword { text: "FILTER", min_pg: 9 },
    VersionedKeyword { text: "UNION", min_pg: 9 },
    VersionedKeyword { text: "UNION ALL", min_pg: 9 },
    VersionedKeyword { text: "INTERSECT", min_pg: 9 },
    VersionedKeyword { text: "EXCEPT", min_pg: 9 },
    VersionedKeyword { text: "NULL", min_pg: 9 },
    VersionedKeyword { text: "TRUE", min_pg: 9 },
    VersionedKeyword { text: "FALSE", min_pg: 9 },
    VersionedKeyword { text: "DEFAULT", min_pg: 9 },
    VersionedKeyword { text: "NULLS FIRST", min_pg: 9 },
    VersionedKeyword { text: "NULLS LAST", min_pg: 9 },
    VersionedKeyword { text: "NULLS NOT DISTINCT", min_pg: 15 },
    VersionedKeyword { text: "IS JSON", min_pg: 16 },
    VersionedKeyword { text: "LATERAL", min_pg: 9 },
    VersionedKeyword { text: "FETCH FIRST", min_pg: 9 },
    VersionedKeyword { text: "WITH TIES", min_pg: 13 },
    VersionedKeyword { text: "WITH", min_pg: 9 },
    VersionedKeyword { text: "RECURSIVE", min_pg: 9 },
    VersionedKeyword { text: "MATERIALIZED", min_pg: 12 },
    VersionedKeyword { text: "NOT MATERIALIZED", min_pg: 12 },
    VersionedKeyword { text: "SEARCH DEPTH FIRST", min_pg: 14 },
    VersionedKeyword { text: "SEARCH BREADTH FIRST", min_pg: 14 },
    VersionedKeyword { text: "CYCLE", min_pg: 14 },
    VersionedKeyword { text: "INSERT INTO", min_pg: 9 },
    VersionedKeyword { text: "VALUES", min_pg: 9 },
    VersionedKeyword { text: "UPDATE", min_pg: 9 },
    VersionedKeyword { text: "SET", min_pg: 9 },
    VersionedKeyword { text: "DELETE FROM", min_pg: 9 },
    VersionedKeyword { text: "MERGE INTO", min_pg: 15 },
    VersionedKeyword { text: "RETURNING", min_pg: 9 },
    VersionedKeyword { text: "RETURNING WITH (OLD AS old, NEW AS new)", min_pg: 18 },
    VersionedKeyword { text: "ON CONFLICT", min_pg: 9 },
    VersionedKeyword { text: "DO UPDATE SET", min_pg: 9 },
    VersionedKeyword { text: "DO NOTHING", min_pg: 9 },
    VersionedKeyword { text: "FOR UPDATE", min_pg: 9 },
    VersionedKeyword { text: "GENERATED ALWAYS AS", min_pg: 12 },
    VersionedKeyword { text: "JSON_ARRAY", min_pg: 16 },
    VersionedKeyword { text: "JSON_OBJECT", min_pg: 16 },
    VersionedKeyword { text: "JSON_TABLE", min_pg: 17 },
    VersionedKeyword { text: "EXPLAIN", min_pg: 9 },
];

const AFTER_RELATION_KEYWORDS: &[VersionedKeyword] = &[
    VersionedKeyword { text: "WHERE", min_pg: 9 },
    VersionedKeyword { text: "JOIN", min_pg: 9 },
    VersionedKeyword { text: "LEFT JOIN", min_pg: 9 },
    VersionedKeyword { text: "INNER JOIN", min_pg: 9 },
    VersionedKeyword { text: "RIGHT JOIN", min_pg: 9 },
    VersionedKeyword { text: "FULL OUTER JOIN", min_pg: 9 },
    VersionedKeyword { text: "CROSS JOIN", min_pg: 9 },
    VersionedKeyword { text: "ON", min_pg: 9 },
    VersionedKeyword { text: "USING", min_pg: 9 },
    VersionedKeyword { text: "GROUP BY", min_pg: 9 },
    VersionedKeyword { text: "HAVING", min_pg: 9 },
    VersionedKeyword { text: "ORDER BY", min_pg: 9 },
    VersionedKeyword { text: "LIMIT", min_pg: 9 },
    VersionedKeyword { text: "OFFSET", min_pg: 9 },
    VersionedKeyword { text: "AS", min_pg: 9 },
    VersionedKeyword { text: "SET", min_pg: 9 },
    VersionedKeyword { text: "VALUES", min_pg: 9 },
    VersionedKeyword { text: "RETURNING", min_pg: 9 },
    VersionedKeyword { text: "RETURNING WITH (OLD AS old, NEW AS new)", min_pg: 18 },
    VersionedKeyword { text: "ON CONFLICT", min_pg: 9 },
    VersionedKeyword { text: "DO UPDATE SET", min_pg: 9 },
    VersionedKeyword { text: "DO NOTHING", min_pg: 9 },
    VersionedKeyword { text: "UNION", min_pg: 9 },
    VersionedKeyword { text: "UNION ALL", min_pg: 9 },
    VersionedKeyword { text: "INTERSECT", min_pg: 9 },
    VersionedKeyword { text: "EXCEPT", min_pg: 9 },
    VersionedKeyword { text: "FETCH FIRST", min_pg: 9 },
    VersionedKeyword { text: "WITH TIES", min_pg: 13 },
    VersionedKeyword { text: "FOR UPDATE", min_pg: 9 },
];

const EXPLAIN_OPTIONS: &[VersionedExplainOption] = &[
    VersionedExplainOption {
        name: "ANALYZE",
        insert: "ANALYZE",
        min_pg: 9,
        desc: "쿼리를 실제 실행하고 실측 시간과 행 수를 출력합니다. / Executes the query and reports actual timings and row counts.",
    },
    VersionedExplainOption {
        name: "VERBOSE",
        insert: "VERBOSE",
        min_pg: 9,
        desc: "출력 컬럼·스키마 한정 이름 등 상세 실행 계획 정보를 포함합니다. / Displays additional plan details including output columns.",
    },
    VersionedExplainOption {
        name: "COSTS",
        insert: "COSTS",
        min_pg: 9,
        desc: "추정 시작/총 비용 및 예상 행 수 표시 여부를 지정합니다. / Includes estimated startup/total cost and rows.",
    },
    VersionedExplainOption {
        name: "BUFFERS",
        insert: "BUFFERS",
        min_pg: 9,
        desc: "Shared/Local/Temp 블록 히트·읽기 등 버퍼 사용량을 표시합니다. / Reports shared/local/temp buffer usage.",
    },
    VersionedExplainOption {
        name: "TIMING",
        insert: "TIMING",
        min_pg: 9,
        desc: "ANALYZE 시 노드별 실제 소요 시간 측정 여부를 지정합니다. / Includes per-node actual timing when ANALYZE is enabled.",
    },
    VersionedExplainOption {
        name: "SUMMARY",
        insert: "SUMMARY",
        min_pg: 10,
        desc: "계획 수립/실행 시간 요약 정보를 포함합니다. / Includes planning and execution summary information.",
    },
    VersionedExplainOption {
        name: "SETTINGS",
        insert: "SETTINGS",
        min_pg: 12,
        desc: "기본값과 다르게 설정된 쿼리 플래너 파라미터를 출력합니다. / Shows non-default planner configuration parameters (PG 12+).",
    },
    VersionedExplainOption {
        name: "WAL",
        insert: "WAL",
        min_pg: 13,
        desc: "ANALYZE 시 생성된 WAL 레코드/바이트 통계를 표시합니다. / Includes WAL generation statistics with ANALYZE (PG 13+).",
    },
    VersionedExplainOption {
        name: "GENERIC_PLAN",
        insert: "GENERIC_PLAN",
        min_pg: 16,
        desc: "바인드 파라미터($1 등)에 대한 제네릭 실행 계획을 표시합니다. / Displays a generic plan ignoring parameter values (PG 16+).",
    },
    VersionedExplainOption {
        name: "MEMORY",
        insert: "MEMORY",
        min_pg: 17,
        desc: "쿼리 플래닝 단계의 메모리 사용량을 출력합니다. / Reports planner memory consumption (PG 17+).",
    },
    VersionedExplainOption {
        name: "SERIALIZE",
        insert: "SERIALIZE TEXT",
        min_pg: 17,
        desc: "ANALYZE 시 결과 직렬화 비용을 포함합니다 (TEXT | BINARY | NONE). / Measures output serialization overhead (PG 17+).",
    },
    VersionedExplainOption {
        name: "FORMAT JSON",
        insert: "FORMAT JSON",
        min_pg: 9,
        desc: "실행 계획을 JSON 형식으로 출력합니다. / Outputs the plan in JSON format.",
    },
    VersionedExplainOption {
        name: "FORMAT TEXT",
        insert: "FORMAT TEXT",
        min_pg: 9,
        desc: "실행 계획을 기본 텍스트 형식으로 출력합니다. / Outputs the plan in plain text format.",
    },
    VersionedExplainOption {
        name: "FORMAT YAML",
        insert: "FORMAT YAML",
        min_pg: 9,
        desc: "실행 계획을 YAML 형식으로 출력합니다. / Outputs the plan in YAML format.",
    },
    VersionedExplainOption {
        name: "FORMAT XML",
        insert: "FORMAT XML",
        min_pg: 9,
        desc: "실행 계획을 XML 형식으로 출력합니다. / Outputs the plan in XML format.",
    },
];

const PG_FUNCTIONS: &[VersionedFunction] = &[
    VersionedFunction { name: "COUNT", sig: "COUNT(* | expr) -> bigint", desc: "집계 행 개수를 반환합니다. / Counts matching rows.", min_pg: 9 },
    VersionedFunction { name: "SUM", sig: "SUM(expr)", desc: "숫자 열의 합계를 계산합니다. / Sums numeric values.", min_pg: 9 },
    VersionedFunction { name: "AVG", sig: "AVG(expr)", desc: "평균값을 계산합니다. / Computes arithmetic mean.", min_pg: 9 },
    VersionedFunction { name: "MIN", sig: "MIN(expr)", desc: "최솟값을 반환합니다. / Returns minimum value.", min_pg: 9 },
    VersionedFunction { name: "MAX", sig: "MAX(expr)", desc: "최댓값을 반환합니다. / Returns maximum value.", min_pg: 9 },
    VersionedFunction { name: "ANY_VALUE", sig: "ANY_VALUE(expr)", desc: "그룹 내 임의의 NULL이 아닌 값을 반환합니다 (PG 16+). / Returns an arbitrary non-null value from the group (PG 16+).", min_pg: 16 },
    VersionedFunction { name: "COALESCE", sig: "COALESCE(val1, val2, ...)", desc: "NULL이 아닌 첫 번째 인수를 반환합니다. / Returns first non-NULL value.", min_pg: 9 },
    VersionedFunction { name: "NULLIF", sig: "NULLIF(val1, val2)", desc: "두 값이 같으면 NULL을 반환합니다. / Returns NULL when both arguments are equal.", min_pg: 9 },
    VersionedFunction { name: "GREATEST", sig: "GREATEST(val1, val2, ...)", desc: "인수 중 최댓값을 반환합니다. / Returns largest argument.", min_pg: 9 },
    VersionedFunction { name: "LEAST", sig: "LEAST(val1, val2, ...)", desc: "인수 중 최솟값을 반환합니다. / Returns smallest argument.", min_pg: 9 },
    VersionedFunction { name: "NOW", sig: "NOW() -> timestamptz", desc: "현재 트랜잭션 시작 시각을 반환합니다. / Current transaction timestamp.", min_pg: 9 },
    VersionedFunction { name: "CURRENT_TIMESTAMP", sig: "CURRENT_TIMESTAMP -> timestamptz", desc: "현재 날짜와 시각(타임존 포함)을 반환합니다. / Current timestamp with time zone.", min_pg: 9 },
    VersionedFunction { name: "CURRENT_DATE", sig: "CURRENT_DATE -> date", desc: "현재 날짜를 반환합니다. / Current date.", min_pg: 9 },
    VersionedFunction { name: "CURRENT_DATABASE", sig: "CURRENT_DATABASE() -> name", desc: "현재 연결된 데이터베이스 이름을 반환합니다. / Active database name.", min_pg: 9 },
    VersionedFunction { name: "CURRENT_USER", sig: "CURRENT_USER -> name", desc: "현재 세션 사용자 이름을 반환합니다. / Current user name.", min_pg: 9 },
    VersionedFunction { name: "VERSION", sig: "VERSION() -> text", desc: "PostgreSQL 서버 버전을 반환합니다. / PostgreSQL server version.", min_pg: 9 },
    VersionedFunction { name: "DATE_TRUNC", sig: "DATE_TRUNC(field, source) -> timestamp", desc: "날짜/시각을 지정 단위(day, hour 등)로 절사합니다. / Truncates timestamp to precision.", min_pg: 9 },
    VersionedFunction { name: "DATE_BIN", sig: "DATE_BIN(stride, source, origin) -> timestamp", desc: "타임스탬프를 지정 간격의 버킷으로 정렬합니다 (PG 14+). / Bins timestamp into intervals (PG 14+).", min_pg: 14 },
    VersionedFunction { name: "DATE_PART", sig: "DATE_PART(field, source) -> double", desc: "날짜/시각에서 특정 필드를 추출합니다. / Extracts subfield from date/time.", min_pg: 9 },
    VersionedFunction { name: "EXTRACT", sig: "EXTRACT(field FROM source) -> numeric", desc: "날짜/시각에서 연·월·일 등을 추출합니다. / Extracts date/time subfield.", min_pg: 9 },
    VersionedFunction { name: "TO_CHAR", sig: "TO_CHAR(value, format) -> text", desc: "숫자 또는 날짜를 지정 포맷 문자열로 변환합니다. / Formats value to text.", min_pg: 9 },
    VersionedFunction { name: "TO_DATE", sig: "TO_DATE(text, format) -> date", desc: "문자열을 날짜로 파싱합니다. / Parses text to date.", min_pg: 9 },
    VersionedFunction { name: "TO_TIMESTAMP", sig: "TO_TIMESTAMP(text, format) -> timestamptz", desc: "문자열을 타임스탬프로 파싱합니다. / Parses text to timestamp.", min_pg: 9 },
    VersionedFunction { name: "AGE", sig: "AGE(timestamp, timestamp) -> interval", desc: "두 시각의 차이를 interval로 반환합니다. / Interval between timestamps.", min_pg: 9 },
    VersionedFunction { name: "LOWER", sig: "LOWER(text) -> text", desc: "문자열을 소문자로 변환합니다. / Converts string to lower case.", min_pg: 9 },
    VersionedFunction { name: "UPPER", sig: "UPPER(text) -> text", desc: "문자열을 대문자로 변환합니다. / Converts string to upper case.", min_pg: 9 },
    VersionedFunction { name: "TRIM", sig: "TRIM([BOTH|LEADING|TRAILING] chars FROM text) -> text", desc: "양쪽 공백/문자를 제거합니다. / Trims characters from string.", min_pg: 9 },
    VersionedFunction { name: "LENGTH", sig: "LENGTH(text) -> int", desc: "문자열 길이를 반환합니다. / Returns character length.", min_pg: 9 },
    VersionedFunction { name: "SUBSTRING", sig: "SUBSTRING(text FROM start FOR count) -> text", desc: "부분 문자열을 추출합니다. / Extracts substring.", min_pg: 9 },
    VersionedFunction { name: "LEFT", sig: "LEFT(text, n) -> text", desc: "왼쪽에서 n글자를 반환합니다. / First n characters.", min_pg: 9 },
    VersionedFunction { name: "RIGHT", sig: "RIGHT(text, n) -> text", desc: "오른쪽에서 n글자를 반환합니다. / Last n characters.", min_pg: 9 },
    VersionedFunction { name: "REPLACE", sig: "REPLACE(text, from, to) -> text", desc: "문자열 내 패턴을 치환합니다. / Replaces all occurrences.", min_pg: 9 },
    VersionedFunction { name: "REGEXP_REPLACE", sig: "REGEXP_REPLACE(source, pattern, replacement [, flags]) -> text", desc: "정규식 치환을 수행합니다. / Replaces regex matches.", min_pg: 9 },
    VersionedFunction { name: "REGEXP_COUNT", sig: "REGEXP_COUNT(string, pattern [, start [, flags]]) -> int", desc: "정규식 일치 횟수를 반환합니다 (PG 15+). / Counts regex matches (PG 15+).", min_pg: 15 },
    VersionedFunction { name: "REGEXP_INSTR", sig: "REGEXP_INSTR(string, pattern [, start [, N [, endopt [, flags]]]]) -> int", desc: "정규식 일치 위치를 반환합니다 (PG 15+). / Returns position of regex match (PG 15+).", min_pg: 15 },
    VersionedFunction { name: "REGEXP_LIKE", sig: "REGEXP_LIKE(string, pattern [, flags]) -> boolean", desc: "정규식 일치 여부를 검사합니다 (PG 15+). / Tests whether string matches regex (PG 15+).", min_pg: 15 },
    VersionedFunction { name: "REGEXP_SUBSTR", sig: "REGEXP_SUBSTR(string, pattern [, start [, N [, flags]]]) -> text", desc: "정규식에 일치하는 부분 문자열을 반환합니다 (PG 15+). / Extracts substring matching regex (PG 15+).", min_pg: 15 },
    VersionedFunction { name: "SPLIT_PART", sig: "SPLIT_PART(text, delimiter, field) -> text", desc: "구분자로 나눈 n번째 항목을 반환합니다. / Splits string and returns nth field.", min_pg: 9 },
    VersionedFunction { name: "CONCAT", sig: "CONCAT(val1, val2, ...) -> text", desc: "NULL을 무시하고 문자열을 이어 붙입니다. / Concatenates values ignoring NULL.", min_pg: 9 },
    VersionedFunction { name: "CONCAT_WS", sig: "CONCAT_WS(sep, val1, ...) -> text", desc: "구분자로 문자열을 이어 붙입니다. / Concatenates values with separator.", min_pg: 9 },
    VersionedFunction { name: "STRING_AGG", sig: "STRING_AGG(expr, delimiter) -> text", desc: "그룹 내 문자열을 구분자로 합칩니다. / Aggregates strings with delimiter.", min_pg: 9 },
    VersionedFunction { name: "ARRAY_AGG", sig: "ARRAY_AGG(expr) -> array", desc: "그룹 내 값을 배열로 집계합니다. / Aggregates values into an array.", min_pg: 9 },
    VersionedFunction { name: "TRIM_ARRAY", sig: "TRIM_ARRAY(array, n) -> array", desc: "배열 끝에서 n개 요소를 제거합니다 (PG 14+). / Removes last n elements from array (PG 14+).", min_pg: 14 },
    VersionedFunction { name: "JSON_AGG", sig: "JSON_AGG(expr) -> json", desc: "값을 JSON 배열로 집계합니다. / Aggregates values as JSON array.", min_pg: 9 },
    VersionedFunction { name: "JSONB_AGG", sig: "JSONB_AGG(expr) -> jsonb", desc: "값을 JSONB 배열로 집계합니다. / Aggregates values as JSONB array.", min_pg: 9 },
    VersionedFunction { name: "JSONB_BUILD_OBJECT", sig: "JSONB_BUILD_OBJECT(key1, val1, ...) -> jsonb", desc: "키-값 쌍으로 JSONB 객체를 생성합니다. / Builds a JSONB object.", min_pg: 9 },
    VersionedFunction { name: "JSONB_EXTRACT_PATH_TEXT", sig: "JSONB_EXTRACT_PATH_TEXT(from_json, VARIADIC path) -> text", desc: "JSONB 경로의 텍스트 값을 추출합니다. / Extracts JSONB path as text.", min_pg: 9 },
    VersionedFunction { name: "JSONB_PRETTY", sig: "JSONB_PRETTY(jsonb) -> text", desc: "JSONB를 들여쓰기된 문자열로 포매팅합니다. / Pretty-prints JSONB.", min_pg: 9 },
    VersionedFunction { name: "JSONB_ARRAY_ELEMENTS", sig: "JSONB_ARRAY_ELEMENTS(jsonb) -> setof jsonb", desc: "JSONB 배열을 행으로 전개합니다. / Expands JSONB array to rows.", min_pg: 9 },
    VersionedFunction { name: "JSON_EXISTS", sig: "JSON_EXISTS(context_item, path_expression) -> boolean", desc: "SQL/JSON 경로 존재 여부를 검사합니다 (PG 17+). / Checks if SQL/JSON path matches (PG 17+).", min_pg: 17 },
    VersionedFunction { name: "JSON_QUERY", sig: "JSON_QUERY(context_item, path_expression) -> jsonb", desc: "SQL/JSON 경로의 JSON 값을 추출합니다 (PG 17+). / Extracts JSON value at path (PG 17+).", min_pg: 17 },
    VersionedFunction { name: "JSON_VALUE", sig: "JSON_VALUE(context_item, path_expression) -> text", desc: "SQL/JSON 경로의 스칼라 값을 추출합니다 (PG 17+). / Extracts scalar value at path (PG 17+).", min_pg: 17 },
    VersionedFunction { name: "JSON_TABLE", sig: "JSON_TABLE(context_item, path COLUMNS (...))", desc: "JSON 데이터를 관계형 테이블 행으로 변환합니다 (PG 17+). / Projects JSON into relational rows (PG 17+).", min_pg: 17 },
    VersionedFunction { name: "ROW_NUMBER", sig: "ROW_NUMBER() OVER (...) -> bigint", desc: "파티션 내 순번을 부여합니다. / Sequential row number within partition.", min_pg: 9 },
    VersionedFunction { name: "RANK", sig: "RANK() OVER (...) -> bigint", desc: "동점 건너뛰기 순위를 반환합니다. / Rank with gaps for ties.", min_pg: 9 },
    VersionedFunction { name: "DENSE_RANK", sig: "DENSE_RANK() OVER (...) -> bigint", desc: "동점 건너뛰기 없는 순위를 반환합니다. / Rank without gaps.", min_pg: 9 },
    VersionedFunction { name: "LAG", sig: "LAG(value [, offset [, default]]) OVER (...)", desc: "이전 행의 값을 참조합니다. / Value from a preceding row.", min_pg: 9 },
    VersionedFunction { name: "LEAD", sig: "LEAD(value [, offset [, default]]) OVER (...)", desc: "다음 행의 값을 참조합니다. / Value from a following row.", min_pg: 9 },
    VersionedFunction { name: "FIRST_VALUE", sig: "FIRST_VALUE(value) OVER (...)", desc: "윈도우 첫 행의 값을 반환합니다. / First value in window frame.", min_pg: 9 },
    VersionedFunction { name: "LAST_VALUE", sig: "LAST_VALUE(value) OVER (...)", desc: "윈도우 마지막 행의 값을 반환합니다. / Last value in window frame.", min_pg: 9 },
    VersionedFunction { name: "ROUND", sig: "ROUND(v [, s]) -> numeric", desc: "숫자를 반올림합니다. / Rounds to nearest integer or scale.", min_pg: 9 },
    VersionedFunction { name: "CEIL", sig: "CEIL(numeric) -> numeric", desc: "올림 정수를 반환합니다. / Smallest integer >= argument.", min_pg: 9 },
    VersionedFunction { name: "FLOOR", sig: "FLOOR(numeric) -> numeric", desc: "내림 정수를 반환합니다. / Largest integer <= argument.", min_pg: 9 },
    VersionedFunction { name: "ABS", sig: "ABS(numeric) -> numeric", desc: "절댓값을 반환합니다. / Absolute value.", min_pg: 9 },
    VersionedFunction { name: "RANDOM_NORMAL", sig: "RANDOM_NORMAL([mean [, stddev]]) -> double", desc: "정규분포 난수를 생성합니다 (PG 16+). / Generates normally distributed random number (PG 16+).", min_pg: 16 },
    VersionedFunction { name: "CAST", sig: "CAST(expr AS type)", desc: "식을 대상 데이터 타입으로 변환합니다. / Casts expression to type.", min_pg: 9 },
    VersionedFunction { name: "GENERATE_SERIES", sig: "GENERATE_SERIES(start, stop [, step])", desc: "연속 값 집합을 생성합니다. / Generates a series of values.", min_pg: 9 },
    VersionedFunction { name: "UNNEST", sig: "UNNEST(anyarray) -> setof anyelement", desc: "배열을 행 집합으로 전개합니다. / Expands an array to rows.", min_pg: 9 },
    VersionedFunction { name: "GEN_RANDOM_UUID", sig: "GEN_RANDOM_UUID() -> uuid", desc: "랜덤 UUIDv4를 생성합니다 (PG 13+ 기본 내장). / Generates a random UUIDv4 (built-in since PG 13).", min_pg: 13 },
    VersionedFunction { name: "UUIDV7", sig: "UUIDV7([shift]) -> uuid", desc: "시간순 정렬 RFC 9562 UUIDv7을 생성합니다 (PG 18+). / Generates timestamp-ordered UUIDv7 (PG 18+).", min_pg: 18 },
    VersionedFunction { name: "PG_INPUT_IS_VALID", sig: "PG_INPUT_IS_VALID(string, type) -> boolean", desc: "문자열이 지정 타입으로 파싱 가능한지 오류 없이 검사합니다 (PG 16+). / Tests whether string is valid for type without error (PG 16+).", min_pg: 16 },
    VersionedFunction { name: "PG_SIZE_PRETTY", sig: "PG_SIZE_PRETTY(bigint) -> text", desc: "바이트 크기를 읽기 쉬운 단위로 변환합니다. / Formats byte size.", min_pg: 9 },
    VersionedFunction { name: "PG_TOTAL_RELATION_SIZE", sig: "PG_TOTAL_RELATION_SIZE(regclass) -> bigint", desc: "테이블+인덱스 전체 바이트 크기를 반환합니다. / Total relation disk size.", min_pg: 9 },
    VersionedFunction { name: "PG_TYPEOF", sig: "PG_TYPEOF(any) -> regtype", desc: "식의 PostgreSQL 데이터 타입을 반환합니다. / Returns data type of expression.", min_pg: 9 },
];

fn pg_version_supports(min_pg: u32, server_major: Option<u32>) -> bool {
    server_major.is_none_or(|major| major >= min_pg)
}

fn catalog_has_function(catalog: &PgSchemaCatalog, name: &str) -> bool {
    catalog
        .functions
        .iter()
        .any(|f| f.name.eq_ignore_ascii_case(name))
}

fn format_catalog_fn_sig(f: &PgCatalogFunction) -> String {
    format!("{}({}) -> {}", f.name, f.args, f.return_type)
}

fn format_catalog_fn_doc(f: &PgCatalogFunction, server_badge: Option<&str>) -> String {
    let kind_label = if f.is_aggregate {
        "aggregate function"
    } else if f.is_window {
        "window function"
    } else if f.schema != "pg_catalog" {
        "extension / schema function"
    } else {
        "PostgreSQL function"
    };
    let ver_suffix = server_badge
        .map(|b| format!(" · {b}"))
        .unwrap_or_default();
    let curated_desc = PG_FUNCTIONS
        .iter()
        .find(|pf| pf.name.eq_ignore_ascii_case(&f.name))
        .map(|pf| format!("\n\n{}", pf.desc))
        .unwrap_or_default();
    format!(
        "`{}.{}({}) -> {}`\n\n*{kind_label}{ver_suffix}*{curated_desc}",
        f.schema, f.name, f.args, f.return_type
    )
}

const RESERVED_ALIAS_BLOCKLIST: &[&str] = &[
    "where",
    "on",
    "using",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "outer",
    "cross",
    "natural",
    "lateral",
    "group",
    "order",
    "having",
    "limit",
    "offset",
    "fetch",
    "for",
    "union",
    "intersect",
    "except",
    "set",
    "values",
    "returning",
    "into",
    "select",
    "from",
    "and",
    "or",
    "as",
    "window",
    "when",
    "then",
    "else",
    "end",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct TableRef {
    schema: Option<String>,
    schema_quoted: bool,
    table: String,
    table_quoted: bool,
    alias: Option<String>,
    alias_quoted: bool,
}

#[derive(Debug, Clone, Default)]
struct StatementScope {
    tables: Vec<TableRef>,
    ctes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompletionClause {
    Qualified(String, bool),
    ExplainOption,
    Relation,
    AfterRelation,
    ColumnOrExpr,
    StatementStart,
}

#[derive(Debug, Clone)]
struct CursorContext {
    clause: CompletionClause,
    prefix: String,
    replace_start: usize,
    scope: StatementScope,
    auto_column_space_ready: bool,
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' || !ch.is_ascii()
}

fn is_ascii_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn needs_pg_quoting(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0] == b'_';
    if !first_ok {
        return true;
    }
    !bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'$')
}

fn format_pg_ident(ident: &str) -> String {
    if needs_pg_quoting(ident) {
        format!("\"{}\"", ident.replace('"', "\"\""))
    } else {
        ident.to_owned()
    }
}

fn pg_ident_matches(catalog_name: &str, query_name: &str, query_quoted: bool) -> bool {
    if query_quoted {
        catalog_name == query_name
    } else {
        catalog_name == query_name.to_ascii_lowercase()
    }
}

#[derive(Debug, Clone)]
enum ScopeTok {
    Ident(String),
    QuotedIdent(String),
    Dot,
    Comma,
    Colon,
    LParen,
    RParen,
    Other,
}

impl ScopeTok {
    fn ident_parts(&self) -> Option<(&str, bool)> {
        match self {
            ScopeTok::Ident(w) => Some((w.as_str(), false)),
            ScopeTok::QuotedIdent(w) => Some((w.as_str(), true)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct SpanTok {
    kind: ScopeTok,
    start: usize,
    end: usize,
}

fn tokenize_with_spans(stmt: &str, base_offset: usize) -> Vec<SpanTok> {
    let bytes = stmt.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let b = bytes[pos];
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let mut depth = 0usize;
            while pos < bytes.len() {
                if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
                    depth = depth.saturating_sub(1);
                    pos += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            continue;
        }
        if b == b'\'' {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                if bytes[pos] == b'\'' {
                    if bytes.get(pos + 1) == Some(&b'\'') {
                        pos += 2;
                    } else {
                        pos += 1;
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            out.push(SpanTok {
                kind: ScopeTok::Other,
                start: base_offset + start,
                end: base_offset + pos,
            });
            continue;
        }
        if b == b'"' {
            let start = pos;
            pos += 1;
            let mut ident = String::new();
            while pos < bytes.len() {
                if bytes[pos] == b'"' {
                    if bytes.get(pos + 1) == Some(&b'"') {
                        ident.push('"');
                        pos += 2;
                    } else {
                        pos += 1;
                        break;
                    }
                } else if let Some(ch) = stmt[pos..].chars().next() {
                    ident.push(ch);
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            out.push(SpanTok {
                kind: ScopeTok::QuotedIdent(ident),
                start: base_offset + start,
                end: base_offset + pos,
            });
            continue;
        }
        if b == b'$' {
            let start = pos;
            let mut i = pos + 1;
            let mut valid = true;
            if i < bytes.len() && bytes[i] != b'$' {
                if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' || !bytes[i].is_ascii()) {
                    valid = false;
                } else {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'$' {
                        if !(bytes[i].is_ascii_alphanumeric()
                            || bytes[i] == b'_'
                            || !bytes[i].is_ascii())
                        {
                            valid = false;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            if valid && bytes.get(i) == Some(&b'$') {
                let delim = &stmt[pos..=i];
                if let Some(rel) = stmt[i + 1..].find(delim) {
                    pos = i + 1 + rel + delim.len();
                } else {
                    pos = bytes.len();
                }
                out.push(SpanTok {
                    kind: ScopeTok::Other,
                    start: base_offset + start,
                    end: base_offset + pos,
                });
                continue;
            }
        }
        match b {
            b'.' => {
                out.push(SpanTok {
                    kind: ScopeTok::Dot,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
            b',' => {
                out.push(SpanTok {
                    kind: ScopeTok::Comma,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
            b':' => {
                out.push(SpanTok {
                    kind: ScopeTok::Colon,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
            b'(' => {
                out.push(SpanTok {
                    kind: ScopeTok::LParen,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
            b')' => {
                out.push(SpanTok {
                    kind: ScopeTok::RParen,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
            _ if b.is_ascii_alphabetic() || b == b'_' || !b.is_ascii() => {
                let start = pos;
                while pos < bytes.len()
                    && (is_ascii_ident_byte(bytes[pos]) || !bytes[pos].is_ascii())
                {
                    pos += 1;
                }
                let word = &stmt[start..pos];
                if word.eq_ignore_ascii_case("e") && bytes.get(pos) == Some(&b'\'') {
                    pos += 1;
                    while pos < bytes.len() {
                        if bytes[pos] == b'\\' {
                            pos = (pos + 2).min(bytes.len());
                        } else if bytes[pos] == b'\'' {
                            if bytes.get(pos + 1) == Some(&b'\'') {
                                pos += 2;
                            } else {
                                pos += 1;
                                break;
                            }
                        } else {
                            pos += 1;
                        }
                    }
                    out.push(SpanTok {
                        kind: ScopeTok::Other,
                        start: base_offset + start,
                        end: base_offset + pos,
                    });
                } else {
                    out.push(SpanTok {
                        kind: ScopeTok::Ident(word.to_owned()),
                        start: base_offset + start,
                        end: base_offset + pos,
                    });
                }
            }
            _ => {
                out.push(SpanTok {
                    kind: ScopeTok::Other,
                    start: base_offset + pos,
                    end: base_offset + pos + 1,
                });
                pos += 1;
            }
        }
    }
    out
}

fn tokenize_scope(stmt: &str) -> Vec<ScopeTok> {
    tokenize_with_spans(stmt, 0)
        .into_iter()
        .map(|t| t.kind)
        .collect()
}

fn parse_table_ref(tokens: &[ScopeTok], mut i: usize) -> Option<(TableRef, usize)> {
    // Skip optional ONLY / LATERAL
    while let Some(ScopeTok::Ident(w)) = tokens.get(i) {
        let lo = w.to_ascii_lowercase();
        if lo == "only" || lo == "lateral" {
            i += 1;
        } else {
            break;
        }
    }
    let (first, first_quoted) = tokens.get(i)?.ident_parts()?;
    if !first_quoted && RESERVED_ALIAS_BLOCKLIST.contains(&first.to_ascii_lowercase().as_str()) {
        return None;
    }
    let first = first.to_owned();
    i += 1;

    let (schema, schema_quoted, table, table_quoted) = if matches!(tokens.get(i), Some(ScopeTok::Dot))
    {
        if let Some((second, second_quoted)) = tokens.get(i + 1).and_then(ScopeTok::ident_parts) {
            let second = second.to_owned();
            i += 2;
            (Some(first), first_quoted, second, second_quoted)
        } else {
            return None;
        }
    } else {
        (None, false, first, first_quoted)
    };

    // Optional `[AS] alias`
    let mut alias = None;
    let mut alias_quoted = false;
    if let Some((next, next_quoted)) = tokens.get(i).and_then(ScopeTok::ident_parts) {
        let lo = next.to_ascii_lowercase();
        if !next_quoted && lo == "as" {
            if let Some((a, a_quoted)) = tokens.get(i + 1).and_then(ScopeTok::ident_parts)
                && (a_quoted || !RESERVED_ALIAS_BLOCKLIST.contains(&a.to_ascii_lowercase().as_str()))
            {
                alias = Some(a.to_owned());
                alias_quoted = a_quoted;
                i += 2;
            }
        } else if next_quoted || !RESERVED_ALIAS_BLOCKLIST.contains(&lo.as_str()) {
            alias = Some(next.to_owned());
            alias_quoted = next_quoted;
            i += 1;
        }
    }

    Some((
        TableRef {
            schema,
            schema_quoted,
            table,
            table_quoted,
            alias,
            alias_quoted,
        },
        i,
    ))
}

fn extract_statement_scope(stmt: &str) -> StatementScope {
    let tokens = tokenize_scope(stmt);
    let mut scope = StatementScope::default();
    let mut i = 0usize;

    while i < tokens.len() {
        let ScopeTok::Ident(word) = &tokens[i] else {
            i += 1;
            continue;
        };
        let lo = word.to_ascii_lowercase();
        if lo == "with" {
            i += 1;
            if let Some(ScopeTok::Ident(w)) = tokens.get(i)
                && w.eq_ignore_ascii_case("recursive")
            {
                i += 1;
            }
            if let Some(ScopeTok::Ident(cte_name)) = tokens.get(i) {
                scope.ctes.push(cte_name.clone());
            }
            continue;
        }
        if matches!(lo.as_str(), "from" | "join" | "update" | "into") {
            let is_from = lo == "from";
            i += 1;
            if let Some((tref, next_i)) = parse_table_ref(&tokens, i) {
                scope.tables.push(tref);
                i = next_i;
                // Handle comma-separated FROM list (`FROM orders o, customers c`)
                while is_from && matches!(tokens.get(i), Some(ScopeTok::Comma)) {
                    i += 1;
                    if let Some((extra, next_j)) = parse_table_ref(&tokens, i) {
                        scope.tables.push(extra);
                        i = next_j;
                    } else {
                        break;
                    }
                }
                continue;
            }
        }
        i += 1;
    }

    scope
}

fn active_statement_slice(full: &str, offset: usize) -> &str {
    let stmts = split_sql_statements(full);
    if let Some(stmt) = resolve_statement_at_cursor(&stmts, full, offset) {
        return &full[stmt.range.clone()];
    }
    // Fall back to segment around cursor bounded by `;`
    let clamped = floor_char_boundary(full, offset);
    let start = full[..clamped].rfind(';').map_or(0, |p| p + 1);
    let end = full[clamped..]
        .find(';')
        .map_or(full.len(), |p| clamped + p);
    &full[start..end]
}

fn active_statement_start(full: &str, offset: usize) -> usize {
    let clamped = floor_char_boundary(full, offset);
    let stmts = split_sql_statements(full);
    if let Some(stmt) = resolve_statement_at_cursor(&stmts, full, clamped)
        && stmt.range.start <= clamped
    {
        return stmt.range.start;
    }
    // Otherwise start right after the last statement that ended before `clamped`.
    stmts
        .iter()
        .rev()
        .find(|s| s.range.end <= clamped)
        .map(|s| {
            // Advance past the terminating `;` if present before `clamped`.
            let tail = &full[s.range.end..clamped];
            match tail.find(';') {
                Some(semi) => s.range.end + semi + 1,
                None => s.range.end,
            }
        })
        .unwrap_or(0)
}

fn trailing_dot_qualifier(tokens: &[ScopeTok]) -> Option<(String, bool)> {
    if tokens.len() >= 2
        && matches!(tokens.last(), Some(ScopeTok::Dot))
        && let Some((q, quoted)) = tokens[tokens.len() - 2].ident_parts()
    {
        return Some((q.to_owned(), quoted));
    }
    None
}

fn analyze_cursor_context(full: &str, offset: usize) -> CursorContext {
    let clamped = floor_char_boundary(full, offset);
    let stmt_slice = active_statement_slice(full, clamped);
    let scope = extract_statement_scope(stmt_slice);

    let before = &full[..clamped];
    // Scan identifier prefix immediately before caret
    let mut replace_start = clamped;
    for (idx, ch) in before.char_indices().rev() {
        if is_ident_char(ch) {
            replace_start = idx;
        } else {
            break;
        }
    }
    let prefix = before[replace_start..clamped].to_owned();

    // Tokenize only the active statement before `replace_start` so SQL comments
    // (including `-- ... .` sentences ending with a period!) are skipped cleanly.
    let stmt_start = active_statement_start(full, clamped);
    let before_in_stmt = &full[stmt_start.min(replace_start)..replace_start];
    let prior_tokens = tokenize_scope(before_in_stmt);

    // Check if preceded by a real `.` token (`qualifier.prefix`)
    if let Some((q, quoted)) = trailing_dot_qualifier(&prior_tokens) {
        return CursorContext {
            clause: CompletionClause::Qualified(q, quoted),
            prefix,
            replace_start,
            scope,
            auto_column_space_ready: false,
        };
    }

    let clause = classify_clause(&prior_tokens);
    let auto_column_space_ready = match prior_tokens.last() {
        Some(ScopeTok::Ident(last)) => matches!(
            last.to_ascii_lowercase().as_str(),
            "where" | "on" | "and" | "or" | "set" | "having" | "by" | "select"
        ),
        Some(ScopeTok::Comma) => matches!(clause, CompletionClause::ColumnOrExpr),
        _ => false,
    };

    CursorContext {
        clause,
        prefix,
        replace_start,
        scope,
        auto_column_space_ready,
    }
}

/// Returns the `(replace_start_byte_offset, current_prefix)` for the identifier immediately
/// preceding `offset` (used when manually presenting completion items).
pub fn sql_completion_trigger_range(full: &str, offset: usize) -> (usize, String) {
    let clamped = floor_char_boundary(full, offset);
    let before = &full[..clamped];
    let mut replace_start = clamped;
    for (idx, ch) in before.char_indices().rev() {
        if is_ident_char(ch) {
            replace_start = idx;
        } else {
            break;
        }
    }
    (replace_start, before[replace_start..clamped].to_owned())
}

fn classify_clause(prior_tokens: &[ScopeTok]) -> CompletionClause {
    if prior_tokens.is_empty() {
        return CompletionClause::StatementStart;
    }

    // Detect `EXPLAIN ( ... <caret>` before the option list closes
    if let Some(ScopeTok::Ident(first)) = prior_tokens.first()
        && first.eq_ignore_ascii_case("explain")
        && matches!(prior_tokens.get(1), Some(ScopeTok::LParen))
    {
        let mut depth = 0i32;
        for tok in &prior_tokens[1..] {
            match tok {
                ScopeTok::LParen => depth += 1,
                ScopeTok::RParen => depth -= 1,
                _ => {}
            }
        }
        if depth > 0 {
            return CompletionClause::ExplainOption;
        }
    }

    // Immediate previous significant token
    if let Some(ScopeTok::Ident(last)) = prior_tokens.last() {
        let lo = last.to_ascii_lowercase();
        if matches!(
            lo.as_str(),
            "from" | "join" | "into" | "update" | "table" | "truncate" | "only" | "lateral"
        ) {
            return CompletionClause::Relation;
        }
        if matches!(lo.as_str(), "union" | "intersect" | "except") {
            return CompletionClause::StatementStart;
        }
    }

    // Walk backward to find the nearest governing clause keyword
    for tok in prior_tokens.iter().rev() {
        if let ScopeTok::Ident(w) = tok {
            let lo = w.to_ascii_lowercase();
            match lo.as_str() {
                "select" | "where" | "on" | "having" | "set" | "returning" | "by" | "when"
                | "then" | "else" | "and" | "or" => return CompletionClause::ColumnOrExpr,
                "from" | "join" | "into" | "update" | "truncate" => {
                    // Only stay in Relation if the last token was a comma (multi-table FROM)
                    if matches!(prior_tokens.last(), Some(ScopeTok::Comma)) {
                        return CompletionClause::Relation;
                    }
                    return CompletionClause::AfterRelation;
                }
                _ => {}
            }
        }
    }

    CompletionClause::StatementStart
}

fn score_match(candidate: &str, prefix_lower: &str) -> Option<u8> {
    let prefix_norm = prefix_lower.trim_matches('"');
    if prefix_norm.is_empty() {
        return Some(1);
    }
    let cand_lower = candidate.trim_matches('"').to_ascii_lowercase();
    if cand_lower == prefix_norm {
        Some(0)
    } else if cand_lower.starts_with(prefix_norm) {
        Some(1)
    } else if cand_lower.contains(&format!("_{prefix_norm}"))
        || cand_lower.contains(&format!(" {prefix_norm}"))
        || cand_lower.contains(&format!(".{prefix_norm}"))
    {
        Some(2)
    } else if cand_lower.contains(prefix_norm) {
        Some(3)
    } else {
        None
    }
}

fn format_column_detail(col: &PgCatalogColumn, owner: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(o) = owner {
        parts.push(o.to_string());
    }
    parts.push(col.type_name.clone());
    if col.is_primary_key {
        parts.push("PK".into());
    } else if !col.nullable {
        parts.push("NOT NULL".into());
    }
    parts.join(" · ")
}

fn resolve_table_ref<'a>(
    catalog: &'a PgSchemaCatalog,
    tref: &TableRef,
) -> Option<&'a PgCatalogRelation> {
    if let Some(ref schema) = tref.schema {
        catalog
            .relations
            .iter()
            .find(|r| {
                pg_ident_matches(&r.schema, schema, tref.schema_quoted)
                    && pg_ident_matches(&r.name, &tref.table, tref.table_quoted)
            })
            .or_else(|| {
                (!tref.table_quoted && !tref.schema_quoted).then(|| {
                    catalog.relations.iter().find(|r| {
                        r.schema.eq_ignore_ascii_case(schema)
                            && r.name.eq_ignore_ascii_case(&tref.table)
                    })
                })?
            })
    } else {
        catalog
            .relations
            .iter()
            .find(|r| {
                r.schema == "public" && pg_ident_matches(&r.name, &tref.table, tref.table_quoted)
            })
            .or_else(|| {
                catalog
                    .relations
                    .iter()
                    .find(|r| pg_ident_matches(&r.name, &tref.table, tref.table_quoted))
            })
            .or_else(|| {
                (!tref.table_quoted).then(|| {
                    catalog
                        .relations
                        .iter()
                        .find(|r| r.name.eq_ignore_ascii_case(&tref.table))
                })?
            })
    }
}

fn make_completion_item(
    label: String,
    insert: String,
    kind: CompletionItemKind,
    detail: String,
    doc: Option<String>,
    replace_range: LspRange,
    sort_key: String,
) -> CompletionItem {
    CompletionItem {
        label,
        kind: Some(kind),
        detail: Some(detail),
        documentation: doc.map(|d| {
            Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: d,
            })
        }),
        sort_text: Some(sort_key),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: replace_range,
            new_text: insert,
        })),
        ..Default::default()
    }
}

/// Computes ranked SQL completions for `full` at byte `offset` against `catalog`
/// (equivalent to a manual completion invocation such as `⌃+Space`).
pub fn compute_sql_completions(
    full: &str,
    rope: &Rope,
    offset: usize,
    catalog: &PgSchemaCatalog,
) -> Vec<CompletionItem> {
    compute_sql_completions_with_trigger(full, rope, offset, catalog, true)
}

/// Computes ranked SQL completions, distinguishing manual invocation (`is_manual = true`)
/// from automatic typing triggers (`is_manual = false`) so spaces, parentheses, and numeric
/// literals only open suggestions in relevant SQL clauses.
pub fn compute_sql_completions_with_trigger(
    full: &str,
    rope: &Rope,
    offset: usize,
    catalog: &PgSchemaCatalog,
    is_manual: bool,
) -> Vec<CompletionItem> {
    if is_offset_in_comment_or_string(full, offset) {
        return Vec::new();
    }
    let clamped = floor_char_boundary(full, offset);
    let ctx = analyze_cursor_context(full, clamped);

    if !is_manual {
        let before = &full[..clamped];
        let last_ch = before.chars().next_back();
        match last_ch {
            Some(' ') => {
                // Pressing space twice dismisses instead of nagging.
                if before.ends_with("  ") {
                    return Vec::new();
                }
                let allow_space_popup = match ctx.clause {
                    CompletionClause::Relation => {
                        !catalog.relations.is_empty()
                            || !ctx.scope.ctes.is_empty()
                            || !catalog.schemas.is_empty()
                    }
                    CompletionClause::ExplainOption => true,
                    CompletionClause::ColumnOrExpr => {
                        ctx.auto_column_space_ready && !ctx.scope.tables.is_empty()
                    }
                    CompletionClause::AfterRelation
                    | CompletionClause::StatementStart
                    | CompletionClause::Qualified(_, _) => false,
                };
                if !allow_space_popup {
                    return Vec::new();
                }
            }
            Some('(') => {
                if !matches!(ctx.clause, CompletionClause::ExplainOption) {
                    return Vec::new();
                }
            }
            _ => {
                // Don't auto-pop completions on pure numeric literals like `LIMIT 20` or `= 100`.
                if ctx
                    .prefix
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_digit)
                {
                    return Vec::new();
                }
            }
        }
    }

    let prefix_lower = ctx.prefix.to_ascii_lowercase();
    let replace_range = LspRange {
        start: rope.offset_to_position(ctx.replace_start),
        end: rope.offset_to_position(clamped),
    };
    let followed_by_ident = full[clamped..].chars().next().is_some_and(is_ident_char);

    let server_major = catalog.pg_major_version();
    let server_badge = catalog.version_badge();
    let kw_detail = server_badge
        .as_deref()
        .map(|b| format!("keyword · {b}"))
        .unwrap_or_else(|| "keyword".to_owned());

    let mut ranked: Vec<(u8, u8, usize, String, CompletionItem)> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut seq: usize = 0;

    let mut push_item = |group_prio: u8,
                         preserve_order: bool,
                         label: String,
                         insert: String,
                         kind: CompletionItemKind,
                         detail: String,
                         doc: Option<String>| {
        let Some(match_score) = score_match(&label, &prefix_lower) else {
            return;
        };
        let dedup_label = match kind {
            CompletionItemKind::STRUCT
            | CompletionItemKind::FIELD
            | CompletionItemKind::MODULE
            | CompletionItemKind::VARIABLE => label.clone(),
            _ => label.to_ascii_lowercase(),
        };
        let dedup_key = (dedup_label, detail.clone());
        if !seen.insert(dedup_key) {
            return;
        }
        let order_rank = if preserve_order {
            let r = seq;
            seq += 1;
            r
        } else {
            usize::MAX
        };
        let sort_key = format!(
            "{group_prio:02}-{match_score:02}-{order_rank:06}-{}",
            label.to_ascii_lowercase()
        );
        let final_insert = if followed_by_ident
            && kind == CompletionItemKind::KEYWORD
            && !insert.ends_with(' ')
        {
            format!("{insert} ")
        } else {
            insert
        };
        let item = make_completion_item(
            label.clone(),
            final_insert,
            kind,
            detail,
            doc,
            replace_range,
            sort_key,
        );
        ranked.push((
            group_prio,
            match_score,
            order_rank,
            label.to_ascii_lowercase(),
            item,
        ));
    };

    let mut seen_fn_names: HashSet<String> = HashSet::new();
    let mut seen_kw_words: HashSet<String> = HashSet::new();

    match &ctx.clause {
        CompletionClause::ExplainOption => {
            for opt in EXPLAIN_OPTIONS {
                if !pg_version_supports(opt.min_pg, server_major) {
                    continue;
                }
                let detail = if opt.min_pg > 9 {
                    format!("EXPLAIN option · PG {}+", opt.min_pg)
                } else {
                    "EXPLAIN option".to_owned()
                };
                push_item(
                    0,
                    true,
                    opt.name.to_owned(),
                    opt.insert.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    Some(format!("`{}`\n\n{}", opt.name, opt.desc)),
                );
            }
        }
        CompletionClause::Qualified(qualifier, qualifier_quoted) => {
            // 1. Check aliases / table refs in current statement (preserve table column order!)
            let mut matched_scope_rel = false;
            for tref in &ctx.scope.tables {
                let matches_alias = tref.alias.as_deref().is_some_and(|a| {
                    pg_ident_matches(a, qualifier, *qualifier_quoted)
                });
                let matches_table = pg_ident_matches(&tref.table, qualifier, *qualifier_quoted);
                if (matches_alias || matches_table)
                    && let Some(rel) = resolve_table_ref(catalog, tref)
                {
                    matched_scope_rel = true;
                    for col in &rel.columns {
                        let detail = format_column_detail(col, None);
                        let doc = Some(format!(
                            "`{}.{}.{}` — `{}`{}",
                            rel.schema,
                            rel.name,
                            col.name,
                            col.type_name,
                            if col.is_primary_key { " (PK)" } else { "" }
                        ));
                        let ident = format_pg_ident(&col.name);
                        push_item(
                            0,
                            true,
                            ident.clone(),
                            ident,
                            CompletionItemKind::FIELD,
                            detail,
                            doc,
                        );
                    }
                }
            }

            // 2. Check schema names in catalog (`public.orders`, `analytics.cohort_retention`)
            let mut matched_schema = false;
            for rel in &catalog.relations {
                if pg_ident_matches(&rel.schema, qualifier, *qualifier_quoted) {
                    matched_schema = true;
                    let ident = format_pg_ident(&rel.name);
                    push_item(
                        1,
                        false,
                        ident.clone(),
                        ident,
                        CompletionItemKind::STRUCT,
                        format!("{} ({} cols)", rel.kind, rel.columns.len()),
                        None,
                    );
                }
            }

            // 2b. Schema-qualified server functions (`pg_catalog.uuidv7`, `public.similarity`, etc.)
            for func in &catalog.functions {
                if pg_ident_matches(&func.schema, qualifier, *qualifier_quoted) {
                    matched_schema = true;
                    push_item(
                        2,
                        false,
                        func.name.clone(),
                        format!("{}(", format_pg_ident(&func.name)),
                        CompletionItemKind::FUNCTION,
                        format_catalog_fn_sig(func),
                        Some(format_catalog_fn_doc(func, server_badge.as_deref())),
                    );
                }
            }

            // 3. Fallback: direct table name in catalog even before FROM is written
            if !matched_scope_rel && !matched_schema {
                for rel in &catalog.relations {
                    if pg_ident_matches(&rel.name, qualifier, *qualifier_quoted) {
                        for col in &rel.columns {
                            let detail = format_column_detail(col, Some(&rel.schema));
                            let ident = format_pg_ident(&col.name);
                            push_item(
                                2,
                                true,
                                ident.clone(),
                                ident,
                                CompletionItemKind::FIELD,
                                detail,
                                None,
                            );
                        }
                    }
                }
            }
        }
        CompletionClause::Relation => {
            // 1. CTEs in current statement
            for cte in &ctx.scope.ctes {
                let ident = format_pg_ident(cte);
                push_item(
                    0,
                    false,
                    ident.clone(),
                    ident,
                    CompletionItemKind::MODULE,
                    "CTE".into(),
                    None,
                );
            }
            // 2. Catalog relations
            for rel in &catalog.relations {
                let rel_ident = format_pg_ident(&rel.name);
                let qualified = format!("{}.{}", format_pg_ident(&rel.schema), rel_ident);
                if rel.schema == "public" {
                    push_item(
                        1,
                        false,
                        rel_ident.clone(),
                        rel_ident,
                        CompletionItemKind::STRUCT,
                        format!("public · {} ({} cols)", rel.kind, rel.columns.len()),
                        None,
                    );
                }
                push_item(
                    if rel.schema == "public" { 2 } else { 1 },
                    false,
                    qualified.clone(),
                    qualified,
                    CompletionItemKind::STRUCT,
                    format!("{} ({} cols)", rel.kind, rel.columns.len()),
                    None,
                );
            }
            // 3. Schemas
            for schema in &catalog.schemas {
                let ident = format_pg_ident(schema);
                push_item(
                    3,
                    false,
                    ident.clone(),
                    ident,
                    CompletionItemKind::MODULE,
                    "schema".into(),
                    None,
                );
            }
            // 4. Secondary relation keywords (version-gated)
            let rel_kws: &[(&str, u32)] = &[
                ("LATERAL", 9),
                ("ONLY", 9),
                ("VALUES", 9),
                ("GENERATE_SERIES", 9),
                ("UNNEST", 9),
                ("JSON_TABLE", 17),
            ];
            for &(kw, min_pg) in rel_kws {
                if !pg_version_supports(min_pg, server_major) {
                    continue;
                }
                push_item(
                    4,
                    true,
                    kw.to_owned(),
                    kw.to_owned(),
                    CompletionItemKind::KEYWORD,
                    kw_detail.clone(),
                    None,
                );
            }
        }
        CompletionClause::AfterRelation => {
            // 1. Clause-continuation keywords right after a relation (`WHERE`, `JOIN`, `ORDER BY`, `LIMIT`, ...)
            for kw in AFTER_RELATION_KEYWORDS {
                if !pg_version_supports(kw.min_pg, server_major) {
                    continue;
                }
                seen_kw_words.insert(kw.text.to_ascii_lowercase());
                let detail = if kw.min_pg > 9 {
                    format!("keyword · PG {}+", kw.min_pg)
                } else {
                    kw_detail.clone()
                };
                push_item(
                    0,
                    true,
                    kw.text.to_owned(),
                    kw.text.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    None,
                );
            }
            // 2. Remaining curated SQL keywords
            for kw in GENERAL_KEYWORDS {
                if !pg_version_supports(kw.min_pg, server_major) {
                    continue;
                }
                if !seen_kw_words.insert(kw.text.to_ascii_lowercase()) {
                    continue;
                }
                let detail = if kw.min_pg > 9 {
                    format!("keyword · PG {}+", kw.min_pg)
                } else {
                    kw_detail.clone()
                };
                push_item(
                    1,
                    true,
                    kw.text.to_owned(),
                    kw.text.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    None,
                );
            }
            // 3. Columns & aliases in scope (for e.g. `ON` conditions or expressions)
            for tref in &ctx.scope.tables {
                if let Some(rel) = resolve_table_ref(catalog, tref) {
                    let owner = tref.alias.as_deref().unwrap_or(rel.name.as_str());
                    for col in &rel.columns {
                        let detail = format_column_detail(col, Some(owner));
                        let ident = format_pg_ident(&col.name);
                        push_item(
                            2,
                            true,
                            ident.clone(),
                            ident,
                            CompletionItemKind::FIELD,
                            detail,
                            None,
                        );
                    }
                }
            }
            for tref in &ctx.scope.tables {
                if let Some(ref alias) = tref.alias {
                    let target = match &tref.schema {
                        Some(s) => format!("{s}.{}", tref.table),
                        None => tref.table.clone(),
                    };
                    let ident = if tref.alias_quoted {
                        format_pg_ident(alias)
                    } else {
                        alias.clone()
                    };
                    push_item(
                        3,
                        false,
                        ident.clone(),
                        ident,
                        CompletionItemKind::VARIABLE,
                        format!("alias → {target}"),
                        None,
                    );
                }
            }
            // 4. Additional live server keywords (`TABLESAMPLE`, etc.)
            for kw in &catalog.keywords {
                let lo = kw.word.to_ascii_lowercase();
                if !seen_kw_words.insert(lo) {
                    continue;
                }
                let upper = kw.word.to_ascii_uppercase();
                push_item(
                    4,
                    false,
                    upper.clone(),
                    upper,
                    CompletionItemKind::KEYWORD,
                    kw_detail.clone(),
                    None,
                );
            }
        }
        CompletionClause::ColumnOrExpr => {
            // 1. Columns from tables referenced in the current statement
            for tref in &ctx.scope.tables {
                if let Some(rel) = resolve_table_ref(catalog, tref) {
                    let owner = tref.alias.as_deref().unwrap_or(rel.name.as_str());
                    for col in &rel.columns {
                        let detail = format_column_detail(col, Some(owner));
                        let ident = format_pg_ident(&col.name);
                        push_item(
                            0,
                            true,
                            ident.clone(),
                            ident,
                            CompletionItemKind::FIELD,
                            detail,
                            None,
                        );
                    }
                }
            }
            // 2. Aliases in scope
            for tref in &ctx.scope.tables {
                if let Some(ref alias) = tref.alias {
                    let target = match &tref.schema {
                        Some(s) => format!("{s}.{}", tref.table),
                        None => tref.table.clone(),
                    };
                    let ident = if tref.alias_quoted {
                        format_pg_ident(alias)
                    } else {
                        alias.clone()
                    };
                    push_item(
                        1,
                        false,
                        ident.clone(),
                        ident,
                        CompletionItemKind::VARIABLE,
                        format!("alias → {target}"),
                        None,
                    );
                }
            }
            // 3. Version-gated curated SQL keywords (curated frequency order!)
            for kw in GENERAL_KEYWORDS {
                if !pg_version_supports(kw.min_pg, server_major) {
                    continue;
                }
                seen_kw_words.insert(kw.text.to_ascii_lowercase());
                let detail = if kw.min_pg > 9 {
                    format!("keyword · PG {}+", kw.min_pg)
                } else {
                    kw_detail.clone()
                };
                push_item(
                    2,
                    true,
                    kw.text.to_owned(),
                    kw.text.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    None,
                );
            }
            // 4. Version-gated curated PostgreSQL functions (also kept if provided by an installed extension!)
            for func in PG_FUNCTIONS {
                let supported = pg_version_supports(func.min_pg, server_major)
                    || catalog_has_function(catalog, func.name);
                if !supported {
                    continue;
                }
                seen_fn_names.insert(func.name.to_ascii_lowercase());
                let insert = if func.sig.contains('(') {
                    format!("{}(", func.name)
                } else {
                    func.name.to_owned()
                };
                push_item(
                    3,
                    true,
                    func.name.to_owned(),
                    insert,
                    CompletionItemKind::FUNCTION,
                    func.sig.to_owned(),
                    Some(format!("`{}`\n\n{}", func.sig, func.desc)),
                );
            }
            // 4b. Live server functions & installed extensions from `pg_catalog.pg_proc`
            for func in &catalog.functions {
                if !seen_fn_names.insert(func.name.to_ascii_lowercase()) {
                    continue;
                }
                let prio = if func.schema != "pg_catalog" { 3 } else { 4 };
                push_item(
                    prio,
                    false,
                    func.name.clone(),
                    format!("{}(", func.name),
                    CompletionItemKind::FUNCTION,
                    format_catalog_fn_sig(func),
                    Some(format_catalog_fn_doc(func, server_badge.as_deref())),
                );
            }
            // 5. Catalog tables & schemas
            for rel in &catalog.relations {
                let ident = format_pg_ident(&rel.name);
                push_item(
                    4,
                    false,
                    ident.clone(),
                    ident,
                    CompletionItemKind::STRUCT,
                    format!("{} · {}", rel.schema, rel.kind),
                    None,
                );
            }
            for schema in &catalog.schemas {
                let ident = format_pg_ident(schema);
                push_item(
                    5,
                    false,
                    ident.clone(),
                    ident,
                    CompletionItemKind::MODULE,
                    "schema".into(),
                    None,
                );
            }
            // 6. Additional live server keywords from `pg_catalog.pg_get_keywords()`
            for kw in &catalog.keywords {
                let lo = kw.word.to_ascii_lowercase();
                if !seen_kw_words.insert(lo) {
                    continue;
                }
                let upper = kw.word.to_ascii_uppercase();
                push_item(
                    6,
                    false,
                    upper.clone(),
                    upper,
                    CompletionItemKind::KEYWORD,
                    kw_detail.clone(),
                    None,
                );
            }
        }
        CompletionClause::StatementStart => {
            for kw in STATEMENT_STARTER_KEYWORDS {
                if !pg_version_supports(kw.min_pg, server_major) {
                    continue;
                }
                seen_kw_words.insert(kw.text.to_ascii_lowercase());
                let detail = if kw.min_pg > 9 {
                    format!("keyword · PG {}+", kw.min_pg)
                } else {
                    kw_detail.clone()
                };
                push_item(
                    0,
                    true,
                    kw.text.to_owned(),
                    kw.text.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    None,
                );
            }
            for kw in GENERAL_KEYWORDS {
                if !pg_version_supports(kw.min_pg, server_major) {
                    continue;
                }
                if !seen_kw_words.insert(kw.text.to_ascii_lowercase()) {
                    continue;
                }
                let detail = if kw.min_pg > 9 {
                    format!("keyword · PG {}+", kw.min_pg)
                } else {
                    kw_detail.clone()
                };
                push_item(
                    1,
                    true,
                    kw.text.to_owned(),
                    kw.text.to_owned(),
                    CompletionItemKind::KEYWORD,
                    detail,
                    None,
                );
            }
            for func in PG_FUNCTIONS {
                let supported = pg_version_supports(func.min_pg, server_major)
                    || catalog_has_function(catalog, func.name);
                if !supported {
                    continue;
                }
                seen_fn_names.insert(func.name.to_ascii_lowercase());
                let insert = if func.sig.contains('(') {
                    format!("{}(", func.name)
                } else {
                    func.name.to_owned()
                };
                push_item(
                    2,
                    true,
                    func.name.to_owned(),
                    insert,
                    CompletionItemKind::FUNCTION,
                    func.sig.to_owned(),
                    Some(format!("`{}`\n\n{}", func.sig, func.desc)),
                );
            }
            for func in &catalog.functions {
                if !seen_fn_names.insert(func.name.to_ascii_lowercase()) {
                    continue;
                }
                push_item(
                    3,
                    false,
                    func.name.clone(),
                    format!("{}(", func.name),
                    CompletionItemKind::FUNCTION,
                    format_catalog_fn_sig(func),
                    Some(format_catalog_fn_doc(func, server_badge.as_deref())),
                );
            }
            for rel in &catalog.relations {
                let ident = format_pg_ident(&rel.name);
                push_item(
                    4,
                    false,
                    ident.clone(),
                    ident,
                    CompletionItemKind::STRUCT,
                    format!("{} · {}", rel.schema, rel.kind),
                    None,
                );
            }
            for kw in &catalog.keywords {
                let lo = kw.word.to_ascii_lowercase();
                if !seen_kw_words.insert(lo) {
                    continue;
                }
                let upper = kw.word.to_ascii_uppercase();
                push_item(
                    5,
                    false,
                    upper.clone(),
                    upper,
                    CompletionItemKind::KEYWORD,
                    kw_detail.clone(),
                    None,
                );
            }
        }
    }

    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    ranked
        .into_iter()
        .take(MAX_COMPLETION_ITEMS)
        .map(|(_, _, _, _, item)| item)
        .collect()
}

pub struct SqlCompletionProvider {
    catalog: SharedPgCatalog,
}

impl SqlCompletionProvider {
    pub fn new(catalog: SharedPgCatalog) -> Self {
        Self { catalog }
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let full = text.to_string();
        let catalog = self.catalog.borrow().clone();
        let is_manual = trigger.trigger_kind == lsp_types::CompletionTriggerKind::INVOKED;
        let items = compute_sql_completions_with_trigger(&full, text, offset, &catalog, is_manual);
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        if new_text.len() != 1 {
            return false;
        }
        let b = new_text.as_bytes()[0];
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b' ' | b'(')
    }
}

fn format_relation_hover_markdown(rel: &PgCatalogRelation, alias: Option<&str>) -> String {
    let mut md = match alias {
        Some(a) => format!(
            "**`{}.{}`** ({}) — alias `{a}`\n",
            rel.schema, rel.name, rel.kind
        ),
        None => format!("**`{}.{}`** ({})\n", rel.schema, rel.name, rel.kind),
    };
    if rel.columns.is_empty() {
        return md;
    }
    md.push('\n');
    for col in rel.columns.iter().take(16) {
        let mut flags = Vec::new();
        if col.is_primary_key {
            flags.push("PK");
        }
        if !col.nullable {
            flags.push("NOT NULL");
        }
        let suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" · {}", flags.join(", "))
        };
        md.push_str(&format!("- `{}`: `{}`{suffix}\n", col.name, col.type_name));
    }
    if rel.columns.len() > 16 {
        md.push_str(&format!(
            "\n*… +{} more columns*",
            rel.columns.len() - 16
        ));
    }
    md
}

fn format_column_hover_markdown(rel: &PgCatalogRelation, col: &PgCatalogColumn) -> String {
    let null_str = if col.nullable { "NULL" } else { "NOT NULL" };
    let pk_str = if col.is_primary_key { " · PRIMARY KEY" } else { "" };
    format!(
        "**`{}.{}.{}`**\n\n`{}` ({null_str}{pk_str})",
        rel.schema, rel.name, col.name, col.type_name
    )
}

fn word_range_at(full: &str, offset: usize) -> Option<Range<usize>> {
    let clamped = floor_char_boundary(full, offset);
    let mut start = clamped;
    for (idx, ch) in full[..clamped].char_indices().rev() {
        if is_ident_char(ch) {
            start = idx;
        } else {
            break;
        }
    }
    let mut end = clamped;
    for (rel, ch) in full[clamped..].char_indices() {
        if is_ident_char(ch) {
            end = clamped + rel + ch.len_utf8();
        } else {
            break;
        }
    }
    (start < end).then_some(start..end)
}

fn ident_before_dot(full: &str, word_start: usize) -> Option<(String, bool)> {
    let stmt_start = active_statement_start(full, word_start);
    let prior_tokens = tokenize_scope(&full[stmt_start.min(word_start)..word_start]);
    trailing_dot_qualifier(&prior_tokens)
}

/// Computes a Markdown hover tooltip for the SQL symbol at byte `offset`.
pub fn compute_sql_hover(
    full: &str,
    rope: &Rope,
    offset: usize,
    catalog: &PgSchemaCatalog,
) -> Option<Hover> {
    if is_offset_in_comment_or_string(full, offset) {
        return None;
    }
    let word_range = word_range_at(full, offset)?;
    let word = &full[word_range.clone()];
    let word_quoted = full[..word_range.start].ends_with('"')
        && full[word_range.end..].starts_with('"');
    let stmt_slice = active_statement_slice(full, offset);
    let scope = extract_statement_scope(stmt_slice);
    let qualifier_start = if word_quoted {
        word_range.start.saturating_sub(1)
    } else {
        word_range.start
    };
    let qualifier = ident_before_dot(full, qualifier_start);

    let server_badge = catalog.version_badge();
    let markdown = if let Some((ref q, q_quoted)) = qualifier {
        // 1. `schema.table`
        if let Some(rel) = catalog.relations.iter().find(|r| {
            pg_ident_matches(&r.schema, q, q_quoted)
                && pg_ident_matches(&r.name, word, word_quoted)
        }) {
            Some(format_relation_hover_markdown(rel, None))
        } else if let Some(func) = catalog.functions.iter().find(|f| {
            pg_ident_matches(&f.schema, q, q_quoted)
                && pg_ident_matches(&f.name, word, word_quoted)
        }) {
            // 1b. `schema.function`
            Some(format_catalog_fn_doc(func, server_badge.as_deref()))
        } else {
            // 2. `alias.column` or `table.column`
            let rel = scope
                .tables
                .iter()
                .find(|t| {
                    t.alias
                        .as_deref()
                        .is_some_and(|a| pg_ident_matches(a, q, q_quoted))
                        || pg_ident_matches(&t.table, q, q_quoted)
                })
                .and_then(|t| resolve_table_ref(catalog, t))
                .or_else(|| {
                    catalog
                        .relations
                        .iter()
                        .find(|r| pg_ident_matches(&r.name, q, q_quoted))
                });
            rel.and_then(|r| {
                r.columns
                    .iter()
                    .find(|c| pg_ident_matches(&c.name, word, word_quoted))
                    .map(|c| format_column_hover_markdown(r, c))
            })
        }
    } else {
        // 1. Alias in current statement
        if let Some(tref) = scope.tables.iter().find(|t| {
            t.alias
                .as_deref()
                .is_some_and(|a| pg_ident_matches(a, word, word_quoted))
        }) && let Some(rel) = resolve_table_ref(catalog, tref)
        {
            Some(format_relation_hover_markdown(rel, Some(word)))
        } else if let Some((rel, col)) = scope.tables.iter().find_map(|t| {
            let rel = resolve_table_ref(catalog, t)?;
            let col = rel
                .columns
                .iter()
                .find(|c| pg_ident_matches(&c.name, word, word_quoted))?;
            Some((rel, col))
        }) {
            // 2. Unqualified column from in-scope table
            Some(format_column_hover_markdown(rel, col))
        } else if let Some(rel) = catalog
            .relations
            .iter()
            .find(|r| r.schema == "public" && pg_ident_matches(&r.name, word, word_quoted))
            .or_else(|| {
                catalog
                    .relations
                    .iter()
                    .find(|r| pg_ident_matches(&r.name, word, word_quoted))
            })
        {
            // 3. Relation in catalog
            Some(format_relation_hover_markdown(rel, None))
        } else if catalog.schemas.iter().any(|s| s.eq_ignore_ascii_case(word)) {
            // 4. Schema in catalog
            let rels: Vec<&PgCatalogRelation> = catalog
                .relations
                .iter()
                .filter(|r| r.schema.eq_ignore_ascii_case(word))
                .collect();
            let preview = rels
                .iter()
                .take(10)
                .map(|r| format!("- `{}` ({})", r.name, r.kind))
                .collect::<Vec<_>>()
                .join("\n");
            Some(format!(
                "**Schema `{word}`** ({} relations)\n\n{preview}",
                rels.len()
            ))
        } else if let Some(func) = catalog
            .functions
            .iter()
            .find(|f| f.schema != "pg_catalog" && f.name.eq_ignore_ascii_case(word))
            .or_else(|| {
                catalog
                    .functions
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(word))
            })
        {
            // 5. Live server function (extension/user or pg_catalog)
            Some(format_catalog_fn_doc(func, server_badge.as_deref()))
        } else if let Some(func) = PG_FUNCTIONS
            .iter()
            .find(|pf| pf.name.eq_ignore_ascii_case(word))
        {
            // 6. Curated PostgreSQL function
            let compat = match catalog.pg_major_version() {
                Some(major) if major < func.min_pg => format!(
                    "\n\n> ⚠️ PostgreSQL {}+ 필요 (현재 연결: {})",
                    func.min_pg,
                    server_badge.as_deref().unwrap_or("PostgreSQL")
                ),
                _ => String::new(),
            };
            Some(format!("`{}`\n\n{}{compat}", func.sig, func.desc))
        } else if stmt_slice
            .trim_start()
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("explain"))
            && let Some(opt) = EXPLAIN_OPTIONS
                .iter()
                .find(|o| o.name.eq_ignore_ascii_case(word))
        {
            let ver = if opt.min_pg > 9 {
                format!(" *(PG {}+)*", opt.min_pg)
            } else {
                String::new()
            };
            Some(format!("`EXPLAIN ({})`{ver}\n\n{}", opt.name, opt.desc))
        } else {
            None
        }
    }?;

    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: markdown,
        }),
        range: Some(LspRange {
            start: rope.offset_to_position(word_range.start),
            end: rope.offset_to_position(word_range.end),
        }),
    })
}

pub struct SqlHoverProvider {
    catalog: SharedPgCatalog,
}

impl SqlHoverProvider {
    pub fn new(catalog: SharedPgCatalog) -> Self {
        Self { catalog }
    }
}

impl HoverProvider for SqlHoverProvider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let full = text.to_string();
        let catalog = self.catalog.borrow().clone();
        let hover = compute_sql_hover(&full, text, offset, &catalog);
        Task::ready(Ok(hover))
    }
}

fn diagnostic_kind_message(kind: SqlDiagnosticKind) -> String {
    match kind {
        SqlDiagnosticKind::UnterminatedString => {
            tr!("닫히지 않은 문자열 리터럴입니다.", "Unterminated string literal.").to_string()
        }
        SqlDiagnosticKind::UnterminatedQuotedIdent => tr!(
            "닫히지 않은 따옴표 식별자입니다.",
            "Unterminated quoted identifier."
        )
        .to_string(),
        SqlDiagnosticKind::UnterminatedDollarQuote => tr!(
            "닫히지 않은 Dollar-quote($...$) 문자열입니다.",
            "Unterminated dollar-quoted string."
        )
        .to_string(),
        SqlDiagnosticKind::UnterminatedBlockComment => tr!(
            "닫히지 않은 블록 주석(/* ... */)입니다.",
            "Unterminated block comment (/* ... */)."
        )
        .to_string(),
        SqlDiagnosticKind::UnmatchedClosingParen => {
            tr!("여는 괄호 '(' 없는 닫는 괄호 ')'입니다.", "Unmatched closing parenthesis ')'.").to_string()
        }
        SqlDiagnosticKind::UnmatchedClosingBracket => {
            tr!("여는 대괄호 '[' 없는 닫는 대괄호 ']'입니다.", "Unmatched closing bracket ']'.").to_string()
        }
        SqlDiagnosticKind::UnclosedParen => {
            tr!("닫히지 않은 괄호 '('입니다.", "Unclosed parenthesis '('.").to_string()
        }
        SqlDiagnosticKind::UnclosedBracket => {
            tr!("닫히지 않은 대괄호 '['입니다.", "Unclosed bracket '['.").to_string()
        }
        SqlDiagnosticKind::UnclosedCase => {
            tr!("END로 닫히지 않은 CASE 식입니다.", "CASE expression missing END.").to_string()
        }
    }
}

fn ranges_overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Tree-sitter AST syntax error extraction (runs per statement so an error in one statement
/// never cascades onto unrelated statements, and avoids false positives on PG-only extensions
/// unsupported by `tree-sitter-sequel`).
fn collect_tree_sitter_errors(
    sql: &str,
    stmts: &[SqlStatement],
    existing_ranges: &[Range<usize>],
) -> Vec<(Range<usize>, String)> {
    // Keep editing responsive on very large pasted scripts while preserving fast lexical diagnostics.
    if stmts.len() > 250 || sql.len() > 128 * 1024 {
        return Vec::new();
    }
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&tree_sitter_sequel::LANGUAGE.into()).is_err() {
        return Vec::new();
    }

    let mut out = Vec::new();

    for stmt in stmts {
        // For `EXPLAIN [ANALYZE] [(options)] <inner sql>`, strip the EXPLAIN header and still
        // validate the inner SQL statement with tree-sitter while preserving exact editor offsets!
        let (check_text, check_base_offset) = match strip_explain_prefix_offset(&stmt.text) {
            Some(off) if off < stmt.text.len() => (&stmt.text[off..], stmt.range.start + off),
            _ => (stmt.text.as_str(), stmt.range.start),
        };

        // Skip PostgreSQL-specific statements whose grammar extensions `tree-sitter-sequel`
        // does not fully model (to avoid false-positive squiggles on valid PostgreSQL).
        let trimmed_upper = check_text.trim_start().to_ascii_uppercase();
        if trimmed_upper.starts_with("DO ")
            || trimmed_upper.starts_with("DO$")
            || trimmed_upper.starts_with("SHOW ")
            || trimmed_upper.starts_with("SET ")
            || trimmed_upper.starts_with("RESET ")
            || trimmed_upper.starts_with("VACUUM")
            || trimmed_upper.starts_with("TABLE ")
            || trimmed_upper.starts_with("VALUES")
            || trimmed_upper.starts_with("CALL ")
            || trimmed_upper.starts_with("BEGIN")
            || trimmed_upper.starts_with("COMMIT")
            || trimmed_upper.starts_with("ROLLBACK")
            || trimmed_upper.starts_with("END")
            || trimmed_upper.starts_with("SAVEPOINT")
            || trimmed_upper.starts_with("CREATE FUNCTION")
            || trimmed_upper.starts_with("CREATE OR REPLACE FUNCTION")
            || trimmed_upper.starts_with("CREATE PROCEDURE")
            || trimmed_upper.starts_with("CREATE OR REPLACE PROCEDURE")
            || trimmed_upper.starts_with("MERGE ")
            || trimmed_upper.contains("BEGIN ATOMIC")
            || trimmed_upper.contains("ON CONFLICT")
            || trimmed_upper.contains("DISTINCT ON")
            || trimmed_upper.contains("FILTER (")
            || trimmed_upper.contains("FILTER(")
            || trimmed_upper.contains("MATERIALIZED")
            || trimmed_upper.contains("FOR NO KEY")
            || trimmed_upper.contains("FOR KEY SHARE")
            || trimmed_upper.contains("OVERRIDING ")
            || trimmed_upper.contains("WITH TIES")
            || trimmed_upper.contains("NULLS NOT DISTINCT")
            || trimmed_upper.contains("IS JSON")
            || trimmed_upper.contains("IS NOT JSON")
            || trimmed_upper.contains("JSON_TABLE")
            || trimmed_upper.contains("JSON_ARRAY")
            || trimmed_upper.contains("JSON_OBJECT")
            || trimmed_upper.contains("JSON_QUERY")
            || trimmed_upper.contains("JSON_VALUE")
            || trimmed_upper.contains("JSON_EXISTS")
            || trimmed_upper.contains("GENERATED ALWAYS AS")
            || trimmed_upper.contains("RETURNING WITH")
        {
            continue;
        }

        // Skip statements already flagged by deterministic lexical/structural checks
        if existing_ranges
            .iter()
            .any(|r| ranges_overlap(r, &stmt.range))
        {
            continue;
        }

        let Some(tree) = parser.parse(check_text, None) else {
            continue;
        };
        let root = tree.root_node();
        if !root.has_error() {
            continue;
        }

        let mut stack = vec![root];
        let mut stmt_err_count = 0usize;
        while let Some(node) = stack.pop() {
            if stmt_err_count >= 2 {
                break;
            }
            if node.is_error() {
                let abs_start = (check_base_offset + node.start_byte()).min(sql.len());
                let mut abs_end = (check_base_offset + node.end_byte()).min(sql.len());
                if abs_end <= abs_start {
                    abs_end = (abs_start + 1).min(sql.len());
                }
                let abs_start = floor_char_boundary(sql, abs_start);
                let abs_end = floor_char_boundary(sql, abs_end).max(abs_start);
                let snippet: String = sql[abs_start..abs_end]
                    .trim()
                    .chars()
                    .take(28)
                    .collect();
                let msg = if snippet.is_empty() {
                    tr!("SQL 문법 오류입니다.", "SQL syntax error.").to_string()
                } else {
                    tr_fmt!(
                        "SQL 문법 오류: '{snippet}' 주변 구문을 확인하세요.",
                        "SQL syntax error near '{snippet}'."
                    )
                };
                out.push((abs_start..abs_end, msg));
                stmt_err_count += 1;
                continue;
            }
            if node.is_missing() {
                let abs_start = floor_char_boundary(sql, check_base_offset + node.start_byte());
                let abs_end = word_range_at(sql, abs_start)
                    .map(|r| r.end)
                    .unwrap_or_else(|| (abs_start + 1).min(sql.len()));
                let abs_end = floor_char_boundary(sql, abs_end).max(abs_start);
                let expected = node.kind();
                let msg = tr_fmt!(
                    "누락된 SQL 구문({expected})을 확인하세요.",
                    "Missing SQL syntax ({expected})."
                );
                out.push((abs_start..abs_end, msg));
                stmt_err_count += 1;
                continue;
            }
            if node.has_error() {
                let mut cursor = node.walk();
                let children: Vec<_> = node.children(&mut cursor).collect();
                for child in children.into_iter().rev() {
                    if child.has_error() || child.is_error() || child.is_missing() {
                        stack.push(child);
                    }
                }
            }
        }
    }

    out
}

fn version_compat_message(feature: &str, min_pg: u32, current_badge: &str) -> String {
    tr_fmt!(
        "{feature} 구문은 PostgreSQL {min_pg}+에서 지원됩니다 (현재 연결: {current_badge}).",
        "{feature} requires PostgreSQL {min_pg}+ (connected: {current_badge})."
    )
}

fn tok_ident_eq(tok: Option<&SpanTok>, expected: &str) -> bool {
    matches!(tok, Some(SpanTok { kind: ScopeTok::Ident(w), .. }) if w.eq_ignore_ascii_case(expected))
}

/// Distinguishes PostgreSQL 16+ SQL/JSON `JSON_OBJECT(...)` constructor syntax
/// (empty args, `key : val`, `key VALUE val`, `ABSENT ON NULL`, `WITH UNIQUE`, `RETURNING`)
/// from the pre-PG-16 built-in `json_object(text[])` / `json_object(text[], text[])` functions.
fn is_pg16_json_object_constructor(toks: &[SpanTok], lparen_idx: usize) -> bool {
    let mut depth = 0i32;
    let mut saw_any_arg_token = false;
    for tok in &toks[lparen_idx..] {
        match &tok.kind {
            ScopeTok::LParen => {
                depth += 1;
            }
            ScopeTok::RParen => {
                depth -= 1;
                if depth <= 0 {
                    break;
                }
            }
            _ if depth == 1 => {
                saw_any_arg_token = true;
                match &tok.kind {
                    ScopeTok::Colon => return true,
                    ScopeTok::Ident(w)
                        if matches!(
                            w.to_ascii_lowercase().as_str(),
                            "value" | "returning" | "absent" | "unique" | "keys"
                        ) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    !saw_any_arg_token
}

/// Checks SQL syntax and built-in function usage against the connected PostgreSQL server version.
///
/// Respects installed extensions when `catalog.functions` is populated (e.g. `gen_random_uuid()`
/// via `pgcrypto` on PG 12 or `uuidv7()` via an extension on PG 16 will not produce warnings).
fn collect_pg_version_diagnostics(
    stmts: &[SqlStatement],
    catalog: &PgSchemaCatalog,
) -> Vec<(Range<usize>, String)> {
    let Some(server_major) = catalog.pg_major_version() else {
        return Vec::new();
    };
    let badge = catalog
        .version_badge()
        .unwrap_or_else(|| format!("PG {server_major}"));

    let mut out = Vec::new();

    for stmt in stmts {
        let toks = tokenize_with_spans(&stmt.text, stmt.range.start);
        if toks.is_empty() {
            continue;
        }

        // 1. Version-gated EXPLAIN (...) options
        if tok_ident_eq(toks.first(), "explain")
            && matches!(toks.get(1), Some(SpanTok { kind: ScopeTok::LParen, .. }))
        {
            let mut depth = 0i32;
            for tok in &toks[1..] {
                match &tok.kind {
                    ScopeTok::LParen => depth += 1,
                    ScopeTok::RParen => {
                        depth -= 1;
                        if depth <= 0 {
                            break;
                        }
                    }
                    ScopeTok::Ident(opt_word) if depth == 1 => {
                        if let Some(opt) = EXPLAIN_OPTIONS.iter().find(|o| {
                            !o.name.contains(' ') && o.name.eq_ignore_ascii_case(opt_word)
                        }) && server_major < opt.min_pg
                        {
                            out.push((
                                tok.start..tok.end,
                                version_compat_message(
                                    &format!("EXPLAIN ({})", opt.name),
                                    opt.min_pg,
                                    &badge,
                                ),
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }

        // 2. Statement-level & clause-level PostgreSQL syntax features
        let is_merge_stmt = tok_ident_eq(toks.first(), "merge")
            || (tok_ident_eq(toks.first(), "explain")
                && toks.iter().any(|t| tok_ident_eq(Some(t), "merge")));
        if is_merge_stmt && server_major < 15 {
            if let Some(merge_tok) = toks.iter().find(|t| tok_ident_eq(Some(t), "merge")) {
                out.push((
                    merge_tok.start..merge_tok.end,
                    version_compat_message("MERGE", 15, &badge),
                ));
            }
        } else if is_merge_stmt
            && server_major < 17
            && let Some(ret_tok) = toks.iter().find(|t| tok_ident_eq(Some(t), "returning"))
        {
            out.push((
                ret_tok.start..ret_tok.end,
                version_compat_message("MERGE ... RETURNING", 17, &badge),
            ));
        }

        for i in 0..toks.len() {
            let tok = &toks[i];
            let ScopeTok::Ident(ref word) = tok.kind else {
                continue;
            };
            let lo = word.to_ascii_lowercase();

            match lo.as_str() {
                "materialized" if server_major < 12 => {
                    let prev_as = i >= 1 && tok_ident_eq(toks.get(i - 1), "as");
                    let prev_as_not = i >= 2
                        && tok_ident_eq(toks.get(i - 2), "as")
                        && tok_ident_eq(toks.get(i - 1), "not");
                    if prev_as || prev_as_not {
                        let start = if prev_as_not { toks[i - 2].start } else { toks[i - 1].start };
                        out.push((
                            start..tok.end,
                            version_compat_message("WITH ... AS [NOT] MATERIALIZED", 12, &badge),
                        ));
                    }
                }
                "ties" if server_major < 13 && i >= 1 && tok_ident_eq(toks.get(i - 1), "with") => {
                    out.push((
                        toks[i - 1].start..tok.end,
                        version_compat_message("FETCH ... WITH TIES", 13, &badge),
                    ));
                }
                "atomic"
                    if server_major < 14 && i >= 1 && tok_ident_eq(toks.get(i - 1), "begin") =>
                {
                    out.push((
                        toks[i - 1].start..tok.end,
                        version_compat_message("BEGIN ATOMIC", 14, &badge),
                    ));
                }
                "distinct"
                    if server_major < 15
                        && i >= 2
                        && tok_ident_eq(toks.get(i - 2), "nulls")
                        && tok_ident_eq(toks.get(i - 1), "not") =>
                {
                    out.push((
                        toks[i - 2].start..tok.end,
                        version_compat_message("NULLS NOT DISTINCT", 15, &badge),
                    ));
                }
                "json" if server_major < 16 => {
                    let is_json = i >= 1 && tok_ident_eq(toks.get(i - 1), "is");
                    let is_not_json = i >= 2
                        && tok_ident_eq(toks.get(i - 2), "is")
                        && tok_ident_eq(toks.get(i - 1), "not");
                    if is_json || is_not_json {
                        let start = if is_not_json { toks[i - 2].start } else { toks[i - 1].start };
                        out.push((
                            start..tok.end,
                            version_compat_message("IS [NOT] JSON", 16, &badge),
                        ));
                    }
                }
                "generated"
                    if tok_ident_eq(toks.get(i + 1), "always")
                        && tok_ident_eq(toks.get(i + 2), "as")
                        && matches!(toks.get(i + 3), Some(SpanTok { kind: ScopeTok::LParen, .. })) =>
                {
                    // Find matching ')' to inspect STORED (PG 12+) vs VIRTUAL (PG 18+)
                    let mut depth = 0i32;
                    let mut j = i + 3;
                    while j < toks.len() {
                        match toks[j].kind {
                            ScopeTok::LParen => depth += 1,
                            ScopeTok::RParen => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    if let Some(mode_tok) = toks.get(j + 1) {
                        if tok_ident_eq(Some(mode_tok), "stored") && server_major < 12 {
                            out.push((
                                tok.start..mode_tok.end,
                                version_compat_message(
                                    "GENERATED ALWAYS AS (...) STORED",
                                    12,
                                    &badge,
                                ),
                            ));
                        } else if tok_ident_eq(Some(mode_tok), "virtual") && server_major < 18 {
                            out.push((
                                tok.start..mode_tok.end,
                                version_compat_message(
                                    "GENERATED ALWAYS AS (...) VIRTUAL",
                                    18,
                                    &badge,
                                ),
                            ));
                        }
                    }
                }
                "returning"
                    if server_major < 18
                        && tok_ident_eq(toks.get(i + 1), "with")
                        && matches!(toks.get(i + 2), Some(SpanTok { kind: ScopeTok::LParen, .. })) =>
                {
                    out.push((
                        tok.start..toks[i + 1].end,
                        version_compat_message("RETURNING WITH (OLD/NEW)", 18, &badge),
                    ));
                }
                _ => {}
            }

            // 3. Version-introduced SQL/JSON constructors & core functions (followed by `(`)
            if matches!(toks.get(i + 1), Some(SpanTok { kind: ScopeTok::LParen, .. })) {
                let syntax_min_pg = match lo.as_str() {
                    "json_array" | "json_arrayagg" | "json_objectagg" => Some(16),
                    "json_object" if is_pg16_json_object_constructor(&toks, i + 1) => Some(16),
                    "json_table" | "json_query" | "json_value" | "json_exists" => Some(17),
                    _ => None,
                };
                if let Some(min_pg) = syntax_min_pg {
                    if server_major < min_pg {
                        out.push((
                            tok.start..tok.end,
                            version_compat_message(&format!("{}()", word.to_ascii_uppercase()), min_pg, &badge),
                        ));
                    }
                    continue;
                }

                let fn_min_pg = match lo.as_str() {
                    "gen_random_uuid" => Some(13),
                    "date_bin" | "trim_array" => Some(14),
                    "regexp_count" | "regexp_instr" | "regexp_like" | "regexp_substr" => Some(15),
                    "any_value" | "random_normal" | "pg_input_is_valid" => Some(16),
                    "uuidv7" => Some(18),
                    _ => None,
                };
                if let Some(min_pg) = fn_min_pg
                    && server_major < min_pg
                    && !catalog_has_function(catalog, &lo)
                {
                    out.push((
                        tok.start..tok.end,
                        version_compat_message(&format!("{lo}()"), min_pg, &badge),
                    ));
                }
            }
        }
    }

    out
}

/// Builds the full list of editor `Diagnostic` entries (lexical/structural + AST + PostgreSQL
/// server-version compatibility + optional server execution error) on `rope` coordinates.
pub fn collect_editor_diagnostics(
    full: &str,
    rope: &Rope,
    catalog: &PgSchemaCatalog,
    server_error: Option<(Range<usize>, String)>,
) -> Vec<Diagnostic> {
    let stmts = split_sql_statements(full);
    collect_editor_diagnostics_with_statements(full, &stmts, rope, catalog, server_error)
}

/// Same as [`collect_editor_diagnostics`], reusing pre-split `stmts` to avoid redundant parsing.
pub fn collect_editor_diagnostics_with_statements(
    full: &str,
    stmts: &[SqlStatement],
    rope: &Rope,
    catalog: &PgSchemaCatalog,
    server_error: Option<(Range<usize>, String)>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let mut covered_ranges: Vec<Range<usize>> = Vec::new();

    // 1. Deterministic lexical/structural PostgreSQL errors
    for diag in diagnose_sql_syntax(full) {
        let start = floor_char_boundary(full, diag.range.start);
        let end = floor_char_boundary(full, diag.range.end).max(start);
        let start_pos = rope.offset_to_position(start);
        let end_pos = rope.offset_to_position(end);
        // Keep single-line range for crisp underline rendering
        let clamped_end_pos = if end_pos.line == start_pos.line {
            end_pos
        } else {
            let line_end = rope.line_end_offset(start_pos.line as usize);
            rope.offset_to_position(line_end.max(start))
        };
        covered_ranges.push(start..end);
        diagnostics.push(
            Diagnostic::new(start_pos..clamped_end_pos, diagnostic_kind_message(diag.kind))
                .with_severity(DiagnosticSeverity::Error)
                .with_source("SQL"),
        );
    }

    // 2. Tree-sitter AST grammar errors (shown as Error on broken SQL)
    for (range, message) in collect_tree_sitter_errors(full, stmts, &covered_ranges) {
        let start = floor_char_boundary(full, range.start);
        let end = floor_char_boundary(full, range.end).max(start);
        let start_pos = rope.offset_to_position(start);
        let end_pos = rope.offset_to_position(end);
        let clamped_end_pos = if end_pos.line == start_pos.line {
            end_pos
        } else {
            let line_end = rope.line_end_offset(start_pos.line as usize);
            rope.offset_to_position(line_end.max(start))
        };
        diagnostics.push(
            Diagnostic::new(start_pos..clamped_end_pos, message)
                .with_severity(DiagnosticSeverity::Error)
                .with_source("SQL"),
        );
    }

    // 3. Connected PostgreSQL version compatibility diagnostics
    let version_source = catalog
        .version_badge()
        .unwrap_or_else(|| "PostgreSQL".to_owned());
    for (range, message) in collect_pg_version_diagnostics(stmts, catalog) {
        let start = floor_char_boundary(full, range.start);
        let end = floor_char_boundary(full, range.end).max(start);
        let start_pos = rope.offset_to_position(start);
        let end_pos = rope.offset_to_position(end);
        let clamped_end_pos = if end_pos.line == start_pos.line {
            end_pos
        } else {
            let line_end = rope.line_end_offset(start_pos.line as usize);
            rope.offset_to_position(line_end.max(start))
        };
        diagnostics.push(
            Diagnostic::new(start_pos..clamped_end_pos, message)
                .with_severity(DiagnosticSeverity::Warning)
                .with_source(version_source.clone()),
        );
    }

    // 4. Server-side PostgreSQL execution error underline
    if let Some((err_range, err_msg)) = server_error {
        let start = floor_char_boundary(full, err_range.start);
        let token_range = word_range_at(full, start).unwrap_or_else(|| {
            let end = floor_char_boundary(full, err_range.end).max(start);
            start..end
        });
        let start_pos = rope.offset_to_position(token_range.start);
        let end_pos = rope.offset_to_position(token_range.end);
        let clamped_end_pos = if end_pos.line == start_pos.line {
            end_pos
        } else {
            let line_end = rope.line_end_offset(start_pos.line as usize);
            rope.offset_to_position(line_end.max(token_range.start))
        };
        diagnostics.push(
            Diagnostic::new(start_pos..clamped_end_pos, err_msg)
                .with_severity(DiagnosticSeverity::Error)
                .with_source("PostgreSQL"),
        );
    }

    // Deduplicate identical ranges
    let mut seen: HashMap<(u32, u32, u32, u32), bool> = HashMap::new();
    diagnostics.retain(|d| {
        let key = (
            d.range.start.line,
            d.range.start.character,
            d.range.end.line,
            d.range.end.character,
        );
        seen.insert(key, true).is_none()
    });

    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::PgCatalogKeyword;

    fn sample_catalog_for_pg(version_num: Option<u32>) -> PgSchemaCatalog {
        PgSchemaCatalog {
            server_version: version_num.map(|n| format!("{}.{}", n / 10_000, n % 10_000)),
            server_version_num: version_num,
            schemas: vec!["analytics".into(), "public".into()],
            relations: vec![
                PgCatalogRelation {
                    schema: "public".into(),
                    name: "orders".into(),
                    kind: "table".into(),
                    columns: vec![
                        PgCatalogColumn {
                            name: "id".into(),
                            type_name: "bigint".into(),
                            nullable: false,
                            is_primary_key: true,
                        },
                        PgCatalogColumn {
                            name: "customer_id".into(),
                            type_name: "bigint".into(),
                            nullable: false,
                            is_primary_key: false,
                        },
                        PgCatalogColumn {
                            name: "amount_krw".into(),
                            type_name: "integer".into(),
                            nullable: false,
                            is_primary_key: false,
                        },
                        PgCatalogColumn {
                            name: "status".into(),
                            type_name: "varchar".into(),
                            nullable: false,
                            is_primary_key: false,
                        },
                    ],
                },
                PgCatalogRelation {
                    schema: "public".into(),
                    name: "customers".into(),
                    kind: "table".into(),
                    columns: vec![
                        PgCatalogColumn {
                            name: "id".into(),
                            type_name: "bigint".into(),
                            nullable: false,
                            is_primary_key: true,
                        },
                        PgCatalogColumn {
                            name: "segment".into(),
                            type_name: "varchar".into(),
                            nullable: false,
                            is_primary_key: false,
                        },
                    ],
                },
                PgCatalogRelation {
                    schema: "analytics".into(),
                    name: "cohort_retention".into(),
                    kind: "view".into(),
                    columns: vec![PgCatalogColumn {
                        name: "cohort_month".into(),
                        type_name: "date".into(),
                        nullable: false,
                        is_primary_key: false,
                    }],
                },
            ],
            keywords: vec![PgCatalogKeyword {
                word: "tablesample".into(),
                category: "T".into(),
            }],
            functions: vec![PgCatalogFunction {
                schema: "public".into(),
                name: "similarity".into(),
                args: "text, text".into(),
                return_type: "real".into(),
                is_aggregate: false,
                is_window: false,
            }],
        }
    }

    fn sample_catalog() -> PgSchemaCatalog {
        sample_catalog_for_pg(Some(160_004))
    }

    #[test]
    fn alias_qualified_schema_qualified_and_from_completions_rank_accurately() {
        let catalog = sample_catalog();

        // 1. Alias dot completion (`o.am` -> `amount_krw` from `public.orders`)
        let sql = "SELECT o.am FROM public.orders o JOIN public.customers c ON c.id = o.customer_id;";
        let offset = sql.find("o.am").unwrap() + "o.am".len();
        let rope = Rope::from(sql);
        let items = compute_sql_completions(sql, &rope, offset, &catalog);
        assert_eq!(items.first().map(|i| i.label.as_str()), Some("amount_krw"));

        // 2. Schema dot completion (`analytics.` -> `cohort_retention`)
        let sql2 = "SELECT * FROM analytics.";
        let rope2 = Rope::from(sql2);
        let items2 = compute_sql_completions(sql2, &rope2, sql2.len(), &catalog);
        assert_eq!(
            items2.first().map(|i| i.label.as_str()),
            Some("cohort_retention")
        );

        // 3. FROM relation completion (`FROM ord` -> `orders`)
        let sql3 = "SELECT * FROM ord";
        let rope3 = Rope::from(sql3);
        let items3 = compute_sql_completions(sql3, &rope3, sql3.len(), &catalog);
        assert_eq!(items3.first().map(|i| i.label.as_str()), Some("orders"));

        // 4. Suppressed inside comments & string literals
        let sql4 = "-- select\nSELECT 'from ord' FROM orders;";
        let rope4 = Rope::from(sql4);
        assert!(compute_sql_completions(sql4, &rope4, 7, &catalog).is_empty());
        let in_str = sql4.find("ord'").unwrap() + 2;
        assert!(compute_sql_completions(sql4, &rope4, in_str, &catalog).is_empty());
    }

    #[test]
    fn hover_resolves_alias_columns_tables_and_pg_functions() {
        let catalog = sample_catalog();
        let sql = "SELECT COALESCE(o.amount_krw, 0), similarity('a', 'b') FROM public.orders o;";
        let rope = Rope::from(sql);

        let col_offset = sql.find("amount_krw").unwrap() + 2;
        let col_hover = compute_sql_hover(sql, &rope, col_offset, &catalog).unwrap();
        let HoverContents::Markup(m) = col_hover.contents else {
            panic!("expected markup hover");
        };
        assert!(m.value.contains("public.orders.amount_krw"));
        assert!(m.value.contains("integer"));

        let tbl_offset = sql.find("orders").unwrap() + 2;
        let tbl_hover = compute_sql_hover(sql, &rope, tbl_offset, &catalog).unwrap();
        let HoverContents::Markup(tm) = tbl_hover.contents else {
            panic!("expected markup hover");
        };
        assert!(tm.value.contains("public.orders"));
        assert!(tm.value.contains("amount_krw"));

        let fn_offset = sql.find("COALESCE").unwrap() + 2;
        let fn_hover = compute_sql_hover(sql, &rope, fn_offset, &catalog).unwrap();
        let HoverContents::Markup(fm) = fn_hover.contents else {
            panic!("expected markup hover");
        };
        assert!(fm.value.contains("COALESCE("));

        let ext_offset = sql.find("similarity").unwrap() + 2;
        let ext_hover = compute_sql_hover(sql, &rope, ext_offset, &catalog).unwrap();
        let HoverContents::Markup(em) = ext_hover.contents else {
            panic!("expected markup hover");
        };
        assert!(em.value.contains("public.similarity(text, text) -> real"));
        assert!(em.value.contains("PG 16.4"));
    }

    #[test]
    fn real_time_diagnostics_catch_broken_sql_without_false_positives_on_valid_pg() {
        let catalog = sample_catalog();
        let valid_queries = [
            "SELECT c.segment, COUNT(o.id) AS cnt FROM public.orders o JOIN public.customers c ON c.id = o.customer_id WHERE o.status IN ('paid', 'shipping') GROUP BY c.segment ORDER BY cnt DESC LIMIT 20;",
            "WITH cte AS (SELECT id, amount_krw FROM public.orders) SELECT id::text, metadata->>'tier' FROM cte;",
            "SELECT DISTINCT ON (customer_id) id, customer_id FROM public.orders ORDER BY customer_id, id DESC;",
            "INSERT INTO public.orders (id, status) VALUES (1, 'paid') ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status RETURNING *;",
            "DO $$ BEGIN RAISE NOTICE 'hello; world'; END; $$;",
            "BEGIN; UPDATE public.orders SET status = 'paid' WHERE id = 1; COMMIT;",
            "EXPLAIN ANALYZE SELECT * FROM public.orders LIMIT 10;",
            "SELECT current_database() AS database, current_user AS user_name, version();",
        ];
        for q in valid_queries {
            let rope = Rope::from(q);
            let diags = collect_editor_diagnostics(q, &rope, &catalog, None);
            assert!(
                diags.is_empty(),
                "valid PostgreSQL query must have 0 diagnostics, got {diags:?} for: {q}"
            );
        }

        // Broken SQL: syntax error in query 2 must NOT flag valid query 1
        let broken = "SELECT id FROM public.orders LIMIT 5;\nSELECT * FROM WHERE id = 1;";
        let rope = Rope::from(broken);
        let diags = collect_editor_diagnostics(broken, &rope, &catalog, None);
        assert!(
            !diags.is_empty(),
            "expected syntax diagnostic for `SELECT * FROM WHERE id = 1;`"
        );
        assert!(
            diags.iter().all(|d| d.range.start.line >= 1),
            "diagnostic must stay on broken query line 2, got {diags:?}"
        );

        // EXPLAIN with valid inner SQL -> 0 diagnostics; EXPLAIN with broken inner SQL -> flagged!
        let valid_explain = "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT id FROM public.orders;";
        assert!(
            collect_editor_diagnostics(valid_explain, &Rope::from(valid_explain), &catalog, None)
                .is_empty()
        );
        let broken_explain = "EXPLAIN (ANALYZE, BUFFERS) SELECT * FROM WHERE id = 1;";
        assert!(
            !collect_editor_diagnostics(
                broken_explain,
                &Rope::from(broken_explain),
                &catalog,
                None
            )
            .is_empty()
        );
        let typo_explain = "EXPALIN SELECT 1;";
        assert!(
            !collect_editor_diagnostics(typo_explain, &Rope::from(typo_explain), &catalog, None)
                .is_empty()
        );
    }

    #[test]
    fn version_aware_completions_filter_keywords_explain_options_and_functions_by_pg_version() {
        let pg14 = sample_catalog_for_pg(Some(140_012));
        let pg16 = sample_catalog_for_pg(Some(160_004));
        let pg17 = sample_catalog_for_pg(Some(170_002));
        let pg18 = sample_catalog_for_pg(Some(180_000));

        // 1. `MERGE INTO` starter keyword: absent on PG 14, present on PG 16+
        let merge_sql = "MER";
        let merge_rope = Rope::from(merge_sql);
        assert!(
            !compute_sql_completions(merge_sql, &merge_rope, merge_sql.len(), &pg14)
                .iter()
                .any(|c| c.label == "MERGE INTO")
        );
        assert!(
            compute_sql_completions(merge_sql, &merge_rope, merge_sql.len(), &pg16)
                .iter()
                .any(|c| c.label == "MERGE INTO")
        );

        // 2. EXPLAIN (...) options adapt across PG 14 -> PG 16 (GENERIC_PLAN) -> PG 17 (MEMORY/SERIALIZE)
        let exp_gen = "EXPLAIN (GEN";
        let exp_gen_rope = Rope::from(exp_gen);
        assert!(
            !compute_sql_completions(exp_gen, &exp_gen_rope, exp_gen.len(), &pg14)
                .iter()
                .any(|c| c.label == "GENERIC_PLAN")
        );
        assert!(
            compute_sql_completions(exp_gen, &exp_gen_rope, exp_gen.len(), &pg16)
                .iter()
                .any(|c| c.label == "GENERIC_PLAN")
        );

        let exp_mem = "EXPLAIN (ANALYZE, MEM";
        let exp_mem_rope = Rope::from(exp_mem);
        assert!(
            !compute_sql_completions(exp_mem, &exp_mem_rope, exp_mem.len(), &pg16)
                .iter()
                .any(|c| c.label == "MEMORY")
        );
        assert!(
            compute_sql_completions(exp_mem, &exp_mem_rope, exp_mem.len(), &pg17)
                .iter()
                .any(|c| c.label == "MEMORY")
        );

        // 3. Built-in functions: `UUIDV7` only on PG 18+ unless provided by an installed extension
        let uuid_sql = "SELECT uuidv";
        let uuid_rope = Rope::from(uuid_sql);
        assert!(
            !compute_sql_completions(uuid_sql, &uuid_rope, uuid_sql.len(), &pg16)
                .iter()
                .any(|c| c.label.eq_ignore_ascii_case("uuidv7"))
        );
        assert!(
            compute_sql_completions(uuid_sql, &uuid_rope, uuid_sql.len(), &pg18)
                .iter()
                .any(|c| c.label.eq_ignore_ascii_case("uuidv7"))
        );

        // 4. Live server keywords (`tablesample`) and extension functions (`similarity`) appear
        let ext_sql = "SELECT sim";
        let ext_rope = Rope::from(ext_sql);
        assert!(
            compute_sql_completions(ext_sql, &ext_rope, ext_sql.len(), &pg14)
                .iter()
                .any(|c| c.label == "similarity")
        );
        let kw_sql = "SELECT * FROM public.orders TABLESAM";
        let kw_rope = Rope::from(kw_sql);
        assert!(
            compute_sql_completions(kw_sql, &kw_rope, kw_sql.len(), &pg14)
                .iter()
                .any(|c| c.label == "TABLESAMPLE")
        );
    }

    #[test]
    fn version_compatibility_diagnostics_flag_newer_pg_syntax_without_false_positives() {
        let mut pg12 = sample_catalog_for_pg(Some(120_018));
        let pg14 = sample_catalog_for_pg(Some(140_012));
        let pg16 = sample_catalog_for_pg(Some(160_004));
        let pg17 = sample_catalog_for_pg(Some(170_002));
        let pg18 = sample_catalog_for_pg(Some(180_000));

        // MERGE INTO: warned on PG 14, clean on PG 16; MERGE ... RETURNING warned on PG 16, clean on PG 17
        let merge_sql = "MERGE INTO public.orders o USING public.customers c ON o.customer_id = c.id WHEN MATCHED THEN DO NOTHING;";
        assert!(
            collect_editor_diagnostics(merge_sql, &Rope::from(merge_sql), &pg14, None)
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Warning && d.message.contains("15+"))
        );
        assert!(
            collect_editor_diagnostics(merge_sql, &Rope::from(merge_sql), &pg16, None).is_empty()
        );

        let merge_ret = "MERGE INTO public.orders o USING public.customers c ON o.customer_id = c.id WHEN MATCHED THEN DO NOTHING RETURNING o.id;";
        assert!(
            collect_editor_diagnostics(merge_ret, &Rope::from(merge_ret), &pg16, None)
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Warning && d.message.contains("17+"))
        );
        assert!(
            collect_editor_diagnostics(merge_ret, &Rope::from(merge_ret), &pg17, None).is_empty()
        );

        // EXPLAIN (MEMORY) & JSON_TABLE: warned on PG 16, clean on PG 17
        let exp_mem = "EXPLAIN (ANALYZE, MEMORY) SELECT id FROM public.orders;";
        assert!(
            collect_editor_diagnostics(exp_mem, &Rope::from(exp_mem), &pg16, None)
                .iter()
                .any(|d| d.message.contains("17+"))
        );
        assert!(
            collect_editor_diagnostics(exp_mem, &Rope::from(exp_mem), &pg17, None).is_empty()
        );

        let json_tbl = "SELECT * FROM JSON_TABLE('[{\"a\":1}]'::jsonb, '$[*]' COLUMNS (a int PATH '$.a'));";
        assert!(
            collect_editor_diagnostics(json_tbl, &Rope::from(json_tbl), &pg16, None)
                .iter()
                .any(|d| d.message.contains("17+"))
        );
        assert!(
            collect_editor_diagnostics(json_tbl, &Rope::from(json_tbl), &pg17, None).is_empty()
        );

        // uuidv7(): warned on PG 17, clean on PG 18
        let uuid7 = "SELECT uuidv7();";
        assert!(
            collect_editor_diagnostics(uuid7, &Rope::from(uuid7), &pg17, None)
                .iter()
                .any(|d| d.message.contains("18+"))
        );
        assert!(collect_editor_diagnostics(uuid7, &Rope::from(uuid7), &pg18, None).is_empty());

        // gen_random_uuid() on PG 12: warned when absent from pg_proc, CLEAN when provided by pgcrypto!
        let gen_uuid = "SELECT gen_random_uuid();";
        assert!(
            collect_editor_diagnostics(gen_uuid, &Rope::from(gen_uuid), &pg12, None)
                .iter()
                .any(|d| d.message.contains("13+"))
        );
        pg12.functions.push(PgCatalogFunction {
            schema: "public".into(),
            name: "gen_random_uuid".into(),
            args: String::new(),
            return_type: "uuid".into(),
            is_aggregate: false,
            is_window: false,
        });
        assert!(
            collect_editor_diagnostics(gen_uuid, &Rope::from(gen_uuid), &pg12, None).is_empty(),
            "extension-provided gen_random_uuid() on PG 12 must not trigger a false warning"
        );

        // Commented-out or string-literal PG 18 syntax must NEVER trigger a version warning on PG 14
        let in_comment = "-- MERGE INTO t; EXPLAIN (MEMORY) SELECT uuidv7();\nSELECT 'MERGE INTO' AS note;";
        assert!(
            collect_editor_diagnostics(in_comment, &Rope::from(in_comment), &pg14, None).is_empty()
        );
    }

    #[test]
    fn completion_ranking_and_auto_trigger_rules_behave_naturally() {
        let mut catalog = sample_catalog();
        catalog.relations.push(PgCatalogRelation {
            schema: "public".into(),
            name: "order_v2".into(),
            kind: "table".into(),
            columns: Vec::new(),
        });

        // 1. Curated starter order on empty buffer (SELECT first, NOT alphabetical ALTER TABLE)
        let empty = "";
        let empty_items = compute_sql_completions(empty, &Rope::from(empty), 0, &catalog);
        assert_eq!(empty_items.first().map(|i| i.label.as_str()), Some("SELECT"));
        assert_eq!(empty_items.get(1).map(|i| i.label.as_str()), Some("WITH"));

        // 2. Clause keyword ranking: `SELECT * f` -> `FROM` #1 (not FALSE/FETCH FIRST/FILTER)
        let from_sql = "SELECT * f";
        let from_items = compute_sql_completions(from_sql, &Rope::from(from_sql), from_sql.len(), &catalog);
        assert_eq!(from_items.first().map(|i| i.label.as_str()), Some("FROM"));

        // 3. `SELECT se` -> `SELECT` #1 (not SEARCH BREADTH FIRST)
        let sel_sql = "SELECT se";
        let sel_items = compute_sql_completions(sel_sql, &Rope::from(sel_sql), sel_sql.len(), &catalog);
        assert_eq!(sel_items.first().map(|i| i.label.as_str()), Some("SELECT"));

        // 4. After relation (`SELECT * FROM orders w`) -> `WHERE` #1
        let where_sql = "SELECT * FROM orders w";
        let where_items = compute_sql_completions(
            where_sql,
            &Rope::from(where_sql),
            where_sql.len(),
            &catalog,
        );
        assert_eq!(where_items.first().map(|i| i.label.as_str()), Some("WHERE"));

        // 5. Auto-trigger on space after `FROM ` opens tables; double-space dismisses
        let after_from_space = "SELECT * FROM ";
        let rel_items = compute_sql_completions_with_trigger(
            after_from_space,
            &Rope::from(after_from_space),
            after_from_space.len(),
            &catalog,
            false,
        );
        assert!(
            rel_items.iter().any(|i| i.label == "orders"),
            "typing space after FROM must auto-suggest tables"
        );
        let double_space = "SELECT * FROM  ";
        assert!(
            compute_sql_completions_with_trigger(
                double_space,
                &Rope::from(double_space),
                double_space.len(),
                &catalog,
                false,
            )
            .is_empty(),
            "double space must not re-open completion popup"
        );

        // 6. Auto-trigger on `EXPLAIN (` opens EXPLAIN options; regular `(` does not
        let explain_paren = "EXPLAIN (";
        let exp_items = compute_sql_completions_with_trigger(
            explain_paren,
            &Rope::from(explain_paren),
            explain_paren.len(),
            &catalog,
            false,
        );
        assert_eq!(exp_items.first().map(|i| i.label.as_str()), Some("ANALYZE"));
        let normal_paren = "SELECT COUNT(";
        assert!(
            compute_sql_completions_with_trigger(
                normal_paren,
                &Rope::from(normal_paren),
                normal_paren.len(),
                &catalog,
                false,
            )
            .is_empty()
        );

        // 7. Auto-trigger suppresses numeric literals (`LIMIT 20`) while keeping digits in identifiers (`order_v2`)
        let limit_num = "SELECT * FROM orders LIMIT 2";
        assert!(
            compute_sql_completions_with_trigger(
                limit_num,
                &Rope::from(limit_num),
                limit_num.len(),
                &catalog,
                false,
            )
            .is_empty()
        );
        let ident_digit = "SELECT * FROM order_v2";
        let digit_items = compute_sql_completions_with_trigger(
            ident_digit,
            &Rope::from(ident_digit),
            ident_digit.len(),
            &catalog,
            false,
        );
        assert_eq!(
            digit_items.first().map(|i| i.label.as_str()),
            Some("order_v2")
        );

        // 8. Space after `WHERE ` with table in scope auto-suggests table columns; space after `SELECT * ` does not spam
        let where_space = "SELECT * FROM orders WHERE ";
        let where_cols = compute_sql_completions_with_trigger(
            where_space,
            &Rope::from(where_space),
            where_space.len(),
            &catalog,
            false,
        );
        assert!(where_cols.iter().any(|i| i.label == "amount_krw"));

        let star_space = "SELECT * ";
        assert!(
            compute_sql_completions_with_trigger(
                star_space,
                &Rope::from(star_space),
                star_space.len(),
                &catalog,
                false,
            )
            .is_empty()
        );

        // 9. Line comment ending with a period (`.`) must NEVER be mistaken for `qualifier.`!
        let after_comment_dot = "-- SQL 쿼리를 입력하고 실행하세요.\nESELECT current_database();";
        let caret = after_comment_dot.find("ESELECT").unwrap() + 1;
        let items = compute_sql_completions_with_trigger(
            after_comment_dot,
            &Rope::from(after_comment_dot),
            caret,
            &catalog,
            false,
        );
        assert_eq!(items.first().map(|i| i.label.as_str()), Some("EXPLAIN"));
        // Because `SELECT` immediately follows the caret, accepting `EXPLAIN` inserts a trailing space.
        let Some(CompletionTextEdit::Edit(edit)) = items[0].text_edit.as_ref() else {
            panic!("expected text_edit on EXPLAIN completion");
        };
        assert_eq!(edit.new_text, "EXPLAIN ");

        // Hover on `orders` right after a period-terminated comment must still resolve the table.
        let hover_after_comment = "-- 주문 테이블 조회.\nSELECT * FROM orders;";
        let orders_off = hover_after_comment.find("orders").unwrap() + 1;
        assert!(
            compute_sql_hover(
                hover_after_comment,
                &Rope::from(hover_after_comment),
                orders_off,
                &catalog,
            )
            .is_some()
        );
    }

    #[test]
    fn quoted_identifiers_and_pg15_json_object_function_behave_accurately() {
        // CR14: Mixed-case `"Orders"` and spaced `"order items"` coexist with `orders` and quote on insert.
        let mut catalog = sample_catalog_for_pg(Some(150_015));
        catalog.relations.push(PgCatalogRelation {
            schema: "public".into(),
            name: "Orders".into(),
            kind: "table".into(),
            columns: vec![PgCatalogColumn {
                name: "OrderTotal".into(),
                type_name: "numeric".into(),
                nullable: false,
                is_primary_key: false,
            }],
        });
        catalog.relations.push(PgCatalogRelation {
            schema: "public".into(),
            name: "order items".into(),
            kind: "table".into(),
            columns: Vec::new(),
        });

        let from_sql = "SELECT * FROM ord";
        let items = compute_sql_completions(from_sql, &Rope::from(from_sql), from_sql.len(), &catalog);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"orders"), "expected lowercase orders in {labels:?}");
        assert!(labels.contains(&"\"Orders\""), "expected quoted \"Orders\" in {labels:?}");
        assert!(
            labels.contains(&"\"order items\""),
            "expected quoted \"order items\" in {labels:?}"
        );

        // Hover on `"Orders"` resolves the mixed-case table (with OrderTotal), NOT lowercase `orders`.
        let hover_sql = "SELECT * FROM \"Orders\";";
        let off = hover_sql.find("Orders").unwrap() + 1;
        let hover = compute_sql_hover(hover_sql, &Rope::from(hover_sql), off, &catalog).unwrap();
        let HoverContents::Markup(m) = hover.contents else {
            panic!("expected markup hover");
        };
        assert!(m.value.contains("OrderTotal"), "hover must resolve quoted \"Orders\": {}", m.value);

        // CR16: Classic PG 9.4+ `json_object(text[])` must NOT warn on PG 15, while PG 16+ constructors MUST warn.
        let pg15_fn = "SELECT json_object(ARRAY['a', '1', 'b', '2']);";
        assert!(
            collect_editor_diagnostics(pg15_fn, &Rope::from(pg15_fn), &catalog, None).is_empty(),
            "classic json_object(text[]) must not trigger a PG 16+ warning on PG 15"
        );
        for pg16_ctor in [
            "SELECT json_object('a' VALUE 1);",
            "SELECT json_object('a': 1);",
            "SELECT json_object();",
        ] {
            assert!(
                collect_editor_diagnostics(pg16_ctor, &Rope::from(pg16_ctor), &catalog, None)
                    .iter()
                    .any(|d| d.severity == DiagnosticSeverity::Warning && d.message.contains("16+")),
                "PG 16+ constructor `{pg16_ctor}` must warn on PG 15"
            );
        }
    }
}
