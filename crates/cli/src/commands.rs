use std::io::{Read, Write};

use serde_json::{Map, Value, json};
use taskpacifist_api::{
    ActiveContext, BurndownResponse, CalendarResponse, Config, ContextsResponse, CountResult,
    HistoryResponse, ImportResult, Info, ProjectsResponse, StatsResponse, SummaryResponse,
    TagsResponse, Task, TaskMutationResult, TaskQueryResult, TimesheetResponse, UndoResult,
};

use crate::client::ApiClient;
use crate::parse::{Command, ParsedArgs, parse_task_spec, translate_filter_tokens};
use crate::render::render_task_table;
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
        Command::Next => report(client, "next", &parsed, &rc).await,
        Command::Ready => report(client, "ready", &parsed, &rc).await,
        Command::Waiting => report(client, "waiting", &parsed, &rc).await,
        Command::Modify => modify(client, &parsed, &rc).await,
        Command::Done => done(client, &parsed, &rc).await,
        Command::Delete => delete(client, &parsed, &rc).await,
        Command::Start => start_stop(client, &parsed, &rc, true).await,
        Command::Stop => start_stop(client, &parsed, &rc, false).await,
        Command::Annotate => annotate(client, &parsed, &rc).await,
        Command::Denotate => denotate(client, &parsed, &rc).await,
        Command::Export => export(client, &parsed, &rc).await,
        Command::Count => count(client, &parsed, &rc).await,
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
        Command::History => history(client, &rc).await,
        Command::Calendar => calendar(client, &parsed, &rc).await,
        Command::Timesheet => timesheet(client, &rc).await,
        Command::Burndown => burndown(client, &rc).await,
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
projects | tags                                List projects or tags\n  \
config [key] [value]                           Show or update configuration\n  \
context [name|none|define name filter|delete name]  Manage contexts\n  \
import [file ...]                              Import Taskwarrior JSON\n  \
version | info | help                          Show version, server info or help\n\n\
Environment:\n  \
TASKPACIFIST_URL    Server URL (default http://127.0.0.1:8080)\n  \
TASKPACIFIST_TOKEN  Bearer token"
    );
}

async fn add(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let spec = parse_task_spec(&parsed.command_args);
    let mut description = spec.description_words.join(" ");
    if let Some(attr_description) = spec.attributes.get("description") {
        if description.is_empty() {
            description = attr_description.clone();
        }
    }
    if description.trim().is_empty() {
        return Err(CliError::new("a description is required for 'add'"));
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
    let body = Value::Object(body);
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
    print!("{}", render_task_table(&result.tasks, &columns));
    Ok(())
}

async fn resolve_tasks(
    client: &ApiClient,
    filter_tokens: &[String],
    rc: &[(&str, String)],
) -> Result<Vec<Task>, CliError> {
    let filter = translate_filter_tokens(filter_tokens);
    if filter.is_empty() {
        return Err(CliError::new("a task filter is required"));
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
        return Err(CliError::new("No matching tasks."));
    }
    Ok(tasks)
}

fn modification_value(parsed: &ParsedArgs) -> Result<Value, CliError> {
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
        return Err(CliError::new("no modifications specified"));
    }
    Ok(Value::Object(modification))
}

async fn modify(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let modification = modification_value(parsed)?;
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let mut count = 0usize;
    for task in &tasks {
        let headers = vec![("if-match", etag(task))];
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
    for task in &tasks {
        let headers = vec![("if-match", etag(task))];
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
        return Err(CliError::new("annotation text is required"));
    }
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    let body = json!({"addAnnotations": [{"description": text}]});
    for task in &tasks {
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
    let pattern_lower = pattern.to_ascii_lowercase();
    let tasks = resolve_tasks(client, &parsed.filter_tokens, rc).await?;
    for task in &tasks {
        let matched: Vec<Value> = if pattern_lower.is_empty() {
            task.annotations
                .last()
                .map(|a| vec![json!({"entry": a.entry, "description": a.description})])
                .unwrap_or_default()
        } else {
            task.annotations
                .iter()
                .filter(|a| a.description.to_ascii_lowercase().contains(&pattern_lower))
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
    for task in &tasks {
        let headers = vec![("if-match", etag(task))];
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

async fn history(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (history, _): (HistoryResponse, _) = client
        .request_json("GET", "/history", rc, None, &[])
        .await?;
    if history.months.is_empty() {
        println!("No history.");
        return Ok(());
    }
    let headers = vec![
        "Month".to_string(),
        "Completed".to_string(),
        "Created".to_string(),
    ];
    let rows: Vec<Vec<String>> = history
        .months
        .iter()
        .map(|m| {
            vec![
                m.month.clone(),
                m.completed.to_string(),
                m.created.to_string(),
            ]
        })
        .collect();
    print!(
        "{}",
        render::render_rows(&headers, &rows, &[false, true, true])
    );
    Ok(())
}

async fn calendar(
    client: &ApiClient,
    parsed: &ParsedArgs,
    rc: &[(&str, String)],
) -> Result<(), CliError> {
    let mut query = rc.to_vec();
    if let Some(month) = parsed.command_args.first() {
        query.push(("month", month.clone()));
    }
    let (calendar, _): (CalendarResponse, _) = client
        .request_json("GET", "/calendar", &query, None, &[])
        .await?;
    println!("Calendar {}", calendar.month);
    let days: Vec<_> = calendar
        .days
        .iter()
        .filter(|d| d.due > 0 || d.pending > 0)
        .collect();
    if days.is_empty() {
        println!("No tasks due in {}.", calendar.month);
        return Ok(());
    }
    let headers = vec!["Date".to_string(), "Due".to_string(), "Pending".to_string()];
    let rows: Vec<Vec<String>> = days
        .iter()
        .map(|d| vec![d.date.clone(), d.due.to_string(), d.pending.to_string()])
        .collect();
    print!(
        "{}",
        render::render_rows(&headers, &rows, &[false, true, true])
    );
    Ok(())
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

async fn burndown(client: &ApiClient, rc: &[(&str, String)]) -> Result<(), CliError> {
    let (burndown, _): (BurndownResponse, _) = client
        .request_json("GET", "/burndown", rc, None, &[])
        .await?;
    let headers = vec![
        "Date".to_string(),
        "Pending".to_string(),
        "Completed".to_string(),
    ];
    let rows: Vec<Vec<String>> = burndown
        .points
        .iter()
        .map(|p| {
            vec![
                p.date.clone(),
                p.pending.to_string(),
                p.completed.to_string(),
            ]
        })
        .collect();
    print!(
        "{}",
        render::render_rows(&headers, &rows, &[false, true, true])
    );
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
