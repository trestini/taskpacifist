use chrono::{DateTime, Duration, Local, Utc};
use taskpacifist_core::date::{TimeContext, parse_datetime, parse_timezone};

#[derive(Debug, Clone)]
enum Value {
    Int(i64),
    Float(f64),
    Date(DateTime<Utc>),
    Duration(i64),
    Bool(bool),
    Str(String, bool),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(i64, Option<f64>),
    Duration(i64),
    Date(DateTime<Utc>),
    Str(String, bool),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Equal,
    NotEqual,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    LParen,
    RParen,
    And,
    Or,
    Not,
}

fn local_context() -> TimeContext {
    let tz_name = std::env::var("TZ")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| iana_time_zone::get_timezone().ok())
        .unwrap_or_else(|| "UTC".to_string());
    let tz = parse_timezone(tz_name.trim_start_matches(':')).unwrap_or(chrono_tz::UTC);
    TimeContext::new(Utc::now(), tz)
}

fn duration_multiplier(unit: &str) -> Option<i64> {
    match unit.to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        "min" | "mins" | "minute" | "minutes" => Some(60),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600),
        "d" | "day" | "days" => Some(86_400),
        "w" | "wk" | "wks" | "week" | "weeks" => Some(7 * 86_400),
        "m" | "mo" | "mon" | "month" | "months" => Some(30 * 86_400),
        "q" | "quarter" | "quarters" => Some(91 * 86_400),
        "y" | "yr" | "yrs" | "year" | "years" => Some(365 * 86_400),
        _ => None,
    }
}

fn parse_iso_duration(raw: &str) -> Option<i64> {
    let rest = raw.strip_prefix('P')?;
    let mut total = 0i64;
    let mut number = String::new();
    let mut time = false;
    for ch in rest.chars() {
        if ch == 'T' {
            time = true;
            continue;
        }
        if ch.is_ascii_digit() {
            number.push(ch);
            continue;
        }
        let value: i64 = number.parse().ok()?;
        number.clear();
        let seconds = match ch {
            'D' => value.checked_mul(86_400)?,
            'W' => value.checked_mul(7 * 86_400)?,
            'H' if time => value.checked_mul(3600)?,
            'M' if time => value.checked_mul(60)?,
            'S' if time => value,
            _ => return None,
        };
        total = total.checked_add(seconds)?;
    }
    if number.is_empty() { Some(total) } else { None }
}

