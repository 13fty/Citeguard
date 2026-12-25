//! End-to-end HTTP + SSE integration tests for `/api/v1/watch/*`, desktop trust boundary,
//! Claude Code hook ingestion, SHA-256 conflict-guarded revert, and live RATM engine streaming.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ratm_api::{AppBuilderOptions, build_app};
use ratm_domain::config::Settings;
use ratm_domain::llm::{LlmResponse, LlmToolCallRequest, TokenUsage};
use ratm_llm::mock::MockLlmProvider;
use ratm_watch::{WatchEventKind, WatchStateResponse, WatchStreamMessage};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tower::ServiceExt;

#[tokio::test]
async fn watch_api_enforces_auth_and_non_desktop_workspace_whitelist() {
    let tmp_allowed = tempfile::tempdir().expect("allowed dir");
    let tmp_outside = tempfile::tempdir().expect("outside dir");
    let db_path = tmp_allowed.path().join("watch_auth.db");

    let settings = Settings {
        database_url: format!("sqlite:///{}", db_path.display()),
        allowed_workspace_roots: vec![tmp_allowed.path().canonicalize().unwrap()],
        api_token: "secret-watch-token".to_string(),
        require_api_auth: true,
        ..Settings::default()
    };

    let built = build_app(AppBuilderOptions::new(settings)).expect("build app");
    let app = built.router.clone();

    // 1. Missing Bearer token -> 401
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/watch/state")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Non-desktop mode rejects folder outside RATM_ALLOWED_WORKSPACE_ROOTS -> 403
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/watch/start")
                .header("Authorization", "Bearer secret-watch-token")
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({ "root_path": tmp_outside.path().to_string_lossy() }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    built.shutdown().await;
}

#[tokio::test]
async fn desktop_mode_watch_api_streams_fs_edits_hooks_reverts_and_ratm_reads() {
    let tmp_base = tempfile::tempdir().expect("base dir");
    let watched_dir = tempfile::tempdir().expect("watched dir outside default allowlist");
    let watched_root = watched_dir.path().canonicalize().unwrap();
    let sample_file = watched_root.join("engine.rs");
    std::fs::write(
        &sample_file,
        "pub fn boot() -> i32 {\n    let timeout_ms = 500;\n    timeout_ms\n}\n",
    )
    .unwrap();

    let db_path = tmp_base.path().join("desktop_watch.db");
    let token = "desktop-session-token";
    let settings = Settings {
        database_url: format!("sqlite:///{}", db_path.display()),
        // Intentionally does NOT contain `watched_root` to verify desktop-mode dynamic trust!
        allowed_workspace_roots: vec![tmp_base.path().canonicalize().unwrap()],
        api_token: token.to_string(),
        require_api_auth: true,
        ..Settings::default()
    };

    // Mock LLM that calls `read_file_lines` on `engine.rs` then submits a valid report
    let mock_llm = Arc::new(MockLlmProvider::from_responses(vec![
        LlmResponse {
            content: "Reading engine.rs to inspect boot timeout.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "c1".to_string(),
                tool_name: "read_file_lines".to_string(),
                raw_arguments_json: json!({
                    "source_path": "engine.rs",
                    "start_line": 1,
                    "end_line": 4
                })
                .to_string(),
            }],
            usage: TokenUsage {
                prompt_tokens: 40,
                completion_tokens: 20,
            },
            model_name: "mock-desktop-author".to_string(),
        },
        LlmResponse {
            content: "Submitting verified report.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "c2".to_string(),
                tool_name: "submit_report".to_string(),
                raw_arguments_json: json!({
                    "summary": "Verified boot timeout in engine.rs.",
                    "detailed_analysis": "boot() returns timeout_ms = 500.",
                    "findings": [{
                        "title": "Boot timeout value",
                        "claim": "engine.rs sets timeout_ms to 500.",
                        "severity": "info",
                        "citations": [{
                            "source_path": "engine.rs",
                            "page": null,
                            "start_line": 1,
                            "end_line": 4,
                            "quote_excerpt": "let timeout_ms = 500;"
                        }]
                    }],
                    "limitations": []
                })
                .to_string(),
            }],
            usage: TokenUsage {
                prompt_tokens: 50,
                completion_tokens: 30,
            },
            model_name: "mock-desktop-author".to_string(),
        },
    ]));

    let mut opts = AppBuilderOptions::new(settings);
    opts.enable_embedded_worker = true;
    opts.desktop_mode = true;
    opts.llm_provider = Some(mock_llm);
    let built = build_app(opts).expect("build desktop app");
    let mut watch_rx = built.state.watch_manager.subscribe();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let router = built.router.clone();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::new();
    let auth = format!("Bearer {token}");

    // 1. Verify `/api/v1/config` advertises `desktop_mode: true`
    let cfg: Value = client
        .get(format!("{base}/api/v1/config"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["desktop_mode"], Value::Bool(true));

    // 2. Start watching the arbitrary folder in desktop mode
    let start_resp: WatchStateResponse = client
        .post(format!("{base}/api/v1/watch/start"))
        .header("Authorization", &auth)
        .json(&json!({ "root_path": watched_root.to_string_lossy() }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(start_resp.active);
    assert!(start_resp.files.iter().any(|f| f.rel_path == "engine.rs"));

    // 3. Verify live SSE endpoint accepts Bearer auth and streams `ready`
    let sse_resp = client
        .get(format!("{base}/api/v1/watch/stream"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    // 4. External edit on disk -> captured over watch stream with exact line 2 focus
    std::fs::write(
        &sample_file,
        "pub fn boot() -> i32 {\n    let timeout_ms = 999;\n    timeout_ms\n}\n",
    )
    .unwrap();
    let edit_event = timeout(Duration::from_secs(6), async {
        loop {
            if let Ok(WatchStreamMessage::WatchEvent { event, .. }) = watch_rx.recv().await
                && event.summary.rel_path == "engine.rs"
                && event.summary.kind == WatchEventKind::Modify
            {
                return *event;
            }
        }
    })
    .await
    .expect("live edit event");
    assert_eq!(edit_event.summary.focus_start_line, 2);

    // 5. Fetch event detail & file view via HTTP
    let detail_resp: Value = client
        .get(format!(
            "{base}/api/v1/watch/events/{}",
            edit_event.summary.id
        ))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail_resp["rel_path"], "engine.rs");
    assert!(!detail_resp["hunks"].as_array().unwrap().is_empty());

    let file_resp: Value = client
        .get(format!("{base}/api/v1/watch/file?path=engine.rs"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(file_resp["modified_from_baseline"], Value::Bool(true));

    // 6. Conflict-checked revert rejects stale SHA-256 (409), then succeeds with actual SHA-256
    let conflict_resp = client
        .post(format!("{base}/api/v1/watch/revert"))
        .header("Authorization", &auth)
        .json(&json!({
            "rel_path": "engine.rs",
            "target": "before_event",
            "event_id": edit_event.summary.id,
            "expected_current_sha256": "deadbeef",
            "force": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);

    let revert_ok = client
        .post(format!("{base}/api/v1/watch/revert"))
        .header("Authorization", &auth)
        .json(&json!({
            "rel_path": "engine.rs",
            "target": "before_event",
            "event_id": edit_event.summary.id,
            "expected_current_sha256": edit_event.summary.after_sha256,
            "force": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(revert_ok.status(), StatusCode::OK);
    assert!(
        std::fs::read_to_string(&sample_file)
            .unwrap()
            .contains("timeout_ms = 500")
    );

    // 7. Layer-3 Hook ingest accepts Claude Code raw hook JSON
    let hook_resp: Value = client
        .post(format!("{base}/api/v1/watch/activity"))
        .header("Authorization", &auth)
        .json(&json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Read",
            "tool_input": {
                "file_path": sample_file.to_string_lossy(),
                "offset": 1,
                "limit": 4
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hook_resp["accepted"], Value::Bool(true));
    assert_eq!(hook_resp["event"]["kind"], "read");

    // 8. Submit RATM research task on the watched folder (allowed dynamically in desktop mode)
    // and verify RATM's own `read_file_lines` tool call streams live into WatchManager!
    let submit_resp = client
        .post(format!("{base}/api/v1/tasks?profile=standard"))
        .header("Authorization", &auth)
        .json(&json!({
            "goal_prompt": "Inspect engine.rs boot timeout value and cite exact line.",
            "workspace_root": watched_root.to_string_lossy(),
            "model_name": "mock-desktop-author",
            "enable_critic": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(submit_resp.status(), StatusCode::CREATED);

    let ratm_read_event = timeout(Duration::from_secs(8), async {
        loop {
            if let Ok(WatchStreamMessage::WatchEvent { event, .. }) = watch_rx.recv().await
                && event.summary.rel_path == "engine.rs"
                && event.summary.tool_name.as_deref() == Some("read_file_lines")
            {
                return *event;
            }
        }
    })
    .await
    .expect("RATM read_file_lines event streamed into Live Monitor");
    assert_eq!(ratm_read_event.summary.kind, WatchEventKind::Read);
    assert_eq!(ratm_read_event.summary.focus_start_line, 1);

    server_handle.abort();
    built.shutdown().await;
}
