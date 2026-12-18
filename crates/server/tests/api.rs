use std::collections::HashMap;

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use taskpacifist_server::{build_router, open_state};
use tower::ServiceExt;

async fn test_app() -> Router {
    let state = open_state(":memory:", HashMap::new(), "UTC".to_string())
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
        "/v1/tasks",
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

    let (status, headers, body) = send(&app, "GET", &format!("/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["description"], "Write the API");
    let etag2 = headers.get("etag").unwrap().to_str().unwrap();
    assert_eq!(etag, etag2);

    let (status, _, _) = send(
        &app,
        "GET",
        &format!("/v1/tasks/{uuid}"),
        None,
        &[("if-none-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);

    // Missing If-Match is rejected.
    let (status, _, _) = send(
        &app,
        "PATCH",
        "/v1/tasks/1",
        Some(json!({"addTags": ["urgent"]})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);

    let (status, headers, body) = send(
        &app,
        "PATCH",
        "/v1/tasks/1",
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
        "/v1/tasks/1",
        Some(json!({"set": {"project": "Home"}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(json_body(&body)["code"], "stale_revision");

    let (status, _, body) = send(&app, "POST", "/v1/tasks/1/start", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(json_body(&body)["start"].is_string());

    let (status, _, body) = send(&app, "POST", "/v1/tasks/1/stop", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body).get("start").is_none());

    let (status, _, _) = send(
        &app,
        "POST",
        "/v1/tasks/1/complete",
        None,
        &[("if-match", &etag_v2)],
    )
    .await;
    // etag_v2 is now stale because start and stop incremented the revision.
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);

    let (status, _, body) = send(&app, "POST", "/v1/tasks/1/complete", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["task"]["status"], "completed");
    assert!(result["task"]["end"].is_string());

    // Completed task cannot be completed again.
    let (status, _, _) = send(&app, "POST", "/v1/tasks/1/complete", None, &[]).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn waiting_and_delete() {
    let app = test_app().await;
    let (status, _, body) = send(
        &app,
        "POST",
        "/v1/tasks",
        Some(json!({"description": "Later", "wait": "2030-01-01"})),
        &[("x-time-zone", "UTC")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let task = json_body(&body);
    assert_eq!(task["status"], "waiting");
    let etag = format!("\"{}-1\"", task["uuid"].as_str().unwrap());

    let (status, _, body) = send(&app, "GET", "/v1/tasks?report=waiting", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let result = json_body(&body);
    assert_eq!(result["total"], 1);
    assert_eq!(result["tasks"][0]["description"], "Later");

    let (status, _, _) = send(
        &app,
        "PATCH",
        "/v1/tasks/1",
        Some(json!({"set": {"wait": null}})),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &app,
        "DELETE",
        "/v1/tasks/1",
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
            "/v1/tasks",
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
        "/v1/tasks",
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
        "/v1/tasks",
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
        "/v1/tasks?filter=status:pending&sort=id%2B&limit=1",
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
        &format!("/v1/tasks?filter=status%3Apending&sort=id%2B&limit=1&cursor={cursor}"),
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
        "/v1/tasks",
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
        "/v1/count",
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
        "/v1/export",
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
    let (status, _, body) = send(&app, "GET", "/v1/projects", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let projects = json_body(&body);
    assert_eq!(projects["projects"].as_array().unwrap().len(), 2);
    let (status, _, body) = send(&app, "GET", "/v1/tags", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body)["tags"].as_array().unwrap().len() >= 3);
    let (status, _, body) = send(&app, "GET", "/v1/reports", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body)["reports"].as_array().unwrap().len() >= 4);
}

#[tokio::test]
async fn config_patch_and_rc_override() {
    let app = test_app().await;
    let (status, headers, _) = send(&app, "GET", "/v1/config", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers.get("etag").unwrap().to_str().unwrap().to_string();

    let (status, _, body) = send(
        &app,
        "PATCH",
        "/v1/config",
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
        "/v1/config?rc=default.project%3DOverride",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["values"]["default.project"], "Override");
    assert_eq!(json_body(&body)["values"]["timezone"], "America/Sao_Paulo");

    let (status, _, body) = send(&app, "GET", "/v1/info", None, &[]).await;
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
        "/v1/tasks",
        Some(json!({"description": "secret"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, _) = send(
        &app,
        "POST",
        "/v1/tasks",
        Some(json!({"description": "alice task"})),
        &[("authorization", "Bearer tok-a")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, body) = send(
        &app,
        "QUERY",
        "/v1/tasks",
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
        "/v1/tasks",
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
        "/v1/tasks",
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
        &format!("/v1/tasks/{template_uuid}"),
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
        &format!("/v1/tasks/{template_uuid}/complete"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, body) = send(
        &app,
        "POST",
        &format!("/v1/tasks/{child_uuid}/complete"),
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
        &format!("/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mask"], "+");

    let (status, _, body) = send(&app, "POST", "/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json_body(&body)["reverted"]["command"], "complete");

    let (status, _, body) = send(&app, "GET", &format!("/v1/tasks/{child_uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["status"], "pending");
    let (status, _, body) = send(
        &app,
        "GET",
        &format!("/v1/tasks/{template_uuid}"),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["mask"], "-");
}

#[tokio::test]
async fn bulk_actions_are_atomic_by_default_and_report_partial_errors() {
    let app = test_app().await;
    for description in ["first", "second"] {
        let (status, _, _) = send(
            &app,
            "POST",
            "/v1/tasks",
            Some(json!({"description": description})),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (status, _, body) = send(
        &app,
        "POST",
        "/v1/tasks/actions",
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

    let (status, _, _) = send(&app, "POST", "/v1/tasks/1/start", None, &[]).await;
    assert_eq!(status, StatusCode::OK);

    let action = json!({"filter": "status:pending", "action": "start"});
    let (status, _, body) =
        send(&app, "POST", "/v1/tasks/actions", Some(action.clone()), &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem = json_body(&body);
    assert_eq!(problem["errors"][0]["code"], "already_started");
    let (_, _, body) = send(&app, "GET", "/v1/tasks/2", None, &[]).await;
    assert!(json_body(&body).get("start").is_none());

    let mut soft = action;
    soft["atomic"] = json!(false);
    let (status, _, body) = send(&app, "POST", "/v1/tasks/actions", Some(soft), &[]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let result = json_body(&body);
    assert_eq!(result["applied"], 1);
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    let (_, _, body) = send(&app, "GET", "/v1/tasks/2", None, &[]).await;
    assert!(json_body(&body)["start"].is_string());
}

#[tokio::test]
async fn idempotency_key_replays_identical_mutations() {
    let app = test_app().await;
    let payload = json!({"description": "Only once"});
    let headers = [("idempotency-key", "create-once")];
    let (status, _, body) = send(&app, "POST", "/v1/tasks", Some(payload.clone()), &headers).await;
    assert_eq!(status, StatusCode::CREATED);
    let first_uuid = json_body(&body)["uuid"].as_str().unwrap().to_string();

    let (status, response_headers, body) =
        send(&app, "POST", "/v1/tasks", Some(payload), &headers).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(response_headers.get("idempotent-replayed").unwrap(), "true");
    assert_eq!(json_body(&body)["uuid"], first_uuid);

    let (_, _, body) = send(
        &app,
        "QUERY",
        "/v1/tasks",
        Some(json!({"filter": "status:pending"})),
        &[],
    )
    .await;
    assert_eq!(json_body(&body)["total"], 1);

    let (status, _, body) = send(
        &app,
        "POST",
        "/v1/tasks",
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
        "/v1/tasks",
        Some(json!({"description": "Original", "project": "Home", "priority": "H"})),
        &[],
    )
    .await;
    let uuid = json_body(&body)["uuid"].as_str().unwrap().to_string();

    let (status, _, body) = send(&app, "POST", "/v1/tasks/1/duplicate", None, &[]).await;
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
        "/v1/tasks/1/annotations",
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
        "/v1/tasks/1/annotations/0",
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
        "/v1/tasks/1/purge",
        None,
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(&app, "GET", &format!("/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, body) = send(&app, "POST", "/v1/undo", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["reverted"]["command"], "purge");
    let (status, _, body) = send(&app, "GET", &format!("/v1/tasks/{uuid}"), None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["description"], "Original");

    for path in ["/v1/stats", "/v1/summary", "/v1/history", "/v1/undo"] {
        let (status, _, _) = send(&app, "GET", path, None, &[]).await;
        assert_eq!(status, StatusCode::OK, "GET {path}");
    }
    let (_, _, body) = send(&app, "GET", "/v1/history", None, &[]).await;
    assert!(!json_body(&body)["months"].as_array().unwrap().is_empty());

    let (status, _, body) = send(&app, "GET", "/v1/history?period=daily", None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let history = json_body(&body);
    assert_eq!(history["period"], "daily");
    assert!(!history["buckets"].as_array().unwrap().is_empty());
    assert!(history["buckets"][0]["added"].as_i64().unwrap() >= 1);

    let (status, _, _) = send(&app, "GET", "/v1/history?period=hourly", None, &[]).await;
    assert!(status.is_client_error());

    let (status, _, body) = send(
        &app,
        "GET",
        "/v1/burndown?period=weekly&cumulative=off",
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
        "/v1/burndown?period=annual&cumulative=on",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["period"], "annual");
}
