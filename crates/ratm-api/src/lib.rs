//! Loopback `axum` HTTP control & observability service with Bearer auth, SSE, and Web console.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ratm_domain::VERSION;
use ratm_domain::config::Settings;
use ratm_domain::enums::{TaskProfile, ToolExecutionStatus};
use ratm_domain::errors::DomainError;
use ratm_domain::llm::LlmProvider;
use ratm_domain::metrics::{MetricsRegistry, default_metrics};
use ratm_domain::models::{CriticVerdict, ResearchReport, TaskBudget, TaskCreate, TaskSummary};
use ratm_domain::statechart::{
    StateNodeSpec, StateTransitionSpec, render_mermaid_statechart, state_nodes, state_transitions,
};
use ratm_llm::factory::{create_critic_llm_provider, create_llm_provider};
use ratm_reporting::bundle::{TraceableReportBundle, assemble_trace_bundle};
use ratm_reporting::markdown::{render_decisions_tsv, render_markdown_report};
use ratm_runtime::engine::{AgentExecutionEngine, EngineConfig, RuntimeToolActivity};
use ratm_runtime::service::TaskService;
use ratm_runtime::worker::WorkerRunner;
use ratm_storage::{SqlitePool, TaskRepository};
use ratm_tools::corpus_tools::split_text_lines;
use ratm_tools::pdf::extract_pdf_virtual_lines;
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_verification::critic::AdversarialReportCritic;
use ratm_watch::{
    RevertRequest, WatchError, WatchEventDetail, WatchFileViewResponse, WatchManager,
    WatchStateResponse, WatchStreamMessage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio_stream::Stream;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};

