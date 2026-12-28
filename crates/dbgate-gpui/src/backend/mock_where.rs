//! Lightweight PostgreSQL-compatible `WHERE` expression parser and evaluator for `MockBackend`.
//!
//! Supports boolean combinators (`AND`, `OR`, `NOT`, parentheses), comparisons (`=`, `!=`, `<>`,
//! `<`, `<=`, `>`, `>=`), pattern matching (`LIKE`, `ILIKE`, `NOT LIKE`, `NOT ILIKE`),
//! `IS [NOT] NULL`, `[NOT] IN (...)`, `[NOT] BETWEEN ... AND ...`, JSONB `->>'key'` lookup,
//! and simple `::type` casts with SQL three-valued NULL logic.

use super::{CommandError, PgColumnMeta, PgDataRow};
use dbgate_core::normalize_custom_where_clause;
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    QuotedIdent(String),
    StringLit(String),
    NumberLit(String),
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    ArrowText,
    DoubleColon,
    LParen,
    RParen,
    Comma,
    Minus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
}

#[derive(Debug, Clone)]
enum ValueExpr {
    Column {
        col_ix: usize,
        numeric: bool,
        boolean: bool,
        json_key: Option<String>,
        cast_text: bool,
    },
    Str(String),
    Num(f64, String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone)]
enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IsNull {
        operand: ValueExpr,
        negated: bool,
    },
    InList {
        operand: ValueExpr,
        list: Vec<ValueExpr>,
        negated: bool,
    },
    Between {
        operand: ValueExpr,
        low: ValueExpr,
        high: ValueExpr,
        negated: bool,
    },
    Like {
        operand: ValueExpr,
        pattern: ValueExpr,
        case_insensitive: bool,
        negated: bool,
    },
    Compare {
        left: ValueExpr,
        op: CmpOp,
        right: ValueExpr,
    },
    Truth(ValueExpr),
}

#[derive(Debug, Clone)]
pub(super) struct CompiledMockWhere {
    expr: Expr,
}

impl CompiledMockWhere {
    pub(super) fn parse(raw: &str, columns: &[PgColumnMeta]) -> Result<Option<Self>, CommandError> {
        let Some(cleaned) = normalize_custom_where_clause(raw)? else {
            return Ok(None);
        };
        let tokens = tokenize(&cleaned)?;
        if tokens.is_empty() {
            return Ok(None);
        }
        let mut parser = Parser {
            tokens,
            pos: 0,
            columns,
        };
        let expr = parser.parse_or()?;
        if let Some(tok) = parser.peek() {
            return Err(CommandError::sql(
                None,
                format!("WHERE 조건 구문 오류: 예상치 못한 토큰 {tok:?}"),
            ));
        }
        Ok(Some(Self { expr }))
    }

