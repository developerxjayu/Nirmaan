//! The execution loop: call the model, run its tools, observe, repeat, and
//! report only what actually happened.

mod context;
mod delegate;
mod instructions;
mod memory;
mod prompt;
mod undo;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use context::{Budget, Context, Trigger, HARNESS};
use delegate::Agent;
use futures_util::future::join_all;
use instructions::Folders;
use nirmaan_core::config::Limits;
use nirmaan_core::{Block, Event, Message, Mode, Outcome, PlanStep, Role, StepStatus, ToolSpec};
use nirmaan_providers::{OnText, Provider, ProviderError, Request, Response, StopReason};
use nirmaan_store::Store;
use nirmaan_tools::{Change, Registry, ToolContext, ToolError};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::Semaphore;

pub use context::report as context_report;
pub use delegate::{role_models, RoleModel, ROLES};
pub use instructions::NAMES as INSTRUCTION_FILES;
pub use memory::Remember;
pub use nirmaan_checkpoint::{
    Checkpoint, Checkpoints, Direction, FileChange, Kind, Plan, Report, Shadow,
};
pub use undo::{checkpoints, describe_plan, describe_report, note_undo, undo_status};

/// Messages typed while the agent is working.
pub type FollowUps = Arc<Mutex<VecDeque<String>>>;

/// How often an identical call with an identical result is tolerated.
const REPEAT_WARNING: u32 = 3;
const REPEAT_LIMIT: u32 = 5;
const ERROR_STREAK_LIMIT: u32 = 8;
/// Reads run together at most this many at a time.
const MAX_PARALLEL: usize = 8;

pub struct Engine {
    pub provider: Arc<dyn Provider>,
    pub tools: Arc<Registry>,
    pub store: Arc<Store>,
    pub limits: Limits,
    /// First backoff delay; doubles on each retry up to a minute.
    pub retry_base: Duration,
    /// Models for particular subagent roles; other roles use the main one.
    pub roles: HashMap<String, RoleModel>,
    /// Where each task's changes are saved for undo. `None` turns that off.
    pub checkpoints: Option<Checkpoints>,
    /// The folder holding the user's own instruction file, if there is one.
    pub home: Option<PathBuf>,
}

/// The built-in tools plus project memory.
pub fn tools(store: Arc<Store>) -> Registry {
    let mut registry = Registry::builtin();
    registry.add(Remember(store));
    registry
}

pub struct Task {
    pub session: String,
    pub prompt: String,
    /// How to go about this one task, such as what a command asks for. It is
    /// part of the system prompt, so it lasts through compaction.
    pub guidance: Option<String>,
    pub context: ToolContext,
    pub follow_ups: FollowUps,
    pub events: UnboundedSender<Event>,
}

/// One agent's run.
pub(crate) struct Run {
    /// Where the conversation is saved. A subagent's is not.
    session: Option<String>,
    /// Where the timeline is saved.
    log: Option<String>,
    /// Set when this run is a subagent's.
    agent: Option<Agent>,
    /// Files with uncommitted changes when the task began.
    changed_before: Vec<String>,
    /// Folders whose instruction files are in force.
    folders: Mutex<Folders>,
    guidance: Option<String>,
    ctx: ToolContext,
    follow_ups: FollowUps,
    events: UnboundedSender<Event>,
}

enum Stop {
    Cancelled,
    Failed(String),
}

/// Evidence gathered from tool results, independent of what the model claims.
#[derive(Default)]
struct Evidence {
    changed: BTreeSet<String>,
    /// The old names of renamed files.
    renamed_from: BTreeSet<String>,
    /// Files a command changed, found by comparing the project around it.
    by_commands: BTreeSet<String>,
    /// Commands run since the last file change, and whether each exited 0.
    checks: Vec<(String, bool)>,
    /// Commits, pushes and posts that succeeded.
    published: Vec<String>,
}

impl Evidence {
    fn unverified(&self) -> bool {
        !self.changed.is_empty() && !self.checks.iter().any(|(_, ok)| *ok)
    }

    /// Whether something that a build or test could cover was changed.
    fn changed_code(&self) -> bool {
        self.changed.iter().any(|path| {
            ![".md", ".txt", ".rst"]
                .iter()
                .any(|end| path.to_lowercase().ends_with(end))
        })
    }

