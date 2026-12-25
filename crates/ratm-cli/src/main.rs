//! CLI entry point (`ratm`) built with `clap` covering all 15 subcommands.

mod doctor;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use comfy_table::{Cell, Table};
use owo_colors::OwoColorize;
use ratm_api::{AppBuilderOptions, build_app};
use ratm_domain::VERSION;
use ratm_domain::config::Settings;
use ratm_domain::enums::{TaskProfile, TaskStatus};
use ratm_domain::models::{ResearchReport, TaskBudget, TaskCreate};
use ratm_domain::statechart::render_statechart_markdown;
use ratm_eval::benchmark::TrackBBenchmarkRunner;
use ratm_eval::chaos::TrackAChaosRunner;
use ratm_eval::demo::run_fault_recovery_demo;
use ratm_llm::factory::{create_critic_llm_provider, create_llm_provider};
use ratm_reporting::bundle::{
    TraceableReportBundle, assemble_trace_bundle, verify_trace_bundle, verify_trace_bundle_json,
};
use ratm_reporting::markdown::export_report_bundle;
use ratm_runtime::engine::{AgentExecutionEngine, EngineConfig};
use ratm_runtime::service::TaskService;
use ratm_runtime::worker::WorkerRunner;
use ratm_storage::{SqlitePool, TaskRepository, migrations};
use ratm_tools::sandbox::WorkspaceSandbox;
use ratm_verification::critic::AdversarialReportCritic;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Parser)]
#[command(
    name = "ratm",
    version = VERSION,
    about = "Reliable Agent Task Manager — fenced single-agent asynchronous research engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum MigrateAction {
    /// Apply pending migrations up to `target` (default: head).
    Upgrade {
        #[arg(default_value = "head")]
        target: String,
    },
    /// Roll back migrations down to `target` (default: base).
    Downgrade {
        #[arg(default_value = "base")]
        target: String,
    },
    /// Show currently applied schema migrations.
    Status,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print the installed ratm version.
    Version,

    /// Apply embedded SQL migrations to initialize the SQLite WAL database schema.
    #[command(name = "init-db")]
    InitDb,

    /// Manage reversible SQLite database migrations (upgrade/downgrade/status).
    Migrate {
        #[command(subcommand)]
        action: MigrateAction,
    },

    /// Enqueue a new corpus research task into the durable SQLite queue.
    Submit {
        #[arg(short = 'g', long = "goal")]
        goal: String,
        #[arg(short = 'w', long = "workspace", default_value = ".")]
        workspace: String,
        #[arg(long, default_value = "standard")]
        profile: String,
        #[arg(long = "idempotency-key")]
        idempotency_key: Option<String>,
        #[arg(long = "model")]
        model_name: Option<String>,
        #[arg(long, default_value_t = false)]
        critic: bool,
        #[arg(long = "critic-model")]
        critic_model: Option<String>,
    },

    /// Submit and execute a single research task locally, streaming progress and exporting report.
    Run {
        #[arg(short = 'g', long = "goal")]
        goal: String,
        #[arg(short = 'w', long = "workspace", default_value = ".")]
        workspace: String,
        #[arg(long, default_value = "standard")]
        profile: String,
        #[arg(short = 'o', long = "output-dir")]
        output_dir: Option<PathBuf>,
        #[arg(long = "model")]
        model_name: Option<String>,
        #[arg(long, default_value_t = false)]
        critic: bool,
        #[arg(long = "critic-model")]
        critic_model: Option<String>,
    },

    /// List recent tasks in the durable SQLite queue.
    List {
        #[arg(short = 'n', long = "limit", default_value_t = 20)]
        limit: i64,
    },

    /// Inspect current lifecycle state, research plan, audit trail, and verified report.
    Status { task_id: String },

    /// Export `report.md`, `trace_bundle.json`, and `decisions.tsv` for a task.
    Export {
        task_id: String,
        #[arg(short = 'o', long = "output-dir")]
        output_dir: Option<PathBuf>,
    },

    /// Re-verify a `trace_bundle.json` (directory, file path, or Task ULID) against live disk files.
    #[command(name = "verify-report")]
    VerifyReport {
        target: String,
        #[arg(short = 'w', long = "workspace")]
        workspace: Option<PathBuf>,
    },

    /// Run post-hoc Layer-4 cross-model adversarial critic and/or zero-token `Attention` audit.
    Audit {
        target: String,
        #[arg(short = 'w', long = "workspace")]
        workspace: Option<PathBuf>,
        #[arg(long = "deterministic-only", default_value_t = false)]
        deterministic_only: bool,
        #[arg(long = "critic-model")]
        critic_model: Option<String>,
        #[arg(long = "save", default_value_t = false)]
        save: bool,
        #[arg(long = "json", default_value_t = false)]
        json_output: bool,
    },

    /// Print or write the code-derived Mermaid lifecycle statechart (`docs/STATECHART.md`).
    Statechart {
        #[arg(long = "write")]
        write: Option<PathBuf>,
    },

    /// Self-check environment, SQLite WAL migrations, and optional live loopback E2E proof.
    Doctor {
        #[arg(long = "e2e", default_value_t = false)]
        e2e: bool,
        #[arg(long = "json", default_value_t = false)]
        json_output: bool,
    },

    /// Zero-API-key end-to-end demo (planning + W5 crash recovery + citation repair + export).
    Demo {
        #[arg(short = 'o', long = "output-dir", default_value = "./reports")]
        output_dir: PathBuf,
    },

    /// Request immediate or cooperative cancellation of a task.
    Cancel {
        task_id: String,
        #[arg(short = 'r', long = "reason", default_value = "")]
        reason: String,
    },

    /// Start a fenced background worker polling the SQLite durable queue.
    Worker {
        #[arg(long = "worker-id", default_value = "worker-local-1")]
        worker_id: String,
        #[arg(long = "once", default_value_t = false)]
        once: bool,
    },

    /// Launch the loopback HTTP/SSE server and Web console.
    Serve {
        #[arg(long = "host", default_value = "127.0.0.1")]
        host: String,
        #[arg(long = "port", default_value_t = 8000)]
        port: u16,
        #[arg(long = "with-worker", default_value_t = false)]
        with_worker: bool,
        #[arg(long = "no-worker", default_value_t = false)]
        no_worker: bool,
        #[arg(long = "allow-root")]
        allow_root: Vec<PathBuf>,
    },

    /// Run Track A W1-W7 chaos gate or Track B golden corpus ablation benchmark.
    Eval {
        #[arg(long = "suite", default_value = "chaos")]
        suite: String,
        #[arg(long = "ablation", default_value_t = false)]
        ablation: bool,
        #[arg(long = "corpora-dir", default_value = "evals/corpora")]
        corpora_dir: PathBuf,
        #[arg(long = "mode", default_value = "mock")]
        mode: String,
        #[arg(long = "cassette-dir", default_value = "evals/cassettes")]
        cassette_dir: PathBuf,
        #[arg(long = "runs", default_value_t = 1)]
        runs: usize,
        #[arg(long = "critic-ablation", default_value_t = false)]
        critic_ablation: bool,
        #[arg(long = "json-out")]
        json_out: Option<PathBuf>,
    },
}