include!(concat!(env!("OUT_DIR"), "/embedded_web.rs"));

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskDetailResponse {
    pub task: TaskSummary,
    pub final_report: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ServerConfigResponse {
    pub version: String,
    pub llm_provider: String,
    pub default_model: String,
    pub critic_provider: String,
    pub critic_model: String,
    pub prompt_version: String,
    pub embedded_worker_enabled: bool,
    #[serde(default)]
    pub desktop_mode: bool,
    pub allowed_workspace_roots: Vec<String>,
    pub profiles: BTreeMap<String, TaskBudget>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SourceLineItem {
    pub line_no: i64,
    pub text: String,
    pub highlighted: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SourceSnippetResponse {
    pub source_path: String,
    pub page: Option<i64>,
    pub total_lines: i64,
    pub highlight_start: i64,
    pub highlight_end: i64,
    pub window_start: i64,
    pub window_end: i64,
    pub current_sha256: String,
    pub recorded_sha256: Option<String>,
    pub sha256_status: String,
    pub lines: Vec<SourceLineItem>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StatechartResponse {
    pub nodes: Vec<StateNodeSpec>,
    pub transitions: Vec<StateTransitionSpec>,
    pub mermaid: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct AuditTriggerRequest {
    #[serde(default)]
    pub deterministic_only: bool,
    #[serde(default)]
    pub critic_model: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SubmitQuery {
    #[serde(default)]
    profile: Option<TaskProfile>,
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    #[serde(default = "default_list_limit")]
    limit: i64,
}
const fn default_list_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
struct SourceQuery {
    path: String,
    #[serde(default = "default_start_line")]
    start_line: i64,
    #[serde(default = "default_end_line")]
    end_line: i64,
    #[serde(default)]
    page: Option<i64>,
    #[serde(default = "default_padding")]
    context_padding: i64,
}
const fn default_start_line() -> i64 {
    1
}
const fn default_end_line() -> i64 {
    40
}
const fn default_padding() -> i64 {
    6
}

#[derive(Debug, Deserialize)]
struct ExportQuery {
    #[serde(default = "default_export_format")]
    format: String,
}
fn default_export_format() -> String {
    "markdown".to_string()
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after_id: i64,
    #[serde(default)]
    follow: bool,
}

#[derive(Debug, Deserialize)]
struct WatchStartRequest {
    root_path: String,
}

#[derive(Debug, Deserialize)]
struct WatchFileQuery {
    path: String,
}

#[derive(Clone)]
pub struct AppState {
    pub settings: Settings,
    pub repository: TaskRepository,
    pub service: TaskService,
    pub metrics: MetricsRegistry,
    pub embedded_worker_enabled: bool,
    pub desktop_mode: bool,
    pub watch_manager: Arc<WatchManager>,
    pub critic_llm: Option<Arc<dyn LlmProvider>>,
    pub web_dist_dir: PathBuf,
}

pub struct AppBuilderOptions {
    pub settings: Settings,
    pub repository: Option<TaskRepository>,
    pub metrics: Option<MetricsRegistry>,
    pub enable_embedded_worker: bool,
    pub desktop_mode: bool,
    pub watch_manager: Option<Arc<WatchManager>>,
    pub llm_provider: Option<Arc<dyn LlmProvider>>,
    pub critic_llm_provider: Option<Arc<dyn LlmProvider>>,
    pub web_dist_dir: Option<PathBuf>,
}

impl AppBuilderOptions {
    #[must_use]
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            repository: None,
            metrics: None,
            enable_embedded_worker: false,
            desktop_mode: false,
            watch_manager: None,
            llm_provider: None,
            critic_llm_provider: None,
            web_dist_dir: None,
        }
    }
}

/// Constructed HTTP router plus optional background worker shutdown handle.
pub struct BuiltApiApp {
    pub router: Router,
    pub state: AppState,
    pub worker_shutdown: Option<CancellationToken>,
    pub worker_handle: Option<tokio::task::JoinHandle<()>>,
}

impl BuiltApiApp {
    pub async fn shutdown(self) {
        self.state.watch_manager.stop_watching();
        if let Some(token) = self.worker_shutdown {
            token.cancel();
        }
        if let Some(handle) = self.worker_handle {
            let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
        }
    }
}

/// Build the RATM `axum` control/observability application and optional embedded worker.
pub fn build_app(opts: AppBuilderOptions) -> Result<BuiltApiApp, DomainError> {
    let metrics = opts.metrics.unwrap_or_else(default_metrics);
    let repository = match opts.repository {
        Some(r) => r,
        None => {
            let pool = SqlitePool::from_database_url(&opts.settings.database_url)?;
            pool.ensure_ready()?;
            TaskRepository::new(pool, None, Some(metrics.clone()))
        }
    };
    let service = TaskService::new(opts.settings.clone(), repository.clone());
    let critic_llm = opts
        .critic_llm_provider
        .or_else(|| create_critic_llm_provider(&opts.settings));

    let web_dist_dir = opts
        .web_dist_dir
        .unwrap_or_else(|| PathBuf::from("web").join("dist"));
    let watch_manager = opts
        .watch_manager
        .unwrap_or_else(|| Arc::new(WatchManager::new()));
    let desktop_mode = opts.desktop_mode;

    let (worker_shutdown, worker_handle) = if opts.enable_embedded_worker {
        let provider = opts
            .llm_provider
            .unwrap_or_else(|| create_llm_provider(&opts.settings));
        let wm_hook = watch_manager.clone();
        let tool_activity_hook = Arc::new(move |ev: RuntimeToolActivity| {
            wm_hook.ingest_ratm_tool_activity(
                &ev.workspace_root,
                &ev.tool_name,
                ev.phase,
                ev.source_path.as_deref(),
                ev.start_line,
                ev.end_line,
                ev.query.as_deref(),
                &ev.summary,
            );
        });
        let exec_engine = Arc::new(AgentExecutionEngine::new(
            opts.settings.clone(),
            repository.clone(),
            provider,
            EngineConfig {
                critic_llm_provider: critic_llm.clone(),
                tool_activity_hook: Some(tool_activity_hook),
                ..EngineConfig::default()
            },
        ));
        let runner = WorkerRunner::new(
            "worker-embedded-1",
            opts.settings.clone(),
            repository.clone(),
            exec_engine,
        );
        let shutdown = CancellationToken::new();
        let shutdown_clone = shutdown.clone();
        let handle = tokio::spawn(async move {
            runner.run_forever(0.25, shutdown_clone).await;
        });
        (Some(shutdown), Some(handle))
    } else {
        (None, None)
    };

    let state = AppState {
        settings: opts.settings,
        repository,
        service,
        metrics,
        embedded_worker_enabled: opts.enable_embedded_worker,
        desktop_mode,
        watch_manager,
        critic_llm,
        web_dist_dir,
    };

    let mut router = Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(get_metrics))
        .route("/api/v1/config", get(get_server_config))
        .route("/api/v1/statechart", get(get_statechart))
        .route("/api/v1/watch/state", get(get_watch_state))
        .route("/api/v1/watch/start", post(start_watch))
        .route("/api/v1/watch/stop", post(stop_watch))
        .route("/api/v1/watch/file", get(get_watch_file))
        .route(
            "/api/v1/watch/events/{event_id}",
            get(get_watch_event_detail),
        )
        .route("/api/v1/watch/stream", get(stream_watch_events))
        .route("/api/v1/watch/activity", post(ingest_watch_activity))
        .route("/api/v1/watch/revert", post(revert_watch_file))
        .route("/api/v1/tasks", post(submit_task).get(list_tasks))
        .route("/api/v1/tasks/{task_id}", get(get_task))
        .route("/api/v1/tasks/{task_id}/trace", get(get_task_trace))
        .route("/api/v1/tasks/{task_id}/audit", post(audit_task_report))
        .route(
            "/api/v1/tasks/{task_id}/source",
            get(inspect_task_source_span),
        )
        .route("/api/v1/tasks/{task_id}/export", get(export_task_report))
        .route("/api/v1/tasks/{task_id}/cancel", post(cancel_task))
        .route("/api/v1/tasks/{task_id}/events", get(stream_task_events))
        .fallback(serve_web_asset)
        .with_state(state.clone());

    if desktop_mode {
        router = router.layer(build_desktop_cors_layer());
    }

    Ok(BuiltApiApp {
        router,
        state,
        worker_shutdown,
        worker_handle,
    })
}

fn build_desktop_cors_layer() -> CorsLayer {
    let allowed_origins = [
        HeaderValue::from_static("tauri://localhost"),
        HeaderValue::from_static("http://tauri.localhost"),
        HeaderValue::from_static("https://tauri.localhost"),
        HeaderValue::from_static("http://127.0.0.1:5173"),
        HeaderValue::from_static("http://localhost:5173"),
    ];
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            HeaderName::from_static("last-event-id"),
            HeaderName::from_static("idempotency-key"),
        ])
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    detail: String,
}

impl ApiError {
    fn new(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Invalid or missing Bearer token")
    }

    fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, msg)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

fn check_auth(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if !state.settings.require_api_auth {
        return Ok(());
    }
    let expected = format!("Bearer {}", state.settings.api_token);
    let Some(actual) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return Err(ApiError::unauthorized());
    };
    let eq: bool = actual.as_bytes().ct_eq(expected.as_bytes()).into();
    if !eq {
        return Err(ApiError::unauthorized());
    }
    Ok(())
}

