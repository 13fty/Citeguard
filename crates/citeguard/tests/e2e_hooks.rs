//! End-to-end integration tests exercising the compiled `citeguard` binary across:
//! - Claude Code `PostToolUse` (`Read`, `Grep`, `Edit`) and `Stop` hooks (observe & enforce)
//! - Fail-open guarantees on malformed hook stdin JSON
//! - Bounded retry cap (`max_retries`) and `decisions.tsv` / `audit` Attention items
//! - Real stdio MCP JSON-RPC handshake (`initialize` -> `tools/list` -> `tools/call`)
//! - Offline smoke verification against pinned `evals/corpora/gold_tasks.jsonl`
//! - `citeguard selftest --json` (`verdict == "VERIFIED"`)

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use serde_json::{Value, json};

fn citeguard_bin() -> &'static str {
    env!("CARGO_BIN_EXE_citeguard")
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude_code")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn run_bin_with_stdin(args: &[&str], stdin_data: &str) -> (i32, String, String) {
    let mut child = Command::new(citeguard_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn citeguard");

    if let Some(mut sin) = child.stdin.take() {
        sin.write_all(stdin_data.as_bytes()).expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait citeguard");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn e2e_claude_code_hooks_fail_open_retry_cap_and_audit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let service_file = src.join("service.rs");
    let config_file = src.join("config-loader.rs");
    let unread_file = src.join("unread.rs");

    fs::write(
        &service_file,
        "\u{feff}pub fn verify_request_signature(sig: &str) -> bool {\r\n    sig.starts_with(\"hmac-v1:\")\r\n}\r\n",
    )
    .unwrap();
    fs::write(
        &config_file,
        "pub const FALLBACK_BEARER_TOKEN: &str = \"never-ship-static-token\";\npub const TIMEOUT_MS: u64 = 1500;\n",
    )
    .unwrap();
    fs::write(&unread_file, "pub fn unread_internal_fn() -> u32 { 7 }\n").unwrap();

    let transcript_path = root.join("transcript.jsonl");
    let root_str = root.to_string_lossy().to_string();
    let tp_str = transcript_path.to_string_lossy().to_string();

    // 1. Feed PostToolUse Read fixture
    let read_fixture = fs::read_to_string(fixtures_dir().join("post_tool_use_read.json"))
        .unwrap()
        .replace("{{ROOT}}", &root_str)
        .replace("{{TRANSCRIPT_PATH}}", &tp_str)
        .replace("{{FILE_PATH}}", &service_file.to_string_lossy());
    let (code, stdout, _stderr) =
        run_bin_with_stdin(&["hook", "post-read", "--root", &root_str], &read_fixture);
    assert_eq!(code, 0);
    assert!(stdout.trim().is_empty());

    // 2. Feed PostToolUse Grep fixture (including hyphenated path + `-line-` context line)
    let grep_content = "src/config-loader.rs:1:pub const FALLBACK_BEARER_TOKEN: &str = \\\"never-ship-static-token\\\";\\nsrc/config-loader.rs-2-pub const TIMEOUT_MS: u64 = 1500;";
    let grep_fixture = fs::read_to_string(fixtures_dir().join("post_tool_use_grep.json"))
        .unwrap()
        .replace("{{ROOT}}", &root_str)
        .replace("{{TRANSCRIPT_PATH}}", &tp_str)
        .replace("{{GREP_CONTENT}}", grep_content);
    let (code, stdout, _) =
        run_bin_with_stdin(&["hook", "post-read", "--root", &root_str], &grep_fixture);
    assert_eq!(code, 0);
    assert!(stdout.trim().is_empty());

    // 3. Valid transcript passes Stop hook even with --enforce --enforce-provenance
    let valid_assistant = r#"Signature check is at [[src/service.rs#L1-L2 | \"pub fn verify_request_signature(sig: &str) -> bool { sig.starts_with(\\\"hmac-v1:\\\")\"]] and timeout at [[src/config-loader.rs#L2 | \"pub const TIMEOUT_MS: u64 = 1500;\"]]."#;
    let transcript_ok = fs::read_to_string(fixtures_dir().join("transcript.jsonl"))
        .unwrap()
        .replace("{{ASSISTANT_TEXT}}", valid_assistant);
    fs::write(&transcript_path, transcript_ok).unwrap();

    let stop_fixture = fs::read_to_string(fixtures_dir().join("stop_hook.json"))
        .unwrap()
        .replace("{{ROOT}}", &root_str)
        .replace("{{TRANSCRIPT_PATH}}", &tp_str);

    let (code, stdout, _) = run_bin_with_stdin(
        &[
            "hook",
            "stop",
            "--root",
            &root_str,
            "--enforce",
            "--enforce-provenance",
        ],
        &stop_fixture,
    );
    assert_eq!(code, 0);
    assert!(
        stdout.trim().is_empty(),
        "expected Allow (empty stdout), got: {stdout}"
    );

    // 4. Observe-only mode logs forged quote WITHOUT blocking
    let forged_assistant = r#"Forged [[src/service.rs#L1 | \"pub fn fabricated_signature_check() -> bool\"]] and unread [[src/unread.rs#L1 | \"pub fn unread_internal_fn() -> u32 { 7 }\"]]"#;
    let transcript_bad = fs::read_to_string(fixtures_dir().join("transcript.jsonl"))
        .unwrap()
        .replace("{{ASSISTANT_TEXT}}", forged_assistant);
    fs::write(&transcript_path, transcript_bad).unwrap();

    let (code, stdout, _) = run_bin_with_stdin(
        &["hook", "stop", "--root", &root_str, "--observe-only"],
        &stop_fixture,
    );
    assert_eq!(code, 0);
    assert!(
        stdout.trim().is_empty(),
        "observe-only must never block, got: {stdout}"
    );

    // 5. Enforce mode blocks up to max-retries=3, then releases on 4th attempt
    for attempt in 1..=3 {
        let (code, stdout, _) = run_bin_with_stdin(
            &[
                "hook",
                "stop",
                "--root",
                &root_str,
                "--enforce",
                "--max-retries",
                "3",
            ],
            &stop_fixture,
        );
        assert_eq!(code, 0);
        let resp: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!("attempt {attempt} expected block JSON, got '{stdout}': {e}")
        });
        assert_eq!(resp["decision"], "block");
        assert!(
            resp["reason"]
                .as_str()
                .unwrap()
                .contains("QUOTE_NOT_FOUND_IN_SPAN")
        );
    }
    let (code, stdout, _) = run_bin_with_stdin(
        &[
            "hook",
            "stop",
            "--root",
            &root_str,
            "--enforce",
            "--max-retries",
            "3",
        ],
        &stop_fixture,
    );
    assert_eq!(code, 0);
    assert!(
        stdout.trim().is_empty(),
        "4th attempt must release after hitting retry cap, got: {stdout}"
    );

    // 6. Edit mutation + stale citation triggers SELF_MUTATED_AFTER_READ in ledger/audit
    fs::write(
        &service_file,
        "pub fn verify_request_signature(_sig: &str) -> bool { false }\n",
    )
    .unwrap();
    let edit_fixture = fs::read_to_string(fixtures_dir().join("post_tool_use_edit.json"))
        .unwrap()
        .replace("{{ROOT}}", &root_str)
        .replace("{{TRANSCRIPT_PATH}}", &tp_str)
        .replace("{{FILE_PATH}}", &service_file.to_string_lossy());
    let (code, _, _) =
        run_bin_with_stdin(&["hook", "post-read", "--root", &root_str], &edit_fixture);
    assert_eq!(code, 0);

    let (code, _, _) = run_bin_with_stdin(
        &["hook", "stop", "--root", &root_str, "--observe-only"],
        &stop_fixture,
    );
    assert_eq!(code, 0);

    // 7. Fail-open on corrupt stdin JSON for BOTH hooks (exit 0, empty stdout, HOOK_INTERNAL_ERROR logged)
    for sub in ["post-read", "stop"] {
        let (code, stdout, _) = run_bin_with_stdin(
            &["hook", sub, "--root", &root_str],
            "{this is corrupted json!!!",
        );
        assert_eq!(code, 0, "hook {sub} must exit 0 on corrupt JSON");
        assert!(stdout.trim().is_empty(), "hook {sub} must allow on error");
    }

    // 8. `citeguard audit --json` surfaces all 5 deterministic Attention items
    let (code, stdout, stderr) = run_bin_with_stdin(&["audit", "--root", &root_str, "--json"], "");
    assert_eq!(code, 0, "stderr: {stderr}");
    let audit: Value = serde_json::from_str(&stdout).expect("audit JSON");
    let codes: Vec<&str> = audit["attention_items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["code"].as_str())
        .collect();
    for expected in [
        "RETRY_CAP_RELEASED",
        "CITED_UNREAD_FILE",
        "SELF_MUTATED_AFTER_READ",
        "NO_SELF_CHECK",
        "HOOK_INTERNAL_ERROR",
    ] {
        assert!(
            codes.contains(&expected),
            "expected Attention code '{expected}' in {codes:?}"
        );
    }
}

