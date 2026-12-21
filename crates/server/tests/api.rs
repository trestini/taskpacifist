use std::collections::HashMap;

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use taskpacifist_server::hardening::HardeningConfig;
use taskpacifist_server::{build_router, open_state, open_state_with_hardening};
use tower::ServiceExt;

async fn test_app() -> Router {
    let state = open_state(":memory:", HashMap::new(), "UTC".to_string())
        .await
        .expect("open state");
    build_router(state)
}

async fn test_app_with_hardening(hardening: HardeningConfig) -> Router {
    let state = open_state_with_hardening(":memory:", HashMap::new(), "UTC".to_string(), hardening)
        .await
        .expect("open state");
    build_router(state)
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let method = Method::from_bytes(method.as_bytes()).expect("method");
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes()
        .to_vec();
    (status, headers, bytes)
}

fn json_body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| {
        panic!(
            "invalid json: {e}; body: {}",
            String::from_utf8_lossy(bytes)
        )
    })
}

#[tokio::test]
async fn create_get_modify_lifecycle() {
    let app = test_app().await;

    let (status, headers, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({
            "description": "Write the API",
            "project": "Work",
            "tags": ["next", "api"],
            "due": "tomorrow"
        })),
        &[("x-time-zone", "UTC")],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let task = json_body(&body);
    assert_eq!(task["id"], 1);
    assert_eq!(task["status"], "pending");
    assert_eq!(task["revision"], 1);
    assert_eq!(task["tags"], json!(["next", "api"]));
    assert_eq!(task["project"], "Work");
    assert!(task["urgency"].as_f64().unwrap() > 15.0);
    assert!(
        task["virtualTags"]
            .as_array()
            .unwrap()
            .contains(&json!("PENDING"))
    );
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();
    let uuid = task["uuid"].as_str().unwrap().to_string();

    let (status, headers, body) =
        send(&app, "GET", &format!("/api/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["description"], "Write the API");
    let etag2 = headers.get("etag").unwrap().to_str().unwrap();
    assert_eq!(etag, etag2);

    let (status, _, _) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{uuid}"),
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);

    // Missing If-Match is rejected.
    let (status, _, _) = send(
        &app,
        "PATCH",
        "/api/v1/tasks/1",
        Some(json!({"addTags": ["urgent"]})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

    let (status, headers, body) = send(
        &app,
        "PATCH",
        "/api/v1/tasks/1",
        Some(json!({
            "set": {"priority": "H", "due": "2026-12-20"},
            "addTags": ["urgent"],
            "removeTags": ["api"]
        })),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let task = json_body(&body);
    assert_eq!(task["priority"], "H");
    assert_eq!(task["revision"], 2);
    assert_eq!(task["tags"], json!(["next", "urgent"]));
    assert_eq!(task["due"], "2026-12-20T00:00:00Z");
    let etag_v2 = headers.get("etag").unwrap().to_str().unwrap().to_string();

    // Stale ETag fails.
    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/tasks/1",
        Some(json!({"set": {"project": "Home"}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(json_body(&body)["code"], "stale_revision");

    let (status, _, body) = send(&app, "POST", "/api/v1/tasks/1/start", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(json_body(&body)["start"].is_string());

    let (status, _, body) = send(&app, "POST", "/api/v1/tasks/1/stop", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body).get("start").is_none());

    let (status, _, _) = send(
        &app,
        "POST",
        "/api/v1/tasks/1/complete",
        None,
        &[("if-match", &etag_v2)],
    )
    .await;
    // etag_v2 is now stale because start and stop incremented the revision.
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);

    let (status, _, body) = send(&app, "POST", "/api/v1/tasks/1/complete", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["task"]["status"], "completed");
    assert!(result["task"]["end"].is_string());

    // Completed task cannot be completed again.
    let (status, _, _) = send(&app, "POST", "/api/v1/tasks/1/complete", None, &[]).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn waiting_and_delete() {
    let app = test_app().await;
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Later", "wait": "2030-01-01"})),
        &[("x-time-zone", "UTC")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let task = json_body(&body);
    assert_eq!(task["status"], "waiting");
    let etag = format!("\"{}-1\"", task["uuid"].as_str().unwrap());

    let (status, _, body) = send(&app, "GET", "/api/v1/tasks?report=waiting", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let result = json_body(&body);
    assert_eq!(result["total"], 1);
    assert_eq!(result["tasks"][0]["description"], "Later");

    let (status, _, _) = send(
        &app,
        "PATCH",
        "/api/v1/tasks/1",
        Some(json!({"set": {"wait": null}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &app,
        "DELETE",
        "/api/v1/tasks/1",
        None,
        &[("if-match", "\"unused-2\"")],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let _ = body;
}

#[tokio::test]
async fn query_filter_sort_pagination_count_export() {
    let app = test_app().await;

    let create = |description: &str, project: &str, tags: Vec<&str>, priority: &str| {
        json!({
            "description": description,
            "project": project,
            "tags": tags,
            "priority": priority,
            "due": "tomorrow"
        })
    };
    for (desc, project, tags, priority) in [
        ("Alpha", "Work", vec!["work", "next"], "H"),
        ("Beta", "Home", vec!["home"], "L"),
        ("Gamma", "Work", vec!["work"], "M"),
    ] {
        let (status, _, body) = send(
            &app,
            "POST",
            "/api/v1/tasks",
            Some(create(desc, project, tags, priority)),
            &[("x-time-zone", "UTC")],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&body)
        );
    }

    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({
            "filter": "status:pending project:Work +work",
            "sort": "priority-"
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["total"], 2);
    assert_eq!(result["tasks"][0]["description"], "Alpha");
    assert_eq!(result["tasks"][1]["description"], "Gamma");

    // Structured filter expression.
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({
            "filter": {
                "type": "logic",
                "op": "and",
                "terms": [
                    {"type": "attribute", "name": "status", "operator": "is", "value": "pending"},
                    {"type": "tag", "name": "home"}
                ]
            }
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = json_body(&body);
    assert_eq!(result["total"], 1);
    assert_eq!(result["tasks"][0]["description"], "Beta");

    // Pagination via cursor.
    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/tasks?filter=status:pending&sort=id%2B&limit=1",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page1 = json_body(&body);
    assert_eq!(page1["total"], 3);
    assert_eq!(page1["tasks"].as_array().unwrap().len(), 1);
    let cursor = page1["nextCursor"].as_str().unwrap();
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks?filter=status%3Apending&sort=id%2B&limit=1&cursor={cursor}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page2 = json_body(&body);
    assert_eq!(page2["tasks"][0]["id"], 2);

    // Report metadata is returned.
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"report": "next"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = json_body(&body);
    assert_eq!(result["report"]["name"], "next");
    assert_eq!(result["tasks"][0]["description"], "Alpha");

    // Count.
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/count",
        Some(json!({"filter": "project:Work"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["count"], 2);

    // Export as NDJSON.
    let (status, headers, body) = send(
        &app,
        "QUERY",
        "/api/v1/export",
        Some(json!({"filter": "project:Home"})),
        &[("accept", "application/x-ndjson")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-type").unwrap().to_str().unwrap(),
        "application/x-ndjson"
    );
    let text = String::from_utf8(body).unwrap();
    let line = text.lines().next().expect("one exported line");
    let exported = json_body(line.as_bytes());
    assert_eq!(exported["description"], "Beta");
    assert!(exported["due"].as_str().unwrap().ends_with('Z'));
    assert_eq!(exported["due"].as_str().unwrap().len(), 16);

    // Metadata endpoints.
    let (status, _, body) = send(&app, "GET", "/api/v1/projects", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let projects = json_body(&body);
    assert_eq!(projects["projects"].as_array().unwrap().len(), 2);
    let (status, _, body) = send(&app, "GET", "/api/v1/tags", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body)["tags"].as_array().unwrap().len() >= 3);
    let (status, _, body) = send(&app, "GET", "/api/v1/reports", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body)["reports"].as_array().unwrap().len() >= 4);
}

#[tokio::test]
async fn config_patch_and_rc_override() {
    let app = test_app().await;
    let (status, headers, _) = send(&app, "GET", "/api/v1/config", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/config",
        Some(json!({"set": {"timezone": "America/Sao_Paulo", "default.project": "Inbox"}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let config = json_body(&body);
    assert_eq!(config["revision"], 1);
    assert_eq!(config["values"]["default.project"], "Inbox");

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/config?rc=default.project%3DOverride",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["values"]["default.project"], "Override");
    assert_eq!(json_body(&body)["values"]["timezone"], "America/Sao_Paulo");

    let (status, _, body) = send(&app, "GET", "/api/v1/info", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let info = json_body(&body);
    assert_eq!(info["timeZone"], "America/Sao_Paulo");
    assert_eq!(
        info["capabilities"]["queryMethods"],
        json!(["GET", "QUERY"])
    );
}

#[tokio::test]
async fn bearer_auth_and_profiles_are_isolated() {
    let mut tokens = HashMap::new();
    tokens.insert("tok-a".to_string(), "alice".to_string());
    let state = open_state(":memory:", tokens, "UTC".to_string())
        .await
        .expect("open state");
    let app = build_router(state);

    let (status, _, _) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "secret"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "alice task"})),
        &[("authorization", "Bearer tok-a")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({})),
        &[("authorization", "Bearer tok-a")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["total"], 1);
}

#[tokio::test]
async fn recurrence_templates_children_masks_and_undo() {
    let app = test_app().await;
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({
            "description": "Water plants",
            "recur": "daily",
            "due": "tomorrow",
            "tags": ["home"]
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let template = json_body(&body);
    assert_eq!(template["status"], "recurring");
    assert_eq!(template["rtype"], "periodic");
    let template_uuid = template["uuid"].as_str().unwrap().to_string();

    // Querying materializes the due instance with imask 0 and updates the mask.
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "+CHILD", "sort": "id+"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tasks = json_body(&body)["tasks"].as_array().unwrap().clone();
    assert_eq!(tasks.len(), 1);
    let child = &tasks[0];
    assert_eq!(child["status"], "pending");
    assert_eq!(child["parent"], template_uuid);
    assert_eq!(child["recur"], "daily");
    assert_eq!(child["rtype"], "periodic");
    assert_eq!(child["imask"], 0);
    let child_uuid = child["uuid"].as_str().unwrap().to_string();

    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mask"], "-");

    // Templates cannot be completed directly.
    let (status, _, _) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{template_uuid}/complete"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{child_uuid}/complete"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["task"]["status"], "completed");
    assert!(
        result
            .get("created")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    );

    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mask"], "+");

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json_body(&body)["reverted"]["command"], "complete");

    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{child_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["status"], "pending");
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mask"], "-");
}

async fn fetch_task_with_etag(app: &Router, uuid: &str) -> (Value, String) {
    let (status, headers, body) =
        send(app, "GET", &format!("/api/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let etag = headers
        .get("etag")
        .expect("etag")
        .to_str()
        .unwrap()
        .to_string();
    (json_body(&body), etag)
}

#[tokio::test]
async fn recurrence_confirmation_cascades_modify_annotate_delete_and_purge() {
    let app = test_app().await;
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({
            "description": "Recurring series",
            "recur": "daily",
            "due": "yesterday",
            "tags": ["base"]
        })),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let template = json_body(&body);
    let template_uuid = template["uuid"].as_str().unwrap().to_string();

    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "+CHILD", "sort": "id+"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let children = json_body(&body)["tasks"].as_array().unwrap().clone();
    assert!(
        children.len() >= 2,
        "expected at least two active recurrence children: {children:?}"
    );
    let child0 = children[0]["uuid"].as_str().unwrap().to_string();
    let child1 = children[1]["uuid"].as_str().unwrap().to_string();
    let template_mask = fetch_task_with_etag(&app, &template_uuid).await.0["mask"]
        .as_str()
        .unwrap()
        .to_string();
    let mask_len = template_mask.chars().count();
    assert_eq!(mask_len, children.len());
    assert!(template_mask.chars().all(|c| c == '-'));

    // Default prompt mode without explicit confirmation deletes only the child.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let (status, _, body) = send(
        &app,
        "DELETE",
        &format!("/api/v1/tasks/{child0}"),
        None,
        &[("if-match", &etag0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "deleted"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child1).await.0["status"],
        "pending"
    );
    let template_now = fetch_task_with_etag(&app, &template_uuid).await.0;
    assert_eq!(template_now["status"], "recurring");
    let mut expected_mask = template_mask.clone();
    expected_mask.replace_range(0..1, "X");
    assert_eq!(template_now["mask"], expected_mask);

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "pending"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &template_uuid).await.0["mask"],
        template_mask
    );

    // Confirming through the request header cascades to siblings and template.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let (status, _, body) = send(
        &app,
        "DELETE",
        &format!("/api/v1/tasks/{child0}"),
        None,
        &[("if-match", &etag0), ("x-recurrence-confirmation", "yes")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "deleted"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child1).await.0["status"],
        "deleted"
    );
    let template_now = fetch_task_with_etag(&app, &template_uuid).await.0;
    assert_eq!(template_now["status"], "deleted");
    assert_eq!(template_now["mask"], "X".repeat(mask_len));

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "pending"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child1).await.0["status"],
        "pending"
    );
    let template_now = fetch_task_with_etag(&app, &template_uuid).await.0;
    assert_eq!(template_now["status"], "recurring");
    assert_eq!(template_now["mask"], template_mask);

    // Modify without confirmation only changes the selected child.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let modification = json!({
        "set": {"project": "Series"},
        "addTags": ["cascade"]
    });
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{child0}"),
        Some(modification.clone()),
        &[("if-match", &etag0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["project"],
        "Series"
    );
    assert!(
        fetch_task_with_etag(&app, &child1)
            .await
            .0
            .get("project")
            .is_none()
    );
    assert!(
        fetch_task_with_etag(&app, &template_uuid)
            .await
            .0
            .get("project")
            .is_none()
    );

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Confirming through rc override cascades to siblings and parent template.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{child0}?rc=recurrence.confirmation=yes"),
        Some(modification),
        &[("if-match", &etag0)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    for uuid in [&child0, &child1, &template_uuid] {
        let task = fetch_task_with_etag(&app, uuid).await.0;
        assert_eq!(task["project"], "Series", "{uuid}");
        assert!(task["tags"].as_array().unwrap().contains(&json!("cascade")));
    }

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Append and prepend apply independently per task across the series.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{child0}"),
        Some(json!({"appendDescription": "tail"})),
        &[("if-match", &etag0), ("x-recurrence-confirmation", "yes")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    for uuid in [&child0, &child1, &template_uuid] {
        assert_eq!(
            fetch_task_with_etag(&app, uuid).await.0["description"],
            "Recurring series tail"
        );
    }
    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Appending to a template updates only the template, matching Taskwarrior.
    let (_, etag_template) = fetch_task_with_etag(&app, &template_uuid).await;
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{template_uuid}"),
        Some(json!({"appendDescription": "future"})),
        &[
            ("if-match", &etag_template),
            ("x-recurrence-confirmation", "yes"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &template_uuid).await.0["description"],
        "Recurring series future"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["description"],
        "Recurring series"
    );
    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Modifying the template cascades to active children.
    let (_, etag_template) = fetch_task_with_etag(&app, &template_uuid).await;
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{template_uuid}"),
        Some(json!({"addTags": ["propagated"]})),
        &[
            ("if-match", &etag_template),
            ("x-recurrence-confirmation", "yes"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    for uuid in [&child0, &child1, &template_uuid] {
        assert!(
            fetch_task_with_etag(&app, uuid).await.0["tags"]
                .as_array()
                .unwrap()
                .contains(&json!("propagated")),
            "{uuid}"
        );
    }
    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Annotating a child cascades to siblings and template when confirmed.
    let (_, etag0) = fetch_task_with_etag(&app, &child0).await;
    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{child0}/annotations"),
        Some(json!({"description": "series note"})),
        &[("if-match", &etag0), ("x-recurrence-confirmation", "yes")],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    for uuid in [&child0, &child1, &template_uuid] {
        let task = fetch_task_with_etag(&app, uuid).await.0;
        let annotations = task["annotations"].as_array().unwrap();
        assert_eq!(annotations.len(), 1, "{uuid}");
        assert_eq!(annotations[0]["description"], "series note");
    }
    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Purging a template with any non-deleted child is rejected.
    let (_, etag_template) = fetch_task_with_etag(&app, &template_uuid).await;
    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{template_uuid}/purge"),
        None,
        &[
            ("if-match", &etag_template),
            ("x-recurrence-confirmation", "yes"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let error = json_body(&body);
    let detail = error["detail"].as_str().unwrap();
    assert!(detail.contains("is a recurrence template"), "{detail}");
    assert!(
        detail.contains("must be deleted before it can be purged"),
        "{detail}"
    );

    // Delete every child without cascading, then verify purge confirmation semantics.
    for uuid in &children {
        let uuid = uuid["uuid"].as_str().unwrap();
        let (_, etag) = fetch_task_with_etag(&app, uuid).await;
        let (status, _, body) = send(
            &app,
            "DELETE",
            &format!("/api/v1/tasks/{uuid}"),
            None,
            &[("if-match", &etag), ("x-recurrence-confirmation", "no")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    }
    let (_, etag_template) = fetch_task_with_etag(&app, &template_uuid).await;
    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{template_uuid}/purge"),
        None,
        &[
            ("if-match", &etag_template),
            ("x-recurrence-confirmation", "no"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json_body(&body)["detail"], "Purge operation aborted.");
    assert_eq!(
        fetch_task_with_etag(&app, &template_uuid).await.0["status"],
        "recurring"
    );

    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/api/v1/tasks/{template_uuid}/purge"),
        None,
        &[
            ("if-match", &etag_template),
            ("x-recurrence-confirmation", "yes"),
        ],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    for uuid in &children {
        let (status, _, _) = send(
            &app,
            "GET",
            &format!("/api/v1/tasks/{}", uuid["uuid"].as_str().unwrap()),
            None,
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _, _) = send(
        &app,
        "GET",
        &format!("/api/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let reverted = json_body(&body);
    assert_eq!(reverted["reverted"]["command"], "purge");
    assert_eq!(
        fetch_task_with_etag(&app, &template_uuid).await.0["status"],
        "recurring"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "deleted"
    );
}

#[tokio::test]
async fn bulk_recurrence_actions_cascade_without_duplicate_effects() {
    let app = test_app().await;
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({
            "description": "Bulk recurring",
            "recur": "daily",
            "due": "yesterday"
        })),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let template_uuid = json_body(&body)["uuid"].as_str().unwrap().to_string();
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "+CHILD", "sort": "id+"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let children = json_body(&body)["tasks"].as_array().unwrap().clone();
    assert!(children.len() >= 2, "expected children: {children:?}");
    let child0 = children[0]["uuid"].as_str().unwrap().to_string();
    let child1 = children[1]["uuid"].as_str().unwrap().to_string();

    // Appending in bulk to every child must append exactly once per task.
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks/actions?rc=recurrence.confirmation%3Dyes",
        Some(json!({
            "filter": "+CHILD",
            "action": "modify",
            "modification": {"appendDescription": "bulk"}
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["matched"], children.len() as i64);
    assert_eq!(result["applied"], children.len() as i64);
    for uuid in [&child0, &child1, &template_uuid] {
        assert_eq!(
            fetch_task_with_etag(&app, uuid).await.0["description"],
            "Bulk recurring bulk",
            "{uuid}"
        );
    }

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    // Deleting all children in one bulk action cascades once and skips tasks
    // already removed by the first cascade.
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks/actions",
        Some(json!({"filter": "+CHILD", "action": "delete"})),
        &[("x-recurrence-confirmation", "yes")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["matched"], children.len() as i64);
    assert_eq!(result["applied"], children.len() as i64);
    assert!(
        result["errors"]
            .as_array()
            .is_none_or(|errors| errors.is_empty())
    );
    for uuid in [&child0, &child1, &template_uuid] {
        assert_eq!(
            fetch_task_with_etag(&app, uuid).await.0["status"],
            "deleted",
            "{uuid}"
        );
    }

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        fetch_task_with_etag(&app, &child0).await.0["status"],
        "pending"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &child1).await.0["status"],
        "pending"
    );
    assert_eq!(
        fetch_task_with_etag(&app, &template_uuid).await.0["status"],
        "recurring"
    );

    // Persistent configuration enables cascade without a header or rc override.
    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/config",
        Some(json!({"set": {"recurrence.confirmation": "yes"}})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = send(
        &app,
        "PATCH",
        &format!("/api/v1/tasks/{child0}"),
        Some(json!({"addTags": ["configured"]})),
        &[("if-match", &fetch_task_with_etag(&app, &child0).await.1)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    for uuid in [&child0, &child1, &template_uuid] {
        assert!(
            fetch_task_with_etag(&app, uuid).await.0["tags"]
                .as_array()
                .unwrap()
                .contains(&json!("configured")),
            "{uuid}"
        );
    }
}

#[tokio::test]
async fn bulk_actions_are_atomic_by_default_and_report_partial_errors() {
    let app = test_app().await;
    for description in ["first", "second"] {
        let (status, _, _) = send(
            &app,
            "POST",
            "/api/v1/tasks",
            Some(json!({"description": description})),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks/actions",
        Some(json!({
            "filter": "status:pending",
            "action": "modify",
            "modification": {"addTags": ["bulk"]}
        })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["matched"], 2);
    assert_eq!(result["applied"], 2);
    assert!(
        result["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["tags"] == json!(["bulk"]))
    );

    let (status, _, _) = send(&app, "POST", "/api/v1/tasks/1/start", None, &[]).await;
    assert_eq!(status, StatusCode::OK);

    let action = json!({"filter": "status:pending", "action": "start"});
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks/actions",
        Some(action.clone()),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem = json_body(&body);
    assert_eq!(problem["errors"][0]["code"], "already_started");
    let (_, _, body) = send(&app, "GET", "/api/v1/tasks/2", None, &[]).await;
    assert!(json_body(&body).get("start").is_none());

    let mut soft = action;
    soft["atomic"] = json!(false);
    let (status, _, body) = send(&app, "POST", "/api/v1/tasks/actions", Some(soft), &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["applied"], 1);
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    let (_, _, body) = send(&app, "GET", "/api/v1/tasks/2", None, &[]).await;
    assert!(json_body(&body)["start"].is_string());
}

#[tokio::test]
async fn idempotency_key_replays_identical_mutations() {
    let app = test_app().await;
    let payload = json!({"description": "Only once"});
    let headers = [("idempotency-key", "create-once")];
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(payload.clone()),
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let first_uuid = json_body(&body)["uuid"].as_str().unwrap().to_string();

    let (status, response_headers, body) =
        send(&app, "POST", "/api/v1/tasks", Some(payload), &headers).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(response_headers.get("idempotent-replayed").unwrap(), "true");
    assert_eq!(json_body(&body)["uuid"], first_uuid);

    let (_, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "status:pending"})),
        &[],
    )
    .await;
    assert_eq!(json_body(&body)["total"], 1);

    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Different"})),
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json_body(&body)["code"], "idempotency_key_reused");
}

#[tokio::test]
async fn duplicate_annotations_purge_undo_and_analytics() {
    let app = test_app().await;
    let (_, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Original", "project": "Home", "priority": "H"})),
        &[],
    )
    .await;
    let uuid = json_body(&body)["uuid"].as_str().unwrap().to_string();

    let (status, _, body) = send(&app, "POST", "/api/v1/tasks/1/duplicate", None, &[]).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let copy = json_body(&body);
    assert_eq!(copy["id"], 2);
    assert_eq!(copy["description"], "Original");

    let (status, headers, body) = send(
        &app,
        "POST",
        "/api/v1/tasks/1/annotations",
        Some(json!({"description": "first note"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let task = json_body(&body);
    assert_eq!(task["annotations"].as_array().unwrap().len(), 1);
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

    let (status, headers, body) = send(
        &app,
        "DELETE",
        "/api/v1/tasks/1/annotations/0",
        None,
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        json_body(&body)["annotations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

    let (status, _, _) = send(
        &app,
        "POST",
        "/api/v1/tasks/1/purge",
        None,
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(&app, "GET", &format!("/api/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, body) = send(&app, "POST", "/api/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["reverted"]["command"], "purge");
    let (status, _, body) = send(&app, "GET", &format!("/api/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["description"], "Original");

    for path in [
        "/api/v1/stats",
        "/api/v1/summary",
        "/api/v1/history",
        "/api/v1/undo",
    ] {
        let (status, _, _) = send(&app, "GET", path, None, &[]).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
    }
    let (_, _, body) = send(&app, "GET", "/api/v1/history", None, &[]).await;
    assert!(!json_body(&body)["months"].as_array().unwrap().is_empty());

    let (status, _, body) = send(&app, "GET", "/api/v1/history?period=daily", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let history = json_body(&body);
    assert_eq!(history["period"], "daily");
    assert!(!history["buckets"].as_array().unwrap().is_empty());
    assert!(history["buckets"][0]["added"].as_i64().unwrap() >= 1);

    let (status, _, _) = send(&app, "GET", "/api/v1/history?period=hourly", None, &[]).await;
    assert!(status.is_client_error());

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/burndown?period=weekly&cumulative=off",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let burndown = json_body(&body);
    assert_eq!(burndown["period"], "weekly");
    assert_eq!(burndown["cumulative"], false);
    let points = burndown["points"].as_array().unwrap();
    assert!(!points.is_empty());
    assert!(points[0].get("started").is_some());

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/burndown?period=annual&cumulative=on",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["period"], "annual");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_are_serialized_and_reject_stale_updates() {
    let app = test_app().await;
    let mut handles = Vec::new();
    for i in 0..20 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            let body = json!({"description": format!("Concurrent {i}")});
            let (status, headers, response) =
                send(&app, "POST", "/api/v1/tasks", Some(body), &[]).await;
            assert_eq!(
                status,
                StatusCode::CREATED,
                "{}",
                String::from_utf8_lossy(&response)
            );
            let task = json_body(&response);
            let id = task["id"].as_i64().expect("id");
            let etag = headers
                .get("etag")
                .expect("etag")
                .to_str()
                .unwrap()
                .to_string();
            (id, etag)
        }));
    }
    let mut ids = Vec::new();
    for handle in handles {
        let (id, _) = handle.await.expect("join create");
        ids.push(id);
    }
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 20, "task ids must be unique under concurrency");
    assert_eq!(ids.first(), Some(&1));
    assert_eq!(ids.last(), Some(&20));

    let (_, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "status:pending", "limit": 100})),
        &[],
    )
    .await;
    assert_eq!(json_body(&body)["total"], 20);

    let (_, headers, _) = send(&app, "GET", "/api/v1/tasks/1", None, &[]).await;
    let etag = headers
        .get("etag")
        .expect("etag")
        .to_str()
        .unwrap()
        .to_string();
    let mut handles = Vec::new();
    for project in ["Alpha", "Beta"] {
        let app = app.clone();
        let etag = etag.clone();
        handles.push(tokio::spawn(async move {
            let body = json!({"set": {"project": project}});
            let (status, _, response) = send(
                &app,
                "PATCH",
                "/api/v1/tasks/1",
                Some(body),
                &[("if-match", &etag)],
            )
            .await;
            let response = if status == StatusCode::OK {
                Some(
                    json_body(&response)["project"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                )
            } else {
                assert_eq!(status, StatusCode::PRECONDITION_FAILED, "unexpected status");
                assert_eq!(json_body(&response)["code"], "stale_revision");
                None
            };
            (status, response)
        }));
    }
    let mut statuses = Vec::new();
    let mut winner_project = None;
    for handle in handles {
        let (status, project) = handle.await.expect("join patch");
        statuses.push(status);
        if project.is_some() {
            winner_project = project;
        }
    }
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(
        statuses,
        vec![StatusCode::OK, StatusCode::PRECONDITION_FAILED]
    );
    let winner_project = winner_project.expect("one update wins");
    let (status, headers, body) = send(&app, "GET", "/api/v1/tasks/1", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let task = json_body(&body);
    assert_eq!(task["project"], winner_project);
    assert_eq!(task["revision"], 2);
    assert_eq!(
        headers.get("etag").unwrap().to_str().unwrap(),
        format!("\"{}-2\"", task["uuid"].as_str().unwrap())
    );
}

#[tokio::test]
async fn rate_limiting_returns_429_and_exempts_health() {
    let app = test_app_with_hardening(HardeningConfig {
        rate_limit_rps: 5.0,
        rate_limit_burst: 1.0,
        ..Default::default()
    })
    .await;

    let (status, headers, _) = send(&app, "GET", "/api/v1/info", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("x-ratelimit-limit").unwrap(), "1");
    assert_eq!(headers.get("x-ratelimit-remaining").unwrap(), "0");

    let (status, headers, body) = send(&app, "GET", "/api/v1/info", None, &[]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get("retry-after").is_some());
    assert_eq!(headers.get("x-ratelimit-limit").unwrap(), "1");
    assert_eq!(json_body(&body)["code"], "rate_limited");

    let (status, _, body) = send(&app, "GET", "/health", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json_body(&body)["status"], "ok");

    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let (status, headers, _) = send(&app, "GET", "/api/v1/info", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("x-ratelimit-remaining").is_some());
}

#[tokio::test]
async fn body_size_limits_are_applied_per_endpoint() {
    let app = test_app_with_hardening(HardeningConfig {
        max_body_bytes: 4096,
        max_task_bytes: 64,
        max_import_bytes: 2048,
        max_query_bytes: 64,
        max_config_bytes: 64,
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;

    let big_description = "x".repeat(200);
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": big_description})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json_body(&body)["code"], "payload_too_large");

    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "ok"})),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );

    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": format!("description:{}", "y".repeat(80))})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json_body(&body)["code"], "payload_too_large");

    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/config",
        Some(json!({"set": {"default.project": "z".repeat(80)}})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json_body(&body)["code"], "payload_too_large");

    // The import endpoint has its own larger dedicated limit.
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/import",
        Some(json!([{"description": "i".repeat(120), "status": "pending"}])),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json_body(&body)["imported"], 1);
}

#[tokio::test]
async fn audit_log_request_ids_health_and_metrics_are_exposed() {
    let app = test_app().await;
    let (status, headers, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Audited task"})),
        &[("x-request-id", "audit-test-1")],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(headers.get("x-request-id").unwrap(), "audit-test-1");

    let (status, headers, _) = send(
        &app,
        "PATCH",
        "/api/v1/tasks/1",
        Some(json!({"set": {"project": "Audit"}})),
        &[("if-match", headers.get("etag").unwrap().to_str().unwrap())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let generated_request_id = headers
        .get("x-request-id")
        .expect("generated request id")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        generated_request_id.starts_with("req-"),
        "{generated_request_id}"
    );

    let (status, _, body) = send(&app, "GET", "/api/v1/audit?limit=10", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let audit = json_body(&body);
    let entries = audit["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{entries:?}");
    let second = entries
        .iter()
        .find(|entry| entry["request_id"] == "audit-test-1")
        .expect("first audit entry");
    assert_eq!(second["method"], "POST");
    assert_eq!(second["path"], "/api/v1/tasks");
    assert_eq!(second["status"], 201);
    assert!(second["timestamp"].as_str().is_some());
    let first = entries
        .iter()
        .find(|entry| entry["request_id"] == generated_request_id)
        .expect("second audit entry");
    assert_eq!(first["method"], "PATCH");
    assert_eq!(first["path"], "/api/v1/tasks/1");
    assert_eq!(first["status"], 200);

    let (status, _, body) = send(&app, "GET", "/health", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let health = json_body(&body);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));

    let (status, _, body) = send(&app, "GET", "/api/v1/metrics", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let metrics = json_body(&body);
    assert!(metrics["requests_total"].as_u64().unwrap() >= 4);
    assert!(metrics["client_errors_total"].is_u64());
    assert!(metrics["server_errors_total"].is_u64());
    assert!(metrics["rate_limited_total"].is_u64());
    assert!(metrics["uptime_seconds"].is_u64());
    assert!(metrics["mutations_total"].as_u64().unwrap() >= 2);
    assert!(metrics["in_flight"].as_u64().unwrap() >= 1);
    assert!(metrics["latency_ms_avg"].is_f64());
    assert!(metrics["latency_ms_max"].is_f64());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn load_test_concurrent_mixed_requests() {
    let app = test_app_with_hardening(HardeningConfig {
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let mut handles = Vec::new();
    for i in 0..40 {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            let (status, _, body) = send(
                &app,
                "POST",
                "/api/v1/tasks",
                Some(json!({"description": format!("Load {i}"), "project": "Load"})),
                &[],
            )
            .await;
            assert_eq!(
                status,
                StatusCode::CREATED,
                "{}",
                String::from_utf8_lossy(&body)
            );
        }));
    }
    for handle in handles {
        handle.await.expect("join load create");
    }
    let mut read_handles = Vec::new();
    for _ in 0..20 {
        let app = app.clone();
        read_handles.push(tokio::spawn(async move {
            let (status, _, body) = send(
                &app,
                "QUERY",
                "/api/v1/tasks",
                Some(json!({"filter": "project:Load", "limit": 100})),
                &[],
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(json_body(&body)["total"], 40);
        }));
    }
    for handle in read_handles {
        handle.await.expect("join load read");
    }
    let (status, _, body) = send(&app, "GET", "/api/v1/audit?limit=100", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["entries"].as_array().unwrap().len(), 40);
}

#[tokio::test]
async fn hook_timeout_aborts_mutation() {
    let dir = std::env::temp_dir().join(format!(
        "taskpacifist-hook-timeout-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("on-add.01.py");
    std::fs::write(
        &script,
        "#!/bin/sh\nsleep 5\nprintf '{\"description\":\"slow\"}\\n'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let app = test_app_with_hardening(HardeningConfig {
        hook_timeout_ms: 50,
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let (status, headers, _) = send(&app, "GET", "/api/v1/config", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();
    let location = format!("{}", dir.display());
    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/config",
        Some(json!({"set": {"hooks.location": location}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let started = std::time::Instant::now();
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Should not be created"})),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    let problem = json_body(&body);
    assert_eq!(problem["code"], "hook_error");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("timed out after 50 ms"),
        "{problem}"
    );

    let (status, _, body) = send(&app, "GET", "/api/v1/tasks", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["total"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn audit_log_retention_filters_and_pagination() {
    let app = test_app_with_hardening(HardeningConfig {
        audit_max_entries: 3,
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    for i in 0..5 {
        let request_id = format!("audit-r{i}");
        let (status, _, body) = send(
            &app,
            "POST",
            "/api/v1/tasks",
            Some(json!({"description": format!("Audit {i}")})),
            &[("x-request-id", &request_id)],
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&body)
        );
    }
    let (status, _, body) = send(&app, "GET", "/api/v1/audit?limit=10", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let audit = json_body(&body);
    assert_eq!(audit["total"], 3);
    let entries = audit["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    let ids: Vec<_> = entries
        .iter()
        .map(|entry| entry["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["audit-r4", "audit-r3", "audit-r2"]);

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/audit?limit=1&offset=1&method=post&status=201&path=%2Fapi%2Fv1%2Ftasks",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let filtered = json_body(&body);
    assert_eq!(filtered["total"], 3);
    assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["entries"][0]["request_id"], "audit-r3");

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/audit?request_id=audit-r4&since=2000-01-01T00%3A00%3A00Z&until=2999-01-01T00%3A00%3A00Z",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let by_request = json_body(&body);
    assert_eq!(by_request["total"], 1);
    assert_eq!(by_request["entries"][0]["request_id"], "audit-r4");

    let (status, _, body) = send(
        &app,
        "GET",
        "/api/v1/audit?until=2000-01-01T00%3A00%3A00Z",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["total"], 0);

    let (status, _, body) = send(&app, "GET", "/api/v1/audit?status=999", None, &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json_body(&body)["code"], "validation_failed");
    let (status, _, _) = send(&app, "GET", "/api/v1/audit?since=not-a-time", None, &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn request_timeout_returns_504_and_lets_transaction_finish() {
    let dir = std::env::temp_dir().join(format!(
        "taskpacifist-request-timeout-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("on-add.01.py");
    std::fs::write(&script, "#!/bin/sh\nsleep 0.3\ncat\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let app = test_app_with_hardening(HardeningConfig {
        request_timeout_ms: 50,
        hook_timeout_ms: 5000,
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let (status, headers, _) = send(&app, "GET", "/api/v1/config", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();
    let location = format!("{}", dir.display());
    let (status, _, body) = send(
        &app,
        "PATCH",
        "/api/v1/config",
        Some(json!({"set": {"hooks.location": location}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let started = std::time::Instant::now();
    let (status, _, body) = send(
        &app,
        "POST",
        "/api/v1/tasks",
        Some(json!({"description": "Slow hook task"})),
        &[],
    )
    .await;
    assert_eq!(
        status,
        StatusCode::GATEWAY_TIMEOUT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(started.elapsed() < std::time::Duration::from_millis(250));
    let problem = json_body(&body);
    assert_eq!(problem["code"], "gateway_timeout");

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let (status, _, body) = send(&app, "GET", "/api/v1/tasks", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["total"],
        1,
        "timed-out mutation should complete in the background"
    );

    let (status, _, body) = send(&app, "GET", "/api/v1/metrics", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let metrics = json_body(&body);
    assert!(metrics["in_flight"].as_u64().unwrap() >= 1);
    assert!(metrics["mutations_total"].as_u64().unwrap() >= 2);
    assert!(metrics["latency_ms_max"].as_f64().unwrap() >= 1.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soak_test_sustained_mixed_workload() {
    let app = test_app_with_hardening(HardeningConfig {
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let workers = 6usize;
    let rounds = 12usize;
    let mut handles = Vec::new();
    for worker in 0..workers {
        let app = app.clone();
        handles.push(tokio::spawn(async move {
            for round in 0..rounds {
                let description = format!("Soak worker {worker} round {round}");
                let (status, headers, body) = send(
                    &app,
                    "POST",
                    "/api/v1/tasks",
                    Some(json!({"description": description, "project": "Soak"})),
                    &[],
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::CREATED,
                    "{}",
                    String::from_utf8_lossy(&body)
                );
                let task = json_body(&body);
                let uuid = task["uuid"].as_str().unwrap().to_string();
                let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

                let (status, _, body) = send(
                    &app,
                    "QUERY",
                    "/api/v1/count",
                    Some(json!({"filter": "project:Soak"})),
                    &[],
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
                assert!(json_body(&body)["count"].as_u64().unwrap() >= 1);

                let (status, headers, body) = send(
                    &app,
                    "PATCH",
                    &format!("/api/v1/tasks/{uuid}"),
                    Some(json!({"set": {"priority": "M"}})),
                    &[("if-match", &etag)],
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
                let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

                let (status, _, body) = send(
                    &app,
                    "POST",
                    &format!("/api/v1/tasks/{uuid}/complete"),
                    None,
                    &[("if-match", &etag)],
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            }
        }));
    }
    for handle in handles {
        handle.await.expect("join soak worker");
    }
    let expected = workers * rounds;
    let (status, _, body) = send(
        &app,
        "QUERY",
        "/api/v1/tasks",
        Some(json!({"filter": "project:Soak status:completed", "limit": 500})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json_body(&body)["total"], expected);

    let expected_mutations = (expected * 3) as u64;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (status, _, body) = send(&app, "GET", "/api/v1/audit?limit=1", None, &[]).await;
        assert_eq!(status, StatusCode::OK);
        let total = json_body(&body)["total"].as_u64().unwrap();
        if total >= expected_mutations || std::time::Instant::now() >= deadline {
            assert_eq!(total, expected_mutations, "audit entries after soak");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let (status, _, body) = send(&app, "GET", "/api/v1/metrics", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let metrics = json_body(&body);
    assert!(metrics["mutations_total"].as_u64().unwrap() >= expected_mutations);
    assert!(metrics["requests_total"].as_u64().unwrap() >= expected_mutations);
}

#[tokio::test]
async fn cors_preflight_and_headers_follow_configured_origin() {
    let app = test_app_with_hardening(HardeningConfig {
        cors_origin: Some("https://ui.example.com".to_string()),
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;

    let (status, headers, _) = send(
        &app,
        "OPTIONS",
        "/api/v1/tasks",
        None,
        &[
            ("origin", "https://ui.example.com"),
            ("access-control-request-method", "POST"),
            (
                "access-control-request-headers",
                "authorization, content-type",
            ),
        ],
    )
    .await;
    assert!(status.is_success(), "{status}");
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("https://ui.example.com")
    );
    let allow_methods = headers
        .get("access-control-allow-methods")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_uppercase();
    assert!(allow_methods.contains("POST"), "{allow_methods}");
    assert!(allow_methods.contains("QUERY"), "{allow_methods}");
    let allow_headers = headers
        .get("access-control-allow-headers")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(allow_headers.contains("authorization"), "{allow_headers}");
    assert!(allow_headers.contains("content-type"), "{allow_headers}");

    let (status, headers, _) = send(
        &app,
        "GET",
        "/api/v1/info",
        None,
        &[("origin", "https://ui.example.com")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("https://ui.example.com")
    );
    let exposed = headers
        .get("access-control-expose-headers")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(exposed.contains("x-request-id"), "{exposed}");
    assert!(exposed.contains("etag"), "{exposed}");

    let (status, headers, _) = send(
        &app,
        "GET",
        "/api/v1/info",
        None,
        &[("origin", "https://other.example.com")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn cors_wildcard_allows_any_origin_and_default_disables_cors() {
    let wildcard_app = test_app_with_hardening(HardeningConfig {
        cors_origin: Some("*, https://extra.example.com".to_string()),
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let (status, headers, _) = send(
        &wildcard_app,
        "GET",
        "/health",
        None,
        &[("origin", "https://anything.example.com")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|value| value.to_str().ok()),
        Some("*")
    );

    let default_app = test_app_with_hardening(HardeningConfig {
        rate_limit_rps: 0.0,
        rate_limit_burst: 0.0,
        ..Default::default()
    })
    .await;
    let (status, headers, _) = send(
        &default_app,
        "GET",
        "/health",
        None,
        &[("origin", "https://anything.example.com")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("access-control-allow-origin").is_none());
}
