//! PostgreSQL-aware SQL statement splitting, cursor-to-statement resolution,
//! and UTF-8 / character offset mapping for multi-statement editor execution.

use std::ops::Range;

/// A single executable SQL statement parsed from a buffer or script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlStatement {
    /// 0-based statement index within the parsed SQL text.
    pub index: usize,
    /// Half-open UTF-8 byte range of executable SQL (`first code token .. end`, including `;` if present).
    pub range: Range<usize>,
    /// Half-open UTF-8 byte range used for cursor hit-testing (includes immediately attached
    /// leading comments and same-line trailing whitespace/comments when no next statement shares the line).
    pub cursor_range: Range<usize>,
    /// 1-based start line of `range`.
    pub start_line: usize,
    /// 1-based end line of `range` (inclusive).
    pub end_line: usize,
    /// Executable SQL slice (`&sql[range]`).
    pub text: String,
    /// Compact single-line preview with comments stripped and whitespace collapsed.
    pub preview: String,
}

#[derive(Debug, Clone, Copy)]
struct CommentSpan {
    start: usize,
    end: usize,
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii()
}

fn is_word_part(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

fn is_dollar_tag_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii()
}

fn is_dollar_tag_part(byte: u8) -> bool {
    is_dollar_tag_start(byte) || byte.is_ascii_digit()
}

fn is_horiz_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn is_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Computes the 1-based `(line, col)` for a UTF-8 byte offset (`col` is 1-based Unicode scalar count).
pub fn offset_to_line_col(sql: &str, byte_offset: usize) -> (usize, usize) {
    let offset = floor_char_boundary(sql, byte_offset);
    let prefix = &sql[..offset];
    let mut line = 1usize;
    let mut last_nl = 0usize;
    let bytes = prefix.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            last_nl = i + 1;
        } else if bytes[i] == b'\r' {
            line += 1;
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
            }
            last_nl = i + 1;
        }
        i += 1;
    }
    let col = prefix[last_nl..].chars().count() + 1;
    (line, col)
}

/// Maps a 1-based Unicode character position (such as PostgreSQL `DbError::position()`)
/// onto a valid UTF-8 byte offset within `sql`.
pub fn char_pos_to_byte_offset(sql: &str, one_based_char_pos: u32) -> usize {
    if one_based_char_pos <= 1 {
        return 0;
    }
    let target_chars = (one_based_char_pos - 1) as usize;
    sql.char_indices()
        .nth(target_chars)
        .map(|(byte_ix, _)| byte_ix)
        .unwrap_or(sql.len())
}

fn line_start_of(sql: &str, byte_offset: usize) -> usize {
    let bytes = sql.as_bytes();
    let mut pos = byte_offset.min(bytes.len());
    while pos > 0 {
        let prev = bytes[pos - 1];
        if prev == b'\n' || prev == b'\r' {
            break;
        }
        pos -= 1;
    }
    pos
}

fn line_end_of(sql: &str, byte_offset: usize) -> usize {
    let bytes = sql.as_bytes();
    let mut pos = byte_offset.min(bytes.len());
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\n' || b == b'\r' {
            break;
        }
        pos += 1;
    }
    pos
}

fn newline_count(slice: &str) -> usize {
    let bytes = slice.as_bytes();
    let mut count = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            count += 1;
        } else if bytes[i] == b'\r' {
            count += 1;
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
            }
        }
        i += 1;
    }
    count
}

fn skip_single_quoted(sql: &str, mut pos: usize, backslash_escapes: bool) -> usize {
    let bytes = sql.as_bytes();
    pos += 1; // opening '\''
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' if backslash_escapes => {
                pos += 1;
                if pos < bytes.len()
                    && let Some(ch) = sql[pos..].chars().next()
                {
                    pos += ch.len_utf8();
                }
            }
            b'\'' => {
                if bytes.get(pos + 1) == Some(&b'\'') {
                    pos += 2;
                } else {
                    return pos + 1;
                }
            }
            _ => pos += 1,
        }
    }
    bytes.len()
}

fn skip_double_quoted(sql: &str, mut pos: usize) -> usize {
    let bytes = sql.as_bytes();
    pos += 1; // opening '"'
    while pos < bytes.len() {
        if bytes[pos] == b'"' {
            if bytes.get(pos + 1) == Some(&b'"') {
                pos += 2;
            } else {
                return pos + 1;
            }
        } else {
            pos += 1;
        }
    }
    bytes.len()
}

fn try_skip_dollar_quoted(sql: &str, pos: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    if bytes.get(pos) != Some(&b'$') {
        return None;
    }
    let mut i = pos + 1;
    if i < bytes.len() && bytes[i] != b'$' {
        if !is_dollar_tag_start(bytes[i]) {
            return None;
        }
        i += 1;
        while i < bytes.len() && bytes[i] != b'$' {
            if !is_dollar_tag_part(bytes[i]) {
                return None;
            }
            i += 1;
        }
    }
    if bytes.get(i) != Some(&b'$') {
        return None;
    }
    let delim = &sql[pos..=i];
    let after_open = i + 1;
    if let Some(rel) = sql[after_open..].find(delim) {
        Some(after_open + rel + delim.len())
    } else {
        Some(sql.len())
    }
}

fn skip_line_comment(sql: &str, mut pos: usize) -> usize {
    let bytes = sql.as_bytes();
    pos += 2; // "--"
    while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
        pos += 1;
    }
    pos
}

fn skip_block_comment_checked(sql: &str, mut pos: usize) -> (usize, bool) {
    let bytes = sql.as_bytes();
    let mut depth = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            depth += 1;
            pos += 2;
        } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            depth = depth.saturating_sub(1);
            pos += 2;
            if depth == 0 {
                return (pos, true);
            }
        } else {
            pos += 1;
        }
    }
    (bytes.len(), false)
}

fn skip_block_comment(sql: &str, pos: usize) -> usize {
    skip_block_comment_checked(sql, pos).0
}

/// Builds a compact single-line preview of a SQL statement with comments removed and whitespace collapsed.
pub fn summarize_sql_preview(sql: &str, max_chars: usize) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::new();
    let mut pos = 0usize;
    let mut pending_space = false;

    while pos < bytes.len() {
        let b = bytes[pos];
        if is_ws(b) {
            pending_space = !out.is_empty();
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos = skip_line_comment(sql, pos);
            pending_space = !out.is_empty();
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos = skip_block_comment(sql, pos);
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        if b == b'\'' {
            let end = skip_single_quoted(sql, pos, false);
            out.push_str(&sql[pos..end]);
            pos = end;
        } else if b == b'"' {
            let end = skip_double_quoted(sql, pos);
            out.push_str(&sql[pos..end]);
            pos = end;
        } else if b == b'$' {
            if let Some(end) = try_skip_dollar_quoted(sql, pos) {
                // Collapse internal newlines inside dollar-quoted preview cleanly.
                let mut prev_ws = false;
                for ch in sql[pos..end].chars() {
                    if ch.is_whitespace() {
                        if !prev_ws {
                            out.push(' ');
                            prev_ws = true;
                        }
                    } else {
                        out.push(ch);
                        prev_ws = false;
                    }
                }
                pos = end;
            } else {
                out.push('$');
                pos += 1;
            }
        } else if let Some(ch) = sql[pos..].chars().next() {
            out.push(ch);
            pos += ch.len_utf8();
        } else {
            break;
        }
        if out.chars().count() > max_chars + 4 {
            break;
        }
    }

    let trimmed = out.trim();
    let char_count = trimmed.chars().count();
    if char_count <= max_chars {
        trimmed.to_owned()
    } else {
        let take = max_chars.saturating_sub(1);
        let mut s: String = trimmed.chars().take(take).collect();
        while s.ends_with(' ') {
            s.pop();
        }
        s.push('…');
        s
    }
}

/// Checks if the remainder of the line after `byte_offset` has only horizontal whitespace and comments.
fn rest_of_line_is_only_ws_or_comments(sql: &str, mut pos: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let line_end = line_end_of(sql, pos);
    while pos < line_end {
        let b = bytes[pos];
        if is_horiz_ws(b) {
            pos += 1;
        } else if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            return Some(line_end);
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let end = skip_block_comment(sql, pos);
            if end > line_end {
                return None;
            }
            pos = end;
        } else {
            return None;
        }
    }
    Some(line_end)
}

