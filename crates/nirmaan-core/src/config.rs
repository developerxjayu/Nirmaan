//! Persistent configuration. API keys are never stored: providers name an
//! environment variable instead.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{Mode, Profile};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Anthropic,
    Openai,
    Openrouter,
    Gemini,
    Ollama,
    OpenaiCompatible,
}

impl ProviderKind {
    pub const ALL: &'static [ProviderKind] = &[
        Self::Anthropic,
        Self::Openai,
        Self::Openrouter,
        Self::Gemini,
        Self::Ollama,
        Self::OpenaiCompatible,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::OpenaiCompatible => "openai-compatible",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            Self::Openai => "https://api.openai.com/v1",
            Self::Openrouter => "https://openrouter.ai/api/v1",
            // Gemini is reached through Google's OpenAI-compatible endpoint.
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
            Self::Ollama => "http://localhost:11434/v1",
            Self::OpenaiCompatible => "",
        }
    }

    pub fn default_key_env(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Openai => Some("OPENAI_API_KEY"),
            Self::Openrouter => Some("OPENROUTER_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::Ollama | Self::OpenaiCompatible => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

impl ProviderConfig {
    pub fn preset(kind: ProviderKind) -> Self {
        Self {
            name: kind.label().into(),
            kind,
            base_url: None,
            api_key_env: kind.default_key_env().map(Into::into),
        }
    }

    pub fn url(&self) -> &str {
        self.base_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| self.kind.default_base_url())
            .trim_end_matches('/')
    }
}

/// How a model exposes reasoning control. Declared, never guessed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingStyle {
    #[default]
    None,
    /// A named effort level.
    Effort,
    /// A token budget.
    Budget,
}

impl ThinkingStyle {
    pub fn levels(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::Effort | Self::Budget => &["default", "low", "medium", "high"],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub thinking: ThinkingStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// The model's context window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
}

impl ModelConfig {
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

/// Execution limits. Zero means unlimited.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub max_steps: u32,
    pub goal_max_steps: u32,
    pub max_retries: u32,
    pub max_runtime_secs: u64,
    pub command_timeout_secs: u64,
    pub context_tokens: usize,
    pub max_output_tokens: u32,
    /// Ask the agent to check code changes it has not run anything against.
    pub verify_changes: bool,
    /// Let the agent hand work to subagents.
    pub delegation: bool,
    /// Subagents working at once.
    pub max_subagents: u32,
    pub subagent_max_steps: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 60,
            goal_max_steps: 0,
            max_retries: 5,
            max_runtime_secs: 0,
            command_timeout_secs: 120,
            context_tokens: 120_000,
            max_output_tokens: 16_000,
            verify_changes: true,
            delegation: true,
            max_subagents: 4,
            subagent_max_steps: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `provider/model-id`
    pub model: String,
    pub mode: Mode,
    pub permissions: Profile,
    pub reduced_motion: bool,
    pub limits: Limits,
    pub providers: Vec<ProviderConfig>,
    /// Subagent role (`explore`, `review`, `worker`) to `provider/model-id`, for
    /// roles that should not use the main model.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, String>,
    pub models: Vec<ModelConfig>,
}

impl Default for Config {
    fn default() -> Self {
        use ProviderKind::*;
        Self {
            model: "anthropic/claude-sonnet-5-6".into(),
            mode: Mode::Build,
            permissions: Profile::Balanced,
            reduced_motion: false,
            limits: Limits::default(),
            agents: BTreeMap::new(),
            providers: [Anthropic, Openai, Openrouter, Gemini, Ollama]
                .into_iter()
                .map(ProviderConfig::preset)
                .collect(),
            models: vec![ModelConfig {
                provider: "anthropic".into(),
                id: "claude-sonnet-5-6".into(),
                thinking: ThinkingStyle::Effort,
                level: None,
                context_window: None,
            }],
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("invalid config {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// The selected model and its provider.
    pub fn active(&self) -> Result<(&ProviderConfig, &ModelConfig)> {
        self.model_named(&self.model)
    }

    /// The model written `provider/model-id`, with its provider.
    pub fn model_named(&self, key: &str) -> Result<(&ProviderConfig, &ModelConfig)> {
        let model = self
            .models
            .iter()
            .find(|m| m.key() == key)
            .with_context(|| format!("model `{key}` is not configured"))?;
        let provider = self
            .providers
            .iter()
            .find(|p| p.name == model.provider)
            .with_context(|| format!("provider `{}` is not configured", model.provider))?;
        Ok((provider, model))
    }

    /// Limits with the context budget narrowed to the active model's window.
    pub fn active_limits(&self) -> Limits {
        self.limits_for(self.active().ok().and_then(|(_, m)| m.context_window))
    }

    /// Limits with the context budget narrowed to `window`, if that is smaller.
    pub fn limits_for(&self, window: Option<usize>) -> Limits {
        let mut limits = self.limits.clone();
        if let Some(window) = window {
            if limits.context_tokens == 0 || window < limits.context_tokens {
                limits.context_tokens = window;
            }
        }
        limits
    }

    /// Environment variables that hold secrets.
    pub fn secret_envs(&self) -> Vec<String> {
        self.providers
            .iter()
            .filter_map(|p| p.api_key_env.clone())
            .collect()
    }
}

/// `NIRMAAN_HOME` relocates all state, which tests and portable installs use.
pub fn config_path() -> PathBuf {
    state_dir(dirs::config_dir()).join("config.toml")
}

pub fn database_path() -> PathBuf {
    state_dir(dirs::data_dir()).join("nirmaan.db")
}

fn state_dir(platform: Option<PathBuf>) -> PathBuf {
    match std::env::var_os("NIRMAAN_HOME") {
        Some(home) => PathBuf::from(home),
        None => platform
            .unwrap_or_else(|| PathBuf::from("."))
            .join("nirmaan"),
    }
}
