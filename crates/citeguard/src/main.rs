mod hook;
mod install;
mod ledger;
mod mcp;
mod selftest;

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use citeguard_core::{
    CitationVerifier, DEFAULT_MIN_NORMALIZED_QUOTE_CHARS, ProvenanceMode, VerifyPolicy,
    WorkspaceSandbox, find_latest_session_evidence, load_session_evidence, session_evidence_path,
};
use clap::{Parser, Subcommand, ValueEnum};

use crate::hook::payload::read_transcript_snapshot;
use crate::hook::post_read::handle_post_read_fail_open;
use crate::hook::stop::{StopHookOptions, handle_stop_fail_open};
use crate::install::{InstallMode, InstallOptions, apply_install};
use crate::ledger::{LedgerEntry, append_ledger_entry, collect_violation_codes, compute_audit};
use crate::mcp::serve_stdio_blocking;
use crate::selftest::run_selftest;

#[derive(Debug, Parser)]
#[command(
    name = "citeguard",
    version,
    about = "Deterministic 3-layer citation integrity verifier and Claude Code hooks (zero LLM)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Verify inline `[[path#Lstart(-Lend)? | "quote"]]` citations in Markdown or a transcript.
    Check {
        /// Markdown file to verify (defaults to stdin if omitted and --transcript is not set).
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Claude Code JSONL transcript file (verifies the last assistant message).
        #[arg(long)]
        transcript: Option<PathBuf>,
        /// Project root directory (defaults to $CLAUDE_PROJECT_DIR or current directory).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Session ID to load `.citeguard/evidence/<session>.jsonl`.
        #[arg(long)]
        session: Option<String>,
        /// Automatically use the most recently modified session evidence file.
        #[arg(long)]
        latest_session: bool,
        /// Explicit path to an evidence JSONL file.
        #[arg(long)]
        evidence: Option<PathBuf>,
        /// Upgrade Layer-2 provenance misses from Warning to blocking Error (when evidence exists).
        #[arg(long)]
        enforce_provenance: bool,
        /// Disable plain `path:line` / `path#Lline` existence and bounds warnings.
        #[arg(long)]
        no_plain_refs: bool,
        /// Minimum normalized quote length in characters.
        #[arg(long, default_value_t = DEFAULT_MIN_NORMALIZED_QUOTE_CHARS)]
        min_quote_chars: usize,
        /// Append verification outcome to `.citeguard/decisions.tsv`.
        #[arg(long)]
        record_ledger: bool,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },

    /// Claude Code lifecycle hook entrypoints (read JSON from stdin, strictly fail-open).
    Hook {
        #[command(subcommand)]
        hook_cmd: HookCommands,
    },

    /// Run stdio MCP server exposing `verify_citations(markdown)` (powered by official `rmcp`).
    Mcp {
        /// Project root directory (defaults to $CLAUDE_PROJECT_DIR or current directory).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Enforce Layer-2 provenance misses as blocking errors when session evidence exists.
        #[arg(long)]
        enforce_provenance: bool,
    },

    /// Audit `.citeguard/decisions.tsv` and session evidence for zero-token Attention anomalies.
    Audit {
        /// Project root directory (defaults to $CLAUDE_PROJECT_DIR or current directory).
        #[arg(long)]
        root: Option<PathBuf>,
        /// Optional session ID filter.
        #[arg(long)]
        session: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },

    /// Install or uninstall citeguard hooks (`.claude/settings.json`), MCP config (`.mcp.json`), and `CLAUDE.md` guide.
    Install {
        /// Target repository root directory.
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Hook mode: `observe` (Phase 1 record-only) or `enforce` (Stop hook blocks + MCP).
        #[arg(long, value_enum, default_value_t = CliInstallMode::Enforce)]
        mode: CliInstallMode,
        /// Executable name or path written into `.claude/settings.json` and `.mcp.json`.
        #[arg(long, default_value = "citeguard")]
        bin_path: String,
        /// Explicitly write `.mcp.json` even in `observe` mode.
        #[arg(long, conflicts_with = "no_mcp")]
        with_mcp: bool,
        /// Skip writing `.mcp.json` even in `enforce` mode.
        #[arg(long, conflicts_with = "with_mcp")]
        no_mcp: bool,
        /// Skip updating `CLAUDE.md`.
        #[arg(long)]
        no_claude_md: bool,
        /// Remove citeguard hooks, `.mcp.json` entry, and `CLAUDE.md` managed block.
        #[arg(long)]
        uninstall: bool,
    },

    /// Run deterministic end-to-end self-test over hook, verifier, ledger, and install flows.
    Selftest {
        /// Emit structured JSON output (`verdict == "VERIFIED"`).
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HookCommands {
    /// PostToolUse hook recording Read/Grep evidence and Edit/Write mutations.
    PostRead {
        /// Optional override for workspace root.
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Stop hook verifying citations in the final assistant response.
    Stop {
        /// Optional override for workspace root.
        #[arg(long)]
        root: Option<PathBuf>,
        /// Record to ledger without blocking Claude Code (Phase 1 baseline mode).
        #[arg(long, conflicts_with = "enforce")]
        observe_only: bool,
        /// Block Claude Code when citations fail verification (Phase 2 mode).
        #[arg(long, conflicts_with = "observe_only")]
        enforce: bool,
        /// Enforce Layer-2 provenance misses as blocking errors when evidence exists.
        #[arg(long)]
        enforce_provenance: bool,
        /// Maximum consecutive block retries per user turn before releasing.
        #[arg(long, default_value_t = 3)]
        max_retries: u32,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliInstallMode {
    Observe,
    Enforce,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("citeguard error: {err:#}");
            ExitCode::from(2)
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Commands::Check {
            file,
            transcript,
            root,
            session,
            latest_session,
            evidence,
            enforce_provenance,
            no_plain_refs,
            min_quote_chars,
            record_ledger,
            json,
        } => {
            let project_root = resolve_cli_root(root)?;
            let sandbox = WorkspaceSandbox::new(&project_root)?;

            let markdown = if let Some(tp) = transcript {
                let snap = read_transcript_snapshot(&tp)
                    .map_err(|e| anyhow::anyhow!("failed to read transcript: {e}"))?;
                snap.last_assistant_text.unwrap_or_default()
            } else if let Some(path) = file {
                fs::read_to_string(&path)
                    .with_context(|| format!("failed to read '{}'", path.display()))?
            } else {
                read_all_stdin()?
            };

            let (session_label, evidence_records) = if let Some(ev_path) = evidence {
                let loaded = load_session_evidence(&ev_path)?;
                (
                    session.unwrap_or_else(|| "explicit".to_string()),
                    loaded.records,
                )
            } else if let Some(sess_id) = session {
                let ev_path = session_evidence_path(sandbox.root(), &sess_id);
                let loaded = load_session_evidence(&ev_path)?;
                (sess_id, loaded.records)
            } else if latest_session {
                if let Some((sess_id, ev_path)) = find_latest_session_evidence(sandbox.root()) {
                    let loaded = load_session_evidence(&ev_path)?;
                    (sess_id, loaded.records)
                } else {
                    ("none".to_string(), Vec::new())
                }
            } else {
                ("none".to_string(), Vec::new())
            };

            let policy = VerifyPolicy {
                provenance_mode: ProvenanceMode::from_enforce_flag(enforce_provenance),
                warn_on_broken_plain_refs: !no_plain_refs,
                min_normalized_quote_chars: min_quote_chars,
            };

            let verdict =
                CitationVerifier.verify_markdown(&markdown, &evidence_records, &sandbox, policy);

            if record_ledger {
                let outcome = if !verdict.passed() {
                    "fail"
                } else if verdict.warning_count() > 0 {
                    "warn"
                } else {
                    "pass"
                };
                let entry = LedgerEntry {
                    ts: Utc::now().to_rfc3339(),
                    session: session_label,
                    source: "check".to_string(),
                    total: verdict.total_citations + verdict.malformed_citations,
                    passed: verdict.passed_citations,
                    codes: collect_violation_codes(&verdict),
                    outcome: outcome.to_string(),
                    retry: 0,
                };
                append_ledger_entry(sandbox.root(), &entry)
                    .map_err(|e| anyhow::anyhow!("append ledger: {e}"))?;
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&verdict)?);
            } else {
                print_human_verdict(&verdict);
            }

            Ok(if verdict.passed() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }

        Commands::Hook { hook_cmd } => match hook_cmd {
            HookCommands::PostRead { root } => {
                let raw = read_all_stdin().unwrap_or_default();
                let _ = handle_post_read_fail_open(&raw, root.as_deref());
                Ok(ExitCode::SUCCESS)
            }
            HookCommands::Stop {
                root,
                observe_only,
                enforce,
                enforce_provenance,
                max_retries,
            } => {
                let raw = read_all_stdin().unwrap_or_default();
                let opts = StopHookOptions {
                    observe_only: observe_only || !enforce,
                    enforce_provenance,
                    max_retries,
                };
                let decision = handle_stop_fail_open(&raw, root.as_deref(), opts);
                if let Some(stdout_json) = decision.to_stdout_json() {
                    println!("{stdout_json}");
                }
                Ok(ExitCode::SUCCESS)
            }
        },

        Commands::Mcp {
            root,
            enforce_provenance,
        } => {
            let project_root = resolve_cli_root(root)?;
            serve_stdio_blocking(project_root, enforce_provenance)?;
            Ok(ExitCode::SUCCESS)
        }

        Commands::Audit {
            root,
            session,
            json,
        } => {
            let project_root = resolve_cli_root(root)?;
            let report = compute_audit(&project_root, session.as_deref())
                .map_err(|e| anyhow::anyhow!("audit failed: {e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "citeguard audit: {} entries across {} session(s), {} attention item(s)",
                    report.entries_scanned,
                    report.sessions_scanned,
                    report.attention_items.len()
                );
                for item in &report.attention_items {
                    println!(
                        "  - [{}] (session={}) {}",
                        item.code.as_str(),
                        item.session,
                        item.message
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Install {
            root,
            mode,
            bin_path,
            with_mcp,
            no_mcp,
            no_claude_md,
            uninstall,
        } => {
            let resolved_mode = match mode {
                CliInstallMode::Observe => InstallMode::Observe,
                CliInstallMode::Enforce => InstallMode::Enforce,
            };
            let install_mcp = if with_mcp {
                true
            } else if no_mcp {
                false
            } else {
                resolved_mode == InstallMode::Enforce
            };
            let opts = InstallOptions {
                mode: resolved_mode,
                bin_command: bin_path,
                install_mcp,
                update_claude_md: !no_claude_md,
                uninstall,
            };
            let actions =
                apply_install(&root, &opts).map_err(|e| anyhow::anyhow!("install failed: {e}"))?;
            for act in actions {
                println!("{act}");
            }
            Ok(ExitCode::SUCCESS)
        }

        Commands::Selftest { json } => {
            let report = run_selftest();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("citeguard selftest: {}", report.verdict);
                for c in &report.checks {
                    let mark = if c.passed { "PASS" } else { "FAIL" };
                    println!("  [{mark}] {}: {}", c.name, c.detail);
                }
            }
            if report.verdict == "VERIFIED" {
                Ok(ExitCode::SUCCESS)
            } else {
                bail!("selftest failed")
            }
        }
    }
}

fn resolve_cli_root(root: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(r) = root {
        return Ok(r);
    }
    if let Ok(env_dir) = std::env::var("CLAUDE_PROJECT_DIR")
        && !env_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(env_dir));
    }
    std::env::current_dir().context("resolve current working directory")
}

fn read_all_stdin() -> Result<String> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).context("read stdin")?;
    Ok(buf)
}

fn print_human_verdict(verdict: &citeguard_core::ValidationVerdict) {
    let status = if verdict.passed() { "PASS" } else { "FAIL" };
    println!(
        "citeguard check: {status} ({}/{} citations passed, {} malformed, {} error(s), {} warning(s))",
        verdict.passed_citations,
        verdict.total_citations,
        verdict.malformed_citations,
        verdict.error_count(),
        verdict.warning_count()
    );
    for (idx, v) in verdict.violations.iter().enumerate() {
        println!(
            "  {}. [{}][{}::{}] {}",
            idx + 1,
            v.severity.as_upper(),
            v.layer.as_upper(),
            v.code.as_str(),
            v.message
        );
    }
}