async fn healthz() -> Json<Value> {
    Json(json!({ "status": "ok", "version": VERSION }))
}

async fn get_metrics(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<BTreeMap<String, u64>>, ApiError> {
    check_auth(&state, &headers)?;
    Ok(Json(state.metrics.snapshot()))
}

async fn get_server_config(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ServerConfigResponse>, ApiError> {
    check_auth(&state, &headers)?;
    let mut profiles = BTreeMap::new();
    profiles.insert(
        TaskProfile::Standard.as_str().to_string(),
        TaskBudget::for_profile(TaskProfile::Standard),
    );
    profiles.insert(
        TaskProfile::Deep.as_str().to_string(),
        TaskBudget::for_profile(TaskProfile::Deep),
    );
    let allowed_roots = state
        .settings
        .allowed_workspace_roots
        .iter()
        .map(|p| {
            p.canonicalize()
                .unwrap_or_else(|_| p.clone())
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    Ok(Json(ServerConfigResponse {
        version: VERSION.to_string(),
        llm_provider: state.settings.llm_provider.clone(),
        default_model: state.settings.openai_model.clone(),
        critic_provider: state.settings.critic_provider.clone(),
        critic_model: state.settings.critic_model.clone(),
        prompt_version: state.settings.prompt_version.clone(),
        embedded_worker_enabled: state.embedded_worker_enabled,
        desktop_mode: state.desktop_mode,
        allowed_workspace_roots: allowed_roots,
        profiles,
    }))
}

async fn get_statechart(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<StatechartResponse>, ApiError> {
    check_auth(&state, &headers)?;
    Ok(Json(StatechartResponse {
        nodes: state_nodes(),
        transitions: state_transitions(),
        mermaid: render_mermaid_statechart(),
    }))
}

async fn submit_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SubmitQuery>,
    Json(mut payload): Json<TaskCreate>,
) -> Result<(StatusCode, Json<TaskSummary>), ApiError> {
    check_auth(&state, &headers)?;
    if payload.client_idempotency_key.is_none()
        && let Some(idem) = headers.get("Idempotency-Key").and_then(|v| v.to_str().ok())
    {
        payload.client_idempotency_key = Some(idem.to_string());
    }
    if let Some(profile) = query.profile {
        payload.budget = TaskBudget::for_profile(profile);
    }
    if let Err(msg) = payload.validate() {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, msg));
    }

    let submit_result = if state.desktop_mode
        && state
            .watch_manager
            .matches_active_root(Path::new(&payload.workspace_root))
    {
        state
            .service
            .submit_task_with_trust(payload, "desktop", true)
            .await
    } else {
        state.service.submit_task(payload, "api").await
    };

    match submit_result {
        Ok(summary) => Ok((StatusCode::CREATED, Json(summary))),
        Err(DomainError::SandboxViolation(msg)) => Err(ApiError::new(StatusCode::FORBIDDEN, msg)),
        Err(DomainError::IdempotencyConflict(msg)) => Err(ApiError::new(StatusCode::CONFLICT, msg)),
        Err(err) => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.to_string(),
        )),
    }
}

