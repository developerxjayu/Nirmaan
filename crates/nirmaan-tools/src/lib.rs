//! Tools and the single gateway that runs them.
//!
//! [`Registry::execute`] is the only route to a tool, so every caller passes
//! the same permission checks.

mod fs;
pub mod git;
pub mod github;
mod guard;
mod matching;
mod patch;
pub mod process;
mod secrets;
mod session;
mod shell;
mod user;
mod web;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
pub use nirmaan_checkpoint::{Checkpoints, Recorder, Step};
use nirmaan_core::{Approval, Interactor, Mode, PlanStep, Profile, Question, ToolSpec};
use nirmaan_permissions::{Action, Decision, Policy, Resolved, Workspace};
pub use nirmaan_web::Web;
pub use patch::patched_files;
pub use process::Processes;
use serde_json::Value;
pub use session::{Files, SessionState};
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
    /// The old name, when the file was renamed.
    pub from: Option<String>,
}

#[derive(Debug, Default)]
pub struct ToolOutput {
    pub content: String,
    /// The tool ran, but what it ran reported failure.
    pub failed: bool,
    /// The files this call changed.
    pub changes: Vec<Change>,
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
    pub session: Arc<SessionState>,
    /// Background processes, which outlive any one task.
    pub processes: Arc<Processes>,
    /// Search and page reading, and the saved keys.
    pub web: Arc<Web>,
    /// Where this session's long outputs are saved. Readable without asking.
    pub scratch: Option<PathBuf>,
    /// Saves the project before this task first changes it.
    pub checkpoint: Option<Arc<Recorder>>,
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

    /// As [`Self::resolve`], also treating saved outputs as inside.
    fn resolve_read(&self, path: &str) -> Result<Resolved, ToolError> {
        let mut resolved = self.resolve(path)?;
        if let Some(Ok(scratch)) = self.scratch.as_deref().map(Path::canonicalize) {
            resolved.inside |= resolved.path.starts_with(scratch);
        }
        Ok(resolved)
    }

    /// Ask the user, one question at a time.
    pub(crate) async fn ask(&self, question: Question) -> Option<Vec<String>> {
        let _turn = self.session.asking.lock().await;
        self.interactor.ask(question).await
    }

    /// Keep a long text where the agent can still reach it.
    pub fn save_output(&self, content: &str) -> Option<PathBuf> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let dir = self.scratch.as_deref()?;
        std::fs::create_dir_all(dir).ok()?;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        let path = dir.join(format!(
            "output-{millis}-{}.txt",
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            options.mode(0o600);
        }
        std::io::Write::write_all(&mut options.open(&path).ok()?, content.as_bytes()).ok()?;
        path.canonicalize().ok()
    }

