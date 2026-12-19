use std::io::{Read, Write};

use serde_json::{Map, Value, json};
use taskpacifist_api::{
    ActiveContext, BurndownResponse, CalendarDay, CalendarResponse, Config, ContextsResponse,
    CountResult, HistoryResponse, ImportResult, Info, ProjectsResponse, ReportsResponse,
    StatsResponse, Status, SummaryResponse, TagsResponse, Task, TaskMutationResult,
    TaskQueryResult, TimesheetResponse, UndoResult,
};

use crate::calc;
use crate::client::ApiClient;
use crate::parse::{Command, ParsedArgs, TaskSpec, parse_task_spec, translate_filter_tokens};
use crate::render::{RenderContext, render_report};
use crate::{CliError, render};

fn rc_query(rc: &[(String, String)]) -> Vec<(&'static str, String)> {
    rc.iter()
        .map(|(key, value)| ("rc", format!("{key}={value}")))
        .collect()
}

fn etag(task: &Task) -> String {
    format!("\"{}-{}\"", task.uuid, task.revision)
}

fn confirmation_disabled(rc: &[(String, String)]) -> bool {
    rc.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("confirmation")
            && matches!(
                value.to_ascii_lowercase().as_str(),
                "off" | "no" | "false" | "0"
            )
    })
}

const RECURRENCE_DELETE_QUESTION: &str =
    "This is a recurring task.  Do you want to delete all pending recurrences of this same task?";
const RECURRENCE_MODIFY_QUESTION: &str =
    "This is a recurring task.  Do you want to modify all pending recurrences of this same task?";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecurrenceMode {
    Prompt,
    Yes,
    No,
}

fn recurrence_mode_from_config(config: &Config) -> RecurrenceMode {
    match config
        .values
        .get("recurrence.confirmation")
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on" | "y") => RecurrenceMode::Yes,
        Some("0" | "false" | "no" | "off" | "n") => RecurrenceMode::No,
        _ => RecurrenceMode::Prompt,
    }
}

async fn recurrence_mode(
    client: &ApiClient,
    rc: &[(&str, String)],
) -> Result<RecurrenceMode, CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    Ok(recurrence_mode_from_config(&config))
}

fn task_is_template(task: &Task) -> bool {
    task.mask.is_some()
        || task.status == Status::Recurring
        || (task.parent.is_none() && task.recur.is_some())
}

fn task_is_active(task: &Task) -> bool {
    !matches!(task.status, Status::Completed | Status::Deleted)
}

async fn active_child_parents(
    client: &ApiClient,
    rc: &[(&str, String)],
    tasks: &[Task],
) -> Result<std::collections::HashSet<String>, CliError> {
    if !tasks.iter().any(task_is_template) {
        return Ok(std::collections::HashSet::new());
    }
    let all = fetch_all_tasks(client, rc).await?;
    Ok(all
        .iter()
        .filter(|task| task_is_active(task))
        .filter_map(|task| task.parent.clone())
        .collect())
}

