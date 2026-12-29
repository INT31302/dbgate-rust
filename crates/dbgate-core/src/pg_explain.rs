//! PostgreSQL `EXPLAIN` / `EXPLAIN ANALYZE` SQL builder, safety classification,
//! and `FORMAT JSON` execution plan parser with exclusive time/cost & bottleneck metrics.

use crate::error::CommandError;
use crate::pg_sql::split_sql_statements;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplainMode {
    /// `EXPLAIN (FORMAT JSON, COSTS TRUE)` — plans the query without executing it.
    Estimate,
    /// `EXPLAIN (ANALYZE TRUE, BUFFERS TRUE, FORMAT JSON)` — executes the query and measures real runtime/buffers.
    Analyze,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgPlanBuffers {
    pub shared_hit: u64,
    pub shared_read: u64,
    pub shared_dirtied: u64,
    pub shared_written: u64,
    pub local_hit: u64,
    pub local_read: u64,
    pub temp_read: u64,
    pub temp_written: u64,
}

impl PgPlanBuffers {
    pub fn is_empty(&self) -> bool {
        self.shared_hit == 0
            && self.shared_read == 0
            && self.shared_dirtied == 0
            && self.shared_written == 0
            && self.local_hit == 0
            && self.local_read == 0
            && self.temp_read == 0
            && self.temp_written == 0
    }

    pub fn shared_hit_ratio(&self) -> Option<f64> {
        let total = self.shared_hit + self.shared_read;
        (total > 0).then(|| self.shared_hit as f64 / total as f64)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgPlanNode {
    pub id: usize,
    pub depth: usize,
    pub node_type: String,
    pub parent_relationship: Option<String>,
    pub relation_name: Option<String>,
    pub schema: Option<String>,
    pub alias: Option<String>,
    pub index_name: Option<String>,
    pub subplan_name: Option<String>,
    pub join_type: Option<String>,
    pub strategy: Option<String>,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub plan_rows: f64,
    pub plan_width: u64,
    pub actual_startup_time: Option<f64>,
    pub actual_total_time: Option<f64>,
    pub actual_rows: Option<f64>,
    pub actual_loops: Option<u64>,
    /// Inclusive actual time in milliseconds (`actual_total_time * actual_loops`).
    pub inclusive_time_ms: Option<f64>,
    /// Exclusive (self) actual time in milliseconds.
    pub exclusive_time_ms: Option<f64>,
    /// Share of root's total time (0.0..=1.0), present in `Analyze` mode.
    pub exclusive_time_ratio: Option<f64>,
    /// Share of root's total estimated cost (0.0..=1.0).
    pub cost_ratio: f64,
    /// Row estimation accuracy factor (`max(actual/plan, plan/actual)`), present in `Analyze` mode.
    pub row_estimate_factor: Option<f64>,
    pub details: Vec<(String, String)>,
    pub buffers: Option<PgPlanBuffers>,
    pub is_seq_scan: bool,
    pub children: Vec<PgPlanNode>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PgExplainPlan {
    pub mode: ExplainMode,
    pub sql: String,
    pub root: PgPlanNode,
    pub planning_time_ms: Option<f64>,
    pub execution_time_ms: Option<f64>,
    pub total_cost: f64,
    pub node_count: usize,
    pub raw_json: String,
    pub summary_text: String,
    pub elapsed_ms: u64,
}

fn skip_ws_and_comments(sql: &str, mut pos: usize) -> usize {
    let bytes = sql.as_bytes();
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos + 1 < bytes.len() && bytes[pos] == b'-' && bytes[pos + 1] == b'-' {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            continue;
        }
        if pos + 1 < bytes.len() && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
            let mut depth = 0usize;
            while pos < bytes.len() {
                if pos + 1 < bytes.len() && bytes[pos] == b'/' && bytes[pos + 1] == b'*' {
                    depth += 1;
                    pos += 2;
                } else if pos + 1 < bytes.len() && bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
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
        return pos;
    }
}

fn read_word(sql: &str, pos: usize) -> Option<(&str, usize)> {
    let bytes = sql.as_bytes();
    if pos >= bytes.len() || !(bytes[pos].is_ascii_alphabetic() || bytes[pos] == b'_') {
        return None;
    }
    let mut end = pos + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some((&sql[pos..end], end))
}

/// Strips a leading `EXPLAIN [ (options) | ANALYZE | VERBOSE ]` prefix if present,
/// returning the byte offset in `sql` where the inner SQL statement starts.
pub fn strip_explain_prefix_offset(sql: &str) -> Option<usize> {
    let pos = skip_ws_and_comments(sql, 0);
    let (word, mut cursor) = read_word(sql, pos)?;
    if !word.eq_ignore_ascii_case("explain") {
        return None;
    }
    cursor = skip_ws_and_comments(sql, cursor);
    let bytes = sql.as_bytes();
    if bytes.get(cursor) == Some(&b'(') {
        let mut depth = 0usize;
        while cursor < bytes.len() {
            match bytes[cursor] {
                b'(' => {
                    depth += 1;
                    cursor += 1;
                }
                b')' => {
                    depth = depth.saturating_sub(1);
                    cursor += 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => cursor += 1,
            }
        }
        cursor = skip_ws_and_comments(sql, cursor);
    } else {
        loop {
            let next_pos = skip_ws_and_comments(sql, cursor);
            let Some((opt, after_opt)) = read_word(sql, next_pos) else {
                break;
            };
            if opt.eq_ignore_ascii_case("analyze")
                || opt.eq_ignore_ascii_case("analyse")
                || opt.eq_ignore_ascii_case("verbose")
            {
                cursor = after_opt;
            } else {
                break;
            }
        }
        cursor = skip_ws_and_comments(sql, cursor);
    }
    Some(cursor)
}

/// Tokenizes non-comment, non-literal identifier words and parentheses from SQL for safe
/// static mutating-statement inspection (skipping strings, dollar quotes, quoted identifiers,
/// and comments so literals like `'into'` or `'delete'` never trigger false positives).
fn scan_sql_keywords_with_depth(sql: &str) -> Vec<(String, usize)> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut depth = 0usize;

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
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
            let mut c_depth = 0usize;
            while pos < bytes.len() {
                if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                    c_depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
                    c_depth = c_depth.saturating_sub(1);
                    pos += 2;
                    if c_depth == 0 {
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            continue;
        }
        if b == b'\'' {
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
            continue;
        }
        if b == b'"' {
            pos += 1;
            while pos < bytes.len() {
                if bytes[pos] == b'"' {
                    if bytes.get(pos + 1) == Some(&b'"') {
                        pos += 2;
                    } else {
                        pos += 1;
                        break;
                    }
                } else {
                    pos += 1;
                }
            }
            continue;
        }
        if b == b'$' {
            let mut i = pos + 1;
            let mut valid = true;
            if i < bytes.len() && bytes[i] != b'$' {
                if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                    valid = false;
                } else {
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'$' {
                        if !(bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                            valid = false;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            if valid && bytes.get(i) == Some(&b'$') {
                let delim = &sql[pos..=i];
                if let Some(rel) = sql[i + 1..].find(delim) {
                    pos = i + 1 + rel + delim.len();
                } else {
                    pos = bytes.len();
                }
                continue;
            }
            pos += 1;
            continue;
        }
        if b == b'(' {
            depth += 1;
            pos += 1;
            continue;
        }
        if b == b')' {
            depth = depth.saturating_sub(1);
            pos += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            let word = &sql[start..pos];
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
                continue;
            }
            out.push((word.to_ascii_uppercase(), depth));
            continue;
        }
        pos += 1;
    }
    out
}

/// Returns `true` when the target SQL statement may modify database state (DML/DDL/utility,
/// `SELECT ... INTO`, `EXECUTE`, data-modifying CTEs, or unknown non-read-only commands),
/// used to warn before running `EXPLAIN ANALYZE` which executes the statement.
pub fn is_potentially_mutating_sql(sql: &str) -> bool {
    let stmts = split_sql_statements(sql);
    let Some(first) = stmts.first() else {
        return false;
    };
    let inner = match strip_explain_prefix_offset(&first.text) {
        Some(off) => &first.text[off..],
        None => &first.text,
    };
    let tokens = scan_sql_keywords_with_depth(inner);
    let Some((first_word, _)) = tokens.first() else {
        return false;
    };

    // Conservatively treat anything outside known read-only query starters as potentially mutating
    // (covers INSERT/UPDATE/DELETE/MERGE/CREATE/ALTER/DROP/TRUNCATE/CALL/DO/EXECUTE/COPY/etc.).
    if !matches!(
        first_word.as_str(),
        "SELECT" | "TABLE" | "VALUES" | "WITH" | "SHOW"
    ) {
        return true;
    }

    // `SELECT ... INTO [TEMP|TEMPORARY|UNLOGGED] [TABLE] <new_table>` creates a table.
    // `WITH ... AS (INSERT/UPDATE/DELETE/MERGE ...)` mutates data inside a CTE.
    for (kw, depth) in &tokens {
        if *depth == 0 && kw == "INTO" {
            return true;
        }
        if first_word == "WITH"
            && matches!(kw.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")
        {
            return true;
        }
    }
    false
}

/// Validates that `sql` contains exactly one executable statement, strips any redundant leading
/// `EXPLAIN ...` prefix and trailing `;`, and returns `(wrapped_explain_sql, normalized_body)`.
pub fn build_explain_sql(sql: &str, mode: ExplainMode) -> Result<(String, String), CommandError> {
    let stmts = split_sql_statements(sql);
    if stmts.is_empty() {
        return Err(CommandError::validation(
            "실행 계획을 분석할 SQL 문을 입력하세요.",
            false,
        ));
    }
    if stmts.len() > 1 {
        return Err(CommandError::validation(
            "실행 계획(EXPLAIN)은 한 번에 하나의 SQL 문만 분석할 수 있습니다. 커서를 하나의 쿼리 안에 두거나 해당 쿼리만 선택하세요.",
            false,
        ));
    }

    let raw = stmts[0].text.trim();
    let stripped = match strip_explain_prefix_offset(raw) {
        Some(off) => raw[off..].trim(),
        None => raw,
    };
    let body = stripped.trim_end_matches(';').trim();
    if body.is_empty() {
        return Err(CommandError::validation(
            "실행 계획을 분석할 SQL 본문이 비어 있습니다.",
            false,
        ));
    }

    let prefix = match mode {
        ExplainMode::Estimate => "EXPLAIN (FORMAT JSON, COSTS TRUE)",
        ExplainMode::Analyze => "EXPLAIN (ANALYZE TRUE, BUFFERS TRUE, FORMAT JSON)",
    };
    Ok((format!("{prefix}\n{body}"), body.to_owned()))
}

fn value_as_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .map(value_as_string)
            .collect::<Vec<_>>()
            .join(", "),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "NULL".into(),
        Value::Object(_) => v.to_string(),
    }
}

fn parse_buffers(obj: &serde_json::Map<String, Value>) -> Option<PgPlanBuffers> {
    let buf = PgPlanBuffers {
        shared_hit: obj.get("Shared Hit Blocks").and_then(Value::as_u64).unwrap_or(0),
        shared_read: obj.get("Shared Read Blocks").and_then(Value::as_u64).unwrap_or(0),
        shared_dirtied: obj
            .get("Shared Dirtied Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        shared_written: obj
            .get("Shared Written Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        local_hit: obj.get("Local Hit Blocks").and_then(Value::as_u64).unwrap_or(0),
        local_read: obj.get("Local Read Blocks").and_then(Value::as_u64).unwrap_or(0),
        temp_read: obj.get("Temp Read Blocks").and_then(Value::as_u64).unwrap_or(0),
        temp_written: obj
            .get("Temp Written Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    };
    (!buf.is_empty()).then_some(buf)
}

fn parse_plan_node(
    val: &Value,
    depth: usize,
    next_id: &mut usize,
) -> Result<PgPlanNode, CommandError> {
    let obj = val.as_object().ok_or_else(|| {
        CommandError::validation("PostgreSQL 실행 계획 JSON 노드 형식이 올바르지 않습니다.", false)
    })?;
    let id = *next_id;
    *next_id += 1;

    let node_type = obj
        .get("Node Type")
        .and_then(Value::as_str)
        .unwrap_or("Plan")
        .to_owned();
    let parent_relationship = obj
        .get("Parent Relationship")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let relation_name = obj
        .get("Relation Name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let schema = obj.get("Schema").and_then(Value::as_str).map(str::to_owned);
    let alias = obj.get("Alias").and_then(Value::as_str).map(str::to_owned);
    let index_name = obj
        .get("Index Name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let subplan_name = obj
        .get("Subplan Name")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let join_type = obj
        .get("Join Type")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let strategy = obj
        .get("Strategy")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let startup_cost = obj.get("Startup Cost").and_then(Value::as_f64).unwrap_or(0.0);
    let total_cost = obj.get("Total Cost").and_then(Value::as_f64).unwrap_or(0.0);
    let plan_rows = obj.get("Plan Rows").and_then(Value::as_f64).unwrap_or(0.0);
    let plan_width = obj.get("Plan Width").and_then(Value::as_u64).unwrap_or(0);

    let actual_startup_time = obj.get("Actual Startup Time").and_then(Value::as_f64);
    let actual_total_time = obj.get("Actual Total Time").and_then(Value::as_f64);
    let actual_rows = obj.get("Actual Rows").and_then(Value::as_f64);
    let actual_loops = obj.get("Actual Loops").and_then(Value::as_u64);

    let inclusive_time_ms = match (actual_total_time, actual_loops) {
        (Some(t), Some(loops)) => Some(t * (loops as f64)),
        (Some(t), None) => Some(t),
        _ => None,
    };

    let row_estimate_factor = actual_rows.map(|actual| {
        let a = actual.max(1.0);
        let p = plan_rows.max(1.0);
        (a / p).max(p / a)
    });

    const DETAIL_KEYS: &[&str] = &[
        "Index Cond",
        "Recheck Cond",
        "Filter",
        "Join Filter",
        "Hash Cond",
        "Merge Cond",
        "One-Time Filter",
        "Group Key",
        "Sort Key",
        "Sort Method",
        "Sort Space Used",
        "Hash Buckets",
        "Hash Batches",
        "Peak Memory Usage",
        "Rows Removed by Filter",
        "Rows Removed by Index Recheck",
        "Rows Removed by Join Filter",
        "Heap Fetches",
        "Workers Planned",
        "Workers Launched",
        "CTE Name",
        "Function Name",
    ];
    let mut details = Vec::new();
    for &key in DETAIL_KEYS {
        if let Some(v) = obj.get(key) {
            let formatted = value_as_string(v);
            if !formatted.is_empty() && formatted != "0" {
                let display_val = match key {
                    "Sort Space Used" => format!("{formatted} kB"),
                    "Peak Memory Usage" => format!("{formatted} kB"),
                    _ => formatted,
                };
                details.push((key.to_owned(), display_val));
            }
        }
    }

    let buffers = parse_buffers(obj);

    let mut children = Vec::new();
    if let Some(plans) = obj.get("Plans").and_then(Value::as_array) {
        for child in plans {
            children.push(parse_plan_node(child, depth + 1, next_id)?);
        }
    }

    let exclusive_time_ms = inclusive_time_ms.map(|inc| {
        let child_sum: f64 = children
            .iter()
            .filter_map(|c| c.inclusive_time_ms)
            .sum();
        (inc - child_sum).max(0.0)
    });

    let is_seq_scan = node_type.eq_ignore_ascii_case("Seq Scan")
        || node_type.eq_ignore_ascii_case("Parallel Seq Scan");

    Ok(PgPlanNode {
        id,
        depth,
        node_type,
        parent_relationship,
        relation_name,
        schema,
        alias,
        index_name,
        subplan_name,
        join_type,
        strategy,
        startup_cost,
        total_cost,
        plan_rows,
        plan_width,
        actual_startup_time,
        actual_total_time,
        actual_rows,
        actual_loops,
        inclusive_time_ms,
        exclusive_time_ms,
        exclusive_time_ratio: None,
        cost_ratio: 0.0,
        row_estimate_factor,
        details,
        buffers,
        is_seq_scan,
        children,
    })
}

fn populate_ratios(node: &mut PgPlanNode, root_total_time: Option<f64>, root_total_cost: f64) {
    if let (Some(excl), Some(total)) = (node.exclusive_time_ms, root_total_time) {
        node.exclusive_time_ratio = Some(if total > 0.0 {
            (excl / total).clamp(0.0, 1.0)
        } else {
            0.0
        });
    }
    let child_cost_sum: f64 = node.children.iter().map(|c| c.total_cost).sum();
    let self_cost = (node.total_cost - child_cost_sum).max(0.0);
    node.cost_ratio = if root_total_cost > 0.0 {
        (self_cost / root_total_cost).clamp(0.0, 1.0)
    } else {
        0.0
    };
    for child in &mut node.children {
        populate_ratios(child, root_total_time, root_total_cost);
    }
}

fn format_node_text(node: &PgPlanNode, out: &mut String) {
    let indent = "  ".repeat(node.depth);
    let prefix = if node.depth == 0 { "" } else { "->  " };
    out.push_str(&indent);
    out.push_str(prefix);
    out.push_str(&node.node_type);
    if let Some(ref idx) = node.index_name {
        out.push_str(" using ");
        out.push_str(idx);
    }
    if let Some(ref rel) = node.relation_name {
        out.push_str(" on ");
        if let Some(ref schema) = node.schema {
            out.push_str(schema);
            out.push('.');
        }
        out.push_str(rel);
        if let Some(ref alias) = node.alias
            && alias != rel
        {
            out.push(' ');
            out.push_str(alias);
        }
    }
    out.push_str(&format!(
        "  (cost={:.2}..{:.2} rows={:.0} width={})",
        node.startup_cost, node.total_cost, node.plan_rows, node.plan_width
    ));
    if let (Some(st), Some(tot), Some(rows), Some(loops)) = (
        node.actual_startup_time,
        node.actual_total_time,
        node.actual_rows,
        node.actual_loops,
    ) {
        out.push_str(&format!(
            " (actual time={st:.3}..{tot:.3} rows={rows:.0} loops={loops})"
        ));
    }
    out.push('\n');
    let detail_indent = "  ".repeat(node.depth + 1);
    for (k, v) in &node.details {
        out.push_str(&format!("{detail_indent}{k}: {v}\n"));
    }
    if let Some(ref buf) = node.buffers {
        let mut parts = Vec::new();
        if buf.shared_hit > 0 {
            parts.push(format!("hit={}", buf.shared_hit));
        }
        if buf.shared_read > 0 {
            parts.push(format!("read={}", buf.shared_read));
        }
        if buf.shared_dirtied > 0 {
            parts.push(format!("dirtied={}", buf.shared_dirtied));
        }
        if buf.shared_written > 0 {
            parts.push(format!("written={}", buf.shared_written));
        }
        if !parts.is_empty() {
            out.push_str(&format!("{detail_indent}Buffers: shared {}\n", parts.join(" ")));
        }
    }
    for child in &node.children {
        format_node_text(child, out);
    }
}

/// Parses PostgreSQL's `EXPLAIN (FORMAT JSON)` response string into a structured [`PgExplainPlan`].
pub fn parse_explain_json(
    raw_json: &str,
    sql: &str,
    mode: ExplainMode,
    elapsed_ms: u64,
) -> Result<PgExplainPlan, CommandError> {
    let parsed: Value = serde_json::from_str(raw_json.trim()).map_err(|err| {
        CommandError::validation(
            format!("PostgreSQL 실행 계획 JSON 파싱에 실패했습니다: {err}"),
            false,
        )
    })?;

    let top = parsed
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CommandError::validation(
                "PostgreSQL 실행 계획 응답에서 루트 플랜을 찾을 수 없습니다.",
                false,
            )
        })?;

    let plan_val = top.get("Plan").ok_or_else(|| {
        CommandError::validation(
            "PostgreSQL 실행 계획 응답에 'Plan' 필드가 없습니다.",
            false,
        )
    })?;

    let planning_time_ms = top.get("Planning Time").and_then(Value::as_f64);
    let execution_time_ms = top.get("Execution Time").and_then(Value::as_f64);

    let mut next_id = 0usize;
    let mut root = parse_plan_node(plan_val, 0, &mut next_id)?;
    let root_total_time = execution_time_ms.or(root.inclusive_time_ms);
    let total_cost = root.total_cost;
    populate_ratios(&mut root, root_total_time, total_cost);

    let mut summary_text = String::new();
    format_node_text(&root, &mut summary_text);
    if let Some(pt) = planning_time_ms {
        summary_text.push_str(&format!("Planning Time: {pt:.3} ms\n"));
    }
    if let Some(et) = execution_time_ms {
        summary_text.push_str(&format!("Execution Time: {et:.3} ms\n"));
    }

    let pretty_json = serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| raw_json.to_owned());

    Ok(PgExplainPlan {
        mode,
        sql: sql.to_owned(),
        root,
        planning_time_ms,
        execution_time_ms,
        total_cost,
        node_count: next_id,
        raw_json: pretty_json,
        summary_text: summary_text.trim_end().to_owned(),
        elapsed_ms,
    })
}

/// Flattens a plan tree into preorder display order.
pub fn flatten_plan_nodes(root: &PgPlanNode) -> Vec<&PgPlanNode> {
    fn walk<'a>(node: &'a PgPlanNode, out: &mut Vec<&'a PgPlanNode>) {
        out.push(node);
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_explain_sql_strips_existing_explain_and_rejects_multi_statement() {
        let (sql, body) = build_explain_sql("SELECT * FROM orders;", ExplainMode::Estimate).unwrap();
        assert_eq!(sql, "EXPLAIN (FORMAT JSON, COSTS TRUE)\nSELECT * FROM orders");
        assert_eq!(body, "SELECT * FROM orders");

        let (sql2, body2) = build_explain_sql(
            "EXPLAIN (ANALYZE, BUFFERS) SELECT id FROM orders;",
            ExplainMode::Analyze,
        )
        .unwrap();
        assert_eq!(
            sql2,
            "EXPLAIN (ANALYZE TRUE, BUFFERS TRUE, FORMAT JSON)\nSELECT id FROM orders"
        );
        assert_eq!(body2, "SELECT id FROM orders");

        let multi_err = build_explain_sql("SELECT 1; DELETE FROM orders;", ExplainMode::Estimate)
            .unwrap_err();
        assert!(multi_err.message.contains("하나의 SQL 문"));
    }

    #[test]
    fn detects_mutating_statements_including_dml_ctes() {
        assert!(!is_potentially_mutating_sql("SELECT * FROM orders;"));
        assert!(!is_potentially_mutating_sql("WITH x AS (SELECT 1) SELECT * FROM x;"));
        assert!(is_potentially_mutating_sql("UPDATE orders SET status = 'paid' WHERE id = 1;"));
        assert!(is_potentially_mutating_sql("DELETE FROM orders WHERE id = 1;"));
        assert!(is_potentially_mutating_sql(
            "WITH d AS (DELETE FROM orders RETURNING *) SELECT * FROM d;"
        ));
    }

    #[test]
    fn parses_analyze_buffers_json_with_exclusive_times_ratios_and_estimation_factor() {
        let sample = r#"[
          {
            "Plan": {
              "Node Type": "Hash Join",
              "Join Type": "Inner",
              "Startup Cost": 12.50,
              "Total Cost": 250.00,
              "Plan Rows": 100,
              "Plan Width": 64,
              "Actual Startup Time": 0.420,
              "Actual Total Time": 10.000,
              "Actual Rows": 1200,
              "Actual Loops": 1,
              "Hash Cond": "(o.customer_id = c.id)",
              "Shared Hit Blocks": 120,
              "Shared Read Blocks": 4,
              "Plans": [
                {
                  "Node Type": "Seq Scan",
                  "Parent Relationship": "Outer",
                  "Relation Name": "orders",
                  "Schema": "public",
                  "Alias": "o",
                  "Startup Cost": 0.00,
                  "Total Cost": 180.00,
                  "Plan Rows": 100,
                  "Plan Width": 48,
                  "Actual Startup Time": 0.010,
                  "Actual Total Time": 7.000,
                  "Actual Rows": 1200,
                  "Actual Loops": 1,
                  "Filter": "(status = 'paid'::text)",
                  "Rows Removed by Filter": 400,
                  "Shared Hit Blocks": 100,
                  "Shared Read Blocks": 4
                },
                {
                  "Node Type": "Hash",
                  "Parent Relationship": "Inner",
                  "Startup Cost": 10.00,
                  "Total Cost": 10.00,
                  "Plan Rows": 50,
                  "Plan Width": 16,
                  "Actual Startup Time": 1.000,
                  "Actual Total Time": 1.000,
                  "Actual Rows": 50,
                  "Actual Loops": 1,
                  "Plans": [
                    {
                      "Node Type": "Index Scan",
                      "Parent Relationship": "Outer",
                      "Relation Name": "customers",
                      "Index Name": "customers_pkey",
                      "Startup Cost": 0.15,
                      "Total Cost": 8.00,
                      "Plan Rows": 50,
                      "Plan Width": 16,
                      "Actual Startup Time": 0.050,
                      "Actual Total Time": 0.600,
                      "Actual Rows": 50,
                      "Actual Loops": 1,
                      "Shared Hit Blocks": 20
                    }
                  ]
                }
              ]
            },
            "Planning Time": 0.312,
            "Execution Time": 10.500
          }
        ]"#;

        let plan = parse_explain_json(sample, "SELECT * FROM orders", ExplainMode::Analyze, 11)
            .expect("valid JSON plan");
        assert_eq!(plan.node_count, 4);
        assert_eq!(plan.planning_time_ms, Some(0.312));
        assert_eq!(plan.execution_time_ms, Some(10.5));
        // Hash Join exclusive time = 10.0 - (7.0 + 1.0) = 2.0 ms
        assert!((plan.root.exclusive_time_ms.unwrap() - 2.0).abs() < 1e-6);
        // Estimation factor = 1200 / 100 = 12.0x
        assert!((plan.root.row_estimate_factor.unwrap() - 12.0).abs() < 1e-6);
        assert!(plan.root.children[0].is_seq_scan);
        assert_eq!(plan.root.children[0].buffers.as_ref().unwrap().shared_hit, 100);
        assert!(plan.summary_text.contains("Hash Join"));
        assert!(plan.summary_text.contains("Planning Time: 0.312 ms"));
        assert_eq!(flatten_plan_nodes(&plan.root).len(), 4);
    }

    #[test]
    fn mutating_detection_catches_select_into_execute_and_ignores_literals() {
        // CR7: SELECT ... INTO, WITH ... SELECT ... INTO, and EXECUTE must require confirmation.
        assert!(is_potentially_mutating_sql(
            "SELECT id, status INTO tmp_orders FROM public.orders;"
        ));
        assert!(is_potentially_mutating_sql(
            "WITH cte AS (SELECT id FROM public.orders) SELECT * INTO temp_tbl FROM cte;"
        ));
        assert!(is_potentially_mutating_sql("EXECUTE delete_order(42);"));
        assert!(is_potentially_mutating_sql(
            "EXPLAIN ANALYZE EXECUTE delete_order(42);"
        ));
        // Read-only queries containing 'into' or 'delete' inside strings/comments stay safe.
        assert!(!is_potentially_mutating_sql(
            "-- delete into\nSELECT 'into', 'delete' FROM public.orders;"
        ));
        assert!(!is_potentially_mutating_sql("VALUES (1, 2);"));
        assert!(!is_potentially_mutating_sql("TABLE public.orders;"));
    }
}
