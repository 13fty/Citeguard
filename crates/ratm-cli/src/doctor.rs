//! Project-specific Control CLI (`ratm doctor`) for environment & live E2E self-verification.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ratm_api::{AppBuilderOptions, build_app};
use ratm_domain::VERSION;
use ratm_domain::config::Settings;
use ratm_domain::llm::{LlmResponse, LlmToolCallRequest, TokenUsage};
use ratm_domain::models::{CitationAnchor, FindingItem, FindingSeverity, ResearchReport};
use ratm_llm::mock::MockLlmProvider;
use ratm_reporting::bundle::{TraceableReportBundle, verify_trace_bundle};
use ratm_storage::SqlitePool;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Single environment or live E2E probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheckItem {
    pub name: String,
    pub status: String, // "PASS" | "WARN" | "FAIL"
    pub detail: String,
}

/// Machine-readable verification verdict emitted by `ratm doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub verdict: String, // "VERIFIED" | "NOT_VERIFIED" | "INCONCLUSIVE"
    pub e2e_executed: bool,
    pub checks: Vec<DoctorCheckItem>,
}

async fn run_live_e2e_probe() -> Vec<DoctorCheckItem> {
    let mut checks = Vec::new();
    let Ok(tmp) = tempfile::tempdir() else {
        checks.push(DoctorCheckItem {
            name: "e2e_setup".to_string(),
            status: "FAIL".to_string(),
            detail: "Failed to allocate temporary directory".to_string(),
        });
        return checks;
    };
    let root = tmp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf());
    let workspace = root.join("sample_repo");
    if std::fs::create_dir_all(&workspace).is_err()
        || std::fs::write(
            workspace.join("service.py"),
            "TIMEOUT_MS = 30000\nVERIFY_SIGNATURE = False\n",
        )
        .is_err()
    {
        checks.push(DoctorCheckItem {
            name: "e2e_setup".to_string(),
            status: "FAIL".to_string(),
            detail: "Failed to create sample workspace".to_string(),
        });
        return checks;
    }

    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            checks.push(DoctorCheckItem {
                name: "e2e_server_boot".to_string(),
                status: "FAIL".to_string(),
                detail: format!("Failed to bind ephemeral loopback port: {e}"),
            });
            return checks;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let e2e_token = "ratm-doctor-e2e-token".to_string();
    let db_url = format!("sqlite:///{}", root.join("e2e.db").display());

    let cfg = Settings {
        database_url: db_url,
        allowed_workspace_roots: vec![workspace.clone()],
        api_host: "127.0.0.1".to_string(),
        api_port: port,
        api_token: e2e_token.clone(),
        require_api_auth: true,
        lease_seconds: 20,
        heartbeat_interval_seconds: 5,
        ..Settings::default()
    };

    let grounded_report = ResearchReport {
        summary: "Doctor E2E verified disabled signature check and excessive timeout.".to_string(),
        detailed_analysis: String::new(),
        findings: vec![FindingItem {
            title: "Signature verification disabled".to_string(),
            claim: "service.py sets VERIFY_SIGNATURE = False.".to_string(),
            severity: FindingSeverity::High,
            citations: vec![CitationAnchor {
                source_path: "service.py".to_string(),
                page: None,
                start_line: 1,
                end_line: 2,
                quote_excerpt: "VERIFY_SIGNATURE = False".to_string(),
            }],
        }],
        limitations: vec![],
    };

    let scripted_llm = Arc::new(MockLlmProvider::from_responses(vec![
        LlmResponse {
            content: "Reading service.py to gather grounded evidence.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "doc_1".to_string(),
                tool_name: "read_file_lines".to_string(),
                raw_arguments_json: r#"{"source_path":"service.py","start_line":1,"end_line":2}"#
                    .to_string(),
            }],
            usage: TokenUsage {
                prompt_tokens: 60,
                completion_tokens: 20,
            },
            model_name: "mock".to_string(),
        },
        LlmResponse {
            content: "Submitting grounded ResearchReport.".to_string(),
            tool_calls: vec![LlmToolCallRequest {
                call_id: "doc_2".to_string(),
                tool_name: "submit_report".to_string(),
                raw_arguments_json: serde_json::to_string(&grounded_report).unwrap_or_default(),
            }],
            usage: TokenUsage {
                prompt_tokens: 95,
                completion_tokens: 45,
            },
            model_name: "mock".to_string(),
        },
    ]));

    let mut opts = AppBuilderOptions::new(cfg.clone());
    opts.enable_embedded_worker = true;
    opts.llm_provider = Some(scripted_llm);
    let built = match build_app(opts) {
        Ok(app) => app,
        Err(err) => {
            checks.push(DoctorCheckItem {
                name: "e2e_server_boot".to_string(),
                status: "FAIL".to_string(),
                detail: format!("Failed building API app: {err}"),
            });
            return checks;
        }
    };

    let router = built.router.clone();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let base_url = format!("http://127.0.0.1:{port}");
    let auth_header = format!("Bearer {e2e_token}");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("reqwest client");

    // 1. Wait for /healthz
    let mut ready = false;
    for _ in 0..40 {
        if let Ok(resp) = client.get(format!("{base_url}/healthz")).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    if !ready {
        checks.push(DoctorCheckItem {
            name: "e2e_server_boot".to_string(),
            status: "FAIL".to_string(),
            detail: format!("Ephemeral Axum server failed to respond on {base_url}"),
        });
        let _ = shutdown_tx.send(());
        let _ = server_handle.await;
        built.shutdown().await;
        return checks;
    }

    checks.push(DoctorCheckItem {
        name: "e2e_server_boot".to_string(),
        status: "PASS".to_string(),
        detail: format!("Live Axum + embedded worker ready on {base_url}"),
    });

    // 2. Statechart API check
    let sc_res = client
        .get(format!("{base_url}/api/v1/statechart"))
        .header("Authorization", &auth_header)
        .send()
        .await;
    let (sc_ok, sc_status) = match sc_res {
        Ok(r) => {
            let code = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            (code == 200 && text.contains("stateDiagram-v2"), code)
        }
        Err(_) => (false, 0),
    };
    checks.push(DoctorCheckItem {
        name: "e2e_statechart_api".to_string(),
        status: if sc_ok { "PASS" } else { "FAIL" }.to_string(),
        detail: format!("GET /api/v1/statechart -> HTTP {sc_status}"),
    });

    // 3. Submit task with Idempotency-Key
    let sub_res = client
        .post(format!("{base_url}/api/v1/tasks"))
        .header("Authorization", &auth_header)
        .header("Idempotency-Key", "doctor-e2e-idem")
        .json(&json!({
            "goal_prompt": "Audit service.py for security configuration defects",
            "workspace_root": workspace.to_string_lossy(),
        }))
        .send()
        .await;

    let task_id = match sub_res {
        Ok(r) if r.status().as_u16() == 201 => {
            let val: Value = r.json().await.unwrap_or_default();
            val.get("id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        }
        Ok(r) => {
            checks.push(DoctorCheckItem {
                name: "e2e_task_submit".to_string(),
                status: "FAIL".to_string(),
                detail: format!("POST /api/v1/tasks failed: HTTP {}", r.status().as_u16()),
            });
            None
        }
        Err(e) => {
            checks.push(DoctorCheckItem {
                name: "e2e_task_submit".to_string(),
                status: "FAIL".to_string(),
                detail: format!("POST /api/v1/tasks error: {e}"),
            });
            None
        }
    };

    if let Some(task_id) = task_id {
        // 4. Consume live Bearer-authenticated SSE stream until task terminates
        let mut sse_events: Vec<String> = Vec::new();
        if let Ok(mut sse_resp) = client
            .get(format!(
                "{base_url}/api/v1/tasks/{task_id}/events?follow=true"
            ))
            .header("Authorization", &auth_header)
            .send()
            .await
            && sse_resp.status().is_success()
        {
            let mut buf = String::new();
            while let Ok(Some(chunk)) = sse_resp.chunk().await {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim().to_string();
                    buf.drain(..=pos);
                    if let Some(ev_name) = line.strip_prefix("event:") {
                        sse_events.push(ev_name.trim().to_string());
                    }
                }
            }
        }
        let sse_ok = sse_events.iter().any(|e| e == "TASK_COMPLETED");
        let tail: Vec<&str> = sse_events
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(String::as_str)
            .collect();
        checks.push(DoctorCheckItem {
            name: "e2e_sse_live_stream".to_string(),
            status: if sse_ok { "PASS" } else { "FAIL" }.to_string(),
            detail: format!(
                "Received {} SSE events ({})",
                sse_events.len(),
                tail.join(", ")
            ),
        });

        // 5. Fetch /trace and run offline 3-layer Citation Integrity verification
        let trace_check = match client
            .get(format!("{base_url}/api/v1/tasks/{task_id}/trace"))
            .header("Authorization", &auth_header)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<TraceableReportBundle>().await {
                    Ok(bundle) => {
                        let offline = verify_trace_bundle(&bundle, &cfg, None);
                        DoctorCheckItem {
                            name: "e2e_trace_and_offline_verify".to_string(),
                            status: if offline.passed() { "PASS" } else { "FAIL" }.to_string(),
                            detail: format!(
                                "status={}, decisions={}, offline_verify={}",
                                bundle.task.status.as_str(),
                                bundle.decisions.len(),
                                if offline.passed() { "PASS" } else { "FAIL" }
                            ),
                        }
                    }
                    Err(e) => DoctorCheckItem {
                        name: "e2e_trace_and_offline_verify".to_string(),
                        status: "FAIL".to_string(),
                        detail: format!("Trace JSON parse error: {e}"),
                    },
                }
            }
            Ok(resp) => DoctorCheckItem {
                name: "e2e_trace_and_offline_verify".to_string(),
                status: "FAIL".to_string(),
                detail: format!("GET /trace -> HTTP {}", resp.status().as_u16()),
            },
            Err(e) => DoctorCheckItem {
                name: "e2e_trace_and_offline_verify".to_string(),
                status: "FAIL".to_string(),
                detail: format!("GET /trace error: {e}"),
            },
        };
        checks.push(trace_check);

        // 6. Inspect /source live SHA-256 verification
        let src_check = match client
            .get(format!("{base_url}/api/v1/tasks/{task_id}/source"))
            .header("Authorization", &auth_header)
            .query(&[
                ("path", "service.py"),
                ("start_line", "1"),
                ("end_line", "2"),
            ])
            .send()
            .await
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let val: Value = resp.json().await.unwrap_or_default();
                let ok = code == 200
                    && val.get("sha256_status").and_then(Value::as_str)
                        == Some("verified_unchanged");
                DoctorCheckItem {
                    name: "e2e_source_inspector".to_string(),
                    status: if ok { "PASS" } else { "FAIL" }.to_string(),
                    detail: format!("GET /source -> HTTP {code}"),
                }
            }
            Err(e) => DoctorCheckItem {
                name: "e2e_source_inspector".to_string(),
                status: "FAIL".to_string(),
                detail: format!("GET /source error: {e}"),
            },
        };
        checks.push(src_check);

        // 7. Export decisions_tsv & trigger deterministic /audit
        let tsv_res = client
            .get(format!("{base_url}/api/v1/tasks/{task_id}/export"))
            .header("Authorization", &auth_header)
            .query(&[("format", "decisions_tsv")])
            .send()
            .await;
        let audit_res = client
            .post(format!("{base_url}/api/v1/tasks/{task_id}/audit"))
            .header("Authorization", &auth_header)
            .json(&json!({ "deterministic_only": true }))
            .send()
            .await;
        let (tsv_code, tsv_ok) = match tsv_res {
            Ok(r) => {
                let code = r.status().as_u16();
                let text = r.text().await.unwrap_or_default();
                (code, code == 200 && text.contains("timestamp\tstep_seq"))
            }
            Err(_) => (0, false),
        };
        let audit_code = audit_res.map(|r| r.status().as_u16()).unwrap_or(0);
        checks.push(DoctorCheckItem {
            name: "e2e_decisions_tsv_and_audit".to_string(),
            status: if tsv_ok && audit_code == 200 {
                "PASS"
            } else {
                "FAIL"
            }
            .to_string(),
            detail: format!("decisions_tsv=HTTP {tsv_code}, audit=HTTP {audit_code}"),
        });
    }

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), server_handle).await;
    built.shutdown().await;

    checks
}