fn confirm_yes_no(question: &str) -> Result<bool, CliError> {
    print!("{question} (yes/no) ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    let read = std::io::stdin().read_line(&mut answer)?;
    if read == 0 {
        return Ok(false);
    }
    let answer = answer.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes" | "true" | "1" | "on"))
}

fn recurrence_decision(
    mode: RecurrenceMode,
    should_ask: bool,
    question: &str,
) -> Result<bool, CliError> {
    match mode {
        RecurrenceMode::Yes => Ok(true),
        RecurrenceMode::No => Ok(false),
        RecurrenceMode::Prompt => {
            if should_ask {
                confirm_yes_no(question)
            } else {
                Ok(false)
            }
        }
    }
}

fn headers_with_recurrence(task: &Task, decision: bool) -> Vec<(&'static str, String)> {
    vec![
        ("if-match", etag(task)),
        (
            "x-recurrence-confirmation",
            if decision { "yes" } else { "no" }.to_string(),
        ),
    ]
}

fn task_count_phrase(count: usize) -> String {
    if count == 1 {
        "1 task".to_string()
    } else {
        format!("{count} tasks")
    }
}

pub async fn run(client: &ApiClient, parsed: ParsedArgs) -> Result<(), CliError> {
    let rc = rc_query(&parsed.rc_overrides);
    match parsed.command {
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Version => {
            let (info, _): (Info, _) = client.request_json("GET", "/info", &rc, None, &[]).await?;
            println!(
                "taskpacifist {} (API {}, Taskwarrior compatibility: {})",
                info.server_version, info.api_version, info.taskwarrior_compatibility
            );
            Ok(())
        }
        Command::Info => {
            let (info, _): (Info, _) = client.request_json("GET", "/info", &rc, None, &[]).await?;
            println!("Server: {}", client.base());
            println!("Server version: {}", info.server_version);
            println!("API version: {}", info.api_version);
            println!("User: {}", info.user.id);
            println!("Time zone: {}", info.time_zone);
            println!(
                "Taskwarrior compatibility: {}",
                info.taskwarrior_compatibility
            );
            Ok(())
        }
        Command::Add => add(client, &parsed, &rc).await,
        Command::List => report(client, "list", &parsed, &rc).await,
        Command::Ls => report(client, "ls", &parsed, &rc).await,
        Command::Long => report(client, "long", &parsed, &rc).await,
        Command::Minimal => report(client, "minimal", &parsed, &rc).await,
        Command::Next => report(client, "next", &parsed, &rc).await,
        Command::Ready => report(client, "ready", &parsed, &rc).await,
        Command::Waiting => report(client, "waiting", &parsed, &rc).await,
        Command::Active => report(client, "active", &parsed, &rc).await,
        Command::AllTasks => report(client, "all", &parsed, &rc).await,
        Command::Blocked => report(client, "blocked", &parsed, &rc).await,
        Command::Blocking => report(client, "blocking", &parsed, &rc).await,
        Command::Unblocked => report(client, "unblocked", &parsed, &rc).await,
        Command::Completed => report(client, "completed", &parsed, &rc).await,
        Command::Overdue => report(client, "overdue", &parsed, &rc).await,
        Command::Oldest => report(client, "oldest", &parsed, &rc).await,
        Command::Newest => report(client, "newest", &parsed, &rc).await,
        Command::Recurring => report(client, "recurring", &parsed, &rc).await,
        Command::Modify => modify(client, &parsed, &rc).await,
        Command::Done => done(client, &parsed, &rc).await,
        Command::Delete => delete(client, &parsed, &rc).await,
        Command::Start => start_stop(client, &parsed, &rc, true).await,
        Command::Stop => start_stop(client, &parsed, &rc, false).await,
        Command::Annotate => annotate(client, &parsed, &rc).await,
        Command::Denotate => denotate(client, &parsed, &rc).await,
        Command::Export => export(client, &parsed, &rc).await,
        Command::Count => count(client, &parsed, &rc).await,
        Command::Calc => run_calc(&parsed),
        Command::Exec => run_exec(&parsed),
        Command::Append => append_prepend(client, &parsed, &rc, false).await,
        Command::Prepend => append_prepend(client, &parsed, &rc, true).await,
        Command::Log => log_task(client, &parsed, &rc).await,
        Command::Ids => ids(client, &parsed, &rc).await,
        Command::Uuids => uuids(client, &parsed, &rc).await,
        Command::Custom | Command::CustomReport => {
            let name = parsed.command_args.first().cloned().unwrap_or_default();
            report(client, &name, &parsed, &rc).await
        }
        Command::Reports => reports(client, &rc).await,
        Command::Columns => columns(&parsed),
        Command::Show => show(client, &parsed, &rc).await,
        Command::Udas => udas(client, &rc).await,
        Command::Diagnostics => diagnostics(client, &rc).await,
        Command::Projects => projects(client, &rc).await,
        Command::Tags => tags(client, &rc).await,
        Command::Config => config(client, &parsed, &rc).await,
        Command::Context => context(client, &parsed, &rc).await,
        Command::Import => import(client, &parsed, &rc).await,
        Command::Duplicate => duplicate(client, &parsed, &rc).await,
        Command::Purge => purge(client, &parsed, &rc).await,
        Command::Undo => undo(client, &rc).await,
        Command::Stats => stats(client, &rc).await,
        Command::Summary => summary(client, &rc).await,
        Command::HistoryDaily => history(client, &parsed, &rc, "daily", false).await,
        Command::HistoryWeekly => history(client, &parsed, &rc, "weekly", false).await,
        Command::HistoryMonthly => history(client, &parsed, &rc, "monthly", false).await,
        Command::HistoryAnnual => history(client, &parsed, &rc, "annual", false).await,
        Command::GHistoryDaily => history(client, &parsed, &rc, "daily", true).await,
        Command::GHistoryWeekly => history(client, &parsed, &rc, "weekly", true).await,
        Command::GHistoryMonthly => history(client, &parsed, &rc, "monthly", true).await,
        Command::GHistoryAnnual => history(client, &parsed, &rc, "annual", true).await,
        Command::Calendar => calendar(client, &parsed, &rc).await,
        Command::Timesheet => timesheet(client, &rc).await,
        Command::BurndownDaily => burndown(client, &parsed, &rc, "daily").await,
        Command::BurndownWeekly => burndown(client, &parsed, &rc, "weekly").await,
        Command::BurndownMonthly => burndown(client, &parsed, &rc, "monthly").await,
        Command::BurndownAnnual => burndown(client, &parsed, &rc, "annual").await,
        Command::Aliases => list_aliases(client, &rc).await,
        Command::Attributes => list_attributes(client, &rc).await,
        Command::Colors => colors(client, &parsed, &rc).await,
        Command::Commands => commands_table(&parsed),
        Command::Get => dom_get(client, &parsed, &rc).await,
        Command::Unique => unique_values(client, &parsed, &rc).await,
        Command::Urgency => urgency_report(client, &parsed, &rc).await,
        Command::Logo => logo(client, &rc).await,
        Command::News => news(&parsed),
        Command::Edit => edit(client, &parsed, &rc).await,
        Command::Sync => {
            println!("Sync not required: the server is authoritative.");
            Ok(())
        }
    }
}

fn print_help() {
    println!(
        "Usage: tp [rc.override=value] [filter] <command> [arguments]\n\n\
Commands:\n  \
add <description> [project:x] [+tag] [due:x]   Add a task\n  \
list | next | ready | waiting [filter]          Show a report\n  \
<filter> modify <changes>                      Modify matching tasks\n  \
<filter> done                                  Complete matching tasks\n  \
<filter> delete                                Delete matching tasks\n  \
<filter> start | stop                          Start or stop matching tasks\n  \
<filter> annotate <text>                       Add an annotation\n  \
<filter> denotate [pattern]                    Remove a matching annotation\n  \
<filter> duplicate                             Duplicate matching tasks\n  \
<filter> purge                                 Permanently remove matching tasks\n  \
undo                                           Undo the most recent operation\n  \
stats | summary | history                      Show statistics and summaries\n  \
calendar [YYYY-MM] | timesheet | burndown      Show calendar and history views\n  \
<filter> edit                                  Edit a task description in $EDITOR\n  \
sync                                           Report that no sync is needed\n  \
export [filter]                                Export as Taskwarrior JSON lines\n  \
count [filter]                                 Count matching tasks\n  \
all | completed | active | blocked | blocking | unblocked\n  \
overdue | oldest | newest | minimal | ls | long  Show built-in reports\n  \
ids | uuids [filter]                           List matching ids or UUIDs\n  \
<filter> append | prepend <text>               Append or prepend description text\n  \
log <description> [mods]                       Log an already-completed task\n  \
calc <expression>                              Evaluate an expression\n  \
exec <command> [args]                          Execute an external command\n  \
show [all|substring] | columns [substring]     Show config or column metadata\n  \
reports | udas | diagnostics                   Show reports, UDAs or diagnostics\n  \
projects | tags                                List projects or tags\n  \
config [key] [value]                           Show or update configuration\n  \
context [name|none|define name filter|delete name]  Manage contexts\n  \
import [file ...]                              Import Taskwarrior JSON\n  \
aliases | attributes | commands | reports       Show metadata lists\n  \
color[s] [legend|<spec>]                       Show colors, legend or a sample\n  \
get <DOM>... | unique <attr> | urgency         Inspect DOM, unique values or urgency\n  \
logo | news                                    Show logo or release notes\n  \
version | info | help                          Show version, server info or help\n  \
server [options]                               Start the HTTP server\n\n\
Environment:\n  \
TASKPACIFIST_URL    Server URL (default http://127.0.0.1:8080)\n  \
TASKPACIFIST_TOKEN  Bearer token"
    );
}

fn task_spec_payload(spec: &TaskSpec) -> Result<Map<String, Value>, CliError> {
    let mut description = spec.description_words.join(" ");
    if let Some(attr_description) = spec.attributes.get("description") {
        if description.is_empty() {
            description = attr_description.clone();
        }
    }
    if description.trim().is_empty() {
        return Err(CliError::usage("Additional text must be provided."));
    }
    let mut body = Map::new();
    body.insert("description".into(), Value::String(description));
    for attr in [
        "project",
        "priority",
        "due",
        "scheduled",
        "wait",
        "until",
        "recur",
        "rtype",
    ] {
        if let Some(value) = spec.attributes.get(attr) {
            body.insert(attr.into(), Value::String(value.clone()));
        }
    }
    if !spec.add_tags.is_empty() {
        body.insert("tags".into(), json!(spec.add_tags));
    }
    if !spec.depends_add.is_empty() {
        body.insert("depends".into(), json!(spec.depends_add));
    }
    if !spec.udas.is_empty() {
        let udas: Map<String, Value> = spec
            .udas
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        body.insert("udas".into(), Value::Object(udas));
    }
    Ok(body)
}

async fn add(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let spec = parse_task_spec(&parsed.command_args);
    let body = Value::Object(task_spec_payload(&spec)?);
    let (task, _): (Task, _) = client
        .request_json("POST", "/tasks", rc, Some(&body), &[])
        .await?;
    if task.status == taskpacifist_api::Status::Recurring {
        println!("Created task {} (recurrence template).", task.id);
    } else {
        println!("Created task {}.", task.id);
    }
    Ok(())
}
async fn report(
    client: &ApiClient,
    report_name: &str,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let mut body = Map::new();
    body.insert("report".into(), Value::String(report_name.to_string()));
    if !filter.is_empty() {
        body.insert("filter".into(), Value::String(filter));
    }
    body.insert("limit".into(), json!(1000));
    let body = Value::Object(body);
    let (result, _): (TaskQueryResult, _) = client
        .request_json("QUERY", "/tasks", rc, Some(&body), &[])
        .await?;
    let columns = result
        .report
        .as_ref()
        .map(|r| r.columns.clone())
        .unwrap_or_default();
    let sort = result.report.as_ref().and_then(|r| r.sort.clone());
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let needs_dependency_ids = columns.iter().any(|c| {
        let (base, style) = c.name.split_once('.').unwrap_or((c.name.as_str(), ""));
        base.eq_ignore_ascii_case("depends") && !matches!(style, "indicator" | "count")
    });
    let all_id_map = if needs_dependency_ids {
        Some(all_task_ids(client, rc).await?)
    } else {
        None
    };
    let ctx = RenderContext {
        report_name,
        config: &config.values,
        sort: sort.as_deref(),
        id_by_uuid: all_id_map.as_ref(),
    };
    print!("{}", render_report(&result.tasks, &columns, &ctx));
    Ok(())
}

async fn fetch_all_tasks(client: &ApiClient, rc: &[(&str, String)]) -> Result<Vec<Task>, CliError> {
    let mut tasks = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut body = Map::new();
        body.insert("sort".into(), Value::String("id+".into()));
        body.insert("limit".into(), json!(1000));
        body.insert("context".into(), Value::String("none".into()));
        if let Some(cursor) = &cursor {
            body.insert("cursor".into(), Value::String(cursor.clone()));
        }
        let (result, _): (TaskQueryResult, _) = client
            .request_json("QUERY", "/tasks", rc, Some(&Value::Object(body)), &[])
            .await?;
        tasks.extend(result.tasks);
        match result.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(tasks)
}

async fn all_task_ids(
    client: &ApiClient,
    rc: &[(&str, String)],
) -> Result<std::collections::HashMap<String, i64>, CliError> {
    Ok(fetch_all_tasks(client, rc)
        .await?
        .into_iter()
        .map(|task| (task.uuid, task.id))
        .collect())
}

async fn fetch_filtered_tasks(
    client: &ApiClient,
    filter: &str,
    rc: &[(&str, String)],
) -> Result<Vec<Task>, CliError> {
    let mut tasks = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut body = Map::new();
        if !filter.is_empty() {
            body.insert("filter".into(), Value::String(filter.to_string()));
        }
        body.insert("sort".into(), Value::String("id+".into()));
        body.insert("limit".into(), json!(1000));
        if let Some(cursor) = &cursor {
            body.insert("cursor".into(), Value::String(cursor.clone()));
        }
        let (result, _): (TaskQueryResult, _) = client
            .request_json("QUERY", "/tasks", rc, Some(&Value::Object(body)), &[])
            .await?;
        tasks.extend(result.tasks);
        match result.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(tasks)
}
async fn resolve_tasks(
    client: &ApiClient,
    filter_tokens: &[String],
    rc: &[(&str, String)],
) -> Result<Vec<Task>, CliError> {
    let filter = translate_filter_tokens(filter_tokens);
    if filter.is_empty() {
        return Err(CliError::usage("Command prevented from running."));
    }
    let mut tasks = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut body = Map::new();
        body.insert("filter".into(), Value::String(filter.clone()));
        body.insert("sort".into(), Value::String("id+".into()));
        body.insert("limit".into(), json!(1000));
        if let Some(cursor) = &cursor {
            body.insert("cursor".into(), Value::String(cursor.clone()));
        }
        let body = Value::Object(body);
        let (result, _): (TaskQueryResult, _) = client
            .request_json("QUERY", "/tasks", rc, Some(&body), &[])
            .await?;
        tasks.extend(result.tasks);
        match result.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    if tasks.is_empty() {
        return Err(CliError::new("No tasks specified."));
    }
    Ok(tasks)
}

fn modification_value(parsed: &ParsedArgs) -> Result<Option<Value>, CliError> {
    let spec = parse_task_spec(&parsed.command_args);
    let mut modification = Map::new();
    let mut set = Map::new();
    if !spec.description_words.is_empty() {
        set.insert(
            "description".into(),
            Value::String(spec.description_words.join(" ")),
        );
    }
    for (key, value) in &spec.attributes {
        if key == "description" {
            if spec.description_words.is_empty() {
                set.insert("description".into(), Value::String(value.clone()));
            }
            continue;
        }
        let value = if value.is_empty() {
            Value::Null
        } else {
            Value::String(value.clone())
        };
        set.insert(key.clone(), value);
    }
    if !spec.udas.is_empty() {
        let mut udas = Map::new();
        for (key, value) in &spec.udas {
            let value = if value.as_str().map(|s| s.is_empty()).unwrap_or(false) {
                Value::Null
            } else {
                value.clone()
            };
            udas.insert(key.clone(), value);
        }
        set.insert("udas".into(), Value::Object(udas));
    }
    if !set.is_empty() {
        modification.insert("set".into(), Value::Object(set));
    }
    if !spec.add_tags.is_empty() {
        modification.insert("addTags".into(), json!(spec.add_tags));
    }
    if !spec.remove_tags.is_empty() {
        modification.insert("removeTags".into(), json!(spec.remove_tags));
    }
    if !spec.depends_add.is_empty() {
        modification.insert("addDepends".into(), json!(spec.depends_add));
    }
    if !spec.depends_remove.is_empty() {
        modification.insert("removeDepends".into(), json!(spec.depends_remove));
    }
    if modification.is_empty() {
        return Ok(None);
    }
    Ok(Some(Value::Object(modification)))
}

async fn modify(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let modification = modification_value(parsed)?;
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let Some(modification) = modification else {
        println!("Modified 0 tasks.");
        return Ok(());
    };
    let mode = recurrence_mode(client, rc).await?;
    let active_parents = if mode == RecurrenceMode::Prompt {
        active_child_parents(client, rc, &tasks).await?
    } else {
        std::collections::HashSet::new()
    };
    let mut count = 0usize;
    for task in &tasks {
        let should_ask = task.parent.is_some()
            || (task_is_template(task) && active_parents.contains(&task.uuid));
        let decision = recurrence_decision(mode, should_ask, RECURRENCE_MODIFY_QUESTION)?;
        let headers = headers_with_recurrence(task, decision);
        client
            .request_json::<Task>(
                "PATCH",
                &format!("/tasks/{}", task.uuid),
                rc,
                Some(&modification),
                &headers,
            )
            .await?;
        count += 1;
    }
    println!("Modified {}.", task_count_phrase(count));
    Ok(())
}

async fn done(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    for task in &tasks {
        let headers = vec![("if-match", etag(task))];
        let _: (TaskMutationResult, _) = client
            .request_json(
                "POST",
                &format!("/tasks/{}/complete", task.uuid),
                rc,
                None,
                &headers,
            )
            .await?;
        println!("Completed task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn delete(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    if !confirmation_disabled(&parsed.rc_overrides) {
        let prompt = if tasks.len() == 1 {
            format!(
                "Delete task {} '{}'? (yes/no) ",
                tasks[0].id, tasks[0].description
            )
        } else {
            format!("Delete {}? (yes/no) ", task_count_phrase(tasks.len()))
        };
        print!("{prompt}");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        let answer = answer.trim().to_ascii_lowercase();
        if answer != "y" && answer != "yes" {
            println!("Deletion cancelled.");
            return Ok(());
        }
    }
    let mode = recurrence_mode(client, rc).await?;
    let active_parents = if mode == RecurrenceMode::Prompt {
        active_child_parents(client, rc, &tasks).await?
    } else {
        std::collections::HashSet::new()
    };
    for task in &tasks {
        let should_ask = task.parent.is_some()
            || (task_is_template(task) && active_parents.contains(&task.uuid));
        let decision = recurrence_decision(mode, should_ask, RECURRENCE_DELETE_QUESTION)?;
        let headers = headers_with_recurrence(task, decision);
        let _: (Task, _) = client
            .request_json(
                "DELETE",
                &format!("/tasks/{}", task.uuid),
                rc,
                None,
                &headers,
            )
            .await?;
        println!("Deleted task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn start_stop(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
    start: bool,
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let verb = if start { "start" } else { "stop" };
    for task in &tasks {
        let headers = vec![("if-match", etag(task))];
        let _: (Task, _) = client
            .request_json(
                "POST",
                &format!("/tasks/{}/{verb}", task.uuid),
                rc,
                None,
                &headers,
            )
            .await?;
        if start {
            println!("Started task {} '{}'.", task.id, task.description);
        } else {
            println!("Stopped task {} '{}'.", task.id, task.description);
        }
    }
    Ok(())
}

async fn annotate(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let text = parsed.command_args.join(" ");
    if text.trim().is_empty() {
        return Err(CliError::usage("Additional text must be provided."));
    }
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let mode = recurrence_mode(client, rc).await?;
    let body = json!({"addAnnotations": [{"description": text}]});
    for task in &tasks {
        let decision = recurrence_decision(
            mode,
            task.parent.is_some(),
            "This is a recurring task.  Do you want to annotate all pending recurrences of this same task?",
        )?;
        let headers = headers_with_recurrence(task, decision);
        let _: (Task, _) = client
            .request_json(
                "PATCH",
                &format!("/tasks/{}", task.uuid),
                rc,
                Some(&body),
                &headers,
            )
            .await?;
        println!("Annotated task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn denotate(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let pattern = parsed.command_args.join(" ");
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let case_sensitive = render::search_case_sensitive(&config.values);
    let pattern_lower = pattern.to_lowercase();
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    for task in &tasks {
        let matched: Vec<Value> = if pattern.is_empty() {
            task.annotations
                .last()
                .map(|a| vec![json!({"entry": a.entry, "description": a.description})])
                .unwrap_or_default()
        } else {
            task.annotations
                .iter()
                .filter(|a| {
                    if case_sensitive {
                        a.description.contains(&pattern)
                    } else {
                        a.description.to_lowercase().contains(&pattern_lower)
                    }
                })
                .map(|a| json!({"entry": a.entry, "description": a.description}))
                .collect()
        };
        if matched.is_empty() {
            continue;
        }
        let body = json!({"removeAnnotations": matched});
        let headers = vec![("if-match", etag(task))];
        let _: (Task, _) = client
            .request_json(
                "PATCH",
                &format!("/tasks/{}", task.uuid),
                rc,
                Some(&body),
                &headers,
            )
            .await?;
        println!("Denotated task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn export(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let mut body = Map::new();
    if !filter.is_empty() {
        body.insert("filter".into(), Value::String(filter));
    }
    let body = Value::Object(body);
    let response = client
        .request(
            "QUERY",
            "/export",
            rc,
            Some(&body),
            &[],
            Some("application/json"),
        )
        .await?;
    std::io::stdout().write_all(&response.body)?;
    Ok(())
}

async fn count(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let mut body = Map::new();
    if !filter.is_empty() {
        body.insert("filter".into(), Value::String(filter));
    }
    let body = Value::Object(body);
    let (result, _): (CountResult, _) = client
        .request_json("QUERY", "/count", rc, Some(&body), &[])
        .await?;
    println!("{}", result.count);
    Ok(())
}

async fn projects(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (result, _): (ProjectsResponse, _) = client
        .request_json("GET", "/projects", rc, None, &[])
        .await?;
    let headers = vec!["Project".to_string(), "Tasks".to_string()];
    let rows: Vec<Vec<String>> = result
        .projects
        .iter()
        .map(|p| vec![p.name.clone(), p.pending_count.to_string()])
        .collect();
    print!("{}", render::render_rows(&headers, &rows, &[false, true]));
    Ok(())
}

async fn tags(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (result, _): (TagsResponse, _) = client.request_json("GET", "/tags", rc, None, &[]).await?;
    let headers = vec!["Tag".to_string(), "Tasks".to_string()];
    let rows: Vec<Vec<String>> = result
        .tags
        .iter()
        .map(|t| vec![t.name.clone(), t.pending_count.to_string()])
        .collect();
    print!("{}", render::render_rows(&headers, &rows, &[false, true]));
    Ok(())
}

async fn config(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    match parsed.command_args.as_slice() {
        [] => {
            let (config, _): (Config, _) =
                client.request_json("GET", "/config", rc, None, &[]).await?;
            for (key, value) in config.values {
                println!("{key}={value}");
            }
            Ok(())
        }
        [key] => {
            let (config, _): (Config, _) =
                client.request_json("GET", "/config", rc, None, &[]).await?;
            match config.values.get(key) {
                Some(value) => {
                    println!("{value}");
                    Ok(())
                }
                None => Err(CliError::new(format!(
                    "configuration variable '{key}' not found"
                ))),
            }
        }
        [key, value, ..] => {
            let body = if value.is_empty() {
                json!({"unset": [key]})
            } else {
                json!({"set": {key: value}})
            };
            let _: (Config, _) = client
                .request_json("PATCH", "/config", rc, Some(&body), &[])
                .await?;
            println!("Configuration updated.");
            Ok(())
        }
    }
}

async fn show_contexts(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (contexts, _): (ContextsResponse, _) = client
        .request_json("GET", "/contexts", rc, None, &[])
        .await?;
    match &contexts.active {
        Some(active) => println!("Active context: {active}"),
        None => println!("No active context."),
    }
    if contexts.contexts.is_empty() {
        println!("No contexts defined.");
    } else {
        for ctx in contexts.contexts {
            let marker = if ctx.active { "*" } else { " " };
            let description = ctx.description.unwrap_or_default();
            println!("{marker} {}  {}", ctx.name, description);
        }
    }
    Ok(())
}

async fn context(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    match parsed.command_args.as_slice() {
        [] => show_contexts(client, rc).await,
        [show] if show.eq_ignore_ascii_case("show") => show_contexts(client, rc).await,
        [name] if name.eq_ignore_ascii_case("none") => {
            let body = json!({"name": Value::Null});
            let _: (ActiveContext, _) = client
                .request_json("PUT", "/contexts/active", rc, Some(&body), &[])
                .await?;
            println!("Context unset.");
            Ok(())
        }
        [define, name, filter @ ..]
            if define.eq_ignore_ascii_case("define") && !filter.is_empty() =>
        {
            let filter = translate_filter_tokens(filter);
            let body = json!({"filter": filter});
            let _: (Value, _) = client
                .request_json("PUT", &format!("/contexts/{name}"), rc, Some(&body), &[])
                .await?;
            println!("Context '{name}' defined.");
            Ok(())
        }
        [delete, name] if delete.eq_ignore_ascii_case("delete") => {
            let response = client
                .request("DELETE", &format!("/contexts/{name}"), rc, None, &[], None)
                .await?;
            let _ = response;
            println!("Context '{name}' deleted.");
            Ok(())
        }
        [name] => {
            let body = json!({"name": name});
            let _: (ActiveContext, _) = client
                .request_json("PUT", "/contexts/active", rc, Some(&body), &[])
                .await?;
            println!("Context '{name}' set.");
            Ok(())
        }
        _ => Err(CliError::new(
            "usage: task context [name|none|show|define <name> <filter>|delete <name>]",
        )),
    }
}

async fn import(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let paths: Vec<String> = parsed.command_args.clone();
    let mut texts = Vec::new();
    if paths.is_empty() || paths.iter().any(|p| p == "-") {
        let mut stdin = String::new();
        std::io::stdin().read_to_string(&mut stdin)?;
        texts.push(stdin);
    }
    for path in &paths {
        if path == "-" {
            continue;
        }
        texts.push(std::fs::read_to_string(path)?);
    }
    let mut items = Vec::new();
    for text in texts {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Array(values)) => items.extend(values),
            Ok(value @ Value::Object(_)) => items.push(value),
            Ok(_) => {
                return Err(CliError::new("import input must be JSON objects or arrays"));
            }
            Err(_) => {
                for (idx, line) in trimmed.lines().enumerate() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let value: Value = serde_json::from_str(line).map_err(|e| {
                        CliError::new(format!("invalid JSON on line {}: {e}", idx + 1))
                    })?;
                    items.push(value);
                }
            }
        }
    }
    let body = Value::Array(items);
    let (result, _): (ImportResult, _) = client
        .request_json("POST", "/import", rc, Some(&body), &[])
        .await?;
    println!(
        "Imported {} tasks ({} merged).",
        result.imported, result.merged
    );
    Ok(())
}

async fn duplicate(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    for task in &tasks {
        let (copy, _): (Task, _) = client
            .request_json(
                "POST",
                &format!("/tasks/{}/duplicate", task.uuid),
                rc,
                None,
                &[],
            )
            .await?;
        println!("Duplicated task {} as {}.", task.id, copy.id);
    }
    Ok(())
}

async fn purge(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    if !confirmation_disabled(&parsed.rc_overrides) {
        let prompt = if tasks.len() == 1 {
            format!(
                "Permanently purge task {} '{}'? (yes/no) ",
                tasks[0].id, tasks[0].description
            )
        } else {
            format!(
                "Permanently purge {}? (yes/no) ",
                task_count_phrase(tasks.len())
            )
        };
        print!("{prompt}");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        let answer = answer.trim().to_ascii_lowercase();
        if answer != "y" && answer != "yes" {
            println!("Purge cancelled.");
            return Ok(());
        }
    }
    let mode = recurrence_mode(client, rc).await?;
    let all_tasks = if tasks.iter().any(task_is_template) {
        Some(fetch_all_tasks(client, rc).await?)
    } else {
        None
    };
    for task in &tasks {
        let mut decision = mode == RecurrenceMode::Yes;
        if task_is_template(task) {
            let children: Vec<&Task> = all_tasks
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|candidate| candidate.parent.as_deref() == Some(task.uuid.as_str()))
                .collect();
            if let Some(child) = children
                .iter()
                .find(|child| child.status != Status::Deleted)
            {
                let child_identifier = if child.id > 0 {
                    child.id.to_string()
                } else {
                    child.uuid.clone()
                };
                return Err(CliError::new(format!(
                    "Task '{}' is a recurrence template. Its child task {} must be deleted before it can be purged.",
                    task.description, child_identifier
                )));
            }
            if !children.is_empty() {
                if mode == RecurrenceMode::No {
                    return Err(CliError::new("Purge operation aborted."));
                }
                if mode == RecurrenceMode::Prompt {
                    let question = format!(
                        "Task '{}' is a recurrence template. All its {} deleted children tasks will be purged as well. Continue?",
                        task.description,
                        children.len()
                    );
                    if !confirm_yes_no(&question)? {
                        return Err(CliError::new("Purge operation aborted."));
                    }
                    decision = true;
                }
            }
        }
        let headers = headers_with_recurrence(task, decision);
        client
            .request(
                "POST",
                &format!("/tasks/{}/purge", task.uuid),
                rc,
                None,
                &headers,
                None,
            )
            .await?;
        println!("Purged task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn undo(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (result, _): (UndoResult, _) = client.request_json("POST", "/undo", rc, None, &[]).await?;
    println!("Undid {}.", result.reverted.command);
    for task in &result.tasks {
        println!("  Restored task {} '{}'.", task.id, task.description);
    }
    Ok(())
}

async fn stats(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (stats, _): (StatsResponse, _) =
        client.request_json("GET", "/stats", rc, None, &[]).await?;
    println!("Total: {}", stats.total);
    println!("Pending: {}", stats.pending);
    println!("Waiting: {}", stats.waiting);
    println!("Completed: {}", stats.completed);
    println!("Deleted: {}", stats.deleted);
    println!("Recurring: {}", stats.recurring);
    println!("Overdue: {}", stats.overdue);
    println!("Due today: {}", stats.due_today);
    println!("Completed today: {}", stats.completed_today);
    println!("Completed in last 7 days: {}", stats.completed_week);
    if let Some(oldest) = stats.oldest_pending {
        println!("Oldest pending entry: {oldest}");
    }
    if let Some(newest) = stats.newest_pending {
        println!("Newest pending entry: {newest}");
    }
    Ok(())
}

fn print_buckets(title: &str, buckets: &[taskpacifist_api::SummaryBucket]) {
    if buckets.is_empty() {
        return;
    }
    println!("{title}:");
    let headers = vec![title.to_string(), "Tasks".to_string()];
    let rows: Vec<Vec<String>> = buckets
        .iter()
        .map(|bucket| vec![bucket.name.clone(), bucket.count.to_string()])
        .collect();
    print!("{}", render::render_rows(&headers, &rows, &[false, true]));
}

async fn summary(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (summary, _): (SummaryResponse, _) = client
        .request_json("GET", "/summary", rc, None, &[])
        .await?;
    println!("Total: {}", summary.total);
    println!("Pending: {}", summary.pending);
    println!("Completed: {}", summary.completed);
    print_buckets("Project", &summary.projects);
    print_buckets("Priority", &summary.priorities);
    print_buckets("Tag", &summary.tags);
    Ok(())
}

fn month_name(month: u32) -> &'static str {
    const NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    NAMES
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("")
}

fn month_short(month: u32) -> &'static str {
    const NAMES: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    NAMES
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("")
}

fn parse_bucket_date(period: &str, key: &str) -> Option<(i32, u32, u32)> {
    let parts: Vec<&str> = key.split('-').collect();
    match period {
        "daily" | "weekly" => {
            if parts.len() != 3 {
                return None;
            }
            Some((
                parts[0].parse().ok()?,
                parts[1].parse().ok()?,
                parts[2].parse().ok()?,
            ))
        }
        "monthly" => {
            if parts.len() != 2 {
                return None;
            }
            Some((parts[0].parse().ok()?, parts[1].parse().ok()?, 1))
        }
        "annual" => Some((parts.first()?.parse().ok()?, 1, 1)),
        _ => None,
    }
}

fn history_date_cells(
    period: &str,
    year: i32,
    month: u32,
    day: u32,
    last_year: &mut Option<i32>,
    last_month: &mut Option<u32>,
) -> Vec<String> {
    let year_changed = *last_year != Some(year);
    let month_changed = year_changed || *last_month != Some(month);
    *last_year = Some(year);
    *last_month = Some(month);
    match period {
        "daily" | "weekly" => vec![
            if year_changed {
                year.to_string()
            } else {
                String::new()
            },
            if month_changed {
                month_name(month).to_string()
            } else {
                String::new()
            },
            day.to_string(),
        ],
        "monthly" => vec![
            if year_changed {
                year.to_string()
            } else {
                String::new()
            },
            month_name(month).to_string(),
        ],
        _ => vec![year.to_string()],
    }
}

fn history_headers(period: &str) -> Vec<String> {
    let mut headers = match period {
        "daily" | "weekly" => vec!["Year", "Month", "Day"],
        "monthly" => vec!["Year", "Month"],
        _ => vec!["Year"],
    }
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    headers.extend(
        ["Added", "Completed", "Deleted", "Net"]
            .into_iter()
            .map(str::to_string),
    );
    headers
}

fn render_history_table(period: &str, buckets: &[taskpacifist_api::HistoryBucket]) {
    if buckets.is_empty() {
        println!("No tasks.");
        return;
    }
    let headers = history_headers(period);
    let date_cols = headers.len() - 4;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut last_year = None;
    let mut last_month = None;
    let mut total_added = 0i64;
    let mut total_completed = 0i64;
    let mut total_deleted = 0i64;
    let mut total_net = 0i64;
    for bucket in buckets {
        let Some((year, month, day)) = parse_bucket_date(period, &bucket.period) else {
            continue;
        };
        let mut row = history_date_cells(period, year, month, day, &mut last_year, &mut last_month);
        row.push(bucket.added.to_string());
        row.push(bucket.completed.to_string());
        row.push(bucket.deleted.to_string());
        row.push(bucket.net.to_string());
        total_added += bucket.added;
        total_completed += bucket.completed;
        total_deleted += bucket.deleted;
        total_net += bucket.net;
        rows.push(row);
    }
    if rows.is_empty() {
        println!("No tasks.");
        return;
    }
    let count = rows.len() as i64;
    rows.push(vec![String::new(); headers.len()]);
    let mut average = vec![String::new(); headers.len()];
    average[date_cols - 1] = "Average".to_string();
    average[date_cols] = (total_added / count).to_string();
    average[date_cols + 1] = (total_completed / count).to_string();
    average[date_cols + 2] = (total_deleted / count).to_string();
    average[date_cols + 3] = (total_net / count).to_string();
    rows.push(average);
    let mut right_align = vec![false; headers.len()];
    for flag in right_align.iter_mut().skip(date_cols) {
        *flag = true;
    }
    if matches!(period, "daily" | "weekly") {
        right_align[2] = true;
    }
    print!("{}", render::render_rows(&headers, &rows, &right_align));
}

fn render_ghistory(
    period: &str,
    buckets: &[taskpacifist_api::HistoryBucket],
    config: &std::collections::BTreeMap<String, String>,
) {
    if buckets.is_empty() {
        println!("No tasks.");
        return;
    }
    let width = config
        .get("defaultwidth")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(80);
    let label_width = match period {
        "daily" | "weekly" => 19,
        "monthly" => 15,
        _ => 5,
    };
    let bar_width = width.saturating_sub(label_width).max(10);
    let max_added = buckets.iter().map(|b| b.added).max().unwrap_or(0);
    let max_removed = buckets
        .iter()
        .map(|b| b.completed + b.deleted)
        .max()
        .unwrap_or(0);
    let max_line = max_added + max_removed;
    let left_offset = if max_line > 0 {
        (bar_width as i64 * max_added / max_line) as usize
    } else {
        0
    };
    let headers = {
        let mut headers = match period {
            "daily" | "weekly" => vec!["Year", "Month", "Day"],
            "monthly" => vec!["Year", "Month"],
            _ => vec!["Year"],
        }
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        headers.push("Number Added/Completed/Deleted".to_string());
        headers
    };
    let mut rows = Vec::new();
    let mut last_year = None;
    let mut last_month = None;
    for bucket in buckets {
        let Some((year, month, day)) = parse_bucket_date(period, &bucket.period) else {
            continue;
        };
        let mut row = history_date_cells(period, year, month, day, &mut last_year, &mut last_month);
        let bar = if max_line > 0 {
            let added_bar = (bar_width as i64 * bucket.added / max_line) as usize;
            let completed_bar = (bar_width as i64 * bucket.completed / max_line) as usize;
            let deleted_bar = (bar_width as i64 * bucket.deleted / max_line) as usize;
            let mut bar = " ".repeat(left_offset.saturating_sub(added_bar));
            bar.push_str(&"+".repeat(added_bar));
            bar.push_str(&"X".repeat(completed_bar));
            bar.push_str(&"-".repeat(deleted_bar));
            bar
        } else {
            String::new()
        };
        row.push(bar);
        rows.push(row);
    }
    if rows.is_empty() {
        println!("No tasks.");
        return;
    }
    let right_align = vec![false; headers.len()];
    print!("{}", render::render_rows(&headers, &rows, &right_align));
    println!();
    println!("Legend: + Added, X Completed, - Deleted");
}

async fn history(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
    period: &str,
    graphical: bool,
) -> Result<(), CliError> {
    let mut query = rc.to_vec();
    query.push(("period", period.to_string()));
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    if !filter.is_empty() {
        query.push(("filter", filter));
    }
    let (history, _): (HistoryResponse, _) = client
        .request_json("GET", "/history", &query, None, &[])
        .await?;
    if graphical {
        let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
        render_ghistory(period, &history.buckets, &config.values);
    } else {
        render_history_table(period, &history.buckets);
    }
    Ok(())
}

fn week_start_for(date: chrono::NaiveDate, weekstart: &str) -> chrono::NaiveDate {
    use chrono::Datelike;
    let offset = if weekstart.eq_ignore_ascii_case("monday") {
        date.weekday().num_days_from_monday() as i64
    } else {
        date.weekday().num_days_from_sunday() as i64
    };
    date - chrono::Duration::days(offset)
}

async fn fetch_calendar_month(
    client: &ApiClient,
    year: i32,
    month: u32,
    rc: &[(&str, String)],
) -> Result<CalendarResponse, CliError> {
    let mut query = rc.to_vec();
    query.push(("month", format!("{year:04}-{month:02}")));
    let (calendar, _): (CalendarResponse, _) = client
        .request_json("GET", "/calendar", &query, None, &[])
        .await?;
    Ok(calendar)
}

async fn render_calendar(
    client: &ApiClient,
    start_year: i32,
    start_month: u32,
    months_to_display: u32,
    months_per_line: usize,
    weekstart: &str,
    show_week_numbers: bool,
    config: &std::collections::BTreeMap<String, String>,
) -> Result<(), CliError> {
    use chrono::{Datelike, Duration, NaiveDate, Weekday};
    let months_per_line = months_per_line.max(1) as u32;
    let mut entries: Vec<(i32, u32, std::collections::HashMap<NaiveDate, CalendarDay>)> =
        Vec::new();
    let mut year = start_year;
    let mut month = start_month;
    for _ in 0..months_to_display {
        let response = fetch_calendar_month(client, year, month, &[]).await?;
        let mut map = std::collections::HashMap::new();
        for day in response.days {
            if let Ok(date) = NaiveDate::parse_from_str(&day.date, "%Y-%m-%d") {
                map.insert(date, day);
            }
        }
        entries.push((year, month, map));
        month += 1;
        if month > 12 {
            month = 1;
            year += 1;
        }
    }
    let monday_start = weekstart.eq_ignore_ascii_case("monday");
    let weekdays: Vec<&str> = if monday_start {
        vec!["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
    } else {
        vec!["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
    };
    for chunk in entries.chunks(months_per_line as usize) {
        let mut titles = Vec::new();
        let mut headers = Vec::new();
        let mut separators = Vec::new();
        let mut month_lines: Vec<Vec<String>> = Vec::new();
        for (year, month, days) in chunk {
            let title = format!("{} {}", month_name(*month), year);
            let width = 26usize;
            let left = width.saturating_sub(title.len()) / 2;
            titles.push(format!("{}{}", " ".repeat(left), title));
            let mut header = if show_week_numbers {
                "    ".to_string()
            } else {
                String::new()
            };
            for name in &weekdays {
                header.push_str(&format!(" {name}"));
            }
            headers.push(header);
            let mut sep = if show_week_numbers {
                "----".to_string()
            } else {
                String::new()
            };
            for _ in 0..7 {
                sep.push_str(" --");
            }
            separators.push(sep);
            let first = NaiveDate::from_ymd_opt(*year, *month, 1)
                .ok_or_else(|| CliError::new("invalid calendar month"))?;
            let next_month = if *month == 12 {
                NaiveDate::from_ymd_opt(*year + 1, 1, 1)
            } else {
                NaiveDate::from_ymd_opt(*year, *month + 1, 1)
            }
            .ok_or_else(|| CliError::new("invalid calendar month"))?;
            let last = next_month - Duration::days(1);
            let mut cursor = week_start_for(first, weekstart);
            let mut lines = Vec::new();
            while cursor <= last {
                let mut line = if show_week_numbers {
                    let week = cursor.iso_week().week();
                    render::colorize_named(
                        config,
                        "color.calendar.weeknumber",
                        &format!("{week:>4}"),
                    )
                } else {
                    String::new()
                };
                let today = chrono::Local::now().date_naive();
                for offset in 0..7 {
                    let date = cursor + Duration::days(offset);
                    if date.year() == *year && date.month() == *month {
                        let cell = format!("{:>3}", date.day());
                        let due = days.get(&date).map(|d| d.due).unwrap_or(0);
                        let key = if due > 0 {
                            if date == today {
                                Some("color.calendar.due.today")
                            } else if date < today {
                                Some("color.calendar.overdue")
                            } else {
                                Some("color.calendar.due")
                            }
                        } else if date == today {
                            Some("color.calendar.today")
                        } else if matches!(date.weekday(), Weekday::Sat | Weekday::Sun) {
                            Some("color.calendar.weekend")
                        } else {
                            None
                        };
                        match key {
                            Some(key) => line.push_str(&render::colorize_named(config, key, &cell)),
                            None => line.push_str(&cell),
                        }
                    } else {
                        line.push_str("   ");
                    }
                }
                lines.push(line);
                cursor += Duration::days(7);
            }
            month_lines.push(lines);
        }
        let max_lines = month_lines.iter().map(Vec::len).max().unwrap_or(0);
        let mut out_lines = Vec::new();
        out_lines.push(
            titles
                .iter()
                .map(|t| format!("{t:<26}"))
                .collect::<String>()
                .trim_end()
                .to_string(),
        );
        out_lines.push(
            headers
                .iter()
                .map(|t| format!("{t:<26}"))
                .collect::<String>()
                .trim_end()
                .to_string(),
        );
        out_lines.push(
            separators
                .iter()
                .map(|t| format!("{t:<26}"))
                .collect::<String>()
                .trim_end()
                .to_string(),
        );
        for row in 0..max_lines {
            let mut line = String::new();
            for lines in &month_lines {
                let cell = lines.get(row).map(String::as_str).unwrap_or("");
                line.push_str(&format!("{cell:<26}"));
            }
            out_lines.push(line.trim_end().to_string());
        }
        println!();
        for line in out_lines {
            println!("{line}");
        }
    }
    Ok(())
}

struct CalendarArgs {
    year: i32,
    month: u32,
    whole_year: bool,
    year_given: bool,
    month_given: bool,
    due: bool,
}

fn parse_calendar_args(args: &[String]) -> Result<Option<CalendarArgs>, CliError> {
    let mut month: Option<u32> = None;
    let mut year: Option<i32> = None;
    let mut whole_year = false;
    let mut due = false;
    for arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower == "y" {
            whole_year = true;
        } else if lower == "due" {
            due = true;
        } else if arg.chars().all(|c| c.is_ascii_digit()) && arg.len() == 4 {
            year =
                Some(arg.parse::<i32>().map_err(|_| {
                    CliError::new(format!("Argument '{arg}' is not a valid year."))
                })?);
        } else if arg.chars().all(|c| c.is_ascii_digit()) && arg.len() <= 2 {
            let parsed = arg
                .parse::<u32>()
                .map_err(|_| CliError::new(format!("Argument '{arg}' is not a valid month.")))?;
            if !(1..=12).contains(&parsed) {
                return Err(CliError::new(format!(
                    "Argument '{arg}' is not a valid month."
                )));
            }
            month = Some(parsed);
        } else if let Some(index) = (1..=12).find(|m| {
            month_name(*m).eq_ignore_ascii_case(&lower)
                || month_name(*m).to_ascii_lowercase().starts_with(&lower)
                || month_short(*m).eq_ignore_ascii_case(&lower)
        }) {
            month = Some(index);
        } else {
            return Err(CliError::new(format!(
                "Could not recognize argument '{arg}'."
            )));
        }
    }
    if month.is_none() && year.is_none() && !due && !whole_year {
        return Ok(None);
    }
    let year_given = year.is_some();
    let month_given = month.is_some();
    Ok(Some(CalendarArgs {
        year: year.unwrap_or(2026),
        month: month.unwrap_or(1),
        whole_year,
        year_given,
        month_given,
        due,
    }))
}

async fn calendar(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    use chrono::Datelike;
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let width = config
        .values
        .get("defaultwidth")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(80);
    let preferred = config
        .values
        .get("calendar.monthsperline")
        .or_else(|| config.values.get("monthsperline"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let fit = (width / 26).max(1);
    let months_per_line = if preferred > 0 && preferred < fit {
        preferred
    } else {
        fit
    };
    let weekstart = config
        .values
        .get("weekstart")
        .cloned()
        .unwrap_or_else(|| "sunday".to_string());
    let show_week_numbers = config
        .values
        .get("displayweeknumber")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(true);
    let parsed_args = parse_calendar_args(&parsed.command_args)?;

    let (mut year, mut month) = match &parsed_args {
        Some(args) if args.due => {
            let tasks = fetch_all_tasks(client, rc).await?;
            let earliest = tasks
                .iter()
                .filter(|task| matches!(task.status, Status::Pending | Status::Waiting))
                .filter_map(|task| task.due.as_deref())
                .filter_map(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .min();
            match earliest {
                Some(dt) => (dt.year(), dt.month()),
                None => {
                    let now = chrono::Local::now();
                    (now.year(), now.month())
                }
            }
        }
        Some(args) => (args.year, args.month),
        None => {
            let now = chrono::Local::now();
            (now.year(), now.month())
        }
    };
    let whole_year = parsed_args
        .as_ref()
        .is_some_and(|a| a.whole_year || (a.year_given && !a.month_given));
    let months_to_display = if whole_year {
        12
    } else {
        months_per_line as u32
    };
    use std::io::IsTerminal;
    let interactive = parsed.command_args.is_empty()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    if interactive {
        use std::io::Write;
        loop {
            print!("\x1b[2J\x1b[H");
            render_calendar(
                client,
                year,
                month,
                months_to_display,
                months_per_line,
                &weekstart,
                show_week_numbers,
                &config.values,
            )
            .await?;
            println!();
            print!("[n]ext  [p]revious  [t]oday  [q]uit: ");
            let _ = std::io::stdout().flush();
            let mut input = String::new();
            if std::io::stdin().read_line(&mut input).unwrap_or(0) == 0 {
                break;
            }
            match input.trim().to_ascii_lowercase().as_str() {
                "n" => {
                    month += months_per_line as u32;
                    while month > 12 {
                        month -= 12;
                        year += 1;
                    }
                }
                "p" => {
                    let step = months_per_line as u32;
                    if month <= step {
                        month = month + 12 - step;
                        year -= 1;
                    } else {
                        month -= step;
                    }
                }
                "t" => {
                    let now = chrono::Local::now();
                    year = now.year();
                    month = now.month();
                }
                "q" | "" => break,
                _ => {}
            }
        }
        return Ok(());
    }
    render_calendar(
        client,
        year,
        month,
        months_to_display,
        months_per_line,
        &weekstart,
        show_week_numbers,
        &config.values,
    )
    .await
}

async fn timesheet(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (timesheet, _): (TimesheetResponse, _) = client
        .request_json("GET", "/timesheet", rc, None, &[])
        .await?;
    if timesheet.days.is_empty() {
        println!("No completed tasks.");
        return Ok(());
    }
    for day in timesheet.days {
        println!("{}:", day.date);
        for entry in day.entries {
            match entry.project {
                Some(project) => println!("  {} {} [{}]", entry.id, entry.description, project),
                None => println!("  {} {}", entry.id, entry.description),
            }
        }
    }
    Ok(())
}

fn burndown_size(value: i64) -> i64 {
    let value = value.max(0);
    let round_up_to = |n: i64, target: i64| -> i64 {
        if target <= 0 {
            return n;
        }
        n + target - (n % target)
    };
    if value < 20 {
        round_up_to(value, 2).max(2)
    } else if value < 50 {
        round_up_to(value, 10)
    } else if value < 100 {
        round_up_to(value, 20)
    } else {
        let mut half = 500i64;
        let mut full = 1000i64;
        for _ in 2..10 {
            if value < half {
                return round_up_to(value, (half / 10).max(1));
            }
            if value < full {
                return round_up_to(value, (full / 10).max(1));
            }
            half *= 10;
            full *= 10;
        }
        i64::MAX
    }
}

fn burndown_minor_label(period: &str, date: &str) -> String {
    match period {
        "daily" => date
            .split('-')
            .nth(2)
            .and_then(|s| s.parse::<u32>().ok())
            .map(|day| format!("{day:02}"))
            .unwrap_or_default(),
        "weekly" => chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map(|d| {
                use chrono::Datelike;
                format!("{:02}", d.iso_week().week())
            })
            .unwrap_or_default(),
        "monthly" => date
            .split('-')
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
            .map(|month| format!("{month:02}"))
            .unwrap_or_default(),
        "annual" => date.chars().skip(2).take(2).collect(),
        _ => String::new(),
    }
}

fn burndown_major_label(period: &str, date: &str) -> String {
    match period {
        "daily" => date
            .split('-')
            .nth(1)
            .and_then(|s| s.parse::<u32>().ok())
            .map(|month| month_short(month).to_string())
            .unwrap_or_default(),
        "weekly" | "monthly" => date
            .split('-')
            .next()
            .map(str::to_string)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn render_burndown(
    period: &str,
    points: &[taskpacifist_api::BurndownPoint],
    config: &std::collections::BTreeMap<String, String>,
) {
    let width = config
        .get("defaultwidth")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(80);
    let height = config
        .get("defaultheight")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(24);
    let graph_height = height.saturating_sub(8).max(5);
    let max_value = points
        .iter()
        .map(|p| p.pending + p.started + p.completed)
        .max()
        .unwrap_or(0);
    let y_high = burndown_size(max_value);
    let max_label = y_high.to_string().len();
    let fit_bars = ((width as i64 - max_label as i64 - 14) / 3).max(1) as usize;
    let points = if points.len() > fit_bars {
        &points[points.len() - fit_bars..]
    } else {
        points
    };
    let bars = points.len().max(1);
    let plot_width = bars * 3;
    let prefix_width = max_label + 3;
    let plot_area_width = width.saturating_sub(prefix_width).max(plot_width);
    let total_width = prefix_width + plot_width;
    let title = format!(
        "{} Burndown",
        match period {
            "daily" => "Daily",
            "weekly" => "Weekly",
            "monthly" => "Monthly",
            _ => "Annual",
        }
    );
    let leading = total_width.saturating_sub(title.len()) / 2;
    println!("{}{}", " ".repeat(leading), title);
    let mut plot: Vec<Vec<char>> = vec![vec![' '; plot_area_width]; graph_height];
    for (idx, point) in points.iter().enumerate() {
        let total = point.pending + point.started + point.completed;
        let pending_h = ((point.pending * graph_height as i64) / y_high.max(1)).max(0) as usize;
        let started_h = (((point.pending + point.started) * graph_height as i64) / y_high.max(1))
            .max(0) as usize;
        let done_h = ((total * graph_height as i64) / y_high.max(1)).max(0) as usize;
        let pending_h = pending_h.min(graph_height);
        let started_h = started_h.min(graph_height);
        let done_h = done_h.min(graph_height);
        let col = idx * 3;
        for level in 0..done_h {
            let row = graph_height - 1 - level;
            let marker = if level < pending_h {
                'X'
            } else if level < started_h {
                '+'
            } else {
                '.'
            };
            if col + 1 < plot_area_width {
                plot[row][col] = ' ';
                plot[row][col + 1] = marker;
            }
        }
    }
    let legend_row = graph_height / 2;
    let legend_col = plot_area_width.saturating_sub(10);
    let legends = [
        (legend_row.saturating_sub(1), ". Done   "),
        (legend_row, "+ Started"),
        (legend_row + 1, "X Pending"),
    ];
    for (row, text) in legends {
        if row < graph_height && legend_col + 10 <= plot_area_width {
            for (offset, ch) in text.chars().enumerate() {
                if legend_col + offset < plot_area_width {
                    plot[row][legend_col + offset] = ch;
                }
            }
        }
    }
    for row in 0..graph_height {
        let label = if row == 0 {
            y_high.to_string()
        } else if row == graph_height / 2 {
            (y_high / 2).to_string()
        } else {
            String::new()
        };
        let plot_line: String = plot[row].iter().collect();
        println!(
            "{:>width$} | {}",
            label,
            plot_line.trim_end(),
            width = max_label
        );
    }
    let axis_width = (width.saturating_sub(max_label + 14)).max(plot_width);
    println!(
        "{:>width$} +{}",
        "0",
        "-".repeat(axis_width),
        width = max_label
    );
    let mut minor_line: Vec<char> = vec![' '; plot_width + 2];
    let mut major_line: Vec<char> = vec![' '; plot_width + 2];
    let mut last_major = String::new();
    for (idx, point) in points.iter().enumerate() {
        let col = idx * 3;
        let minor = burndown_minor_label(period, &point.date);
        for (offset, ch) in minor.chars().enumerate() {
            if col + offset < minor_line.len() {
                minor_line[col + offset] = ch;
            }
        }
        let major = burndown_major_label(period, &point.date);
        if !major.is_empty() && major != last_major {
            for (offset, ch) in major.chars().enumerate() {
                if col + offset < major_line.len() {
                    major_line[col + offset] = ch;
                }
            }
            last_major = major;
        }
    }
    println!(
        "{}{}",
        " ".repeat(prefix_width),
        minor_line.iter().collect::<String>().trim_end()
    );
    let major_text: String = major_line.iter().collect();
    if !major_text.trim().is_empty() {
        println!("{}{}", " ".repeat(prefix_width), major_text.trim_end());
    }
    println!();
    println!("  Net Fix Rate:         -");
    println!("  Estimated completion: No convergence");
}

async fn burndown(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
    period: &str,
) -> Result<(), CliError> {
    let mut query = rc.to_vec();
    query.push(("period", period.to_string()));
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    if !filter.is_empty() {
        query.push(("filter", filter));
    }
    let (burndown, _): (BurndownResponse, _) = client
        .request_json("GET", "/burndown", &query, None, &[])
        .await?;
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    render_burndown(period, &burndown.points, &config.values);
    Ok(())
}

async fn edit(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    if tasks.len() != 1 {
        return Err(CliError::new(format!(
            "edit requires exactly one matching task, got {}",
            tasks.len()
        )));
    }
    let task = &tasks[0];
    let path = std::env::temp_dir().join(format!(
        "taskpacifist-edit-{}-{}.txt",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::write(&path, &task.description)?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status()?;
    let new_description = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    if !status.success() {
        return Err(CliError::new("editor exited with a non-zero status"));
    }
    let new_description = new_description.trim().to_string();
    if new_description.is_empty() {
        return Err(CliError::new("description must not be empty"));
    }
    if new_description == task.description {
        println!("No changes.");
        return Ok(());
    }
    let body = json!({"set": {"description": new_description}});
    let headers = vec![("if-match", etag(task))];
    let _: (Task, _) = client
        .request_json(
            "PATCH",
            &format!("/tasks/{}", task.uuid),
            rc,
            Some(&body),
            &headers,
        )
        .await?;
    println!("Modified task {}.", task.id);
    Ok(())
}

fn run_calc(parsed: &ParsedArgs) -> Result<(), CliError> {
    let expression = parsed.command_args.join(" ");
    if expression.trim().is_empty() {
        return Err(CliError::new("calc requires an expression"));
    }
    match calc::evaluate(&expression) {
        Ok(value) => {
            println!("{value}");
            Ok(())
        }
        Err(message) => Err(CliError::new(message)),
    }
}

fn run_exec(parsed: &ParsedArgs) -> Result<(), CliError> {
    let Some((program, args)) = parsed.command_args.split_first() else {
        return Err(CliError::new("exec requires a command"));
    };
    let status = std::process::Command::new(program).args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        let code = status.code().unwrap_or(1);
        Err(CliError::new(format!("command exited with status {code}")))
    }
}

async fn append_prepend(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
    prepend: bool,
) -> Result<(), CliError> {
    let text = parsed.command_args.join(" ");
    if text.trim().is_empty() {
        return Err(CliError::new("text is required"));
    }
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let mode = recurrence_mode(client, rc).await?;
    let verb = if prepend { "Prepending" } else { "Appending" };
    let past = if prepend { "Prepended" } else { "Appended" };
    let question = if prepend {
        "This is a recurring task.  Do you want to prepend to all pending recurrences of this same task?"
    } else {
        "This is a recurring task.  Do you want to append to all pending recurrences of this same task?"
    };
    let mut count = 0usize;
    for task in &tasks {
        let new_description = if prepend {
            format!("{} {}", text, task.description)
        } else {
            format!("{} {}", task.description, text)
        };
        let body = if prepend {
            json!({"prependDescription": text})
        } else {
            json!({"appendDescription": text})
        };
        let decision = recurrence_decision(mode, task.parent.is_some(), question)?;
        let headers = headers_with_recurrence(task, decision);
        let _: (Task, _) = client
            .request_json(
                "PATCH",
                &format!("/tasks/{}", task.uuid),
                rc,
                Some(&body),
                &headers,
            )
            .await?;
        println!("{verb} to task {} '{}'.", task.id, new_description);
        count += 1;
    }
    println!(
        "{past} {}.",
        if count == 1 {
            "1 task".to_string()
        } else {
            format!("{count} tasks")
        }
    );
    Ok(())
}

async fn resolve_dependency_uuids(
    client: &ApiClient,
    depends: &[String],
    rc: &[(&str, String)],
) -> Result<Vec<String>, CliError> {
    if depends.is_empty() {
        return Ok(Vec::new());
    }
    let tasks = fetch_all_tasks(client, rc).await?;
    let mut by_id = std::collections::HashMap::new();
    let mut by_uuid = std::collections::HashSet::new();
    for task in &tasks {
        by_id.insert(task.id.to_string(), task.uuid.clone());
        by_uuid.insert(task.uuid.clone());
    }
    let mut out = Vec::new();
    for dep in depends {
        if let Some(uuid) = by_id.get(dep) {
            out.push(uuid.clone());
        } else if by_uuid.contains(dep) {
            out.push(dep.clone());
        } else if dep.contains('-') {
            out.push(dep.clone());
        } else {
            return Err(CliError::new(format!("No task matches '{dep}'.")));
        }
    }
    Ok(out)
}

async fn log_task(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let spec = parse_task_spec(&parsed.command_args);
    if spec.attributes.contains_key("recur") {
        return Err(CliError::new("You cannot log recurring tasks."));
    }
    if spec.attributes.contains_key("wait") {
        return Err(CliError::new("You cannot log waiting tasks."));
    }
    let mut body = task_spec_payload(&spec)?;
    let depends = resolve_dependency_uuids(client, &spec.depends_add, rc).await?;
    if !depends.is_empty() {
        body.insert("depends".into(), json!(depends));
    }
    body.insert("status".into(), Value::String("completed".into()));
    body.insert("entry".into(), Value::String("now".into()));
    body.insert("end".into(), Value::String("now".into()));
    body.remove("recur");
    body.remove("rtype");
    let payload = Value::Array(vec![Value::Object(body)]);
    let (result, _): (ImportResult, _) = client
        .request_json("POST", "/import", rc, Some(&payload), &[])
        .await?;
    let uuid = result
        .tasks
        .first()
        .map(|task| task.uuid.clone())
        .unwrap_or_default();
    println!("Logged task {uuid}.");
    Ok(())
}

fn compress_ids(ids: &[i64]) -> String {
    let mut ids: Vec<i64> = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut parts = Vec::new();
    let mut i = 0usize;
    while i < ids.len() {
        let start = ids[i];
        let mut end = start;
        while i + 1 < ids.len() && ids[i + 1] == end + 1 {
            i += 1;
            end = ids[i];
        }
        if start == end {
            parts.push(start.to_string());
        } else {
            parts.push(format!("{start}-{end}"));
        }
        i += 1;
    }
    parts.join(" ")
}

async fn ids(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let tasks = fetch_filtered_tasks(client, &filter, rc).await?;
    let ids: Vec<i64> = tasks
        .into_iter()
        .filter(|task| task.id > 0 && !matches!(task.status, Status::Completed | Status::Deleted))
        .map(|task| task.id)
        .collect();
    println!("{}", compress_ids(&ids));
    Ok(())
}

async fn uuids(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let tasks = fetch_filtered_tasks(client, &filter, rc).await?;
    let mut uuids: Vec<String> = tasks.into_iter().map(|task| task.uuid).collect();
    uuids.sort();
    println!("{}", uuids.join(" "));
    Ok(())
}

struct StaticReport {
    name: &'static str,
    description: &'static str,
}

const STATIC_REPORTS: &[StaticReport] = &[
    StaticReport {
        name: "burndown.annual",
        description: "Shows a graphical burndown chart, by annual",
    },
    StaticReport {
        name: "burndown.daily",
        description: "Shows a graphical burndown chart, by daily",
    },
    StaticReport {
        name: "burndown.monthly",
        description: "Shows a graphical burndown chart, by monthly",
    },
    StaticReport {
        name: "burndown.weekly",
        description: "Shows a graphical burndown chart, by weekly",
    },
    StaticReport {
        name: "ghistory.annual",
        description: "Shows a graphical report of task history, by year",
    },
    StaticReport {
        name: "ghistory.monthly",
        description: "Shows a graphical report of task history, by month",
    },
    StaticReport {
        name: "history.annual",
        description: "Shows a report of task history, by year",
    },
    StaticReport {
        name: "history.monthly",
        description: "Shows a report of task history, by month",
    },
    StaticReport {
        name: "information",
        description: "Shows all data and metadata",
    },
    StaticReport {
        name: "projects",
        description: "Shows all project names used",
    },
    StaticReport {
        name: "summary",
        description: "Shows a report of task status by project",
    },
    StaticReport {
        name: "tags",
        description: "Shows a list of all tags used",
    },
];

async fn reports(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (result, _): (ReportsResponse, _) = client
        .request_json("GET", "/reports", rc, None, &[])
        .await?;
    let mut entries: std::collections::BTreeMap<String, String> = result
        .reports
        .into_iter()
        .map(|report| (report.name, report.description.unwrap_or_default()))
        .collect();
    for report in STATIC_REPORTS {
        entries
            .entry(report.name.to_string())
            .or_insert_with(|| report.description.to_string());
    }
    let headers = vec!["Report".to_string(), "Description".to_string()];
    let rows: Vec<Vec<String>> = entries
        .into_iter()
        .map(|(name, description)| vec![name, description])
        .collect();
    print!("{}", render::render_rows(&headers, &rows, &[false, false]));
    println!();
    println!("{} reports", rows.len());
    Ok(())
}

struct ColumnDoc {
    name: &'static str,
    kind: &'static str,
    modifiable: &'static str,
    formats: &'static [(&'static str, &'static str)],
}

const DATE_FORMATS: &[(&str, &str)] = &[
    ("formatted", "2026-01-01"),
    ("julian", "2461041.50000"),
    ("epoch", "1767225600"),
    ("iso", "20260101T000000Z"),
    ("age", "2min"),
    ("relative", "-2min"),
    ("remaining", ""),
    ("countdown", "0:02:05"),
];
const DATE_ACTIVE_FORMATS: &[(&str, &str)] = &[
    ("formatted", "2026-01-01"),
    ("julian", "2461041.50000"),
    ("epoch", "1767225600"),
    ("iso", "20260101T000000Z"),
    ("age", "2min"),
    ("relative", "-2min"),
    ("remaining", ""),
    ("countdown", "0:02:05"),
    ("active", "*"),
];

const COLUMN_DOCS: &[ColumnDoc] = &[
    ColumnDoc {
        name: "depends",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[("list", "1 2 10"), ("count", "[3]"), ("indicator", "D")],
    },
    ColumnDoc {
        name: "description",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[
            ("combined", "Description"),
            ("desc", "Description"),
            ("oneline", "Description"),
            ("truncated", "Descript..."),
            ("count", "Description [2]"),
            ("truncated_count", "Descript... [2]"),
        ],
    },
    ColumnDoc {
        name: "due",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "end",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "entry",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "id",
        kind: "numeric",
        modifiable: "Read Only",
        formats: &[("number", "123")],
    },
    ColumnDoc {
        name: "imask",
        kind: "numeric",
        modifiable: "Read Only",
        formats: &[("number", "12")],
    },
    ColumnDoc {
        name: "mask",
        kind: "string",
        modifiable: "Read Only",
        formats: &[("default", "++++---")],
    },
    ColumnDoc {
        name: "modified",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "parent",
        kind: "string",
        modifiable: "Read Only",
        formats: &[
            ("long", "00000000-0000-0000-0000-000000000000"),
            ("short", "00000000"),
        ],
    },
    ColumnDoc {
        name: "priority",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[("default", "H"), ("indicator", "!")],
    },
    ColumnDoc {
        name: "project",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[
            ("full", "home.garden"),
            ("parent", "home"),
            ("indented", "  home.garden"),
        ],
    },
    ColumnDoc {
        name: "recur",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[("duration", "weekly"), ("indicator", "R")],
    },
    ColumnDoc {
        name: "rtype",
        kind: "string",
        modifiable: "Read Only",
        formats: &[("default", "periodic"), ("indicator", "chained")],
    },
    ColumnDoc {
        name: "scheduled",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "start",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_ACTIVE_FORMATS,
    },
    ColumnDoc {
        name: "status",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[("long", "Pending"), ("short", "P")],
    },
    ColumnDoc {
        name: "tags",
        kind: "string",
        modifiable: "Modifiable",
        formats: &[
            ("list", "home chore next"),
            ("indicator", "+"),
            ("count", "[2]"),
        ],
    },
    ColumnDoc {
        name: "until",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
    ColumnDoc {
        name: "urgency",
        kind: "numeric",
        modifiable: "Read Only",
        formats: &[("real", "4.6"), ("integer", "4")],
    },
    ColumnDoc {
        name: "uuid",
        kind: "string",
        modifiable: "Read Only",
        formats: &[
            ("long", "00000000-0000-0000-0000-000000000000"),
            ("short", "00000000"),
        ],
    },
    ColumnDoc {
        name: "wait",
        kind: "date",
        modifiable: "Modifiable",
        formats: DATE_FORMATS,
    },
];

fn columns(parsed: &ParsedArgs) -> Result<(), CliError> {
    if parsed.command_args.len() > 1 {
        return Err(CliError::new("You can only specify one search string."));
    }
    let pattern = parsed
        .command_args
        .first()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let headers = vec![
        "Columns".to_string(),
        "Type".to_string(),
        "Modifiable".to_string(),
        "Supported Formats".to_string(),
        "Example".to_string(),
    ];
    let mut docs: Vec<&ColumnDoc> = COLUMN_DOCS
        .iter()
        .filter(|doc| doc.name.contains(&pattern))
        .collect();
    docs.sort_by_key(|doc| doc.name);
    let mut rows: Vec<Vec<String>> = Vec::new();
    for doc in docs {
        for (idx, (format, example)) in doc.formats.iter().enumerate() {
            let format_label = if idx == 0 {
                format!("{format}*")
            } else {
                format.to_string()
            };
            rows.push(vec![
                if idx == 0 {
                    doc.name.to_string()
                } else {
                    String::new()
                },
                if idx == 0 {
                    doc.kind.to_string()
                } else {
                    String::new()
                },
                if idx == 0 {
                    doc.modifiable.to_string()
                } else {
                    String::new()
                },
                format_label,
                example.to_string(),
            ]);
        }
    }
    rows.push(vec![
        "<uda>".into(),
        "<type>".into(),
        "Modifiable".into(),
        "default*".into(),
        String::new(),
    ]);
    rows.push(vec![
        String::new(),
        String::new(),
        String::new(),
        "indicator".into(),
        String::new(),
    ]);
    print!(
        "{}",
        render::render_rows(&headers, &rows, &[false, false, false, false, false])
    );
    println!();
    println!(
        "* Means default format, and therefore optional.  For example, 'due' and 'due.formatted' are equivalent."
    );
    Ok(())
}

async fn show(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    if parsed.command_args.len() > 1 {
        return Err(CliError::new(
            "You can only specify 'all' or a search string.",
        ));
    }
    let pattern = parsed
        .command_args
        .first()
        .map(String::as_str)
        .unwrap_or("");
    let pattern = if pattern == "all" { "" } else { pattern };
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let headers = vec!["Config Variable".to_string(), "Value".to_string()];
    let rows: Vec<Vec<String>> = config
        .values
        .into_iter()
        .filter(|(key, _)| key.contains(pattern))
        .map(|(key, value)| vec![key, value])
        .collect();
    print!("{}", render::render_rows(&headers, &rows, &[false, false]));
    if rows.is_empty() {
        println!("No matching configuration variables.");
    }
    Ok(())
}

async fn udas(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let mut names: Vec<String> = config
        .values
        .keys()
        .filter_map(|key| {
            let rest = key.strip_prefix("uda.")?;
            let name = rest.strip_suffix(".type")?;
            if name.contains('.') {
                None
            } else {
                Some(name.to_string())
            }
        })
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        println!("No UDAs defined.");
        return Ok(());
    }
    let tasks = fetch_all_tasks(client, rc).await?;
    let headers = vec![
        "Name".to_string(),
        "Type".to_string(),
        "Label".to_string(),
        "Allowed Values".to_string(),
        "Default".to_string(),
        "Usage Count".to_string(),
    ];
    let mut rows = Vec::new();
    for name in &names {
        let get = |attr: &str| {
            config
                .values
                .get(&format!("uda.{name}.{attr}"))
                .cloned()
                .unwrap_or_default()
        };
        let label = {
            let configured = get("label");
            if configured.is_empty() {
                name.clone()
            } else {
                configured
            }
        };
        let usage = tasks
            .iter()
            .filter(|task| {
                (name == "priority" && task.priority.is_some())
                    || task.udas.contains_key(name)
                    || task.udas.keys().any(|key| key.eq_ignore_ascii_case(name))
            })
            .count();
        rows.push(vec![
            name.clone(),
            get("type"),
            label,
            get("values"),
            get("default"),
            usage.to_string(),
        ]);
    }
    print!(
        "{}",
        render::render_rows(&headers, &rows, &[false, false, false, false, false, true])
    );
    println!();
    if rows.len() == 1 {
        println!("1 UDA defined");
    } else {
        println!("{} UDAs defined", rows.len());
    }
    Ok(())
}

async fn diagnostics(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (info, _): (Info, _) = client.request_json("GET", "/info", rc, None, &[]).await?;
    let (stats, _): (StatsResponse, _) =
        client.request_json("GET", "/stats", rc, None, &[]).await?;
    let tasks = fetch_all_tasks(client, rc).await?;
    println!("taskpacifist {}", info.server_version);
    println!("   API version: {}", info.api_version);
    println!("   Platform: {}", std::env::consts::OS);
    println!();
    println!("Configuration");
    println!("       Server: {}", client.base());
    println!("   Time zone: {}", info.time_zone);
    println!();
    println!("Statistics");
    println!("        Total: {}", stats.total);
    println!("      Pending: {}", stats.pending);
    println!("      Waiting: {}", stats.waiting);
    println!("    Completed: {}", stats.completed);
    println!("      Deleted: {}", stats.deleted);
    println!("    Recurring: {}", stats.recurring);
    println!("      Overdue: {}", stats.overdue);
    println!();
    println!("Broken references");
    let known: std::collections::HashSet<&str> =
        tasks.iter().map(|task| task.uuid.as_str()).collect();
    let mut broken = Vec::new();
    for task in &tasks {
        for dep in &task.depends {
            if !known.contains(dep.as_str()) {
                broken.push(format!(
                    "Task {} '{}' depends on missing task {}",
                    task.id, task.description, dep
                ));
            }
        }
        if let Some(parent) = &task.parent {
            if !known.contains(parent.as_str()) {
                broken.push(format!(
                    "Task {} '{}' has missing parent {}",
                    task.id, task.description, parent
                ));
            }
        }
    }
    println!("Scanned {} tasks for broken references:", tasks.len());
    if broken.is_empty() {
        println!("No broken references found");
    } else {
        for line in broken {
            println!("{line}");
        }
    }
    Ok(())
}

async fn list_aliases(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    for key in config.values.keys() {
        if let Some(name) = key.strip_prefix("alias.") {
            if !name.is_empty() {
                println!("{name}");
            }
        }
    }
    Ok(())
}

const BUILTIN_ATTRIBUTES: &[&str] = &[
    "depends",
    "description",
    "due",
    "end",
    "entry",
    "id",
    "imask",
    "iter",
    "iter_count",
    "iter_type",
    "last",
    "mask",
    "modified",
    "parent",
    "priority",
    "project",
    "recur",
    "rtype",
    "scheduled",
    "start",
    "status",
    "tags",
    "template",
    "until",
    "urgency",
    "uuid",
    "wait",
];

fn configured_udas(values: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = values
        .keys()
        .filter_map(|key| {
            let rest = key.strip_prefix("uda.")?;
            let (name, attr) = rest.rsplit_once('.')?;
            matches!(
                attr,
                "type" | "label" | "values" | "default" | "allowed" | "usage"
            )
            .then(|| name.to_string())
        })
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

fn known_attributes(values: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    let mut attrs: std::collections::BTreeSet<String> =
        BUILTIN_ATTRIBUTES.iter().map(|s| s.to_string()).collect();
    attrs.extend(configured_udas(values));
    attrs.into_iter().collect()
}

async fn list_attributes(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    for attr in known_attributes(&config.values) {
        println!("{attr}:{attr}");
    }
    Ok(())
}

fn colors_disabled_message() -> &'static str {
    "Color is currently turned off in your .taskrc file.  To enable color, remove the line 'color=off', or change the 'off' to 'on'."
}

async fn colors(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let config = &config.values;
    if !render::colors_enabled(config) {
        println!("{}", colors_disabled_message());
        return Ok(());
    }
    let legend = parsed
        .command_args
        .iter()
        .any(|word| word.to_ascii_lowercase().contains("legend"));
    if legend {
        println!("\nHere are the colors currently in use:");
        let entries: Vec<(&String, &String)> = config
            .iter()
            .filter(|(key, _)| {
                key.starts_with("color") && key.as_str() != "color" && key.as_str() != "_forcecolor"
            })
            .collect();
        let key_width = entries
            .iter()
            .map(|(k, _)| k.len())
            .max()
            .unwrap_or(5)
            .max("Color".len());
        let value_width = entries
            .iter()
            .map(|(_, v)| v.len())
            .max()
            .unwrap_or(10)
            .max("Definition".len());
        println!("{:<key_width$} {:<value_width$}", "Color", "Definition");
        for (key, value) in entries {
            let key_cell = format!("{:<key_width$}", key);
            let value_cell = format!("{:<value_width$}", value);
            let key_text = render::colorize_named(config, key, &key_cell);
            let value_text = if value.trim().is_empty() {
                value_cell
            } else {
                render::colorize_named(config, key, &value_cell)
            };
            println!("{key_text} {value_text}");
        }
        println!();
    } else if !parsed.command_args.is_empty() {
        let swatch = parsed.command_args.join(" ");
        println!("\nUse this command to see how colors are displayed by your terminal.\n");
        println!("16-color usage (supports underline, bold text, bright background):");
        println!(
            "  {}",
            render::colorize_with_spec(
                "black on bright yellow",
                "task color black on bright yellow"
            )
        );
        println!(
            "  {}",
            render::colorize_with_spec(
                "underline cyan on bright blue",
                "task color underline cyan on bright blue"
            )
        );
        println!("\n256-color usage (supports underline):");
        println!(
            "  {}",
            render::colorize_with_spec("color214 on color202", "task color color214 on color202")
        );
        println!(
            "  {}",
            render::colorize_with_spec("rgb150 on rgb020", "task color rgb150 on rgb020")
        );
        println!(
            "  {}",
            render::colorize_with_spec(
                "underline grey10 on grey3",
                "task color underline grey10 on grey3"
            )
        );
        println!(
            "  {}",
            render::colorize_with_spec("red on color173", "task color red on color173")
        );
        println!(
            "\nYour sample:\n\n  {}\n",
            render::colorize_with_spec(&swatch, &format!("task color {swatch}"))
        );
    } else {
        print_color_palette();
    }
    Ok(())
}

fn print_color_palette() {
    println!("\nBasic colors");
    let foregrounds = [
        "black", "red", "blue", "green", "magenta", "cyan", "yellow", "white",
    ];
    let mut row = String::from(" ");
    for color in foregrounds {
        row.push_str(&render::colorize_with_spec(color, &format!(" {color} ")));
        row.push(' ');
    }
    println!("{row}");
    let backgrounds = [
        ("white on black", " black "),
        ("white on red", " red "),
        ("white on blue", " blue "),
        ("black on green", " green "),
        ("black on magenta", " magenta "),
        ("black on cyan", " cyan "),
        ("black on yellow", " yellow "),
        ("black on white", " white "),
    ];
    let mut row = String::from(" ");
    for (spec, label) in backgrounds {
        row.push_str(&render::colorize_with_spec(spec, label));
        row.push(' ');
    }
    println!("{row}\n");

    println!("Effects");
    let effects = [
        ("red", " red "),
        ("bold red", " bold red "),
        ("underline on blue", " underline on blue "),
        ("black on green", " on green "),
        ("black on bright green", " on bright green "),
        ("inverse", " inverse "),
    ];
    let mut row = String::from(" ");
    for (spec, label) in effects {
        row.push_str(&render::colorize_with_spec(spec, label));
        row.push(' ');
    }
    println!("{row}\n");

    println!("color0 - color15");
    println!("  0 1 2 . . .");
    for row in 0..2 {
        let mut line = String::from("  ");
        for col in 0..8 {
            let n = row * 8 + col;
            line.push_str(&render::colorize_with_spec(&format!("on color{n}"), "  "));
        }
        println!("{line}");
    }
    println!("          . . . 15\n");

    println!("Color cube rgb000 - rgb555 (also color16 - color231)");
    for g in 0..6 {
        let mut line = format!(" {g}");
        for r in 0..6 {
            for b in 0..6 {
                line.push_str(&render::colorize_with_spec(
                    &format!("on rgb{r}{g}{b}"),
                    "  ",
                ));
            }
        }
        println!("{line}");
    }
    println!();

    println!("Gray ramp gray0 - gray23 (also color232 - color255)");
    println!("  0 1 2 . . .                             . . . 23");
    let mut line = String::from("  ");
    for n in 0..24 {
        line.push_str(&render::colorize_with_spec(&format!("on gray{n}"), "  "));
    }
    println!("{line}\n");
    println!("Try running 'task color white on red'.\n");
}

struct CommandInfo {
    name: &'static str,
    category: &'static str,
    rw: &'static str,
    id: bool,
    gc: bool,
    recur: bool,
    context: bool,
    filter: bool,
    mods: bool,
    misc: bool,
    description: &'static str,
}

const COMMAND_INFO: &[CommandInfo] = &[
    CommandInfo {
        name: "_aliases",
        category: "internal",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Generates a list of all aliases, for autocompletion purposes",
    },
    CommandInfo {
        name: "_get",
        category: "internal",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "DOM accessor",
    },
    CommandInfo {
        name: "_unique",
        category: "internal",
        rw: "RO",
        id: true,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: true,
        description: "Generates lists of unique attribute values",
    },
    CommandInfo {
        name: "_urgency",
        category: "internal",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Displays the urgency measure of a task",
    },
    CommandInfo {
        name: "_zshattributes",
        category: "internal",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Generates a list of all attributes, for zsh autocompletion purposes",
    },
    CommandInfo {
        name: "active",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks that are currently active",
    },
    CommandInfo {
        name: "add",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: false,
        mods: true,
        misc: false,
        description: "Adds a new task",
    },
    CommandInfo {
        name: "aliases",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Generates a list of all aliases",
    },
    CommandInfo {
        name: "all",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks",
    },
    CommandInfo {
        name: "annotate",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Adds an annotation to an existing task",
    },
    CommandInfo {
        name: "append",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Appends text to an existing task description",
    },
    CommandInfo {
        name: "attributes",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Generates a list of all attributes",
    },
    CommandInfo {
        name: "blocked",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows tasks that are blocked",
    },
    CommandInfo {
        name: "blocking",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows tasks that are blocking others",
    },
    CommandInfo {
        name: "burndown.annual",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows an annual burndown chart",
    },
    CommandInfo {
        name: "burndown.daily",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a daily burndown chart",
    },
    CommandInfo {
        name: "burndown.monthly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a monthly burndown chart",
    },
    CommandInfo {
        name: "burndown.weekly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a weekly burndown chart",
    },
    CommandInfo {
        name: "calc",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Calculator",
    },
    CommandInfo {
        name: "calendar",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: false,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Shows a calendar",
    },
    CommandInfo {
        name: "color",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "All colors, a sample, or a legend",
    },
    CommandInfo {
        name: "colors",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "All colors, a sample, or a legend",
    },
    CommandInfo {
        name: "columns",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Displays column metadata",
    },
    CommandInfo {
        name: "commands",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Generates a list of all commands, with behavior details",
    },
    CommandInfo {
        name: "completed",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all completed tasks",
    },
    CommandInfo {
        name: "config",
        category: "config",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Change settings in the task configuration",
    },
    CommandInfo {
        name: "context",
        category: "context",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Set and define contexts",
    },
    CommandInfo {
        name: "count",
        category: "report",
        rw: "RO",
        id: false,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Counts matching tasks",
    },
    CommandInfo {
        name: "custom",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Runs a configured custom report",
    },
    CommandInfo {
        name: "delete",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Deletes the specified task",
    },
    CommandInfo {
        name: "denotate",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Deletes an annotation",
    },
    CommandInfo {
        name: "diagnostics",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Platform, build and environment details",
    },
    CommandInfo {
        name: "done",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Marks the specified task as completed",
    },
    CommandInfo {
        name: "duplicate",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Duplicates the specified tasks",
    },
    CommandInfo {
        name: "edit",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Launches an editor and allows modification of the selected tasks",
    },
    CommandInfo {
        name: "execute",
        category: "operation",
        rw: "RW",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Executes an external command",
    },
    CommandInfo {
        name: "export",
        category: "operation",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Exports tasks in JSON format",
    },
    CommandInfo {
        name: "get",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "DOM accessor",
    },
    CommandInfo {
        name: "ghistory.annual",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a graphical annual history",
    },
    CommandInfo {
        name: "ghistory.daily",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a graphical daily history",
    },
    CommandInfo {
        name: "ghistory.monthly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a graphical monthly history",
    },
    CommandInfo {
        name: "ghistory.weekly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a graphical weekly history",
    },
    CommandInfo {
        name: "help",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Displays this usage help text",
    },
    CommandInfo {
        name: "history.annual",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows an annual history",
    },
    CommandInfo {
        name: "history.daily",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a daily history",
    },
    CommandInfo {
        name: "history.monthly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a monthly history",
    },
    CommandInfo {
        name: "history.weekly",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a weekly history",
    },
    CommandInfo {
        name: "ids",
        category: "misc",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows the IDs of matching tasks, as a range",
    },
    CommandInfo {
        name: "import",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Imports JSON files",
    },
    CommandInfo {
        name: "info",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Shows server information",
    },
    CommandInfo {
        name: "list",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks",
    },
    CommandInfo {
        name: "log",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: true,
        misc: false,
        description: "Adds a new task that is already completed",
    },
    CommandInfo {
        name: "logo",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Displays the Taskwarrior logo",
    },
    CommandInfo {
        name: "long",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks with extra information",
    },
    CommandInfo {
        name: "ls",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks in a compact format",
    },
    CommandInfo {
        name: "minimal",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all tasks in a minimal format",
    },
    CommandInfo {
        name: "modify",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: true,
        misc: false,
        description: "Modifies the existing task with new values",
    },
    CommandInfo {
        name: "newest",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows the newest tasks",
    },
    CommandInfo {
        name: "news",
        category: "misc",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Displays news about the recent releases",
    },
    CommandInfo {
        name: "next",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows the most urgent tasks",
    },
    CommandInfo {
        name: "oldest",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows the oldest tasks",
    },
    CommandInfo {
        name: "overdue",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all overdue tasks",
    },
    CommandInfo {
        name: "prepend",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: true,
        description: "Prepends text to an existing task description",
    },
    CommandInfo {
        name: "projects",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: true,
        recur: true,
        context: true,
        filter: false,
        mods: false,
        misc: false,
        description: "Shows all project names used",
    },
    CommandInfo {
        name: "purge",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Removes the specified tasks from the data files",
    },
    CommandInfo {
        name: "ready",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all ready tasks",
    },
    CommandInfo {
        name: "recurring",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all recurring tasks",
    },
    CommandInfo {
        name: "reports",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Lists all supported reports",
    },
    CommandInfo {
        name: "show",
        category: "config",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: true,
        description: "Shows all configuration settings or subsets",
    },
    CommandInfo {
        name: "start",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Marks specified task as started",
    },
    CommandInfo {
        name: "stats",
        category: "report",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows task database statistics",
    },
    CommandInfo {
        name: "stop",
        category: "operation",
        rw: "RW",
        id: true,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Removes the start time from a task",
    },
    CommandInfo {
        name: "summary",
        category: "report",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows a report of task status by project",
    },
    CommandInfo {
        name: "sync",
        category: "misc",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Synchronizes data",
    },
    CommandInfo {
        name: "tags",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: true,
        recur: true,
        context: true,
        filter: false,
        mods: false,
        misc: false,
        description: "Shows a list of all tags used",
    },
    CommandInfo {
        name: "timesheet",
        category: "graphs",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows completed tasks in a timesheet",
    },
    CommandInfo {
        name: "udas",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Shows all the defined UDA details",
    },
    CommandInfo {
        name: "unblocked",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows tasks that are not blocked",
    },
    CommandInfo {
        name: "undo",
        category: "operation",
        rw: "RW",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Reverts the most recent change to a task",
    },
    CommandInfo {
        name: "unique",
        category: "metadata",
        rw: "RO",
        id: true,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: true,
        description: "Generates lists of unique attribute values",
    },
    CommandInfo {
        name: "urgency",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: true,
        recur: false,
        context: false,
        filter: true,
        mods: false,
        misc: false,
        description: "Displays the urgency measure of a task",
    },
    CommandInfo {
        name: "uuids",
        category: "misc",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows the UUIDs of matching tasks, as a comma-separated list",
    },
    CommandInfo {
        name: "version",
        category: "metadata",
        rw: "RO",
        id: false,
        gc: false,
        recur: false,
        context: false,
        filter: false,
        mods: false,
        misc: false,
        description: "Shows the Taskwarrior version number",
    },
    CommandInfo {
        name: "waiting",
        category: "report",
        rw: "RO",
        id: true,
        gc: true,
        recur: true,
        context: true,
        filter: true,
        mods: false,
        misc: false,
        description: "Shows all waiting tasks",
    },
];

fn commands_table(_parsed: &ParsedArgs) -> Result<(), CliError> {
    let headers: Vec<String> = [
        "Command",
        "Category",
        "R/W",
        "ID",
        "GC",
        "Recur",
        "Context",
        "Filter",
        "Mods",
        "Misc",
        "Description",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let rows: Vec<Vec<String>> = COMMAND_INFO
        .iter()
        .map(|cmd| {
            vec![
                cmd.name.to_string(),
                cmd.category.to_string(),
                cmd.rw.to_string(),
                if cmd.id { "ID".into() } else { String::new() },
                if cmd.gc { "GC".into() } else { String::new() },
                if cmd.recur {
                    "Recur".into()
                } else {
                    String::new()
                },
                if cmd.context {
                    "Ctxt".into()
                } else {
                    String::new()
                },
                if cmd.filter {
                    "Filt".into()
                } else {
                    String::new()
                },
                if cmd.mods {
                    "Mods".into()
                } else {
                    String::new()
                },
                if cmd.misc {
                    "Misc".into()
                } else {
                    String::new()
                },
                cmd.description.to_string(),
            ]
        })
        .collect();
    println!();
    print!("{}", render::render_rows(&headers, &rows, &[false; 11]));
    println!();
    Ok(())
}

async fn fetch_meta_tasks(
    client: &ApiClient,
    filter: &str,
    rc: &[(&str, String)],
) -> Result<Vec<Task>, CliError> {
    let mut tasks = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut body = Map::new();
        if !filter.is_empty() {
            body.insert("filter".into(), Value::String(filter.to_string()));
        }
        body.insert("sort".into(), Value::String("id+".into()));
        body.insert("limit".into(), json!(1000));
        body.insert("context".into(), Value::String("none".into()));
        if let Some(cursor) = &cursor {
            body.insert("cursor".into(), Value::String(cursor.clone()));
        }
        let (result, _): (TaskQueryResult, _) = client
            .request_json("QUERY", "/tasks", rc, Some(&Value::Object(body)), &[])
            .await?;
        tasks.extend(result.tasks);
        match result.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(tasks)
}

fn format_variant_real(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let abs = value.abs();
    let exponent = abs.log10().floor() as i32;
    let decimals = (5 - exponent).max(0) as usize;
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        text
    }
}

fn parse_dom_datetime(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

fn format_dom_datetime(raw: &str) -> String {
    match parse_dom_datetime(raw) {
        Some(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        None => raw.to_string(),
    }
}

fn epoch_string(raw: &str) -> Option<String> {
    parse_dom_datetime(raw).map(|dt| dt.timestamp().to_string())
}

const DATE_ATTRIBUTES: &[&str] = &[
    "due",
    "scheduled",
    "wait",
    "until",
    "entry",
    "modified",
    "start",
    "end",
];

fn is_date_attribute(name: &str) -> bool {
    DATE_ATTRIBUTES.contains(&name)
}

fn is_date_part(part: &str) -> bool {
    matches!(
        part,
        "year" | "month" | "day" | "week" | "weekday" | "julian" | "hour" | "minute" | "second"
    )
}

fn date_part(raw: &str, part: &str) -> String {
    use chrono::{Datelike, Timelike};
    let Some(dt) = parse_dom_datetime(raw) else {
        return String::new();
    };
    let local = dt.with_timezone(&chrono::Local);
    match part {
        "year" => local.year().to_string(),
        "month" => local.month().to_string(),
        "day" => local.day().to_string(),
        "week" => local.format("%U").to_string(),
        "weekday" => local.weekday().num_days_from_sunday().to_string(),
        "julian" => local.ordinal().to_string(),
        "hour" => local.hour().to_string(),
        "minute" => local.minute().to_string(),
        "second" => local.second().to_string(),
        _ => String::new(),
    }
}

fn task_date_field<'a>(task: &'a Task, attr: &str) -> Option<&'a str> {
    match attr {
        "due" => task.due.as_deref(),
        "scheduled" => task.scheduled.as_deref(),
        "wait" => task.wait.as_deref(),
        "until" => task.until.as_deref(),
        "entry" => Some(task.entry.as_str()),
        "modified" => Some(task.modified.as_str()),
        "start" => task.start.as_deref(),
        "end" => task.end.as_deref(),
        _ => None,
    }
}

fn json_scalar_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn format_date_epoch(raw: &str) -> String {
    epoch_string(raw).unwrap_or_else(|| raw.to_string())
}

#[derive(Debug)]
enum DomPath {
    Attr(String),
    Tag(String),
    DatePart(String, String),
    AnnotationCount,
    AnnotationField(usize, String),
    AnnotationDatePart(usize, String),
}

fn parse_attribute_path(segments: &[&str], known: &[String]) -> Option<DomPath> {
    let canonical = |name: &str| -> Option<String> {
        let lower = name.to_ascii_lowercase();
        if known.iter().any(|k| k == &lower) {
            Some(lower)
        } else {
            None
        }
    };
    match segments {
        [attr] => canonical(attr).map(DomPath::Attr),
        [attr, rest] if attr.eq_ignore_ascii_case("tags") => {
            Some(DomPath::Tag((*rest).to_string()))
        }
        [attr, rest]
            if attr.eq_ignore_ascii_case("annotations") && rest.eq_ignore_ascii_case("count") =>
        {
            Some(DomPath::AnnotationCount)
        }
        [attr, part] if is_date_part(&part.to_ascii_lowercase()) => {
            let attr = canonical(attr)?;
            if is_date_attribute(&attr) {
                Some(DomPath::DatePart(attr, part.to_ascii_lowercase()))
            } else {
                None
            }
        }
        [attr, index, field]
            if attr.eq_ignore_ascii_case("annotations")
                && matches!(field.to_ascii_lowercase().as_str(), "entry" | "description") =>
        {
            let n: usize = index.parse().ok()?;
            if n == 0 {
                return None;
            }
            Some(DomPath::AnnotationField(n, field.to_ascii_lowercase()))
        }
        [attr, index, entry, part]
            if attr.eq_ignore_ascii_case("annotations")
                && entry.eq_ignore_ascii_case("entry")
                && is_date_part(&part.to_ascii_lowercase()) =>
        {
            let n: usize = index.parse().ok()?;
            if n == 0 {
                return None;
            }
            Some(DomPath::AnnotationDatePart(n, part.to_ascii_lowercase()))
        }
        _ => None,
    }
}

fn is_uuid_like(token: &str) -> bool {
    token.len() >= 8
        && token.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && token.chars().any(|c| c.is_ascii_digit())
}

fn resolve_task_dom(task: &Task, path: &DomPath, known: &[String]) -> String {
    match path {
        DomPath::Attr(attr) => match attr.as_str() {
            "id" => task.id.to_string(),
            "uuid" => task.uuid.clone(),
            "description" => task.description.clone(),
            "status" => match task.status {
                Status::Waiting => "pending".to_string(),
                other => other.as_str().to_string(),
            },
            "urgency" => format_variant_real(task.urgency),
            "tags" => {
                let mut tags = task.tags.clone();
                tags.sort();
                tags.join(",")
            }
            "depends" => task.depends.join(","),
            "project" => task.project.clone().unwrap_or_default(),
            "priority" => task.priority.clone().unwrap_or_default(),
            "recur" => task.recur.clone().unwrap_or_default(),
            "rtype" => task.rtype.clone().unwrap_or_default(),
            "mask" => task.mask.clone().unwrap_or_default(),
            "parent" => task.parent.clone().unwrap_or_default(),
            "imask" => task.imask.map(|v| v.to_string()).unwrap_or_default(),
            attr if is_date_attribute(attr) => task_date_field(task, attr)
                .map(format_dom_datetime)
                .unwrap_or_default(),
            attr if known.iter().any(|k| k == attr) => {
                if let Some(value) = task.udas.get(attr) {
                    json_scalar_to_string(value)
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        },
        DomPath::Tag(name) => {
            if task.tags.iter().any(|tag| tag == name) {
                name.clone()
            } else {
                String::new()
            }
        }
        DomPath::DatePart(attr, part) => task_date_field(task, attr)
            .map(|raw| date_part(raw, part))
            .unwrap_or_default(),
        DomPath::AnnotationCount => task.annotations.len().to_string(),
        DomPath::AnnotationField(index, field) => {
            let Some(annotation) = task.annotations.get(index.saturating_sub(1)) else {
                return String::new();
            };
            match field.as_str() {
                "description" => annotation.description.clone(),
                "entry" => format_dom_datetime(&annotation.entry),
                _ => String::new(),
            }
        }
        DomPath::AnnotationDatePart(index, part) => {
            let Some(annotation) = task.annotations.get(index.saturating_sub(1)) else {
                return String::new();
            };
            date_part(&annotation.entry, part)
        }
    }
}

async fn dom_get(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    if parsed.command_args.is_empty() {
        return Err(CliError::new("No DOM reference specified."));
    }
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let known = known_attributes(&config.values);
    let mut needs_tasks = false;
    for reference in &parsed.command_args {
        if let Some((first, rest)) = reference.split_once('.') {
            if (first.parse::<i64>().is_ok() || is_uuid_like(first)) && !rest.is_empty() {
                needs_tasks = true;
            }
        }
    }
    let tasks = if needs_tasks {
        fetch_all_tasks(client, rc).await?
    } else {
        Vec::new()
    };
    let mut results = Vec::new();
    for reference in &parsed.command_args {
        let value = resolve_dom_reference(reference, &config.values, &known, &tasks)?;
        results.push(value);
    }
    println!("{}", results.join(" "));
    Ok(())
}

fn resolve_dom_reference(
    reference: &str,
    config: &std::collections::BTreeMap<String, String>,
    known: &[String],
    tasks: &[Task],
) -> Result<String, CliError> {
    if let Some(key) = reference.strip_prefix("rc.") {
        if !key.is_empty() {
            return Ok(config.get(key).cloned().unwrap_or_default());
        }
    }
    if let Some(rest) = reference.strip_prefix("tw.") {
        if !rest.is_empty() {
            return Ok(match rest {
                "version" => env!("CARGO_PKG_VERSION").to_string(),
                "syncneeded" => "0".to_string(),
                "width" => config
                    .get("defaultwidth")
                    .cloned()
                    .unwrap_or_else(|| "80".to_string()),
                "height" => config
                    .get("defaultheight")
                    .cloned()
                    .unwrap_or_else(|| "24".to_string()),
                _ => String::new(),
            });
        }
    }
    if let Some(rest) = reference.strip_prefix("system.") {
        if !rest.is_empty() {
            return Ok(match rest {
                "version" => "taskpacifist".to_string(),
                "os" => std::env::consts::OS.to_string(),
                _ => String::new(),
            });
        }
    }
    if let Some(rest) = reference.strip_prefix("context.") {
        if !rest.is_empty() {
            return Ok(match rest {
                "program" => std::env::current_exe()
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                    .unwrap_or_else(|| "tp".to_string()),
                "width" => config
                    .get("defaultwidth")
                    .cloned()
                    .unwrap_or_else(|| "80".to_string()),
                "height" => config
                    .get("defaultheight")
                    .cloned()
                    .unwrap_or_else(|| "24".to_string()),
                _ => String::new(),
            });
        }
    }
    if let Some((first, rest)) = reference.split_once('.') {
        if let Ok(id) = first.parse::<i64>() {
            let Some(path) = parse_attribute_path(&rest.split('.').collect::<Vec<_>>(), known)
            else {
                return Err(CliError::new(format!(
                    "'{reference}' is not a DOM reference."
                )));
            };
            let Some(task) = tasks.iter().find(|task| task.id == id) else {
                return Ok(String::new());
            };
            return Ok(resolve_task_dom(task, &path, known));
        }
        if is_uuid_like(first) {
            let Some(path) = parse_attribute_path(&rest.split('.').collect::<Vec<_>>(), known)
            else {
                return Err(CliError::new(format!(
                    "'{reference}' is not a DOM reference."
                )));
            };
            let Some(task) = tasks
                .iter()
                .find(|task| task.uuid.eq_ignore_ascii_case(first))
            else {
                return Ok(String::new());
            };
            return Ok(resolve_task_dom(task, &path, known));
        }
    }
    let lower = reference.to_ascii_lowercase();
    if known.iter().any(|attr| attr == &lower) {
        return Ok(String::new());
    }
    if reference.chars().all(|c| c.is_ascii_digit()) {
        return Err(CliError::new("No DOM reference specified."));
    }
    Err(CliError::new(format!(
        "'{reference}' is not a DOM reference."
    )))
}

async fn unique_values(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let Some(attribute) = parsed.command_args.first() else {
        return Err(CliError::new(
            "An attribute must be specified.  See 'task _columns'.",
        ));
    };
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let known = known_attributes(&config.values);
    let canonical = attribute.to_ascii_lowercase();
    if !known.iter().any(|name| name == &canonical) {
        return Err(CliError::new("You must specify an attribute or UDA."));
    }
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let tasks = fetch_meta_tasks(client, &filter, rc).await?;
    let mut values = std::collections::BTreeSet::new();
    for task in &tasks {
        let value = match canonical.as_str() {
            "id" => {
                if matches!(task.status, Status::Completed | Status::Deleted) {
                    None
                } else {
                    Some(task.id.to_string())
                }
            }
            "description" => Some(task.description.clone()),
            "project" => nonempty(task.project.clone()),
            "priority" => nonempty(task.priority.clone()),
            "recur" => nonempty(task.recur.clone()),
            "rtype" => nonempty(task.rtype.clone()),
            "mask" => nonempty(task.mask.clone()),
            "parent" => nonempty(task.parent.clone()),
            "imask" => task.imask.map(|v| v.to_string()),
            "status" => Some(match task.status {
                Status::Waiting => "pending".to_string(),
                other => other.as_str().to_string(),
            }),
            "uuid" => Some(task.uuid.clone()),
            "tags" => {
                if task.tags.is_empty() {
                    None
                } else {
                    let mut tags = task.tags.clone();
                    tags.sort();
                    Some(tags.join(","))
                }
            }
            "depends" => {
                if task.depends.is_empty() {
                    None
                } else {
                    Some(task.depends.join(","))
                }
            }
            "urgency" => None,
            attr if is_date_attribute(attr) => task_date_field(task, attr).map(format_date_epoch),
            attr if known.iter().any(|name| name == attr) => task
                .udas
                .get(attr)
                .map(json_scalar_to_string)
                .and_then(|v| if v.is_empty() { None } else { Some(v) }),
            _ => None,
        };
        if let Some(value) = value {
            values.insert(value);
        }
    }
    for value in values {
        println!("{value}");
    }
    Ok(())
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

async fn urgency_report(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let filter = translate_filter_tokens(&parsed.filter_tokens);
    let tasks = fetch_meta_tasks(client, &filter, rc).await?;
    if tasks.is_empty() {
        return Err(CliError::new("No tasks specified."));
    }
    for task in &tasks {
        println!(
            "task {} urgency {}",
            task.id,
            format_variant_real(task.urgency)
        );
    }
    Ok(())
}

async fn logo(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (config, _): (Config, _) = client.request_json("GET", "/config", rc, None, &[]).await?;
    let config = &config.values;
    if !render::colors_enabled(config) {
        return Err(CliError::new(
            "The logo command requires that color support is enabled.",
        ));
    }
    static DATA: &[&str] = &[
        ".........ABDEF",
        ".......BDILNMM",
        ".....ACJNLHFEE",
        "....AFMMFDEEEE",
        "...AFOIDEEEEDD",
        "..AFOHDEEEDIOR",
        "..DMIDEEEEOXXX",
        ".BJMDEEEDMXXXX",
        ".ENFEEEEFVXXXX",
        "BILDEEEEJXXXXX",
        "DLHEEEEDLXXXXX",
        "GMFEEEEDKXXXXX",
        "GMEEEEEEGTIKOR",
        "GMEEEEEEETODDD",
        "GMEEEEEEETXRGE",
        "GMEEEEEEFVXXSE",
        "ENFEEEEEHWXXUE",
        "CLHEEEEDLXXXUE",
        "AILDEEEDRXXXUE",
        ".DNFEEEEPXXXUE",
        ".BJMDEEEEPXXUE",
        "..DMIDEEEDLXUE",
        "..AFOHDEEEDHME",
        "...AFOIDEEEEDE",
        "....AFMMFDEEEE",
        ".....ACJNLHFEE",
        ".......BDILNMM",
        ".........ABDEF",
    ];
    let indent: usize = config
        .get("indent.report")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let prefix = " ".repeat(indent);
    println!();
    for line in DATA {
        let mut out = String::from(&prefix);
        for ch in line.chars() {
            if ch == '.' {
                out.push_str("  ");
            } else {
                let value = (ch as u32) + 167;
                out.push_str(&format!("\x1b[48;5;{value}m  \x1b[0m"));
            }
        }
        for ch in line.chars().rev() {
            if ch == '.' {
                out.push_str("  ");
            } else {
                let value = (ch as u32) + 167;
                out.push_str(&format!("\x1b[48;5;{value}m  \x1b[0m"));
            }
        }
        println!("{out}");
    }
    println!();
    Ok(())
}

fn news(_parsed: &ParsedArgs) -> Result<(), CliError> {
    println!("Taskpacifist news\n");
    println!("You are up to date!\n");
    println!("Taskpacifist is a remote, Taskwarrior-compatible task manager.");
    Ok(())
}
