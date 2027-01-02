//! Subagents: a second agent with its own context does one job and reports
//! back, so the detail stays out of the main agent's window.
//!
//! A subagent is the same loop with less reach. It inherits the permission
//! profile, approvals and cancellation, but it cannot delegate, talk to the
//! user, change the plan or write project notes, and it sees none of the
//! conversation that asked for it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nirmaan_core::config::Config;
use nirmaan_core::secrets::Secrets;
use nirmaan_core::{Approval, Event, Interactor, Mode, Outcome, Question, ToolSpec};
use nirmaan_providers::{connect, Provider};
use nirmaan_tools::{truncate, ToolContext, MAX_OUTPUT_CHARS};
use serde_json::{json, Value};

use crate::{Engine, Evidence, Finished, FollowUps, Progress, Run, Stop};

pub(crate) const NAME: &str = "delegate";

/// Tools that belong to the agent the user is talking to.
pub(crate) const MAIN_ONLY: &[&str] = &[
    NAME,
    "ask_user",
    "update_plan",
    "remember",
    // History and anything others can see are for the user to ask for.
    "git_write",
    "github_write",
];

/// The roles a subagent can have. Config and settings use these names.
pub const ROLES: &[&str] = &["explore", "review", "worker"];

/// Connect the per-role models the config names. A role whose model cannot be
/// used falls back to the main model, and the reason is returned to be shown.
pub fn role_models(
    config: &Config,
    secrets: &Secrets,
) -> (HashMap<String, RoleModel>, Vec<String>) {
    let mut models = HashMap::new();
    let mut problems = Vec::new();
    for (role, key) in &config.agents {
        if !ROLES.contains(&role.as_str()) {
            problems.push(format!(
                "`{role}` is not a subagent role; use {}.",
                ROLES.join(", ")
            ));
            continue;
        }
        let connected = config.model_named(key).and_then(|(provider, model)| {
            Ok(RoleModel {
                provider: Arc::from(connect(provider, model, secrets)?),
                context_tokens: config.limits_for(model.context_window).context_tokens,
            })
        });
        match connected {
            Ok(model) => {
                models.insert(role.clone(), model);
            }
            Err(error) => problems.push(format!(
                "The {role} subagent will use the main model: {error}"
            )),
        }
    }
    (models, problems)
}

/// A model used for one role instead of the main one.
#[derive(Clone)]
pub struct RoleModel {
    pub provider: Arc<dyn Provider>,
    /// The context budget to use with it.
    pub context_tokens: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Explore,
    Review,
    Worker,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Explore => "explore",
            Kind::Review => "review",
            Kind::Worker => "worker",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Kind::Explore, Kind::Review, Kind::Worker]
            .into_iter()
            .find(|kind| kind.name() == name)
    }

    /// Read-only subagents can run side by side.
    pub(crate) fn read_only(self) -> bool {
        !matches!(self, Kind::Worker)
    }

    /// What this subagent is told about its job.
    pub(crate) fn brief(self) -> &'static str {
        match self {
            Kind::Explore => {
                "Your role: explore. Find the answer by reading the project, or the web if it is \
                 about something outside it; you cannot change or run anything. Report what you \
                 found with file paths and line numbers or page addresses, quote only the lines \
                 that matter, and say what you did not look at.\n"
            }
            Kind::Review => {
                "Your role: review. Check the work described for bugs, missed cases and risks; you \
                 cannot change or run anything. Report each problem with its file and line, how it \
                 fails and how sure you are. If you find none, say what you checked.\n"
            }
            Kind::Worker => {
                "Your role: worker. Make the change described, and no other, then verify it. Do not \
                 commit or push. Report the files you changed, the checks you ran and their \
                 results, and what is left.\n"
            }
        }
    }
}

/// The subagent a run belongs to.
pub(crate) struct Agent {
    /// The call that asked for it, which events refer to.
    pub(crate) id: String,
    pub(crate) kind: Kind,
}

impl Agent {
    /// Why this subagent may not use a tool, if it may not.
    pub(crate) fn refusal(&self, name: &str, mutates: bool) -> Option<String> {
        if MAIN_ONLY.contains(&name) {
            Some(format!("`{name}` is not available to a subagent"))
        } else if mutates && self.kind.read_only() {
            Some(format!("the {} subagent is read-only", self.kind.name()))
        } else {
            None
        }
    }