fn open_repo(settings: &Settings) -> anyhow::Result<TaskRepository> {
    let pool = SqlitePool::from_database_url(&settings.database_url)?;
    pool.ensure_ready()?;
    Ok(TaskRepository::new(pool, None, None))
}

fn parse_profile(raw: &str) -> anyhow::Result<TaskProfile> {
    raw.parse::<TaskProfile>()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

async fn load_bundle_from_target(
    target: &str,
    settings: &Settings,
    repo: &TaskRepository,
) -> anyhow::Result<(TraceableReportBundle, Option<String>, bool)> {
    let candidate = Path::new(target);
    let json_file = if candidate.is_dir() {
        Some(candidate.join("trace_bundle.json"))
    } else if candidate.is_file() {
        Some(candidate.to_path_buf())
    } else {
        None
    };

    if let Some(path) = json_file {
        let raw = std::fs::read_to_string(&path)?;
        let bundle: TraceableReportBundle = serde_json::from_str(&raw)?;
        return Ok((bundle, Some(raw), false));
    }

    let bundle = assemble_trace_bundle(target, settings, repo).await?;
    Ok((bundle, None, true))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,lopdf=error")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    match run_cli(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{} {err}", "Error:".red().bold());
            ExitCode::FAILURE
        }
    }
}

