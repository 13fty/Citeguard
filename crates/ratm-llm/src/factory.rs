//! Factory helpers resolving author and independent critic `LlmProvider`s from `Settings`.

use std::path::PathBuf;
use std::sync::Arc;

use ratm_domain::config::Settings;
use ratm_domain::llm::LlmProvider;

use crate::cassette::{CassetteLlmProvider, CassetteMode};
use crate::mock::MockLlmProvider;
use crate::openai_compat::OpenAiCompatProvider;

/// Build the configured author `LlmProvider` from `Settings`.
#[must_use]
pub fn create_llm_provider(settings: &Settings) -> Arc<dyn LlmProvider> {
    match settings.llm_provider.as_str() {
        "openai_compat" => Arc::new(OpenAiCompatProvider::new(
            &settings.openai_base_url,
            &settings.openai_api_key,
            settings.llm_timeout_seconds,
        )),
        "cassette" => Arc::new(CassetteLlmProvider::new(
            PathBuf::from("evals/cassettes"),
            CassetteMode::Replay,
            None,
        )),
        _ => Arc::new(MockLlmProvider::from_responses(Vec::new())),
    }
}

/// Build the configured independent Layer-4 adversarial critic `LlmProvider`, if enabled.
#[must_use]
pub fn create_critic_llm_provider(settings: &Settings) -> Option<Arc<dyn LlmProvider>> {
    match settings.critic_provider.as_str() {
        "none" | "" => None,
        "openai_compat" => {
            let base_url = if settings.critic_base_url.trim().is_empty() {
                &settings.openai_base_url
            } else {
                &settings.critic_base_url
            };
            let api_key = if settings.critic_api_key.trim().is_empty() {
                &settings.openai_api_key
            } else {
                &settings.critic_api_key
            };
            Some(Arc::new(OpenAiCompatProvider::new(
                base_url,
                api_key,
                settings.llm_timeout_seconds,
            )))
        }
        "cassette" => Some(Arc::new(CassetteLlmProvider::new(
            PathBuf::from("evals/cassettes/critic"),
            CassetteMode::Replay,
            None,
        ))),
        "mock" => Some(Arc::new(MockLlmProvider::from_responses(Vec::new()))),
        _ => None,
    }
}