/// Advances a cumulative byte-offset -> 1-based line counter monotonically in O(N) total time.
fn advance_line_number(
    bytes: &[u8],
    tracked_pos: &mut usize,
    tracked_line: &mut usize,
    target: usize,
) -> usize {
    let target = target.min(bytes.len());
    while *tracked_pos < target {
        if bytes[*tracked_pos] == b'\n' {
            *tracked_line += 1;
        }
        *tracked_pos += 1;
    }
    *tracked_line
}

/// Tracks whether the current statement header is `CREATE [OR REPLACE] FUNCTION|PROCEDURE`,
/// the only PostgreSQL context where `BEGIN ATOMIC ... END` introduces a routine body.
fn record_routine_header_word(header: &mut Vec<String>, word: &str) -> bool {
    if header.len() < 4 {
        header.push(word.to_owned());
    }
    matches!(
        header.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["create", "function", ..]
            | ["create", "procedure", ..]
            | ["create", "or", "replace", "function"]
            | ["create", "or", "replace", "procedure"]
    )
}

/// Splits a PostgreSQL SQL script into executable statements with exact UTF-8 byte ranges,
/// attached-comment cursor hit-test ranges, and 1-based line numbers.
pub fn split_sql_statements(sql: &str) -> Vec<SqlStatement> {
    let bytes = sql.as_bytes();
    let mut statements = Vec::new();
    let mut pos = 0usize;

    let mut segment_start = 0usize;
    let mut leading_comments: Vec<CommentSpan> = Vec::new();
    let mut code_start: Option<usize> = None;
    let mut code_end: usize = 0;

    let mut prev_word: Option<String> = None;
    let mut header_words: Vec<String> = Vec::with_capacity(4);
    let mut is_routine_def = false;
    let mut atomic_depth: usize = 0;
    let mut case_depth: usize = 0;

    let mut line_scan_pos: usize = 0;
    let mut line_scan_num: usize = 1;

    let mut finish_statement = |statements: &mut Vec<SqlStatement>,
                                segment_start: usize,
                                leading_comments: &mut Vec<CommentSpan>,
                                code_start: &mut Option<usize>,
                                code_end: &mut usize,
                                semi_pos: Option<usize>| {
        if let Some(cs) = code_start.take() {
            let range_end = match semi_pos {
                Some(sp) => sp + 1,
                None => *code_end,
            };
            if range_end > cs {
                // Compute cursor_range.start by walking back over immediately attached leading
                // comments (separated by at most one newline — i.e., no blank line).
                let first_line_start = line_start_of(sql, cs).max(segment_start);
                let mut cursor_start = if sql[first_line_start..cs]
                    .bytes()
                    .all(is_horiz_ws)
                {
                    first_line_start
                } else {
                    cs
                };
                for comment in leading_comments.iter().rev() {
                    if comment.end > cursor_start {
                        continue;
                    }
                    let between = &sql[comment.end..cursor_start];
                    if newline_count(between) <= 1 && between.bytes().all(is_ws) {
                        let c_line_start = line_start_of(sql, comment.start).max(segment_start);
                        cursor_start = if sql[c_line_start..comment.start]
                            .bytes()
                            .all(is_horiz_ws)
                        {
                            c_line_start
                        } else {
                            comment.start
                        };
                    } else {
                        break;
                    }
                }

                // Extend cursor_range.end to the end of the line if only whitespace/comments follow
                // on that same line (so placing the cursor after `;` or on a same-line comment hits this statement).
                let cursor_end = rest_of_line_is_only_ws_or_comments(sql, range_end)
                    .unwrap_or(range_end);

                let start_line =
                    advance_line_number(bytes, &mut line_scan_pos, &mut line_scan_num, cs);
                let end_probe = floor_char_boundary(sql, range_end.saturating_sub(1).max(cs));
                let end_line =
                    advance_line_number(bytes, &mut line_scan_pos, &mut line_scan_num, end_probe);
                let text = sql[cs..range_end].to_owned();
                let preview = summarize_sql_preview(&text, 72);
                let index = statements.len();
                statements.push(SqlStatement {
                    index,
                    range: cs..range_end,
                    cursor_range: cursor_start..cursor_end,
                    start_line,
                    end_line,
                    text,
                    preview,
                });
            }
        }
        leading_comments.clear();
        *code_end = 0;
    };

    while pos < bytes.len() {
        let b = bytes[pos];
        if is_ws(b) {
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let end = skip_line_comment(sql, pos);
            if code_start.is_none() {
                leading_comments.push(CommentSpan { start: pos, end });
            }
            pos = end;
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let (end, terminated) = skip_block_comment_checked(sql, pos);
            if !terminated {
                // Preserve unterminated `/* ...` inside the statement so PostgreSQL rejects it
                // instead of silently truncating trailing clauses (e.g. `UPDATE t SET v=1 /* WHERE ...`).
                if code_start.is_none() {
                    code_start = Some(pos);
                }
                code_end = end;
            } else if code_start.is_none() {
                leading_comments.push(CommentSpan { start: pos, end });
            }
            pos = end;
            continue;
        }
        if b == b';' && atomic_depth == 0 {
            finish_statement(
                &mut statements,
                segment_start,
                &mut leading_comments,
                &mut code_start,
                &mut code_end,
                Some(pos),
            );
            pos += 1;
            segment_start = pos;
            prev_word = None;
            header_words.clear();
            is_routine_def = false;
            case_depth = 0;
            continue;
        }

        // Executable token
        if code_start.is_none() {
            code_start = Some(pos);
        }

        if b == b'\'' {
            pos = skip_single_quoted(sql, pos, false);
            code_end = pos;
            prev_word = None;
        } else if b == b'"' {
            pos = skip_double_quoted(sql, pos);
            code_end = pos;
            prev_word = None;
        } else if b == b'$' {
            if let Some(end) = try_skip_dollar_quoted(sql, pos) {
                pos = end;
            } else {
                pos += 1;
            }
            code_end = pos;
            prev_word = None;
        } else if is_word_start(b) {
            let start = pos;
            while pos < bytes.len() && is_word_part(bytes[pos]) {
                pos += 1;
            }
            let word = sql[start..pos].to_ascii_lowercase();
            if word == "e" && bytes.get(pos) == Some(&b'\'') {
                pos = skip_single_quoted(sql, pos, true);
                code_end = pos;
                prev_word = None;
            } else {
                code_end = pos;
                if record_routine_header_word(&mut header_words, &word) {
                    is_routine_def = true;
                }
                if is_routine_def && word == "atomic" && prev_word.as_deref() == Some("begin") {
                    atomic_depth += 1;
                } else if atomic_depth > 0 {
                    if word == "case" && prev_word.as_deref() != Some("end") {
                        case_depth += 1;
                    } else if word == "end" {
                        if case_depth > 0 {
                            case_depth -= 1;
                        } else {
                            atomic_depth -= 1;
                        }
                    }
                }
                prev_word = Some(word);
            }
        } else {
            if let Some(ch) = sql[pos..].chars().next() {
                pos += ch.len_utf8();
            } else {
                pos += 1;
            }
            code_end = pos;
            prev_word = None;
        }
    }

    finish_statement(
        &mut statements,
        segment_start,
        &mut leading_comments,
        &mut code_start,
        &mut code_end,
        None,
    );

    statements
}

/// Resolves which statement should execute for a cursor byte offset when no text is selected.
///
/// - 0 statements -> `None`.
/// - 1 statement -> always returns that statement regardless of leading/trailing blank lines.
/// - 2+ statements -> prefers half-open `[range.start, range.end)` so `DELETE FROM t;|SELECT 2;`
///   resolves to `SELECT 2;`, falling back to `range.end` (immediately after `;`) and attached
///   `cursor_range` spans.
pub fn resolve_statement_at_cursor<'a>(
    statements: &'a [SqlStatement],
    sql: &str,
    cursor_byte: usize,
) -> Option<&'a SqlStatement> {
    if statements.is_empty() {
        return None;
    }
    if statements.len() == 1 {
        return Some(&statements[0]);
    }
    let cursor = floor_char_boundary(sql, cursor_byte);
    if let Some(stmt) = statements
        .iter()
        .find(|s| cursor >= s.range.start && cursor < s.range.end)
    {
        return Some(stmt);
    }
    if let Some(stmt) = statements.iter().find(|s| cursor == s.range.end) {
        return Some(stmt);
    }
    if let Some(stmt) = statements
        .iter()
        .find(|s| cursor >= s.cursor_range.start && cursor < s.cursor_range.end)
    {
        return Some(stmt);
    }
    statements
        .iter()
        .find(|s| cursor == s.cursor_range.end)
}

