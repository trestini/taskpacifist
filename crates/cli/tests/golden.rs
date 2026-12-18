use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use taskpacifist_server::{build_router, open_state};

const OUR_BIN: &str = env!("CARGO_BIN_EXE_tp");

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "taskpacifist-{prefix}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Golden {
    url: String,
    handle: tokio::task::JoinHandle<()>,
    _temp: TempDir,
    taskrc: PathBuf,
}

impl Golden {
    async fn start(prefix: &str) -> Option<Self> {
        let version = Command::new("task")
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !version.status.success() {
            return None;
        }
        let version = String::from_utf8_lossy(&version.stdout);
        if !version.trim().starts_with("3.") {
            eprintln!(
                "skipping golden tests: Taskwarrior 3.x is required, found {}",
                version.trim()
            );
            return None;
        }

        let temp = TempDir::new(prefix);
        let data_dir = temp.0.join("data");
        std::fs::create_dir_all(&data_dir).expect("create data dir");
        let taskrc = temp.0.join("taskrc");
        std::fs::write(&taskrc, format!("data.location={}\n", data_dir.display()))
            .expect("write taskrc");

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

        Some(Self {
            url: format!("http://{addr}"),
            handle,
            _temp: temp,
            taskrc,
        })
    }

    fn real(&self, args: &[&str]) -> Output {
        Command::new("task")
            .env("TASKRC", &self.taskrc)
            .env("TZ", "UTC")
            .env_remove("TASKDATA")
            .stdin(Stdio::null())
            .args(["rc.confirmation=off", "rc.verbose=nothing"])
            .args(args)
            .output()
            .expect("run real task")
    }

    fn ours(&self, args: &[&str]) -> Output {
        Command::new(OUR_BIN)
            .env("TASKPACIFIST_URL", &self.url)
            .env("TZ", "UTC")
            .env_remove("TASKPACIFIST_TOKEN")
            .stdin(Stdio::null())
            .arg("rc.confirmation=off")
            .args(args)
            .output()
            .expect("run our task")
    }

    fn both_ok(&self, args: &[&str]) {
        for (label, output) in [
            ("real task", self.real(args)),
            ("taskpacifist", self.ours(args)),
        ] {
            assert!(
                output.status.success(),
                "{label} failed for {args:?}: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn both_add(&self, args: &[&str]) {
        let mut full = vec!["add"];
        full.extend_from_slice(args);
        self.both_ok(&full);
    }

    fn real_export(&self, filter: &[&str]) -> Vec<Value> {
        let mut args: Vec<&str> = Vec::new();
        args.push("rc.json.array=on");
        args.extend_from_slice(filter);
        args.push("export");
        let output = self.real(&args);
        assert!(
            output.status.success(),
            "real export failed for {filter:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "real export is not a JSON array: {e}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }

    fn our_export(&self, filter: &[&str]) -> Vec<Value> {
        let mut args = vec!["export"];
        args.extend_from_slice(filter);
        let output = self.ours(&args);
        assert!(
            output.status.success(),
            "taskpacifist export failed for {filter:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "taskpacifist export is not a JSON array: {e}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }
}

impl Drop for Golden {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn string_field(task: &Value, key: &str) -> Option<String> {
    task.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn strings_field(task: &Value, key: &str) -> Vec<String> {
    task.get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq)]
struct Normalized {
    description: String,
    status: String,
    project: Option<String>,
    priority: Option<String>,
    due: Option<String>,
    scheduled: Option<String>,
    wait: Option<String>,
    until: Option<String>,
    tags: Vec<String>,
    annotations: Vec<String>,
    depends: Vec<String>,
    urgency: f64,
}

impl Normalized {
    fn sort_key(&self) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            self.description,
            self.status,
            self.project,
            self.priority,
            self.due,
            self.scheduled,
            self.wait,
            self.until,
            self.tags,
            self.annotations,
            self.depends
        )
    }
}

fn normalize(tasks: &[Value]) -> Vec<Normalized> {
    let descriptions: HashMap<String, String> = tasks
        .iter()
        .filter_map(|t| Some((string_field(t, "uuid")?, string_field(t, "description")?)))
        .collect();
    let mut out: Vec<Normalized> = tasks
        .iter()
        .map(|task| {
            let depends = match task.get("depends") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|uuid| {
                        descriptions
                            .get(uuid)
                            .cloned()
                            .unwrap_or_else(|| "<external dependency>".to_string())
                    })
                    .collect(),
                Some(Value::String(raw)) => raw
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|uuid| {
                        descriptions
                            .get(uuid)
                            .cloned()
                            .unwrap_or_else(|| "<external dependency>".to_string())
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let mut tags = strings_field(task, "tags");
            tags.sort();
            let annotations = task
                .get("annotations")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|a| string_field(a, "description"))
                        .collect()
                })
                .unwrap_or_default();
            Normalized {
                description: string_field(task, "description").unwrap_or_default(),
                status: string_field(task, "status").unwrap_or_default(),
                project: string_field(task, "project"),
                priority: string_field(task, "priority"),
                due: string_field(task, "due"),
                scheduled: string_field(task, "scheduled"),
                wait: string_field(task, "wait"),
                until: string_field(task, "until"),
                tags,
                annotations,
                depends,
                urgency: task.get("urgency").and_then(|v| v.as_f64()).unwrap_or(0.0),
            }
        })
        .collect();
    out.sort_by_key(Normalized::sort_key);
    out
}

