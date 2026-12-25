//! Deterministic scripted and callback-driven `MockLlmProvider` for tests, demo, and evals.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ratm_domain::errors::DomainError;
use ratm_domain::llm::{ChatMessage, LlmProvider, LlmResponse, ToolSpec};

pub type MockTurnResult = Result<LlmResponse, DomainError>;
pub type MockHandler =
    Arc<dyn Fn(&[ChatMessage], &[ToolSpec], &str, usize) -> MockTurnResult + Send + Sync>;

struct MockState {
    turns: VecDeque<MockTurnResult>,
    call_count: usize,
    recorded_messages: Vec<Vec<ChatMessage>>,
}

/// Scripted deterministic LLM provider supporting queued responses or custom handlers.
#[derive(Clone)]
pub struct MockLlmProvider {
    state: Arc<Mutex<MockState>>,
    handler: Option<MockHandler>,
}

impl std::fmt::Debug for MockLlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockLlmProvider")
            .field("call_count", &self.call_count())
            .finish()
    }
}

impl MockLlmProvider {
    #[must_use]
    pub fn from_responses(turns: Vec<LlmResponse>) -> Self {
        Self::from_results(turns.into_iter().map(Ok).collect())
    }

    #[must_use]
    pub fn from_results(turns: Vec<MockTurnResult>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                turns: turns.into(),
                call_count: 0,
                recorded_messages: Vec::new(),
            })),
            handler: None,
        }
    }

    #[must_use]
    pub fn from_handler(handler: MockHandler) -> Self {
        Self {
            state: Arc::new(Mutex::new(MockState {
                turns: VecDeque::new(),
                call_count: 0,
                recorded_messages: Vec::new(),
            })),
            handler: Some(handler),
        }
    }

    #[must_use]
    pub fn call_count(&self) -> usize {
        self.state.lock().expect("MockLlmProvider lock").call_count
    }

    #[must_use]
    pub fn recorded_messages(&self) -> Vec<Vec<ChatMessage>> {
        self.state
            .lock()
            .expect("MockLlmProvider lock")
            .recorded_messages
            .clone()
    }
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        model_name: &str,
    ) -> Result<LlmResponse, DomainError> {
        let idx = {
            let mut guard = self.state.lock().expect("MockLlmProvider lock");
            let current = guard.call_count;
            guard.call_count += 1;
            guard.recorded_messages.push(messages.to_vec());
            current
        };

        if let Some(ref handler) = self.handler {
            return handler(messages, tools, model_name, idx);
        }

        let next = {
            let mut guard = self.state.lock().expect("MockLlmProvider lock");
            guard.turns.pop_front()
        };
        match next {
            Some(res) => res,
            None => Err(DomainError::fatal(
                "MOCK_TURNS_EXHAUSTED",
                format!("MockLlmProvider exhausted scripted turns at call #{idx}"),
            )),
        }
    }
}