    fn redact(&self, mut text: String) -> String {
        for name in &self.secret_envs {
            if let Ok(value) = std::env::var(name) {
                if value.len() >= 8 {
                    text = text.replace(&value, "[redacted]");
                }
            }
        }
        self.web.secrets().redact(text)
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    /// Whether read-only modes should hide this tool.
    fn mutates(&self) -> bool {
        false
    }

    /// Whether a long result is saved in full. Tools that page do not need it.
    fn spills(&self) -> bool {
        true
    }

    /// Whether it may run at the same time as other such calls.
    fn parallel(&self) -> bool {
        false
    }

    /// Whether it needs a project directory.
    fn needs_workspace(&self) -> bool {
        true
    }

    /// Whether it is set up well enough to be worth offering.
    fn offered(&self, _ctx: &ToolContext) -> bool {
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
        registry.add(patch::ApplyPatch);
        registry.add(git::Git);
        registry.add(git::GitWrite);
        registry.add(github::GitHub);
        registry.add(github::GitHubWrite);
        registry.add(shell::RunCommand);
        registry.add(process::ProcessTool);
        registry.add(web::WebSearch);
        registry.add(web::WebFetch);
        registry.add(user::AskUser);
        registry.add(user::UpdatePlan);
        registry
    }

    pub fn add(&mut self, tool: impl Tool + 'static) {
        self.tools.insert(tool.spec().name, Box::new(tool));
    }

    /// Only the tools that could succeed here and are set up.
    pub fn specs(&self, ctx: &ToolContext) -> Vec<ToolSpec> {
        let read_only = matches!(ctx.mode, Mode::Chat | Mode::Plan);
        self.tools
            .values()
            .filter(|t| !(read_only && t.mutates()))
            .filter(|t| ctx.workspace.is_some() || !t.needs_workspace())
            .filter(|t| t.offered(ctx))
            .map(|t| t.spec())
            .collect()
    }

    /// Whether the tool can change things.
    pub fn mutates(&self, name: &str) -> bool {
        self.tools.get(name).is_some_and(|t| t.mutates())
    }

    pub fn is_parallel(&self, name: &str) -> bool {
        self.tools.get(name).is_some_and(|t| t.parallel())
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
        let Some(tool) = self.tools.get(name) else {
            let known: Vec<String> = self.specs(ctx).into_iter().map(|t| t.name).collect();
            return Err(ToolError::Invalid(format!(
                "there is no tool `{name}`. Available: {}",
                known.join(", ")
            )));
        };
        // Set by the provider layer when the arguments did not parse.
        if input.get("_invalid_arguments").is_some() {
            return Err(ToolError::Invalid(
                "the arguments were not valid JSON, usually because the reply was cut off. Send \
                 the call again with complete JSON, and write a large file in smaller steps."
                    .into(),
            ));
        }
        let policy = Policy {
            mode: ctx.mode,
            profile: ctx.profile,
            has_workspace: ctx.workspace.is_some(),
        };
        let actions = tool.actions(&input, ctx)?;
        for action in &actions {
            match policy.decide(action) {
                Decision::Allow => {}
                Decision::Deny(reason) => return Err(ToolError::Denied(reason)),
                Decision::Ask => {
                    let key = action.approval_key();
                    let _turn = tokio::select! {
                        _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
                        turn = ctx.session.asking.lock() => turn,
                    };
                    // Checked after waiting: an earlier question may have granted it.
                    if ctx
                        .session
                        .approvals
                        .lock()
                        .expect("approvals")
                        .contains(&key)
                    {
                        continue;
                    }
                    let description = action.describe();
                    let ask = async {
                        match action.rememberable() {
                            true => ctx.interactor.approve(&description).await,
                            false => ctx.interactor.approve_this_time(&description).await,
                        }
                    };
                    let answer = tokio::select! {
                        _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
                        answer = ask => answer,
                    };
                    match answer {
                        Approval::Once => {}
                        Approval::Session if !action.rememberable() => {}
                        Approval::Session => {
                            let mut approvals = ctx.session.approvals.lock().expect("approvals");
                            approvals.insert(key);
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
        let step = match &ctx.checkpoint {
            Some(checkpoint) => note_before(checkpoint, &actions, ctx).await?,
            None => None,
        };
        let spills = tool.spills();
        let result = tool.run(input, ctx).await;
        // A call that failed or was stopped may still have changed files.
        if let (Some(checkpoint), Some(step)) = (&ctx.checkpoint, step) {
            checkpoint.after(step).await;
        }
        let mut output = result.map_err(|error| match error {
            // A server's error message can repeat the key it was given.
            ToolError::Failed(message) => ToolError::Failed(ctx.redact(message)),
            other => other,
        })?;
        let content = ctx.redact(std::mem::take(&mut output.content));
        let saved = (spills && content.chars().count() > MAX_OUTPUT_CHARS)
            .then(|| ctx.save_output(&content))
            .flatten();
        output.content = truncate(content, MAX_OUTPUT_CHARS);
        if let Some(path) = saved {
            output.content.push_str(&format!(
                "\n[Full output saved to {}. Use search_files or read_file on it for the omitted part.]",
                path.display()
            ));
        }
        for change in &mut output.changes {
            change.diff = truncate(ctx.redact(std::mem::take(&mut change.diff)), 12_000);
        }
        Ok(output)
    }
}

/// Before a call that may change files, note how things stand for undo.
async fn note_before(
    checkpoint: &Recorder,
    actions: &[Action],
    ctx: &ToolContext,
) -> Result<Option<Step>, ToolError> {
    let mut files = Vec::new();
    let mut command = false;
    for action in actions {
        match action {
            Action::Write { path, .. } | Action::Delete { path, .. } => files.push(path.clone()),
            Action::Move { from, to, .. } => files.extend([from.clone(), to.clone()]),
            Action::Command { .. } => command = true,
            _ => {}
        }
    }
    if files.is_empty() && !command {
        return Ok(None);
    }
    tokio::select! {
        _ = ctx.cancel.cancelled() => Err(ToolError::Cancelled),
        step = checkpoint.before(&files, command) => Ok(step),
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