    /// What the user sees of something this subagent did, if anything.
    pub(crate) fn relay(&self, event: Event) -> Option<Event> {
        let text = match event {
            // Changes to files matter whoever made them.
            Event::FileChanged { .. } => return Some(event),
            Event::ToolStarted { title, .. } => title,
            Event::ToolFinished {
                ok: false, output, ..
            } => format!(
                "failed: {}",
                truncate(output.lines().next().unwrap_or_default().into(), 160)
            ),
            Event::Retry {
                attempt, reason, ..
            } => format!("retry {attempt}: {reason}"),
            Event::Status { text } => text,
            Event::Compacted { .. } => "compacted its context".into(),
            _ => return None,
        };
        Some(Event::AgentActivity {
            id: self.id.clone(),
            text,
        })
    }
}

/// Whether this call may run beside other reads.
pub(crate) fn is_read_only(input: &Value) -> bool {
    input["role"]
        .as_str()
        .and_then(Kind::parse)
        .is_some_and(Kind::read_only)
}

fn may_change(mode: Mode) -> bool {
    matches!(mode, Mode::Build | Mode::Goal)
}

pub(crate) fn spec(mode: Mode) -> ToolSpec {
    let roles: &[&str] = if may_change(mode) { ROLES } else { &ROLES[..2] };
    let mut description = String::from(
        "Hand a self-contained job to a subagent with its own context window, and get back its \
         report. Use it for work that would fill your context with detail you will not need again: \
         exploring unfamiliar code, researching on the web, or reviewing a change with fresh eyes. Do not use it for what \
         one or two tool calls settle. The subagent sees none of this conversation, so put \
         everything it needs into `task`: the goal, what you already know, where to look and what \
         to report. Several explore or review calls in one reply run at the same time.\n\
         Roles: explore (read-only investigation), review (read-only critique)",
    );
    if may_change(mode) {
        description.push_str(
            ", worker (changes files and runs commands for one separable piece of work; workers \
             run one at a time). Check a worker's result before you rely on it",
        );
    }
    description.push('.');
    ToolSpec {
        name: NAME.into(),
        description,
        schema: json!({
            "type": "object",
            "properties": {
                "role": { "type": "string", "enum": roles },
                "task": {
                    "type": "string",
                    "description": "The complete brief for the subagent."
                }
            },
            "required": ["role", "task"]
        }),
    }
}

/// The first line of the task, for the timeline.
pub(crate) fn title(input: &Value) -> String {
    let role = input["role"].as_str().unwrap_or("?");
    let task = input["task"].as_str().unwrap_or_default();
    let line = task.trim().lines().next().unwrap_or_default();
    let short: String = line.chars().take(80).collect();
    let more = if line.chars().count() > 80 { "…" } else { "" };
    format!("{role} agent: {short}{more}")
}

/// Approvals a subagent asks for say who is asking.
struct Labeled {
    inner: Arc<dyn Interactor>,
    who: &'static str,
}

#[async_trait]
impl Interactor for Labeled {
    async fn approve(&self, action: &str) -> Approval {
        self.inner
            .approve(&format!("[{} subagent] {action}", self.who))
            .await
    }