fn assert_exports_match(real: &[Value], ours: &[Value], context: &str) {
    let real = normalize(real);
    let ours = normalize(ours);
    assert_eq!(
        real.len(),
        ours.len(),
        "{context}: different number of exported tasks\nreal={real:#?}\nours={ours:#?}"
    );
    for (r, o) in real.iter().zip(ours.iter()) {
        assert_eq!(
            r.sort_key(),
            o.sort_key(),
            "{context}: export mismatch\nreal={r:#?}\nours={o:#?}"
        );
        assert!(
            (r.urgency - o.urgency).abs() < 0.02,
            "{context}: urgency mismatch for '{}': real={} ours={}",
            r.description,
            r.urgency,
            o.urgency
        );
    }
}

const FIXTURE: &[&[&str]] = &[
    &[
        "Buy milk",
        "project:Home",
        "+errand",
        "priority:M",
        "due:2026-12-20",
    ],
    &[
        "Write report",
        "project:Work",
        "+urgent",
        "priority:H",
        "due:2026-12-20T15:30",
        "scheduled:2026-12-19T09:00",
        "until:2027-01-01",
    ],
    &["Call mom", "project:Home", "+family", "due:tomorrow"],
    &["Pay bills", "project:Finance", "due:eom", "wait:2026-12-25"],
    &["Read book", "+leisure"],
    &[
        "Plan trip",
        "project:Personal",
        "due:eow",
        "scheduled:2026-12-18",
    ],
    &["Yearly review", "project:Work", "due:eoy"],
    &["Overdue item", "project:Work", "due:2026-12-01", "+urgent"],
    &["Done task", "project:Home", "+errand"],
    &["Deleted task", "project:Work"],
    &["Dependency parent"],
    &["Dependent child", "depends:11", "priority:L"],
];

const FILTERS: &[&[&str]] = &[
    &["project:Home"],
    &["project.not:Home"],
    &["project.is:Home"],
    &["project.isnt:Home"],
    &["project:home"],
    &["+errand"],
    &["-errand"],
    &["+urgent"],
    &["-urgent"],
    &["priority:H"],
    &["priority.not:H"],
    &["status:pending"],
    &["status:waiting"],
    &["status:completed"],
    &["status:deleted"],
    &["+PENDING"],
    &["+WAITING"],
    &["+OVERDUE"],
    &["+DUETODAY"],
    &["+TODAY"],
    &["+TOMORROW"],
    &["+READY"],
    &["+BLOCKED"],
    &["+UNBLOCKED"],
    &["+TAGGED"],
    &["+ANNOTATED"],
    &["+PROJECT"],
    &["+PRIORITY"],
    &["+SCHEDULED"],
    &["+UNTIL"],
    &["+DUE"],
    &["+WEEK"],
    &["+MONTH"],
    &["+YEAR"],
    &["due.before:2026-12-21"],
    &["due.after:2026-12-19"],
    &["due.by:2026-12-20"],
    &["urgency.above:10"],
    &["description.contains:milk"],
    &["description.contains:Milk"],
    &["description:milk"],
    &["description.has:milk"],
    &["description.startswith:Buy"],
    &["description.endswith:task"],
    &["(", "project:Home", "or", "project:Work", ")"],
    &["project:Home", "or", "project:Work"],
    &["project:Home", "+errand"],
    &["(", "project:Home", "or", "project:Work", ")", "+urgent"],
];

