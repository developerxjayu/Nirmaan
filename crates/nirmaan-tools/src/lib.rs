//! Tools and the single gateway that runs them.
//!
//! [`Registry::execute`] is the only route to a tool, so every caller passes
//! the same permission checks.

mod fs;
mod shell;
mod user;

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::{Approval, Interactor, Mode, PlanStep, Profile, ToolSpec};
use nirmaan_permissions::{Action, Decision, Policy, Resolved, Workspace};
use serde_json::Value;
pub use tokio_util::sync::CancellationToken;

pub const MAX_OUTPUT_CHARS: usize = 30_000;

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("permission denied: {0}")]
    Denied(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("{0}")]
    Failed(String),
    #[error("cancelled")]
    Cancelled,
}

#[derive(Debug)]
pub struct Change {
    pub path: String,
    pub kind: &'static str,
    pub diff: String,
}

#[derive(Debug, Default)]
pub struct ToolOutput {
    pub content: String,
    /// The tool ran, but what it ran reported failure.
    pub failed: bool,
    pub change: Option<Change>,
    pub plan: Option<Vec<PlanStep>>,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub workspace: Option<Workspace>,
    pub mode: Mode,
    pub profile: Profile,
    pub interactor: Arc<dyn Interactor>,
    pub cancel: CancellationToken,
    pub command_timeout: Duration,
    /// Removed from child processes and redacted from output.
    pub secret_envs: Vec<String>,
    /// "Allow for this session" grants.
    pub approvals: Arc<Mutex<HashSet<String>>>,
}

impl ToolContext {
    fn workspace(&self) -> Result<&Workspace, ToolError> {
        self.workspace
            .as_ref()
            .ok_or_else(|| ToolError::Denied("there is no active workspace".into()))
    }

    fn resolve(&self, path: &str) -> Result<Resolved, ToolError> {
        self.workspace()?.resolve(path).map_err(ToolError::Invalid)
    }

    fn redact(&self, mut text: String) -> String {
        for name in &self.secret_envs {
            if let Ok(value) = std::env::var(name) {
                if value.len() >= 8 {
                    text = text.replace(&value, "[redacted]");
                }
            }
        }
        text
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    /// Whether read-only modes should hide this tool.
    fn mutates(&self) -> bool {
        false
    }

    /// Whether it needs a project directory.
    fn needs_workspace(&self) -> bool {
        true
    }

    /// A one-line label for the activity timeline.
    fn title(&self, input: &Value) -> String;

    /// What this call would do, for the permission check.
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError>;

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError>;
}

#[derive(Default)]
pub struct Registry {
    tools: BTreeMap<String, Box<dyn Tool>>,
}

impl Registry {
    pub fn builtin() -> Self {
        let mut registry = Self::default();
        registry.add(fs::ReadFile);
        registry.add(fs::ListDir);
        registry.add(fs::SearchFiles);
        registry.add(fs::WriteFile);
        registry.add(fs::EditFile);
        registry.add(fs::DeleteFile);
        registry.add(shell::RunCommand);
        registry.add(user::AskUser);
        registry.add(user::UpdatePlan);
        registry
    }

    pub fn add(&mut self, tool: impl Tool + 'static) {
        self.tools.insert(tool.spec().name, Box::new(tool));
    }

    /// Only the tools that could succeed in this mode.
    pub fn specs(&self, mode: Mode, has_workspace: bool) -> Vec<ToolSpec> {
        let read_only = matches!(mode, Mode::Chat | Mode::Plan);
        self.tools
            .values()
            .filter(|t| !(read_only && t.mutates()))
            .filter(|t| has_workspace || !t.needs_workspace())
            .map(|t| t.spec())
            .collect()
    }

    pub fn title(&self, name: &str, input: &Value) -> String {
        match self.tools.get(name) {
            Some(tool) => tool.title(input),
            None => format!("Unknown tool {name}"),
        }
    }

    pub async fn execute(
        &self,
        name: &str,
        input: Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let tool = self
            .tools
            .get(name)
            .ok_or_else(|| ToolError::Invalid(format!("unknown tool `{name}`")))?;
        let policy = Policy {
            mode: ctx.mode,
            profile: ctx.profile,
            has_workspace: ctx.workspace.is_some(),
        };
        for action in tool.actions(&input, ctx)? {
            match policy.decide(&action) {
                Decision::Allow => {}
                Decision::Deny(reason) => return Err(ToolError::Denied(reason)),
                Decision::Ask => {
                    let key = action.approval_key();
                    if ctx.approvals.lock().expect("approvals").contains(&key) {
                        continue;
                    }
                    let description = action.describe();
                    let answer = tokio::select! {
                        _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
                        answer = ctx.interactor.approve(&description) => answer,
                    };
                    match answer {
                        Approval::Once => {}
                        Approval::Session => {
                            ctx.approvals.lock().expect("approvals").insert(key);
                        }
                        Approval::Deny => {
                            return Err(ToolError::Denied("the user declined".into()))
                        }
                    }
                }
            }
        }
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let mut output = tool.run(input, ctx).await?;
        output.content = truncate(ctx.redact(output.content), MAX_OUTPUT_CHARS);
        if let Some(change) = &mut output.change {
            change.diff = truncate(ctx.redact(std::mem::take(&mut change.diff)), 12_000);
        }
        Ok(output)
    }
}

/// Keeps the start and the end, where errors and summaries usually are.
pub fn truncate(text: String, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text;
    }
    let head: String = text.chars().take(max / 2).collect();
    let tail: String = text.chars().skip(count - max / 2).collect();
    format!("{head}\n… [{} characters omitted] …\n{tail}", count - max)
}

fn parse<T: serde::de::DeserializeOwned>(input: &Value) -> Result<T, ToolError> {
    serde_json::from_value(input.clone()).map_err(|e| ToolError::Invalid(e.to_string()))
}