fn map_watch_error(err: WatchError) -> Response {
    match err {
        WatchError::NoActiveSession => {
            ApiError::new(StatusCode::CONFLICT, "No active watched folder session").into_response()
        }
        WatchError::SandboxViolation(msg) => {
            ApiError::new(StatusCode::FORBIDDEN, msg).into_response()
        }
        WatchError::NotFound(msg) => ApiError::not_found(msg).into_response(),
        WatchError::InvalidInput(msg) => {
            ApiError::new(StatusCode::BAD_REQUEST, msg).into_response()
        }
        WatchError::RevertConflict(conflict) => {
            (StatusCode::CONFLICT, Json(conflict)).into_response()
        }
        WatchError::Io(msg) => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg).into_response()
        }
    }
}

async fn get_watch_state(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<WatchStateResponse>, ApiError> {
    check_auth(&state, &headers)?;
    Ok(Json(state.watch_manager.state_snapshot()))
}

async fn start_watch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<WatchStartRequest>,
) -> Response {
    if let Err(err) = check_auth(&state, &headers) {
        return err.into_response();
    }
    let raw = payload.root_path.trim();
    if raw.is_empty() {
        return ApiError::new(StatusCode::BAD_REQUEST, "root_path cannot be empty").into_response();
    }
    let candidate = PathBuf::from(raw);
    if !state.desktop_mode && !state.settings.is_workspace_allowed(&candidate) {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "Workspace root '{}' is outside RATM_ALLOWED_WORKSPACE_ROOTS",
                candidate.display()
            ),
        )
        .into_response();
    }

    match state.watch_manager.start_watching(candidate).await {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => map_watch_error(err),
    }
}

async fn stop_watch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<WatchStateResponse>, ApiError> {
    check_auth(&state, &headers)?;
    Ok(Json(state.watch_manager.stop_watching()))
}

async fn get_watch_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WatchFileQuery>,
) -> Response {
    if let Err(err) = check_auth(&state, &headers) {
        return err.into_response();
    }
    match state.watch_manager.read_file_view(&query.path) {
        Ok(view) => Json::<WatchFileViewResponse>(view).into_response(),
        Err(err) => map_watch_error(err),
    }
}

async fn get_watch_event_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(event_id): AxumPath<u64>,
) -> Result<Json<WatchEventDetail>, ApiError> {
    check_auth(&state, &headers)?;
    let Some(detail) = state.watch_manager.get_event_detail(event_id) else {
        return Err(ApiError::not_found(format!(
            "Watch event #{event_id} not found"
        )));
    };
    Ok(Json(detail))
}

async fn ingest_watch_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(err) = check_auth(&state, &headers) {
        return err.into_response();
    }
    match state.watch_manager.ingest_hook_json(&payload) {
        Ok(Some(detail)) => (
            StatusCode::ACCEPTED,
            Json(json!({ "accepted": true, "event": detail })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::ACCEPTED,
            Json(json!({ "accepted": false, "reason": "target_outside_watched_folder" })),
        )
            .into_response(),
        Err(err) => map_watch_error(err),
    }
}