async fn run_cli(cli: Cli) -> anyhow::Result<ExitCode> {
    let mut settings = Settings::from_env();

    match cli.command {
        Commands::Version => {
            println!("ratm {VERSION}");
            Ok(ExitCode::SUCCESS)
        }
        Commands::InitDb => {
            let pool = SqlitePool::from_database_url(&settings.database_url)?;
            pool.ensure_ready()?;
            println!("Database ready: {}", settings.database_url);
            Ok(ExitCode::SUCCESS)
        }
        Commands::Migrate { action } => {
            let pool = SqlitePool::from_database_url(&settings.database_url)?;
            match action {
                MigrateAction::Upgrade { target } => {
                    let applied = pool.with_conn_sync(|c| migrations::upgrade(c, Some(&target)))?;
                    if applied.is_empty() {
                        println!("Database is already up to date ({target}).");
                    } else {
                        println!("Applied migrations: {}", applied.join(", "));
                    }
                }
                MigrateAction::Downgrade { target } => {
                    let rolled =
                        pool.with_conn_sync(|c| migrations::downgrade(c, Some(&target)))?;
                    if rolled.is_empty() {
                        println!("No migrations rolled back ({target}).");
                    } else {
                        println!("Rolled back migrations: {}", rolled.join(", "));
                    }
                }
                MigrateAction::Status => {
                    let versions = pool.with_conn_sync(migrations::applied_versions)?;
                    if versions.is_empty() {
                        println!("No migrations applied (base).");
                    } else {
                        for v in versions {
                            println!("  [applied] {v}");
                        }
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Submit {
            goal,
            workspace,
            profile,
            idempotency_key,
            model_name,
            critic,
            critic_model,
        } => {
            let repo = open_repo(&settings)?;
            let service = TaskService::new(settings.clone(), repo);
            let prof = parse_profile(&profile)?;
            let mut req = TaskCreate::new(goal, workspace);
            req.client_idempotency_key = idempotency_key;
            req.model_name = model_name.unwrap_or_else(|| settings.openai_model.clone());
            req.prompt_version = settings.prompt_version.clone();
            req.budget = TaskBudget::for_profile(prof);
            req.enable_critic = critic;
            req.critic_model_name = critic_model.or_else(|| {
                if settings.critic_model.is_empty() {
                    None
                } else {
                    Some(settings.critic_model.clone())
                }
            });
            let created = service.submit_task(req, "cli").await?;
            println!(
                "Enqueued task {} (status={}, model={}, profile={})",
                created.id.cyan(),
                created.status.as_str().green(),
                created.model_name,
                prof.as_str()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::Run {
            goal,
            workspace,
            profile,
            output_dir,
            model_name,
            critic,
            critic_model,
        } => {
            let repo = open_repo(&settings)?;
            let service = TaskService::new(settings.clone(), repo.clone());
            let prof = parse_profile(&profile)?;
            let mut req = TaskCreate::new(goal, workspace);
            req.model_name = model_name.unwrap_or_else(|| settings.openai_model.clone());
            req.prompt_version = settings.prompt_version.clone();
            req.budget = TaskBudget::for_profile(prof);
            req.enable_critic = critic;
            req.critic_model_name = critic_model.or_else(|| {
                if settings.critic_model.is_empty() {
                    None
                } else {
                    Some(settings.critic_model.clone())
                }
            });

            let created = service.submit_task(req, "cli").await?;
            println!("Running task {} ...", created.id.cyan());

            let provider = create_llm_provider(&settings);
            let critic_provider = create_critic_llm_provider(&settings);
            let engine = Arc::new(AgentExecutionEngine::new(
                settings.clone(),
                repo.clone(),
                provider,
                EngineConfig {
                    critic_llm_provider: critic_provider,
                    ..EngineConfig::default()
                },
            ));
            let runner =
                WorkerRunner::new("worker-cli-run", settings.clone(), repo.clone(), engine);

            let task_id = created.id.clone();
            let repo_tail = repo.clone();
            let stop_tail = CancellationToken::new();
            let stop_tail_clone = stop_tail.clone();
            let tail_handle = tokio::spawn(async move {
                let mut cursor = 0i64;
                while !stop_tail_clone.is_cancelled() {
                    if let Ok(events) = repo_tail.list_audit_events(&task_id, cursor, 100).await {
                        for ev in events {
                            cursor = ev.id;
                            println!(
                                "  [epoch={}] {} ({})",
                                ev.lease_epoch, ev.event_type, ev.actor
                            );
                        }
                    }
                    tokio::select! {
                        () = stop_tail_clone.cancelled() => break,
                        () = tokio::time::sleep(Duration::from_millis(200)) => {}
                    }
                }
            });

            let _ = runner.run_task(&created.id).await?;
            stop_tail.cancel();
            let _ = tail_handle.await;

            let bundle = assemble_trace_bundle(&created.id, &settings, &repo).await?;
            let out_dir = output_dir.unwrap_or_else(|| settings.reports_dir.clone());
            let (md_path, json_path) = export_report_bundle(&bundle, &out_dir)?;
            println!(
                "Task {} finished: status={} | report={} | bundle={}",
                bundle.task.id,
                bundle.task.status.as_str(),
                md_path.display(),
                json_path.display()
            );
            if bundle.task.status == TaskStatus::Completed {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
        Commands::List { limit } => {
            let repo = open_repo(&settings)?;
            let tasks = repo.list_tasks(limit).await?;
            let mut table = Table::new();
            table.set_header(vec!["ID", "Status", "Epoch", "Resumes", "Tokens", "Goal"]);
            for t in tasks {
                let goal_short: String = t.goal_prompt.chars().take(60).collect();
                table.add_row(vec![
                    Cell::new(&t.id),
                    Cell::new(t.status.as_str()),
                    Cell::new(t.lease_epoch),
                    Cell::new(t.resume_count),
                    Cell::new(t.prompt_tokens + t.completion_tokens),
                    Cell::new(goal_short),
                ]);
            }
            println!("{table}");
            Ok(ExitCode::SUCCESS)
        }
        Commands::Status { task_id } => {
            let repo = open_repo(&settings)?;
            let bundle = assemble_trace_bundle(&task_id, &settings, &repo).await?;
            let t = &bundle.task;
            println!("Task ID:     {}", t.id.cyan());
            println!("Status:      {}", t.status.as_str().bold());
            println!("Workspace:   {}", t.workspace_root);
            println!("Model:       {} ({})", t.model_name, t.prompt_version);
            println!(
                "Lease:       epoch={} owner={} resumes={} uncertain_llm={}",
                t.lease_epoch,
                t.lease_owner.as_deref().unwrap_or("-"),
                t.resume_count,
                t.uncertain_llm_calls
            );
            println!(
                "Tokens:      total={} (prompt={}, completion={})",
                t.prompt_tokens + t.completion_tokens,
                t.prompt_tokens,
                t.completion_tokens
            );
            println!("Steps:       {}", bundle.steps.len());
            println!("Decisions:   {}", bundle.decisions.len());
            if let Some(ref rep) = bundle.report {
                println!("Findings:    {}", rep.findings.len());
                println!("Summary:     {}", rep.summary);
            }
            if !bundle.attention_items.is_empty() {
                println!("Attention:");
                for item in &bundle.attention_items {
                    println!("  - {item}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Export {
            task_id,
            output_dir,
        } => {
            let repo = open_repo(&settings)?;
            let bundle = assemble_trace_bundle(&task_id, &settings, &repo).await?;
            let out_dir = output_dir.unwrap_or_else(|| settings.reports_dir.clone());
            let (md_path, json_path) = export_report_bundle(&bundle, &out_dir)?;
            println!("Exported markdown: {}", md_path.display());
            println!("Exported bundle:   {}", json_path.display());
            Ok(ExitCode::SUCCESS)
        }
        Commands::VerifyReport { target, workspace } => {
            let repo = open_repo(&settings)?;
            let (bundle, raw_opt, _from_db) =
                load_bundle_from_target(&target, &settings, &repo).await?;
            let verdict = if let Some(raw_json) = raw_opt {
                verify_trace_bundle_json(&raw_json, &settings, workspace.as_deref())?.1
            } else {
                verify_trace_bundle(&bundle, &settings, workspace.as_deref())
            };
            if verdict.passed() {
                println!(
                    "{} Task {} passed all 3 Citation Integrity layers (schema=true, provenance=true, anchor=true).",
                    "VERIFIED:".green().bold(),
                    bundle.task.id
                );
                Ok(ExitCode::SUCCESS)
            } else {
                println!(
                    "{} Task {} failed with {} violation(s):",
                    "FAILED:".red().bold(),
                    bundle.task.id,
                    verdict.violations.len()
                );
                for v in &verdict.violations {
                    println!(
                        "  - [{}::{}] {}",
                        v.layer.as_upper(),
                        v.code.as_str(),
                        v.message
                    );
                }
                Ok(ExitCode::FAILURE)
            }
        }
        Commands::Audit {
            target,
            workspace,
            deterministic_only,
            critic_model,
            save,
            json_output,
        } => {
            let repo = open_repo(&settings)?;
            let (bundle, _raw_opt, from_db) =
                load_bundle_from_target(&target, &settings, &repo).await?;
            let Some(report) = bundle.report.clone() else {
                anyhow::bail!(
                    "Task {} has no completed ResearchReport to audit",
                    bundle.task.id
                );
            };
            let target_root = workspace
                .as_deref()
                .unwrap_or_else(|| Path::new(&bundle.task.workspace_root));
            let sandbox = WorkspaceSandbox::new(target_root, &settings, false)?;
            let critic_llm = if deterministic_only {
                None
            } else {
                create_critic_llm_provider(&settings)
            };
            let eff_model = critic_model
                .or_else(|| bundle.task.critic_model_name.clone())
                .or_else(|| {
                    if settings.critic_model.is_empty() {
                        None
                    } else {
                        Some(settings.critic_model.clone())
                    }
                })
                .unwrap_or_else(|| "deterministic-auditor-v1".to_string());

            let mut snapshots_map = std::collections::HashMap::new();
            for snap in &bundle.pdf_snapshots {
                let mut int_pages = std::collections::BTreeMap::new();
                for (k, v) in &snap.pages {
                    if let Ok(p) = k.parse::<i64>() {
                        int_pages.insert(p, v.clone());
                    }
                }
                snapshots_map.insert(
                    (snap.source_path.clone(), snap.file_sha256.clone()),
                    int_pages,
                );
            }

            let critic = AdversarialReportCritic::new(
                settings.critic_max_steps,
                settings.tool_timeout_seconds,
                None,
            );
            let verdict = critic
                .interrogate(
                    &bundle.task,
                    &report,
                    &sandbox,
                    critic_llm.as_deref(),
                    &eff_model,
                    &bundle.decisions,
                    Some(&snapshots_map),
                    deterministic_only || critic_llm.is_none(),
                )
                .await?;

            if save && from_db {
                repo.save_critic_verdict(&bundle.task.id, &verdict, "cli:audit")
                    .await?;
            }

            if json_output {
                println!("{}", serde_json::to_string_pretty(&verdict)?);
            } else {
                println!(
                    "Audit Verdict: {} (critic={}, steps={}, tokens={} [prompt={}, completion={}], verified_issues={}, discarded={})",
                    verdict.verdict.as_str().bold(),
                    verdict.critic_model,
                    verdict.steps_used,
                    verdict.total_tokens(),
                    verdict.prompt_tokens,
                    verdict.completion_tokens,
                    verdict.issues.len(),
                    verdict.discarded_unverified_issues
                );
                println!("Summary: {}", verdict.summary);
                for item in &verdict.attention_items {
                    println!("  [Attention] {item}");
                }
                for issue in &verdict.issues {
                    println!(
                        "  [{}::{}] {}:L{}-L{} — {}",
                        issue.severity.as_upper(),
                        issue.category.as_str(),
                        issue.source_path,
                        issue.start_line,
                        issue.end_line,
                        issue.explanation
                    );
                }
            }
            if verdict.passed() {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
        Commands::Statechart { write } => {
            let markdown = render_statechart_markdown();
            if let Some(path) = write {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, &markdown)?;
                println!("Wrote drift-checked statechart to {}", path.display());
            } else {
                print!("{markdown}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor { e2e, json_output } => {
            let report = doctor::run_doctor(&settings, e2e).await;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let mut table = Table::new();
                table.set_header(vec!["Check", "Status", "Detail"]);
                for c in &report.checks {
                    table.add_row(vec![
                        Cell::new(&c.name),
                        Cell::new(&c.status),
                        Cell::new(&c.detail),
                    ]);
                }
                println!("{table}");
                println!("Verdict: {}", report.verdict.bold());
            }
            if report.verdict == "VERIFIED" {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
        Commands::Demo { output_dir } => {
            let res = run_fault_recovery_demo(&settings, &output_dir, None).await?;
            println!(
                "Demo task {} completed (epoch={}, resumes={}, validation_retries={}, offline_verify={})",
                res.task.id.cyan(),
                res.task.lease_epoch,
                res.task.resume_count,
                res.task.validation_retry_count,
                if res.offline_verdict.passed() {
                    "PASS"
                } else {
                    "FAIL"
                }
            );
            println!("  Markdown: {}", res.markdown_path.display());
            println!("  Bundle:   {}", res.bundle_json_path.display());
            if res.offline_verdict.passed() {
                Ok(ExitCode::SUCCESS)
            } else {
                Ok(ExitCode::FAILURE)
            }
        }
        Commands::Cancel { task_id, reason } => {
            let repo = open_repo(&settings)?;
            let summary = repo.request_cancel(&task_id, "cli", &reason).await?;
            println!(
                "Task {} cancel_requested={} (status={})",
                summary.id,
                summary.cancel_requested,
                summary.status.as_str()
            );
            Ok(ExitCode::SUCCESS)
        }
        Commands::Worker { worker_id, once } => {
            let repo = open_repo(&settings)?;
            let provider = create_llm_provider(&settings);
            let critic_provider = create_critic_llm_provider(&settings);
            let engine = Arc::new(AgentExecutionEngine::new(
                settings.clone(),
                repo.clone(),
                provider,
                EngineConfig {
                    critic_llm_provider: critic_provider,
                    ..EngineConfig::default()
                },
            ));
            let runner = WorkerRunner::new(worker_id, settings, repo, engine);
            if once {
                let worked = runner.run_once().await?;
                println!("Worker --once completed (worked={worked})");
            } else {
                let shutdown = CancellationToken::new();
                let shutdown_sig = shutdown.clone();
                tokio::spawn(async move {
                    let _ = tokio::signal::ctrl_c().await;
                    shutdown_sig.cancel();
                });
                println!("Worker '{}' polling SQLite queue...", runner.worker_id());
                runner.run_forever(0.5, shutdown).await;
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Serve {
            host,
            port,
            with_worker: _,
            no_worker,
            allow_root,
        } => {
            settings.api_host = host.clone();
            settings.api_port = port;
            if !allow_root.is_empty() {
                settings.allowed_workspace_roots = allow_root;
            }
            let enable_worker = !no_worker;
            let mut opts = AppBuilderOptions::new(settings);
            opts.enable_embedded_worker = enable_worker;
            let built = build_app(opts)?;
            let addr = format!("{host}:{port}");
            let listener = TcpListener::bind(&addr).await?;
            println!("Serving RATM on http://{addr} (embedded_worker={enable_worker})");
            let router = built.router.clone();
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await?;
            built.shutdown().await;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Eval {
            suite,
            ablation,
            corpora_dir,
            mode,
            cassette_dir,
            runs,
            critic_ablation,
            json_out,
        } => {
            if suite.eq_ignore_ascii_case("chaos") {
                let summary = TrackAChaosRunner.run_all().await?;
                println!("{}", summary.to_markdown());
                if let Some(path) = json_out {
                    std::fs::write(path, serde_json::to_string_pretty(&summary)?)?;
                }
                return Ok(if summary.all_passed() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }

            let runner =
                TrackBBenchmarkRunner::new(corpora_dir, mode, Some(cassette_dir), Some(settings));
            let rows = runner
                .run_ablation_suite(ablation, critic_ablation, runs.max(1))
                .await?;
            println!(
                "{}",
                TrackBBenchmarkRunner::format_markdown_scorecard(&rows)
            );
            if let Some(path) = json_out {
                std::fs::write(path, serde_json::to_string_pretty(&rows)?)?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

// Keep unused imports clean when compiling tests
#[allow(dead_code)]
fn _ensure_report_type_linked(_: Option<ResearchReport>) {}
