//! State, input handling and the running task.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nirmaan_agent::{
    context_report, role_models, tools, Checkpoint, Checkpoints, Direction, Engine, FollowUps,
    Report, Task,
};
use nirmaan_core::config::{config_dir, Config};
use nirmaan_core::secrets::Secrets;
use nirmaan_core::{Approval, Event, Interactor, Mode, Outcome, Question, StepStatus};
use nirmaan_permissions::Workspace;
use nirmaan_providers::{connect, ModelInfo};
use nirmaan_store::{SessionInfo, Store};
use nirmaan_tools::{CancellationToken, Processes, SessionState, ToolContext, Web};
use ratatui::crossterm::event::{
    Event as Term, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::commands::{
    self, Act, Choices, Menu, Overlay, Permission, APPROVALS, COMMANDS, ONCE_APPROVALS,
};

pub struct Options {
    pub config: Config,
    pub config_path: PathBuf,
    pub store: Arc<Store>,
    pub workspace: Option<Workspace>,
    pub resume: Option<String>,
    pub notice: Option<String>,
    /// Saved API keys.
    pub secrets: Arc<Secrets>,
}

/// How long the keyboard must be quiet before a new dialog takes keys.
const DIALOG_QUIET: Duration = Duration::from_millis(600);

/// Things that arrive from outside the keyboard.
pub enum Request {
    Approve(String, oneshot::Sender<Approval>),
    /// An approval that is never remembered.
    ApproveOnce(String, oneshot::Sender<Approval>),
    Ask(Question, oneshot::Sender<Option<Vec<String>>>),
    Models(String, Result<Vec<ModelInfo>, String>),
    /// Something that finished in the background to tell the user.
    Notice(String),
    /// A menu built in the background.
    Menu(Box<Menu>),
    /// A title and a unified diff to show.
    Diff(String, String),
    /// How an undo or redo went.
    Restored(Direction, Result<Box<(Checkpoint, Report)>, String>),
}

struct Bridge(UnboundedSender<Request>);

#[async_trait]
impl Interactor for Bridge {
    async fn approve(&self, action: &str) -> Approval {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Request::Approve(action.into(), tx));
        rx.await.unwrap_or(Approval::Deny)
    }
    async fn approve_this_time(&self, action: &str) -> Approval {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Request::ApproveOnce(action.into(), tx));
        rx.await.unwrap_or(Approval::Deny)
    }
    async fn ask(&self, question: Question) -> Option<Vec<String>> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Request::Ask(question, tx));
        rx.await.ok().flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Active,
    Done,
    Failed,
    Note,
}

pub struct Item {
    id: Option<String>,
    pub label: String,
    pub state: State,
    pub detail: String,
    pub open: bool,
    /// The detail is a diff, so its lines are coloured as one.
    pub diff: bool,
    /// Set when the item is a subagent.
    pub agent: Option<AgentView>,
}

/// What the subagent behind an item was asked and has done.
pub struct AgentView {
    pub role: String,
    pub task: String,
    pub actions: Vec<String>,
}

impl AgentView {
    pub fn count(&self) -> String {
        match self.actions.len() {
            1 => "1 action".into(),
            n => format!("{n} actions"),
        }
    }
}

pub struct Card {
    pub items: Vec<Item>,
    pub expanded: bool,
    pub started: Instant,
    /// Unknown for cards replayed from a saved session.
    pub elapsed: Option<Duration>,
    pub outcome: Option<Outcome>,
}

pub enum Entry {
    User(String),
    Assistant(String),
    Card(Card),
    Notice(String),
    Diff { title: String, text: String },
}

/// An expandable line: a card header, or one of its items.
pub type Target = (usize, Option<usize>);

pub struct Running {
    cancel: CancellationToken,
    handle: JoinHandle<Outcome>,
    /// A command such as `/review` is running, which changes nothing even if
    /// the chosen mode would.
    pub(crate) read_only: bool,
}

#[derive(Default)]
pub struct Sidebar {
    pub sessions: Vec<SessionInfo>,
    pub selected: usize,
    pub search: String,
}