async fn revert_watch_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<RevertRequest>,
) -> Response {
    if let Err(err) = check_auth(&state, &headers) {
        return err.into_response();
    }
    match state.watch_manager.revert_file(payload) {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => map_watch_error(err),
    }
}

async fn stream_watch_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    check_auth(&state, &headers)?;
    let mut rx = state.watch_manager.subscribe();
    let (tx, stream_rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(128);

    tokio::spawn(async move {
        let ready = Event::default()
            .event("ready")
            .data(json!({ "type": "ready" }).to_string());
        if tx.send(Ok(ready)).await.is_err() {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    let event_name = match &msg {
                        WatchStreamMessage::WatchEvent { .. } => "watch_event",
                        WatchStreamMessage::AgentsUpdate { .. } => "agents_update",
                        WatchStreamMessage::SessionReset { .. } => "session_reset",
                    };
                    let mut sse_event = Event::default()
                        .event(event_name)
                        .data(serde_json::to_string(&msg).unwrap_or_default());
                    if let WatchStreamMessage::WatchEvent { event, .. } = &msg {
                        sse_event = sse_event.id(event.summary.id.to_string());
                    }
                    if tx.send(Ok(sse_event)).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    let lag = Event::default()
                        .event("lagged")
                        .data(json!({ "type": "lagged", "skipped": skipped }).to_string());
                    if tx.send(Ok(lag)).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(stream_rx);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn list_tasks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<TaskSummary>>, ApiError> {
    check_auth(&state, &headers)?;
    let limit = query.limit.clamp(1, 200);
    let tasks = state
        .service
        .list_tasks(limit)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(tasks))
}

async fn get_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
) -> Result<Json<TaskDetailResponse>, ApiError> {
    check_auth(&state, &headers)?;
    let Some(summary) = state
        .service
        .get_task(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(ApiError::not_found("Task not found"));
    };
    let final_report = state
        .service
        .get_final_report(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(TaskDetailResponse {
        task: summary,
        final_report,
    }))
}

async fn get_task_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
) -> Result<Json<TraceableReportBundle>, ApiError> {
    check_auth(&state, &headers)?;
    match assemble_trace_bundle(&task_id, &state.settings, &state.repository).await {
        Ok(bundle) => Ok(Json(bundle)),
        Err(DomainError::TaskNotFound(_)) => Err(ApiError::not_found("Task not found")),
        Err(err) => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.to_string(),
        )),
    }
}

async fn audit_task_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
    body: Option<Json<AuditTriggerRequest>>,
) -> Result<Json<CriticVerdict>, ApiError> {
    check_auth(&state, &headers)?;
    let req = body.map(|Json(b)| b).unwrap_or_default();

    let Some(summary) = state
        .service
        .get_task(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(ApiError::not_found("Task not found"));
    };
    let Some(raw_report) = state
        .service
        .get_final_report(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Task has no completed ResearchReport to audit",
        ));
    };

    let sandbox = WorkspaceSandbox::new(
        Path::new(&summary.workspace_root),
        &state.settings,
        !summary.workspace_trusted,
    )
    .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;

    let report: ResearchReport = serde_json::from_value(raw_report)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let decisions = state
        .repository
        .list_decisions(&task_id, 500)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let pdf_snapshots = state
        .repository
        .load_pdf_snapshots(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let critic_model = req
        .critic_model
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            summary
                .critic_model_name
                .as_deref()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            let m = state.settings.critic_model.as_str();
            if m.is_empty() { None } else { Some(m) }
        })
        .unwrap_or("deterministic-auditor-v1");

    let critic = AdversarialReportCritic::new(
        state.settings.critic_max_steps,
        state.settings.tool_timeout_seconds,
        None,
    );
    let verdict = critic
        .interrogate(
            &summary,
            &report,
            &sandbox,
            state.critic_llm.as_deref(),
            critic_model,
            &decisions,
            Some(&pdf_snapshots),
            req.deterministic_only || state.critic_llm.is_none(),
        )
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    state
        .repository
        .save_critic_verdict(&task_id, &verdict, "api:audit")
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(verdict))
}