/// Classification of deterministic lexical/structural PostgreSQL syntax issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDiagnosticKind {
    UnterminatedString,
    UnterminatedQuotedIdent,
    UnterminatedDollarQuote,
    UnterminatedBlockComment,
    UnmatchedClosingParen,
    UnmatchedClosingBracket,
    UnclosedParen,
    UnclosedBracket,
    UnclosedCase,
}

/// A real-time syntax diagnostic with half-open UTF-8 byte range inside the SQL text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlSyntaxDiagnostic {
    pub range: Range<usize>,
    pub kind: SqlDiagnosticKind,
}

fn try_scan_dollar_tag(sql: &str, pos: usize) -> Option<(usize, &str)> {
    let bytes = sql.as_bytes();
    if bytes.get(pos) != Some(&b'$') {
        return None;
    }
    let mut i = pos + 1;
    if i < bytes.len() && bytes[i] != b'$' {
        if !is_dollar_tag_start(bytes[i]) {
            return None;
        }
        i += 1;
        while i < bytes.len() && bytes[i] != b'$' {
            if !is_dollar_tag_part(bytes[i]) {
                return None;
            }
            i += 1;
        }
    }
    if bytes.get(i) != Some(&b'$') {
        return None;
    }
    Some((i + 1, &sql[pos..=i]))
}

/// Checks whether `byte_offset` lies inside a SQL comment or string/quoted literal
/// (used to suppress autocomplete inside comments and string literals).
pub fn is_offset_in_comment_or_string(sql: &str, byte_offset: usize) -> bool {
    let target = floor_char_boundary(sql, byte_offset);
    let bytes = sql.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() && pos < target {
        let b = bytes[pos];
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let end = skip_line_comment(sql, pos);
            if target >= pos + 2 && target <= end {
                return true;
            }
            pos = end;
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let end = skip_block_comment(sql, pos);
            if target >= pos + 2 && target < end {
                return true;
            }
            // If unterminated block comment extends to EOF, target == end is still inside it
            if end == bytes.len()
                && !(bytes.len() >= pos + 4
                    && bytes[bytes.len() - 2] == b'*'
                    && bytes[bytes.len() - 1] == b'/')
                && target >= pos + 2
            {
                return true;
            }
            pos = end;
        } else if b == b'\'' {
            let end = skip_single_quoted(sql, pos, false);
            if target > pos && target < end {
                return true;
            }
            if end == bytes.len() && bytes.get(bytes.len().saturating_sub(1)) != Some(&b'\'')
                && target > pos
            {
                return true;
            }
            pos = end;
        } else if b == b'"' {
            let end = skip_double_quoted(sql, pos);
            pos = end;
        } else if b == b'$' {
            if let Some((after_open, delim)) = try_scan_dollar_tag(sql, pos) {
                if let Some(rel) = sql[after_open..].find(delim) {
                    let close_end = after_open + rel + delim.len();
                    if target >= after_open && target <= after_open + rel {
                        return true;
                    }
                    pos = close_end;
                } else {
                    if target >= after_open {
                        return true;
                    }
                    pos = bytes.len();
                }
            } else {
                pos += 1;
            }
        } else if is_word_start(b) {
            let start = pos;
            while pos < bytes.len() && is_word_part(bytes[pos]) {
                pos += 1;
            }
            if sql[start..pos].eq_ignore_ascii_case("e") && bytes.get(pos) == Some(&b'\'') {
                let q_start = pos;
                let end = skip_single_quoted(sql, q_start, true);
                if target > q_start && target < end {
                    return true;
                }
                if end == bytes.len()
                    && bytes.get(bytes.len().saturating_sub(1)) != Some(&b'\'')
                    && target > q_start
                {
                    return true;
                }
                pos = end;
            }
        } else {
            pos += 1;
        }
    }
    false
}

