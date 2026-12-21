use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use taskpacifist_server::{build_router, open_state};

async fn spawn_server() -> (String, tokio::task::JoinHandle<()>) {
    let state = open_state(":memory:", HashMap::new(), "UTC".to_string())
        .await
        .expect("open state");
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn task(url: &str, args: &[&str]) -> std::process::Output {
    let output = Command::new(env!("CARGO_BIN_EXE_tp"))
        .env("TASKPACIFIST_URL", url)
        .env_remove("TASKPACIFIST_TOKEN")
        .args(args)
        .output()
        .expect("run tp binary");
    output
}

fn task_with_input(url: &str, args: &[&str], input: &str) -> std::process::Output {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_tp"))
        .env("TASKPACIFIST_URL", url)
        .env_remove("TASKPACIFIST_TOKEN")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tp binary");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for tp")
}

fn run_ok(url: &str, args: &[&str]) -> String {
    let output = task(url, args);
    if !output.status.success() {
        panic!(
            "command {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_end_to_end_flow() {
    let (url, handle) = spawn_server().await;

    let out = run_ok(
        &url,
        &[
            "add",
            "Buy",
            "milk",
            "project:Home",
            "+errand",
            "due:tomorrow",
        ],
    );
    assert!(out.contains("Created task 1."), "{out}");
    let out = run_ok(
        &url,
        &[
            "add",
            "Write",
            "code",
            "project:Work",
            "priority:H",
            "+work",
            "due:tomorrow",
        ],
    );
    assert!(out.contains("Created task 2."), "{out}");

    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Buy milk"), "{out}");
    assert!(out.contains("Write code"), "{out}");
    assert!(out.contains("2 tasks"), "{out}");

    let out = run_ok(&url, &["next"]);
    let code_pos = out.find("Write code").expect("Write code in next");
    let milk_pos = out.find("Buy milk").expect("Buy milk in next");
    assert!(code_pos < milk_pos, "higher urgency first:\n{out}");

    let out = run_ok(
        &url,
        &["1", "modify", "project:Work", "priority:M", "+changed"],
    );
    assert!(out.contains("Modified 1 task."), "{out}");

    let out = run_ok(&url, &["1", "annotate", "called", "supplier"]);
    assert!(out.contains("Annotated task 1"), "{out}");
    let out = run_ok(&url, &["1", "denotate", "supplier"]);
    assert!(out.contains("Denotated task 1"), "{out}");

    let out = run_ok(&url, &["1", "done"]);
    assert!(out.contains("Completed task 1"), "{out}");

    let out = run_ok(&url, &["list"]);
    assert!(!out.contains("Buy milk"), "{out}");
    assert!(out.contains("Write code"), "{out}");

    let out = run_ok(&url, &["2", "start"]);
    assert!(out.contains("Started task 2"), "{out}");
    let out = run_ok(&url, &["2", "stop"]);
    assert!(out.contains("Stopped task 2"), "{out}");

    let out = run_ok(&url, &["rc.confirmation=off", "2", "delete"]);
    assert!(out.contains("Deleted task 2"), "{out}");
    let out = run_ok(&url, &["count", "status:pending"]);
    assert_eq!(out.trim(), "0");

    let out = run_ok(&url, &["projects"]);
    assert!(out.contains("Work"), "{out}");
    let out = run_ok(&url, &["tags"]);
    assert!(out.contains("work"), "{out}");

    let out = run_ok(&url, &["config", "default.project", "Inbox"]);
    assert!(out.contains("Configuration updated."), "{out}");
    let out = run_ok(&url, &["config", "default.project"]);
    assert_eq!(out.trim(), "Inbox");

    // Contexts affect report/query filters.
    run_ok(&url, &["add", "Context", "work", "task", "project:Core"]);
    run_ok(&url, &["add", "Other", "task", "project:Other"]);
    let out = run_ok(&url, &["context", "define", "core", "project:Core"]);
    assert!(out.contains("Context 'core' defined."), "{out}");
    let out = run_ok(&url, &["context", "core"]);
    assert!(out.contains("Context 'core' set."), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Context work task"), "{out}");
    assert!(!out.contains("Other task"), "{out}");
    let out = run_ok(&url, &["context"]);
    assert!(out.contains("Active context: core"), "{out}");
    let out = run_ok(&url, &["context", "none"]);
    assert!(out.contains("Context unset."), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Other task"), "{out}");

    let out = run_ok(&url, &["export"]);
    assert!(out.lines().any(|l| l.contains("Write code")), "{out}");

    let import_path =
        std::env::temp_dir().join(format!("taskpacifist-import-{}.json", std::process::id()));
    std::fs::write(
        &import_path,
        r#"[{"description":"Imported task","project":"Inbox","status":"pending"}]"#,
    )
    .unwrap();
    let path_str = import_path.to_str().unwrap();
    let out = run_ok(&url, &["import", path_str]);
    assert!(out.contains("Imported 1 tasks"), "{out}");
    let _ = std::fs::remove_file(&import_path);
    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Imported task"), "{out}");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_phase4_and_phase6_commands() {
    let (url, handle) = spawn_server().await;

    run_ok(
        &url,
        &[
            "add",
            "Recurring",
            "task",
            "project:Home",
            "recur:daily",
            "due:tomorrow",
        ],
    );
    run_ok(&url, &["add", "Other", "task", "project:Work"]);

    let out = run_ok(&url, &["2", "duplicate"]);
    assert!(out.contains("Duplicated task 2 as 4."), "{out}");
    let out = run_ok(&url, &["list"]);
    assert_eq!(out.matches("Other task").count(), 2, "{out}");
    assert_eq!(out.matches("Recurring task").count(), 1, "{out}");

    let out = run_ok(&url, &["undo"]);
    assert!(out.contains("Undid duplicate."), "{out}");
    let out = run_ok(&url, &["list"]);
    assert_eq!(out.matches("Other task").count(), 1, "{out}");
    assert_eq!(out.matches("Recurring task").count(), 1, "{out}");

    let out = run_ok(
        &url,
        &["status:pending", "description.has:Recurring", "done"],
    );
    assert!(out.contains("Completed task"), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(!out.contains("Recurring task"), "{out}");
    let out = run_ok(&url, &["undo"]);
    assert!(out.contains("Undid complete."), "{out}");
    assert!(out.contains("Restored task"), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Recurring task"), "{out}");

    let out = run_ok(&url, &["rc.confirmation=off", "2", "purge"]);
    assert!(out.contains("Purged task 2"), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(!out.contains("Other task"), "{out}");
    let out = run_ok(&url, &["undo"]);
    assert!(out.contains("Undid purge."), "{out}");
    let out = run_ok(&url, &["list"]);
    assert!(out.contains("Other task"), "{out}");

    let out = run_ok(&url, &["stats"]);
    assert!(out.contains("Total: 3"), "{out}");
    assert!(out.contains("Pending: 2"), "{out}");
    let out = run_ok(&url, &["summary"]);
    assert!(out.contains("Project:"), "{out}");
    assert!(out.contains("Home"), "{out}");
    let out = run_ok(&url, &["history"]);
    assert!(out.contains("Month"), "{out}");
    let out = run_ok(&url, &["sync"]);
    assert!(out.contains("Sync not required"), "{out}");

    run_ok(&url, &["add", "Calendar", "item", "due:today"]);
    run_ok(&url, &["description.has:Calendar", "done"]);
    let out = run_ok(&url, &["timesheet"]);
    assert!(out.contains("Calendar item"), "{out}");
    let out = run_ok(&url, &["calendar"]);
    assert!(out.contains("Mo Tu We Th Fr Sa"), "{out}");
    let out = run_ok(&url, &["burndown"]);
    assert!(
        out.contains("Weekly Burndown") && out.contains("Pending"),
        "{out}"
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_metadata_and_editing_commands() {
    let (url, handle) = spawn_server().await;

    run_ok(&url, &["add", "First", "task", "project:Home", "+tag"]);
    run_ok(&url, &["add", "Second", "task", "priority:H"]);
    run_ok(&url, &["add", "Third", "task"]);
    run_ok(&url, &["1", "done"]);

    let out = run_ok(&url, &["2", "append", "tail"]);
    assert!(
        out.contains("Appending to task 2 'Second task tail'."),
        "{out}"
    );
    assert!(out.contains("Appended 1 task."), "{out}");
    let out = run_ok(&url, &["2", "prepend", "Head"]);
    assert!(
        out.contains("Prepending to task 2 'Head Second task tail'."),
        "{out}"
    );
    assert!(out.contains("Prepended 1 task."), "{out}");

    let out = run_ok(&url, &["log", "Done", "already", "project:Home"]);
    assert!(out.contains("Logged task "), "{out}");

    let out = run_ok(&url, &["ids"]);
    assert_eq!(out.trim(), "2-3");
    let out = run_ok(&url, &["+tag", "uuids"]);
    assert_eq!(out.trim().len(), 36, "{out}");

    let out = run_ok(&url, &["reports"]);
    assert!(out.contains("burndown.weekly"), "{out}");
    assert!(out.contains("history.monthly"), "{out}");
    assert!(out.contains("29 reports"), "{out}");

    let out = run_ok(&url, &["columns", "description"]);
    assert!(out.contains("combined*"), "{out}");
    assert!(out.contains("<uda>"), "{out}");
    assert!(out.contains("Means default format"), "{out}");

    let out = run_ok(&url, &["show", "dateformat"]);
    assert!(out.contains("dateformat.report"), "{out}");
    let out = run_ok(&url, &["show", "zzzz"]);
    assert!(
        out.contains("No matching configuration variables."),
        "{out}"
    );

    let out = run_ok(&url, &["udas"]);
    assert!(out.contains("priority"), "{out}");
    assert!(out.contains("1 UDA defined"), "{out}");
    assert!(out.contains("1"), "{out}");

    let out = run_ok(&url, &["diagnostics"]);
    assert!(out.contains("Broken references"), "{out}");
    assert!(out.contains("No broken references found"), "{out}");

    assert_eq!(run_ok(&url, &["calc", "10/4"]).trim(), "2");
    assert_eq!(run_ok(&url, &["calc", "2d"]).trim(), "P2D");
    let output = task(&url, &["calc", "1/0"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Cannot divide by zero"));

    let out = run_ok(&url, &["exec", "echo", "hello", "world"]);
    assert_eq!(out.trim(), "hello world");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_analytics_periods_and_enhanced_calendar() {
    let (url, handle) = spawn_server().await;

    run_ok(&url, &["add", "Completed", "one", "due:2026-12-20"]);
    run_ok(
        &url,
        &["add", "Open", "one", "project:Home", "due:2026-12-25"],
    );
    run_ok(
        &url,
        &["add", "Recurring", "one", "due:2026-12-28", "recur:weekly"],
    );
    run_ok(&url, &["2", "start"]);
    run_ok(&url, &["1", "done"]);

    let out = run_ok(&url, &["history.daily"]);
    assert!(out.contains("Year") && out.contains("Day"), "{out}");
    assert!(out.contains("Added") && out.contains("Completed"), "{out}");
    assert!(out.contains("Deleted") && out.contains("Net"), "{out}");
    assert!(out.contains("Average"), "{out}");

    let out = run_ok(&url, &["history.weekly"]);
    assert!(out.contains("Year") && out.contains("Day"), "{out}");
    let out = run_ok(&url, &["history.monthly"]);
    assert!(out.contains("Month") && out.contains("Average"), "{out}");
    let out = run_ok(&url, &["history.annual"]);
    assert!(out.contains("Year") && out.contains("Average"), "{out}");

    let out = run_ok(&url, &["ghistory.monthly"]);
    assert!(out.contains("Number Added/Completed/Deleted"), "{out}");
    assert!(
        out.contains("Legend: + Added, X Completed, - Deleted"),
        "{out}"
    );
    assert!(out.contains('+') && out.contains('X'), "{out}");
    let out = run_ok(&url, &["ghistory.annual"]);
    assert!(out.contains("Legend:"), "{out}");

    for (command, title) in [
        ("burndown.daily", "Daily Burndown"),
        ("burndown.weekly", "Weekly Burndown"),
        ("burndown.monthly", "Monthly Burndown"),
        ("burndown.annual", "Annual Burndown"),
    ] {
        let out = run_ok(&url, &[command]);
        assert!(out.contains(title), "{command}: {out}");
        assert!(out.contains("Net Fix Rate:"), "{command}: {out}");
        assert!(out.contains("Estimated completion:"), "{command}: {out}");
        assert!(
            out.contains("Done") && out.contains("Started") && out.contains("Pending"),
            "{out}"
        );
    }

    run_ok(&url, &["config", "burndown.cumulative", "off"]);
    let out = run_ok(&url, &["burndown.daily"]);
    assert!(out.contains("Daily Burndown"), "{out}");
    let out = run_ok(&url, &["rc.burndown.cumulative=on", "burndown.weekly"]);
    assert!(out.contains("Weekly Burndown"), "{out}");

    let out = run_ok(&url, &["calendar", "12", "2026"]);
    assert!(out.contains("December 2026"), "{out}");
    assert!(out.contains("Su Mo Tu We Th Fr Sa"), "{out}");
    assert!(out.contains("January 2027"), "{out}");

    let out = run_ok(&url, &["calendar", "2026", "y"]);
    assert!(out.contains("January 2026"), "{out}");
    assert!(out.contains("December 2026"), "{out}");

    let out = run_ok(&url, &["calendar", "12", "2026", "y"]);
    assert!(out.contains("December 2026"), "{out}");
    assert!(out.contains("November 2027"), "{out}");

    let output = task(&url, &["calendar", "bogus"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Could not recognize argument"));

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_report_formatting_and_colors() {
    let (url, handle) = spawn_server().await;

    run_ok(
        &url,
        &[
            "add",
            "Colored",
            "task",
            "project:Home",
            "+tag",
            "due:2026-12-31",
        ],
    );
    run_ok(&url, &["add", "Plain", "task"]);

    let out = run_ok(&url, &["rc._forcecolor=on", "list"]);
    assert!(out.contains("\x1b["), "{out}");

    let out = run_ok(&url, &["rc._forcecolor=on", "rc.color=off", "list"]);
    assert!(!out.contains("\x1b["), "{out}");

    let out = run_ok(
        &url,
        &[
            "rc._forcecolor=on",
            "rc.rule.precedence.color=deleted",
            "list",
        ],
    );
    assert!(out.contains("\x1b["), "{out}");

    let out = run_ok(&url, &["rc.dateformat=Y/M/D", "list"]);
    assert!(out.contains("2026/12/31"), "{out}");

    let out = run_ok(&url, &["2", "list"]);
    assert!(!out.contains("Tags"), "{out}");
    let out = run_ok(&url, &["rc.print.empty.columns=1", "2", "list"]);
    assert!(out.contains("Tags"), "{out}");

    let out = run_ok(&url, &["minimal"]);
    assert!(out.contains("\n\n"), "{out}");

    let out = run_ok(&url, &["columns", "DESC"]);
    assert!(out.contains("description"), "{out}");

    let out = run_ok(&url, &["show", "color.due"]);
    assert!(out.contains("color.due.today"), "{out}");
    let out = run_ok(&url, &["show", "COLOR.DUE"]);
    assert!(
        out.contains("No matching configuration variables."),
        "{out}"
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_search_case_sensitivity() {
    let (url, handle) = spawn_server().await;

    run_ok(&url, &["add", "Buy", "Milk", "project:Work"]);
    run_ok(&url, &["add", "buy", "bread", "project:work"]);
    run_ok(&url, &["1", "annotate", "Hello", "World"]);

    assert_eq!(run_ok(&url, &["milk", "count"]).trim(), "0");
    assert_eq!(
        run_ok(&url, &["rc.search.case.sensitive=off", "milk", "count"]).trim(),
        "1"
    );
    assert_eq!(
        run_ok(
            &url,
            &["rc.search.case.sensitive=off", "project:WORK", "count"]
        )
        .trim(),
        "0"
    );
    assert_eq!(
        run_ok(
            &url,
            &["rc.search.case.sensitive=off", "project.has:WORK", "count"]
        )
        .trim(),
        "2"
    );
    assert_eq!(run_ok(&url, &["description.has:MILK", "count"]).trim(), "0");
    assert_eq!(
        run_ok(
            &url,
            &[
                "rc.search.case.sensitive=off",
                "description.has:MILK",
                "count"
            ]
        )
        .trim(),
        "1"
    );
    assert_eq!(
        run_ok(&url, &["config", "search.case.sensitive"]).trim(),
        "1"
    );

    // Denotate follows the same setting.
    run_ok(&url, &["1", "denotate", "hello"]);
    let out = run_ok(&url, &["1", "export"]);
    assert!(out.contains("Hello World"), "{out}");
    run_ok(
        &url,
        &["rc.search.case.sensitive=off", "1", "denotate", "hello"],
    );
    let out = run_ok(&url, &["1", "export"]);
    assert!(!out.contains("Hello World"), "{out}");

    // Color keyword rules follow the same setting.
    let colored_line = |out: &str| -> bool {
        out.lines()
            .find(|line| line.contains("Buy Milk") && !line.contains("2026"))
            .map(|line| line.contains('\x1b'))
            .unwrap_or(false)
    };
    let out = run_ok(
        &url,
        &[
            "rc._forcecolor=on",
            "rc.rule.precedence.color=keyword.",
            "rc.color.keyword.MILK=red",
            "list",
        ],
    );
    assert!(!colored_line(&out), "{out}");
    let out = run_ok(
        &url,
        &[
            "rc._forcecolor=on",
            "rc.search.case.sensitive=off",
            "rc.rule.precedence.color=keyword.",
            "rc.color.keyword.MILK=red",
            "list",
        ],
    );
    assert!(colored_line(&out), "{out}");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_custom_aliases_and_custom_reports() {
    let (url, handle) = spawn_server().await;

    run_ok(&url, &["add", "High", "task", "project:Work", "priority:H"]);
    run_ok(&url, &["add", "Low", "task", "project:Home", "priority:L"]);

    // Custom aliases expand in command and filter positions, including chains.
    run_ok(&url, &["config", "alias.hi", "priority:H"]);
    run_ok(&url, &["config", "alias.hitop", "hi list"]);
    let out = run_ok(&url, &["hitop"]);
    assert!(out.contains("High task"), "{out}");
    assert!(!out.contains("Low task"), "{out}");
    run_ok(&url, &["config", "alias.workfilter", "project:Work"]);
    assert_eq!(run_ok(&url, &["workfilter", "count"]).trim(), "1");

    // Alias overrides from rc work while fetching config.
    let out = run_ok(&url, &["rc.alias.fast=count", "fast"]);
    assert_eq!(out.trim(), "2");

    // Custom report invoked by its configured name, through "custom", and via rc.
    run_ok(
        &url,
        &["config", "report.mywork.columns", "description,project"],
    );
    run_ok(&url, &["config", "report.mywork.labels", "Task,Project"]);
    run_ok(&url, &["config", "report.mywork.sort", "description+"]);
    run_ok(&url, &["config", "report.mywork.filter", "project:Work"]);
    let out = run_ok(&url, &["mywork"]);
    assert!(out.contains("High task"), "{out}");
    assert!(!out.contains("Low task"), "{out}");
    assert!(out.contains("Task"), "{out}");
    assert!(out.contains("Project"), "{out}");
    let out = run_ok(&url, &["custom", "mywork"]);
    assert!(out.contains("High task"), "{out}");
    let out = run_ok(
        &url,
        &[
            "rc.report.adhoc.columns=description",
            "rc.report.adhoc.filter=project:Home",
            "adhoc",
        ],
    );
    assert!(out.contains("Low task"), "{out}");
    assert!(!out.contains("High task"), "{out}");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_metadata_and_inspection_commands() {
    let (url, handle) = spawn_server().await;

    run_ok(
        &url,
        &[
            "add",
            "Buy",
            "Milk",
            "project:Work",
            "+TagOne",
            "priority:H",
            "due:2026-12-25",
        ],
    );
    run_ok(&url, &["add", "Call", "Mom", "project:Home"]);
    run_ok(&url, &["1", "annotate", "First", "note"]);
    run_ok(&url, &["1", "annotate", "Second", "note"]);

    let out = run_ok(&url, &["aliases"]);
    for alias in ["rm", "history", "ghistory", "burndown"] {
        assert!(out.lines().any(|line| line == alias), "{out}");
    }
    let out = run_ok(&url, &["_aliases"]);
    assert!(out.lines().any(|line| line == "rm"), "{out}");

    let out = run_ok(&url, &["attributes"]);
    assert!(out.contains("description:description"), "{out}");
    assert!(out.contains("project:project"), "{out}");
    assert!(out.contains("urgency:urgency"), "{out}");
    let out = run_ok(&url, &["config", "uda.estimate.type", "numeric"]);
    assert!(out.contains("Configuration updated."), "{out}");
    let out = run_ok(&url, &["_zshattributes"]);
    assert!(out.contains("estimate:estimate"), "{out}");

    let out = run_ok(&url, &["commands"]);
    for header in ["Command", "Category", "R/W", "Description"] {
        assert!(out.contains(header), "{out}");
    }
    assert!(out.contains("history.weekly"), "{out}");
    assert!(out.contains("add"), "{out}");

    let out = run_ok(&url, &["rc.foo=bar", "_get", "rc.foo", "rc.missing"]);
    assert_eq!(out.trim_end(), "bar");

    let out = run_ok(
        &url,
        &[
            "_get",
            "1.description",
            "1.project",
            "1.id",
            "1.status",
            "1.tags",
            "1.tags.TagOne",
            "1.tags.Other",
            "1.due",
            "1.due.year",
            "1.due.month",
            "1.due.day",
            "1.due.weekday",
            "1.annotations.count",
            "1.annotations.1.description",
            "1.annotations.2.description",
        ],
    );
    assert_eq!(
        out.trim_end(),
        "Buy Milk Work 1 pending TagOne TagOne  2026-12-25T00:00:00 2026 12 25 5 2 First note Second note"
    );

    let failed = task(&url, &["_get", "1.nope"]);
    assert!(!failed.status.success());
    let failed = task(&url, &["_get"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("No DOM reference specified."));

    let out = run_ok(&url, &["_unique", "project"]);
    assert_eq!(out, "Home\nWork\n");
    let out = run_ok(&url, &["project:Work", "_unique", "project"]);
    assert_eq!(out, "Work\n");
    let out = run_ok(&url, &["_unique", "id"]);
    assert_eq!(out, "1\n2\n");
    let out = run_ok(&url, &["_unique", "tags"]);
    assert_eq!(out, "TagOne\n");
    let failed = task(&url, &["_unique"]);
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("An attribute must be specified.  See 'task _columns'.")
    );
    let failed = task(&url, &["_unique", "nope"]);
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("You must specify an attribute or UDA.")
    );

    let out = run_ok(&url, &["1", "_urgency"]);
    assert!(out.starts_with("task 1 urgency "), "{out}");
    assert_eq!(out.lines().count(), 1);
    let failed = task(&url, &["project:nope", "_urgency"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("No tasks specified."));

    let out = run_ok(&url, &["colors"]);
    assert!(out.contains("Color is currently turned off"), "{out}");
    let out = run_ok(&url, &["rc._forcecolor=on", "colors"]);
    assert!(out.contains("Basic colors"), "{out}");
    assert!(out.contains("Effects"), "{out}");
    assert!(out.contains("color0 - color15"), "{out}");
    assert!(out.contains("Color cube"), "{out}");
    assert!(out.contains("Gray ramp"), "{out}");
    let out = run_ok(&url, &["rc._forcecolor=on", "colors", "legend"]);
    assert!(
        out.contains("Here are the colors currently in use:"),
        "{out}"
    );
    assert!(out.contains("color.active"), "{out}");
    let out = run_ok(&url, &["rc._forcecolor=on", "color", "red", "on", "blue"]);
    assert!(out.contains("Your sample:"), "{out}");
    assert!(out.contains("\x1b["), "{out}");

    let out = run_ok(&url, &["rc._forcecolor=on", "logo"]);
    assert!(out.contains("\x1b[48;5;"), "{out}");
    let failed = task(&url, &["rc.color=off", "logo"]);
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr)
            .contains("The logo command requires that color support is enabled.")
    );

    let out = run_ok(&url, &["news"]);
    assert!(out.contains("You are up to date!"), "{out}");

    handle.abort();
}

fn export_tasks(url: &str) -> Vec<serde_json::Value> {
    let out = run_ok(url, &["export"]);
    if let Ok(tasks) = serde_json::from_str::<Vec<serde_json::Value>>(&out) {
        return tasks;
    }
    out.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("export line json"))
        .collect()
}

fn task_by_uuid<'a>(tasks: &'a [serde_json::Value], uuid: &str) -> &'a serde_json::Value {
    tasks
        .iter()
        .find(|task| task["uuid"].as_str() == Some(uuid))
        .unwrap_or_else(|| panic!("task {uuid} missing from {tasks:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_recurrence_confirmation_cascades_and_prompts() {
    let (url, handle) = spawn_server().await;
    run_ok(
        &url,
        &[
            "add",
            "Daily",
            "series",
            "recur:daily",
            "due:yesterday",
            "+base",
        ],
    );
    let exported = export_tasks(&url);
    let template = exported
        .iter()
        .find(|task| task["status"] == "recurring")
        .expect("recurring template");
    let template_uuid = template["uuid"].as_str().unwrap().to_string();
    let mut children: Vec<serde_json::Value> = exported
        .iter()
        .filter(|task| task["parent"].as_str() == Some(template_uuid.as_str()))
        .cloned()
        .collect();
    children.sort_by_key(|task| task["id"].as_i64().unwrap_or(0));
    assert!(
        children.len() >= 2,
        "expected recurrence children: {children:?}"
    );
    let child0_id = children[0]["id"].as_i64().unwrap().to_string();
    let child0_uuid = children[0]["uuid"].as_str().unwrap().to_string();
    let child1_uuid = children[1]["uuid"].as_str().unwrap().to_string();

    // rc.recurrence.confirmation=yes propagates modify to siblings and template.
    let out = run_ok(
        &url,
        &[
            "rc.confirmation=off",
            "rc.recurrence.confirmation=yes",
            &child0_id,
            "modify",
            "project:Series",
            "+series",
        ],
    );
    assert!(out.contains("Modified 1 task."), "{out}");
    let exported = export_tasks(&url);
    for uuid in [&child0_uuid, &child1_uuid, &template_uuid] {
        let task = task_by_uuid(&exported, uuid);
        assert_eq!(task["project"], "Series", "{uuid}");
        assert!(task["tags"].as_array().unwrap().contains(&"series".into()));
    }
    run_ok(&url, &["undo"]);

    // rc.recurrence.confirmation=no appends only to the selected child.
    let out = run_ok(
        &url,
        &[
            "rc.confirmation=off",
            "rc.recurrence.confirmation=no",
            &child0_id,
            "append",
            "tail",
        ],
    );
    assert!(out.contains("Appended 1 task."), "{out}");
    let exported = export_tasks(&url);
    assert_eq!(
        task_by_uuid(&exported, &child0_uuid)["description"],
        "Daily series tail"
    );
    assert_eq!(
        task_by_uuid(&exported, &child1_uuid)["description"],
        "Daily series"
    );
    assert_eq!(
        task_by_uuid(&exported, &template_uuid)["description"],
        "Daily series"
    );
    run_ok(&url, &["undo"]);

    // Prompt mode reads confirmation from stdin and cascades when accepted.
    let output = task_with_input(
        &url,
        &[
            "rc.confirmation=off",
            &child0_id,
            "modify",
            "project:Prompted",
        ],
        "yes\n",
    );
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Do you want to modify all pending recurrences"),
        "{stdout}"
    );
    let exported = export_tasks(&url);
    for uuid in [&child0_uuid, &child1_uuid, &template_uuid] {
        assert_eq!(task_by_uuid(&exported, uuid)["project"], "Prompted");
    }
    run_ok(&url, &["undo"]);

    // Declining the prompt leaves siblings and template untouched.
    let output = task_with_input(
        &url,
        &[
            "rc.confirmation=off",
            &child0_id,
            "modify",
            "project:Declined",
        ],
        "no\n",
    );
    assert!(output.status.success());
    let exported = export_tasks(&url);
    assert_eq!(task_by_uuid(&exported, &child0_uuid)["project"], "Declined");
    assert!(
        task_by_uuid(&exported, &child1_uuid)
            .get("project")
            .is_none()
    );
    assert!(
        task_by_uuid(&exported, &template_uuid)
            .get("project")
            .is_none()
    );
    run_ok(&url, &["undo"]);

    // Annotating with confirmation cascades to the series.
    run_ok(
        &url,
        &[
            "rc.confirmation=off",
            "rc.recurrence.confirmation=yes",
            &child0_id,
            "annotate",
            "shared note",
        ],
    );
    let exported = export_tasks(&url);
    for uuid in [&child0_uuid, &child1_uuid, &template_uuid] {
        let annotations = task_by_uuid(&exported, uuid)["annotations"]
            .as_array()
            .unwrap();
        assert_eq!(annotations.len(), 1, "{uuid}");
        assert_eq!(annotations[0]["description"], "shared note");
    }
    run_ok(&url, &["undo"]);

    // Deleting a child with confirmation deletes siblings and the template too.
    let output = task_with_input(
        &url,
        &["rc.confirmation=off", &child0_id, "delete"],
        "yes\n",
    );
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let exported = export_tasks(&url);
    assert_eq!(task_by_uuid(&exported, &child0_uuid)["status"], "deleted");
    assert_eq!(task_by_uuid(&exported, &child1_uuid)["status"], "deleted");
    assert_eq!(task_by_uuid(&exported, &template_uuid)["status"], "deleted");
    run_ok(&url, &["undo"]);

    // Prepare a deleted template with deleted children for purge prompts.
    let template_id = task_by_uuid(&export_tasks(&url), &template_uuid)["id"]
        .as_i64()
        .unwrap()
        .to_string();
    run_ok(
        &url,
        &[
            "rc.confirmation=off",
            "rc.recurrence.confirmation=no",
            &template_id,
            "delete",
        ],
    );
    let exported = export_tasks(&url);
    for child in &children {
        let id = child["id"].as_i64().unwrap().to_string();
        run_ok(
            &url,
            &[
                "rc.confirmation=off",
                "rc.recurrence.confirmation=no",
                &id,
                "delete",
            ],
        );
    }
    assert_eq!(task_by_uuid(&exported, &template_uuid)["status"], "deleted");

    // recurrence.confirmation=no aborts purging a template with deleted children.
    let output = task(
        &url,
        &[
            "rc.confirmation=off",
            "rc.recurrence.confirmation=no",
            &template_id,
            "purge",
        ],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Purge operation aborted."), "{stderr}");

    // Prompt mode asks about deleted children and purges them when accepted.
    let output = task_with_input(
        &url,
        &["rc.confirmation=off", &template_id, "purge"],
        "yes\n",
    );
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("deleted children tasks will be purged as well"),
        "{stdout}"
    );
    let exported = export_tasks(&url);
    assert!(exported.iter().all(|task| {
        let uuid = task["uuid"].as_str().unwrap_or_default();
        uuid != template_uuid && !children.iter().any(|c| c["uuid"] == uuid)
    }));

    handle.abort();
}

struct HookDir {
    path: PathBuf,
    log: PathBuf,
}

impl HookDir {
    fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "taskpacifist-hooks-{prefix}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create hook dir");
        let log = path.join("hook.log");
        Self { path, log }
    }

    fn add_script(&self, name: &str, body: &str) {
        let script = self.path.join(name);
        let content = body.replace("__LOG__", &self.log.to_string_lossy());
        std::fs::write(&script, content).expect("write hook script");
        let mut permissions = std::fs::metadata(&script)
            .expect("hook script metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod hook script");
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(&self.log);
    }

    fn rc_arg(&self) -> String {
        format!("rc.hooks.location={}", self.path.display())
    }
}

impl Drop for HookDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_hooks_lifecycle_transformations_chaining_and_feedback() {
    let (url, handle) = spawn_server().await;
    let hooks = HookDir::new("lifecycle");

    hooks.add_script(
        "on-launch.01.py",
        r#"#!/usr/bin/env python3
import sys
with open("__LOG__", "a") as f:
    f.write("launch " + " ".join(sys.argv[1:]) + "\n")
print("launch feedback")
print("launch stderr", file=sys.stderr)
"#,
    );
    hooks.add_script(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
with open("__LOG__", "a") as f:
    f.write("add1 " + task["description"] + "\n")
task["description"] = task["description"] + " [h1]"
task.setdefault("tags", []).append("h1")
task["project"] = "Hooked"
task["myuda"] = "hello"
print("add hook one")
print(json.dumps(task))
"#,
    );
    hooks.add_script(
        "on-add.02.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
with open("__LOG__", "a") as f:
    f.write("add2 " + ",".join(sorted(task.get("tags", []))) + "\n")
task["tags"].append("h2")
task.setdefault("annotations", []).append(
    {"entry": task["entry"], "description": "from hook2"}
)
print("add hook two")
print(json.dumps(task))
"#,
    );
    hooks.add_script(
        "on-modify.01.py",
        r#"#!/usr/bin/env python3
import json, sys
lines = [line for line in sys.stdin.read().splitlines() if line.strip()]
original = json.loads(lines[0])
modified = json.loads(lines[1])
with open("__LOG__", "a") as f:
    f.write(
        "modify " + original["description"] + " -> " + modified["status"] + "\n"
    )
modified["project"] = "ModifiedProject"
modified.setdefault("tags", []).append("mod")
print("modify feedback")
print(json.dumps(modified))
"#,
    );
    hooks.add_script(
        "on-exit.01.py",
        r#"#!/usr/bin/env python3
import json, sys
tasks = [json.loads(line) for line in sys.stdin.read().splitlines() if line.strip()]
with open("__LOG__", "a") as f:
    f.write(
        "exit " + ",".join(sorted(t["description"] for t in tasks)) + "\n"
    )
print("exit feedback")
"#,
    );

    let rc = hooks.rc_arg();
    let output = task(&url, &[&rc, "add", "Buy", "milk"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("Created task 1."), "{stdout}");
    assert!(
        !stdout.contains("add hook one"),
        "feedback leaked to stdout: {stdout}"
    );
    for expected in [
        "launch feedback",
        "launch stderr",
        "add hook one",
        "add hook two",
        "exit feedback",
    ] {
        assert!(
            stderr.contains(expected),
            "missing {expected:?} in stderr: {stderr}"
        );
    }

    let log = hooks.log_text();
    assert!(
        log.contains("launch api:2 args:task ")
            && log.contains("command:add")
            && log.contains("rc:")
            && log.contains("data:")
            && log.contains("version:"),
        "unexpected launch args: {log}"
    );
    assert!(log.contains("add1 Buy milk"), "{log}");
    assert!(
        log.contains("add2 h1"),
        "second on-add hook did not see chained output: {log}"
    );
    assert!(
        log.contains("exit Buy milk"),
        "on-exit should receive the pre-hook task: {log}"
    );

    let exported = export_tasks(&url);
    let first = &exported[0];
    assert_eq!(first["description"], "Buy milk [h1]");
    assert_eq!(first["project"], "Hooked");
    assert_eq!(first["status"], "pending");
    assert_eq!(first["tags"], serde_json::json!(["h1", "h2"]));
    assert_eq!(first["annotations"][0]["description"], "from hook2");
    assert_eq!(first["myuda"], "hello");

    hooks.clear_log();
    let output = task(&url, &[&rc, "1", "modify", "priority:H"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("modify feedback"), "{stderr}");
    assert!(stderr.contains("exit feedback"), "{stderr}");
    let log = hooks.log_text();
    assert!(log.contains("modify Buy milk [h1] -> pending"), "{log}");
    assert!(
        log.contains("exit Buy milk [h1]"),
        "on-exit should get pre-modify-hook candidate: {log}"
    );
    let exported = export_tasks(&url);
    let first = &exported[0];
    assert_eq!(first["project"], "ModifiedProject");
    assert_eq!(first["priority"], "H");
    assert!(first["tags"].as_array().unwrap().iter().any(|t| t == "mod"));

    hooks.clear_log();
    let output = task(&url, &[&rc, "rc.confirmation=off", "1", "done"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let log = hooks.log_text();
    assert!(log.contains("modify Buy milk [h1] -> completed"), "{log}");
    assert!(log.contains("exit Buy milk [h1]"), "{log}");
    let exported = export_tasks(&url);
    assert_eq!(exported[0]["status"], "completed");
    assert_eq!(exported[0]["project"], "ModifiedProject");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_hooks_failures_abort_and_skip_exit() {
    let (url, handle) = spawn_server().await;
    let hooks = HookDir::new("failure");

    hooks.add_script(
        "on-exit.01.py",
        r#"#!/usr/bin/env python3
import sys
with open("__LOG__", "a") as f:
    f.write("exit\n")
"#,
    );
    hooks.add_script(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import sys
print("custom hook rejection")
sys.exit(1)
"#,
    );

    let rc = hooks.rc_arg();
    let output = task(&url, &[&rc, "add", "Rejected task"]);
    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("custom hook rejection"), "{stderr}");
    assert!(!stderr.contains("taskpacifist:"), "{stderr}");
    assert!(
        !hooks.log_text().contains("exit"),
        "on-exit must be skipped after hook abort"
    );
    let exported = export_tasks(&url);
    assert!(
        exported.is_empty(),
        "rejected add must roll back: {exported:?}"
    );

    hooks.clear_log();
    std::fs::remove_file(hooks.path.join("on-add.01.py")).unwrap();
    hooks.add_script(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import sys
sys.exit(2)
"#,
    );
    let output = task(&url, &[&rc, "add", "Rejected silently"]);
    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Hook Error: Expected feedback from failing hook script:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("on-add.01.py"),
        "expected hook script name in error: {stderr}"
    );
    assert!(!hooks.log_text().contains("exit"));

    hooks.clear_log();
    std::fs::remove_file(hooks.path.join("on-add.01.py")).unwrap();
    hooks.add_script(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import sys
print('{"not": "valid task"}')
"#,
    );
    let output = task(&url, &[&rc, "add", "Bad hook output"]);
    assert_eq!(output.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing 'description' attribute"),
        "{stderr}"
    );
    assert!(export_tasks(&url).is_empty());

    // Disabled hooks do not run launch, add, modify or exit hooks.
    hooks.clear_log();
    std::fs::remove_file(hooks.path.join("on-add.01.py")).unwrap();
    let output = task(&url, &[&rc, "rc.hooks=off", "add", "No hooks"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(hooks.log_text(), "");
    assert_eq!(export_tasks(&url).len(), 1);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_hooks_run_for_task_mutations_import_duplicate_and_recurrence() {
    let (url, handle) = spawn_server().await;
    let hooks = HookDir::new("mutations");

    hooks.add_script(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
with open("__LOG__", "a") as f:
    f.write("add " + task["description"] + "\n")
task.setdefault("tags", []).append("created")
print(json.dumps(task))
"#,
    );
    hooks.add_script(
        "on-modify.01.py",
        r#"#!/usr/bin/env python3
import json, sys
lines = [line for line in sys.stdin.read().splitlines() if line.strip()]
original = json.loads(lines[0])
modified = json.loads(lines[1])
with open("__LOG__", "a") as f:
    f.write(
        "modify "
        + original["description"]
        + " "
        + original["status"]
        + "->"
        + modified["status"]
        + "\n"
    )
modified.setdefault("tags", []).append("modified")
print(json.dumps(modified))
"#,
    );

    let rc = hooks.rc_arg();
    let output = task(&url, &[&rc, "add", "Task one"]);
    assert!(output.status.success(), "{output:?}");
    let output = task(&url, &[&rc, "1", "start"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let output = task(&url, &[&rc, "1", "stop"]);
    assert!(output.status.success());
    let output = task(&url, &[&rc, "1", "annotate", "note"]);
    assert!(output.status.success());
    let output = task(&url, &[&rc, "1", "denotate", "note"]);
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let output = task(&url, &[&rc, "1", "duplicate"]);
    assert!(output.status.success());
    let mut exported = export_tasks(&url);
    assert_eq!(exported.len(), 2);
    let copy = exported
        .iter()
        .find(|t| t["description"] == "Task one" && t["id"] == 2)
        .expect("duplicate task");
    assert!(
        copy["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "created")
    );
    assert!(
        copy["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "modified"),
        "duplicate should not inherit modify hook tag yet: {copy:?}"
    );

    let output = task(&url, &[&rc, "rc.confirmation=off", "1", "delete"]);
    assert!(output.status.success());
    exported = export_tasks(&url);
    let deleted = exported
        .iter()
        .find(|t| t["status"] == "deleted")
        .unwrap_or_else(|| panic!("deleted task missing: {exported:?}"));
    assert_eq!(deleted["description"], "Task one");
    let log = hooks.log_text();
    assert!(log.contains("modify Task one pending->pending"), "{log}");
    assert!(log.contains("modify Task one pending->deleted"), "{log}");
    assert!(
        log.contains("add Task one"),
        "duplicate triggers on-add: {log}"
    );

    // Recurring materialization on list/export triggers on-add for new children
    // and on-modify for the template mask.
    let output = task(
        &url,
        &[&rc, "add", "Water plants", "due:2026-01-01", "recur:daily"],
    );
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    hooks.clear_log();
    let _ = run_ok(&url, &[&rc, "list"]);
    let log = hooks.log_text();
    assert!(log.contains("add Water plants"), "new child hook: {log}");
    assert!(
        log.contains("modify Water plants recurring->recurring"),
        "template mask hook: {log}"
    );
    let exported = export_tasks(&url);
    let child = exported
        .iter()
        .find(|t| t["description"] == "Water plants" && t["status"] == "pending")
        .expect("materialized child");
    assert!(
        child["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "created")
    );
    let template = exported
        .iter()
        .find(|t| t["status"] == "recurring")
        .expect("template");
    assert!(template["mask"].as_str().is_some());

    // Import triggers on-add for new tasks and on-modify for merged tasks.
    hooks.clear_log();
    let import_body = serde_json::json!([
        {
            "uuid": "11111111-1111-4111-8111-111111111111",
            "description": "Imported new",
            "status": "pending",
            "entry": "2026-01-01T00:00:00Z"
        },
        {
            "uuid": child["uuid"],
            "description": "Imported merge",
            "status": "pending",
            "entry": "2026-01-01T00:00:00Z"
        }
    ]);
    let client = reqwest::Client::new();
    let mut import_url = reqwest::Url::parse(&format!("{url}/api/v1/import")).expect("parse url");
    import_url
        .query_pairs_mut()
        .append_pair("rc", &format!("hooks.location={}", hooks.path.display()));
    let response = client
        .post(import_url)
        .json(&import_body)
        .send()
        .await
        .expect("import request");
    assert!(response.status().is_success(), "{}", response.status());
    let log = hooks.log_text();
    assert!(log.contains("add Imported new"), "{log}");
    assert!(log.contains("modify Water plants"), "{log}");

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tp_server_command_starts_embedded_server_and_shuts_down_gracefully() {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe");
    let addr = probe.local_addr().expect("probe addr");
    drop(probe);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let db_path = std::env::temp_dir().join(format!(
        "taskpacifist-tp-server-{}-{nanos}.db",
        std::process::id()
    ));
    let listen = addr.to_string();
    let child = Command::new(env!("CARGO_BIN_EXE_tp"))
        .env_remove("TASKPACIFIST_TOKEN")
        .env_remove("TASKPACIFIST_TOKENS")
        .env_remove("TASKPACIFIST_URL")
        .env_remove("TASKPACIFIST_BACKUP_DIR")
        .env("TASKPACIFIST_ADDR", "127.0.0.1:1")
        .args([
            "server",
            "--addr",
            &listen,
            "--db",
            db_path.to_str().expect("db path"),
            "--timezone",
            "UTC",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn tp server");

    let url = format!("http://{addr}");
    let client = reqwest::Client::new();
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(response) = client.get(format!("{url}/health")).send().await
            && response.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(ready, "embedded server did not become healthy");

    let out = run_ok(&url, &["add", "Served by tp server"]);
    assert!(out.contains("Created task 1."), "{out}");

    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(kill_status.success());
    let output = child.wait_with_output().expect("wait for tp server");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("shutdown signal received"), "{stdout}");
    assert!(stdout.contains("server stopped"), "{stdout}");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn tp_server_help_and_invalid_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_tp"))
        .args(["server", "--help"])
        .output()
        .expect("run tp server --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Usage: tp server [options]"), "{stdout}");
    assert!(stdout.contains("--addr"), "{stdout}");

    let output = Command::new(env!("CARGO_BIN_EXE_tp"))
        .args(["server", "--not-a-flag"])
        .output()
        .expect("run tp server bad flag");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Unknown server option"), "{stderr}");

    let output = Command::new(env!("CARGO_BIN_EXE_tp"))
        .args(["server", "--backup-keep", "abc"])
        .output()
        .expect("run tp server bad keep");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Invalid value for --backup-keep"),
        "{stderr}"
    );
}

#[test]
fn cli_reports_friendly_error_when_server_is_unreachable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind temporary listener");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    let url = format!("http://{addr}");
    let output = task(&url, &["list"]);
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "Unable to connect to the Taskpacifist server at {url}/api/v1."
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "Make sure the server is running and that TASKPACIFIST_URL is set correctly."
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("error sending request"), "{stderr}");
}