async fn inspect_task_source_span(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
    Query(query): Query<SourceQuery>,
) -> Result<Json<SourceSnippetResponse>, ApiError> {
    check_auth(&state, &headers)?;
    if query.path.is_empty() || query.start_line < 1 || query.end_line < 1 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Invalid path or line range",
        ));
    }
    let padding = query.context_padding.clamp(0, 30);

    let Some(summary) = state
        .service
        .get_task(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    else {
        return Err(ApiError::not_found("Task not found"));
    };

    let sandbox = WorkspaceSandbox::new(
        Path::new(&summary.workspace_root),
        &state.settings,
        !summary.workspace_trusted,
    )
    .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;
    let resolved = sandbox
        .resolve_relative_path(&query.path)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;

    if !resolved.is_file() {
        return Err(ApiError::not_found(format!(
            "Source file '{}' not found in workspace",
            query.path
        )));
    }
    let rel_posix = sandbox
        .to_relative_posix(&resolved)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;
    let raw_bytes = std::fs::read(&resolved)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let current_sha = hex::encode(Sha256::digest(&raw_bytes));

    let is_pdf = query.page.is_some()
        || resolved
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    let (mut all_lines, resolved_page) = if is_pdf {
        let effective_page = query.page.unwrap_or(1);
        let snapshots = state
            .repository
            .load_pdf_snapshots(&task_id)
            .await
            .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let pages = match snapshots.get(&(rel_posix.clone(), current_sha.clone())) {
            Some(p) => p.clone(),
            None => {
                extract_pdf_virtual_lines(&resolved)
                    .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?
                    .1
            }
        };
        let Some(page_lines) = pages.get(&effective_page) else {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("PDF page {effective_page} out of bounds"),
            ));
        };
        (page_lines.clone(), Some(effective_page))
    } else {
        let decoded = String::from_utf8_lossy(&raw_bytes);
        (split_text_lines(&decoded), None)
    };

    if all_lines.is_empty() {
        all_lines.push(String::new());
    }
    let total_lines = all_lines.len() as i64;

    let steps = state
        .repository
        .load_steps(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let recorded_shas: Vec<String> = steps
        .into_iter()
        .flat_map(|st| st.tools)
        .filter_map(|tr| {
            if tr.status == ToolExecutionStatus::Succeeded {
                tr.evidence_meta
                    .filter(|ev| ev.source_path == rel_posix)
                    .map(|ev| ev.file_sha256)
            } else {
                None
            }
        })
        .collect();
    let recorded_sha = recorded_shas.last().cloned();
    let sha_status = if recorded_shas.is_empty() {
        "unread"
    } else if recorded_shas.contains(&current_sha) {
        "verified_unchanged"
    } else {
        "mutated_since_read"
    };

    let hl_start = query.start_line.min(total_lines);
    let hl_end = query.end_line.max(hl_start).min(total_lines);
    let win_start = (hl_start - padding).max(1);
    let win_end = (hl_end + padding).min(total_lines);

    let lines: Vec<SourceLineItem> = (win_start..=win_end)
        .map(|ln| SourceLineItem {
            line_no: ln,
            text: all_lines[(ln - 1) as usize].clone(),
            highlighted: ln >= hl_start && ln <= hl_end,
        })
        .collect();

    Ok(Json(SourceSnippetResponse {
        source_path: rel_posix,
        page: resolved_page,
        total_lines,
        highlight_start: hl_start,
        highlight_end: hl_end,
        window_start: win_start,
        window_end: win_end,
        current_sha256: current_sha,
        recorded_sha256: recorded_sha,
        sha256_status: sha_status.to_string(),
        lines,
    }))
}

async fn export_task_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    check_auth(&state, &headers)?;
    let bundle = match assemble_trace_bundle(&task_id, &state.settings, &state.repository).await {
        Ok(b) => b,
        Err(DomainError::TaskNotFound(_)) => return Err(ApiError::not_found("Task not found")),
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ));
        }
    };

    let (body, content_type, filename) = match query.format.as_str() {
        "json" => (
            serde_json::to_string_pretty(&bundle).unwrap_or_default(),
            "application/json",
            format!("ratm-{task_id}-trace_bundle.json"),
        ),
        "decisions_tsv" => (
            render_decisions_tsv(&bundle.decisions),
            "text/tab-separated-values; charset=utf-8",
            format!("ratm-{task_id}-decisions.tsv"),
        ),
        _ => (
            render_markdown_report(&bundle),
            "text/markdown; charset=utf-8",
            format!("ratm-{task_id}-report.md"),
        ),
    };

    let mut resp = Response::new(body.into());
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).expect("valid content-type"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .expect("valid disposition"),
    );
    Ok(resp)
}