    /// What happened, for the end of the run.
    fn summary(&self) -> String {
        let mut done = self.published.join(", ");
        let Some(first) = done.chars().next() else {
            return self.files();
        };
        done.replace_range(..first.len_utf8(), &first.to_uppercase().to_string());
        done.push('.');
        // A commit or a push is the news, even with no file to report.
        if self.changed.is_empty() && self.by_commands.is_empty() {
            return done;
        }
        format!("{} {done}", self.files())
    }

    fn files(&self) -> String {
        if self.changed.is_empty() {
            return match self.by_commands.is_empty() {
                true => "No files were changed.".into(),
                false => format!("Files changed by commands: {}.", listed(&self.by_commands)),
            };
        }
        let checks = if self.checks.is_empty() {
            "No build or test was run after the last change, so it is unverified.".into()
        } else {
            let list: Vec<String> = self
                .checks
                .iter()
                .map(|(c, ok)| format!("`{c}` {}", if *ok { "exited 0" } else { "failed" }))
                .collect();
            format!("After the last change: {}.", list.join(", "))
        };
        let also = match self.by_commands.is_empty() {
            true => String::new(),
            false => format!(" Commands also changed: {}.", listed(&self.by_commands)),
        };
        format!("Files changed: {}. {checks}{also}", listed(&self.changed))
    }
}

/// Names joined for a sentence, shortened when there are many.
fn listed(files: &BTreeSet<String>) -> String {
    const MOST: usize = 8;
    let mut text: Vec<&str> = files.iter().take(MOST).map(String::as_str).collect();
    let more = files.len().saturating_sub(MOST);
    let tail = format!("{more} more");
    if more > 0 {
        text.push(&tail);
    }
    text.join(", ")
}

