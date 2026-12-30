//! One interface over model APIs. Everything provider-specific stays in here.

mod anthropic;
mod http;
mod openai;

use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::config::{ModelConfig, ProviderConfig, ProviderKind};
use nirmaan_core::secrets::Secrets;
use nirmaan_core::{Message, ToolSpec};

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
}

#[derive(Debug)]
pub struct Response {
    pub message: Message,
    pub stop: StopReason,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("{0}")]
    Config(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("rate limited: {message}")]
    RateLimited {
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("provider error: {0}")]
    Server(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("the conversation is too long for this model: {0}")]
    ContextTooLong(String),
    #[error("request rejected: {0}")]
    Invalid(String),
}

impl ProviderError {
    /// Whether the same request could succeed later.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. } | Self::Server(_) | Self::Network(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    /// Only when the endpoint says; never guessed.
    pub context_window: Option<usize>,
}

pub type OnText<'a> = &'a (dyn Fn(&str) + Send + Sync);

#[async_trait]
pub trait Provider: Send + Sync {
    /// Stream one assistant turn, reporting text as it arrives.
    async fn complete(
        &self,
        request: Request<'_>,
        on_text: OnText<'_>,
    ) -> Result<Response, ProviderError>;

    /// Models the endpoint advertises.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;
}

pub fn connect(
    provider: &ProviderConfig,
    model: &ModelConfig,
    secrets: &Secrets,
) -> Result<Box<dyn Provider>, ProviderError> {
    let http = http::Http::new(provider, secrets)?;
    Ok(match provider.kind {
        ProviderKind::Anthropic => Box::new(anthropic::Anthropic::new(http, model.clone())),
        kind => Box::new(openai::OpenAi::new(http, kind, model.clone())),
    })
}
