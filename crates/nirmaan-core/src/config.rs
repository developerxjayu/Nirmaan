//! Persistent configuration. API keys are never stored here: providers name an
//! environment variable, and saved keys live in [`crate::secrets`].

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

    /// The account a saved key for this provider is filed under.
    pub fn account(&self) -> String {
        crate::secrets::account("provider", &self.name, self.url())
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

/// The outside services the web tools can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Tavily,
    Brave,
    Firecrawl,
}

impl Service {
    pub const ALL: [Service; 3] = [Self::Tavily, Self::Brave, Self::Firecrawl];

    pub fn name(self) -> &'static str {
        match self {
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::Firecrawl => "firecrawl",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tavily => "Tavily",
            Self::Brave => "Brave Search",
            Self::Firecrawl => "Firecrawl",
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Tavily => "https://api.tavily.com",
            Self::Brave => "https://api.search.brave.com",
            Self::Firecrawl => "https://api.firecrawl.dev",
        }
    }

    pub fn default_key_env(self) -> &'static str {
        match self {
            Self::Tavily => "TAVILY_API_KEY",
            Self::Brave => "BRAVE_API_KEY",
            Self::Firecrawl => "FIRECRAWL_API_KEY",
        }
    }

    pub fn key_page(self) -> &'static str {
        match self {
            Self::Tavily => "https://app.tavily.com",
            Self::Brave => "https://brave.com/search/api",
            Self::Firecrawl => "https://firecrawl.dev/app/api-keys",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServiceConfig {
    pub enabled: bool,
    /// Another variable to read the key from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// A self-hosted or proxied server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            api_key_env: None,
            base_url: None,
        }
    }
}

/// Which search service is tried first. Others that are set up stand in when it fails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchChoice {
    #[default]
    Auto,
    Tavily,
    Brave,
    Firecrawl,
}

impl SearchChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::Firecrawl => "firecrawl",
        }
    }

    pub fn service(self) -> Option<Service> {
        match self {
            Self::Auto => None,
            Self::Tavily => Some(Service::Tavily),
            Self::Brave => Some(Service::Brave),
            Self::Firecrawl => Some(Service::Firecrawl),
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Tavily,
            Self::Tavily => Self::Brave,
            Self::Brave => Self::Firecrawl,
            Self::Firecrawl => Self::Auto,
        }
    }
}

/// How pages are read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FetchMethod {
    /// Directly, then through Firecrawl if that gets nothing and it is set up.
    #[default]
    Auto,
    Direct,
    Firecrawl,
}

impl FetchMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::Firecrawl => "firecrawl",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Direct,
            Self::Direct => Self::Firecrawl,
            Self::Firecrawl => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    /// Offer the web tools at all.
    pub enabled: bool,
    pub search: SearchChoice,
    pub fetch: FetchMethod,
    /// Results per search.
    pub results: u8,
    /// Tavily's slower, two-credit search.
    pub deep_search: bool,
    pub tavily: ServiceConfig,
    pub brave: ServiceConfig,
    pub firecrawl: ServiceConfig,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            search: SearchChoice::Auto,
            fetch: FetchMethod::Auto,
            results: 6,
            deep_search: false,
            tavily: ServiceConfig::default(),
            brave: ServiceConfig::default(),
            firecrawl: ServiceConfig::default(),
        }
    }
}

impl WebConfig {
    pub fn service(&self, service: Service) -> &ServiceConfig {
        match service {
            Service::Tavily => &self.tavily,
            Service::Brave => &self.brave,
            Service::Firecrawl => &self.firecrawl,
        }
    }

    pub fn service_mut(&mut self, service: Service) -> &mut ServiceConfig {
        match service {
            Service::Tavily => &mut self.tavily,
            Service::Brave => &mut self.brave,
            Service::Firecrawl => &mut self.firecrawl,
        }
    }

    pub fn url(&self, service: Service) -> &str {
        self.service(service)
            .base_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| service.default_base_url())
            .trim_end_matches('/')
    }

    pub fn key_env(&self, service: Service) -> &str {
        self.service(service)
            .api_key_env
            .as_deref()
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| service.default_key_env())
    }

    /// The account a saved key for `service` is filed under.
    pub fn account(&self, service: Service) -> String {
        crate::secrets::account("web", service.name(), self.url(service))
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

/// Undo points taken around each task's changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckpointConfig {
    pub enabled: bool,
    /// Larger files are not saved.
    pub max_file_mb: u64,
    /// Undo points kept for each project.
    pub keep: usize,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_file_mb: 10,
            keep: 100,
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
    pub web: WebConfig,
    pub checkpoints: CheckpointConfig,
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
            web: WebConfig::default(),
            checkpoints: CheckpointConfig::default(),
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
        let web = Service::ALL
            .iter()
            .map(|s| self.web.key_env(*s).to_string());
        self.providers
            .iter()
            .filter_map(|p| p.api_key_env.clone())
            .chain(web)
            .collect()
    }
}

/// `NIRMAAN_HOME` relocates all state, which tests and portable installs use.
pub fn config_path() -> PathBuf {
    state_dir(dirs::config_dir()).join("config.toml")
}

/// The folder for the user's own files, such as an `AGENTS.md` for every project.
pub fn config_dir() -> PathBuf {
    state_dir(dirs::config_dir())
}

/// Where keys go when there is no system credential store.
pub fn secrets_path() -> PathBuf {
    state_dir(dirs::config_dir()).join("secrets.toml")
}

pub fn database_path() -> PathBuf {
    state_dir(dirs::data_dir()).join("nirmaan.db")
}

/// Where the undo history of every project is kept.
pub fn checkpoints_path() -> PathBuf {
    state_dir(dirs::data_dir()).join("checkpoints")
}

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

fn state_dir(platform: Option<PathBuf>) -> PathBuf {
    match std::env::var_os("NIRMAAN_HOME") {
        Some(home) => PathBuf::from(home),
        None => platform
            .unwrap_or_else(|| PathBuf::from("."))
            .join("nirmaan"),
    }
}
