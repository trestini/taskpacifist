use chrono::{DateTime, Utc};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::date::{TimeContext, parse_datetime};
use crate::model::{Computed, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogicOp {
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttributeOperator {
    Is,
    IsNot,
    Contains,
    DoesNotContain,
    StartsWith,
    EndsWith,
    Word,
    NotWord,
    Before,
    After,
    By,
    None,
    Any,
    Regex,
    NotRegex,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FilterExpression {
    Logic {
        op: LogicOp,
        terms: Vec<FilterExpression>,
    },
    Tag {
        name: String,
        #[serde(default)]
        negate: bool,
    },
    Attribute {
        name: String,
        operator: AttributeOperator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
        #[serde(default)]
        negate: bool,
    },
}

impl FilterExpression {
    fn and(terms: Vec<FilterExpression>) -> FilterExpression {
        if terms.len() == 1 {
            terms.into_iter().next().expect("one term")
        } else {
            FilterExpression::Logic {
                op: LogicOp::And,
                terms,
            }
        }
    }

    fn or(terms: Vec<FilterExpression>) -> FilterExpression {
        if terms.len() == 1 {
            terms.into_iter().next().expect("one term")
        } else {
            FilterExpression::Logic {
                op: LogicOp::Or,
                terms,
            }
        }
    }
}

fn negate(expr: FilterExpression) -> FilterExpression {
    match expr {
        FilterExpression::Logic {
            op: LogicOp::And,
            terms,
        } => FilterExpression::or(terms.into_iter().map(negate).collect()),
        FilterExpression::Logic {
            op: LogicOp::Or,
            terms,
        } => FilterExpression::and(terms.into_iter().map(negate).collect()),
        FilterExpression::Tag { name, negate } => FilterExpression::Tag {
            name,
            negate: !negate,
        },
        FilterExpression::Attribute {
            name,
            operator,
            value,
            negate,
        } => FilterExpression::Attribute {
            name,
            operator,
            value,
            negate: !negate,
        },
    }
}

fn tokenize(input: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '(' || c == ')' {
            tokens.push(c.to_string());
            i += 1;
            continue;
        }
        if c == '/' {
            // Regex literal: consume through the closing unescaped slash,
            // including any spaces inside the pattern.
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < chars.len() {
                let ch = chars[i];
                i += 1;
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '/' {
                    break;
                }
            }
            let token: String = chars[start..i].iter().collect();
            tokens.push(token);
            continue;
        }
        let mut token = String::new();
        while i < chars.len() {
            let ch = chars[i];
            if ch.is_whitespace() || ch == '(' || ch == ')' {
                break;
            }
            if ch == '"' || ch == '\'' {
                let quote = ch;
                i += 1;
                let mut escaped = false;
                while i < chars.len() {
                    let q = chars[i];
                    i += 1;
                    if escaped {
                        token.push(q);
                        escaped = false;
                    } else if q == '\\' {
                        escaped = true;
                    } else if q == quote {
                        break;
                    } else {
                        token.push(q);
                    }
                }
            } else {
                token.push(ch);
                i += 1;
            }
        }
        if !token.is_empty() {
            tokens.push(token);
        }
    }
    Ok(tokens)
}

fn modifier_operator(name: &str) -> Option<AttributeOperator> {
    match name.to_ascii_lowercase().as_str() {
        "is" => Some(AttributeOperator::Is),
        "isnt" | "not" => Some(AttributeOperator::IsNot),
        "has" | "contains" => Some(AttributeOperator::Contains),
        "doesnotcontain" | "hasnt" => Some(AttributeOperator::DoesNotContain),
        "startswith" | "left" => Some(AttributeOperator::StartsWith),
        "endswith" | "right" => Some(AttributeOperator::EndsWith),
        "word" => Some(AttributeOperator::Word),
        "noword" | "notword" => Some(AttributeOperator::NotWord),
        "before" | "below" | "under" => Some(AttributeOperator::Before),
        "after" | "above" | "over" => Some(AttributeOperator::After),
        "by" => Some(AttributeOperator::By),
        "none" => Some(AttributeOperator::None),
        "any" => Some(AttributeOperator::Any),
        "regex" => Some(AttributeOperator::Regex),
        "notregex" => Some(AttributeOperator::NotRegex),
        _ => None,
    }
}

struct Parser {
    tokens: Vec<String>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(|s| s.as_str())
    }

    fn next(&mut self) -> Option<String> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn parse_expr(&mut self) -> Result<FilterExpression, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<FilterExpression, String> {
        let mut terms = vec![self.parse_and()?];
        while self
            .peek()
            .map(|t| t.eq_ignore_ascii_case("or"))
            .unwrap_or(false)
        {
            self.next();
            terms.push(self.parse_and()?);
        }
        Ok(FilterExpression::or(terms))
    }

    fn parse_and(&mut self) -> Result<FilterExpression, String> {
        let mut terms = vec![self.parse_unary()?];
        loop {
            match self.peek() {
                None => break,
                Some(t) if t == ")" => break,
                Some(t) if t.eq_ignore_ascii_case("or") => break,
                Some(t) if t.eq_ignore_ascii_case("and") => {
                    self.next();
                    terms.push(self.parse_unary()?);
                }
                Some(_) => {
                    // Implicit AND between adjacent terms.
                    terms.push(self.parse_unary()?);
                }
            }
        }
        Ok(FilterExpression::and(terms))
    }

    fn parse_unary(&mut self) -> Result<FilterExpression, String> {
        match self.peek() {
            Some(t) if t.eq_ignore_ascii_case("not") || t == "!" => {
                self.next();
                let inner = self.parse_unary()?;
                Ok(negate(inner))
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<FilterExpression, String> {
        match self.next() {
            None => Err("unexpected end of filter".into()),
            Some(t) if t == "(" => {
                let inner = self.parse_expr()?;
                match self.next() {
                    Some(t) if t == ")" => Ok(inner),
                    _ => Err("unclosed '(' in filter".into()),
                }
            }
            Some(t) if t == ")" => Err("unexpected ')' in filter".into()),
            Some(t) if t.eq_ignore_ascii_case("and") || t.eq_ignore_ascii_case("or") => {
                Err(format!("unexpected operator '{t}' in filter"))
            }
            Some(token) => Ok(parse_term(&token)),
        }
    }
}

fn parse_term(token: &str) -> FilterExpression {
    if let Some(rest) = token.strip_prefix('+') {
        if !rest.is_empty() {
            return FilterExpression::Tag {
                name: rest.to_string(),
                negate: false,
            };
        }
    }
    if let Some(rest) = token.strip_prefix('-') {
        if !rest.is_empty() {
            return FilterExpression::Tag {
                name: rest.to_string(),
                negate: true,
            };
        }
    }
    if token.len() >= 2 && token.starts_with('/') && token.ends_with('/') {
        let pattern = token[1..token.len() - 1].to_string();
        return FilterExpression::Attribute {
            name: "description".into(),
            operator: AttributeOperator::Regex,
            value: Some(Value::String(pattern)),
            negate: false,
        };
    }
    if let Some((left, value)) = token.split_once(':') {
        let (name, operator) = if let Some((name, modifier)) = left.rsplit_once('.') {
            match modifier_operator(modifier) {
                Some(op) => (name.to_string(), op),
                None => (left.to_string(), AttributeOperator::Is),
            }
        } else {
            (left.to_string(), AttributeOperator::Is)
        };
        let value = match operator {
            AttributeOperator::None | AttributeOperator::Any => None,
            _ => Some(Value::String(value.to_string())),
        };
        return FilterExpression::Attribute {
            name,
            operator,
            value,
            negate: false,
        };
    }
    // Bare word means description contains.
    FilterExpression::Attribute {
        name: "description".into(),
        operator: AttributeOperator::Contains,
        value: Some(Value::String(token.to_string())),
        negate: false,
    }
}

pub fn parse_filter(input: &str) -> Result<FilterExpression, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(FilterExpression::Logic {
            op: LogicOp::And,
            terms: Vec::new(),
        });
    }
    let tokens = tokenize(trimmed)?;
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_expr()?;
    if let Some(extra) = parser.peek() {
        return Err(format!("unexpected token '{extra}' in filter"));
    }
    Ok(expr)
}

fn value_as_string(value: &Option<Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

fn compare_string(
    attr: &str,
    value: &str,
    operator: AttributeOperator,
    case_sensitive: bool,
) -> bool {
    // Taskwarrior's search.case.sensitive only affects pattern matching
    // (contains/word/regex/etc.); equality remains exact.
    let a = attr;
    let v = value;
    let lower_a = || a.to_lowercase();
    let lower_v = || v.to_lowercase();
    match operator {
        AttributeOperator::Is => a == v,
        AttributeOperator::IsNot => a != v,
        AttributeOperator::Contains => {
            if case_sensitive {
                a.contains(v)
            } else {
                lower_a().contains(&lower_v())
            }
        }
        AttributeOperator::DoesNotContain => {
            if case_sensitive {
                !a.contains(v)
            } else {
                !lower_a().contains(&lower_v())
            }
        }
        AttributeOperator::StartsWith => {
            if case_sensitive {
                a.starts_with(v)
            } else {
                lower_a().starts_with(&lower_v())
            }
        }
        AttributeOperator::EndsWith => {
            if case_sensitive {
                a.ends_with(v)
            } else {
                lower_a().ends_with(&lower_v())
            }
        }
        AttributeOperator::Word => {
            if case_sensitive {
                a.split(|c: char| !c.is_alphanumeric()).any(|w| w == v)
            } else {
                let needle = lower_v();
                lower_a()
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == needle)
            }
        }
        AttributeOperator::NotWord => {
            if case_sensitive {
                !a.split(|c: char| !c.is_alphanumeric()).any(|w| w == v)
            } else {
                let needle = lower_v();
                !lower_a()
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == needle)
            }
        }
        AttributeOperator::Regex => RegexBuilder::new(value)
            .case_insensitive(!case_sensitive)
            .build()
            .map(|r| r.is_match(attr))
            .unwrap_or(false),
        AttributeOperator::NotRegex => RegexBuilder::new(value)
            .case_insensitive(!case_sensitive)
            .build()
            .map(|r| !r.is_match(attr))
            .unwrap_or(false),
        AttributeOperator::None => a.is_empty(),
        AttributeOperator::Any => !a.is_empty(),
        _ => false,
    }
}

fn compare_number(attr: f64, value: &str, operator: AttributeOperator) -> bool {
    let Ok(v) = value.parse::<f64>() else {
        return false;
    };
    match operator {
        AttributeOperator::Is => (attr - v).abs() < f64::EPSILON,
        AttributeOperator::IsNot => (attr - v).abs() >= f64::EPSILON,
        AttributeOperator::Before => attr < v,
        AttributeOperator::After => attr > v,
        AttributeOperator::By => attr <= v,
        AttributeOperator::None | AttributeOperator::Any => false,
        _ => false,
    }
}

fn parse_optional_dt(value: &Option<Value>, ctx: &TimeContext) -> Option<DateTime<Utc>> {
    let s = value_as_string(value);
    parse_datetime(&s, ctx).ok()
}

fn eval_attribute(
    name: &str,
    operator: AttributeOperator,
    value: &Option<Value>,
    task: &Task,
    computed: &Computed,
    ctx: &TimeContext,
    case_sensitive: bool,
) -> bool {
    let lower = name.to_ascii_lowercase();
    let val = value_as_string(value);

    match operator {
        AttributeOperator::None => {
            return task
                .get_attribute(name)
                .map(|s| s.is_empty())
                .unwrap_or(true);
        }
        AttributeOperator::Any => {
            return task
                .get_attribute(name)
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        }
        _ => {}
    }

    if lower == "urgency" {
        return compare_number(computed.urgency, &val, operator);
    }
    if lower == "id" {
        if let Ok(id) = task.id.to_string().parse::<f64>() {
            return compare_number(id, &val, operator);
        }
    }

    if lower == "status" {
        let status = task.status.as_str().to_ascii_lowercase();
        let value = val.to_ascii_lowercase();
        return compare_string(&status, &value, operator, true);
    }

    if lower == "uuid" {
        let uuid = task.uuid.to_string();
        let needle = val.to_ascii_lowercase();
        return match operator {
            AttributeOperator::Is => uuid.starts_with(&needle),
            AttributeOperator::IsNot => !uuid.starts_with(&needle),
            _ => compare_string(&uuid, &val, operator, case_sensitive),
        };
    }

    if Task::is_date_attribute(&lower) {
        let attr_dt = task
            .get_attribute(&lower)
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|d| d.with_timezone(&Utc));
        let Some(attr_dt) = attr_dt else {
            return false;
        };
        let Some(filter_dt) = parse_optional_dt(value, ctx) else {
            return false;
        };
        return match operator {
            AttributeOperator::Before => attr_dt < filter_dt,
            AttributeOperator::After => attr_dt > filter_dt,
            AttributeOperator::By => attr_dt <= filter_dt,
            AttributeOperator::Is => attr_dt == filter_dt,
            AttributeOperator::IsNot => attr_dt != filter_dt,
            _ => false,
        };
    }

    if let Some(serde_json::Value::Number(n)) =
        task.udas.get(&lower).or_else(|| task.udas.get(name))
    {
        if let Some(n) = n.as_f64() {
            return compare_number(n, &val, operator);
        }
    }

    let attr = task.get_attribute(&lower).unwrap_or_default();
    if lower == "description" {
        let positive = matches!(
            operator,
            AttributeOperator::Contains
                | AttributeOperator::StartsWith
                | AttributeOperator::EndsWith
                | AttributeOperator::Word
                | AttributeOperator::Regex
        );
        let negative = matches!(
            operator,
            AttributeOperator::DoesNotContain
                | AttributeOperator::NotWord
                | AttributeOperator::NotRegex
        );
        if positive || negative {
            let base = match operator {
                AttributeOperator::DoesNotContain => AttributeOperator::Contains,
                AttributeOperator::NotWord => AttributeOperator::Word,
                AttributeOperator::NotRegex => AttributeOperator::Regex,
                other => other,
            };
            let matches_any = compare_string(&attr, &val, base, case_sensitive)
                || task
                    .annotations
                    .iter()
                    .any(|a| compare_string(&a.description, &val, base, case_sensitive));
            return if negative { !matches_any } else { matches_any };
        }
    }
    compare_string(&attr, &val, operator, case_sensitive)
}