/// Commands that only look. Running one proves nothing about a change.
fn only_looks(command: &str) -> bool {
    const LOOKING: &[&str] = &[
        "cat",
        "dir",
        "echo",
        "find",
        "grep",
        "head",
        "ls",
        "pwd",
        "rg",
        "tail",
        "type",
        "wc",
        "which",
        "Get-ChildItem",
        "Get-Content",
        "Select-String",
        "Write-Output",
    ];
    command
        .split(['&', ';', '|', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .all(|part| {
            let mut words = part.split_whitespace();
            match words.next().unwrap_or_default() {
                "git" => matches!(
                    words.next(),
                    Some("status" | "diff" | "log" | "branch" | "show")
                ),
                first => LOOKING.contains(&first),
            }
        })
}

/// The files with uncommitted changes, so the agent knows what was there before
/// it. A repository too slow to answer is left unsaid rather than waited for.
async fn uncommitted(ctx: &ToolContext) -> Vec<String> {
    let Some(root) = ctx.workspace.as_ref().map(|w| w.root().to_path_buf()) else {
        return Vec::new();
    };
    if !nirmaan_tools::git::repository(&root) {
        return Vec::new();
    }
    let asked = tokio::task::spawn_blocking(move || nirmaan_tools::git::uncommitted(&root));
    tokio::time::timeout(Duration::from_secs(5), asked)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

/// Whether the project has something that could check a change.
fn has_build(ctx: &ToolContext) -> bool {
    const MARKERS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "setup.py",
        "go.mod",
        "Makefile",
        "CMakeLists.txt",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
    ];
    ctx.workspace
        .as_ref()
        .is_some_and(|w| MARKERS.iter().any(|m| w.root().join(m).is_file()))
}

/// What a run has done so far, for reporting and for noticing lack of progress.
#[derive(Default)]
struct Progress {
    evidence: Evidence,
    plan: Vec<PlanStep>,
    error_streak: u32,
    /// Identical calls that returned identical results.
    repeats: HashMap<String, u32>,
    /// Identical changes, as when editing back and forth.
    changes: HashMap<String, u32>,
    steps: u32,
    /// Tokens the provider counted, in and out.
    spent: u64,
    /// Replies that ended a turn, which is what a subagent hands back.
    reports: Vec<String>,
}

struct Finished {
    content: String,
    failed: bool,
    changes: Vec<Change>,
    plan: Option<Vec<PlanStep>>,
    /// What a subagent's tools showed.
    delegated: Option<Evidence>,
}

type Call = (String, String, Value);

impl Engine {
    fn start(&self, task: Task) -> (Run, String) {
        let mut ctx = task.context;
        ctx.scratch = Some(self.store.outputs_dir(&task.session));
        let run = Run {
            session: Some(task.session.clone()),
            log: Some(task.session),
            agent: None,
            changed_before: Vec::new(),
            folders: Mutex::default(),
            guidance: task.guidance,
            ctx,
            follow_ups: task.follow_ups,
            events: task.events,
        };
        (run, task.prompt)
    }

    pub async fn run(&self, task: Task) -> Outcome {
        let (mut run, prompt) = self.start(task);
        if let (Some(checkpoints), Some(workspace), Some(session)) =
            (&self.checkpoints, &run.ctx.workspace, &run.session)
        {
            let recorder = checkpoints.recorder(workspace.root(), session, &prompt);
            run.ctx.checkpoint = Some(Arc::new(recorder));
        }
        run.changed_before = uncommitted(&run.ctx).await;
        let mut progress = Progress::default();
        let (outcome, reason) = match self.drive(&run, &prompt, &mut progress).await {
            Ok((outcome, reason)) => (outcome, reason),
            Err(Stop::Cancelled) => (Outcome::Cancelled, "Interrupted by you.".into()),
            Err(Stop::Failed(error)) => (Outcome::Failed, error),
        };
        self.keep_undo_point(&run, &mut progress.evidence).await;
        let summary = format!("{reason} {}", progress.evidence.summary())
            .trim()
            .to_string();
        self.emit(&run, Event::TaskFinished { outcome, summary });
        outcome
    }

    /// Save what the task changed as an undo point, and count what commands
    /// changed, which no tool reported.
    async fn keep_undo_point(&self, run: &Run, evidence: &mut Evidence) {
        let Some(recorder) = &run.ctx.checkpoint else {
            return;
        };
        let saved = recorder.finish().await;
        self.undo_notice(run).await;
        match saved {
            Ok(Some(checkpoint)) => {
                if let Some(workspace) = &run.ctx.workspace {
                    // Tools name files as the model wrote them.
                    let reported: BTreeSet<_> = evidence
                        .changed
                        .iter()
                        .chain(&evidence.renamed_from)
                        .filter_map(|path| workspace.resolve(path).ok())
                        .map(|resolved| resolved.path)
                        .collect();
                    evidence.by_commands = checkpoint
                        .files
                        .iter()
                        .filter(|f| !reported.contains(&workspace.root().join(&f.path)))
                        .map(|f| f.path.clone())
                        .collect();
                }
                let files = checkpoint.files.len();
                self.emit(run, Event::Checkpoint { files });
            }
            Ok(None) => {}
            Err(error) => self.status(run, &format!("Could not save an undo point: {error}.")),
        }
    }

    /// Say once if undo stopped working.
    async fn undo_notice(&self, run: &Run) {
        if let Some(recorder) = &run.ctx.checkpoint {
            if let Some(notice) = recorder.take_notice().await {
                self.status(run, &notice);
            }
        }
    }

    /// Compact a session now, without running a task. The prompt says what to
    /// keep and may be empty.
    pub async fn compact_session(&self, task: Task) -> Outcome {
        let (run, focus) = self.start(task);
        let (outcome, summary) = match self.compact_now(&run, &focus).await {
            Ok(Some((before, after))) => (
                Outcome::Completed,
                format!("Compacted the context: about {before} → {after} tokens."),
            ),
            Ok(None) => (Outcome::Completed, "Nothing to compact yet.".into()),
            Err(Stop::Cancelled) => (Outcome::Cancelled, "Interrupted by you.".into()),
            Err(Stop::Failed(error)) => (Outcome::Failed, error),
        };
        self.emit(&run, Event::TaskFinished { outcome, summary });
        outcome
    }

    async fn compact_now(&self, run: &Run, focus: &str) -> Result<Option<(usize, usize)>, Stop> {
        let mut context = self.load(run)?;
        let system = self.system(run);
        let tools = self.specs(run);
        let overhead = context::overhead(&system, &tools);
        self.compact(run, &mut context, overhead, Trigger::Manual(focus))
            .await
    }

    fn load(&self, run: &Run) -> Result<Context, Stop> {
        let context = match &run.session {
            Some(session) => Context::load(&self.store, session)
                .map_err(|e| Stop::Failed(format!("could not load the session: {e}")))?,
            None => Context::default(),
        };
        // A resumed session keeps the instructions of the folders it worked in.
        if let Some(workspace) = &run.ctx.workspace {
            context.recall(workspace, &mut run.folders.lock().expect("folders"));
        }
        Ok(context)
    }

    /// Whether the main agent may use subagents here.
    fn delegates(&self, ctx: &ToolContext) -> bool {
        self.limits.delegation && ctx.workspace.is_some()
    }

    /// The tools this run may use.
    fn specs(&self, run: &Run) -> Vec<ToolSpec> {
        let ctx = &run.ctx;
        let mut specs = self.tools.specs(ctx);
        if run.agent.is_some() {
            specs.retain(|s| !delegate::MAIN_ONLY.contains(&s.name.as_str()));
        } else if self.delegates(ctx) {
            specs.push(delegate::spec(ctx.mode));
        }
        specs
    }

    fn system(&self, run: &Run) -> String {
        let kind = run.agent.as_ref().map(|a| a.kind);
        let delegates = self.delegates(&run.ctx);
        let instructions = {
            let mut folders = run.folders.lock().expect("folders");
            let workspace = run.ctx.workspace.as_ref();
            let files = instructions::gather(self.home.as_deref(), workspace, &folders);
            let text = instructions::render(&files, &folders, self.limits.context_tokens);
            folders.mark_shown();
            text
        };
        let mut system = prompt::system(
            &run.ctx,
            &self.store,
            kind,
            delegates,
            &run.changed_before,
            &instructions,
        );
        if let Some(guidance) = &run.guidance {
            system.push_str(&format!("\nThis task:\n{guidance}\n"));
        }
        system
    }

    /// Note the folders a call works in. Returns those with instructions the
    /// model has not been given.
    fn work_in(&self, run: &Run, name: &str, input: &Value) -> Vec<String> {
        let Some(workspace) = &run.ctx.workspace else {
            return Vec::new();
        };
        let mut found: Vec<String> = instructions::paths_in(name, input)
            .iter()
            .flat_map(|path| instructions::covering(workspace, path))
            .collect();
        found.sort();
        found.dedup();
        let mut folders = run.folders.lock().expect("folders");
        folders.touch(&found);
        folders.unseen(&found).cloned().collect()
    }

    fn emit(&self, run: &Run, event: Event) {
        let event = match &run.agent {
            None => event,
            // A subagent's doings reach the user as activity under its call.
            Some(agent) => match agent.relay(event) {
                Some(event) => event,
                None => return,
            },
        };
        if let (Some(session), false) = (&run.log, matches!(event, Event::TextDelta { .. })) {
            // Losing a timeline entry must not stop the work.
            let _ = self.store.append_event(session, &event);
        }
        let _ = run.events.send(event);
    }

    fn record(&self, run: &Run, context: &mut Context, message: Message) -> Result<(), Stop> {
        let seq = match &run.session {
            Some(session) => Some(
                self.store
                    .append_message(session, &message)
                    .map_err(|e| Stop::Failed(format!("could not save the session: {e}")))?,
            ),
            None => None,
        };
        context.push(message, seq);
        Ok(())
    }

    /// Background processes that ended by themselves since the agent last heard.
    fn process_news(&self, run: &Run) -> Vec<Block> {
        if run.agent.is_some() {
            return Vec::new();
        }
        let ended = run.ctx.processes.ended_for_agent();
        ended
            .into_iter()
            .map(|p| {
                let news = format!(
                    "Background process {} (`{}`) {}.",
                    p.id,
                    p.command,
                    p.state.describe()
                );
                self.status(run, &news);
                Block::Text {
                    text: format!(
                        "{HARNESS} {news} Read its output with the process tool if it matters."
                    ),
                }
            })
            .collect()
    }

    fn take_follow_ups(&self, run: &Run) -> Vec<Block> {
        let queued: Vec<String> = run.follow_ups.lock().expect("queue").drain(..).collect();
        queued
            .into_iter()
            .map(|text| {
                self.emit(run, Event::FollowUpAccepted { text: text.clone() });
                Block::Text { text }
            })
            .collect()
    }

    async fn drive(
        &self,
        run: &Run,
        prompt: &str,
        progress: &mut Progress,
    ) -> Result<(Outcome, String), Stop> {
        let ctx = &run.ctx;
        let goal = ctx.mode == Mode::Goal;
        let acting = goal || ctx.mode == Mode::Build;
        let mut context = self.load(run)?;
        self.emit(
            run,
            Event::TaskStarted {
                prompt: prompt.into(),
            },
        );
        let mut opening = Message::user(prompt);
        opening.blocks.extend(self.process_news(run));
        self.record(run, &mut context, opening)?;

        let mut system = self.system(run);
        let tools = self.specs(run);
        let mut overhead = context::overhead(&system, &tools);
        let max_steps = if goal {
            self.limits.goal_max_steps
        } else {
            self.limits.max_steps
        };
        let started = Instant::now();
        let (mut continuations, mut reviews, mut empty) = (0, 0, 0);
        let (mut asked_about_plan, mut asked_to_check) = (false, false);

        loop {
            if ctx.cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let runtime = self.limits.max_runtime_secs;
            let limit = if max_steps > 0 && progress.steps >= max_steps {
                Some(format!("Stopped at the {max_steps}-step limit."))
            } else if runtime > 0 && started.elapsed().as_secs() >= runtime {
                Some(format!("Stopped at the {runtime}s runtime limit."))
            } else {
                None
            };
            if let Some(why) = limit {
                let report = self
                    .closing_report(run, &mut context, &system, &tools, overhead, &why)
                    .await?;
                progress.reports.extend(report);
                return Ok((Outcome::LimitReached, why));
            }
            self.compact(run, &mut context, overhead, Trigger::Auto)
                .await?;
            let response = self
                .turn(run, &mut context, &system, &tools, overhead)
                .await?;
            progress.steps += 1;
            progress.spent += response.input_tokens + response.output_tokens;
            let text = response.message.text();
            let calls = response.message.tool_uses();
            let silent = calls.is_empty()
                && text.trim().is_empty()
                && !matches!(response.stop, StopReason::Refusal | StopReason::MaxTokens);
            if !silent && !response.message.blocks.is_empty() {
                self.record(run, &mut context, response.message)?;
            }
            self.emit(
                run,
                Event::Usage {
                    input_tokens: response.input_tokens,
                    output_tokens: response.output_tokens,
                    context_tokens: context.tokens(overhead),
                    window: self.limits.context_tokens,
                },
            );
            if silent {
                // Nothing at all is not an answer.
                empty += 1;
                if empty > 1 {
                    return Ok((
                        Outcome::Failed,
                        "The model returned an empty reply twice.".into(),
                    ));
                }
                let nudge = format!(
                    "{HARNESS} Your reply was empty. Continue the task or give your final answer."
                );
                self.record(run, &mut context, Message::user(nudge))?;
                continue;
            }
            empty = 0;
            if !text.is_empty() {
                if calls.is_empty() {
                    progress.reports.push(text.clone());
                }
                self.emit(run, Event::Message { text });
            }

            if calls.is_empty() {
                if response.stop == StopReason::Refusal {
                    return Ok((Outcome::Failed, "The model declined the request.".into()));
                }
                let mut next = Vec::new();
                if response.stop == StopReason::MaxTokens && continuations < 2 {
                    continuations += 1;
                    next.push(format!("{HARNESS} Continue from where you stopped."));
                }
                let mut blocks = self.take_follow_ups(run);
                if next.is_empty() && blocks.is_empty() {
                    let unfinished: Vec<&str> = progress
                        .plan
                        .iter()
                        .filter(|s| s.status != StepStatus::Done)
                        .map(|s| s.title.as_str())
                        .collect();
                    // In goal mode, "done" is checked once, and again if nothing was run.
                    if goal && (reviews == 0 || (reviews == 1 && progress.evidence.unverified())) {
                        reviews += 1;
                        self.status(run, "Checking the result against the objective");
                        next.push(prompt::goal_review(progress.evidence.unverified()));
                    } else if acting && !asked_about_plan && !unfinished.is_empty() {
                        asked_about_plan = true;
                        self.status(run, "Plan steps are still open");
                        next.push(format!(
                            "{HARNESS} Your plan still has unfinished steps: {}. Finish them, or \
                             update the plan and say why they are not needed or what blocks them.",
                            unfinished.join("; ")
                        ));
                    } else if ctx.mode == Mode::Build
                        && self.limits.verify_changes
                        && !asked_to_check
                        && progress.evidence.checks.is_empty()
                        && progress.evidence.changed_code()
                        && has_build(ctx)
                    {
                        asked_to_check = true;
                        self.status(run, "Nothing was run to check the change");
                        next.push(format!(
                            "{HARNESS} You changed files and ran nothing to check them. Run the \
                             project's build or tests, or say why that is not possible."
                        ));
                    }
                }
                blocks.splice(0..0, next.into_iter().map(|text| Block::Text { text }));
                if blocks.is_empty() {
                    return Ok(match response.stop {
                        StopReason::MaxTokens => (
                            Outcome::LimitReached,
                            "The reply hit the output limit.".into(),
                        ),
                        _ => (Outcome::Completed, String::new()),
                    });
                }
                let message = Message {
                    role: Role::User,
                    blocks,
                };
                self.record(run, &mut context, message)?;
                continue;
            }

            continuations = 0;
            let (mut results, stalled) = self.run_calls(run, calls, progress).await;
            // Working in a new folder can bring its instructions into force.
            let fresh = run.folders.lock().expect("folders").fresh();
            if !fresh.is_empty() {
                system = self.system(run);
                overhead = context::overhead(&system, &tools);
                let places = format!("{}/", fresh.join("/, "));
                self.status(run, &format!("Loaded the instructions for {places}"));
                results.push(Block::Text {
                    text: format!(
                        "{HARNESS} The instruction files covering {places} are now part of your \
                         instructions. Check that your work there follows them."
                    ),
                });
            }
            // After an interrupt they stay queued for the user to decide.
            if !ctx.cancel.is_cancelled() {
                results.extend(self.process_news(run));
                results.extend(self.take_follow_ups(run));
            }
            let message = Message {
                role: Role::User,
                blocks: results,
            };
            self.record(run, &mut context, message)?;
            if ctx.cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            if stalled {
                return Ok((
                    Outcome::Stalled,
                    "Stopped: the same actions kept failing or repeating without progress.".into(),
                ));
            }
        }
    }

    /// Run one reply's tool calls. Reads run together; everything else runs
    /// alone and in order. Returns the results and whether progress stalled.
    async fn run_calls(
        &self,
        run: &Run,
        calls: Vec<Call>,
        progress: &mut Progress,
    ) -> (Vec<Block>, bool) {
        let mut results = Vec::new();
        let mut stalled = false;
        let slots = Semaphore::new(match self.limits.max_subagents {
            0 => Semaphore::MAX_PERMITS,
            most => most as usize,
        });
        let mut calls = calls.into_iter().peekable();
        while let Some(first) = calls.next() {
            let parallel = self.is_parallel(&first);
            let delegating = first.1 == delegate::NAME;
            // Subagents have their own limit on how many work at once.
            let most = if delegating { usize::MAX } else { MAX_PARALLEL };
            let mut group = vec![first];
            while parallel && group.len() < most {
                let next = |c: &Call| (c.1 == delegate::NAME) == delegating && self.is_parallel(c);
                match calls.next_if(next) {
                    Some(call) => group.push(call),
                    None => break,
                }
            }
            if run.ctx.cancel.is_cancelled() {
                results.extend(group.into_iter().map(|(id, ..)| Block::ToolResult {
                    id,
                    content: "Not run: the user interrupted.".into(),
                    is_error: true,
                }));
                continue;
            }
            for (id, name, input) in &group {
                self.emit(
                    run,
                    Event::ToolStarted {
                        id: id.clone(),
                        title: if name == delegate::NAME {
                            delegate::title(input)
                        } else {
                            self.tools.title(name, input)
                        },
                        detail: serde_json::to_string_pretty(input).unwrap_or_default(),
                    },
                );
            }
            let done = join_all(group.iter().map(|(id, name, input)| {
                let slots = &slots;
                async move {
                    let _slot = match delegating {
                        true => slots.acquire().await.ok(),
                        false => None,
                    };
                    self.run_call(run, id, name, input).await
                }
            }))
            .await;
            for ((id, name, input), finished) in group.into_iter().zip(done) {
                let (block, stuck) = self.note(run, progress, id, &name, &input, finished);
                stalled |= stuck;
                results.push(block);
            }
        }
        (results, stalled)
    }

    fn is_parallel(&self, call: &Call) -> bool {
        if call.1 == delegate::NAME {
            delegate::is_read_only(&call.2)
        } else {
            self.tools.is_parallel(&call.1)
        }
    }

    async fn run_call(&self, run: &Run, id: &str, name: &str, input: &Value) -> Finished {
        let clock = Instant::now();
        let refusal = run
            .agent
            .as_ref()
            .and_then(|agent| agent.refusal(name, self.tools.mutates(name)));
        // Nothing is changed in a folder before the model has its instructions.
        let may_change = matches!(run.ctx.mode, Mode::Build | Mode::Goal);
        let unread = match may_change && self.tools.mutates(name) {
            true => self.work_in(run, name, input),
            false => Vec::new(),
        };
        let outcome = if let Some(why) = refusal {
            Err(ToolError::Denied(why))
        } else if !unread.is_empty() {
            Err(ToolError::Failed(format!(
                "nothing was changed yet: {}/ has instructions you had not been given. They are \
                 now part of your instructions; make the change again, following them.",
                unread.join("/, ")
            )))
        } else if name == delegate::NAME {
            Ok(Err(self.delegate(run, id, input).await))
        } else {
            let done = self
                .tools
                .execute(name, input.clone(), &run.ctx)
                .await
                .map(Ok);
            self.work_in(run, name, input);
            done
        };
        self.undo_notice(run).await;
        let finished = match outcome {
            Ok(Ok(out)) => Finished {
                content: out.content,
                failed: out.failed,
                changes: out.changes,
                plan: out.plan,
                delegated: None,
            },
            Ok(Err(finished)) => finished,
            Err(error) => Finished {
                content: match error {
                    ToolError::Cancelled => "Interrupted by the user before finishing.".into(),
                    error => error.to_string(),
                },
                failed: true,
                changes: Vec::new(),
                plan: None,
                delegated: None,
            },
        };
        self.emit(
            run,
            Event::ToolFinished {
                id: id.into(),
                ok: !finished.failed,
                output: finished.content.clone(),
                elapsed_ms: clock.elapsed().as_millis() as u64,
            },
        );
        finished
    }

    /// Record what a call did. Returns its result and whether progress stalled.
    fn note(
        &self,
        run: &Run,
        progress: &mut Progress,
        id: String,
        name: &str,
        input: &Value,
        finished: Finished,
    ) -> (Block, bool) {
        let Finished {
            mut content,
            failed,
            changes,
            plan,
            delegated,
        } = finished;
        let signature = format!("{name}\u{0}{input}\u{0}{content}");
        let mut stalled = false;
        if let Some(theirs) = delegated {
            if theirs.changed.is_empty() {
                progress.evidence.checks.extend(theirs.checks);
            } else {
                // Their checks ran after their last change, so ours are stale.
                progress.evidence.changed.extend(theirs.changed);
                progress.evidence.renamed_from.extend(theirs.renamed_from);
                progress.evidence.checks = theirs.checks;
                progress.repeats.clear();
            }
        }
        if let Some(steps) = plan {
            progress.plan = steps.clone();
            self.emit(run, Event::PlanUpdated { steps });
        }
        if let Some(command) = input["command"].as_str() {
            // Starting something in the background checks nothing.
            if name == "run_command" && input["background"] != true && !only_looks(command) {
                progress.evidence.checks.push((command.into(), !failed));
            }
        }
        if !changes.is_empty() {
            progress.evidence.checks.clear();
            // A real change is progress, so earlier repeats no longer count.
            progress.repeats.clear();
        }
        for change in changes {
            progress.evidence.changed.insert(change.path.clone());
            let shown = match &change.from {
                Some(from) => {
                    progress.evidence.renamed_from.insert(from.clone());
                    format!("{from} → {}", change.path)
                }
                None => change.path.clone(),
            };
            let times = progress
                .changes
                .entry(format!("{shown}\u{0}{}", change.diff))
                .or_insert(0);
            *times += 1;
            if *times >= REPEAT_WARNING {
                content.push_str(&format!(
                    "\n\n{HARNESS} You have made this exact change to {shown} {times} times. You \
                     are going back and forth; stop and reconsider."
                ));
            }
            stalled |= *times >= REPEAT_LIMIT;
            self.emit(
                run,
                Event::FileChanged {
                    path: shown,
                    kind: change.kind.into(),
                    diff: change.diff,
                },
            );
        }
        if !failed {
            let done = context::published(name, input);
            progress.evidence.published.extend(done);
        }
        progress.error_streak = if failed { progress.error_streak + 1 } else { 0 };
        let seen = progress.repeats.entry(signature).or_insert(0);
        *seen += 1;
        if *seen >= REPEAT_WARNING {
            content.push_str(&format!(
                "\n\n{HARNESS} This exact call has returned this exact result several times. \
                 Change approach, or explain what is blocking you."
            ));
        }
        stalled |= *seen >= REPEAT_LIMIT || progress.error_streak >= ERROR_STREAK_LIMIT;
        let block = Block::ToolResult {
            id,
            content,
            is_error: failed,
        };
        (block, stalled)
    }

    /// At a limit, spend one more reply on where things stand instead of
    /// stopping silently.
    async fn closing_report(
        &self,
        run: &Run,
        context: &mut Context,
        system: &str,
        tools: &[nirmaan_core::ToolSpec],
        overhead: usize,
        why: &str,
    ) -> Result<Option<String>, Stop> {
        self.status(run, &format!("{why} Asking for a closing report."));
        let ask = format!(
            "{HARNESS} {why} No more tools will run. Report what is done, what you verified, what \
             remains and the next step."
        );
        self.record(run, context, Message::user(ask))?;
        let response = match self.turn(run, context, system, tools, overhead).await {
            Ok(response) => response,
            Err(Stop::Cancelled) => return Err(Stop::Cancelled),
            // The limit is the outcome either way.
            Err(Stop::Failed(_)) => return Ok(None),
        };
        let text = response.message.text();
        let refused: Vec<Block> = response
            .message
            .tool_uses()
            .into_iter()
            .map(|(id, ..)| Block::ToolResult {
                id,
                content: "Not run: the limit was reached.".into(),
                is_error: true,
            })
            .collect();
        if !response.message.blocks.is_empty() {
            self.record(run, context, response.message)?;
        }
        if !refused.is_empty() {
            let message = Message {
                role: Role::User,
                blocks: refused,
            };
            self.record(run, context, message)?;
        }
        if text.is_empty() {
            return Ok(None);
        }
        self.emit(run, Event::Message { text: text.clone() });
        Ok(Some(text))
    }

    fn status(&self, run: &Run, text: &str) {
        self.emit(run, Event::Status { text: text.into() });
    }

    /// The next reply, shrinking the context if the provider says it is too long.
    async fn turn(
        &self,
        run: &Run,
        context: &mut Context,
        system: &str,
        tools: &[nirmaan_core::ToolSpec],
        overhead: usize,
    ) -> Result<Response, Stop> {
        let budget = Budget::new(self.limits.context_tokens);
        let events = run.agent.is_none().then(|| run.events.clone());
        let on_text = move |text: &str| {
            if let Some(events) = &events {
                let _ = events.send(Event::TextDelta { text: text.into() });
            }
        };
        let mut shares = [0.7, 0.5, 0.35].into_iter();
        loop {
            let messages = context.messages();
            let raw = overhead + context::estimate(&messages);
            let request = Request {
                system,
                messages: &messages,
                tools,
                max_output_tokens: budget.reply(self.limits.max_output_tokens),
            };
            let error = match self.request(run, request, &on_text).await? {
                Ok(response) => {
                    context.observe(raw, response.input_tokens);
                    return Ok(response);
                }
                Err(error) => error,
            };
            let mut reduced = false;
            if matches!(error, ProviderError::ContextTooLong(_)) {
                for share in shares.by_ref() {
                    let trigger = Trigger::Overflow(share);
                    if self
                        .compact(run, context, overhead, trigger)
                        .await?
                        .is_some()
                    {
                        reduced = true;
                        break;
                    }
                }
            }
            if !reduced {
                return Err(Stop::Failed(error.to_string()));
            }
        }
    }

    /// One model request, retrying only failures that can heal.
    pub(crate) async fn request(
        &self,
        run: &Run,
        request: Request<'_>,
        on_text: OnText<'_>,
    ) -> Result<Result<Response, ProviderError>, Stop> {
        let mut attempt: u32 = 0;
        loop {
            let result = tokio::select! {
                _ = run.ctx.cancel.cancelled() => return Err(Stop::Cancelled),
                result = self.provider.complete(request, on_text) => result,
            };
            let error = match result {
                Ok(response) => return Ok(Ok(response)),
                Err(error) => error,
            };
            let limit = self.limits.max_retries;
            if !error.is_retryable() || (limit > 0 && attempt >= limit) {
                return Ok(Err(error));
            }
            attempt = attempt.saturating_add(1);
            let asked = match &error {
                ProviderError::RateLimited { retry_after, .. } => *retry_after,
                _ => None,
            };
            let backoff = self.retry_base * 2u32.pow((attempt - 1).min(6));
            let delay = asked.unwrap_or_else(|| backoff.min(Duration::from_secs(60)));
            self.emit(
                run,
                Event::Retry {
                    attempt,
                    delay_ms: delay.as_millis() as u64,
                    reason: error.to_string(),
                },
            );
            tokio::select! {
                _ = run.ctx.cancel.cancelled() => return Err(Stop::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}
