use std::collections::HashSet;

use taskpacifist_core::{Annotation, Task, TaskStatus, TimeContext, plan_recurrence};
use turso::{Connection, Row, Value, params_from_iter};
use uuid::Uuid;

use crate::error::ApiError;

const TASK_COLUMNS: &str = "uuid, id, description, status, project, priority, due, scheduled, wait, until, entry, modified, start, end, recur, rtype, mask, parent, tags, annotations, depends, udas, revision, imask";

const MIGRATIONS: &[(i64, &str)] = &[(1, "initial_schema"), (2, "audit_log"), (3, "tasks_imask")];

pub async fn init_schema(conn: &Connection) -> Result<(), ApiError> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL
        );
        "#,
    )
    .await?;
    let mut applied = HashSet::new();
    let mut rows = conn
        .query(
            "SELECT version FROM schema_migrations",
            params_from_iter(Vec::<Value>::new()),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        applied.insert(row_int(&row, 0)?);
    }
    for (version, name) in MIGRATIONS {
        if applied.contains(version) {
            continue;
        }
        run_migration(conn, *version).await?;
        let applied_at = taskpacifist_core::format_utc(chrono::Utc::now());
        let version_text = version.to_string();
        conn.execute(
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            [version_text.as_str(), *name, applied_at.as_str()],
        )
        .await?;
    }
    Ok(())
}

async fn run_migration(conn: &Connection, version: i64) -> Result<(), ApiError> {
    match version {
        1 => {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS profiles (
                    profile TEXT PRIMARY KEY,
                    next_task_id INTEGER NOT NULL DEFAULT 1,
                    config_revision INTEGER NOT NULL DEFAULT 0,
                    config_updated_at TEXT
                );
                CREATE TABLE IF NOT EXISTS tasks (
                    profile TEXT NOT NULL,
                    uuid TEXT NOT NULL,
                    id INTEGER NOT NULL,
                    description TEXT NOT NULL,
                    status TEXT NOT NULL,
                    project TEXT,
                    priority TEXT,
                    due TEXT,
                    scheduled TEXT,
                    wait TEXT,
                    until TEXT,
                    entry TEXT NOT NULL,
                    modified TEXT NOT NULL,
                    start TEXT,
                    end TEXT,
                    recur TEXT,
                    rtype TEXT,
                    mask TEXT,
                    imask INTEGER,
                    parent TEXT,
                    tags TEXT NOT NULL,
                    annotations TEXT NOT NULL,
                    depends TEXT NOT NULL,
                    udas TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    PRIMARY KEY (profile, uuid)
                );
                CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_profile_id ON tasks(profile, id);
                CREATE TABLE IF NOT EXISTS config (
                    profile TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value TEXT NOT NULL,
                    PRIMARY KEY (profile, key)
                );
                CREATE TABLE IF NOT EXISTS contexts (
                    profile TEXT NOT NULL,
                    name TEXT NOT NULL,
                    description TEXT,
                    filter TEXT NOT NULL,
                    PRIMARY KEY (profile, name)
                );
                CREATE TABLE IF NOT EXISTS active_contexts (
                    profile TEXT PRIMARY KEY,
                    name TEXT
                );
                CREATE TABLE IF NOT EXISTS operations (
                    id TEXT PRIMARY KEY,
                    profile TEXT NOT NULL,
                    command TEXT NOT NULL,
                    timestamp TEXT NOT NULL,
                    payload TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_operations_profile ON operations(profile);
                CREATE TABLE IF NOT EXISTS idempotency (
                    profile TEXT NOT NULL,
                    key TEXT NOT NULL,
                    request_hash TEXT NOT NULL,
                    status INTEGER NOT NULL,
                    content_type TEXT,
                    response_body TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    PRIMARY KEY (profile, key)
                );
                "#,
            )
            .await?;
        }
        2 => {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS audit_log (
                    id TEXT PRIMARY KEY,
                    profile TEXT NOT NULL,
                    timestamp TEXT NOT NULL,
                    request_id TEXT NOT NULL,
                    method TEXT NOT NULL,
                    path TEXT NOT NULL,
                    status INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_audit_log_profile ON audit_log(profile);
                "#,
            )
            .await?;
        }
        3 => {
            let mut rows = conn
                .query(
                    "PRAGMA table_info(tasks)",
                    params_from_iter(Vec::<Value>::new()),
                )
                .await?;
            let mut has_imask = false;
            while let Some(row) = rows.next().await? {
                if let Ok(Value::Text(name)) = row.get_value(1)
                    && name == "imask"
                {
                    has_imask = true;
                }
            }
            if !has_imask {
                conn.execute(
                    "ALTER TABLE tasks ADD COLUMN imask INTEGER",
                    params_from_iter(Vec::<Value>::new()),
                )
                .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub struct StoredContext {
    pub name: String,
    pub description: Option<String>,
    pub filter: String,
}

pub async fn load_contexts(
    conn: &Connection,
    profile: &str,
) -> Result<Vec<StoredContext>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT name, description, filter FROM contexts WHERE profile = ?1 ORDER BY name",
            [profile],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let name = row_required_text(&row, 0)?;
        let description = row_text(&row, 1)?;
        let filter = row_required_text(&row, 2)?;
        out.push(StoredContext {
            name,
            description,
            filter,
        });
    }
    Ok(out)
}

pub async fn load_context(
    conn: &Connection,
    profile: &str,
    name: &str,
) -> Result<Option<StoredContext>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT name, description, filter FROM contexts WHERE profile = ?1 AND name = ?2",
            [profile, name],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(StoredContext {
            name: row_required_text(&row, 0)?,
            description: row_text(&row, 1)?,
            filter: row_required_text(&row, 2)?,
        }))
    } else {
        Ok(None)
    }
}

