use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Add,
    List,
    Ls,
    Long,
    Minimal,
    Next,
    Ready,
    Waiting,
    Active,
    AllTasks,
    Blocked,
    Blocking,
    Unblocked,
    Completed,
    Overdue,
    Oldest,
    Newest,
    Recurring,
    Modify,
    Done,
    Delete,
    Start,
    Stop,
    Annotate,
    Denotate,
    Duplicate,
    Purge,
    Undo,
    Stats,
    Summary,
    HistoryDaily,
    HistoryWeekly,
    HistoryMonthly,
    HistoryAnnual,
    GHistoryDaily,
    GHistoryWeekly,
    GHistoryMonthly,
    GHistoryAnnual,
    Calendar,
    Timesheet,
    BurndownDaily,
    BurndownWeekly,
    BurndownMonthly,
    BurndownAnnual,
    Edit,
    Sync,
    Export,
    Count,
    Projects,
    Tags,
    Config,
    Context,
    Import,
    Calc,
    Exec,
    Append,
    Prepend,
    Log,
    Ids,
    Uuids,
    Reports,
    Columns,
    Show,
    Udas,
    Diagnostics,
    Version,
    Info,
    Help,
    Aliases,
    Attributes,
    Colors,
    Commands,
    Custom,
    CustomReport,
    Get,
    Unique,
    Urgency,
    Logo,
    News,
}

