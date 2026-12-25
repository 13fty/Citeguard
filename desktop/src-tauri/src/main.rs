//! Tauri v2 native desktop shell for Reliable Agent Task Manager (`ratm`).
//!
//! Embeds the loopback `ratm-api` HTTP/SSE server + optional background worker + `ratm-watch`
//! real-time single-folder watcher, exposes native macOS folder selection & Finder drag-and-drop,
//! and provisions a per-session random Bearer token automatically.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use rand::RngCore;
use ratm_api::{AppBuilderOptions, build_app};
use ratm_domain::config::Settings;
use ratm_watch::WatchManager;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

const DEFAULT_DESKTOP_PORT: u16 = 18420;

#[derive(Debug, Clone, Serialize)]
struct DesktopBootstrap {
    desktop_mode: bool,
    api_base_url: String,
    api_token: String,
    initial_folder: Option<String>,
}

struct DesktopRuntimeState {
    bootstrap: DesktopBootstrap,
    watch_manager: Arc<WatchManager>,
    server_shutdown: Mutex<Option<CancellationToken>>,
}

#[tauri::command]
fn get_bootstrap(state: State<'_, DesktopRuntimeState>) -> DesktopBootstrap {
    state.bootstrap.clone()
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("选择要实时监视的本地文件夹")
        .pick_folder(move |folder| {
            let resolved = folder
                .and_then(|fp| fp.into_path().ok())
                .map(|p| p.to_string_lossy().into_owned());
            let _ = tx.send(resolved);
        });
    rx.await.map_err(|e| format!("文件夹选择对话框已取消: {e}"))
}

#[tauri::command]
fn reveal_in_finder(path: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    if !target.exists() {
        return Err(format!("路径不存在: {path}"));
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if target.is_file() {
            cmd.arg("-R").arg(&target);
        } else {
            cmd.arg(&target);
        }
        cmd.spawn()
            .map_err(|e| format!("无法在 Finder 中打开: {e}"))?;
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = target;
        Ok(())
    }
}

fn generate_session_token() -> String {
    if let Ok(explicit) = std::env::var("RATM_DESKTOP_TOKEN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("ratm-dt-{}", hex::encode(bytes))
}

fn resolve_initial_folder_arg() -> Option<String> {
    let arg = std::env::args().nth(1)?;
    if arg.starts_with('-') {
        return None;
    }
    let p = PathBuf::from(&arg);
    let dir = if p.is_dir() {
        p
    } else if p.is_file() {
        p.parent()?.to_path_buf()
    } else {
        return None;
    };
    dir.canonicalize()
        .ok()
        .map(|c| c.to_string_lossy().into_owned())
}

async fn bind_loopback_listener() -> Result<(TcpListener, u16), std::io::Error> {
    let preferred_port = std::env::var("RATM_DESKTOP_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_DESKTOP_PORT);

    if let Ok(listener) = TcpListener::bind(("127.0.0.1", preferred_port)).await {
        let port = listener.local_addr()?.port();
        return Ok((listener, port));
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let mut settings = Settings::from_env();
            let token = generate_session_token();
            settings.api_token = token.clone();
            settings.require_api_auth = true;

            // Ensure packaged `.app` launches cleanly even when macOS sets cwd to `/`.
            if std::env::var("RATM_DATABASE_URL").is_err()
                && let Ok(data_dir) = app.path().app_data_dir()
            {
                let _ = std::fs::create_dir_all(&data_dir);
                let db_path = data_dir.join("ratm.db");
                settings.database_url = format!("sqlite:///{}", db_path.display());
                settings.reports_dir = data_dir.join("reports");
            }

            let initial_folder = resolve_initial_folder_arg();
            if let Some(ref folder) = initial_folder {
                let p = PathBuf::from(folder);
                if !settings.allowed_workspace_roots.contains(&p) {
                    settings.allowed_workspace_roots.insert(0, p);
                }
            }

            let watch_manager = Arc::new(WatchManager::new());
            let mut opts = AppBuilderOptions::new(settings);
            opts.enable_embedded_worker = true;
            opts.desktop_mode = true;
            opts.watch_manager = Some(watch_manager.clone());

            // Run both `build_app` (which spawns the embedded worker via `tokio::spawn`)
            // and TCP binding inside Tauri's Tokio 1.x runtime context.
            let (built, listener, port) = tauri::async_runtime::block_on(async move {
                let built = build_app(opts)
                    .map_err(|e| format!("Failed to build embedded RATM server: {e}"))?;
                let (listener, port) = bind_loopback_listener()
                    .await
                    .map_err(|e| format!("Failed to bind loopback server: {e}"))?;
                Ok::<_, String>((built, listener, port))
            })
            .map_err(Box::<dyn std::error::Error>::from)?;

            let shutdown_token = CancellationToken::new();
            let shutdown_for_server = shutdown_token.clone();

            let api_base_url = format!("http://127.0.0.1:{port}");
            info!(%api_base_url, "RATM Desktop embedded loopback API server listening");

            let router = built.router.clone();
            tauri::async_runtime::spawn(async move {
                let serve_res = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        shutdown_for_server.cancelled().await;
                    })
                    .await;
                if let Err(err) = serve_res {
                    warn!(error = %err, "Embedded RATM loopback server exited with error");
                }
                built.shutdown().await;
            });

            let bootstrap = DesktopBootstrap {
                desktop_mode: true,
                api_base_url,
                api_token: token,
                initial_folder,
            };

            app.manage(DesktopRuntimeState {
                bootstrap,
                watch_manager,
                server_shutdown: Mutex::new(Some(shutdown_token)),
            });

            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::DragDrop(drop_ev) => match drop_ev {
                tauri::DragDropEvent::Enter { .. } | tauri::DragDropEvent::Over { .. } => {
                    let _ = window.emit("ratm://folder-drag-hover", true);
                }
                tauri::DragDropEvent::Leave => {
                    let _ = window.emit("ratm://folder-drag-hover", false);
                }
                tauri::DragDropEvent::Drop { paths, .. } => {
                    let _ = window.emit("ratm://folder-drag-hover", false);
                    if let Some(first) = paths.first() {
                        let folder = if first.is_dir() {
                            first.clone()
                        } else if let Some(parent) = first.parent() {
                            parent.to_path_buf()
                        } else {
                            first.clone()
                        };
                        let _ = window
                            .emit("ratm://folder-drop", folder.to_string_lossy().into_owned());
                    }
                }
                _ => {}
            },
            WindowEvent::Destroyed => {
                if let Some(state) = window.try_state::<DesktopRuntimeState>() {
                    state.watch_manager.stop_watching();
                    if let Ok(mut guard) = state.server_shutdown.lock()
                        && let Some(token) = guard.take()
                    {
                        token.cancel();
                    }
                }
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap,
            pick_folder,
            reveal_in_finder
        ])
        .run(tauri::generate_context!())
        .expect("error while running RATM Desktop");
}