pub async fn save_context(
    conn: &Connection,
    profile: &str,
    name: &str,
    description: Option<&str>,
    filter: &str,
) -> Result<(), ApiError> {
    conn.execute(
        "DELETE FROM contexts WHERE profile = ?1 AND name = ?2",
        [profile, name],
    )
    .await?;
    conn.execute(
        "INSERT INTO contexts (profile, name, description, filter) VALUES (?1, ?2, ?3, ?4)",
        [profile, name, description.unwrap_or(""), filter],
    )
    .await?;
    Ok(())
}

pub async fn delete_context(
    conn: &Connection,
    profile: &str,
    name: &str,
) -> Result<bool, ApiError> {
    let existing = load_context(conn, profile, name).await?;
    if existing.is_none() {
        return Ok(false);
    }
    conn.execute(
        "DELETE FROM contexts WHERE profile = ?1 AND name = ?2",
        [profile, name],
    )
    .await?;
    let active = get_active_context(conn, profile).await?;
    if active.as_deref() == Some(name) {
        set_active_context(conn, profile, None).await?;
    }
    Ok(true)
}

pub async fn get_active_context(
    conn: &Connection,
    profile: &str,
) -> Result<Option<String>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT name FROM active_contexts WHERE profile = ?1",
            [profile],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        Ok(row_text(&row, 0)?)
    } else {
        Ok(None)
    }
}

pub async fn set_active_context(
    conn: &Connection,
    profile: &str,
    name: Option<&str>,
) -> Result<(), ApiError> {
    conn.execute("DELETE FROM active_contexts WHERE profile = ?1", [profile])
        .await?;
    if let Some(name) = name {
        conn.execute(
            "INSERT INTO active_contexts (profile, name) VALUES (?1, ?2)",
            [profile, name],
        )
        .await?;
    }
    Ok(())
}

fn row_text(row: &Row, idx: usize) -> Result<Option<String>, ApiError> {
    match row.get_value(idx)? {
        Value::Null => Ok(None),
        Value::Text(s) => Ok(Some(s)),
        other => Err(ApiError::internal(format!(
            "unexpected column type at index {idx}: {other:?}"
        ))),
    }
}

fn row_required_text(row: &Row, idx: usize) -> Result<String, ApiError> {
    row_text(row, idx)?
        .ok_or_else(|| ApiError::internal(format!("column {idx} is unexpectedly NULL")))
}

fn row_nullable_int(row: &Row, idx: usize) -> Result<Option<i64>, ApiError> {
    match row.get_value(idx)? {
        Value::Null => Ok(None),
        Value::Integer(n) => Ok(Some(n)),
        other => Err(ApiError::internal(format!(
            "unexpected integer column at index {idx}: {other:?}"
        ))),
    }
}