fn tokenize(input: &str, ctx: &TimeContext) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' {
            let quote = ch;
            i += 1;
            let mut value = String::new();
            while i < bytes.len() && (bytes[i] as char) != quote {
                value.push(bytes[i] as char);
                i += 1;
            }
            if i >= bytes.len() {
                return Err("The expression could not be evaluated.".into());
            }
            i += 1;
            tokens.push(Token::Str(value, true));
            continue;
        }
        let two = if i + 1 < bytes.len() {
            &input[i..i + 2]
        } else {
            ""
        };
        let op = match two {
            "==" => Some(Token::Equal),
            "!=" => Some(Token::NotEqual),
            "<=" => Some(Token::LessEqual),
            ">=" => Some(Token::GreaterEqual),
            _ => None,
        };
        if let Some(op) = op {
            tokens.push(op);
            i += 2;
            continue;
        }
        let single = match ch {
            '+' => Some(Token::Plus),
            '-' => Some(Token::Minus),
            '*' => Some(Token::Star),
            '/' => Some(Token::Slash),
            '%' => Some(Token::Percent),
            '^' => Some(Token::Caret),
            '<' => Some(Token::Less),
            '>' => Some(Token::Greater),
            '(' => Some(Token::LParen),
            ')' => Some(Token::RParen),
            _ => None,
        };
        if let Some(op) = single {
            tokens.push(op);
            i += 1;
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            let is_date = input[start..].len() >= 10
                && input[start..start + 4].chars().all(|c| c.is_ascii_digit())
                && bytes.get(start + 4) == Some(&b'-')
                && bytes.get(start + 7) == Some(&b'-');
            if is_date {
                let mut end = start + 10;
                if bytes.get(end) == Some(&b'T') || bytes.get(end) == Some(&b' ') {
                    let mut j = end + 1;
                    while j < bytes.len()
                        && (bytes[j].is_ascii_digit() || bytes[j] == b':' || bytes[j] == b'-')
                    {
                        j += 1;
                    }
                    end = j;
                }
                let raw = &input[start..end];
                let parsed = parse_datetime(raw, ctx)
                    .or_else(|_| parse_datetime(&format!("{raw} 00:00:00"), ctx))?;
                tokens.push(Token::Date(parsed));
                i = end;
                continue;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let mut is_float = false;
            if i < bytes.len()
                && bytes[i] == b'.'
                && bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit())
            {
                is_float = true;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let number_raw = &input[start..i];
            if i < bytes.len() && (bytes[i] as char).is_ascii_alphabetic() {
                let unit_start = i;
                while i < bytes.len() && (bytes[i] as char).is_ascii_alphabetic() {
                    i += 1;
                }
                let unit = &input[unit_start..i];
                let value: i64 = number_raw
                    .parse()
                    .map_err(|_| "The value is not an expression.".to_string())?;
                let multiplier = duration_multiplier(unit)
                    .ok_or_else(|| "The value is not an expression.".to_string())?;
                tokens.push(Token::Duration(value * multiplier));
            } else if is_float {
                let value: f64 = number_raw
                    .parse()
                    .map_err(|_| "The value is not an expression.".to_string())?;
                tokens.push(Token::Number(0, Some(value)));
            } else {
                let value: i64 = number_raw
                    .parse()
                    .map_err(|_| "The value is not an expression.".to_string())?;
                tokens.push(Token::Number(value, None));
            }
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'_')
            {
                i += 1;
            }
            let word = &input[start..i];
            let lower = word.to_ascii_lowercase();
            match lower.as_str() {
                "and" => tokens.push(Token::And),
                "or" => tokens.push(Token::Or),
                "not" => tokens.push(Token::Not),
                "true" => tokens.push(Token::Ident("true".into())),
                "false" => tokens.push(Token::Ident("false".into())),
                _ => {
                    if let Some(seconds) = parse_iso_duration(word) {
                        tokens.push(Token::Duration(seconds));
                    } else if let Ok(dt) = parse_datetime(word, ctx) {
                        tokens.push(Token::Date(dt));
                    } else {
                        tokens.push(Token::Ident(word.to_string()));
                    }
                }
            }
            continue;
        }
        return Err("The expression could not be evaluated.".into());
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        self.pos += 1;
        token
    }

    fn parse_or(&mut self) -> Result<Value, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.next();
            let right = self.parse_and()?;
            left = Value::Bool(as_bool(&left)? || as_bool(&right)?);
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Value, String> {
        let mut left = self.parse_not()?;
        while matches!(self.peek(), Some(Token::And)) {
            self.next();
            let right = self.parse_not()?;
            left = Value::Bool(as_bool(&left)? && as_bool(&right)?);
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Value, String> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.next();
            let value = self.parse_not()?;
            return Ok(Value::Bool(!as_bool(&value)?));
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<Value, String> {
        let left = self.parse_additive()?;
        let op = match self.peek() {
            Some(Token::Equal) => Some("=="),
            Some(Token::NotEqual) => Some("!="),
            Some(Token::Less) => Some("<"),
            Some(Token::Greater) => Some(">"),
            Some(Token::LessEqual) => Some("<="),
            Some(Token::GreaterEqual) => Some(">="),
            _ => None,
        };
        if let Some(op) = op {
            self.next();
            let right = self.parse_additive()?;
            let result = match op {
                "==" => values_equal(&left, &right),
                "!=" => !values_equal(&left, &right),
                _ => {
                    let ord = compare_values(&left, &right)?;
                    match op {
                        "<" => ord.is_lt(),
                        ">" => ord.is_gt(),
                        "<=" => ord.is_le(),
                        ">=" => ord.is_ge(),
                        _ => false,
                    }
                }
            };
            return Ok(Value::Bool(result));
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Value, String> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => "+",
                Some(Token::Minus) => "-",
                _ => break,
            };
            self.next();
            let right = self.parse_multiplicative()?;
            left = match op {
                "+" => add_values(left, right)?,
                "-" => subtract_values(left, right)?,
                _ => unreachable!(),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Value, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => "*",
                Some(Token::Slash) => "/",
                Some(Token::Percent) => "%",
                _ => break,
            };
            self.next();
            let right = self.parse_unary()?;
            left = match op {
                "*" => multiply_values(left, right)?,
                "/" => divide_values(left, right)?,
                "%" => modulo_values(left, right)?,
                _ => unreachable!(),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Value, String> {
        if matches!(self.peek(), Some(Token::Minus)) {
            self.next();
            let value = self.parse_unary()?;
            return match value {
                Value::Int(n) => Ok(Value::Int(-n)),
                Value::Float(n) => Ok(Value::Float(-n)),
                Value::Duration(n) => Ok(Value::Duration(-n)),
                _ => Err("The expression could not be evaluated.".into()),
            };
        }
        if matches!(self.peek(), Some(Token::Plus)) {
            self.next();
            return self.parse_unary();
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> Result<Value, String> {
        let base = self.parse_primary()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.next();
            let exponent = self.parse_unary()?;
            return match (base, exponent) {
                (Value::Int(a), Value::Int(b)) if b >= 0 => a
                    .checked_pow(b as u32)
                    .map(Value::Int)
                    .ok_or_else(|| "The expression could not be evaluated.".into()),
                (Value::Int(a), Value::Int(b)) => Ok(Value::Float((a as f64).powf(b as f64))),
                (Value::Int(a), Value::Float(b)) => Ok(Value::Float((a as f64).powf(b))),
                (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a.powi(b as i32))),
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.powf(b))),
                _ => Err("The expression could not be evaluated.".into()),
            };
        }
        Ok(base)
    }

    fn parse_primary(&mut self) -> Result<Value, String> {
        match self.next() {
            Some(Token::Number(n, None)) => Ok(Value::Int(n)),
            Some(Token::Number(_, Some(f))) => Ok(Value::Float(f)),
            Some(Token::Duration(d)) => Ok(Value::Duration(d)),
            Some(Token::Date(d)) => Ok(Value::Date(d)),
            Some(Token::Str(s, quoted)) => Ok(Value::Str(s, quoted)),
            Some(Token::Ident(name)) => match name.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                _ => Ok(Value::Str(name, false)),
            },
            Some(Token::LParen) => {
                let value = self.parse_or()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err("The expression could not be evaluated.".into());
                }
                Ok(value)
            }
            _ => Err("The expression could not be evaluated.".into()),
        }
    }
}

