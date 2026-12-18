use std::collections::HashMap;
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