fn row_int(row: &Row, idx: usize) -> Result<i64, ApiError> {
    match row.get_value(idx)? {
        Value::Integer(n) => Ok(n),
        other => Err(ApiError::internal(format!(
            "unexpected integer column at index {idx}: {other:?}"
        ))),
    }
}

fn row_to_task(row: &Row) -> Result<Task, ApiError> {
    let uuid_str = row_required_text(row, 0)?;
    let uuid = Uuid::parse_str(&uuid_str)
        .map_err(|e| ApiError::internal(format!("invalid stored uuid: {e}")))?;
    let id = row_int(row, 1)?;
    let description = row_required_text(row, 2)?;
    let status_str = row_required_text(row, 3)?;
    let status = TaskStatus::parse(&status_str)
        .ok_or_else(|| ApiError::internal(format!("invalid stored status '{status_str}'")))?;
    let project = row_text(row, 4)?;
    let priority = row_text(row, 5)?;
    let due = row_text(row, 6)?;
    let scheduled = row_text(row, 7)?;
    let wait = row_text(row, 8)?;
    let until = row_text(row, 9)?;
    let entry = row_required_text(row, 10)?;
    let modified = row_required_text(row, 11)?;
    let start = row_text(row, 12)?;
    let end = row_text(row, 13)?;
    let recur = row_text(row, 14)?;
    let rtype = row_text(row, 15)?;
    let mask = row_text(row, 16)?;
    let parent = row_text(row, 17)?
        .map(|p| {
            Uuid::parse_str(&p)
                .map_err(|e| ApiError::internal(format!("invalid stored parent: {e}")))
        })
        .transpose()?;
    let tags: Vec<String> = serde_json::from_str(&row_required_text(row, 18)?)?;
    let annotations: Vec<Annotation> = serde_json::from_str(&row_required_text(row, 19)?)?;
    let depends_str: Vec<String> = serde_json::from_str(&row_required_text(row, 20)?)?;
    let depends = depends_str
        .into_iter()
        .map(|d| {
            Uuid::parse_str(&d)
                .map_err(|e| ApiError::internal(format!("invalid stored dependency: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let udas: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&row_required_text(row, 21)?)?;
    let revision = row_int(row, 22)?;
    let imask = row_nullable_int(row, 23)?;

    Ok(Task {
        uuid,
        id,
        description,
        status,
        project,
        priority,
        due,
        scheduled,
        wait,
        until,
        entry,
        modified,
        start,
        end,
        recur,
        rtype,
        mask,
        imask,
        parent,
        tags,
        annotations,
        depends,
        udas,
        revision,
    })
}

pub async fn load_tasks(conn: &Connection, profile: &str) -> Result<Vec<Task>, ApiError> {
    let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE profile = ?1 ORDER BY id ASC");
    let mut rows = conn.query(sql, [profile]).await?;
    let mut tasks = Vec::new();
    while let Some(row) = rows.next().await? {
        tasks.push(row_to_task(&row)?);
    }
    Ok(tasks)
}

pub async fn refresh_recurrence(
    conn: &Connection,
    profile: &str,
    tasks: &mut Vec<Task>,
    ctx: &TimeContext,
    limit: i64,
    hooks: Option<&crate::hooks::Hooks>,
) -> Result<(), ApiError> {
    let plan = plan_recurrence(tasks, ctx, limit);
    for mut updated in plan.updated {
        let before = tasks.iter().find(|t| t.uuid == updated.uuid).cloned();
        if let Some(hooks) = hooks
            && let Some(before) = &before
        {
            hooks.on_modify(before, &mut updated).await?;
        }
        if let Some(idx) = tasks.iter().position(|t| t.uuid == updated.uuid) {
            tasks[idx] = updated.clone();
        }
        update_task(conn, profile, &updated).await?;
    }
    for mut child in plan.created {
        let id = allocate_task_id(conn, profile).await?;
        child.id = id;
        if let Some(hooks) = hooks {
            hooks.on_add(&mut child).await?;
        }
        insert_task(conn, profile, &child).await?;
        tasks.push(child);
    }
    Ok(())
}

fn opt_value(value: &Option<String>) -> Value {
    match value {
        Some(s) => Value::Text(s.clone()),
        None => Value::Null,
    }
}

fn task_values(profile: &str, task: &Task) -> Result<Vec<Value>, ApiError> {
    let tags = serde_json::to_string(&task.tags)?;
    let annotations = serde_json::to_string(&task.annotations)?;
    let depends: Vec<String> = task.depends.iter().map(|u| u.to_string()).collect();
    let depends = serde_json::to_string(&depends)?;
    let udas = serde_json::to_string(&task.udas)?;
    let parent = task.parent.map(|u| u.to_string());

    Ok(vec![
        Value::Text(profile.to_string()),
        Value::Text(task.uuid.to_string()),
        Value::Integer(task.id),
        Value::Text(task.description.clone()),
        Value::Text(task.status.as_str().to_string()),
        opt_value(&task.project),
        opt_value(&task.priority),
        opt_value(&task.due),
        opt_value(&task.scheduled),
        opt_value(&task.wait),
        opt_value(&task.until),
        Value::Text(task.entry.clone()),
        Value::Text(task.modified.clone()),
        opt_value(&task.start),
        opt_value(&task.end),
        opt_value(&task.recur),
        opt_value(&task.rtype),
        opt_value(&task.mask),
        opt_value(&parent),
        Value::Text(tags),
        Value::Text(annotations),
        Value::Text(depends),
        Value::Text(udas),
        Value::Integer(task.revision),
        match task.imask {
            Some(value) => Value::Integer(value),
            None => Value::Null,
        },
    ])
}

pub async fn insert_task(conn: &Connection, profile: &str, task: &Task) -> Result<(), ApiError> {
    let sql = "INSERT INTO tasks (profile, uuid, id, description, status, project, priority, due, scheduled, wait, until, entry, modified, start, end, recur, rtype, mask, parent, tags, annotations, depends, udas, revision, imask) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)";
    let values = task_values(profile, task)?;
    conn.execute(sql, params_from_iter(values)).await?;
    Ok(())
}

pub async fn update_task(conn: &Connection, profile: &str, task: &Task) -> Result<(), ApiError> {
    let sql = "UPDATE tasks SET description = ?3, status = ?4, project = ?5, priority = ?6, due = ?7, scheduled = ?8, wait = ?9, until = ?10, entry = ?11, modified = ?12, start = ?13, end = ?14, recur = ?15, rtype = ?16, mask = ?17, parent = ?18, tags = ?19, annotations = ?20, depends = ?21, udas = ?22, revision = ?23, imask = ?24 WHERE profile = ?1 AND uuid = ?2";
    let mut values = task_values(profile, task)?;
    // drop the id column, which is immutable and not part of the UPDATE
    values.remove(2);
    conn.execute(sql, params_from_iter(values)).await?;
    Ok(())
}

pub async fn ensure_profile(conn: &Connection, profile: &str) -> Result<(), ApiError> {
    let mut rows = conn
        .query("SELECT 1 FROM profiles WHERE profile = ?1", [profile])
        .await?;
    if rows.next().await?.is_none() {
        conn.execute(
            "INSERT INTO profiles (profile, next_task_id, config_revision) VALUES (?1, 1, 0)",
            [profile],
        )
        .await?;
    }
    Ok(())
}

pub async fn allocate_task_id(conn: &Connection, profile: &str) -> Result<i64, ApiError> {
    ensure_profile(conn, profile).await?;
    let mut rows = conn
        .query(
            "SELECT next_task_id FROM profiles WHERE profile = ?1",
            [profile],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| ApiError::internal("profile row missing after ensure"))?;
    let id = row_int(&row, 0)?;
    let next = (id + 1).to_string();
    conn.execute(
        "UPDATE profiles SET next_task_id = ?2 WHERE profile = ?1",
        [profile, next.as_str()],
    )
    .await?;
    Ok(id)
}

pub fn resolve_identifier(tasks: &[Task], identifier: &str) -> Result<usize, ApiError> {
    let ident = identifier.trim();
    if ident.is_empty() {
        return Err(ApiError::not_found("empty task identifier"));
    }
    if let Ok(numeric) = ident.parse::<i64>() {
        if let Some(idx) = tasks.iter().position(|t| t.id == numeric) {
            return Ok(idx);
        }
        return Err(ApiError::not_found(format!("no task with id {numeric}")));
    }
    let lower = ident.to_ascii_lowercase();
    if let Some(idx) = tasks.iter().position(|t| t.uuid.to_string() == lower) {
        return Ok(idx);
    }
    if lower.len() < 4 {
        return Err(ApiError::not_found(format!(
            "no task matches identifier '{ident}'"
        )));
    }
    let matches: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.uuid.to_string().starts_with(&lower))
        .map(|(i, _)| i)
        .collect();
    match matches.len() {
        0 => Err(ApiError::not_found(format!(
            "no task matches identifier '{ident}'"
        ))),
        1 => Ok(matches[0]),
        _ => Err(ApiError::conflict(
            "ambiguous_identifier",
            format!("more than one task matches identifier '{ident}'"),
        )),
    }
}

pub fn resolve_many_uuid(tasks: &[Task], identifiers: &[String]) -> Result<Vec<Uuid>, ApiError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for ident in identifiers {
        let idx = resolve_identifier(tasks, ident)?;
        let uuid = tasks[idx].uuid;
        if seen.insert(uuid) {
            out.push(uuid);
        }
    }
    Ok(out)
}

pub async fn begin(conn: &Connection) -> Result<(), ApiError> {
    conn.execute("BEGIN IMMEDIATE", ()).await?;
    Ok(())
}

pub async fn commit(conn: &Connection) -> Result<(), ApiError> {
    conn.execute("COMMIT", ()).await?;
    Ok(())
}

pub async fn rollback(conn: &Connection) {
    let _ = conn.execute("ROLLBACK", ()).await;
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct UndoPayload {
    pub snapshots: Vec<Task>,
    pub created: Vec<Uuid>,
}

pub struct StoredOperation {
    pub id: String,
    pub command: String,
    pub timestamp: String,
    pub payload: String,
}

pub async fn purge_task(conn: &Connection, profile: &str, uuid: Uuid) -> Result<(), ApiError> {
    conn.execute(
        "DELETE FROM tasks WHERE profile = ?1 AND uuid = ?2",
        [profile, &uuid.to_string()],
    )
    .await?;
    Ok(())
}

pub async fn restore_task(conn: &Connection, profile: &str, task: &Task) -> Result<(), ApiError> {
    let mut rows = conn
        .query(
            "SELECT 1 FROM tasks WHERE profile = ?1 AND uuid = ?2",
            [profile, &task.uuid.to_string()],
        )
        .await?;
    if rows.next().await?.is_some() {
        update_task(conn, profile, task).await
    } else {
        insert_task(conn, profile, task).await
    }
}

pub async fn record_operation(
    conn: &Connection,
    profile: &str,
    command: &str,
    timestamp: &str,
    snapshots: &[Task],
    created: &[Uuid],
) -> Result<(), ApiError> {
    if snapshots.is_empty() && created.is_empty() {
        return Ok(());
    }
    let payload = UndoPayload {
        snapshots: snapshots.to_vec(),
        created: created.to_vec(),
    };
    let payload = serde_json::to_string(&payload)?;
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO operations (id, profile, command, timestamp, payload) VALUES (?1, ?2, ?3, ?4, ?5)",
        [id.as_str(), profile, command, timestamp, payload.as_str()],
    )
    .await?;
    Ok(())
}

pub async fn list_operations(
    conn: &Connection,
    profile: &str,
) -> Result<Vec<StoredOperation>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT id, command, timestamp, payload FROM operations WHERE profile = ?1 ORDER BY rowid DESC LIMIT 200",
            [profile],
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(StoredOperation {
            id: row_required_text(&row, 0)?,
            command: row_required_text(&row, 1)?,
            timestamp: row_required_text(&row, 2)?,
            payload: row_required_text(&row, 3)?,
        });
    }
    Ok(out)
}

pub struct StoredAuditEntry {
    pub id: String,
    pub timestamp: String,
    pub request_id: String,
    pub method: String,
    pub path: String,
    pub status: u16,
}

pub async fn record_audit(
    conn: &Connection,
    profile: &str,
    timestamp: &str,
    request_id: &str,
    method: &str,
    path: &str,
    status: u16,
    max_entries: usize,
) -> Result<(), ApiError> {
    let id = Uuid::new_v4().to_string();
    let status_text = status.to_string();
    conn.execute(
        "INSERT INTO audit_log (id, profile, timestamp, request_id, method, path, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        [
            id.as_str(),
            profile,
            timestamp,
            request_id,
            method,
            path,
            status_text.as_str(),
        ],
    )
    .await?;
    if max_entries > 0 {
        let max_text = max_entries.to_string();
        conn.execute(
            "DELETE FROM audit_log WHERE profile = ?1 AND rowid NOT IN (SELECT rowid FROM audit_log WHERE profile = ?1 ORDER BY rowid DESC LIMIT ?2)",
            [profile, max_text.as_str()],
        )
        .await?;
    }
    Ok(())
}