/// Scans PostgreSQL SQL for deterministic lexical and structural syntax errors
/// (unterminated strings/identifiers/comments, unmatched brackets/parentheses, unclosed CASE).
pub fn diagnose_sql_syntax(sql: &str) -> Vec<SqlSyntaxDiagnostic> {
    let bytes = sql.as_bytes();
    let mut diags = Vec::new();
    let mut pos = 0usize;

    let mut paren_stack: Vec<usize> = Vec::new();
    let mut bracket_stack: Vec<usize> = Vec::new();
    let mut case_stack: Vec<Range<usize>> = Vec::new();
    let mut prev_word: Option<String> = None;
    let mut atomic_depth: usize = 0;

    let flush_statement = |diags: &mut Vec<SqlSyntaxDiagnostic>,
                           paren_stack: &mut Vec<usize>,
                           bracket_stack: &mut Vec<usize>,
                           case_stack: &mut Vec<Range<usize>>| {
        for p in paren_stack.drain(..) {
            diags.push(SqlSyntaxDiagnostic {
                range: p..(p + 1),
                kind: SqlDiagnosticKind::UnclosedParen,
            });
        }
        for b in bracket_stack.drain(..) {
            diags.push(SqlSyntaxDiagnostic {
                range: b..(b + 1),
                kind: SqlDiagnosticKind::UnclosedBracket,
            });
        }
        for c in case_stack.drain(..) {
            diags.push(SqlSyntaxDiagnostic {
                range: c,
                kind: SqlDiagnosticKind::UnclosedCase,
            });
        }
    };

    while pos < bytes.len() {
        let b = bytes[pos];
        if is_ws(b) {
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            pos = skip_line_comment(sql, pos);
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let start = pos;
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
            if depth > 0 {
                let end = line_end_of(sql, start).max(start + 2).min(bytes.len());
                diags.push(SqlSyntaxDiagnostic {
                    range: start..end,
                    kind: SqlDiagnosticKind::UnterminatedBlockComment,
                });
            }
            continue;
        }
        if b == b'\'' {
            let start = pos;
            let mut i = pos + 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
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
                let end = line_end_of(sql, start).max(start + 1).min(bytes.len());
                diags.push(SqlSyntaxDiagnostic {
                    range: start..end,
                    kind: SqlDiagnosticKind::UnterminatedString,
                });
            }
            pos = i;
            prev_word = None;
            continue;
        }
        if b == b'"' {
            let start = pos;
            let mut i = pos + 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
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
                let end = line_end_of(sql, start).max(start + 1).min(bytes.len());
                diags.push(SqlSyntaxDiagnostic {
                    range: start..end,
                    kind: SqlDiagnosticKind::UnterminatedQuotedIdent,
                });
            }
            pos = i;
            prev_word = None;
            continue;
        }
        if b == b'$'
            && let Some((after_open, delim)) = try_scan_dollar_tag(sql, pos)
        {
            if let Some(rel) = sql[after_open..].find(delim) {
                pos = after_open + rel + delim.len();
            } else {
                diags.push(SqlSyntaxDiagnostic {
                    range: pos..after_open,
                    kind: SqlDiagnosticKind::UnterminatedDollarQuote,
                });
                pos = bytes.len();
            }
            prev_word = None;
            continue;
        }
        if b == b'(' {
            paren_stack.push(pos);
            pos += 1;
            prev_word = None;
            continue;
        }
        if b == b')' {
            if paren_stack.pop().is_none() {
                diags.push(SqlSyntaxDiagnostic {
                    range: pos..(pos + 1),
                    kind: SqlDiagnosticKind::UnmatchedClosingParen,
                });
            }
            pos += 1;
            prev_word = None;
            continue;
        }
        if b == b'[' {
            bracket_stack.push(pos);
            pos += 1;
            prev_word = None;
            continue;
        }
        if b == b']' {
            if bracket_stack.pop().is_none() {
                diags.push(SqlSyntaxDiagnostic {
                    range: pos..(pos + 1),
                    kind: SqlDiagnosticKind::UnmatchedClosingBracket,
                });
            }
            pos += 1;
            prev_word = None;
            continue;
        }
        if b == b';' && atomic_depth == 0 {
            flush_statement(&mut diags, &mut paren_stack, &mut bracket_stack, &mut case_stack);
            pos += 1;
            prev_word = None;
            continue;
        }
        if is_word_start(b) {
            let start = pos;
            while pos < bytes.len() && is_word_part(bytes[pos]) {
                pos += 1;
            }
            let word = sql[start..pos].to_ascii_lowercase();
            if word == "e" && bytes.get(pos) == Some(&b'\'') {
                let q_start = pos;
                let mut i = q_start + 1;
                let mut closed = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => {
                            i += 1;
                            if i < bytes.len()
                                && let Some(ch) = sql[i..].chars().next()
                            {
                                i += ch.len_utf8();
                            }
                        }
                        b'\'' => {
                            if bytes.get(i + 1) == Some(&b'\'') {
                                i += 2;
                            } else {
                                i += 1;
                                closed = true;
                                break;
                            }
                        }
                        _ => i += 1,
                    }
                }
                if !closed {
                    let end = line_end_of(sql, start).max(q_start + 1).min(bytes.len());
                    diags.push(SqlSyntaxDiagnostic {
                        range: start..end,
                        kind: SqlDiagnosticKind::UnterminatedString,
                    });
                }
                pos = i;
                prev_word = None;
                continue;
            }
            if word == "atomic" && prev_word.as_deref() == Some("begin") {
                atomic_depth += 1;
            } else if word == "case" && prev_word.as_deref() != Some("end") {
                // Ignore column/table references like `t.case`
                let preceded_by_dot = start > 0 && bytes[start - 1] == b'.';
                if !preceded_by_dot {
                    case_stack.push(start..pos);
                }
            } else if word == "end" {
                let preceded_by_dot = start > 0 && bytes[start - 1] == b'.';
                if !preceded_by_dot && case_stack.pop().is_none() && atomic_depth > 0 {
                    atomic_depth -= 1;
                }
            }
            prev_word = Some(word);
            continue;
        }
        if let Some(ch) = sql[pos..].chars().next() {
            pos += ch.len_utf8();
        } else {
            pos += 1;
        }
        prev_word = None;
    }

    flush_statement(&mut diags, &mut paren_stack, &mut bracket_stack, &mut case_stack);
    diags.sort_by_key(|d| (d.range.start, d.range.end));
    diags
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FmtTok {
    Word(String),
    Number(String),
    Literal(String),
    QuotedIdent(String),
    LineComment(String),
    BlockComment(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Dot,
    TypeCast,
    Op(String),
    Param(String),
}

fn is_sql_keyword(upper: &str) -> bool {
    matches!(
        upper,
        "SELECT"
            | "DISTINCT"
            | "ALL"
            | "FROM"
            | "WHERE"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "IS"
            | "NULL"
            | "TRUE"
            | "FALSE"
            | "AS"
            | "ON"
            | "USING"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "FULL"
            | "OUTER"
            | "CROSS"
            | "NATURAL"
            | "LATERAL"
            | "GROUP"
            | "BY"
            | "HAVING"
            | "ORDER"
            | "ASC"
            | "DESC"
            | "NULLS"
            | "FIRST"
            | "LAST"
            | "LIMIT"
            | "OFFSET"
            | "FETCH"
            | "NEXT"
            | "ROWS"
            | "ONLY"
            | "FOR"
            | "UPDATE"
            | "SHARE"
            | "KEY"
            | "NO"
            | "SKIP"
            | "LOCKED"
            | "NOWAIT"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
            | "WITH"
            | "RECURSIVE"
            | "MATERIALIZED"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "DEFAULT"
            | "SET"
            | "DELETE"
            | "MERGE"
            | "RETURNING"
            | "CONFLICT"
            | "DO"
            | "NOTHING"
            | "CASE"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "BETWEEN"
            | "LIKE"
            | "ILIKE"
            | "SIMILAR"
            | "TO"
            | "EXISTS"
            | "ANY"
            | "SOME"
            | "OVER"
            | "PARTITION"
            | "WINDOW"
            | "FILTER"
            | "CAST"
            | "CREATE"
            | "REPLACE"
            | "TEMP"
            | "TEMPORARY"
            | "TABLE"
            | "VIEW"
            | "INDEX"
            | "CONCURRENTLY"
            | "UNIQUE"
            | "IF"
            | "ALTER"
            | "DROP"
            | "CASCADE"
            | "RESTRICT"
            | "TRUNCATE"
            | "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "SAVEPOINT"
            | "EXPLAIN"
            | "ANALYZE"
            | "ANALYSE"
            | "BUFFERS"
            | "COSTS"
            | "SETTINGS"
            | "TIMING"
            | "SUMMARY"
            | "VERBOSE"
            | "FORMAT"
            | "TEXT"
            | "JSON"
            | "YAML"
            | "XML"
            | "SHOW"
            | "PRIMARY"
            | "FOREIGN"
            | "REFERENCES"
            | "CHECK"
            | "CONSTRAINT"
            | "GENERATED"
            | "ALWAYS"
            | "IDENTITY"
            | "COLLATE"
            | "LANGUAGE"
            | "ATOMIC"
            | "RETURNS"
            | "FUNCTION"
            | "PROCEDURE"
            | "TRIGGER"
            | "SCHEMA"
            | "DATABASE"
            | "GRANT"
            | "REVOKE"
            | "VACUUM"
            | "ADD"
            | "COLUMN"
            | "RENAME"
            | "TYPE"
            | "ENUM"
            | "OVERRIDING"
            | "SYSTEM"
            | "USER"
            | "VALUE"
    )
}

fn keyword_takes_space_before_lparen(upper: &str) -> bool {
    matches!(
        upper,
        "SELECT"
            | "DISTINCT"
            | "ALL"
            | "FROM"
            | "WHERE"
            | "AND"
            | "OR"
            | "NOT"
            | "IN"
            | "AS"
            | "ON"
            | "USING"
            | "JOIN"
            | "HAVING"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "CASE"
            | "EXISTS"
            | "VALUES"
            | "SET"
            | "OVER"
            | "FILTER"
            | "RETURNING"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
            | "WITH"
            | "BY"
            | "INTO"
            | "CONFLICT"
    )
}

fn is_pg_op_char(b: u8) -> bool {
    matches!(
        b,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'<'
            | b'>'
            | b'='
            | b'~'
            | b'!'
            | b'@'
            | b'#'
            | b'%'
            | b'^'
            | b'&'
            | b'|'
            | b'`'
            | b'?'
    )
}

fn is_pg_special_op_char(b: u8) -> bool {
    matches!(
        b,
        b'~' | b'!' | b'@' | b'#' | b'%' | b'^' | b'&' | b'|' | b'`' | b'?'
    )
}

/// Advances across SQL-standard newline-separated string literal continuations (`'foo'\n'bar'`).
fn skip_continued_single_quoted(sql: &str, first_end: usize) -> usize {
    let bytes = sql.as_bytes();
    let mut end = first_end;
    loop {
        let mut look = end;
        let mut saw_newline = false;
        while look < bytes.len() {
            let b = bytes[look];
            if b == b'\n' || b == b'\r' {
                saw_newline = true;
                look += 1;
            } else if is_horiz_ws(b) {
                look += 1;
            } else if b == b'-' && bytes.get(look + 1) == Some(&b'-') {
                look = skip_line_comment(sql, look);
            } else if b == b'/' && bytes.get(look + 1) == Some(&b'*') {
                let (c_end, closed) = skip_block_comment_checked(sql, look);
                if !closed {
                    break;
                }
                if sql[look..c_end].contains('\n') {
                    saw_newline = true;
                }
                look = c_end;
            } else {
                break;
            }
        }
        if saw_newline && bytes.get(look) == Some(&b'\'') {
            end = skip_single_quoted(sql, look, false);
        } else {
            break;
        }
    }
    end
}

fn scan_pg_number_end(bytes: &[u8], start: usize) -> usize {
    let mut pos = start;
    if bytes[pos] == b'0' && matches!(bytes.get(pos + 1), Some(b'x' | b'X' | b'o' | b'O' | b'b' | b'B')) {
        let kind = bytes[pos + 1].to_ascii_lowercase();
        let valid_digit = |c: u8| match kind {
            b'x' => c.is_ascii_hexdigit() || c == b'_',
            b'o' => (b'0'..=b'7').contains(&c) || c == b'_',
            _ => c == b'0' || c == b'1' || c == b'_',
        };
        if bytes.get(pos + 2).is_some_and(|&c| valid_digit(c)) {
            pos += 2;
            while pos < bytes.len() && valid_digit(bytes[pos]) {
                pos += 1;
            }
            return pos;
        }
    }

    if bytes[pos] == b'.' {
        pos += 1;
        while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
            pos += 1;
        }
    } else {
        while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b'.') && bytes.get(pos + 1) != Some(&b'.') {
            let next = bytes.get(pos + 1).copied();
            if next.is_some_and(|c| c.is_ascii_digit() || c == b'_' || matches!(c, b'e' | b'E')) {
                pos += 1;
                while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                    pos += 1;
                }
            }
        }
    }

    if matches!(bytes.get(pos), Some(b'e' | b'E')) {
        let mut e_pos = pos + 1;
        if matches!(bytes.get(e_pos), Some(b'+' | b'-')) {
            e_pos += 1;
        }
        if bytes.get(e_pos).is_some_and(u8::is_ascii_digit) {
            pos = e_pos;
            while pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'_') {
                pos += 1;
            }
        }
    }
    pos
}