pub fn eval_filter(
    expr: &FilterExpression,
    task: &Task,
    computed: &Computed,
    ctx: &TimeContext,
) -> bool {
    eval_filter_with_case(expr, task, computed, ctx, true)
}

pub fn eval_filter_with_case(
    expr: &FilterExpression,
    task: &Task,
    computed: &Computed,
    ctx: &TimeContext,
    case_sensitive: bool,
) -> bool {
    match expr {
        FilterExpression::Logic { op, terms } => match op {
            LogicOp::And => terms
                .iter()
                .all(|t| eval_filter_with_case(t, task, computed, ctx, case_sensitive)),
            LogicOp::Or => terms
                .iter()
                .any(|t| eval_filter_with_case(t, task, computed, ctx, case_sensitive)),
        },
        FilterExpression::Tag { name, negate } => {
            let matched = task.tags.iter().any(|t| t == name)
                || computed.virtual_tags.iter().any(|t| t == name);
            matched != *negate
        }
        FilterExpression::Attribute {
            name,
            operator,
            value,
            negate,
        } => {
            let matched =
                eval_attribute(name, *operator, value, task, computed, ctx, case_sensitive);
            matched != *negate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_boolean_expression() {
        let expr = parse_filter("+work (project:Home or +next) -BLOCKED").unwrap();
        match expr {
            FilterExpression::Logic {
                op: LogicOp::And,
                terms,
            } => {
                assert_eq!(terms.len(), 3);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_modifiers() {
        let expr = parse_filter("due.before:tomorrow project.not:Work").unwrap();
        match expr {
            FilterExpression::Logic { terms, .. } => match &terms[0] {
                FilterExpression::Attribute {
                    name,
                    operator,
                    value,
                    ..
                } => {
                    assert_eq!(name, "due");
                    assert_eq!(*operator, AttributeOperator::Before);
                    assert_eq!(value_as_string(value), "tomorrow");
                }
                other => panic!("unexpected {other:?}"),
            },
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn negates_expression() {
        let expr = parse_filter("not (project:Work or +urgent)").unwrap();
        match expr {
            FilterExpression::Logic {
                op: LogicOp::And,
                terms,
            } => {
                assert_eq!(terms.len(), 2);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