pub struct AuditFilter {
    pub limit: i64,
    pub offset: i64,
    pub method: Option<String>,
    pub path: Option<String>,
    pub status: Option<u16>,
    pub request_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

pub async fn list_audit(
    conn: &Connection,
    profile: &str,
    filter: &AuditFilter,
) -> Result<(Vec<StoredAuditEntry>, u64), ApiError> {
    let mut conditions = vec!["profile = ?1".to_string()];
    let mut params = vec![Value::Text(profile.to_string())];
    if let Some(method) = &filter.method {
        params.push(Value::Text(method.clone()));
        conditions.push(format!("method = ?{}", params.len()));
    }
    if let Some(path) = &filter.path {
        params.push(Value::Text(path.clone()));
        conditions.push(format!("path = ?{}", params.len()));
    }
    if let Some(status) = filter.status {
        params.push(Value::Integer(status as i64));
        conditions.push(format!("status = ?{}", params.len()));
    }
    if let Some(request_id) = &filter.request_id {
        params.push(Value::Text(request_id.clone()));
        conditions.push(format!("request_id = ?{}", params.len()));
    }
    if let Some(since) = &filter.since {
        params.push(Value::Text(since.clone()));
        conditions.push(format!("timestamp >= ?{}", params.len()));
    }
    if let Some(until) = &filter.until {
        params.push(Value::Text(until.clone()));
        conditions.push(format!("timestamp <= ?{}", params.len()));
    }
    let where_clause = conditions.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM audit_log WHERE {where_clause}");
    let mut count_rows = conn
        .query(&count_sql, params_from_iter(params.clone()))
        .await?;
    let total = match count_rows.next().await? {
        Some(row) => row_int(&row, 0)?.max(0) as u64,
        None => 0,
    };
    let limit_param = params.len() + 1;
    let offset_param = params.len() + 2;
    let sql = format!(
        "SELECT id, timestamp, request_id, method, path, status FROM audit_log WHERE {where_clause} ORDER BY rowid DESC LIMIT ?{limit_param} OFFSET ?{offset_param}"
    );
    params.push(Value::Integer(filter.limit));
    params.push(Value::Integer(filter.offset));
    let mut rows = conn.query(&sql, params_from_iter(params)).await?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().await? {
        entries.push(StoredAuditEntry {
            id: row_required_text(&row, 0)?,
            timestamp: row_required_text(&row, 1)?,
            request_id: row_required_text(&row, 2)?,
            method: row_required_text(&row, 3)?,
            path: row_required_text(&row, 4)?,
            status: row_int(&row, 5)? as u16,
        });
    }
    Ok((entries, total))
}

pub async fn load_operation(
    conn: &Connection,
    profile: &str,
    id: Option<&str>,
) -> Result<Option<StoredOperation>, ApiError> {
    let (sql, params): (&str, Vec<Value>) = match id {
        Some(id) => (
            "SELECT id, command, timestamp, payload FROM operations WHERE profile = ?1 AND id = ?2",
            vec![
                Value::Text(profile.to_string()),
                Value::Text(id.to_string()),
            ],
        ),
        None => (
            "SELECT id, command, timestamp, payload FROM operations WHERE profile = ?1 ORDER BY rowid DESC LIMIT 1",
            vec![Value::Text(profile.to_string())],
        ),
    };
    let mut rows = conn.query(sql, params_from_iter(params)).await?;
    if let Some(row) = rows.next().await? {
        Ok(Some(StoredOperation {
            id: row_required_text(&row, 0)?,
            command: row_required_text(&row, 1)?,
            timestamp: row_required_text(&row, 2)?,
            payload: row_required_text(&row, 3)?,
        }))
    } else {
        Ok(None)
    }
}

pub async fn delete_operation(conn: &Connection, profile: &str, id: &str) -> Result<(), ApiError> {
    conn.execute(
        "DELETE FROM operations WHERE profile = ?1 AND id = ?2",
        [profile, id],
    )
    .await?;
    Ok(())
}

pub struct IdempotencyRecord {
    pub request_hash: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub response_body: String,
    pub created_at: String,
}

pub async fn get_idempotency(
    conn: &Connection,
    profile: &str,
    key: &str,
) -> Result<Option<IdempotencyRecord>, ApiError> {
    let mut rows = conn
        .query(
            "SELECT request_hash, status, content_type, response_body, created_at FROM idempotency WHERE profile = ?1 AND key = ?2",
            [profile, key],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let status = row_int(&row, 1)?;
        Ok(Some(IdempotencyRecord {
            request_hash: row_required_text(&row, 0)?,
            status: status as u16,
            content_type: row_text(&row, 2)?.filter(|s| !s.is_empty()),
            response_body: row_required_text(&row, 3)?,
            created_at: row_required_text(&row, 4)?,
        }))
    } else {
        Ok(None)
    }
}

pub async fn save_idempotency(
    conn: &Connection,
    profile: &str,
    key: &str,
    request_hash: &str,
    status: u16,
    content_type: Option<&str>,
    response_body: &str,
    created_at: &str,
) -> Result<(), ApiError> {
    let status_text = (status as i64).to_string();
    let content_type = content_type.unwrap_or("");
    conn.execute(
        "INSERT INTO idempotency (profile, key, request_hash, status, content_type, response_body, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(profile, key) DO NOTHING",
        [
            profile,
            key,
            request_hash,
            status_text.as_str(),
            content_type,
            response_body,
            created_at,
        ],
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn schema_migrations_are_versioned_idempotent_and_upgrade_legacy_tables() {
        let database = turso::Builder::new_local(":memory:")
            .build()
            .await
            .expect("build database");
        let conn = database.connect().expect("connect");
        conn.execute(
            "CREATE TABLE tasks (profile TEXT NOT NULL, uuid TEXT NOT NULL, id INTEGER NOT NULL, PRIMARY KEY (profile, uuid))",
            params_from_iter(Vec::<Value>::new()),
        )
        .await
        .expect("legacy tasks table");

        init_schema(&conn).await.expect("first migration run");
        init_schema(&conn).await.expect("second migration run");

        let mut rows = conn
            .query(
                "SELECT version, name FROM schema_migrations ORDER BY version",
                params_from_iter(Vec::<Value>::new()),
            )
            .await
            .expect("query migrations");
        let mut versions = Vec::new();
        while let Some(row) = rows.next().await.expect("row") {
            versions.push((
                row_int(&row, 0).expect("version"),
                row_required_text(&row, 1).expect("name"),
            ));
        }
        assert_eq!(
            versions,
            vec![
                (1, "initial_schema".to_string()),
                (2, "audit_log".to_string()),
                (3, "tasks_imask".to_string()),
            ]
        );

        let mut columns = conn
            .query(
                "PRAGMA table_info(tasks)",
                params_from_iter(Vec::<Value>::new()),
            )
            .await
            .expect("pragma");
        let mut has_imask = false;
        while let Some(row) = columns.next().await.expect("column row") {
            if let Ok(Value::Text(name)) = row.get_value(1)
                && name == "imask"
            {
                has_imask = true;
            }
        }
        assert!(has_imask, "legacy tasks table should receive imask column");
        let mut audit = conn
            .query(
                "SELECT COUNT(*) FROM audit_log",
                params_from_iter(Vec::<Value>::new()),
            )
            .await
            .expect("audit query");
        assert!(audit.next().await.expect("audit row").is_some());
    }
}