fn tokenize_for_format(sql: &str) -> Vec<FmtTok> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let b = bytes[pos];
        if is_ws(b) {
            pos += 1;
            continue;
        }
        if b == b'-' && bytes.get(pos + 1) == Some(&b'-') {
            let end = skip_line_comment(sql, pos);
            tokens.push(FmtTok::LineComment(sql[pos..end].trim_end().to_owned()));
            pos = end;
            continue;
        }
        if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            let end = skip_block_comment(sql, pos);
            tokens.push(FmtTok::BlockComment(sql[pos..end].to_owned()));
            pos = end;
            continue;
        }
        if b == b'\'' {
            let first_end = skip_single_quoted(sql, pos, false);
            let end = skip_continued_single_quoted(sql, first_end);
            tokens.push(FmtTok::Literal(sql[pos..end].to_owned()));
            pos = end;
            continue;
        }
        if b == b'"' {
            let end = skip_double_quoted(sql, pos);
            tokens.push(FmtTok::QuotedIdent(sql[pos..end].to_owned()));
            pos = end;
            continue;
        }
        if b == b'$' {
            if let Some(end) = try_skip_dollar_quoted(sql, pos) {
                tokens.push(FmtTok::Literal(sql[pos..end].to_owned()));
                pos = end;
                continue;
            }
            if bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) {
                let start = pos;
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                tokens.push(FmtTok::Param(sql[start..pos].to_owned()));
                continue;
            }
        }
        if b.is_ascii_digit() || (b == b'.' && bytes.get(pos + 1).is_some_and(u8::is_ascii_digit))
        {
            let end = scan_pg_number_end(bytes, pos);
            tokens.push(FmtTok::Number(sql[pos..end].to_owned()));
            pos = end;
            continue;
        }
        if is_word_start(b) {
            let start = pos;
            while pos < bytes.len() && is_word_part(bytes[pos]) {
                pos += 1;
            }
            let raw = &sql[start..pos];
            if (raw.eq_ignore_ascii_case("e")
                || raw.eq_ignore_ascii_case("b")
                || raw.eq_ignore_ascii_case("x")
                || raw.eq_ignore_ascii_case("n"))
                && bytes.get(pos) == Some(&b'\'')
            {
                let first_end = skip_single_quoted(sql, pos, raw.eq_ignore_ascii_case("e"));
                let end = skip_continued_single_quoted(sql, first_end);
                tokens.push(FmtTok::Literal(sql[start..end].to_owned()));
                pos = end;
            } else if raw.eq_ignore_ascii_case("u")
                && bytes.get(pos) == Some(&b'&')
                && bytes.get(pos + 1) == Some(&b'\'')
            {
                let first_end = skip_single_quoted(sql, pos + 1, false);
                let end = skip_continued_single_quoted(sql, first_end);
                tokens.push(FmtTok::Literal(sql[start..end].to_owned()));
                pos = end;
            } else if raw.eq_ignore_ascii_case("u")
                && bytes.get(pos) == Some(&b'&')
                && bytes.get(pos + 1) == Some(&b'"')
            {
                let end = skip_double_quoted(sql, pos + 1);
                tokens.push(FmtTok::QuotedIdent(sql[start..end].to_owned()));
                pos = end;
            } else {
                tokens.push(FmtTok::Word(raw.to_owned()));
            }
            continue;
        }

        match b {
            b'(' => {
                tokens.push(FmtTok::LParen);
                pos += 1;
            }
            b')' => {
                tokens.push(FmtTok::RParen);
                pos += 1;
            }
            b'[' => {
                tokens.push(FmtTok::LBracket);
                pos += 1;
            }
            b']' => {
                tokens.push(FmtTok::RBracket);
                pos += 1;
            }
            b',' => {
                tokens.push(FmtTok::Comma);
                pos += 1;
            }
            b';' => {
                tokens.push(FmtTok::Semicolon);
                pos += 1;
            }
            b'.' if bytes.get(pos + 1) != Some(&b'.') => {
                tokens.push(FmtTok::Dot);
                pos += 1;
            }
            b':' if bytes.get(pos + 1) == Some(&b':') => {
                tokens.push(FmtTok::TypeCast);
                pos += 2;
            }
            b':' if bytes.get(pos + 1) == Some(&b'=') => {
                tokens.push(FmtTok::Op(":=".to_owned()));
                pos += 2;
            }
            b'.' if bytes.get(pos + 1) == Some(&b'.') => {
                tokens.push(FmtTok::Op("..".to_owned()));
                pos += 2;
            }
            _ if is_pg_op_char(b) => {
                // Follow PostgreSQL's lexical operator rule (scan.l): consume maximal run of
                // operator chars stopping before `--` / `/*`, and trim trailing `+`/`-` unless
                // the operator contains one of PG's special operator characters (`~ ! @ # % ^ & | ` ?`).
                let start = pos;
                while pos < bytes.len() && is_pg_op_char(bytes[pos]) {
                    if (bytes[pos] == b'-' && bytes.get(pos + 1) == Some(&b'-'))
                        || (bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*'))
                    {
                        break;
                    }
                    pos += 1;
                }
                let has_special = bytes[start..pos].iter().copied().any(is_pg_special_op_char);
                if !has_special {
                    while pos - start > 1 && matches!(bytes[pos - 1], b'+' | b'-') {
                        pos -= 1;
                    }
                }
                tokens.push(FmtTok::Op(sql[start..pos].to_owned()));
            }
            _ => {
                if let Some(ch) = sql[pos..].chars().next() {
                    tokens.push(FmtTok::Op(ch.to_string()));
                    pos += ch.len_utf8();
                } else {
                    pos += 1;
                }
            }
        }
    }

    tokens
}