impl Command {
    pub fn from_token(token: &str) -> Option<Self> {
        match token.to_ascii_lowercase().as_str() {
            "add" => Some(Command::Add),
            "list" => Some(Command::List),
            "ls" => Some(Command::Ls),
            "long" => Some(Command::Long),
            "minimal" => Some(Command::Minimal),
            "next" => Some(Command::Next),
            "ready" => Some(Command::Ready),
            "waiting" => Some(Command::Waiting),
            "active" => Some(Command::Active),
            "all" => Some(Command::AllTasks),
            "blocked" => Some(Command::Blocked),
            "blocking" => Some(Command::Blocking),
            "unblocked" => Some(Command::Unblocked),
            "completed" => Some(Command::Completed),
            "overdue" => Some(Command::Overdue),
            "oldest" => Some(Command::Oldest),
            "newest" => Some(Command::Newest),
            "recurring" => Some(Command::Recurring),
            "modify" | "update" => Some(Command::Modify),
            "done" | "complete" | "finish" => Some(Command::Done),
            "delete" | "rm" => Some(Command::Delete),
            "start" => Some(Command::Start),
            "stop" => Some(Command::Stop),
            "annotate" => Some(Command::Annotate),
            "denotate" => Some(Command::Denotate),
            "duplicate" | "dup" => Some(Command::Duplicate),
            "purge" => Some(Command::Purge),
            "undo" => Some(Command::Undo),
            "stats" => Some(Command::Stats),
            "summary" => Some(Command::Summary),
            "history" | "history.monthly" => Some(Command::HistoryMonthly),
            "history.daily" => Some(Command::HistoryDaily),
            "history.weekly" => Some(Command::HistoryWeekly),
            "history.annual" => Some(Command::HistoryAnnual),
            "ghistory" | "ghistory.monthly" => Some(Command::GHistoryMonthly),
            "ghistory.daily" => Some(Command::GHistoryDaily),
            "ghistory.weekly" => Some(Command::GHistoryWeekly),
            "ghistory.annual" => Some(Command::GHistoryAnnual),
            "calendar" | "cal" => Some(Command::Calendar),
            "timesheet" | "ts" => Some(Command::Timesheet),
            "burndown" | "burndown.weekly" => Some(Command::BurndownWeekly),
            "burndown.daily" => Some(Command::BurndownDaily),
            "burndown.monthly" => Some(Command::BurndownMonthly),
            "burndown.annual" => Some(Command::BurndownAnnual),
            "edit" => Some(Command::Edit),
            "sync" => Some(Command::Sync),
            "export" => Some(Command::Export),
            "count" => Some(Command::Count),
            "projects" => Some(Command::Projects),
            "tags" => Some(Command::Tags),
            "config" => Some(Command::Config),
            "context" => Some(Command::Context),
            "import" => Some(Command::Import),
            "calc" => Some(Command::Calc),
            "exec" | "execute" => Some(Command::Exec),
            "append" => Some(Command::Append),
            "prepend" => Some(Command::Prepend),
            "log" => Some(Command::Log),
            "ids" => Some(Command::Ids),
            "uuids" => Some(Command::Uuids),
            "reports" => Some(Command::Reports),
            "columns" => Some(Command::Columns),
            "show" => Some(Command::Show),
            "udas" | "_udas" => Some(Command::Udas),
            "diagnostics" => Some(Command::Diagnostics),
            "aliases" | "_aliases" => Some(Command::Aliases),
            "attributes" | "_zshattributes" => Some(Command::Attributes),
            "color" | "colors" => Some(Command::Colors),
            "commands" => Some(Command::Commands),
            "custom" => Some(Command::Custom),
            "get" | "_get" => Some(Command::Get),
            "unique" | "_unique" => Some(Command::Unique),
            "urgency" | "_urgency" => Some(Command::Urgency),
            "logo" => Some(Command::Logo),
            "news" => Some(Command::News),
            "version" | "--version" => Some(Command::Version),
            "info" => Some(Command::Info),
            "help" | "--help" | "-h" => Some(Command::Help),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedArgs {
    pub command: Command,
    pub filter_tokens: Vec<String>,
    pub command_args: Vec<String>,
    pub rc_overrides: Vec<(String, String)>,
}

pub fn extract_rc_overrides(args: Vec<String>) -> (Vec<String>, Vec<(String, String)>) {
    let mut rest = Vec::new();
    let mut overrides = Vec::new();
    for arg in args {
        if let Some(remainder) = arg.strip_prefix("rc.") {
            if let Some((key, value)) = remainder
                .split_once('=')
                .or_else(|| remainder.split_once(':'))
            {
                if !key.trim().is_empty() {
                    overrides.push((key.trim().to_string(), value.to_string()));
                    continue;
                }
            }
        }
        rest.push(arg);
    }
    (rest, overrides)
}

fn lex_alias_value(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for &ch in &chars {
        if escaped {
            current.push(ch);
            has_token = true;
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            has_token = true;
            continue;
        }
        if ch.is_whitespace() {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
        } else {
            current.push(ch);
            has_token = true;
        }
    }
    if escaped {
        current.push('\\');
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn alias_map(config: Option<&BTreeMap<String, String>>) -> BTreeMap<String, String> {
    let mut aliases = BTreeMap::new();
    if let Some(config) = config {
        for (key, value) in config {
            if let Some(name) = key.strip_prefix("alias.") {
                if !name.is_empty() {
                    aliases.insert(name.to_string(), value.clone());
                }
            }
        }
    }
    aliases
}

fn custom_report_names(config: Option<&BTreeMap<String, String>>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(config) = config {
        for key in config.keys() {
            if let Some(rest) = key.strip_prefix("report.") {
                if let Some(name) = rest.strip_suffix(".columns") {
                    if !name.is_empty() {
                        names.insert(name.to_string());
                    }
                }
            }
        }
    }
    names
}

fn expand_aliases(args: Vec<String>, aliases: &BTreeMap<String, String>) -> Vec<String> {
    if aliases.is_empty() {
        return args;
    }
    let mut tokens = args;
    for _ in 0..100 {
        let mut changed = false;
        let mut expanded = Vec::with_capacity(tokens.len());
        let mut terminated = false;
        for token in tokens {
            if terminated {
                expanded.push(token);
                continue;
            }
            if token == "--" {
                terminated = true;
                expanded.push(token);
                continue;
            }
            if token.starts_with("rc.") {
                expanded.push(token);
                continue;
            }
            if let Some(value) = aliases.get(&token) {
                expanded.extend(lex_alias_value(value));
                changed = true;
            } else {
                expanded.push(token);
            }
        }
        tokens = expanded;
        if !changed {
            break;
        }
    }
    tokens
}

pub fn parse_args(args: Vec<String>) -> Result<ParsedArgs, String> {
    parse_args_with_config(args, None)
}

pub fn parse_args_with_config(
    args: Vec<String>,
    config: Option<&BTreeMap<String, String>>,
) -> Result<ParsedArgs, String> {
    let aliases = alias_map(config);
    let expanded = expand_aliases(args, &aliases);
    let (tokens, rc_overrides) = extract_rc_overrides(expanded);
    if tokens.is_empty() {
        return Ok(ParsedArgs {
            command: Command::Next,
            filter_tokens: Vec::new(),
            command_args: Vec::new(),
            rc_overrides,
        });
    }

    let custom_reports = custom_report_names(config);
    let is_custom_report = |token: &String| {
        Command::from_token(token).is_none()
            && custom_reports.contains(token)
            && !token.starts_with('-')
    };
    let command_pos = tokens
        .iter()
        .position(|token| Command::from_token(token).is_some() || is_custom_report(token));

    let Some(pos) = command_pos else {
        return Ok(ParsedArgs {
            command: Command::Next,
            filter_tokens: tokens,
            command_args: Vec::new(),
            rc_overrides,
        });
    };

    let before = tokens[..pos].to_vec();
    let after = tokens[pos + 1..].to_vec();
    if is_custom_report(&tokens[pos]) {
        let mut filter_tokens = before;
        filter_tokens.extend(after);
        return Ok(ParsedArgs {
            command: Command::CustomReport,
            filter_tokens,
            command_args: vec![tokens[pos].clone()],
            rc_overrides,
        });
    }
    let command = Command::from_token(&tokens[pos]).expect("command token");

    match command {
        Command::List
        | Command::Ls
        | Command::Long
        | Command::Minimal
        | Command::Next
        | Command::Ready
        | Command::Waiting
        | Command::Active
        | Command::AllTasks
        | Command::Blocked
        | Command::Blocking
        | Command::Unblocked
        | Command::Completed
        | Command::Overdue
        | Command::Oldest
        | Command::Newest
        | Command::Recurring
        | Command::HistoryDaily
        | Command::HistoryWeekly
        | Command::HistoryMonthly
        | Command::HistoryAnnual
        | Command::GHistoryDaily
        | Command::GHistoryWeekly
        | Command::GHistoryMonthly
        | Command::GHistoryAnnual
        | Command::BurndownDaily
        | Command::BurndownWeekly
        | Command::BurndownMonthly
        | Command::BurndownAnnual
        | Command::Ids
        | Command::Uuids
        | Command::Export
        | Command::Count => {
            let mut filter_tokens = before;
            filter_tokens.extend(after);
            Ok(ParsedArgs {
                command,
                filter_tokens,
                command_args: Vec::new(),
                rc_overrides,
            })
        }
        Command::Add | Command::Log => {
            if !before.is_empty() {
                let name = if command == Command::Add {
                    "add"
                } else {
                    "log"
                };
                return Err(format!("unexpected filter before '{name}'"));
            }
            Ok(ParsedArgs {
                command,
                filter_tokens: Vec::new(),
                command_args: after,
                rc_overrides,
            })
        }
        Command::Modify
        | Command::Done
        | Command::Delete
        | Command::Start
        | Command::Stop
        | Command::Annotate
        | Command::Denotate
        | Command::Duplicate
        | Command::Purge
        | Command::Append
        | Command::Prepend
        | Command::Edit => Ok(ParsedArgs {
            command,
            filter_tokens: before,
            command_args: after,
            rc_overrides,
        }),
        Command::Config | Command::Context | Command::Import => Ok(ParsedArgs {
            command,
            filter_tokens: before,
            command_args: after,
            rc_overrides,
        }),
        Command::Calc | Command::Exec => {
            if !before.is_empty() {
                let name = if command == Command::Calc {
                    "calc"
                } else {
                    "exec"
                };
                return Err(format!("unexpected filter before '{name}'"));
            }
            Ok(ParsedArgs {
                command,
                filter_tokens: Vec::new(),
                command_args: after,
                rc_overrides,
            })
        }
        Command::Columns
        | Command::Show
        | Command::Reports
        | Command::Udas
        | Command::Diagnostics => {
            let mut command_args = before;
            command_args.extend(after);
            Ok(ParsedArgs {
                command,
                filter_tokens: Vec::new(),
                command_args,
                rc_overrides,
            })
        }
        Command::Custom => {
            let Some((name, rest)) = after.split_first() else {
                return Err("report name is required for 'custom'".to_string());
            };
            let mut filter_tokens = before;
            filter_tokens.extend(rest.iter().cloned());
            Ok(ParsedArgs {
                command: Command::CustomReport,
                filter_tokens,
                command_args: vec![name.clone()],
                rc_overrides,
            })
        }
        Command::CustomReport => Ok(ParsedArgs {
            command,
            filter_tokens: {
                let mut all = before;
                all.extend(after);
                all
            },
            command_args: vec![tokens[pos].clone()],
            rc_overrides,
        }),
        Command::Aliases
        | Command::Attributes
        | Command::Colors
        | Command::Commands
        | Command::Get
        | Command::Logo
        | Command::News => {
            let mut command_args = before;
            command_args.extend(after);
            Ok(ParsedArgs {
                command,
                filter_tokens: Vec::new(),
                command_args,
                rc_overrides,
            })
        }
        Command::Unique => Ok(ParsedArgs {
            command,
            filter_tokens: before,
            command_args: after,
            rc_overrides,
        }),
        Command::Urgency => {
            let mut filter_tokens = before;
            filter_tokens.extend(after);
            Ok(ParsedArgs {
                command,
                filter_tokens,
                command_args: Vec::new(),
                rc_overrides,
            })
        }
        Command::Undo
        | Command::Stats
        | Command::Summary
        | Command::Calendar
        | Command::Timesheet
        | Command::Sync
        | Command::Projects
        | Command::Tags
        | Command::Version
        | Command::Info
        | Command::Help => Ok(ParsedArgs {
            command,
            filter_tokens: before,
            command_args: after,
            rc_overrides,
        }),
    }
}

fn looks_like_uuid(token: &str) -> bool {
    token.len() >= 8
        && token.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && token.chars().any(|c| c.is_ascii_digit())
}

pub fn translate_filter_tokens(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| {
            if !token.is_empty() && token.chars().all(|c| c.is_ascii_digit()) {
                format!("id:{token}")
            } else if looks_like_uuid(token) {
                format!("uuid:{token}")
            } else {
                token.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Default, Clone)]
pub struct TaskSpec {
    pub description_words: Vec<String>,
    pub attributes: BTreeMap<String, String>,
    pub udas: BTreeMap<String, Value>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
    pub depends_add: Vec<String>,
    pub depends_remove: Vec<String>,
}

const KNOWN_ATTRIBUTES: &[&str] = &[
    "description",
    "project",
    "priority",
    "due",
    "scheduled",
    "wait",
    "until",
    "recur",
    "rtype",
];

pub fn parse_task_spec(tokens: &[String]) -> TaskSpec {
    let mut spec = TaskSpec::default();
    for token in tokens {
        if let Some(rest) = token.strip_prefix('+') {
            if !rest.is_empty() {
                spec.add_tags.push(rest.to_string());
                continue;
            }
        }
        if let Some(rest) = token.strip_prefix('-') {
            if !rest.is_empty() && !rest.chars().all(|c| c.is_ascii_digit()) {
                spec.remove_tags.push(rest.to_string());
                continue;
            }
        }
        if let Some((key, value)) = token.split_once(':') {
            if key.is_empty() {
                spec.description_words.push(token.clone());
                continue;
            }
            let lower = key.to_ascii_lowercase();
            if lower == "depends" {
                for item in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(rest) = item.strip_prefix('-') {
                        if !rest.is_empty() {
                            spec.depends_remove.push(rest.to_string());
                        }
                    } else {
                        spec.depends_add.push(item.to_string());
                    }
                }
                continue;
            }
            if KNOWN_ATTRIBUTES.contains(&lower.as_str()) {
                spec.attributes.insert(lower, value.to_string());
            } else {
                spec.udas
                    .insert(key.to_string(), Value::String(value.to_string()));
            }
            continue;
        }
        spec.description_words.push(token.clone());
    }
    spec
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_report_with_filter_before_and_after() {
        let parsed = parse_args(args(&["project:Home", "list", "+next"])).unwrap();
        assert_eq!(parsed.command, Command::List);
        assert_eq!(parsed.filter_tokens, vec!["project:Home", "+next"]);
    }

    #[test]
    fn parses_rc_overrides_anywhere() {
        let parsed = parse_args(args(&[
            "rc.confirmation=off",
            "1",
            "done",
            "rc.verbose=nothing",
        ]))
        .unwrap();
        assert_eq!(parsed.command, Command::Done);
        assert_eq!(parsed.filter_tokens, vec!["1"]);
        assert_eq!(
            parsed.rc_overrides,
            vec![
                ("confirmation".to_string(), "off".to_string()),
                ("verbose".to_string(), "nothing".to_string())
            ]
        );
    }

    #[test]
    fn defaults_to_next() {
        let parsed = parse_args(args(&["+work"])).unwrap();
        assert_eq!(parsed.command, Command::Next);
        assert_eq!(parsed.filter_tokens, vec!["+work"]);
    }

    #[test]
    fn translates_numeric_and_uuid_filters() {
        let tokens = args(&["1", "8a3a6a2c-3f4e-4a7c-9b1a-2f6d1b1a9c10"]);
        assert_eq!(
            translate_filter_tokens(&tokens),
            "id:1 uuid:8a3a6a2c-3f4e-4a7c-9b1a-2f6d1b1a9c10"
        );
    }

    #[test]
    fn parses_task_spec() {
        let spec = parse_task_spec(&args(&[
            "Buy",
            "milk",
            "project:Home",
            "+errand",
            "due:tomorrow",
        ]));
        assert_eq!(spec.description_words, vec!["Buy", "milk"]);
        assert_eq!(spec.attributes.get("project").unwrap(), "Home");
        assert_eq!(spec.attributes.get("due").unwrap(), "tomorrow");
        assert_eq!(spec.add_tags, vec!["errand"]);
    }
}

pub fn hook_command_name(command: &Command, command_args: &[String]) -> String {
    match command {
        Command::Add => "add",
        Command::List => "list",
        Command::Ls => "ls",
        Command::Long => "long",
        Command::Minimal => "minimal",
        Command::Next => "next",
        Command::Ready => "ready",
        Command::Waiting => "waiting",
        Command::Active => "active",
        Command::AllTasks => "all",
        Command::Blocked => "blocked",
        Command::Blocking => "blocking",
        Command::Unblocked => "unblocked",
        Command::Completed => "completed",
        Command::Overdue => "overdue",
        Command::Oldest => "oldest",
        Command::Newest => "newest",
        Command::Recurring => "recurring",
        Command::Modify => "modify",
        Command::Done => "done",
        Command::Delete => "delete",
        Command::Start => "start",
        Command::Stop => "stop",
        Command::Annotate => "annotate",
        Command::Denotate => "denotate",
        Command::Duplicate => "duplicate",
        Command::Purge => "purge",
        Command::Undo => "undo",
        Command::Stats => "stats",
        Command::Summary => "summary",
        Command::HistoryDaily => "history.daily",
        Command::HistoryWeekly => "history.weekly",
        Command::HistoryMonthly => "history.monthly",
        Command::HistoryAnnual => "history.annual",
        Command::GHistoryDaily => "ghistory.daily",
        Command::GHistoryWeekly => "ghistory.weekly",
        Command::GHistoryMonthly => "ghistory.monthly",
        Command::GHistoryAnnual => "ghistory.annual",
        Command::Calendar => "calendar",
        Command::Timesheet => "timesheet",
        Command::BurndownDaily => "burndown.daily",
        Command::BurndownWeekly => "burndown.weekly",
        Command::BurndownMonthly => "burndown.monthly",
        Command::BurndownAnnual => "burndown.annual",
        Command::Edit => "edit",
        Command::Sync => "sync",
        Command::Export => "export",
        Command::Count => "count",
        Command::Projects => "projects",
        Command::Tags => "tags",
        Command::Config => "config",
        Command::Context => "context",
        Command::Import => "import",
        Command::Calc => "calc",
        Command::Exec => "exec",
        Command::Append => "append",
        Command::Prepend => "prepend",
        Command::Log => "log",
        Command::Ids => "ids",
        Command::Uuids => "uuids",
        Command::Reports => "reports",
        Command::Columns => "columns",
        Command::Show => "show",
        Command::Udas => "udas",
        Command::Diagnostics => "diagnostics",
        Command::Version => "version",
        Command::Info => "info",
        Command::Help => "help",
        Command::Aliases => "aliases",
        Command::Attributes => "attributes",
        Command::Colors => "colors",
        Command::Commands => "commands",
        Command::Custom => "custom",
        Command::CustomReport => {
            return command_args
                .first()
                .cloned()
                .unwrap_or_else(|| "custom".to_string());
        }
        Command::Get => "_get",
        Command::Unique => "_unique",
        Command::Urgency => "_urgency",
        Command::Logo => "logo",
        Command::News => "news",
    }
    .to_string()
}