fn as_bool(value: &Value) -> Result<bool, String> {
    match value {
        Value::Bool(b) => Ok(*b),
        Value::Int(n) => Ok(*n != 0),
        Value::Float(n) => Ok(*n != 0.0),
        _ => Err("The expression could not be evaluated.".into()),
    }
}

fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Int(n) => Some(*n as f64),
        Value::Float(n) => Some(*n),
        Value::Duration(n) => Some(*n as f64),
        _ => None,
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => a == b,
        (Value::Int(a), Value::Float(b)) => (*a as f64) == *b,
        (Value::Float(a), Value::Int(b)) => *a == (*b as f64),
        (Value::Float(a), Value::Float(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Date(a), Value::Date(b)) => a == b,
        (Value::Duration(a), Value::Duration(b)) => a == b,
        (Value::Str(a, _), Value::Str(b, _)) => a == b,
        _ => false,
    }
}

fn compare_values(left: &Value, right: &Value) -> Result<std::cmp::Ordering, String> {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => Ok(a.cmp(b)),
        (Value::Date(a), Value::Date(b)) => Ok(a.cmp(b)),
        (Value::Duration(a), Value::Duration(b)) => Ok(a.cmp(b)),
        (Value::Int(a), Value::Float(b)) => (*a as f64)
            .partial_cmp(b)
            .ok_or_else(|| "The expression could not be evaluated.".into()),
        (Value::Float(a), Value::Int(b)) => a
            .partial_cmp(&(*b as f64))
            .ok_or_else(|| "The expression could not be evaluated.".into()),
        (Value::Float(a), Value::Float(b)) => a
            .partial_cmp(b)
            .ok_or_else(|| "The expression could not be evaluated.".into()),
        (Value::Str(a, _), Value::Str(b, _)) => Ok(a.cmp(b)),
        _ => {
            if let (Some(a), Some(b)) = (numeric(left), numeric(right)) {
                a.partial_cmp(&b)
                    .ok_or_else(|| "The expression could not be evaluated.".into())
            } else {
                Err("The expression could not be evaluated.".into())
            }
        }
    }
}