async fn cancel_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
) -> Result<Json<TaskSummary>, ApiError> {
    check_auth(&state, &headers)?;
    match state.service.cancel_task(&task_id, "api", "").await {
        Ok(summary) => Ok(Json(summary)),
        Err(DomainError::TaskNotFound(_)) => Err(ApiError::not_found("Task not found")),
        Err(err) => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            err.to_string(),
        )),
    }
}

async fn stream_task_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    check_auth(&state, &headers)?;
    let exists = state
        .service
        .get_task(&task_id)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if exists.is_none() {
        return Err(ApiError::not_found("Task not found"));
    }

    let mut cursor = query.after_id.max(0);
    if let Some(last_id) = headers
        .get("Last-Event-ID")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        cursor = cursor.max(last_id);
    }

    let follow = query.follow;
    let service = state.service.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);

    tokio::spawn(async move {
        loop {
            let events = match service.list_events(&task_id, cursor, 200).await {
                Ok(evs) => evs,
                Err(_) => break,
            };
            for ev in events {
                cursor = ev.id;
                let data = json!({
                    "id": ev.id,
                    "task_id": ev.task_id,
                    "lease_epoch": ev.lease_epoch,
                    "event_type": ev.event_type,
                    "actor": ev.actor,
                    "payload": ev.payload,
                    "created_at": ev.created_at.to_rfc3339(),
                });
                let sse_event = Event::default()
                    .id(ev.id.to_string())
                    .event(ev.event_type)
                    .data(serde_json::to_string(&data).unwrap_or_default());
                if tx.send(Ok(sse_event)).await.is_err() {
                    return;
                }
            }

            if !follow {
                break;
            }
            let latest = service.get_task(&task_id).await.ok().flatten();
            if latest.is_none_or(|t| t.status.is_terminal()) {
                if let Ok(trailing) = service.list_events(&task_id, cursor, 200).await {
                    for ev in trailing {
                        let data = json!({
                            "id": ev.id,
                            "task_id": ev.task_id,
                            "lease_epoch": ev.lease_epoch,
                            "event_type": ev.event_type,
                            "actor": ev.actor,
                            "payload": ev.payload,
                            "created_at": ev.created_at.to_rfc3339(),
                        });
                        let sse_event = Event::default()
                            .id(ev.id.to_string())
                            .event(ev.event_type)
                            .data(serde_json::to_string(&data).unwrap_or_default());
                        let _ = tx.send(Ok(sse_event)).await;
                    }
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn serve_web_asset(State(state): State<AppState>, uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');
    if raw_path.starts_with("api/") {
        return ApiError::not_found("API route not found").into_response();
    }
    let rel_path = if raw_path.is_empty() {
        "index.html"
    } else {
        raw_path
    };

    // 1. Prefer live on-disk `web/dist` if built locally
    if state.web_dist_dir.join("index.html").is_file() {
        if let Some(resp) = try_read_disk_asset(&state.web_dist_dir, rel_path) {
            return resp;
        }
        if let Some(resp) = try_read_disk_asset(&state.web_dist_dir, "index.html") {
            return resp;
        }
    }

    // 2. Fallback to compile-time embedded Web console assets
    if let Some((_, bytes)) = EMBEDDED_WEB_ASSETS.iter().find(|(p, _)| *p == rel_path) {
        return asset_response(rel_path, bytes.to_vec());
    }
    if let Some((_, bytes)) = EMBEDDED_WEB_ASSETS.iter().find(|(p, _)| *p == "index.html") {
        return asset_response("index.html", bytes.to_vec());
    }

    (
        StatusCode::NOT_FOUND,
        "Web console bundle not found. Build with `make web-check`.",
    )
        .into_response()
}

fn try_read_disk_asset(dist_root: &Path, rel_path: &str) -> Option<Response> {
    let canon_root = dist_root.canonicalize().ok()?;
    let candidate = canon_root.join(rel_path);
    let canon_file = candidate.canonicalize().ok()?;
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return None;
    }
    let bytes = std::fs::read(&canon_file).ok()?;
    Some(asset_response(rel_path, bytes))
}

fn asset_response(path: &str, bytes: Vec<u8>) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let mut resp = Response::new(bytes.into());
    if let Ok(val) = HeaderValue::from_str(mime.as_ref()) {
        resp.headers_mut().insert(header::CONTENT_TYPE, val);
    }
    resp
}