fn format_single_statement_tokens(tokens: &[FmtTok]) -> String {
    if tokens.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let mut paren_depth: usize = 0;
    let mut in_select_list = false;
    let mut in_between = false;
    let mut select_commas = 0usize;

    // Count top-level commas in SELECT list so multi-column SELECTs wrap cleanly while
    // single-expression queries (`SELECT 1`, `SELECT COUNT(*) FROM t`) stay compact.
    {
        let mut depth = 0usize;
        let mut seen_select = false;
        for tok in tokens {
            match tok {
                FmtTok::LParen => depth += 1,
                FmtTok::RParen => depth = depth.saturating_sub(1),
                FmtTok::Word(w) if depth == 0 => {
                    let up = w.to_ascii_uppercase();
                    if up == "SELECT" {
                        seen_select = true;
                    } else if seen_select
                        && matches!(
                            up.as_str(),
                            "FROM" | "WHERE" | "GROUP" | "ORDER" | "LIMIT" | "UNION" | "INTO"
                        )
                    {
                        break;
                    }
                }
                FmtTok::Comma if depth == 0 && seen_select => {
                    select_commas += 1;
                }
                _ => {}
            }
        }
    }
    let wrap_select_items = select_commas >= 1;

    let push_newline_indent = |out: &mut String, indent: usize| {
        while out.ends_with(' ') {
            out.pop();
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for _ in 0..indent {
            out.push(' ');
        }
    };

    let push_space_if_needed = |out: &mut String| {
        if !out.is_empty()
            && !out.ends_with(' ')
            && !out.ends_with('\n')
            && !out.ends_with('(')
            && !out.ends_with('[')
            && !out.ends_with('.')
            && !out.ends_with("::")
        {
            out.push(' ');
        }
    };

    let mut prev_sig: Option<&FmtTok> = None;

    for (i, tok) in tokens.iter().enumerate() {
        let next_sig = tokens[i + 1..]
            .iter()
            .find(|t| !matches!(t, FmtTok::LineComment(_) | FmtTok::BlockComment(_)));

        match tok {
            FmtTok::LineComment(c) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(c);
                out.push('\n');
            }
            FmtTok::BlockComment(c) => {
                push_space_if_needed(&mut out);
                out.push_str(c);
            }
            FmtTok::LParen => {
                let space_before = match prev_sig {
                    Some(FmtTok::Word(w)) => {
                        let up = w.to_ascii_uppercase();
                        keyword_takes_space_before_lparen(&up)
                    }
                    Some(FmtTok::Op(_)) | Some(FmtTok::Comma) => true,
                    _ => false,
                };
                if space_before {
                    push_space_if_needed(&mut out);
                }
                out.push('(');
                paren_depth += 1;
                prev_sig = Some(tok);
            }
            FmtTok::RParen => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push(')');
                paren_depth = paren_depth.saturating_sub(1);
                prev_sig = Some(tok);
            }
            FmtTok::LBracket => {
                out.push('[');
                prev_sig = Some(tok);
            }
            FmtTok::RBracket => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push(']');
                prev_sig = Some(tok);
            }
            FmtTok::Dot => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('.');
                prev_sig = Some(tok);
            }
            FmtTok::TypeCast => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push_str("::");
                prev_sig = Some(tok);
            }
            FmtTok::Comma => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push(',');
                if paren_depth == 0 && in_select_list && wrap_select_items {
                    push_newline_indent(&mut out, 2);
                } else {
                    out.push(' ');
                }
                prev_sig = Some(tok);
            }
            FmtTok::Semicolon => {
                while out.ends_with(' ') || out.ends_with('\n') {
                    out.pop();
                }
                out.push(';');
                prev_sig = Some(tok);
            }
            FmtTok::Op(op) => {
                // Unary +/- immediately after `(`, `[`, `,`, or another operator/keyword
                let is_unary_sign = (op == "-" || op == "+")
                    && matches!(
                        prev_sig,
                        None | Some(FmtTok::LParen)
                            | Some(FmtTok::LBracket)
                            | Some(FmtTok::Comma)
                            | Some(FmtTok::Op(_))
                    );
                let is_unary_after_kw = (op == "-" || op == "+")
                    && matches!(prev_sig, Some(FmtTok::Word(w)) if is_sql_keyword(&w.to_ascii_uppercase()));
                if is_unary_sign {
                    if matches!(prev_sig, Some(FmtTok::Op(_)) | Some(FmtTok::Comma)) {
                        push_space_if_needed(&mut out);
                    }
                    out.push_str(op);
                } else if is_unary_after_kw {
                    push_space_if_needed(&mut out);
                    out.push_str(op);
                } else {
                    push_space_if_needed(&mut out);
                    out.push_str(op);
                    if !matches!(next_sig, Some(FmtTok::Comma | FmtTok::RParen | FmtTok::Semicolon))
                    {
                        out.push(' ');
                    }
                }
                prev_sig = Some(tok);
            }
            FmtTok::Number(n) | FmtTok::Literal(n) | FmtTok::QuotedIdent(n) | FmtTok::Param(n) => {
                let after_unary = matches!(prev_sig, Some(FmtTok::Op(op)) if (op == "-" || op == "+") && out.ends_with(op.as_str()));
                if !after_unary {
                    push_space_if_needed(&mut out);
                }
                out.push_str(n);
                prev_sig = Some(tok);
            }
            FmtTok::Word(raw) => {
                let after_dot = matches!(prev_sig, Some(FmtTok::Dot));
                let after_cast = matches!(prev_sig, Some(FmtTok::TypeCast));
                let before_lparen = matches!(next_sig, Some(FmtTok::LParen));
                let up = raw.to_ascii_uppercase();
                let is_kw = !after_dot
                    && !after_cast
                    && is_sql_keyword(&up)
                    && (!before_lparen || keyword_takes_space_before_lparen(&up) || up == "CAST");
                let text = if is_kw { up.as_str() } else { raw.as_str() };

                let prev_word_up = match prev_sig {
                    Some(FmtTok::Word(pw)) => Some(pw.to_ascii_uppercase()),
                    _ => None,
                };
                let next_word_up = match next_sig {
                    Some(FmtTok::Word(nw)) => Some(nw.to_ascii_uppercase()),
                    _ => None,
                };

                if paren_depth == 0 && is_kw {
                    let is_join_prefix = matches!(
                        up.as_str(),
                        "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS" | "NATURAL"
                    ) && matches!(
                        next_word_up.as_deref(),
                        Some("JOIN" | "OUTER")
                    );
                    let is_standalone_join = up == "JOIN"
                        && !matches!(
                            prev_word_up.as_deref(),
                            Some("INNER" | "LEFT" | "RIGHT" | "FULL" | "OUTER" | "CROSS" | "NATURAL")
                        );
                    let is_major_clause = matches!(
                        up.as_str(),
                        "FROM"
                            | "WHERE"
                            | "HAVING"
                            | "LIMIT"
                            | "OFFSET"
                            | "FETCH"
                            | "RETURNING"
                            | "VALUES"
                            | "UNION"
                            | "INTERSECT"
                            | "EXCEPT"
                            | "WINDOW"
                    ) || (up == "GROUP" && next_word_up.as_deref() == Some("BY"))
                        || (up == "ORDER" && next_word_up.as_deref() == Some("BY"))
                        || (up == "SET" && prev_word_up.as_deref() != Some("UPDATE"))
                        || (up == "ON" && next_word_up.as_deref() == Some("CONFLICT"))
                        || (up == "SELECT" && !out.is_empty() && !out.ends_with('\n'))
                        || is_join_prefix
                        || is_standalone_join;

                    if is_major_clause {
                        in_select_list = up == "SELECT";
                        in_between = false;
                        push_newline_indent(&mut out, 0);
                    } else if up == "SELECT" {
                        in_select_list = true;
                    } else if up == "BETWEEN" {
                        in_between = true;
                        push_space_if_needed(&mut out);
                    } else if up == "AND" && in_between {
                        in_between = false;
                        push_space_if_needed(&mut out);
                    } else if matches!(up.as_str(), "AND" | "OR") && !in_select_list {
                        push_newline_indent(&mut out, 2);
                    } else {
                        push_space_if_needed(&mut out);
                    }
                } else {
                    push_space_if_needed(&mut out);
                }

                out.push_str(text);

                // After top-level `SELECT` (or `SELECT DISTINCT` / `SELECT ALL`), break onto indented line
                let break_after_select = paren_depth == 0
                    && is_kw
                    && wrap_select_items
                    && ((up == "SELECT"
                        && !matches!(next_word_up.as_deref(), Some("DISTINCT" | "ALL")))
                        || (matches!(up.as_str(), "DISTINCT" | "ALL")
                            && in_select_list
                            && next_word_up.as_deref() != Some("ON")));
                if break_after_select {
                    push_newline_indent(&mut out, 2);
                }
                prev_sig = Some(tok);
            }
        }
    }

    out.trim().to_owned()
}