fn add_values(left: Value, right: Value) -> Result<Value, String> {
    Ok(match (left, right) {
        (Value::Int(a), Value::Int(b)) => Value::Int(a + b),
        (Value::Int(a), Value::Float(b)) => Value::Float(a as f64 + b),
        (Value::Float(a), Value::Int(b)) => Value::Float(a + b as f64),
        (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
        (Value::Date(dt), Value::Duration(secs)) | (Value::Duration(secs), Value::Date(dt)) => {
            Value::Date(dt + Duration::seconds(secs))
        }
        (Value::Duration(a), Value::Duration(b)) => Value::Duration(a + b),
        (Value::Str(a, _), Value::Str(b, _)) => Value::Str(format!("{a}{b}"), false),
        _ => return Err("The expression could not be evaluated.".into()),
    })
}

fn subtract_values(left: Value, right: Value) -> Result<Value, String> {
    Ok(match (left, right) {
        (Value::Int(a), Value::Int(b)) => Value::Int(a - b),
        (Value::Int(a), Value::Float(b)) => Value::Float(a as f64 - b),
        (Value::Float(a), Value::Int(b)) => Value::Float(a - b as f64),
        (Value::Float(a), Value::Float(b)) => Value::Float(a - b),
        (Value::Date(dt), Value::Duration(secs)) => Value::Date(dt - Duration::seconds(secs)),
        (Value::Date(a), Value::Date(b)) => Value::Duration((a - b).num_seconds()),
        (Value::Duration(a), Value::Duration(b)) => Value::Duration(a - b),
        _ => return Err("The expression could not be evaluated.".into()),
    })
}

fn multiply_values(left: Value, right: Value) -> Result<Value, String> {
    Ok(match (left, right) {
        (Value::Int(a), Value::Int(b)) => Value::Int(a * b),
        (Value::Int(a), Value::Float(b)) => Value::Float(a as f64 * b),
        (Value::Float(a), Value::Int(b)) => Value::Float(a * b as f64),
        (Value::Float(a), Value::Float(b)) => Value::Float(a * b),
        (Value::Duration(d), Value::Int(n)) | (Value::Int(n), Value::Duration(d)) => {
            Value::Duration(d * n)
        }
        (Value::Duration(d), Value::Float(n)) => Value::Duration((d as f64 * n) as i64),
        (Value::Float(n), Value::Duration(d)) => Value::Duration((n * d as f64) as i64),
        _ => return Err("The expression could not be evaluated.".into()),
    })
}

fn divide_values(left: Value, right: Value) -> Result<Value, String> {
    let zero = match &right {
        Value::Int(n) => *n == 0,
        Value::Float(n) => *n == 0.0,
        _ => false,
    };
    if zero {
        return Err("Cannot divide by zero".into());
    }
    Ok(match (left, right) {
        (Value::Int(a), Value::Int(b)) => Value::Int(a / b),
        (Value::Int(a), Value::Float(b)) => Value::Float(a as f64 / b),
        (Value::Float(a), Value::Int(b)) => Value::Float(a / b as f64),
        (Value::Float(a), Value::Float(b)) => Value::Float(a / b),
        (Value::Duration(d), Value::Int(n)) => Value::Duration(d / n),
        (Value::Duration(d), Value::Float(n)) => Value::Duration((d as f64 / n) as i64),
        _ => return Err("The expression could not be evaluated.".into()),
    })
}

fn modulo_values(left: Value, right: Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Int(_), Value::Int(0)) => Err("Cannot divide by zero".into()),
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a % b)),
        (Value::Duration(a), Value::Duration(b)) if b != 0 => Ok(Value::Duration(a % b)),
        _ => Err("The expression could not be evaluated.".into()),
    }
}

