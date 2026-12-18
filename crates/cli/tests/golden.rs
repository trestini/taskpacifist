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
    hooks_dir: PathBuf,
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
        let hooks_dir = data_dir.join("hooks");
        std::fs::create_dir_all(&hooks_dir).expect("create hooks dir");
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
            hooks_dir,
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
            .env("TASKRC", &self.taskrc)
            .env("TZ", "UTC")
            .env_remove("TASKPACIFIST_TOKEN")
            .stdin(Stdio::null())
            .arg("rc.confirmation=off")
            .arg(format!("rc.hooks.location={}", self.hooks_dir.display()))
            .args(args)
            .output()
            .expect("run our task")
    }

    fn real_with_input(&self, args: &[&str], input: &str) -> Output {
        use std::io::Write as _;
        let mut child = Command::new("task")
            .env("TASKRC", &self.taskrc)
            .env("TZ", "UTC")
            .env_remove("TASKDATA")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["rc.confirmation=off", "rc.verbose=nothing"])
            .args(args)
            .spawn()
            .expect("spawn real task");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write real stdin");
        child.wait_with_output().expect("wait for real task")
    }

    fn ours_with_input(&self, args: &[&str], input: &str) -> Output {
        use std::io::Write as _;
        let mut child = Command::new(OUR_BIN)
            .env("TASKPACIFIST_URL", &self.url)
            .env("TASKRC", &self.taskrc)
            .env("TZ", "UTC")
            .env_remove("TASKPACIFIST_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .arg("rc.confirmation=off")
            .arg(format!("rc.hooks.location={}", self.hooks_dir.display()))
            .args(args)
            .spawn()
            .expect("spawn our task");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write our stdin");
        child.wait_with_output().expect("wait for our task")
    }

    fn real_verbose(&self, args: &[&str]) -> Output {
        Command::new("task")
            .env("TASKRC", &self.taskrc)
            .env("TZ", "UTC")
            .env_remove("TASKDATA")
            .stdin(Stdio::null())
            .arg("rc.confirmation=off")
            .args(args)
            .output()
            .expect("run real task")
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

    fn add_hook(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.hooks_dir.join(name);
        std::fs::write(&path, body).expect("write golden hook");
        let mut permissions = std::fs::metadata(&path)
            .expect("hook metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("chmod golden hook");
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
    recur: Option<String>,
    rtype: Option<String>,
    mask: Option<String>,
    imask: Option<i64>,
    parent: Option<String>,
    urgency: f64,
}

impl Normalized {
    fn sort_key(&self) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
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
            self.depends,
            self.recur,
            self.rtype,
            self.mask,
            self.imask,
            self.parent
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
            let parent = string_field(task, "parent").map(|uuid| {
                descriptions
                    .get(&uuid)
                    .cloned()
                    .unwrap_or_else(|| "<external parent>".to_string())
            });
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
                recur: string_field(task, "recur"),
                rtype: string_field(task, "rtype"),
                mask: string_field(task, "mask"),
                imask: task.get("imask").and_then(|v| v.as_i64()),
                parent,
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

fn pending_uuid_for_imask(tasks: &[Value], imask: i64) -> String {
    tasks
        .iter()
        .find(|t| {
            t.get("status").and_then(|v| v.as_str()) == Some("pending")
                && t.get("imask").and_then(|v| v.as_i64()) == Some(imask)
        })
        .and_then(|t| string_field(t, "uuid"))
        .unwrap_or_else(|| panic!("no pending task with imask {imask} in {tasks:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_recurrence_templates_masks_and_completion_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-recurrence").await else {
        return;
    };
    golden.both_add(&[
        "Water plants",
        "recur:daily",
        "due:yesterday",
        "project:Home",
        "+garden",
        "priority:M",
    ]);

    let real = golden.real_export(&[]);
    let ours = golden.our_export(&[]);
    assert_exports_match(&real, &ours, "recurrence after add");

    let real_child = pending_uuid_for_imask(&real, 0);
    let our_child = pending_uuid_for_imask(&ours, 0);
    let out = golden.real(&[&format!("uuid:{real_child}"), "done"]);
    assert!(
        out.status.success(),
        "real complete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = golden.ours(&[&format!("uuid:{our_child}"), "done"]);
    assert!(
        out.status.success(),
        "our complete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let real = golden.real_export(&[]);
    let ours = golden.our_export(&[]);
    assert_exports_match(&real, &ours, "recurrence after completing child 0");

    let real_child = pending_uuid_for_imask(&real, 1);
    let our_child = pending_uuid_for_imask(&ours, 1);
    let out = golden.real(&[&format!("uuid:{real_child}"), "delete"]);
    assert!(
        out.status.success(),
        "real delete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = golden.ours(&[&format!("uuid:{our_child}"), "delete"]);
    assert!(
        out.status.success(),
        "our delete failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let real = golden.real_export(&[]);
    let ours = golden.our_export(&[]);
    assert_exports_match(&real, &ours, "recurrence after deleting child 1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_recurrence_variants_until_and_duplicates_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-recurrence-variants").await else {
        return;
    };
    golden.both_add(&[
        "Wait series",
        "recur:daily",
        "due:2026-12-20",
        "scheduled:2026-12-19",
        "wait:2026-12-25",
    ]);
    golden.both_add(&[
        "Month end",
        "recur:monthly",
        "due:2026-01-31",
        "until:2026-04-30",
    ]);
    golden.both_add(&[
        "Old until",
        "recur:daily",
        "due:2026-12-10",
        "until:2026-12-12",
    ]);
    golden.both_add(&["Limit series", "recur:daily", "due:tomorrow"]);

    let check = |label: &str, filters: &[&str]| {
        let real = golden.real_export(filters);
        let ours = golden.our_export(filters);
        assert_exports_match(&real, &ours, label);
        (real, ours)
    };

    let (real, ours) = check("variants first export", &[]);
    let (_, _) = check("variants second export", &[]);
    let (real_limited, ours_limited) = check(
        "variants with recurrence limit 2",
        &["rc.recurrence.limit=2"],
    );

    // Duplicate a pending recurring child and a recurring template.
    let real_child = pending_uuid_for_imask(&real, 0);
    let our_child = pending_uuid_for_imask(&ours, 0);
    for (engine, uuid) in [("real", &real_child), ("our", &our_child)] {
        let output = if engine == "real" {
            golden.real(&[&format!("uuid:{uuid}"), "duplicate"])
        } else {
            golden.ours(&[&format!("uuid:{uuid}"), "duplicate"])
        };
        assert!(
            output.status.success(),
            "{engine} duplicate child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    check("after duplicate child", &[]);

    let find_template = |tasks: &[Value], description: &str| {
        tasks
            .iter()
            .find(|t| {
                t.get("status").and_then(|v| v.as_str()) == Some("recurring")
                    && string_field(t, "description").as_deref() == Some(description)
            })
            .and_then(|t| string_field(t, "uuid"))
            .unwrap_or_else(|| panic!("template {description} not found"))
    };
    let real_template = find_template(&real, "Limit series");
    let our_template = find_template(&ours, "Limit series");
    for (engine, uuid) in [("real", &real_template), ("our", &our_template)] {
        let output = if engine == "real" {
            golden.real(&[&format!("uuid:{uuid}"), "duplicate"])
        } else {
            golden.ours(&[&format!("uuid:{uuid}"), "duplicate"])
        };
        assert!(
            output.status.success(),
            "{engine} duplicate template failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    check("after duplicate template", &[]);

    // Filter views over recurrence templates and children.
    check("filter template", &["+TEMPLATE"]);
    check("filter child", &["+CHILD"]);
    check("filter pending", &["status:pending"]);
    let _ = (real_limited, ours_limited);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_calc_expressions_match_taskwarrior() {
    let Some(golden) = Golden::start("calc").await else {
        return;
    };
    for expression in [
        "1+2",
        "10/4",
        "2d",
        "3 > 2",
        "2 < 3",
        "true and false",
        "false or true",
        "\"abc\"",
        "abc",
        "1 + 2 * 3",
        "(1 + 2) * 3",
        "2d + 3d",
    ] {
        let real = golden.real(&["calc", expression]);
        let ours = golden.ours(&["calc", expression]);
        assert!(real.status.success(), "real calc {expression}: {:?}", real);
        assert!(ours.status.success(), "our calc {expression}: {:?}", ours);
        assert_eq!(
            String::from_utf8_lossy(&ours.stdout).trim(),
            String::from_utf8_lossy(&real.stdout).trim(),
            "calc {expression}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_search_case_sensitivity_matches_taskwarrior() {
    let Some(golden) = Golden::start("golden-case").await else {
        return;
    };
    golden.both_add(&["Buy", "Milk", "project:Work", "+TagOne"]);
    golden.both_add(&["buy", "bread", "project:work", "+tagone"]);
    golden.both_ok(&["1", "annotate", "Note", "For", "MILK"]);

    let filters = [
        "milk",
        "Milk",
        "project:WORK",
        "project:Work",
        "project.has:WORK",
        "description.has:MILK",
        "description.hasnt:MILK",
        "description.word:milk",
        "description.word:buy",
        "description.left:Buy",
        "description.right:bread",
        "+TagOne",
        "+tagone",
        "/MILK/",
        "status:PENDING",
    ];
    for setting in ["no", "yes"] {
        let rc = format!("rc.search.case.sensitive={setting}");
        for filter in filters {
            let real = golden.real(&[&rc, filter, "count"]);
            let ours = golden.ours(&[&rc, filter, "count"]);
            assert!(real.status.success(), "real count {filter}: {:?}", real);
            assert!(ours.status.success(), "our count {filter}: {:?}", ours);
            assert_eq!(
                String::from_utf8_lossy(&ours.stdout).trim(),
                String::from_utf8_lossy(&real.stdout).trim(),
                "filter {filter} with {setting}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_metadata_and_inspection_commands_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-meta").await else {
        return;
    };
    golden.both_add(&[
        "Buy",
        "Milk",
        "project:Work",
        "+TagTwo",
        "+TagOne",
        "priority:H",
        "due:2026-12-25",
    ]);
    golden.both_add(&["Call", "Mom", "project:Home"]);
    golden.both_ok(&["1", "annotate", "First", "note"]);
    golden.both_ok(&["1", "annotate", "Second", "note"]);

    let compare = |args: &[&str]| {
        let real = golden.real(args);
        let ours = golden.ours(args);
        assert!(
            real.status.success(),
            "real {args:?} failed: {}",
            String::from_utf8_lossy(&real.stderr)
        );
        assert!(
            ours.status.success(),
            "ours {args:?} failed: {}",
            String::from_utf8_lossy(&ours.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&real.stdout),
            "args {args:?}"
        );
    };

    compare(&["_aliases"]);
    compare(&["_zshattributes"]);
    compare(&["_unique", "project"]);
    compare(&["_unique", "description"]);
    compare(&["_unique", "id"]);
    compare(&["_unique", "tags"]);
    compare(&["_unique", "priority"]);
    compare(&["_unique", "status"]);
    compare(&["project:Work", "_unique", "project"]);
    compare(&[
        "_get",
        "1.description",
        "1.project",
        "1.id",
        "1.status",
        "1.tags",
        "1.tags.TagOne",
        "1.due",
        "1.due.year",
        "1.due.month",
        "1.due.day",
        "1.due.weekday",
        "1.annotations.count",
        "1.annotations.1.description",
        "1.annotations.2.description",
        "2.project",
    ]);
    compare(&["_get", "rc.sort"]);

    let real = golden.real(&["_urgency"]);
    let ours = golden.ours(&["_urgency"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    let mut real_lines: Vec<String> = String::from_utf8_lossy(&real.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    let mut our_lines: Vec<String> = String::from_utf8_lossy(&ours.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    real_lines.sort();
    our_lines.sort();
    assert_eq!(our_lines, real_lines, "_urgency output");
}

fn recurring_template_uuid(tasks: &[Value]) -> String {
    tasks
        .iter()
        .find(|t| t.get("status").and_then(|v| v.as_str()) == Some("recurring"))
        .and_then(|t| string_field(t, "uuid"))
        .unwrap_or_else(|| panic!("no recurring template in {tasks:?}"))
}

fn pending_children_for_template(tasks: &[Value], template_uuid: &str) -> Vec<String> {
    let mut children: Vec<(i64, String)> = tasks
        .iter()
        .filter(|t| {
            string_field(t, "parent").as_deref() == Some(template_uuid)
                && t.get("status").and_then(|v| v.as_str()) == Some("pending")
        })
        .filter_map(|t| {
            Some((
                t.get("imask").and_then(|v| v.as_i64()).unwrap_or(0),
                string_field(t, "uuid")?,
            ))
        })
        .collect();
    children.sort_by_key(|(imask, _)| *imask);
    children.into_iter().map(|(_, uuid)| uuid).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_recurrence_confirmation_cascades_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-recurrence-confirm").await else {
        return;
    };
    let check = |context: &str| {
        let real = golden.real_export(&[]);
        let ours = golden.our_export(&[]);
        assert_exports_match(&real, &ours, context);
    };
    let run_pair = |real_args: &[&str], our_args: &[&str], context: &str| {
        let real = golden.real(real_args);
        assert!(
            real.status.success(),
            "real {context} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&real.stdout),
            String::from_utf8_lossy(&real.stderr)
        );
        let ours = golden.ours(our_args);
        assert!(
            ours.status.success(),
            "ours {context} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&ours.stderr)
        );
        check(context);
    };
    let run_pair_input = |real_args: &[&str], our_args: &[&str], input: &str, context: &str| {
        let real = golden.real_with_input(real_args, input);
        assert!(
            real.status.success(),
            "real {context} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&real.stdout),
            String::from_utf8_lossy(&real.stderr)
        );
        let ours = golden.ours_with_input(our_args, input);
        assert!(
            ours.status.success(),
            "ours {context} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&ours.stderr)
        );
        check(context);
    };

    golden.both_add(&["Series", "recur:daily", "due:yesterday", "+base"]);
    check("after add recurring");

    let real_tasks = golden.real_export(&[]);
    let our_tasks = golden.our_export(&[]);
    let mut real_uuid0 = pending_uuid_for_imask(&real_tasks, 0);
    let mut our_uuid0 = pending_uuid_for_imask(&our_tasks, 0);

    run_pair(
        &[
            "rc.recurrence.confirmation=no",
            &real_uuid0,
            "modify",
            "project:NoCascade",
            "+no",
        ],
        &[
            "rc.recurrence.confirmation=no",
            &our_uuid0,
            "modify",
            "project:NoCascade",
            "+no",
        ],
        "modify child without cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo no-cascade modify");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &[
            "rc.recurrence.confirmation=yes",
            &real_uuid0,
            "modify",
            "project:Cascade",
            "+cascade",
        ],
        &[
            "rc.recurrence.confirmation=yes",
            &our_uuid0,
            "modify",
            "project:Cascade",
            "+cascade",
        ],
        "modify child with cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo cascade modify");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &[
            "rc.recurrence.confirmation=yes",
            &real_uuid0,
            "append",
            "tail",
        ],
        &[
            "rc.recurrence.confirmation=yes",
            &our_uuid0,
            "append",
            "tail",
        ],
        "append with cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo cascade append");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &[
            "rc.recurrence.confirmation=yes",
            &real_uuid0,
            "prepend",
            "head",
        ],
        &[
            "rc.recurrence.confirmation=yes",
            &our_uuid0,
            "prepend",
            "head",
        ],
        "prepend with cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo cascade prepend");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &[
            "rc.recurrence.confirmation=yes",
            &real_uuid0,
            "annotate",
            "shared note",
        ],
        &[
            "rc.recurrence.confirmation=yes",
            &our_uuid0,
            "annotate",
            "shared note",
        ],
        "annotate with cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo cascade annotate");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &["rc.recurrence.confirmation=no", &real_uuid0, "delete"],
        &["rc.recurrence.confirmation=no", &our_uuid0, "delete"],
        "delete child without cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo no-cascade delete");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair(
        &["rc.recurrence.confirmation=yes", &real_uuid0, "delete"],
        &["rc.recurrence.confirmation=yes", &our_uuid0, "delete"],
        "delete child with cascade",
    );
    golden.both_ok(&["undo"]);
    check("after undo cascade delete");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair_input(
        &[
            "rc.recurrence.confirmation=prompt",
            &real_uuid0,
            "modify",
            "project:PromptYes",
        ],
        &[
            "rc.recurrence.confirmation=prompt",
            &our_uuid0,
            "modify",
            "project:PromptYes",
        ],
        "yes\n",
        "prompt yes modify",
    );
    golden.both_ok(&["undo"]);
    check("after undo prompt yes modify");
    real_uuid0 = pending_uuid_for_imask(&golden.real_export(&[]), 0);
    our_uuid0 = pending_uuid_for_imask(&golden.our_export(&[]), 0);

    run_pair_input(
        &[
            "rc.recurrence.confirmation=prompt",
            &real_uuid0,
            "append",
            "declined",
        ],
        &[
            "rc.recurrence.confirmation=prompt",
            &our_uuid0,
            "append",
            "declined",
        ],
        "no\n",
        "prompt no append",
    );
    golden.both_ok(&["undo"]);
    check("after undo prompt no append");

    // Purge workflow: delete template, fail while children are pending, then
    // delete children and confirm purging the template and its children.
    let real_template = recurring_template_uuid(&golden.real_export(&[]));
    let our_template = recurring_template_uuid(&golden.our_export(&[]));
    run_pair(
        &["rc.recurrence.confirmation=no", &real_template, "delete"],
        &["rc.recurrence.confirmation=no", &our_template, "delete"],
        "delete template without cascade",
    );

    let real_pending = golden.real(&[&real_template, "purge"]);
    let our_pending = golden.ours(&[&our_template, "purge"]);
    assert!(!real_pending.status.success());
    assert!(!our_pending.status.success());
    let real_error = format!(
        "{}{}",
        String::from_utf8_lossy(&real_pending.stdout),
        String::from_utf8_lossy(&real_pending.stderr)
    );
    let our_error = format!(
        "{}{}",
        String::from_utf8_lossy(&our_pending.stdout),
        String::from_utf8_lossy(&our_pending.stderr)
    );
    assert!(
        real_error.contains("is a recurrence template"),
        "{real_error}"
    );
    assert!(
        our_error.contains("is a recurrence template"),
        "{our_error}"
    );
    assert!(
        our_error.contains("must be deleted before it can be purged"),
        "{our_error}"
    );

    let real_children = pending_children_for_template(&golden.real_export(&[]), &real_template);
    let our_children = pending_children_for_template(&golden.our_export(&[]), &our_template);
    assert_eq!(real_children.len(), our_children.len());
    for (real_child, our_child) in real_children.iter().zip(our_children.iter()) {
        run_pair(
            &["rc.recurrence.confirmation=no", real_child, "delete"],
            &["rc.recurrence.confirmation=no", our_child, "delete"],
            "delete child for purge",
        );
    }

    let real_purge = golden.real_with_input(
        &["rc.recurrence.confirmation=prompt", &real_template, "purge"],
        "yes\n",
    );
    let our_purge = golden.ours_with_input(
        &["rc.recurrence.confirmation=prompt", &our_template, "purge"],
        "yes\n",
    );
    assert!(
        real_purge.status.success(),
        "real purge failed: stdout={} stderr={}",
        String::from_utf8_lossy(&real_purge.stdout),
        String::from_utf8_lossy(&real_purge.stderr)
    );
    assert!(
        our_purge.status.success(),
        "our purge failed: stdout={} stderr={}",
        String::from_utf8_lossy(&our_purge.stdout),
        String::from_utf8_lossy(&our_purge.stderr)
    );
    check("after confirmed template purge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_hooks_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-hooks").await else {
        return;
    };
    golden.add_hook(
        "on-launch.01.py",
        r#"#!/usr/bin/env python3
print("launch feedback")
"#,
    );
    golden.add_hook(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
task["description"] = task["description"] + " (hooked)"
task["project"] = "hookproj"
task.setdefault("tags", []).append("hooked")
print("add feedback")
print(json.dumps(task))
"#,
    );
    golden.add_hook(
        "on-modify.01.py",
        r#"#!/usr/bin/env python3
import json, sys
lines = [line for line in sys.stdin.read().splitlines() if line.strip()]
modified = json.loads(lines[1])
modified["project"] = "modified-by-hook"
modified.setdefault("tags", []).append("modtag")
print("modify feedback")
print(json.dumps(modified))
"#,
    );
    golden.add_hook(
        "on-exit.01.py",
        r#"#!/usr/bin/env python3
import sys
sys.stdin.read()
print("exit feedback")
"#,
    );

    let check = |label: &str| {
        assert_exports_match(&golden.real_export(&[]), &golden.our_export(&[]), label);
    };

    let real_add = golden.real_verbose(&["add", "Golden", "task", "due:2027-01-01"]);
    let ours_add = golden.ours(&["add", "Golden", "task", "due:2027-01-01"]);
    assert!(
        real_add.status.success(),
        "real add failed: {}",
        String::from_utf8_lossy(&real_add.stderr)
    );
    assert!(
        ours_add.status.success(),
        "ours add failed: {}",
        String::from_utf8_lossy(&ours_add.stderr)
    );
    for output in [&real_add, &ours_add] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        for expected in ["launch feedback", "add feedback", "exit feedback"] {
            assert!(stderr.contains(expected), "missing {expected}: {stderr}");
        }
    }
    check("hooks after add");
    for (label, output) in [
        ("real", golden.real_verbose(&["list"])),
        ("ours", golden.ours(&["list"])),
    ] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{label} list failed: {stderr}");
        assert!(stderr.contains("launch feedback"), "{label}: {stderr}");
        assert!(stderr.contains("exit feedback"), "{label}: {stderr}");
    }

    golden.both_ok(&["1", "modify", "priority:H"]);
    check("hooks after modify");
    golden.both_ok(&["1", "annotate", "hook note"]);
    check("hooks after annotate");
    golden.both_ok(&["1", "start"]);
    check("hooks after start");
    golden.both_ok(&["1", "stop"]);
    check("hooks after stop");
    golden.both_ok(&["1", "duplicate"]);
    check("hooks after duplicate");
    golden.both_ok(&["2", "delete"]);
    check("hooks after delete");
    golden.both_ok(&["1", "done"]);
    check("hooks after done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_hooks_failures_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-hooks-failure").await else {
        return;
    };
    golden.add_hook(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import sys
print("golden hook rejection")
sys.exit(1)
"#,
    );
    let real = golden.real(&["add", "Rejected", "task"]);
    let ours = golden.ours(&["add", "Rejected", "task"]);
    assert_eq!(
        real.status.code(),
        Some(4),
        "real stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert_eq!(
        ours.status.code(),
        Some(4),
        "ours stderr: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    let real_stderr = String::from_utf8_lossy(&real.stderr);
    let ours_stderr = String::from_utf8_lossy(&ours.stderr);
    assert!(
        real_stderr.contains("golden hook rejection"),
        "{real_stderr}"
    );
    assert!(
        ours_stderr.contains("golden hook rejection"),
        "{ours_stderr}"
    );
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "rejected add",
    );

    std::fs::remove_file(golden.hooks_dir.join("on-add.01.py")).unwrap();
    golden.add_hook(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import sys
sys.exit(3)
"#,
    );
    let real = golden.real(&["add", "Silent", "rejection"]);
    let ours = golden.ours(&["add", "Silent", "rejection"]);
    assert_eq!(real.status.code(), Some(4));
    assert_eq!(ours.status.code(), Some(4));
    let real_stderr = String::from_utf8_lossy(&real.stderr);
    let ours_stderr = String::from_utf8_lossy(&ours.stderr);
    assert!(
        real_stderr
            .contains("Hook Error: Expected feedback from failing hook script: on-add.01.py"),
        "{real_stderr}"
    );
    assert!(
        ours_stderr
            .contains("Hook Error: Expected feedback from failing hook script: on-add.01.py"),
        "{ours_stderr}"
    );
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "silent rejection",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_log_append_prepend_and_purge_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-log-append").await else {
        return;
    };
    let check = |label: &str| {
        assert_exports_match(&golden.real_export(&[]), &golden.our_export(&[]), label);
    };

    golden.both_add(&["Original", "task", "project:Home"]);
    golden.both_add(&["Purge", "me", "project:Temp"]);
    check("after add");
    golden.both_ok(&["log", "Logged", "task", "project:Log", "priority:L"]);
    check("after log");
    golden.both_ok(&["1", "append", "appended"]);
    check("after append");
    golden.both_ok(&["1", "prepend", "prepended"]);
    check("after prepend");
    golden.both_ok(&["1", "start"]);
    golden.both_ok(&["1", "stop"]);
    check("after start stop");
    golden.both_ok(&["2", "delete"]);
    let real_deleted = golden
        .real_export(&[])
        .into_iter()
        .find(|t| string_field(t, "status").as_deref() == Some("deleted"))
        .and_then(|t| string_field(&t, "uuid"))
        .expect("real deleted task uuid");
    let ours_deleted = golden
        .our_export(&[])
        .into_iter()
        .find(|t| string_field(t, "status").as_deref() == Some("deleted"))
        .and_then(|t| string_field(&t, "uuid"))
        .expect("ours deleted task uuid");
    let real_purge = golden.real(&[&format!("uuid:{real_deleted}"), "purge"]);
    assert!(
        real_purge.status.success(),
        "real purge failed: {}",
        String::from_utf8_lossy(&real_purge.stderr)
    );
    let ours_purge = golden.ours(&[&format!("uuid:{ours_deleted}"), "purge"]);
    assert!(
        ours_purge.status.success(),
        "ours purge failed: {}",
        String::from_utf8_lossy(&ours_purge.stderr)
    );
    check("after purge");
    golden.both_ok(&["1", "delete"]);
    check("after delete");

    let real = golden.real(&["999", "modify", "project:Missing"]);
    let ours = golden.ours(&["999", "modify", "project:Missing"]);
    assert!(!real.status.success());
    assert!(!ours.status.success());
    check("after invalid task error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_nag_matches_taskwarrior() {
    let Some(golden) = Golden::start("golden-nag").await else {
        return;
    };
    golden.both_add(&["Low task", "priority:L"]);
    golden.both_add(&["High task", "priority:H"]);

    let real = golden.real_verbose(&["1", "start"]);
    let ours = golden.ours(&["1", "start"]);
    assert!(
        real.status.success(),
        "real start failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "our start failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    assert!(
        String::from_utf8_lossy(&real.stderr).contains("You have more urgent tasks."),
        "real stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ours.stderr).contains("You have more urgent tasks."),
        "our stderr: {}",
        String::from_utf8_lossy(&ours.stderr)
    );

    golden.both_add(&["Low nonag task", "priority:L", "+nonag"]);
    let real = golden.real_verbose(&["3", "start"]);
    let ours = golden.ours(&["3", "start"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    assert!(
        !String::from_utf8_lossy(&real.stderr).contains("You have more urgent tasks."),
        "real nonag stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&ours.stderr).contains("You have more urgent tasks."),
        "our nonag stderr: {}",
        String::from_utf8_lossy(&ours.stderr)
    );

    golden.both_add(&["Another low task", "priority:L"]);
    let real = golden.real_verbose(&["rc.nag=Custom nag.", "4", "start"]);
    let ours = golden.ours(&["rc.nag=Custom nag.", "4", "start"]);
    assert!(
        real.status.success(),
        "real custom nag start failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "our custom nag start failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    assert!(
        String::from_utf8_lossy(&real.stderr).contains("Custom nag."),
        "real custom nag stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ours.stderr).contains("Custom nag."),
        "our custom nag stderr: {}",
        String::from_utf8_lossy(&ours.stderr)
    );

    let Some(done_golden) = Golden::start("golden-nag-done").await else {
        return;
    };
    done_golden.both_add(&["Low done task", "priority:L"]);
    done_golden.both_add(&["High pending task", "priority:H"]);
    let real = done_golden.real_verbose(&["1", "done"]);
    let ours = done_golden.ours(&["1", "done"]);
    assert!(
        real.status.success(),
        "real done failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "our done failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    assert!(
        String::from_utf8_lossy(&real.stderr).contains("You have more urgent tasks."),
        "real done stderr: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ours.stderr).contains("You have more urgent tasks."),
        "our done stderr: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_hook_validation_errors_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-hooks-validation").await else {
        return;
    };
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "syntax",
            r#"#!/usr/bin/env python3
print("{not json}")
"#,
            &["Hook Error: JSON syntax error in: {not json}"],
        ),
        (
            "missing description",
            r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
del task["description"]
print(json.dumps(task))
"#,
            &[
                "Hook Error: JSON Object missing 'description' attribute from hook script: on-add.01.py",
                "Hook Error: JSON failed to parse:",
            ],
        ),
        (
            "missing uuid",
            r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
del task["uuid"]
print(json.dumps(task))
"#,
            &[
                "Hook Error: JSON Object missing 'uuid' attribute from hook script: on-add.01.py",
                "Hook Error: JSON failed to parse:",
            ],
        ),
        (
            "non-string uuid",
            r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
task["uuid"] = 123
print(json.dumps(task))
"#,
            &["Hook Error: JSON must be for the same task:"],
        ),
        (
            "wrong uuid",
            r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
task["uuid"] = "11111111-1111-1111-1111-111111111111"
print(json.dumps(task))
"#,
            &[
                "Hook Error: JSON must be for the same task:",
                "!= 11111111-1111-1111-1111-111111111111, in hook script: on-add.01.py",
            ],
        ),
        (
            "no json",
            r#"#!/usr/bin/env python3
print("only feedback")
"#,
            &["Hook Error: Expected 1 JSON task(s), found 0, in hook script: on-add.01.py"],
        ),
        (
            "two json",
            r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
print(json.dumps(task))
print(json.dumps(task))
"#,
            &["Hook Error: Expected 1 JSON task(s), found 2, in hook script: on-add.01.py"],
        ),
    ];
    for (index, (name, body, expected)) in cases.iter().enumerate() {
        golden.add_hook("on-add.01.py", body);
        let description = format!("Rejected {name}");
        let real = golden.real(&["add", &description]);
        let ours = golden.ours(&["add", &description]);
        assert_eq!(
            real.status.code(),
            Some(4),
            "real {name} status: stdout={} stderr={}",
            String::from_utf8_lossy(&real.stdout),
            String::from_utf8_lossy(&real.stderr)
        );
        assert_eq!(
            ours.status.code(),
            Some(4),
            "ours {name} status: stdout={} stderr={}",
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&ours.stderr)
        );
        let real_stderr = String::from_utf8_lossy(&real.stderr);
        let our_stderr = String::from_utf8_lossy(&ours.stderr);
        for needle in *expected {
            assert!(
                real_stderr.contains(needle),
                "real {name} (case {index}) missing {needle:?}: {real_stderr}"
            );
            assert!(
                our_stderr.contains(needle),
                "ours {name} (case {index}) missing {needle:?}: {our_stderr}"
            );
        }
        if *name == "non-string uuid" {
            assert!(
                !real_stderr.contains(" != "),
                "real SAME1 should not include !=: {real_stderr}"
            );
            assert!(
                !our_stderr.contains(" != "),
                "ours SAME1 should not include !=: {our_stderr}"
            );
        }
    }
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "rejected hook adds",
    );

    std::fs::remove_file(golden.hooks_dir.join("on-add.01.py")).unwrap();
    golden.add_hook(
        "on-launch.01.py",
        r#"#!/usr/bin/env python3
print('{"description":"not allowed"}')
"#,
    );
    let real = golden.real(&["list"]);
    let ours = golden.ours(&["list"]);
    assert_eq!(real.status.code(), Some(4));
    assert_eq!(ours.status.code(), Some(4));
    for (label, output) in [("real", &real), ("ours", &ours)] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(
                "Hook Error: Expected 0 JSON task(s), found 1, in hook script: on-launch.01.py"
            ),
            "{label}: {stderr}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_chained_hooks_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-hooks-chain").await else {
        return;
    };
    golden.add_hook(
        "on-add.01.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
task["description"] = task["description"] + " [one]"
task.setdefault("tags", []).append("one")
print("feedback one")
print(json.dumps(task))
"#,
    );
    golden.add_hook(
        "on-add.02.py",
        r#"#!/usr/bin/env python3
import json, sys
task = json.load(sys.stdin)
if not task["description"].endswith("[one]") or "one" not in task.get("tags", []):
    print("chaining failed for on-add.02.py")
    sys.exit(1)
task["description"] = task["description"] + " [two]"
task.setdefault("tags", []).append("two")
print("feedback two")
print(json.dumps(task))
"#,
    );
    golden.add_hook(
        "on-modify.01.py",
        r#"#!/usr/bin/env python3
import json, sys
lines = [line for line in sys.stdin.read().splitlines() if line.strip()]
modified = json.loads(lines[1])
modified["description"] = modified["description"] + " [m1]"
modified.setdefault("tags", []).append("m1")
print("modify feedback one")
print(json.dumps(modified))
"#,
    );
    golden.add_hook(
        "on-modify.02.py",
        r#"#!/usr/bin/env python3
import json, sys
lines = [line for line in sys.stdin.read().splitlines() if line.strip()]
modified = json.loads(lines[1])
if "m1" not in modified.get("tags", []) or not modified["description"].endswith("[m1]"):
    print("chaining failed for on-modify.02.py")
    sys.exit(1)
modified.setdefault("tags", []).append("m2")
print(json.dumps(modified))
"#,
    );
    let real = golden.real_verbose(&["add", "Chained", "task"]);
    let ours = golden.ours(&["add", "Chained", "task"]);
    assert!(
        real.status.success(),
        "real add failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "ours add failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    for (label, output) in [("real", &real), ("ours", &ours)] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        for expected in ["feedback one", "feedback two"] {
            assert!(
                stderr.contains(expected),
                "{label} missing {expected}: {stderr}"
            );
        }
    }
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "chained add",
    );

    let real = golden.real_verbose(&["1", "modify", "priority:H"]);
    let ours = golden.ours(&["1", "modify", "priority:H"]);
    assert!(
        real.status.success(),
        "real modify failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "ours modify failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    for (label, output) in [("real", &real), ("ours", &ours)] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("modify feedback one"),
            "{label} missing modify feedback: {stderr}"
        );
    }
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "chained modify",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_cli_error_messages_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-errors").await else {
        return;
    };
    golden.both_add(&["Task"]);

    let normalize_stderr = |raw: &str| -> Vec<String> {
        raw.lines()
            .map(str::trim_end)
            .filter(|line| {
                !line.is_empty()
                    && !line.starts_with("TASKRC override:")
                    && !line.starts_with("Configuration override")
                    && !line.starts_with("Recently upgraded")
            })
            .map(str::to_string)
            .collect()
    };
    let cases: &[&[&str]] = &[
        &["add"],
        &["add", "Bad", "priority:Z"],
        &["add", "Bad", "due:notadate"],
        &["99", "done"],
        &["1", "annotate"],
        &["annotate", "note"],
        &["modify"],
        &["1", "modify", "priority:Q"],
        &["1", "modify"],
        &["99", "modify"],
        &["delete", "no-match"],
    ];
    for args in cases {
        let real = golden.real_verbose(args);
        let ours = golden.ours(args);
        assert_eq!(
            ours.status.code(),
            real.status.code(),
            "exit code mismatch for {args:?}: real stdout={} stderr={} ours stdout={} stderr={}",
            String::from_utf8_lossy(&real.stdout),
            String::from_utf8_lossy(&real.stderr),
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&ours.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&real.stdout),
            "stdout mismatch for {args:?}"
        );
        let real_stderr = normalize_stderr(&String::from_utf8_lossy(&real.stderr));
        let our_stderr = normalize_stderr(&String::from_utf8_lossy(&ours.stderr));
        assert_eq!(our_stderr, real_stderr, "stderr mismatch for {args:?}");
    }
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "state after rejected commands",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_contexts_aliases_and_custom_reports_match_taskwarrior() {
    let Some(golden) = Golden::start("golden-contexts").await else {
        return;
    };
    golden.both_add(&["High task", "project:Work", "priority:H"]);
    golden.both_add(&["Low task", "project:Home", "priority:L"]);

    for args in [
        vec!["rc.alias.hi=priority:H", "hi", "count"],
        vec!["rc.alias.workfilter=project:Work", "workfilter", "count"],
    ] {
        let real = golden.real(&args);
        let ours = golden.ours(&args);
        assert!(real.status.success());
        assert!(ours.status.success());
        assert_eq!(
            String::from_utf8_lossy(&ours.stdout),
            String::from_utf8_lossy(&real.stdout),
            "alias output for {args:?}"
        );
    }

    let report_args = [
        "rc.report.mywork.columns=description,project",
        "rc.report.mywork.labels=Task,Project",
        "rc.report.mywork.sort=description+",
        "rc.report.mywork.filter=project:Work",
        "mywork",
    ];
    let real = golden.real_verbose(&report_args);
    let ours = golden.ours(&report_args);
    assert!(
        real.status.success(),
        "real report failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "ours report failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    for (label, output) in [("real", &real), ("ours", &ours)] {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("High task"), "{label} report: {stdout}");
        assert!(stdout.contains("Work"), "{label} report: {stdout}");
        assert!(!stdout.contains("Low task"), "{label} report: {stdout}");
        assert!(stdout.contains("1 task"), "{label} report: {stdout}");
    }

    let real = golden.real(&["context", "define", "work", "project:Work"]);
    let ours = golden.ours(&["context", "define", "work", "project:Work"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    let real = golden.real(&["context", "work"]);
    let ours = golden.ours(&["context", "work"]);
    assert!(real.status.success());
    assert!(ours.status.success());

    let real = golden.real(&["count"]);
    let ours = golden.ours(&["count"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    assert_eq!(
        String::from_utf8_lossy(&real.stdout).trim(),
        "1",
        "real context count"
    );
    assert_eq!(
        String::from_utf8_lossy(&ours.stdout).trim(),
        "1",
        "ours context count"
    );

    let real = golden.real_verbose(&["list"]);
    let ours = golden.ours(&["list"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    for (label, output) in [("real", &real), ("ours", &ours)] {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("High task"), "{label} list: {stdout}");
        assert!(!stdout.contains("Low task"), "{label} list: {stdout}");
        assert!(stdout.contains("1 task"), "{label} list: {stdout}");
    }

    let real = golden.real(&["context", "none"]);
    let ours = golden.ours(&["context", "none"]);
    assert!(real.status.success());
    assert!(ours.status.success());
    let real = golden.real(&["count"]);
    let ours = golden.ours(&["count"]);
    assert_eq!(
        String::from_utf8_lossy(&ours.stdout),
        String::from_utf8_lossy(&real.stdout),
        "count after context unset"
    );
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "contexts and aliases state",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_import_roundtrip_matches_taskwarrior() {
    let Some(golden) = Golden::start("golden-import").await else {
        return;
    };
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!(
        "taskpacifist-golden-import-{}-{unique}.json",
        std::process::id()
    ));
    let payload = r#"[
      {
        "uuid": "11111111-1111-4111-8111-111111111111",
        "description": "Imported pending",
        "status": "pending",
        "project": "Inbox",
        "priority": "H",
        "tags": ["imported", "one"],
        "entry": "20261201T120000Z",
        "modified": "20261201T120000Z",
        "due": "20261220T150000Z",
        "annotations": [{"entry": "20261201T120000Z", "description": "import note"}]
      },
      {
        "uuid": "22222222-2222-4222-8222-222222222222",
        "description": "Imported dependent",
        "status": "pending",
        "project": "Work",
        "priority": "L",
        "depends": ["11111111-1111-4111-8111-111111111111"],
        "entry": "20261202T120000Z",
        "modified": "20261202T120000Z"
      }
    ]"#;
    std::fs::write(&path, payload).unwrap();
    let path_str = path.to_str().unwrap().to_string();
    let real = golden.real(&["import", &path_str]);
    let ours = golden.ours(&["import", &path_str]);
    let _ = std::fs::remove_file(&path);
    assert!(
        real.status.success(),
        "real import failed: {}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(
        ours.status.success(),
        "ours import failed: {}",
        String::from_utf8_lossy(&ours.stderr)
    );
    assert_exports_match(
        &golden.real_export(&[]),
        &golden.our_export(&[]),
        "imported tasks",
    );
    let real = golden.real_export(&["project:Work"]);
    let ours = golden.our_export(&["project:Work"]);
    assert_exports_match(&real, &ours, "imported filter");
}