/// Formats one or more PostgreSQL SQL statements cleanly while preserving strings,
/// dollar-quoted blocks, quoted identifiers, comments, and PostgreSQL operators verbatim.
///
/// Leaves inputs containing unterminated strings/comments unchanged to avoid altering broken SQL.
pub fn format_sql(sql: &str) -> String {
    if diagnose_sql_syntax(sql).iter().any(|d| {
        matches!(
            d.kind,
            SqlDiagnosticKind::UnterminatedString
                | SqlDiagnosticKind::UnterminatedQuotedIdent
                | SqlDiagnosticKind::UnterminatedDollarQuote
                | SqlDiagnosticKind::UnterminatedBlockComment
        )
    }) {
        return sql.to_owned();
    }
    let tokens = tokenize_for_format(sql);
    if tokens.is_empty() {
        return sql.trim().to_owned();
    }

    let mut groups: Vec<Vec<FmtTok>> = Vec::new();
    let mut current: Vec<FmtTok> = Vec::new();
    let mut atomic_depth = 0usize;
    let mut case_depth = 0usize;
    let mut prev_word: Option<String> = None;
    let mut header_words: Vec<String> = Vec::with_capacity(4);
    let mut is_routine_def = false;

    for tok in tokens {
        match &tok {
            FmtTok::Word(w) => {
                let lo = w.to_ascii_lowercase();
                if record_routine_header_word(&mut header_words, &lo) {
                    is_routine_def = true;
                }
                if is_routine_def && lo == "atomic" && prev_word.as_deref() == Some("begin") {
                    atomic_depth += 1;
                } else if atomic_depth > 0 {
                    if lo == "case" && prev_word.as_deref() != Some("end") {
                        case_depth += 1;
                    } else if lo == "end" {
                        if case_depth > 0 {
                            case_depth -= 1;
                        } else {
                            atomic_depth -= 1;
                        }
                    }
                }
                prev_word = Some(lo);
                current.push(tok);
            }
            FmtTok::Semicolon if atomic_depth == 0 => {
                current.push(tok);
                groups.push(std::mem::take(&mut current));
                prev_word = None;
                header_words.clear();
                is_routine_def = false;
                case_depth = 0;
            }
            FmtTok::LineComment(_) | FmtTok::BlockComment(_) => {
                current.push(tok);
            }
            _ => {
                prev_word = None;
                current.push(tok);
            }
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }

    groups
        .iter()
        .map(|g| format_single_statement_tokens(g))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Formats a selected sub-range inside `full` while preserving boundary whitespace/newlines
/// so trailing `--` line comments never swallow the next line (e.g. a `WHERE` clause) and
/// adjacent tokens outside the selection never merge together.
pub fn format_sql_selection(full: &str, range: Range<usize>) -> String {
    let start = floor_char_boundary(full, range.start);
    let end = floor_char_boundary(full, range.end).max(start);
    let selected = &full[start..end];
    if selected.trim().is_empty() {
        return selected.to_owned();
    }

    let mut formatted = format_sql(selected);
    let before = &full[..start];
    let after = &full[end..];

    // Preserve leading whitespace/newlines from selection, or separate from adjacent word before selection.
    let leading_ws: &str = &selected[..selected.len() - selected.trim_start().len()];
    if !leading_ws.is_empty() {
        formatted = format!("{leading_ws}{formatted}");
    } else if before.as_bytes().last().is_some_and(|&b| is_word_part(b))
        && formatted.as_bytes().first().is_some_and(|&b| is_word_part(b))
    {
        formatted.insert(0, ' ');
    }

    // Preserve trailing newlines/whitespace from selection, and guarantee a newline after a
    // trailing `--` line comment whenever more SQL follows on the remainder of the buffer.
    let trailing_ws: &str = &selected[selected.trim_end().len()..];
    let ends_with_line_comment = matches!(
        tokenize_for_format(&formatted).last(),
        Some(FmtTok::LineComment(_))
    );
    if !trailing_ws.is_empty() {
        formatted.push_str(trailing_ws);
    } else if ends_with_line_comment
        && !after.is_empty()
        && !after.starts_with('\n')
        && !after.starts_with('\r')
    {
        formatted.push('\n');
    } else if after.as_bytes().first().is_some_and(|&b| is_word_part(b))
        && formatted.as_bytes().last().is_some_and(|&b| is_word_part(b))
    {
        formatted.push(' ');
    }

    formatted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_statements_with_quotes_comments_and_dollar_quotes() {
        let sql = r#"
-- 1. 문자열과 주석 안의 세미콜론 무시
SELECT 'a;b', 'it''s; still string', E'escaped\';semi', "col;name" FROM t; -- trailing;

/* nested /* ; */ comment ; */
DO $fn$
BEGIN
    PERFORM pg_sleep(0);
    RAISE NOTICE 'hello; world $$ ; $$';
END;
$fn$;

SELECT $$dollar;quote$$, $1;
"#;
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 3);
        assert!(stmts[0].text.starts_with("SELECT 'a;b'"));
        assert!(stmts[0].text.ends_with("FROM t;"));
        assert!(stmts[1].text.starts_with("DO $fn$"));
        assert!(stmts[1].text.ends_with("$fn$;"));
        assert_eq!(stmts[2].text, "SELECT $$dollar;quote$$, $1;");
    }

    #[test]
    fn handles_begin_atomic_functions_while_still_splitting_plain_transactions() {
        let sql = r#"
BEGIN;
UPDATE accounts SET balance = balance - 10 WHERE id = 1;
COMMIT;

CREATE FUNCTION add_safe(a int, b int) RETURNS int
LANGUAGE SQL
BEGIN ATOMIC
    SELECT CASE WHEN a IS NULL THEN 0 ELSE a END + b;
    SELECT a + b;
END;

SELECT add_safe(1, 2);
"#;
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 5);
        assert_eq!(stmts[0].text, "BEGIN;");
        assert_eq!(
            stmts[1].text,
            "UPDATE accounts SET balance = balance - 10 WHERE id = 1;"
        );
        assert_eq!(stmts[2].text, "COMMIT;");
        assert!(stmts[3].text.starts_with("CREATE FUNCTION add_safe"));
        assert!(stmts[3].text.ends_with("END;"));
        assert_eq!(stmts[4].text, "SELECT add_safe(1, 2);");
    }

    #[test]
    fn skips_empty_semicolons_and_comment_only_segments() {
        assert!(split_sql_statements("   \n-- only comment\n/* block */").is_empty());
        assert!(split_sql_statements(";;; ; ").is_empty());

        let stmts = split_sql_statements("; ; SELECT 1; ; -- note\nSELECT 2; ; -- eof");
        assert_eq!(stmts.len(), 2);
        assert_eq!(stmts[0].text, "SELECT 1;");
        assert_eq!(stmts[1].text, "SELECT 2;");
    }

    #[test]
    fn resolves_cursor_on_attached_comments_same_line_trailing_and_blank_gaps() {
        let sql = "-- Header comment\n\n-- Query 1\nSELECT 1; -- inline\n\n-- Query 2\nSELECT 2;\n";
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 2);
        assert_eq!((stmts[0].start_line, stmts[0].end_line), (4, 4));
        assert_eq!((stmts[1].start_line, stmts[1].end_line), (7, 7));

        // Detached header comment (line 1) -> None when multiple statements exist
        assert!(resolve_statement_at_cursor(&stmts, sql, 3).is_none());

        // Blank line 2 -> None
        let blank_line_2 = sql.find("\n\n-- Query 1").unwrap() + 1;
        assert!(resolve_statement_at_cursor(&stmts, sql, blank_line_2).is_none());

        // Attached leading comment (line 3) -> Query 1
        let q1_comment = sql.find("-- Query 1").unwrap();
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, q1_comment).map(|s| s.index),
            Some(0)
        );

        // Right after semicolon & on inline trailing comment (line 4) -> Query 1
        let q1_after_semi = sql.find("SELECT 1;").unwrap() + "SELECT 1;".len();
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, q1_after_semi).map(|s| s.index),
            Some(0)
        );
        let q1_inline = sql.find("inline").unwrap();
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, q1_inline).map(|s| s.index),
            Some(0)
        );

        // Blank line 5 between Query 1 and Query 2 -> None (prevents accidental execution!)
        let blank_line_5 = sql.find("\n\n-- Query 2").unwrap() + 1;
        assert!(resolve_statement_at_cursor(&stmts, sql, blank_line_5).is_none());

        // Attached comment (line 6) & body (line 7) -> Query 2
        let q2_comment = sql.find("-- Query 2").unwrap();
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, q2_comment).map(|s| s.index),
            Some(1)
        );
        let q2_end = sql.find("SELECT 2;").unwrap() + "SELECT 2;".len();
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, q2_end).map(|s| s.index),
            Some(1)
        );
    }

    #[test]
    fn resolves_two_statements_on_same_line_accurately() {
        let sql = "SELECT 1; SELECT 2;";
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 2);
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, 0).map(|s| s.index),
            Some(0)
        );
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, 9).map(|s| s.index),
            Some(0)
        );
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, 10).map(|s| s.index),
            Some(1)
        );
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, 19).map(|s| s.index),
            Some(1)
        );
    }

    #[test]
    fn single_statement_resolves_from_anywhere_in_buffer() {
        let sql = "   \n\nSELECT 1;\n\n   ";
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 1);
        assert_eq!(stmts[0].text, "SELECT 1;");
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, 0).map(|s| s.index),
            Some(0)
        );
        assert_eq!(
            resolve_statement_at_cursor(&stmts, sql, sql.len()).map(|s| s.index),
            Some(0)
        );
    }

    #[test]
    fn maps_korean_and_emoji_error_positions_and_line_cols_safely() {
        let sql = "SELECT '한글 🚀' AS label,\n  missing_col FROM t;";
        let target_byte = sql.find("missing_col").unwrap();
        let one_based_chars = sql[..target_byte].chars().count() as u32 + 1;
        assert_eq!(char_pos_to_byte_offset(sql, one_based_chars), target_byte);
        assert_eq!(offset_to_line_col(sql, target_byte), (2, 3));
        // Non-char-boundary byte offset clamps safely without panicking
        let inside_emoji = sql.find('🚀').unwrap() + 2;
        assert_eq!(offset_to_line_col(sql, inside_emoji), (1, 12));
    }

    #[test]
    fn summarizes_preview_and_handles_crlf_line_numbers() {
        let sql = "-- 한글 주석\r\nSELECT  id,\r\n  /* block */ memo\r\nFROM orders;\r\n\r\nSELECT 2;";
        let stmts = split_sql_statements(sql);
        assert_eq!(stmts.len(), 2);
        assert_eq!((stmts[0].start_line, stmts[0].end_line), (2, 4));
        assert_eq!((stmts[1].start_line, stmts[1].end_line), (6, 6));
        assert_eq!(stmts[0].preview, "SELECT id, memo FROM orders;");

        let long_korean = "SELECT '가나다라마바사아자차카타파하가나다라마바사아자차카타파하' AS 메모 FROM orders;";
        let short = summarize_sql_preview(long_korean, 16);
        assert!(short.ends_with('…'));
        assert!(short.chars().count() <= 16);
    }

    #[test]
    fn diagnoses_unterminated_literals_comments_and_unbalanced_delimiters_without_false_positives() {
        // Valid PostgreSQL constructs (including PG casts, JSONB, dollar-quotes, END as COMMIT)
        let valid = r#"
BEGIN;
SELECT o.id::text, o.metadata->>'tier', arr[1],
       CASE WHEN o.amount_krw > 0 THEN 'ok' ELSE 'zero' END AS flag
FROM public.orders o
WHERE o.memo LIKE '%문 앞%';
END;
DO $$ BEGIN PERFORM 1; END; $$;
"#;
        assert!(
            diagnose_sql_syntax(valid).is_empty(),
            "valid PG SQL must produce zero diagnostics: {:?}",
            diagnose_sql_syntax(valid)
        );

        let broken = "SELECT 'unterminated";
        let d = diagnose_sql_syntax(broken);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].kind, SqlDiagnosticKind::UnterminatedString);

        let broken_parens = "SELECT (1 + 2; SELECT 1 + 2); SELECT [1;";
        let d2 = diagnose_sql_syntax(broken_parens);
        assert_eq!(
            d2.iter().map(|x| x.kind).collect::<Vec<_>>(),
            vec![
                SqlDiagnosticKind::UnclosedParen,
                SqlDiagnosticKind::UnmatchedClosingParen,
                SqlDiagnosticKind::UnclosedBracket,
            ]
        );

        let broken_case = "SELECT CASE WHEN a > 1 THEN 'x' FROM t;";
        let d3 = diagnose_sql_syntax(broken_case);
        assert_eq!(d3.len(), 1);
        assert_eq!(d3[0].kind, SqlDiagnosticKind::UnclosedCase);

        let broken_dollar = "SELECT $tag$ unclosed body";
        let d4 = diagnose_sql_syntax(broken_dollar);
        assert_eq!(d4.len(), 1);
        assert_eq!(d4[0].kind, SqlDiagnosticKind::UnterminatedDollarQuote);
    }

    #[test]
    fn detects_comment_and_string_offsets_for_completion_suppression() {
        let sql = "-- 한글 주석\nSELECT '문자열', $$달러$$ FROM orders;";
        assert!(is_offset_in_comment_or_string(sql, sql.find("한글").unwrap()));
        assert!(is_offset_in_comment_or_string(sql, sql.find("문자열").unwrap()));
        assert!(is_offset_in_comment_or_string(sql, sql.find("달러").unwrap()));
        assert!(!is_offset_in_comment_or_string(sql, sql.find("SELECT").unwrap()));
        assert!(!is_offset_in_comment_or_string(sql, sql.find("orders").unwrap()));
    }

    #[test]
    fn formats_postgresql_queries_preserving_operators_comments_and_multi_statements() {
        let messy = "select c.segment, count(o.id) as order_count, o.metadata->>'tier' as tier, o.id::text from public.orders o left join public.customers c on c.id=o.customer_id where o.amount_krw between 1000 and 50000 and o.status='paid' group by c.segment order by order_count desc limit 20; select id, \"주문번호\" from public.orders;";
        let formatted = format_sql(messy);
        assert!(formatted.contains("SELECT\n  c.segment,\n  count(o.id) AS order_count,"));
        assert!(formatted.contains("o.metadata ->> 'tier' AS tier"));
        assert!(formatted.contains("o.id::text"));
        assert!(formatted.contains("\nFROM public.orders o\nLEFT JOIN public.customers c ON c.id = o.customer_id"));
        assert!(formatted.contains("WHERE o.amount_krw BETWEEN 1000 AND 50000\n  AND o.status = 'paid'"));
        assert!(formatted.contains("\nGROUP BY c.segment\nORDER BY order_count DESC\nLIMIT 20;\n\nSELECT\n  id,\n  \"주문번호\"\nFROM public.orders;"));
    }

    #[test]
    fn guards_against_review_regressions_in_splitter_cursor_and_formatter() {
        // CR1: Selection formatting preserves trailing newline after `--` line comment so `WHERE` is never swallowed.
        let update_sql = "UPDATE t SET v=7 -- note\nWHERE id=1;";
        let sel_end = update_sql.find("WHERE").unwrap();
        let formatted_sel = format_sql_selection(update_sql, 0..sel_end);
        let merged = format!("{formatted_sel}{}", &update_sql[sel_end..]);
        assert!(
            merged.contains("-- note\nWHERE id=1;"),
            "selection formatting must keep WHERE on its own line, got: {merged:?}"
        );

        // CR2: Unterminated block comment at EOF must NOT be stripped from executable statement.
        let unclosed = "UPDATE tmp_review SET id=9 /* WHERE id=0";
        let stmts = split_sql_statements(unclosed);
        assert_eq!(stmts.len(), 1);
        assert!(
            stmts[0].text.contains("/* WHERE id=0"),
            "unterminated block comment must stay in statement text so PG rejects it, got: {:?}",
            stmts[0].text
        );

        // CR3: `begin atomic` alias in a regular SELECT must NOT suppress `;` splitting!
        let sneaky = "SELECT begin atomic FROM (VALUES (1)) t(begin); DELETE FROM tmp_review;";
        let sneaky_stmts = split_sql_statements(sneaky);
        assert_eq!(
            sneaky_stmts.len(),
            2,
            "non-routine `begin atomic` alias must split into 2 statements"
        );
        assert!(sneaky_stmts[0].text.starts_with("SELECT begin atomic"));
        assert!(sneaky_stmts[1].text.starts_with("DELETE FROM tmp_review"));

        // CR5: Half-open range check on `DELETE FROM t;SELECT 2;` resolves `|SELECT 2;` to statement 2!
        let adjacent = "DELETE FROM t;SELECT 2;";
        let adj_stmts = split_sql_statements(adjacent);
        assert_eq!(adj_stmts.len(), 2);
        let select_pos = adjacent.find("SELECT 2").unwrap();
        let resolved = resolve_statement_at_cursor(&adj_stmts, adjacent, select_pos).unwrap();
        assert_eq!(resolved.index, 1, "cursor at |SELECT 2; must resolve to SELECT 2;");

        // CR6: PG 16+ numeric literals, arbitrary PG operators (`@@`, `<->`, `@?`), and newline-continued strings.
        let pg_literals = "select 1_000, 0x2a, 0b1010, 0o755, .5, a @@ b, c <-> d, 'foo'\n'bar' from t;";
        let fmt = format_sql(pg_literals);
        assert!(fmt.contains("1_000"), "must preserve underscore numeric literal: {fmt}");
        assert!(fmt.contains("0x2a"), "must preserve hex numeric literal: {fmt}");
        assert!(fmt.contains("0b1010"), "must preserve binary numeric literal: {fmt}");
        assert!(fmt.contains("0o755"), "must preserve octal numeric literal: {fmt}");
        assert!(fmt.contains("a @@ b"), "must preserve @@ operator: {fmt}");
        assert!(fmt.contains("c <-> d"), "must preserve <-> operator: {fmt}");
        assert!(fmt.contains("'foo'\n'bar'"), "must preserve newline-continued string literal: {fmt}");

        // CR15: Large script splitting keeps O(N) performance and accurate 1-based line numbers.
        let big = "SELECT 1;\n".repeat(4000);
        let big_stmts = split_sql_statements(&big);
        assert_eq!(big_stmts.len(), 4000);
        assert_eq!(big_stmts.first().unwrap().start_line, 1);
        assert_eq!(big_stmts.last().unwrap().start_line, 4000);
    }
}