async fn build_fixture(golden: &Golden) {
    for args in FIXTURE {
        golden.both_add(args);
    }
    golden.both_ok(&["1", "annotate", "note one"]);
    golden.both_ok(&["9", "done"]);
    golden.both_ok(&["10", "delete"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_export_and_filters_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-query").await else {
        return;
    };
    build_fixture(&golden).await;

    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "full export",
    );

    for filter in FILTERS {
        assert_exports_match(
            &golden.real_export(filter),
            &golden.our_export(filter),
            &format!("filter {filter:?}"),
        );

        let mut real_count_args = filter.to_vec();
        real_count_args.push("count");
        let real = golden.real(&real_count_args);
        assert!(real.status.success(), "real count failed for {filter:?}");
        let mut our_count_args = vec!["count"];
        our_count_args.extend_from_slice(filter);
        let ours = golden.ours(&our_count_args);
        assert!(ours.status.success(), "our count failed for {filter:?}");
        assert_eq!(
            String::from_utf8_lossy(&real.stdout).trim(),
            String::from_utf8_lossy(&ours.stdout).trim(),
            "count mismatch for {filter:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_urgency_configuration_and_inheritance_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-urgency").await else {
        return;
    };
    golden.both_add(&["Base task"]);
    golden.both_add(&[
        "Proj task",
        "project:foo.bar",
        "priority:H",
        "+next",
        "+mytag",
    ]);
    golden.both_add(&["Blocked child", "depends:2"]);
    golden.both_add(&["Keyword alpha task", "project:foo"]);

    let cases: &[&[&str]] = &[
        &[
            "rc.urgency.project.coefficient=10",
            "rc.urgency.blocked.coefficient=0",
            "rc.urgency.blocking.coefficient=0",
            "rc.urgency.uda.priority.H.coefficient=1",
            "rc.urgency.user.tag.next.coefficient=0",
            "rc.urgency.user.tag.mytag.coefficient=2",
            "rc.urgency.user.project.foo.coefficient=3",
            "rc.urgency.user.keyword.alpha.coefficient=4",
        ],
        &["rc.urgency.inherit=on"],
        &[
            "rc.urgency.age.max=0",
            "rc.urgency.uda.priority.coefficient=7",
        ],
    ];

    for case in cases {
        let real = golden.real_export(case);
        let ours = golden.our_export(case);
        assert_exports_match(&real, &ours, &format!("urgency overrides {case:?}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_date_expressions_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-dates").await else {
        return;
    };
    let expressions = [
        "2026-12-20",
        "2026-12-20T15:30",
        "2026-12-20T15:30:00",
        "2026-12-20T15:30:00-03:00",
        "20261220T153000Z",
        "tomorrow",
        "today",
        "yesterday",
        "eod",
        "sow",
        "eow",
        "som",
        "eom",
        "soq",
        "eoq",
        "soy",
        "eoy",
        "mon",
        "tue",
        "wed",
        "thu",
        "fri",
        "sat",
        "sun",
        "monday",
        "friday",
    ];
    for (idx, expression) in expressions.iter().enumerate() {
        let description = format!("date-{idx}");
        let due = format!("due:{expression}");
        golden.both_add(&[&description, &due]);
    }
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "date expressions",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_modify_annotate_start_duplicate_and_undo_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-actions").await else {
        return;
    };
    golden.both_add(&[
        "Edit me",
        "project:Home",
        "+old",
        "priority:M",
        "due:2026-12-20",
    ]);
    golden.both_add(&["Second", "project:Work"]);
    golden.both_ok(&["1", "annotate", "first note"]);
    golden.both_ok(&["1", "annotate", "second note"]);

    let check = |label: &str| {
        assert_exports_match(&golden.real_export(&[]), &golden.our_export(&[]), label);
    };
    check("after add and annotate");

    golden.both_ok(&[
        "1",
        "modify",
        "project:Work",
        "+new",
        "-old",
        "priority:H",
        "due:2026-12-25T10:00",
        "scheduled:2026-12-19",
    ]);
    check("after modify");

    golden.both_ok(&["1", "modify", "depends:2"]);
    check("after depends add");
    golden.both_ok(&["1", "modify", "depends:-2"]);
    check("after depends remove");

    golden.both_ok(&["1", "start"]);
    check("after start");
    golden.both_ok(&["1", "stop"]);
    check("after stop");

    golden.both_ok(&["1", "denotate", "first"]);
    check("after denotate");

    golden.both_ok(&["1", "duplicate"]);
    check("after duplicate");

    golden.both_ok(&["2", "done"]);
    check("after done");
    golden.both_ok(&["undo"]);
    check("after undo");
}
