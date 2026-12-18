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
    assert!(out.contains("Calendar "), "{out}");
    let out = run_ok(&url, &["burndown"]);
    assert!(out.contains("Date") && out.contains("Pending"), "{out}");

    handle.abort();
}