pub struct App {
    pub config: Config,
    pub(crate) config_path: PathBuf,
    pub(crate) store: Arc<Store>,
    pub workspace: Option<Workspace>,
    pub(crate) session: Option<String>,
    pub entries: Vec<Entry>,
    pub input: Vec<char>,
    pub cursor: usize,
    history: Vec<String>,
    history_at: Option<usize>,
    pub overlays: Vec<Overlay>,
    pub sidebar: Option<Sidebar>,
    pub focus: Option<Target>,
    pub slash_selected: usize,
    slash_dismissed: bool,
    pub follow_ups: FollowUps,
    pub running: Option<Running>,
    /// An undo or redo is moving files.
    pub(crate) restoring: bool,
    /// Files in the undo point the running task saved.
    saved_point: Option<usize>,
    /// Approvals and file records for the open session.
    state: Arc<SessionState>,
    /// Background processes, which belong to no one session.
    pub processes: Arc<Processes>,
    pub(crate) secrets: Arc<Secrets>,
    /// Estimated tokens in the context and the budget they count against.
    pub usage: Option<(usize, usize)>,
    /// Set while a new dialog is still ignoring typing: when it last saw some.
    pub(crate) guard: Option<Instant>,
    /// Ticks the task has been finished without saying so.
    silent: u8,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    pub tick: u64,
    pub quit: bool,
    /// Streaming text of the current reply.
    pub live: String,
    /// A finished piece of text, not yet known to be the last one.
    held: Option<String>,
    /// Which expandable line is on each screen row, set while drawing.
    pub rows: Vec<(u16, Target)>,
    events: UnboundedSender<Event>,
    pub(crate) requests: UnboundedSender<Request>,
}

impl App {
    pub fn new(
        options: Options,
        events: UnboundedSender<Event>,
        requests: UnboundedSender<Request>,
    ) -> anyhow::Result<Self> {
        let mut app = Self {
            config: options.config,
            config_path: options.config_path,
            store: options.store,
            workspace: options.workspace,
            session: None,
            entries: Vec::new(),
            input: Vec::new(),
            cursor: 0,
            history: Vec::new(),
            history_at: None,
            overlays: Vec::new(),
            sidebar: None,
            focus: None,
            slash_selected: 0,
            slash_dismissed: false,
            follow_ups: FollowUps::default(),
            running: None,
            restoring: false,
            saved_point: None,
            state: Arc::default(),
            processes: Arc::default(),
            secrets: options.secrets,
            usage: None,
            guard: None,
            silent: 0,
            scroll: 0,
            tick: 0,
            quit: false,
            live: String::new(),
            held: None,
            rows: Vec::new(),
            events,
            requests,
        };
        if let Some(id) = options.resume {
            app.switch_session(&id);
        }
        if let Some(notice) = options.notice {
            app.notice(notice);
        }
        Ok(app)
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.entries.push(Entry::Notice(text.into()));
        self.scroll = 0;
    }