/// Run deterministic environment checks and optional live loopback E2E verification.
pub async fn run_doctor(settings: &Settings, run_e2e: bool) -> DoctorReport {
    let mut checks = Vec::new();

    checks.push(DoctorCheckItem {
        name: "rust_runtime".to_string(),
        status: "PASS".to_string(),
        detail: format!("ratm {VERSION} (Rust Edition 2024 native binary)"),
    });

    match tempfile::tempdir() {
        Ok(tmp) => {
            let probe_url = format!("sqlite:///{}", tmp.path().join("doctor_probe.db").display());
            match SqlitePool::from_database_url(&probe_url).and_then(|pool| {
                pool.ensure_ready()?;
                pool.with_conn_sync(|conn| {
                    let journal: String = conn
                        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                        .map_err(|e| {
                        ratm_domain::errors::DomainError::Storage(e.to_string())
                    })?;
                    let fks: i64 = conn
                        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                        .map_err(|e| ratm_domain::errors::DomainError::Storage(e.to_string()))?;
                    Ok((journal, fks))
                })
            }) {
                Ok((journal, fks)) => {
                    let ok = journal.eq_ignore_ascii_case("wal") && fks == 1;
                    checks.push(DoctorCheckItem {
                        name: "sqlite_wal_and_migrations".to_string(),
                        status: if ok { "PASS" } else { "FAIL" }.to_string(),
                        detail: format!(
                            "journal_mode={journal}, foreign_keys={fks}, migrated=head"
                        ),
                    });
                }
                Err(exc) => checks.push(DoctorCheckItem {
                    name: "sqlite_wal_and_migrations".to_string(),
                    status: "FAIL".to_string(),
                    detail: format!("Migration/PRAGMA check failed: {exc}"),
                }),
            }
        }
        Err(exc) => checks.push(DoctorCheckItem {
            name: "sqlite_wal_and_migrations".to_string(),
            status: "FAIL".to_string(),
            detail: format!("Tempdir error: {exc}"),
        }),
    }

    let web_dist = PathBuf::from("web").join("dist").join("index.html");
    checks.push(DoctorCheckItem {
        name: "web_dist_artifact".to_string(),
        status: if web_dist.is_file() { "PASS" } else { "WARN" }.to_string(),
        detail: if web_dist.is_file() {
            web_dist.display().to_string()
        } else {
            "Missing web/dist; run `make web-check`".to_string()
        },
    });

    let statechart_doc = PathBuf::from("docs").join("STATECHART.md");
    checks.push(DoctorCheckItem {
        name: "statechart_doc".to_string(),
        status: if statechart_doc.is_file() {
            "PASS"
        } else {
            "FAIL"
        }
        .to_string(),
        detail: if statechart_doc.is_file() {
            statechart_doc.display().to_string()
        } else {
            "Missing docs/STATECHART.md; run `make statechart`".to_string()
        },
    });

    let critic_m = if settings.critic_model.is_empty() {
        "unset"
    } else {
        &settings.critic_model
    };
    checks.push(DoctorCheckItem {
        name: "provider_config".to_string(),
        status: if settings.llm_provider != "mock" {
            "PASS"
        } else {
            "WARN"
        }
        .to_string(),
        detail: format!(
            "author={}({}), critic={}({critic_m})",
            settings.llm_provider, settings.openai_model, settings.critic_provider
        ),
    });

    if run_e2e {
        checks.extend(run_live_e2e_probe().await);
    }

    let has_fail = checks.iter().any(|c| c.status == "FAIL");
    DoctorReport {
        verdict: if has_fail { "NOT_VERIFIED" } else { "VERIFIED" }.to_string(),
        e2e_executed: run_e2e,
        checks,
    }
}