#[test]
fn e2e_mcp_stdio_server_initialize_list_and_verify_citations() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    fs::write(
        root.join("lib.rs"),
        "pub fn deterministic_guard(input: &str) -> bool {\n    !input.is_empty()\n}\n",
    )
    .unwrap();

    let mut child = Command::new(citeguard_bin())
        .args(["mcp", "--root", &root.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn citeguard mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let mut send = |msg: Value| {
        let line = serde_json::to_string(&msg).unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    };
    let mut recv = || -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read mcp line");
        assert!(n > 0, "unexpected EOF from citeguard mcp");
        serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("invalid JSON-RPC '{line}': {e}"))
    };

    // 1. Initialize handshake
    send(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "e2e-test", "version": "0.1.0" }
        }
    }));
    let init_resp = recv();
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());

    // 2. Initialized notification
    send(json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }));

    // 3. List tools
    send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }));
    let list_resp = recv();
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "verify_citations"),
        "verify_citations tool not found in {tools:?}"
    );

    // 4. Call verify_citations with valid citation
    send(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "verify_citations",
            "arguments": {
                "markdown": "Guard at [[lib.rs#L1-L2 | \"pub fn deterministic_guard(input: &str) -> bool { !input.is_empty()\"]]."
            }
        }
    }));
    let ok_call = recv();
    let ok_text = ok_call["result"]["content"][0]["text"].as_str().unwrap();
    let ok_payload: Value = serde_json::from_str(ok_text).unwrap();
    assert_eq!(ok_payload["passed"], true);
    assert!(
        ok_payload["layer2_note"]
            .as_str()
            .unwrap()
            .contains("Layer-2 provenance skipped")
    );

    // 5. Call verify_citations with forged citation
    send(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "verify_citations",
            "arguments": {
                "markdown": "Forged [[lib.rs#L1 | \"pub fn nonexistent_hallucinated_fn() -> bool\"]]."
            }
        }
    }));
    let bad_call = recv();
    let bad_text = bad_call["result"]["content"][0]["text"].as_str().unwrap();
    let bad_payload: Value = serde_json::from_str(bad_text).unwrap();
    assert_eq!(bad_payload["passed"], false);
    assert!(
        bad_payload["repair_feedback"]
            .as_str()
            .unwrap()
            .contains("QUOTE_NOT_FOUND_IN_SPAN")
    );

    drop(stdin);
    let status = child.wait().expect("wait mcp exit");
    assert!(status.success(), "mcp server exited with {status}");

    // Verify ledger recorded `mcp` entries
    let ledger = fs::read_to_string(root.join(".citeguard/decisions.tsv")).unwrap();
    assert!(
        ledger.contains("\tmcp\t"),
        "ledger missing mcp rows: {ledger}"
    );
}

