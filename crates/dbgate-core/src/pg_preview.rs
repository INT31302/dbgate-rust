const MAX_IDENTIFIER_BYTES: usize = 63;

const RESERVED_WORDS: &[&str] = &[
    "all",
    "and",
    "any",
    "as",
    "case",
    "distinct",
    "else",
    "except",
    "exists",
    "from",
    "having",
    "in",
    "intersect",
    "limit",
    "not",
    "offset",
    "on",
    "or",
    "select",
    "some",
    "then",
    "union",
    "using",
    "values",
    "when",
    "where",
];

const WRAPPER_PREFIX: &str = "WITH _dbgate_preview AS MATERIALIZED (\n";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LimitedQuery {
    pub sql: String,
    pub body_chars: u32,
    pub called_names: Vec<String>,
    pub referenced_relations: Vec<String>,
}

impl LimitedQuery {
    pub(super) fn map_error_position(&self, pos: u32) -> Option<u32> {
        let prefix_chars = WRAPPER_PREFIX.len() as u32;
        if pos > prefix_chars
            && pos <= prefix_chars.saturating_add(self.body_chars).saturating_add(1)
        {
            Some(pos - prefix_chars)
        } else {
            None
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    QuotedIdent(String),
    Symbol(u8),
    Literal,
}

struct Scanner<'a> {
    sql: &'a str,
    pos: usize,
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii()
}

fn is_word_part(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

impl Scanner<'_> {
    fn peek(&self, offset: usize) -> Option<u8> {
        self.sql.as_bytes().get(self.pos + offset).copied()
    }

    fn skip_blank(&mut self) -> Option<()> {
        loop {
            match (self.peek(0), self.peek(1)) {
                (Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c), _) => self.pos += 1,
                (Some(b'-'), Some(b'-')) => {
                    while !matches!(self.peek(0), None | Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                }
                (Some(b'/'), Some(b'*')) => self.skip_block_comment()?,
                _ => return Some(()),
            }
        }
    }

    fn skip_block_comment(&mut self) -> Option<()> {
        let mut depth = 0;
        loop {
            match (self.peek(0)?, self.peek(1)) {
                (b'/', Some(b'*')) => {
                    depth += 1;
                    self.pos += 2;
                }
                (b'*', Some(b'/')) => {
                    depth -= 1;
                    self.pos += 2;
                    if depth == 0 {
                        return Some(());
                    }
                }
                _ => self.pos += 1,
            }
        }
    }

    fn skip_string(&mut self, backslash_escapes: bool) -> Option<()> {
        self.pos += 1;
        loop {
            match (self.peek(0)?, self.peek(1)) {
                (b'\\', Some(_)) if backslash_escapes => self.pos += 2,
                (b'\\', Some(b'\'')) => return None,
                (b'\'', Some(b'\'')) => self.pos += 2,
                (b'\'', _) => {
                    self.pos += 1;
                    return Some(());
                }
                _ => self.pos += 1,
            }
        }
    }

    fn quoted_ident(&mut self) -> Option<String> {
        let start = self.pos + 1;
        self.pos = start;
        loop {
            match (self.peek(0)?, self.peek(1)) {
                (b'"', Some(b'"')) => self.pos += 2,
                (b'"', _) => {
                    self.pos += 1;
                    return Some(self.sql[start..self.pos - 1].replace("\"\"", "\""));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn skip_dollar_string(&mut self) -> Option<bool> {
        let rest = &self.sql[self.pos..];
        let Some(tag_len) = rest[1..].find('$') else {
            return Some(false);
        };
        let tag = &rest[1..=tag_len];
        let is_tag = tag.bytes().all(is_word_part) && tag.bytes().next().is_none_or(is_word_start);
        if !is_tag {
            return Some(false);
        }
        let delimiter = &rest[..tag_len + 2];
        self.pos += delimiter.len() + rest[delimiter.len()..].find(delimiter)? + delimiter.len();
        Some(true)
    }

    fn next(&mut self) -> Option<Option<Token>> {
        self.skip_blank()?;
        let Some(byte) = self.peek(0) else {
            return Some(None);
        };
        let token = match byte {
            b'\'' => {
                self.skip_string(false)?;
                Token::Literal
            }
            b'"' => Token::QuotedIdent(self.quoted_ident()?),
            b'$' if self.skip_dollar_string()? => Token::Literal,
            _ if is_word_start(byte) => {
                let start = self.pos;
                while self.peek(0).is_some_and(is_word_part) {
                    self.pos += 1;
                }
                let word = self.sql[start..self.pos].to_ascii_lowercase();
                match (word.as_str(), self.peek(0), self.peek(1)) {
                    ("e", Some(b'\''), _) => {
                        self.skip_string(true)?;
                        Token::Literal
                    }
                    ("u", Some(b'&'), Some(b'"')) => return None,
                    _ => Token::Word(word),
                }
            }
            _ => {
                self.pos += 1;
                Token::Symbol(byte)
            }
        };
        Some(Some(token))
    }
}

pub(super) fn supports_limit(server_version: &str) -> bool {
    let digits = server_version
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    server_version[..digits]
        .parse::<u32>()
        .is_ok_and(|major| major >= 12)
}

pub(super) fn limit_query(sql: &str, max_rows: usize) -> Option<LimitedQuery> {
    let mut scanner = Scanner { sql, pos: 0 };
    let mut brackets = Vec::new();
    let mut called_names: Vec<String> = Vec::new();
    let mut referenced_relations: Vec<String> = Vec::new();
    let mut is_query = false;
    let mut body_end = None;
    let mut previous: Option<Token> = None;

    while let Some(token) = scanner.next()? {
        if token == Token::Symbol(b';') {
            body_end = body_end.or(Some(scanner.pos - 1));
            continue;
        }
        if body_end.is_some() {
            return None;
        }
        match &token {
            Token::Word(word) => {
                if !is_query {
                    if !matches!(word.as_str(), "select" | "with" | "values" | "table") {
                        return None;
                    }
                    is_query = true;
                }
                let after_for = previous == Some(Token::Word("for".into()));
                match word.as_str() {
                    "into" | "insert" | "update" | "delete" | "merge" => return None,
                    "no" | "key" | "share" if after_for => return None,
                    _ => {}
                }
                if !RESERVED_WORDS.contains(&word.as_str())
                    && word.len() <= MAX_IDENTIFIER_BYTES
                    && !referenced_relations.contains(word)
                {
                    referenced_relations.push(word.clone());
                }
            }
            Token::QuotedIdent(name) => {
                if name.len() <= MAX_IDENTIFIER_BYTES && !referenced_relations.contains(name) {
                    referenced_relations.push(name.clone());
                }
            }
            Token::Symbol(b'(') => {
                brackets.push(b')');
                let name = match previous {
                    Some(Token::Word(word)) if !RESERVED_WORDS.contains(&word.as_str()) => {
                        Some(word)
                    }
                    Some(Token::QuotedIdent(name)) => Some(name),
                    _ => None,
                };
                if let Some(name) = name {
                    if name.len() > MAX_IDENTIFIER_BYTES {
                        return None;
                    }
                    if !called_names.contains(&name) {
                        called_names.push(name);
                    }
                }
            }
            Token::Symbol(b'[') => brackets.push(b']'),
            Token::Symbol(close @ (b')' | b']')) if brackets.pop() != Some(*close) => return None,
            _ => {}
        }
        previous = Some(token);
    }

    if !is_query || !brackets.is_empty() {
        return None;
    }
    let body = &sql[..body_end.unwrap_or(sql.len())];
    let body_chars = body.chars().count().min(u32::MAX as usize) as u32;
    Some(LimitedQuery {
        sql: format!("{WRAPPER_PREFIX}{body}\n) SELECT * FROM _dbgate_preview LIMIT {max_rows}"),
        body_chars,
        called_names,
        referenced_relations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(inner: &str) -> String {
        format!(
            "WITH _dbgate_preview AS MATERIALIZED (\n{inner}\n) SELECT * FROM _dbgate_preview LIMIT 501"
        )
    }

    fn assert_limited(sql: &str, inner: &str) {
        let query = limit_query(sql, 501).unwrap_or_else(|| panic!("should be limited: {sql}"));
        assert_eq!(query.sql, wrapped(inner), "{sql}");
    }

    fn assert_unlimited(sql: &str) {
        assert_eq!(limit_query(sql, 501), None, "should run unchanged: {sql}");
    }

    fn called(sql: &str) -> Vec<String> {
        limit_query(sql, 501).expect(sql).called_names
    }

    #[test]
    fn requires_server_with_materialized_cte() {
        for version in ["12.0", "15.15 (Debian 15.15-1.pgdg13+1)", "18.7", "19beta1"] {
            assert!(supports_limit(version), "{version}");
        }
        for version in ["11.22", "9.6.24", "8.0.2", ""] {
            assert!(!supports_limit(version), "{version}");
        }
    }

    #[test]
    fn limits_single_read_only_statements() {
        for sql in [
            "SELECT * FROM t",
            "select 1",
            "VALUES (1), (2)",
            "TABLE t",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "(SELECT 1) UNION (SELECT 2)",
            "/* note */ -- x\n SELECT 1",
            "SELECT 1 -- trailing note",
            "SELECT substring(x from 1 for 2) FROM t",
            "SELECT a[1], (b).c FROM t",
        ] {
            assert_limited(sql, sql);
        }
    }

    #[test]
    fn drops_trailing_semicolons_and_what_follows() {
        assert_limited("SELECT 1;", "SELECT 1");
        assert_limited("SELECT 1 ; -- done\n ; /* end */ ", "SELECT 1 ");
    }

    #[test]
    fn leaves_statements_which_must_run_completely() {
        for sql in [
            "",
            ";",
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1 RETURNING *",
            "EXPLAIN SELECT 1",
            "SHOW search_path",
            "BEGIN",
            "CALL p()",
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE t",
            "SELECT * INTO copy FROM t",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "with d as (insert into t values (1) returning *) select * from d",
            "WITH d AS (UPDATE t SET a = 1 RETURNING *) SELECT * FROM d",
            "WITH d AS (MERGE INTO t USING s ON true WHEN MATCHED THEN DO NOTHING RETURNING *) SELECT 1",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t FOR NO KEY UPDATE",
            "SELECT * FROM t for /* x */ share",
            "SELECT * FROM t FOR KEY SHARE",
            "SELECT * FROM t LIMIT 1for share",
        ] {
            assert_unlimited(sql);
        }
    }

    #[test]
    fn ignores_keywords_and_semicolons_in_quotes_and_comments() {
        for sql in [
            "SELECT 'a;b', 'it''s; INTO' FROM t",
            r#"SELECT "in;to", "a""b;" FROM t"#,
            r"SELECT E'it\'s; delete' FROM t",
            r"SELECT 'C:\dir', '\d+' FROM t",
            "SELECT $$a; delete '$$ FROM t",
            "SELECT $tag$ $$ ; ' $tag$ FROM t",
            "SELECT 1 /* ; /* nested ' */ delete */ FROM t",
            "SELECT 1 -- ; it's\n FROM t",
            "SELECT a$b$c, 한글_열 FROM 테이블",
        ] {
            assert_limited(sql, sql);
        }
    }

    #[test]
    fn leaves_text_which_can_not_be_wrapped_safely() {
        for sql in [
            "SELECT 1) AS x, (SELECT 2",
            "SELECT (1",
            "SELECT 1)",
            "SELECT 'open",
            "SELECT \"open",
            "SELECT $$open",
            "SELECT 1 /* open",
            r"SELECT 'a\'; DELETE FROM t; --'",
            r#"SELECT U&"\0066oo"(1)"#,
        ] {
            assert_unlimited(sql);
        }
    }

    #[test]
    fn collects_called_names_as_the_server_resolves_them() {
        assert_eq!(
            called("SELECT a, b FROM t WHERE (a = 1)"),
            Vec::<String>::new()
        );
        assert_eq!(
            called("SELECT Touch(id), count (*) FROM t"),
            ["touch", "count"]
        );
        assert_eq!(called("SELECT app.touch /* x */ (id) FROM t"), ["touch"]);
        assert_eq!(
            called(r#"SELECT app."Do ""It"""(id) FROM t"#),
            [r#"Do "It""#]
        );
        assert_eq!(
            called("SELECT 'touch(1)' -- touch(2)"),
            Vec::<String>::new()
        );
        assert_eq!(called("SELECT f(1), f(2)"), ["f"]);
    }

    #[test]
    fn leaves_calls_with_names_longer_than_server_identifiers() {
        assert_unlimited(&format!("SELECT {}(1)", "f".repeat(64)));
        assert_limited(
            &format!("SELECT {}(1)", "f".repeat(63)),
            &format!("SELECT {}(1)", "f".repeat(63)),
        );
    }

    #[test]
    fn maps_wrapped_error_positions_back_to_original_sql() {
        let sql = "SELECT '한글', missing_col FROM orders;";
        let limited = limit_query(sql, 501).unwrap();
        let target_char = sql[..sql.find("missing_col").unwrap()].chars().count() as u32 + 1;
        let wrapped_pos = WRAPPER_PREFIX.len() as u32 + target_char;
        assert_eq!(limited.map_error_position(wrapped_pos), Some(target_char));
        assert_eq!(limited.map_error_position(10), None);
        assert_eq!(limited.map_error_position(wrapped_pos + 100), None);
    }

    #[test]
    fn collects_referenced_relations_so_views_with_volatile_functions_are_detected() {
        let limited =
            limit_query(r#"SELECT * FROM public.volatile_view JOIN "Audit View" ON true"#, 501)
                .unwrap();
        assert!(limited
            .referenced_relations
            .contains(&"volatile_view".to_string()));
        assert!(limited
            .referenced_relations
            .contains(&"Audit View".to_string()));
    }
}
