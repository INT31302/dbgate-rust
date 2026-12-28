//! DataGrip-style SQL `WHERE` clause formatting, cell-value predicate builders,
//! quick-insert snippets, and context-aware autocomplete for `PgDataGridView`.

use crate::backend::{PgColumnMeta, PgFilterOperator, PgSortDirection, PgTableFilterInput, PgTableSortInput};
use dbgate_core::{PgEditorKind, PgTypeClass, classify_pg_type, detect_pg_editor_kind, normalize_custom_where_clause, quote_sql_ident};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CellFilterOp {
    Equals,
    NotEquals,
    Gte,
    Lte,
    IsNull,
    IsNotNull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhereCombinator {
    Replace,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WhereSnippet {
    pub label: &'static str,
    pub detail: &'static str,
    pub insert: String,
    pub cursor_back_chars: usize,
    pub separator_before: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SuggestionKind {
    Column,
    Operator,
    Keyword,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WhereSuggestion {
    pub kind: SuggestionKind,
    pub label: String,
    pub detail: String,
    pub badge: Option<&'static str>,
    pub insert: String,
    pub replace_range: Range<usize>,
    pub cursor_back_chars: usize,
}

const RESERVED_SQL_KEYWORDS: &[&str] = &[
    "all", "analyse", "analyze", "and", "any", "array", "as", "asc", "asymmetric",
    "authorization", "between", "binary", "both", "by", "case", "cast", "check", "collate",
    "column", "concurrently", "constraint", "create", "cross", "current_catalog", "current_date",
    "current_role", "current_schema", "current_time", "current_timestamp", "current_user",
    "default", "deferrable", "delete", "desc", "distinct", "do", "else", "end", "except",
    "false", "fetch", "for", "foreign", "freeze", "from", "full", "grant", "group", "having",
    "ilike", "in", "index", "initially", "inner", "insert", "intersect", "into", "is", "isnull",
    "join", "key", "lateral", "leading", "left", "like", "limit", "localtime", "localtimestamp",
    "natural", "not", "notnull", "null", "offset", "on", "only", "or", "order", "outer",
    "overlaps", "placing", "primary", "references", "returning", "right", "schema", "select",
    "session_user", "set", "similar", "some", "symmetric", "table", "then", "to", "trailing",
    "true", "union", "unique", "update", "user", "using", "values", "variadic", "verbose", "view",
    "when", "where", "window", "with",
];

/// Formats a PostgreSQL column identifier cleanly: leaves simple lowercase non-reserved
/// identifiers unquoted (DataGrip style) and double-quotes everything else.
pub fn format_sql_ident(name: &str) -> String {
    let mut chars = name.chars();
    let simple = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !RESERVED_SQL_KEYWORDS.contains(&name);
    if simple {
        name.to_owned()
    } else {
        quote_sql_ident(name)
    }
}

pub fn quote_sql_string(val: &str) -> String {
    format!("'{}'", val.replace('\'', "''"))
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

fn is_clean_sql_number(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let body = s.strip_prefix('-').unwrap_or(s);
    if body.is_empty() {
        return false;
    }
    let mut dot_seen = false;
    let mut digit_seen = false;
    for ch in body.chars() {
        if ch.is_ascii_digit() {
            digit_seen = true;
        } else if ch == '.' && !dot_seen {
            dot_seen = true;
        } else {
            return false;
        }
    }
    digit_seen && !body.ends_with('.')
}

pub(super) fn is_range_comparable_column(col: &PgColumnMeta) -> bool {
    classify_pg_type(&col.type_name).is_numeric() || detect_pg_editor_kind(&col.type_name).is_temporal()
}

/// Formats a SQL predicate for filtering by a concrete grid cell value.
pub(super) fn format_cell_filter_predicate(
    col: &PgColumnMeta,
    cell: Option<&str>,
    op: CellFilterOp,
) -> String {
    let ident = format_sql_ident(&col.name);
    match op {
        CellFilterOp::IsNull => return format!("{ident} IS NULL"),
        CellFilterOp::IsNotNull => return format!("{ident} IS NOT NULL"),
        _ => {}
    }
    let Some(raw) = cell else {
        return match op {
            CellFilterOp::NotEquals => format!("{ident} IS NOT NULL"),
            _ => format!("{ident} IS NULL"),
        };
    };

    let needs_text_cast = lacks_equality_operator(&col.type_name);
    let lhs = if needs_text_cast {
        format!("{ident}::text")
    } else {
        ident
    };

    let rhs = if needs_text_cast {
        quote_sql_string(raw)
    } else if classify_pg_type(&col.type_name).is_numeric() && is_clean_sql_number(raw) {
        raw.trim().to_owned()
    } else if detect_pg_editor_kind(&col.type_name) == PgEditorKind::Boolean {
        match raw.trim().to_ascii_lowercase().as_str() {
            "t" | "true" => "true".to_owned(),
            "f" | "false" => "false".to_owned(),
            _ => quote_sql_string(raw),
        }
    } else {
        quote_sql_string(raw)
    };

    let op_sql = match op {
        CellFilterOp::Equals => "=",
        CellFilterOp::NotEquals => "!=",
        CellFilterOp::Gte => ">=",
        CellFilterOp::Lte => "<=",
        CellFilterOp::IsNull | CellFilterOp::IsNotNull => unreachable!(),
    };
    format!("{lhs} {op_sql} {rhs}")
}

/// Combines a new SQL predicate with an existing `WHERE` input value using Replace / AND / OR,
/// automatically parenthesizing an existing expression containing top-level `OR` when appending `AND`.
pub(super) fn append_where_predicate(
    existing: &str,
    combinator: WhereCombinator,
    predicate: &str,
) -> String {
    if combinator == WhereCombinator::Replace {
        return predicate.to_owned();
    }
    let base = normalize_custom_where_clause(existing)
        .ok()
        .flatten()
        .unwrap_or_else(|| existing.trim().to_owned());
    if base.is_empty() {
        return predicate.to_owned();
    }
    match combinator {
        WhereCombinator::Replace => predicate.to_owned(),
        WhereCombinator::And => {
            if has_top_level_or(&base) {
                format!("({base}) AND {predicate}")
            } else {
                format!("{base} AND {predicate}")
            }
        }
        WhereCombinator::Or => format!("{base} OR {predicate}"),
    }
}

fn has_top_level_or(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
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
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            depth += 1;
            i += 1;
            continue;
        }
        if b == b')' {
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if depth == 0 && (b.is_ascii_alphabetic() || b == b'_') {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if sql[start..i].eq_ignore_ascii_case("or") {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

fn escape_like_literal(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 4);
    for ch in val.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Converts structured filters (e.g., from `⌘↓` FK related-table jumps) into editable SQL `WHERE`.
pub fn format_filters_to_where(filters: &[PgTableFilterInput]) -> String {
    let parts: Vec<String> = filters
        .iter()
        .filter_map(|flt| {
            let col = format_sql_ident(&flt.column);
            match flt.operator {
                PgFilterOperator::IsNull => Some(format!("{col} IS NULL")),
                PgFilterOperator::IsNotNull => Some(format!("{col} IS NOT NULL")),
                op => {
                    let val = flt.value.as_deref()?;
                    Some(match op {
                        PgFilterOperator::Equals => format!("{col} = {}", quote_sql_string(val)),
                        PgFilterOperator::NotEquals => {
                            format!("{col} != {}", quote_sql_string(val))
                        }
                        PgFilterOperator::Contains => format!(
                            "{col}::text ILIKE {}",
                            quote_sql_string(&format!("%{}%", escape_like_literal(val)))
                        ),
                        PgFilterOperator::StartsWith => format!(
                            "{col}::text ILIKE {}",
                            quote_sql_string(&format!("{}%", escape_like_literal(val)))
                        ),
                        PgFilterOperator::EndsWith => format!(
                            "{col}::text ILIKE {}",
                            quote_sql_string(&format!("%{}", escape_like_literal(val)))
                        ),
                        PgFilterOperator::Gt => format!("{col} > {}", quote_sql_string(val)),
                        PgFilterOperator::Gte => format!("{col} >= {}", quote_sql_string(val)),
                        PgFilterOperator::Lt => format!("{col} < {}", quote_sql_string(val)),
                        PgFilterOperator::Lte => format!("{col} <= {}", quote_sql_string(val)),
                        PgFilterOperator::IsNull | PgFilterOperator::IsNotNull => unreachable!(),
                    })
                }
            }
        })
        .collect();
    parts.join(" AND ")
}

/// Builds a runnable `SELECT` query for "Open in SQL tab" reflecting active `WHERE`, quick search,
/// `ORDER BY`, and `LIMIT`.
pub(super) fn build_open_in_sql_query(
    schema: &str,
    table: &str,
    where_clause: Option<&str>,
    quick_filter: Option<&str>,
    columns: &[PgColumnMeta],
    sort: &[PgTableSortInput],
    limit: usize,
) -> String {
    let mut sql = format!(
        "SELECT *\nFROM {}.{}",
        quote_sql_ident(schema),
        quote_sql_ident(table)
    );

    let mut where_parts: Vec<String> = Vec::new();
    if let Some(raw) = where_clause {
        let cleaned = normalize_custom_where_clause(raw)
            .ok()
            .flatten()
            .unwrap_or_else(|| raw.trim().to_owned());
        if !cleaned.is_empty() {
            where_parts.push(cleaned);
        }
    }
    if let Some(q) = quick_filter.map(str::trim).filter(|s| !s.is_empty())
        && !columns.is_empty()
    {
        let pat = quote_sql_string(&format!("%{}%", escape_like_literal(q)));
        let or_terms: Vec<String> = columns
            .iter()
            .map(|c| format!("{}::text ILIKE {pat}", format_sql_ident(&c.name)))
            .collect();
        where_parts.push(format!("({})", or_terms.join(" OR ")));
    }

    if where_parts.len() == 1 {
        sql.push_str(&format!("\nWHERE {}", where_parts[0]));
    } else if where_parts.len() > 1 {
        let wrapped: Vec<String> = where_parts
            .into_iter()
            .map(|p| format!("({p})"))
            .collect();
        sql.push_str(&format!("\nWHERE {}", wrapped.join("\n  AND ")));
    }

    if !sort.is_empty() {
        let order_parts: Vec<String> = sort
            .iter()
            .map(|s| {
                let dir = match s.direction {
                    PgSortDirection::Asc => "ASC",
                    PgSortDirection::Desc => "DESC",
                };
                format!("{} {dir} NULLS LAST", format_sql_ident(&s.column))
            })
            .collect();
        sql.push_str(&format!("\nORDER BY {}", order_parts.join(", ")));
    }

    sql.push_str(&format!("\nLIMIT {limit};"));
    sql
}

/// Quick-insert SQL operator snippets shown in the `연산자 ▾` dropdown menu.
pub(super) fn operator_menu_snippets() -> Vec<WhereSnippet> {
    vec![
        WhereSnippet {
            label: "= ''",
            detail: tr!("같음 (문자)", "Equals (text)"),
            insert: "= ''".into(),
            cursor_back_chars: 1,
            separator_before: false,
        },
        WhereSnippet {
            label: "= ",
            detail: tr!("같음 (숫자/표현식)", "Equals (value)"),
            insert: "= ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "!= ''",
            detail: tr!("같지 않음", "Not equals"),
            insert: "!= ''".into(),
            cursor_back_chars: 1,
            separator_before: false,
        },
        WhereSnippet {
            label: "> ",
            detail: tr!("초과", "Greater than"),
            insert: "> ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: ">= ",
            detail: tr!("이상", "Greater or equal"),
            insert: ">= ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "< ",
            detail: tr!("미만", "Less than"),
            insert: "< ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "<= ",
            detail: tr!("이하", "Less or equal"),
            insert: "<= ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "ILIKE '%%'",
            detail: tr!("대소문자 무시 포함", "Contains (case-insensitive)"),
            insert: "ILIKE '%%'".into(),
            cursor_back_chars: 2,
            separator_before: true,
        },
        WhereSnippet {
            label: "NOT ILIKE '%%'",
            detail: tr!("포함 안 함", "Does not contain"),
            insert: "NOT ILIKE '%%'".into(),
            cursor_back_chars: 2,
            separator_before: false,
        },
        WhereSnippet {
            label: "IN ()",
            detail: tr!("목록에 포함", "In list"),
            insert: "IN ()".into(),
            cursor_back_chars: 1,
            separator_before: false,
        },
        WhereSnippet {
            label: "NOT IN ()",
            detail: tr!("목록에서 제외", "Not in list"),
            insert: "NOT IN ()".into(),
            cursor_back_chars: 1,
            separator_before: false,
        },
        WhereSnippet {
            label: "BETWEEN … AND …",
            detail: tr!("범위 조건", "Between range"),
            insert: "BETWEEN  AND ".into(),
            cursor_back_chars: 5,
            separator_before: false,
        },
        WhereSnippet {
            label: "IS NULL",
            detail: tr!("NULL 값", "Is null"),
            insert: "IS NULL ".into(),
            cursor_back_chars: 0,
            separator_before: true,
        },
        WhereSnippet {
            label: "IS NOT NULL",
            detail: tr!("NULL 아님", "Is not null"),
            insert: "IS NOT NULL ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "AND ",
            detail: tr!("그리고 (교집합)", "Logical AND"),
            insert: "AND ".into(),
            cursor_back_chars: 0,
            separator_before: true,
        },
        WhereSnippet {
            label: "OR ",
            detail: tr!("또는 (합집합)", "Logical OR"),
            insert: "OR ".into(),
            cursor_back_chars: 0,
            separator_before: false,
        },
        WhereSnippet {
            label: "NOT ()",
            detail: tr!("조건 부정", "Logical NOT"),
            insert: "NOT ()".into(),
            cursor_back_chars: 1,
            separator_before: false,
        },
        WhereSnippet {
            label: "->>'' = ''",
            detail: tr!("JSONB 키 텍스트 비교", "JSONB field text match"),
            insert: "->>'' = ''".into(),
            cursor_back_chars: 6,
            separator_before: true,
        },
    ]
}

/// Applies an insertion or autocomplete replacement into `text`, returning `(new_text, cursor_char_col)`.
pub(super) fn apply_snippet_replacement(
    text: &str,
    replace_range: Range<usize>,
    insert: &str,
    cursor_back_chars: usize,
) -> (String, usize) {
    let start = replace_range.start.min(text.len());
    let end = replace_range.end.min(text.len()).max(start);
    let prefix = &text[..start];
    let suffix = &text[end..];

    let needs_leading_space = !prefix.is_empty()
        && !prefix.ends_with(|c: char| c.is_whitespace() || c == '(')
        && !insert.starts_with(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | '.' | ':' | '-'));

    let mut out = String::with_capacity(text.len() + insert.len() + 2);
    out.push_str(prefix);
    if needs_leading_space {
        out.push(' ');
    }
    out.push_str(insert);
    let inserted_end_chars = out.chars().count();
    out.push_str(suffix);

    let cursor_chars = inserted_end_chars.saturating_sub(cursor_back_chars);
    (out, cursor_chars)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LexTok {
    Word { text: String, start: usize, end: usize },
    QuotedIdent { text: String, start: usize, end: usize },
    Literal,
    Operator(String),
    LParen,
    RParen,
    Comma,
}

fn lex_prefix(prefix: &str) -> Option<Vec<LexTok>> {
    let bytes = prefix.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut toks = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Inside line comment -> no completions
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if i == len {
                return None;
            }
            continue;
        }
        // Block comment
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
            if depth > 0 {
                return None;
            }
            continue;
        }
        // Single-quoted string literal (unclosed => user is typing inside string, suppress!)
        if b == b'\'' {
            i += 1;
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if !closed {
                return None;
            }
            toks.push(LexTok::Literal);
            continue;
        }
        // Double-quoted identifier
        if b == b'"' {
            let start = i;
            i += 1;
            let mut name = String::new();
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        name.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = prefix[i..].chars().next().unwrap();
                    name.push(ch);
                    i += ch.len_utf8();
                }
            }
            toks.push(LexTok::QuotedIdent {
                text: name,
                start,
                end: i,
            });
            continue;
        }
        if b == b'(' {
            toks.push(LexTok::LParen);
            i += 1;
            continue;
        }
        if b == b')' {
            toks.push(LexTok::RParen);
            i += 1;
            continue;
        }
        if b == b',' {
            toks.push(LexTok::Comma);
            i += 1;
            continue;
        }
        if matches!(b, b'=' | b'!' | b'<' | b'>' | b':' | b'-') {
            let start = i;
            i += 1;
            while i < len && matches!(bytes[i], b'=' | b'>' | b':' | b'-') {
                i += 1;
            }
            toks.push(LexTok::Operator(prefix[start..i].to_owned()));
            continue;
        }
        if b.is_ascii_digit() {
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            toks.push(LexTok::Literal);
            continue;
        }
        let ch = prefix[i..].chars().next().unwrap();
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            i += ch.len_utf8();
            while i < len {
                let next = prefix[i..].chars().next().unwrap();
                if next.is_alphanumeric() || next == '_' || next == '$' {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            toks.push(LexTok::Word {
                text: prefix[start..i].to_owned(),
                start,
                end: i,
            });
            continue;
        }
        i += ch.len_utf8();
    }

    Some(toks)
}

fn find_column<'a>(columns: &'a [PgColumnMeta], name: &str) -> Option<&'a PgColumnMeta> {
    columns
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
}

fn is_clause_starter(tok: &LexTok) -> bool {
    match tok {
        LexTok::LParen | LexTok::Comma => true,
        LexTok::Word { text, .. } => {
            text.eq_ignore_ascii_case("and")
                || text.eq_ignore_ascii_case("or")
                || text.eq_ignore_ascii_case("not")
                || text.eq_ignore_ascii_case("where")
        }
        _ => false,
    }
}

fn operators_for_column(col: &PgColumnMeta) -> Vec<(&'static str, &'static str, &'static str, usize)> {
    let class = classify_pg_type(&col.type_name);
    let editor = detect_pg_editor_kind(&col.type_name);
    if editor == PgEditorKind::Boolean {
        return vec![
            ("= true", tr!("참", "Is true"), "= true ", 0),
            ("= false", tr!("거짓", "Is false"), "= false ", 0),
            ("IS NULL", tr!("NULL 값", "Is null"), "IS NULL ", 0),
            ("IS NOT NULL", tr!("NULL 아님", "Is not null"), "IS NOT NULL ", 0),
        ];
    }
    if matches!(class, PgTypeClass::Json | PgTypeClass::Jsonb) {
        return vec![
            ("->>'' = ''", tr!("JSON 키 비교", "JSON key equals"), "->>'' = ''", 6),
            ("::text ILIKE '%%'", tr!("텍스트 포함", "Text contains"), "::text ILIKE '%%'", 2),
            ("IS NULL", tr!("NULL 값", "Is null"), "IS NULL ", 0),
            ("IS NOT NULL", tr!("NULL 아님", "Is not null"), "IS NOT NULL ", 0),
        ];
    }
    if class.is_numeric() {
        return vec![
            ("= ", tr!("같음", "Equals"), "= ", 0),
            ("!= ", tr!("같지 않음", "Not equals"), "!= ", 0),
            (">= ", tr!("이상", "Greater or equal"), ">= ", 0),
            ("<= ", tr!("이하", "Less or equal"), "<= ", 0),
            ("> ", tr!("초과", "Greater than"), "> ", 0),
            ("< ", tr!("미만", "Less than"), "< ", 0),
            ("BETWEEN … AND …", tr!("범위", "Between"), "BETWEEN  AND ", 5),
            ("IN ()", tr!("목록 포함", "In list"), "IN ()", 1),
            ("IS NULL", tr!("NULL 값", "Is null"), "IS NULL ", 0),
            ("IS NOT NULL", tr!("NULL 아님", "Is not null"), "IS NOT NULL ", 0),
        ];
    }
    if editor.is_temporal() {
        return vec![
            (">= ''", tr!("이후 (이상)", "On or after"), ">= ''", 1),
            ("<= ''", tr!("이전 (이하)", "On or before"), "<= ''", 1),
            ("= ''", tr!("같음", "Equals"), "= ''", 1),
            ("BETWEEN '' AND ''", tr!("기간 범위", "Date/time range"), "BETWEEN '' AND ''", 9),
            ("IS NULL", tr!("NULL 값", "Is null"), "IS NULL ", 0),
            ("IS NOT NULL", tr!("NULL 아님", "Is not null"), "IS NOT NULL ", 0),
        ];
    }
    // Text / varchar / uuid / default
    vec![
        ("= ''", tr!("같음", "Equals"), "= ''", 1),
        ("!= ''", tr!("같지 않음", "Not equals"), "!= ''", 1),
        ("ILIKE '%%'", tr!("포함 (대소문자 무시)", "Contains"), "ILIKE '%%'", 2),
        ("NOT ILIKE '%%'", tr!("포함 안 함", "Not contains"), "NOT ILIKE '%%'", 2),
        ("IN ()", tr!("목록 포함", "In list"), "IN ()", 1),
        ("IS NULL", tr!("NULL 값", "Is null"), "IS NULL ", 0),
        ("IS NOT NULL", tr!("NULL 아님", "Is not null"), "IS NOT NULL ", 0),
    ]
}

/// Computes context-aware DataGrip-style autocomplete suggestions at `cursor_byte` inside the
/// SQL `WHERE` input. Returns an empty `Vec` when no popup should be shown.
pub(super) fn compute_where_suggestions(
    text: &str,
    cursor_byte: usize,
    columns: &[PgColumnMeta],
    force: bool,
) -> Vec<WhereSuggestion> {
    if columns.is_empty() {
        return Vec::new();
    }
    let cursor = cursor_byte.min(text.len());
    if !text.is_char_boundary(cursor) {
        return Vec::new();
    }
    let prefix = &text[..cursor];
    let Some(toks) = lex_prefix(prefix) else {
        return Vec::new();
    };
    let ends_with_space = prefix.ends_with(char::is_whitespace);

    // Check if the cursor is currently inside a partial word/quoted token right at the end.
    let trailing_word: Option<(&str, Range<usize>)> = if !ends_with_space {
        match toks.last() {
            Some(LexTok::Word { text, start, end }) if *end == cursor => {
                Some((text.as_str(), *start..*end))
            }
            Some(LexTok::QuotedIdent { text, start, end }) if *end == cursor => {
                Some((text.as_str(), *start..*end))
            }
            _ => None,
        }
    } else {
        None
    };

    let prev_tok = if trailing_word.is_some() {
        toks.len().checked_sub(2).and_then(|i| toks.get(i))
    } else {
        toks.last()
    };

    // Case 1: Start of input or right after AND / OR / NOT / ( / , => suggest columns!
    let expecting_column = prev_tok.is_none() || prev_tok.is_some_and(is_clause_starter);
    if expecting_column {
        let (needle, range) = match trailing_word {
            Some((w, r)) => (w, r),
            None if force => ("", cursor..cursor),
            None => return Vec::new(),
        };
        let needle_lower = needle.to_ascii_lowercase();
        let mut ranked: Vec<(u8, &PgColumnMeta)> = columns
            .iter()
            .filter_map(|col| {
                let lower = col.name.to_ascii_lowercase();
                if needle_lower.is_empty() {
                    Some((0, col))
                } else if lower == needle_lower && !force {
                    // Exact match already typed; still allow Tab if another column shares prefix,
                    // otherwise keep it ranked first so Tab adds trailing space cleanly.
                    Some((0, col))
                } else if lower.starts_with(&needle_lower) {
                    Some((1, col))
                } else if lower.contains(&needle_lower) {
                    Some((2, col))
                } else {
                    None
                }
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        return ranked
            .into_iter()
            .take(8)
            .map(|(_, col)| {
                let ident = format_sql_ident(&col.name);
                let badge = if col.is_primary_key {
                    Some("PK")
                } else if col.is_foreign_key {
                    Some("FK")
                } else {
                    None
                };
                WhereSuggestion {
                    kind: SuggestionKind::Column,
                    label: col.name.clone(),
                    detail: col.type_name.clone(),
                    badge,
                    insert: format!("{ident} "),
                    replace_range: range.clone(),
                    cursor_back_chars: 0,
                }
            })
            .collect();
    }

    // Case 2: Previous token is a known column => suggest type-appropriate SQL operators!
    let prev_col = match prev_tok {
        Some(LexTok::Word { text, .. }) | Some(LexTok::QuotedIdent { text, .. }) => {
            find_column(columns, text)
        }
        _ => None,
    };
    if let Some(col) = prev_col {
        let (needle, range) = match trailing_word {
            Some((w, r)) => (w, r),
            None => ("", cursor..cursor),
        };
        if needle.is_empty() && !ends_with_space && !force {
            return Vec::new();
        }
        let needle_lower = needle.to_ascii_lowercase();
        return operators_for_column(col)
            .into_iter()
            .filter(|(label, _, insert, _)| {
                needle_lower.is_empty()
                    || label.to_ascii_lowercase().starts_with(&needle_lower)
                    || insert.to_ascii_lowercase().starts_with(&needle_lower)
            })
            .take(8)
            .map(|(label, detail, insert, back)| WhereSuggestion {
                kind: SuggestionKind::Operator,
                label: label.to_owned(),
                detail: detail.to_owned(),
                badge: None,
                insert: insert.to_owned(),
                replace_range: range.clone(),
                cursor_back_chars: back,
            })
            .collect();
    }

    // Case 3: After a completed literal / RParen / NULL / TRUE / FALSE => suggest AND / OR
    let after_predicate = match prev_tok {
        Some(LexTok::Literal | LexTok::RParen) => true,
        Some(LexTok::Word { text, .. }) => {
            text.eq_ignore_ascii_case("null")
                || text.eq_ignore_ascii_case("true")
                || text.eq_ignore_ascii_case("false")
        }
        _ => false,
    };
    if after_predicate {
        let (needle, range) = match trailing_word {
            Some((w, r)) => (w, r),
            None if force => ("", cursor..cursor),
            None => return Vec::new(),
        };
        let needle_lower = needle.to_ascii_lowercase();
        let keywords = [
            ("AND", tr!("조건 추가 (그리고)", "Combine with AND"), "AND "),
            ("OR", tr!("대안 조건 (또는)", "Combine with OR"), "OR "),
        ];
        return keywords
            .into_iter()
            .filter(|(kw, _, _)| {
                needle_lower.is_empty() || kw.to_ascii_lowercase().starts_with(&needle_lower)
            })
            .map(|(kw, detail, insert)| WhereSuggestion {
                kind: SuggestionKind::Keyword,
                label: kw.to_owned(),
                detail: detail.to_owned(),
                badge: None,
                insert: insert.to_owned(),
                replace_range: range.clone(),
                cursor_back_chars: 0,
            })
            .collect();
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, type_name: &str, pk: bool, fk: bool) -> PgColumnMeta {
        PgColumnMeta {
            name: name.into(),
            type_name: type_name.into(),
            type_oid: 0,
            nullable: true,
            has_default: false,
            is_primary_key: pk,
            is_foreign_key: fk,
            is_generated: false,
            is_identity: false,
            editable: true,
        }
    }

    #[test]
    fn formats_identifiers_and_cell_predicates() {
        assert_eq!(format_sql_ident("status"), "status");
        assert_eq!(format_sql_ident("order_no"), "order_no");
        assert_eq!(format_sql_ident("OrderNo"), "\"OrderNo\"");
        assert_eq!(format_sql_ident("user"), "\"user\"");
        assert_eq!(format_sql_ident("first name"), "\"first name\"");

        let status = col("status", "varchar", false, false);
        let amount = col("amount_krw", "integer", false, false);
        let active = col("is_active", "boolean", false, false);
        let raw_json = col("payload", "json", false, false);

        assert_eq!(
            format_cell_filter_predicate(&status, Some("paid"), CellFilterOp::Equals),
            "status = 'paid'"
        );
        assert_eq!(
            format_cell_filter_predicate(&status, Some("it's"), CellFilterOp::NotEquals),
            "status != 'it''s'"
        );
        assert_eq!(
            format_cell_filter_predicate(&status, None, CellFilterOp::Equals),
            "status IS NULL"
        );
        assert_eq!(
            format_cell_filter_predicate(&status, None, CellFilterOp::NotEquals),
            "status IS NOT NULL"
        );
        assert_eq!(
            format_cell_filter_predicate(&amount, Some("128000"), CellFilterOp::Gte),
            "amount_krw >= 128000"
        );
        assert_eq!(
            format_cell_filter_predicate(&active, Some("t"), CellFilterOp::Equals),
            "is_active = true"
        );
        assert_eq!(
            format_cell_filter_predicate(&raw_json, Some(r#"{"a":1}"#), CellFilterOp::Equals),
            r#"payload::text = '{"a":1}'"#
        );
    }

    #[test]
    fn combines_where_predicates_preserving_or_precedence() {
        assert_eq!(
            append_where_predicate("", WhereCombinator::And, "status = 'paid'"),
            "status = 'paid'"
        );
        assert_eq!(
            append_where_predicate(
                "status = 'paid' OR status = 'shipping'",
                WhereCombinator::And,
                "amount_krw >= 100000"
            ),
            "(status = 'paid' OR status = 'shipping') AND amount_krw >= 100000"
        );
        assert_eq!(
            append_where_predicate(
                "status = 'paid'",
                WhereCombinator::And,
                "amount_krw >= 100000"
            ),
            "status = 'paid' AND amount_krw >= 100000"
        );
        assert_eq!(
            append_where_predicate(
                "WHERE status = 'paid'",
                WhereCombinator::Or,
                "status = 'shipping'"
            ),
            "status = 'paid' OR status = 'shipping'"
        );
    }

    #[test]
    fn computes_context_aware_suggestions_and_cursor_placement() {
        let cols = vec![
            col("id", "bigint", true, false),
            col("status", "varchar", false, false),
            col("amount_krw", "integer", false, false),
            col("metadata", "jsonb", false, false),
        ];

        // Partial column name
        let s1 = compute_where_suggestions("st", 2, &cols, false);
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].label, "status");
        assert_eq!(s1[0].replace_range, 0..2);

        // After column + space => type-aware operators
        let s2 = compute_where_suggestions("status ", 7, &cols, false);
        assert!(s2.iter().any(|s| s.label == "ILIKE '%%'"));

        let s3 = compute_where_suggestions("metadata ", 9, &cols, false);
        assert!(s3.iter().any(|s| s.label == "->>'' = ''"));

        // Inside string literal => suppressed
        let s4 = compute_where_suggestions("status = 'pa", 12, &cols, true);
        assert!(s4.is_empty());

        // After predicate + typing 'a' => AND
        let s5 = compute_where_suggestions("status = 'paid' a", 17, &cols, false);
        assert_eq!(s5.len(), 1);
        assert_eq!(s5[0].label, "AND");

        // Snippet cursor positioning (handles multi-byte Korean text safely!)
        let (next_text, cursor_chars) =
            apply_snippet_replacement("memo ", 5..5, "ILIKE '%%'", 2);
        assert_eq!(next_text, "memo ILIKE '%%'");
        assert_eq!(cursor_chars, "memo ILIKE '%".chars().count());

        let (kr_text, kr_cursor) =
            apply_snippet_replacement("memo = '문 앞' AND ", "memo = '문 앞' AND ".len().."memo = '문 앞' AND ".len(), "status ", 0);
        assert_eq!(kr_text, "memo = '문 앞' AND status ");
        assert_eq!(kr_cursor, kr_text.chars().count());
    }

    #[test]
    fn formats_open_in_sql_tab_with_where_and_sort() {
        let cols = vec![col("id", "bigint", true, false), col("status", "varchar", false, false)];
        let sql = build_open_in_sql_query(
            "public",
            "orders",
            Some("WHERE status = 'paid' AND id > 10"),
            None,
            &cols,
            &[PgTableSortInput {
                column: "id".into(),
                direction: PgSortDirection::Desc,
            }],
            100,
        );
        assert_eq!(
            sql,
            "SELECT *\nFROM \"public\".\"orders\"\nWHERE status = 'paid' AND id > 10\nORDER BY id DESC NULLS LAST\nLIMIT 100;"
        );
    }
}