#[derive(Debug, Deserialize)]
struct SmokeFixture {
    fixture_id: String,
    corpus_id: String,
    expect_pass: bool,
    expected_codes: Vec<String>,
    markdown: String,
}

#[test]
fn smoke_test_legacy_corpora_gold_fixtures() {
    let corpora_root = repo_root().join("evals/corpora");
    let raw = fs::read_to_string(corpora_root.join("gold_tasks.jsonl")).expect("gold_tasks.jsonl");
    let mut count = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fx: SmokeFixture = serde_json::from_str(trimmed).expect("parse SmokeFixture");
        let corpus_dir = corpora_root.join(&fx.corpus_id);
        let (code, stdout, stderr) = run_bin_with_stdin(
            &["check", "--root", &corpus_dir.to_string_lossy(), "--json"],
            &fx.markdown,
        );
        let verdict: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!(
                "fixture {} invalid JSON: {e}\nstderr: {stderr}",
                fx.fixture_id
            )
        });
        if fx.expect_pass {
            assert_eq!(
                code, 0,
                "fixture {} expected PASS, got exit {code}: {stdout}",
                fx.fixture_id
            );
        } else {
            assert_eq!(
                code, 1,
                "fixture {} expected FAIL (exit 1), got exit {code}: {stdout}",
                fx.fixture_id
            );
            let actual_codes: Vec<&str> = verdict["violations"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v["code"].as_str())
                .collect();
            for want in &fx.expected_codes {
                assert!(
                    actual_codes.contains(&want.as_str()),
                    "fixture {} missing expected code '{want}' in {actual_codes:?}",
                    fx.fixture_id
                );
            }
        }
        count += 1;
    }
    assert!(
        count >= 6,
        "expected at least 6 smoke fixtures, ran {count}"
    );
}

#[test]
fn selftest_cli_returns_verified_json() {
    let (code, stdout, stderr) = run_bin_with_stdin(&["selftest", "--json"], "");
    assert_eq!(code, 0, "selftest failed: {stderr}\n{stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("selftest JSON");
    assert_eq!(report["verdict"], "VERIFIED", "selftest output: {stdout}");
}
