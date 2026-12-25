//! Application configuration loaded from `RATM_*` environment variables and `.env`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Strongly-typed runtime settings (env prefix: `RATM_`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub database_url: String,
    pub allowed_workspace_roots: Vec<PathBuf>,

    // API surface defaults (bound to loopback with Bearer auth enabled)
    pub api_host: String,
    pub api_port: u16,
    pub api_token: String,
    pub require_api_auth: bool,

    // LLM provider config
    pub llm_provider: String, // "mock" | "cassette" | "openai_compat"
    pub openai_base_url: String,
    pub openai_api_key: String,
    pub openai_model: String,
    pub prompt_version: String,
    pub llm_timeout_seconds: f64,

    // Independent Layer-4 Adversarial Critic LLM config
    pub critic_provider: String, // "none" | "mock" | "cassette" | "openai_compat"
    pub critic_base_url: String,
    pub critic_api_key: String,
    pub critic_model: String,
    pub critic_max_steps: usize,

    // Output & Worker lease / execution timeouts
    pub reports_dir: PathBuf,
    pub lease_seconds: i64,
    pub heartbeat_interval_seconds: u64,
    pub tool_timeout_seconds: f64,
}

impl Default for Settings {
    fn default() -> Self {
        let cwd = std::env::current_dir()
            .and_then(|p| p.canonicalize())
            .unwrap_or_else(|_| PathBuf::from("."));
        Self {
            database_url: "sqlite:///./ratm.db".to_string(),
            allowed_workspace_roots: vec![cwd],
            api_host: "127.0.0.1".to_string(),
            api_port: 8000,
            api_token: "change-me-local-dev-token".to_string(),
            require_api_auth: true,
            llm_provider: "mock".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            openai_api_key: String::new(),
            openai_model: "gpt-4o-mini".to_string(),
            prompt_version: "research-v2".to_string(),
            llm_timeout_seconds: 120.0,
            critic_provider: "none".to_string(),
            critic_base_url: String::new(),
            critic_api_key: String::new(),
            critic_model: String::new(),
            critic_max_steps: 6,
            reports_dir: PathBuf::from("./reports"),
            lease_seconds: 30,
            heartbeat_interval_seconds: 10,
            tool_timeout_seconds: 15.0,
        }
    }
}

impl Settings {
    /// Load settings from `.env` (if present) and current process environment variables.
    #[must_use]
    pub fn from_env() -> Self {
        let mut map = HashMap::new();
        if let Ok(iter) = dotenvy::dotenv_iter() {
            for item in iter.flatten() {
                map.insert(item.0, item.1);
            }
        }
        // OS environment overrides .env
        for (k, v) in std::env::vars() {
            map.insert(k, v);
        }
        Self::from_map(&map)
    }

    /// Construct settings from an explicit key-value map (thread-safe for parallel tests).
    #[must_use]
    pub fn from_map(env: &HashMap<String, String>) -> Self {
        let mut cfg = Self::default();
        let get = |key: &str| env.get(key).map(|s| s.trim().to_string());

        if let Some(v) = get("RATM_DATABASE_URL")
            && !v.is_empty()
        {
            cfg.database_url = v;
        }
        if let Some(v) = get("RATM_ALLOWED_WORKSPACE_ROOTS")
            && !v.is_empty()
        {
            if let Ok(parsed) = serde_json::from_str::<Vec<String>>(&v) {
                cfg.allowed_workspace_roots = parsed.into_iter().map(PathBuf::from).collect();
            } else {
                cfg.allowed_workspace_roots = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
        }
        if let Some(v) = get("RATM_API_HOST")
            && !v.is_empty()
        {
            cfg.api_host = v;
        }
        if let Some(v) = get("RATM_API_PORT")
            && let Ok(port) = v.parse::<u16>()
        {
            cfg.api_port = port;
        }
        if let Some(v) = get("RATM_API_TOKEN")
            && !v.is_empty()
        {
            cfg.api_token = v;
        }
        if let Some(v) = get("RATM_REQUIRE_API_AUTH") {
            cfg.require_api_auth = parse_bool(&v, cfg.require_api_auth);
        }
        if let Some(v) = get("RATM_LLM_PROVIDER")
            && matches!(v.as_str(), "mock" | "cassette" | "openai_compat")
        {
            cfg.llm_provider = v;
        }
        if let Some(v) = get("RATM_OPENAI_BASE_URL")
            && !v.is_empty()
        {
            cfg.openai_base_url = v;
        }
        if let Some(v) = get("RATM_OPENAI_API_KEY") {
            cfg.openai_api_key = v;
        }
        if let Some(v) = get("RATM_OPENAI_MODEL")
            && !v.is_empty()
        {
            cfg.openai_model = v;
        }
        if let Some(v) = get("RATM_PROMPT_VERSION")
            && !v.is_empty()
        {
            cfg.prompt_version = v;
        }
        if let Some(v) = get("RATM_LLM_TIMEOUT_SECONDS")
            && let Ok(parsed) = v.parse::<f64>()
        {
            cfg.llm_timeout_seconds = parsed;
        }
        if let Some(v) = get("RATM_CRITIC_PROVIDER")
            && matches!(v.as_str(), "none" | "mock" | "cassette" | "openai_compat")
        {
            cfg.critic_provider = v;
        }
        if let Some(v) = get("RATM_CRITIC_BASE_URL") {
            cfg.critic_base_url = v;
        }
        if let Some(v) = get("RATM_CRITIC_API_KEY") {
            cfg.critic_api_key = v;
        }
        if let Some(v) = get("RATM_CRITIC_MODEL") {
            cfg.critic_model = v;
        }
        if let Some(v) = get("RATM_CRITIC_MAX_STEPS")
            && let Ok(parsed) = v.parse::<usize>()
        {
            cfg.critic_max_steps = parsed.max(1);
        }
        if let Some(v) = get("RATM_REPORTS_DIR")
            && !v.is_empty()
        {
            cfg.reports_dir = PathBuf::from(v);
        }
        if let Some(v) = get("RATM_LEASE_SECONDS")
            && let Ok(parsed) = v.parse::<i64>()
        {
            cfg.lease_seconds = parsed.max(1);
        }
        if let Some(v) = get("RATM_HEARTBEAT_INTERVAL_SECONDS")
            && let Ok(parsed) = v.parse::<u64>()
        {
            cfg.heartbeat_interval_seconds = parsed.max(1);
        }
        if let Some(v) = get("RATM_TOOL_TIMEOUT_SECONDS")
            && let Ok(parsed) = v.parse::<f64>()
        {
            cfg.tool_timeout_seconds = parsed.max(0.1);
        }

        cfg
    }

    /// Return `true` iff `candidate` resolves strictly inside an allowed workspace root.
    #[must_use]
    pub fn is_workspace_allowed(&self, candidate: &Path) -> bool {
        let Ok(resolved_candidate) = candidate.canonicalize() else {
            return false;
        };
        for root in &self.allowed_workspace_roots {
            if let Ok(resolved_root) = root.canonicalize()
                && resolved_candidate.starts_with(&resolved_root)
            {
                return true;
            }
        }
        false
    }

    /// Parse `database_url` (`sqlite+aiosqlite:///...`, `sqlite:///...`, or raw path) into a SQLite target path.
    #[must_use]
    pub fn sqlite_path_from_url(database_url: &str) -> String {
        let trimmed = database_url.trim();
        for prefix in ["sqlite+aiosqlite:///", "sqlite:///", "sqlite://"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                return rest.to_string();
            }
        }
        trimmed.to_string()
    }
}

fn parse_bool(raw: &str, default: bool) -> bool {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}