    async fn approve_this_time(&self, action: &str) -> Approval {
        self.inner
            .approve_this_time(&format!("[{} subagent] {action}", self.who))
            .await
    }

    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn refused(content: impl Into<String>) -> Finished {
    Finished {
        content: content.into(),
        failed: true,
        changes: Vec::new(),
        plan: None,
        delegated: None,
    }
}

impl Engine {
    /// Run a subagent to completion. Boxed because it is the same loop that
    /// calls it, one level down.
    pub(crate) fn delegate<'a>(
        &'a self,
        parent: &'a Run,
        id: &'a str,
        input: &'a Value,
    ) -> Pin<Box<dyn Future<Output = Finished> + Send + 'a>> {
        Box::pin(async move {
            if parent.ctx.cancel.is_cancelled() {
                return refused("Not run: the user interrupted.");
            }
            if !self.limits.delegation {
                return refused("subagents are turned off in settings. Do the work yourself.");
            }
            let Some(kind) = input["role"].as_str().and_then(Kind::parse) else {
                return refused("`role` must be one of explore, review or worker.");
            };
            let task = input["task"].as_str().unwrap_or_default().trim();
            if task.is_empty() {
                return refused("`task` is empty. Give the subagent its complete brief.");
            }
            let mode = parent.ctx.mode;
            if !kind.read_only() && !may_change(mode) {
                return refused(
                    "permission denied: this mode is read-only, so a worker cannot run.",
                );
            }
            let model = self.roles.get(kind.name());
            let mut limits = self.limits.clone();
            limits.max_steps = limits.subagent_max_steps;
            if let Some(model) = model {
                limits.context_tokens = model.context_tokens;
            }
            let engine = Engine {
                provider: model.map_or_else(|| self.provider.clone(), |m| m.provider.clone()),
                tools: self.tools.clone(),
                store: self.store.clone(),
                limits,
                retry_base: self.retry_base,
                roles: Default::default(),
                // The parent's recorder, shared through the context, covers it.
                checkpoints: None,
                home: self.home.clone(),
            };
            let run = Run {
                session: None,
                log: parent.log.clone(),
                agent: Some(Agent {
                    id: id.into(),
                    kind,
                }),
                changed_before: Vec::new(),
                // It follows the same instructions as its parent.
                folders: Mutex::new(parent.folders.lock().expect("folders").clone()),
                // The parent's brief says what the subagent is for.
                guidance: None,
                ctx: ToolContext {
                    mode: if kind.read_only() {
                        Mode::Plan
                    } else {
                        Mode::Build
                    },
                    interactor: Arc::new(Labeled {
                        inner: parent.ctx.interactor.clone(),
                        who: kind.name(),
                    }),
                    cancel: parent.ctx.cancel.child_token(),
                    session: Arc::new(parent.ctx.session.for_subagent()),
                    ..parent.ctx.clone()
                },
                follow_ups: FollowUps::default(),
                events: parent.events.clone(),
            };
            self.emit(
                parent,
                Event::AgentStarted {
                    id: id.into(),
                    role: kind.name().into(),
                    task: task.into(),
                },
            );
            let mut progress = Progress::default();
            let ended = engine.drive(&run, task, &mut progress).await;
            report(&parent.ctx, kind, ended, progress)
        })
    }
}

/// What the main agent is told. Facts from tool results are added here, so
/// they do not depend on the subagent mentioning them.
fn report(
    ctx: &ToolContext,
    kind: Kind,
    ended: Result<(Outcome, String), Stop>,
    progress: Progress,
) -> Finished {
    let (completed, how) = match ended {
        Ok((Outcome::Completed, _)) => (true, "completed".to_string()),
        Ok((_, why)) => (false, format!("did not finish: {why}")),
        Err(Stop::Cancelled) => (false, "was interrupted by the user".to_string()),
        Err(Stop::Failed(error)) => (false, format!("failed: {error}")),
    };
    let steps = progress.steps;
    let plural = if steps == 1 { "step" } else { "steps" };
    let spent = match progress.spent {
        // Not every provider counts.
        0 => String::new(),
        tokens => format!(", about {tokens} tokens used"),
    };
    let mut content = format!(
        "[{} subagent {how}. {steps} {plural}{spent}.]\n",
        kind.name()
    );
    if progress.reports.is_empty() {
        content.push_str("It gave no report.");
    } else {
        content.push_str(&progress.reports.join("\n\n"));
    }
    let evidence: Evidence = progress.evidence;
    if !evidence.changed.is_empty() {
        content.push_str(&format!("\n\n[{}]", evidence.summary()));
    }
    let saved = (content.chars().count() > MAX_OUTPUT_CHARS)
        .then(|| ctx.save_output(&content))
        .flatten();
    content = truncate(content, MAX_OUTPUT_CHARS);
    if let Some(path) = saved {
        content.push_str(&format!("\n[Full report saved to {}.]", path.display()));
    }
    Finished {
        content,
        failed: !completed,
        changes: Vec::new(),
        plan: None,
        delegated: Some(evidence),
    }
}