    pub(crate) fn report<T>(&mut self, result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.notice(format!("Error: {error:#}"));
                None
            }
        }
    }

    pub(crate) fn save_config(&mut self) {
        let result = self.config.save(&self.config_path);
        self.report(result);
    }

    // ---- sessions -------------------------------------------------------

    pub(crate) fn new_session(&mut self) {
        self.session = None;
        self.entries.clear();
        self.live.clear();
        self.focus = None;
        self.scroll = 0;
        self.usage = None;
        self.state = Arc::default();
    }

    pub(crate) fn switch_session(&mut self, id: &str) {
        let Some(Some(info)) = self.report(self.store.session(id)) else {
            self.notice("That session no longer exists.");
            return;
        };
        let Some(events) = self.report(self.store.events(id)) else {
            return;
        };
        self.new_session();
        self.session = Some(info.id);
        for event in events {
            self.apply_event(event, false);
        }
        // A run that never finished (crash, kill) must not look active.
        self.settle(Outcome::Cancelled);
        let here = self.workspace.as_ref().map(|w| w.root().to_string_lossy());
        if info.workspace.is_some() && info.workspace.as_deref() != here.as_deref() {
            let there = info.workspace.unwrap_or_default();
            self.notice(format!(
                "This session began in {there}. Tools act on the current workspace."
            ));
        }
    }

    pub(crate) fn current_session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn open_sidebar(&mut self) {
        let sessions = self.report(self.store.sessions("")).unwrap_or_default();
        self.sidebar = Some(Sidebar {
            sessions,
            ..Sidebar::default()
        });
    }

    fn refresh_sidebar(&mut self) {
        let Some(mut sidebar) = self.sidebar.take() else {
            return;
        };
        sidebar.sessions = self
            .report(self.store.sessions(&sidebar.search))
            .unwrap_or_default();
        sidebar.selected = sidebar
            .selected
            .min(sidebar.sessions.len().saturating_sub(1));
        self.sidebar = Some(sidebar);
    }

    // ---- running --------------------------------------------------------

    pub fn submit(&mut self, prompt: String) {
        if self.restoring {
            self.notice("Wait a moment: files are being restored.");
            return self.set_input(&prompt);
        }
        if let Some(running) = &self.running {
            if running.read_only {
                // It would be answered in the command's read-only mode.
                self.notice("This command only reads. Send your message when it is done.");
                return self.set_input(&prompt);
            }
            self.follow_ups.lock().expect("queue").push_back(prompt);
            return;
        }
        self.launch(prompt, false, None);
    }

    /// Start a task that a command describes, in the mode it needs.
    pub(crate) fn start_command(&mut self, typed: String, mode: Mode, guidance: String) {
        self.launch(typed, false, Some((mode, guidance)));
    }

    /// Compact the open session, keeping what `focus` describes.
    pub(crate) fn compact(&mut self, focus: String) {
        if self.session.is_none() {
            return self.notice("Nothing to compact yet.");
        }
        self.launch(focus, true, None);
    }

    /// Start the engine on a task, or on compacting the session.
    fn launch(&mut self, prompt: String, compact: bool, command: Option<(Mode, String)>) {
        let provider = self.config.active().and_then(|(provider, model)| {
            connect(provider, model, &self.secrets).map_err(anyhow::Error::from)
        });
        let Some(provider) = self.report(provider) else {
            if !compact {
                self.set_input(&prompt);
            }
            return;
        };
        if self.session.is_none() {
            let root = self.workspace.as_ref().map(|w| w.root().to_path_buf());
            self.session = self.report(self.store.create_session(root.as_deref()));
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let cancel = CancellationToken::new();
        let (roles, problems) = role_models(&self.config, &self.secrets);
        for problem in problems {
            self.notice(problem);
        }
        let engine = Engine {
            provider: Arc::from(provider),
            tools: Arc::new(tools(self.store.clone())),
            store: self.store.clone(),
            limits: self.config.active_limits(),
            retry_base: Duration::from_secs(1),
            roles,
            checkpoints: self.checkpoints(),
            home: Some(config_dir()),
        };
        let mut context = self.tool_context(cancel.clone());
        let chosen = context.mode;
        let guidance = command.map(|(mode, guidance)| {
            context.mode = mode;
            guidance
        });
        let read_only = context.mode != chosen;
        let task = Task {
            session,
            prompt,
            guidance,
            context,
            follow_ups: self.follow_ups.clone(),
            events: self.events.clone(),
        };
        self.scroll = 0;
        if compact {
            self.notice("Compacting the context…");
        }
        self.running = Some(Running {
            cancel,
            read_only,
            handle: tokio::spawn(async move {
                if compact {
                    engine.compact_session(task).await
                } else {
                    engine.run(task).await
                }
            }),
        });
    }

    /// The web service as currently configured.
    pub(crate) fn web(&self) -> Arc<Web> {
        Arc::new(Web::new(self.config.web.clone(), self.secrets.clone()))
    }

    /// Where undo points go, unless they are turned off.
    pub(crate) fn checkpoints(&self) -> Option<Checkpoints> {
        nirmaan_agent::checkpoints(&self.config)
    }

    fn tool_context(&self, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            workspace: self.workspace.clone(),
            mode: self.config.mode,
            profile: self.config.permissions,
            interactor: Arc::new(Bridge(self.requests.clone())),
            cancel,
            command_timeout: Duration::from_secs(self.config.limits.command_timeout_secs),
            secret_envs: self.config.secret_envs(),
            session: self.state.clone(),
            processes: self.processes.clone(),
            web: self.web(),
            scratch: None,
            checkpoint: None,
        }
    }

    pub(crate) fn show_subagents(&mut self) {
        let mut lines = Vec::new();
        for entry in &self.entries {
            let Entry::Card(card) = entry else { continue };
            for item in &card.items {
                let Some(agent) = &item.agent else { continue };
                let status = match item.state {
                    State::Active => "working",
                    State::Failed => "did not finish",
                    State::Done | State::Note => "done",
                };
                let task = agent.task.lines().next().unwrap_or_default();
                let now = match (item.state, agent.actions.last()) {
                    (State::Active, Some(last)) => format!(" · now: {last}"),
                    _ => String::new(),
                };
                lines.push(format!(
                    "{:<8}{status} · {}{now}\n        {task}",
                    agent.role,
                    agent.count()
                ));
            }
        }
        let limits = &self.config.limits;
        let mut text = if !limits.delegation {
            "Subagents are off. Turn them on in /agent-config.".to_string()
        } else {
            let unlimited = |n: u32| match n {
                0 => "unlimited".to_string(),
                n => n.to_string(),
            };
            format!(
                "Subagents are on: {} at once, {} steps each.",
                unlimited(limits.max_subagents),
                unlimited(limits.subagent_max_steps)
            )
        };
        for (role, model) in &self.config.agents {
            text.push_str(&format!("\n{role} uses {model}."));
        }
        if lines.is_empty() {
            text.push_str("\nNone has run in this session.");
        } else {
            text.push('\n');
            text.push_str(&lines.join("\n"));
            text.push_str("\nOpen the activity card (Ctrl+O) to read each report.");
        }
        self.notice(text);
    }

    pub(crate) fn show_context(&mut self) {
        let mut ctx = self.tool_context(CancellationToken::new());
        ctx.scratch = self.session.as_deref().map(|s| self.store.outputs_dir(s));
        let report = context_report(
            &self.store,
            &tools(self.store.clone()),
            &ctx,
            &self.config.active_limits(),
            self.session.as_deref(),
            Some(&config_dir()),
        );
        if let Some(report) = self.report(report) {
            self.notice(report);
        }
    }

    /// Put unsent follow-ups back in the input box, so none is lost or sent
    /// after a run that did not finish.
    fn return_queue(&mut self) {
        let mut parts: Vec<String> = self.follow_ups.lock().expect("queue").drain(..).collect();
        if parts.is_empty() {
            return;
        }
        if !self.input.is_empty() {
            parts.push(self.input.iter().collect());
        }
        self.set_input(&parts.join("\n"));
    }

    pub fn interrupt(&mut self) {
        if let Some(running) = &self.running {
            running.cancel.cancel();
        }
        // Dropping the reply senders answers "deny".
        self.overlays
            .retain(|o| !matches!(o, Overlay::Approval(..) | Overlay::Question(..)));
    }

    pub async fn shutdown(&mut self) {
        self.interrupt();
        if let Some(running) = self.running.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), running.handle).await;
        }
    }

    pub fn on_tick(&mut self) {
        self.tick += 1;
        for p in self.processes.ended_for_user() {
            self.notice(format!(
                "Background process {} {}: {}  (/processes shows its output)",
                p.id,
                p.state.describe(),
                p.command
            ));
        }
        // A crashed task sends no final event; do not wait for it forever.
        let dead = self
            .running
            .as_ref()
            .is_some_and(|r| r.handle.is_finished());
        self.silent = if dead { self.silent + 1 } else { 0 };
        if self.silent >= 20 {
            self.silent = 0;
            self.running = None;
            self.settle(Outcome::Failed);
            self.return_queue();
            self.notice("The task stopped unexpectedly. Your session is saved.");
        }
    }

    /// Whether an open dialog should ignore `key` as leftover typing.
    pub(crate) fn guarded(&mut self, key: KeyCode) -> bool {
        match self.guard {
            Some(since) if key != KeyCode::Esc && since.elapsed() < DIALOG_QUIET => {
                self.guard = Some(Instant::now());
                true
            }
            _ => {
                self.guard = None;
                false
            }
        }
    }

    pub fn apply(&mut self, event: Event) {
        self.apply_event(event, true);
    }

    fn card(&mut self) -> Option<&mut Card> {
        self.entries.iter_mut().rev().find_map(|e| match e {
            Entry::Card(card) => Some(card),
            _ => None,
        })
    }

    fn item(&mut self, label: String, state: State, detail: String, id: Option<String>) {
        if let Some(card) = self.card() {
            card.items.push(Item {
                id,
                label,
                state,
                detail,
                open: false,
                diff: false,
                agent: None,
            });
        }
    }

    /// The most recent item made by the call `id`.
    fn item_for(&mut self, id: &str) -> Option<&mut Item> {
        self.card().and_then(|c| {
            c.items
                .iter_mut()
                .rev()
                .find(|i| i.id.as_deref() == Some(id))
        })
    }

    /// Text followed by more work was a progress note, not the answer.
    fn demote_held(&mut self) {
        if let Some(text) = self.held.take() {
            let first = text.lines().next().unwrap_or("").to_string();
            self.item(first, State::Note, text, None);
        }
    }

    /// Close the open card and show the held answer.
    fn settle(&mut self, outcome: Outcome) {
        let held = self.held.take();
        self.live.clear();
        if let Some(card) = self.card() {
            if card.outcome.is_none() {
                card.outcome = Some(outcome);
                card.elapsed = card.elapsed.or(Some(card.started.elapsed()));
                for item in &mut card.items {
                    if item.state == State::Active {
                        item.state = State::Failed;
                    }
                }
            }
        }
        if let Some(text) = held {
            self.entries.push(Entry::Assistant(text));
        }
    }

    fn apply_event(&mut self, event: Event, live: bool) {
        match event {
            Event::TaskStarted { prompt } => {
                self.settle(Outcome::Cancelled);
                self.entries.push(Entry::User(prompt));
                self.entries.push(Entry::Card(Card {
                    items: Vec::new(),
                    expanded: false,
                    started: Instant::now(),
                    elapsed: None,
                    outcome: None,
                }));
            }
            Event::TextDelta { text } => self.live.push_str(&text),
            Event::Message { text } => {
                self.demote_held();
                self.live.clear();
                self.held = Some(text);
            }
            Event::Status { text } => {
                self.demote_held();
                self.item(text, State::Note, String::new(), None);
            }
            Event::ToolStarted { id, title, detail } => {
                self.demote_held();
                self.item(title, State::Active, detail, Some(id));
            }
            Event::ToolFinished {
                id,
                ok,
                output,
                elapsed_ms,
            } => {
                if let Some(item) = self.item_for(&id) {
                    item.state = if ok { State::Done } else { State::Failed };
                    let seconds = elapsed_ms as f64 / 1000.0;
                    item.detail = match &item.agent {
                        // The report matters most, so it comes before the log.
                        Some(agent) => format!(
                            "Task: {}\nReport ({seconds:.1}s):\n{output}\nActions:\n{}",
                            agent.task,
                            agent.actions.join("\n")
                        ),
                        None => format!("{}\nResult ({seconds:.1}s):\n{output}", item.detail),
                    };
                }
            }
            Event::AgentStarted { id, role, task } => {
                if let Some(item) = self.item_for(&id) {
                    item.detail = format!("Task: {task}\nActions:");
                    item.agent = Some(AgentView {
                        role,
                        task,
                        actions: Vec::new(),
                    });
                }
            }
            Event::AgentActivity { id, text } => {
                if let Some(item) = self.item_for(&id) {
                    if let Some(agent) = &mut item.agent {
                        item.detail.push_str(&format!("\n{text}"));
                        agent.actions.push(text);
                    }
                }
            }
            Event::FileChanged { path, kind, diff } => {
                let mut kind = kind;
                if let Some(first) = kind.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                self.item(format!("{kind} {path}"), State::Done, diff, None);
                if let Some(item) = self.card().and_then(|c| c.items.last_mut()) {
                    item.diff = true;
                }
            }
            Event::PlanUpdated { steps } => {
                let done = steps
                    .iter()
                    .filter(|s| s.status == StepStatus::Done)
                    .count();
                let detail: Vec<String> = steps
                    .iter()
                    .map(|s| {
                        let mark = match s.status {
                            StepStatus::Done => "[x]",
                            StepStatus::InProgress => "[>]",
                            StepStatus::Pending => "[ ]",
                        };
                        format!("{mark} {}", s.title)
                    })
                    .collect();
                self.item(
                    format!("Plan: {done}/{} done", steps.len()),
                    State::Note,
                    detail.join("\n"),
                    None,
                );
            }
            Event::Retry {
                attempt,
                delay_ms,
                reason,
            } => {
                self.live.clear();
                self.item(
                    format!("Retry {attempt} in {}s: {reason}", delay_ms.div_ceil(1000)),
                    State::Note,
                    reason,
                    None,
                );
            }
            Event::Compacted {
                before_tokens,
                after_tokens,
            } => self.item(
                format!("Compacted context: ~{before_tokens} → ~{after_tokens} tokens"),
                State::Note,
                String::new(),
                None,
            ),
            Event::Usage {
                context_tokens,
                window,
                ..
            } => self.usage = Some((context_tokens, window)),
            Event::Checkpoint { files } => {
                if live {
                    self.saved_point = Some(files);
                }
            }
            Event::FollowUpAccepted { text } => {
                self.demote_held();
                self.item(format!("Your follow-up: {text}"), State::Note, text, None);
            }
            Event::TaskFinished { outcome, summary } => {
                if !live {
                    // Replayed cards have no timing.
                    if let Some(card) = self.card() {
                        card.outcome = Some(outcome);
                    }
                }
                self.settle(outcome);
                self.notice(summary);
                if self.saved_point.take().is_some() {
                    self.notice("/diff shows the changes · /undo takes them back");
                }
                if live {
                    self.running = None;
                    self.overlays
                        .retain(|o| !matches!(o, Overlay::Approval(..) | Overlay::Question(..)));
                    // A follow-up that arrived too late becomes the next task.
                    if outcome == Outcome::Completed {
                        let next = self.follow_ups.lock().expect("queue").pop_front();
                        if let Some(next) = next {
                            self.submit(next);
                        }
                    } else {
                        self.return_queue();
                    }
                }
            }
        }
    }

    fn ask_approval(&mut self, action: String, reply: oneshot::Sender<Approval>, choices: Choices) {
        self.guard = Some(Instant::now());
        self.overlays.push(Overlay::Approval(Permission {
            action,
            reply: Some(reply),
            selected: 0,
            choices,
            scroll: Default::default(),
            page: Default::default(),
        }));
    }

    pub fn on_request(&mut self, request: Request) {
        match request {
            Request::Approve(action, reply) => self.ask_approval(action, reply, &APPROVALS),
            Request::ApproveOnce(action, reply) => {
                self.ask_approval(action, reply, &ONCE_APPROVALS)
            }
            Request::Notice(text) => self.notice(text),
            Request::Menu(menu) => {
                // Not over a question the agent is waiting on.
                if self.running.is_none() && self.overlays.is_empty() {
                    self.overlays.push(Overlay::Menu(*menu));
                }
            }
            Request::Diff(title, text) => {
                self.scroll = 0;
                self.entries.push(Entry::Diff { title, text });
            }
            Request::Restored(direction, done) => self.restored(direction, done),
            Request::Ask(question, reply) => {
                self.guard = Some(Instant::now());
                self.overlays
                    .push(Overlay::Question(commands::Ask::new(question, reply)));
            }
            Request::Models(provider, Ok(models)) => {
                self.overlays
                    .push(Overlay::Menu(commands::discovered(&provider, models)));
            }
            Request::Models(provider, Err(error)) => {
                self.notice(format!("Could not list models from {provider}: {error}"));
            }
        }
    }

    // ---- input ----------------------------------------------------------

    pub fn on_terminal(&mut self, event: Term) {
        match event {
            Term::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            Term::Paste(text) => {
                for c in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
                    self.insert(c);
                }
            }
            Term::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.wheel(true),
                MouseEventKind::ScrollDown => self.wheel(false),
                MouseEventKind::Down(MouseButton::Left) => {
                    let hit = self.rows.iter().find(|(row, _)| *row == mouse.row);
                    if let (true, Some(&(_, target))) = (self.overlays.is_empty(), hit) {
                        self.toggle(target);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    pub fn toggle(&mut self, (entry, item): Target) {
        if let Some(Entry::Card(card)) = self.entries.get_mut(entry) {
            match item {
                None => card.expanded = !card.expanded,
                Some(i) => {
                    if let Some(item) = card.items.get_mut(i) {
                        item.open = !item.open;
                    }
                }
            }
        }
    }

    fn targets(&self) -> Vec<Target> {
        let mut out = Vec::new();
        for (e, entry) in self.entries.iter().enumerate() {
            if let Entry::Card(card) = entry {
                out.push((e, None));
                if card.expanded {
                    out.extend((0..card.items.len()).map(|i| (e, Some(i))));
                }
            }
        }
        out
    }

    /// The commands matching what is typed, while the popup is open.
    pub fn slash_matches(&self) -> Vec<(&'static str, &'static str)> {
        let typed: String = self.input.iter().collect();
        if self.slash_dismissed || !typed.starts_with('/') || typed.contains(char::is_whitespace) {
            return Vec::new();
        }
        let mut matches: Vec<_> = COMMANDS
            .iter()
            .copied()
            .filter(|(name, _)| name.starts_with(&typed))
            .collect();
        // A fully typed name wins: `/mode` must not run `/model`.
        matches.sort_by_key(|(name, _)| *name != typed);
        matches
    }

    pub(crate) fn set_input(&mut self, text: &str) {
        self.input = text.chars().collect();
        self.cursor = self.input.len();
    }

    fn insert(&mut self, c: char) {
        match self.overlays.last_mut() {
            Some(Overlay::Prompt(prompt)) => {
                if !c.is_control() {
                    prompt.value.push(c);
                }
            }
            Some(_) => {}
            None => {
                self.input.insert(self.cursor, c);
                self.cursor += 1;
                self.slash_selected = 0;
                self.slash_dismissed = false;
                self.focus = None;
            }
        }
    }

    /// The wheel moves a long permission request if one is up, else the chat.
    fn wheel(&mut self, up: bool) {
        let step = |at: usize| {
            if up {
                at.saturating_sub(3)
            } else {
                at.saturating_add(3)
            }
        };
        match self.overlays.last() {
            Some(Overlay::Approval(ask)) => ask.scroll.set(step(ask.scroll.get())),
            // The chat counts lines from the bottom.
            _ if up => self.scroll += 3,
            _ => self.scroll = self.scroll.saturating_sub(3),
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            if self.running.is_some() {
                self.interrupt();
            } else if !self.overlays.is_empty() {
                self.overlays.pop();
            } else if !self.input.is_empty() {
                self.set_input("");
            } else {
                self.quit = true;
            }
            return;
        }
        if !self.overlays.is_empty() {
            commands::overlay_key(self, key);
            return;
        }
        if self.sidebar.is_some() {
            self.sidebar_key(key, ctrl);
            return;
        }
        if let Some(focus) = self.focus {
            let targets = self.targets();
            let at = targets.iter().position(|t| *t == focus).unwrap_or(0);
            match key.code {
                KeyCode::Up => self.focus = targets.get(at.saturating_sub(1)).copied(),
                KeyCode::Down => {
                    self.focus = targets
                        .get((at + 1).min(targets.len().saturating_sub(1)))
                        .copied()
                }
                KeyCode::Enter | KeyCode::Char(' ') => self.toggle(focus),
                _ => self.focus = None,
            }
            return;
        }
        match key.code {
            KeyCode::Char('b') if ctrl => return self.open_sidebar(),
            KeyCode::Char('o') if ctrl => {
                let latest = self
                    .entries
                    .iter()
                    .rposition(|e| matches!(e, Entry::Card(_)));
                if let Some(entry) = latest {
                    self.toggle((entry, None));
                }
                return;
            }
            KeyCode::Char('x') if ctrl => {
                self.follow_ups.lock().expect("queue").pop_back();
                return;
            }
            KeyCode::PageUp => return self.scroll += 10,
            KeyCode::PageDown => return self.scroll = self.scroll.saturating_sub(10),
            _ => {}
        }

        let matches = self.slash_matches();
        if !matches.is_empty() {
            let selected = self.slash_selected.min(matches.len() - 1);
            match key.code {
                KeyCode::Up => {
                    return self.slash_selected =
                        selected.checked_sub(1).unwrap_or(matches.len() - 1)
                }
                KeyCode::Down => return self.slash_selected = (selected + 1) % matches.len(),
                KeyCode::Tab => return self.set_input(matches[selected].0),
                KeyCode::Esc => return self.slash_dismissed = true,
                KeyCode::Enter => {
                    let name = matches[selected].0;
                    self.set_input("");
                    return commands::run(self, name);
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Esc => self.interrupt(),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => self.insert('\n'),
            KeyCode::Char('j') if ctrl => self.insert('\n'),
            KeyCode::Enter => {
                let text: String = self.input.iter().collect::<String>().trim().to_string();
                if text.is_empty() {
                    return;
                }
                self.history.push(text.clone());
                self.history_at = None;
                self.set_input("");
                match text.strip_prefix('/') {
                    Some(_) => commands::run(self, &text),
                    None => self.submit(text),
                }
            }
            KeyCode::Tab if self.input.is_empty() => self.focus = self.targets().last().copied(),
            KeyCode::Left if self.input.is_empty() => self.open_sidebar(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.input.len(),
            KeyCode::Char('u') if ctrl => self.set_input(""),
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.input.remove(self.cursor);
                self.slash_dismissed = false;
            }
            KeyCode::Delete if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
            }
            KeyCode::Up if !self.history.is_empty() => {
                let at = self
                    .history_at
                    .unwrap_or(self.history.len())
                    .saturating_sub(1);
                self.history_at = Some(at);
                let text = self.history[at].clone();
                self.set_input(&text);
                self.slash_dismissed = true;
            }
            KeyCode::Down => {
                if let Some(at) = self.history_at {
                    self.history_at = (at + 1 < self.history.len()).then_some(at + 1);
                    let text = self
                        .history_at
                        .map(|a| self.history[a].clone())
                        .unwrap_or_default();
                    self.set_input(&text);
                }
            }
            KeyCode::Char(c) if !ctrl => self.insert(c),
            _ => {}
        }
    }

    fn sidebar_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(sidebar) = self.sidebar.as_mut() else {
            return;
        };
        let chosen = sidebar.sessions.get(sidebar.selected).cloned();
        match key.code {
            KeyCode::Esc | KeyCode::Right => self.sidebar = None,
            KeyCode::Char('b') if ctrl => self.sidebar = None,
            KeyCode::Up => sidebar.selected = sidebar.selected.saturating_sub(1),
            KeyCode::Down => {
                sidebar.selected =
                    (sidebar.selected + 1).min(sidebar.sessions.len().saturating_sub(1))
            }
            KeyCode::Enter => {
                if let Some(info) = chosen {
                    if self.running.is_some() {
                        self.notice("Interrupt the current task before switching sessions.");
                    } else {
                        self.switch_session(&info.id);
                    }
                    self.sidebar = None;
                }
            }
            KeyCode::Delete => {
                if let Some(info) = chosen {
                    self.overlays.push(Overlay::Menu(Menu::confirm(
                        format!("Delete session “{}”? This cannot be undone.", info.title),
                        "Delete",
                        Act::DeleteSession(info.id),
                    )));
                }
            }
            KeyCode::Char('r') if ctrl => {
                if let Some(info) = chosen {
                    self.overlays
                        .push(commands::rename_prompt(info.id, info.title));
                }
            }
            KeyCode::Char('n') if ctrl => {
                self.sidebar = None;
                commands::run(self, "/new");
            }
            KeyCode::Backspace => {
                sidebar.search.pop();
                self.refresh_sidebar();
            }
            KeyCode::Char(c) if !ctrl => {
                sidebar.search.push(c);
                self.refresh_sidebar();
            }
            _ => {}
        }
    }

    pub(crate) fn delete_session(&mut self, id: &str) {
        if self.running.is_some() && self.session.as_deref() == Some(id) {
            self.notice("Interrupt the current task before deleting its session.");
            return;
        }
        if self.report(self.store.delete(id)).is_some() {
            if self.session.as_deref() == Some(id) {
                self.new_session();
            }
            self.refresh_sidebar();
        }
    }

    pub(crate) fn after_rename(&mut self) {
        self.refresh_sidebar();
    }

    pub(crate) fn reset_grants(&mut self) {
        self.state.approvals.lock().expect("approvals").clear();
    }
}