fn format_duration(seconds: i64) -> String {
    let sign = if seconds < 0 { "-" } else { "" };
    let a = seconds.abs();
    let days = a / 86_400;
    let hours = (a % 86_400) / 3600;
    let minutes = (a % 3600) / 60;
    let secs = a % 60;
    let mut out = format!("{sign}P");
    if days > 0 {
        out.push_str(&format!("{days}D"));
    }
    if hours > 0 || minutes > 0 || secs > 0 {
        out.push('T');
        if hours > 0 {
            out.push_str(&format!("{hours}H"));
        }
        if minutes > 0 {
            out.push_str(&format!("{minutes}M"));
        }
        if secs > 0 {
            out.push_str(&format!("{secs}S"));
        }
    } else if days == 0 {
        out.push_str("T0S");
    }
    out
}

fn format_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        let text = format!("{value:.10}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn format_value(value: Value) -> String {
    match value {
        Value::Int(n) => n.to_string(),
        Value::Float(n) => format_float(n),
        Value::Bool(b) => b.to_string(),
        Value::Duration(seconds) => format_duration(seconds),
        Value::Date(dt) => dt
            .with_timezone(&Local)
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        Value::Str(s, true) => format!("\"{s}\""),
        Value::Str(s, false) => s,
    }
}

pub fn evaluate(expression: &str) -> Result<String, String> {
    let ctx = local_context();
    let tokens = tokenize(expression, &ctx)?;
    if tokens.is_empty() {
        return Err("The value is not an expression.".into());
    }
    let mut parser = Parser { tokens, pos: 0 };
    let value = parser.parse_or()?;
    if parser.pos != parser.tokens.len() {
        return Err("The expression could not be evaluated.".into());
    }
    Ok(format_value(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_arithmetic_and_logic() {
        assert_eq!(evaluate("1+2*3").unwrap(), "7");
        assert_eq!(evaluate("10/4").unwrap(), "2");
        assert_eq!(evaluate("2^3").unwrap(), "8");
        assert_eq!(evaluate("(1+2)*3").unwrap(), "9");
        assert_eq!(evaluate("5 % 2").unwrap(), "1");
        assert_eq!(evaluate("2 == 2").unwrap(), "true");
        assert_eq!(evaluate("2 < 3").unwrap(), "true");
        assert_eq!(evaluate("true and false").unwrap(), "false");
        assert_eq!(evaluate("\"abc\"").unwrap(), "\"abc\"");
        assert_eq!(evaluate("foo").unwrap(), "foo");
        assert_eq!(evaluate("2d").unwrap(), "P2D");
        assert_eq!(evaluate("10 / 0").unwrap_err(), "Cannot divide by zero");
    }
}