    pub(super) fn matches(&self, row: &PgDataRow) -> bool {
        eval_expr(&self.expr, row) == Some(true)
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, CommandError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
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
                return Err(CommandError::sql(None, "닫히지 않은 블록 주석(/*)입니다."));
            }
            continue;
        }
        // Single-quoted string literal
        if b == b'\'' {
            i += 1;
            let mut val = String::new();
            let mut closed = false;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        val.push('\'');
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    val.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return Err(CommandError::sql(None, "닫히지 않은 문자열 리터럴(')입니다."));
            }
            out.push(Token::StringLit(val));
            continue;
        }
        // Double-quoted identifier
        if b == b'"' {
            i += 1;
            let mut ident = String::new();
            let mut closed = false;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        ident.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    ident.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return Err(CommandError::sql(None, "닫히지 않은 식별자(\")입니다."));
            }
            out.push(Token::QuotedIdent(ident));
            continue;
        }
        // Multi-char operators
        if b == b'-' && i + 2 < len && bytes[i + 1] == b'>' && bytes[i + 2] == b'>' {
            out.push(Token::ArrowText);
            i += 3;
            continue;
        }
        if b == b':' && i + 1 < len && bytes[i + 1] == b':' {
            out.push(Token::DoubleColon);
            i += 2;
            continue;
        }
        if b == b'!' && i + 1 < len && bytes[i + 1] == b'=' {
            out.push(Token::Neq);
            i += 2;
            continue;
        }
        if b == b'<' && i + 1 < len && bytes[i + 1] == b'>' {
            out.push(Token::Neq);
            i += 2;
            continue;
        }
        if b == b'<' && i + 1 < len && bytes[i + 1] == b'=' {
            out.push(Token::Lte);
            i += 2;
            continue;
        }
        if b == b'>' && i + 1 < len && bytes[i + 1] == b'=' {
            out.push(Token::Gte);
            i += 2;
            continue;
        }
        match b {
            b'=' => {
                out.push(Token::Eq);
                i += 1;
                continue;
            }
            b'<' => {
                out.push(Token::Lt);
                i += 1;
                continue;
            }
            b'>' => {
                out.push(Token::Gt);
                i += 1;
                continue;
            }
            b'(' => {
                out.push(Token::LParen);
                i += 1;
                continue;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
                continue;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
                continue;
            }
            b'-' => {
                out.push(Token::Minus);
                i += 1;
                continue;
            }
            _ => {}
        }
        // Number literal
        if b.is_ascii_digit() {
            let start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < len && bytes[i] == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push(Token::NumberLit(input[start..i].to_owned()));
            continue;
        }
        // Bare identifier or keyword
        let ch = input[i..].chars().next().unwrap();
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            i += ch.len_utf8();
            while i < len {
                let next = input[i..].chars().next().unwrap();
                if next.is_alphanumeric() || next == '_' || next == '$' {
                    i += next.len_utf8();
                } else {
                    break;
                }
            }
            out.push(Token::Ident(input[start..i].to_owned()));
            continue;
        }
        return Err(CommandError::sql(
            None,
            format!("WHERE 조건에서 지원하지 않는 문자 '{ch}'입니다."),
        ));
    }

    Ok(out)
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    columns: &'a [PgColumnMeta],
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if let Some(Token::Ident(s)) = self.peek()
            && s.eq_ignore_ascii_case(kw)
        {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn peek_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Token::Ident(s)) if s.eq_ignore_ascii_case(kw))
    }

    fn parse_or(&mut self) -> Result<Expr, CommandError> {
        let mut left = self.parse_and()?;
        while self.eat_kw("OR") {
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, CommandError> {
        let mut left = self.parse_not()?;
        while self.eat_kw("AND") {
            let right = self.parse_not()?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, CommandError> {
        if self.eat_kw("NOT") {
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, CommandError> {
        if matches!(self.peek(), Some(Token::LParen)) {
            self.bump();
            let inner = self.parse_or()?;
            if !matches!(self.bump(), Some(Token::RParen)) {
                return Err(CommandError::sql(None, "WHERE 조건에 닫는 괄호 ')'가 필요합니다."));
            }
            return Ok(inner);
        }

        let left = self.parse_value()?;

        // IS [NOT] NULL
        if self.eat_kw("IS") {
            let negated = self.eat_kw("NOT");
            if self.eat_kw("NULL") {
                return Ok(Expr::IsNull {
                    operand: left,
                    negated,
                });
            }
            if self.eat_kw("TRUE") {
                return Ok(Expr::Compare {
                    left,
                    op: if negated { CmpOp::Neq } else { CmpOp::Eq },
                    right: ValueExpr::Bool(true),
                });
            }
            if self.eat_kw("FALSE") {
                return Ok(Expr::Compare {
                    left,
                    op: if negated { CmpOp::Neq } else { CmpOp::Eq },
                    right: ValueExpr::Bool(false),
                });
            }
            return Err(CommandError::sql(
                None,
                "IS 뒤에는 NULL, NOT NULL, TRUE 또는 FALSE가 와야 합니다.",
            ));
        }

        // [NOT] IN / LIKE / ILIKE / BETWEEN
        let negated = if self.peek_kw("NOT") {
            self.bump();
            true
        } else {
            false
        };

        if self.eat_kw("IN") {
            if !matches!(self.bump(), Some(Token::LParen)) {
                return Err(CommandError::sql(None, "IN 뒤에는 '(' 목록이 필요합니다."));
            }
            let mut list = Vec::new();
            if !matches!(self.peek(), Some(Token::RParen)) {
                loop {
                    list.push(self.parse_value()?);
                    if matches!(self.peek(), Some(Token::Comma)) {
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
            if !matches!(self.bump(), Some(Token::RParen)) {
                return Err(CommandError::sql(None, "IN 목록에 닫는 괄호 ')'가 필요합니다."));
            }
            return Ok(Expr::InList {
                operand: left,
                list,
                negated,
            });
        }

        if self.eat_kw("ILIKE") {
            let pattern = self.parse_value()?;
            return Ok(Expr::Like {
                operand: left,
                pattern,
                case_insensitive: true,
                negated,
            });
        }

        if self.eat_kw("LIKE") {
            let pattern = self.parse_value()?;
            return Ok(Expr::Like {
                operand: left,
                pattern,
                case_insensitive: false,
                negated,
            });
        }

        if self.eat_kw("BETWEEN") {
            let low = self.parse_value()?;
            if !self.eat_kw("AND") {
                return Err(CommandError::sql(
                    None,
                    "BETWEEN 조건에는 AND 키워드가 필요합니다.",
                ));
            }
            let high = self.parse_value()?;
            return Ok(Expr::Between {
                operand: left,
                low,
                high,
                negated,
            });
        }

        if negated {
            return Err(CommandError::sql(
                None,
                "NOT 뒤에는 IN, LIKE, ILIKE 또는 BETWEEN이 와야 합니다.",
            ));
        }

        // Comparison operator
        let cmp = match self.peek() {
            Some(Token::Eq) => Some(CmpOp::Eq),
            Some(Token::Neq) => Some(CmpOp::Neq),
            Some(Token::Lt) => Some(CmpOp::Lt),
            Some(Token::Lte) => Some(CmpOp::Lte),
            Some(Token::Gt) => Some(CmpOp::Gt),
            Some(Token::Gte) => Some(CmpOp::Gte),
            _ => None,
        };
        if let Some(op) = cmp {
            self.bump();
            let right = self.parse_value()?;
            return Ok(Expr::Compare { left, op, right });
        }

        Ok(Expr::Truth(left))
    }

    fn parse_value(&mut self) -> Result<ValueExpr, CommandError> {
        let tok = self
            .bump()
            .ok_or_else(|| CommandError::sql(None, "WHERE 조건에 값이 필요합니다."))?;
        let mut val = match tok {
            Token::StringLit(s) => ValueExpr::Str(s),
            Token::NumberLit(raw) => {
                let num = raw
                    .parse::<f64>()
                    .map_err(|_| CommandError::sql(None, format!("유효하지 않은 숫자 '{raw}'")))?;
                ValueExpr::Num(num, raw)
            }
            Token::Minus => match self.bump() {
                Some(Token::NumberLit(raw)) => {
                    let signed = format!("-{raw}");
                    let num = signed.parse::<f64>().map_err(|_| {
                        CommandError::sql(None, format!("유효하지 않은 숫자 '{signed}'"))
                    })?;
                    ValueExpr::Num(num, signed)
                }
                _ => return Err(CommandError::sql(None, "'-' 뒤에 숫자가 필요합니다.")),
            },
            Token::Ident(s) => {
                if s.eq_ignore_ascii_case("NULL") {
                    ValueExpr::Null
                } else if s.eq_ignore_ascii_case("TRUE") {
                    ValueExpr::Bool(true)
                } else if s.eq_ignore_ascii_case("FALSE") {
                    ValueExpr::Bool(false)
                } else {
                    self.resolve_column(&s, false)?
                }
            }
            Token::QuotedIdent(s) => self.resolve_column(&s, true)?,
            other => {
                return Err(CommandError::sql(
                    None,
                    format!("예상치 못한 토큰 {other:?}입니다."),
                ));
            }
        };

        // Optional JSONB `->> 'key'` extraction
        if matches!(self.peek(), Some(Token::ArrowText)) {
            self.bump();
            let key = match self.bump() {
                Some(Token::StringLit(k)) => k,
                _ => {
                    return Err(CommandError::sql(
                        None,
                        "->> 연산자 뒤에는 문자열 키('key')가 필요합니다.",
                    ));
                }
            };
            if let ValueExpr::Column {
                json_key,
                numeric,
                boolean,
                ..
            } = &mut val
            {
                *json_key = Some(key);
                *numeric = false;
                *boolean = false;
            } else {
                return Err(CommandError::sql(
                    None,
                    "->> 연산자는 열 이름 뒤에만 사용할 수 있습니다.",
                ));
            }
        }

        // Optional `::type` cast (e.g., `::text`, `::int`, `::numeric`)
        while matches!(self.peek(), Some(Token::DoubleColon)) {
            self.bump();
            let Some(Token::Ident(ty)) = self.bump() else {
                return Err(CommandError::sql(None, ":: 뒤에 타입 이름이 필요합니다."));
            };
            let ty_lower = ty.to_ascii_lowercase();
            if let ValueExpr::Column {
                cast_text,
                numeric,
                boolean,
                ..
            } = &mut val
            {
                if matches!(ty_lower.as_str(), "text" | "varchar" | "bpchar") {
                    *cast_text = true;
                    *numeric = false;
                    *boolean = false;
                } else if matches!(
                    ty_lower.as_str(),
                    "int" | "int2" | "int4" | "int8" | "integer" | "bigint" | "numeric" | "float8"
                ) {
                    *numeric = true;
                    *cast_text = false;
                } else if matches!(ty_lower.as_str(), "bool" | "boolean") {
                    *boolean = true;
                    *cast_text = false;
                }
            }
        }

        Ok(val)
    }

    fn resolve_column(&self, name: &str, quoted: bool) -> Result<ValueExpr, CommandError> {
        let found = self.columns.iter().enumerate().find(|(_, col)| {
            if quoted {
                col.name == name
            } else {
                col.name.eq_ignore_ascii_case(name)
            }
        });
        let Some((col_ix, meta)) = found else {
            return Err(CommandError::sql(
                None,
                format!("테이블에 존재하지 않는 열 \"{name}\"입니다."),
            ));
        };
        let numeric = dbgate_core::classify_pg_type(&meta.type_name).is_numeric();
        let boolean =
            dbgate_core::detect_pg_editor_kind(&meta.type_name) == dbgate_core::PgEditorKind::Boolean;
        Ok(ValueExpr::Column {
            col_ix,
            numeric,
            boolean,
            json_key: None,
            cast_text: false,
        })
    }
}

#[derive(Debug, Clone)]
enum EvalVal {
    Null,
    Text {
        value: String,
        numeric: bool,
        boolean: bool,
    },
    Num(f64, String),
    Bool(bool),
}

fn eval_value(expr: &ValueExpr, row: &PgDataRow) -> EvalVal {
    match expr {
        ValueExpr::Null => EvalVal::Null,
        ValueExpr::Str(s) => EvalVal::Text {
            value: s.clone(),
            numeric: false,
            boolean: false,
        },
        ValueExpr::Num(n, raw) => EvalVal::Num(*n, raw.clone()),
        ValueExpr::Bool(b) => EvalVal::Bool(*b),
        ValueExpr::Column {
            col_ix,
            numeric,
            boolean,
            json_key,
            cast_text,
        } => {
            let Some(cell) = row.cells.get(*col_ix).and_then(|c| c.as_deref()) else {
                return EvalVal::Null;
            };
            let resolved = if let Some(key) = json_key {
                let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(cell) else {
                    return EvalVal::Null;
                };
                match map.get(key) {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(serde_json::Value::Bool(b)) => b.to_string(),
                    Some(serde_json::Value::Null) | None => return EvalVal::Null,
                    Some(other) => other.to_string(),
                }
            } else {
                cell.to_owned()
            };
            EvalVal::Text {
                value: resolved,
                numeric: *numeric && !*cast_text,
                boolean: *boolean && !*cast_text,
            }
        }
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "t" | "true" | "1" | "yes" | "y" | "on" => Some(true),
        "f" | "false" | "0" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

fn eval_as_text(val: &EvalVal) -> Option<String> {
    match val {
        EvalVal::Null => None,
        EvalVal::Text { value, .. } => Some(value.clone()),
        EvalVal::Num(_, raw) => Some(raw.clone()),
        EvalVal::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
    }
}

fn compare_eval_vals(left: &EvalVal, right: &EvalVal) -> Option<Ordering> {
    if matches!(left, EvalVal::Null) || matches!(right, EvalVal::Null) {
        return None;
    }
    // Boolean comparison
    let left_is_bool = matches!(left, EvalVal::Bool(_) | EvalVal::Text { boolean: true, .. });
    let right_is_bool = matches!(right, EvalVal::Bool(_) | EvalVal::Text { boolean: true, .. });
    if left_is_bool || right_is_bool {
        let lb = match left {
            EvalVal::Bool(b) => Some(*b),
            EvalVal::Text { value, .. } => parse_bool(value),
            _ => None,
        };
        let rb = match right {
            EvalVal::Bool(b) => Some(*b),
            EvalVal::Text { value, .. } => parse_bool(value),
            _ => None,
        };
        if let (Some(a), Some(b)) = (lb, rb) {
            return Some(a.cmp(&b));
        }
    }

    // Numeric comparison
    let left_is_num = matches!(left, EvalVal::Num(..) | EvalVal::Text { numeric: true, .. });
    let right_is_num = matches!(right, EvalVal::Num(..) | EvalVal::Text { numeric: true, .. });
    if left_is_num || right_is_num {
        let ln = match left {
            EvalVal::Num(n, _) => Some(*n),
            EvalVal::Text { value, .. } => value.trim().parse::<f64>().ok(),
            _ => None,
        };
        let rn = match right {
            EvalVal::Num(n, _) => Some(*n),
            EvalVal::Text { value, .. } => value.trim().parse::<f64>().ok(),
            _ => None,
        };
        if let (Some(a), Some(b)) = (ln, rn) {
            return a.partial_cmp(&b);
        }
    }

    let ls = eval_as_text(left)?;
    let rs = eval_as_text(right)?;
    Some(ls.cmp(&rs))
}

fn eval_expr(expr: &Expr, row: &PgDataRow) -> Option<bool> {
    match expr {
        Expr::Or(a, b) => match (eval_expr(a, row), eval_expr(b, row)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        Expr::And(a, b) => match (eval_expr(a, row), eval_expr(b, row)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        Expr::Not(inner) => eval_expr(inner, row).map(|b| !b),
        Expr::IsNull { operand, negated } => {
            let is_null = matches!(eval_value(operand, row), EvalVal::Null);
            Some(if *negated { !is_null } else { is_null })
        }
        Expr::Compare { left, op, right } => {
            let lv = eval_value(left, row);
            let rv = eval_value(right, row);
            let ord = compare_eval_vals(&lv, &rv)?;
            Some(match op {
                CmpOp::Eq => ord.is_eq(),
                CmpOp::Neq => ord.is_ne(),
                CmpOp::Lt => ord.is_lt(),
                CmpOp::Lte => ord.is_le(),
                CmpOp::Gt => ord.is_gt(),
                CmpOp::Gte => ord.is_ge(),
            })
        }
        Expr::InList {
            operand,
            list,
            negated,
        } => {
            let lv = eval_value(operand, row);
            if matches!(lv, EvalVal::Null) {
                return None;
            }
            let mut saw_null = false;
            for item in list {
                let rv = eval_value(item, row);
                if matches!(rv, EvalVal::Null) {
                    saw_null = true;
                    continue;
                }
                if compare_eval_vals(&lv, &rv) == Some(Ordering::Equal) {
                    return Some(!*negated);
                }
            }
            if saw_null {
                None
            } else {
                Some(*negated)
            }
        }
        Expr::Between {
            operand,
            low,
            high,
            negated,
        } => {
            let v = eval_value(operand, row);
            let lo = eval_value(low, row);
            let hi = eval_value(high, row);
            let ge_lo = compare_eval_vals(&v, &lo).map(|o| o.is_ge());
            let le_hi = compare_eval_vals(&v, &hi).map(|o| o.is_le());
            let inside = match (ge_lo, le_hi) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            inside.map(|b| if *negated { !b } else { b })
        }
        Expr::Like {
            operand,
            pattern,
            case_insensitive,
            negated,
        } => {
            let text = eval_as_text(&eval_value(operand, row))?;
            let pat = eval_as_text(&eval_value(pattern, row))?;
            let matched = if *case_insensitive {
                sql_like_match(&text.to_lowercase(), &pat.to_lowercase())
            } else {
                sql_like_match(&text, &pat)
            };
            Some(if *negated { !matched } else { matched })
        }
        Expr::Truth(val_expr) => match eval_value(val_expr, row) {
            EvalVal::Null => None,
            EvalVal::Bool(b) => Some(b),
            EvalVal::Text { value, .. } => parse_bool(&value),
            EvalVal::Num(n, _) => Some(n != 0.0),
        },
    }
}

fn sql_like_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let mut p: Vec<(bool, char)> = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                p.push((false, escaped));
            } else {
                p.push((false, '\\'));
            }
        } else if ch == '%' || ch == '_' {
            p.push((true, ch));
        } else {
            p.push((false, ch));
        }
    }

    let n = t.len();
    let m = p.len();
    let mut prev = vec![false; m + 1];
    let mut curr = vec![false; m + 1];
    prev[0] = true;
    for j in 1..=m {
        if p[j - 1] == (true, '%') {
            prev[j] = prev[j - 1];
        }
    }
    for i in 1..=n {
        curr[0] = false;
        for j in 1..=m {
            let (wild, pch) = p[j - 1];
            curr[j] = if wild && pch == '%' {
                curr[j - 1] || prev[j]
            } else if wild && pch == '_' {
                prev[j - 1]
            } else {
                prev[j - 1] && t[i - 1] == pch
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[m]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::PgRowIdentity;

    fn sample_cols() -> Vec<PgColumnMeta> {
        vec![
            PgColumnMeta {
                name: "id".into(),
                type_name: "bigint".into(),
                type_oid: 20,
                nullable: false,
                has_default: true,
                is_primary_key: true,
                is_foreign_key: false,
                is_generated: false,
                is_identity: false,
                editable: false,
            },
            PgColumnMeta {
                name: "status".into(),
                type_name: "varchar".into(),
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
                name: "amount_krw".into(),
                type_name: "integer".into(),
                type_oid: 23,
                nullable: false,
                has_default: false,
                is_primary_key: false,
                is_foreign_key: false,
                is_generated: false,
                is_identity: false,
                editable: true,
            },
            PgColumnMeta {
                name: "memo".into(),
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
                name: "metadata".into(),
                type_name: "jsonb".into(),
                type_oid: 3802,
                nullable: true,
                has_default: false,
                is_primary_key: false,
                is_foreign_key: false,
                is_generated: false,
                is_identity: false,
                editable: true,
            },
        ]
    }

    fn row(cells: Vec<Option<&str>>) -> PgDataRow {
        PgDataRow {
            row_id: "r".into(),
            identity: PgRowIdentity::None,
            cells: cells.into_iter().map(|c| c.map(str::to_owned)).collect(),
        }
    }

    #[test]
    fn evaluates_complex_sql_where_expressions() {
        let cols = sample_cols();
        let r1 = row(vec![
            Some("101"),
            Some("paid"),
            Some("128000"),
            Some("문 앞 배송 요청"),
            Some(r#"{"channel":"ios","tier":"vip"}"#),
        ]);
        let r2 = row(vec![
            Some("102"),
            Some("shipping"),
            Some("64500"),
            None,
            Some(r#"{"channel":"web"}"#),
        ]);
        let r3 = row(vec![
            Some("103"),
            Some("refunded"),
            Some("53000"),
            Some("환불 완료"),
            None,
        ]);

        let q1 = CompiledMockWhere::parse(
            "WHERE (status = 'paid' OR status = 'shipping') AND amount_krw >= 100000",
            &cols,
        )
        .unwrap()
        .unwrap();
        assert!(q1.matches(&r1));
        assert!(!q1.matches(&r2));
        assert!(!q1.matches(&r3));

        let q2 = CompiledMockWhere::parse("status IN ('paid', 'refunded') AND memo ILIKE '%배송%'", &cols)
            .unwrap()
            .unwrap();
        assert!(q2.matches(&r1));
        assert!(!q2.matches(&r2));
        assert!(!q2.matches(&r3));

        let q3 = CompiledMockWhere::parse("memo IS NULL", &cols).unwrap().unwrap();
        assert!(!q3.matches(&r1));
        assert!(q3.matches(&r2));

        let q4 = CompiledMockWhere::parse("amount_krw BETWEEN 50000 AND 70000", &cols)
            .unwrap()
            .unwrap();
        assert!(!q4.matches(&r1));
        assert!(q4.matches(&r2));
        assert!(q4.matches(&r3));

        let q5 = CompiledMockWhere::parse("metadata->>'channel' = 'ios'", &cols)
            .unwrap()
            .unwrap();
        assert!(q5.matches(&r1));
        assert!(!q5.matches(&r2));
        assert!(!q5.matches(&r3));

        // Unknown column returns SQL error
        assert!(CompiledMockWhere::parse("nonexistent_col = 1", &cols).is_err());
    }
}
