//! Slash commands, menus, prompts and the two dialogs the engine can open.

use std::cell::Cell;
use std::time::Instant;

use nirmaan_agent::Direction;
use nirmaan_core::config::{ModelConfig, ProviderConfig, ProviderKind, Service, ThinkingStyle};
use nirmaan_core::{Approval, Mode, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_providers::{connect, ModelInfo};
use nirmaan_tools::process::{self, State};
use nirmaan_tools::CancellationToken;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use tokio::sync::oneshot;

use crate::app::{App, Request};
use crate::providers::{self, Manage};
use crate::web::{self, KeyTarget};

pub const COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show commands and keys"),
    ("/model", "Choose a model, or add models and providers"),
    ("/mode", "Change how the agent works"),
    ("/permissions", "Choose what needs your approval"),
    ("/sessions", "Browse previous sessions"),
    ("/session", "New, rename, delete, clear or export"),
    ("/new", "Start a new session"),
    ("/workspace", "Select the project directory"),
    ("/init", "Write or improve AGENTS.md for this project"),
    ("/plan", "Plan a task without changing anything"),
    ("/review", "Review uncommitted changes, a branch or a PR"),
    ("/undo", "Take back what the last task changed"),
    ("/redo", "Put undone changes back"),
    ("/diff", "Show what the last task changed"),
    (
        "/git",
        "Branch, commits and GitHub; /git diff for uncommitted",
    ),
    ("/memory", "Inspect and delete project notes"),
    ("/context", "Show where the context window goes"),
    ("/compact", "Summarise older turns now; add what to keep"),
    ("/subagents", "See what subagents did and their limits"),
    ("/processes", "Background processes: output, stop, restart"),
    ("/agent-config", "Limits, timeouts and animation"),
    (
        "/web-search",
        "Web search and page reading: keys, services, tests",
    ),
    ("/queue", "Remove queued follow-up messages"),
    ("/export", "Save this session as Markdown"),
    ("/clear", "Clear this session's history"),
    ("/doctor", "Check the setup"),
    ("/update", "Check for a newer release and how to update"),
    ("/quit", "Leave Nirmaan"),
    ("/exit", "Leave Nirmaan"),
];

/// What choosing a menu entry does.
#[derive(Clone)]
pub enum Act {
    Cancel,
    Mode(Mode),
    Profile(Profile),
    ConfirmUnrestricted,
    Model(String),
    Level(String, Option<String>),
    AddModel,
    ModelSource(String),
    Discover(String),
    TypeModel(String),
    NewModel(String, String, Option<usize>),
    Thinking(String, String, Option<usize>, ThinkingStyle),
    AddProvider,
    ProviderKind(String, ProviderKind),
    Manage(Manage),
    NewSession,
    AllSessions,
    Rename,
    DeleteCurrent,
    DeleteSession(String),
    Clear,
    ConfirmClear,
    Export,
    Note(i64, String),
    DeleteNote(i64),
    Unqueue(usize),
    Limit(usize),
    Verify,
    Motion,
    Delegation,
    Process(u32),
    ProcessOutput(u32),
    ProcessStop(u32),
    ProcessRestart(u32),
    Restore(Direction, String),
    WebToggle,
    WebSearchChoice,
    WebFetchMethod,
    WebResults,
    WebService(Service),
    WebEnable(Service),
    WebUrl(Service),
    WebEnv(Service),
    WebDeep,
    WebTest(Option<Service>),
    KeyList,
    Key(KeyTarget),
    KeyEdit(KeyTarget),
    KeyRemove(KeyTarget),
    ConfirmKeyRemove(KeyTarget),
}

/// A menu that shows settings, rebuilt from them after a change.
#[derive(Clone)]
pub enum Page {
    Config,
    Web,
    Service(Service),
    Keys,
    Key(KeyTarget),
    Providers,
    Provider(String),
    Model(String),
}

pub struct Menu {
    pub title: String,
    pub items: Vec<(String, String, Act)>,
    pub selected: usize,
    pub filter: String,
    page: Option<Page>,
}

impl Menu {
    pub(crate) fn new(title: impl Into<String>, items: Vec<(String, String, Act)>) -> Self {
        Self {
            title: title.into(),
            items,
            selected: 0,
            filter: String::new(),
            page: None,
        }
    }

    pub(crate) fn page(
        title: impl Into<String>,
        items: Vec<(String, String, Act)>,
        page: Page,
    ) -> Self {
        Self {
            page: Some(page),
            ..Self::new(title, items)
        }
    }

    /// "No" comes first, so Enter alone never destroys anything.
    pub fn confirm(title: String, yes: &str, act: Act) -> Self {
        Self::new(
            title,
            vec![
                ("Cancel".into(), String::new(), Act::Cancel),
                (yes.into(), String::new(), act),
            ],
        )
    }

    pub fn visible(&self) -> Vec<&(String, String, Act)> {
        let needle = self.filter.to_lowercase();
        self.items
            .iter()
            .filter(|(label, help, _)| {
                label.to_lowercase().contains(&needle) || help.to_lowercase().contains(&needle)
            })
            .collect()
    }
}

#[derive(Clone)]
pub enum Field {
    Rename(String),
    Workspace,
    Limit(usize),
    ModelId(String),
    ProviderName,
    ProviderUrl(ProviderConfig),
    ProviderEnv(ProviderConfig),
    ApiKey(KeyTarget),
    /// The key asked for while adding a provider; its models come next.
    NewProviderKey(String, KeyTarget),
    WebResults,
    WebUrl(Service),
    WebEnv(Service),
    EditUrl(String),
    EditKeyVariable(String),
    EditWindow(String),
}

pub struct Prompt {
    pub title: String,
    pub value: String,
    field: Field,
}

impl Prompt {
    /// Whether what is typed must not appear on screen.
    pub fn secret(&self) -> bool {
        matches!(self.field, Field::ApiKey(_) | Field::NewProviderKey(..))
    }
}

pub struct Ask {
    pub question: Question,
    pub selected: usize,
    pub checked: Vec<bool>,
    pub typed: String,
    reply: Option<oneshot::Sender<Option<Vec<String>>>>,
}

impl Ask {
    pub fn new(question: Question, reply: oneshot::Sender<Option<Vec<String>>>) -> Self {
        Self {
            checked: vec![false; question.options.len()],
            question,
            selected: 0,
            typed: String::new(),
            reply: Some(reply),
        }
    }
}

pub const APPROVALS: [(&str, Approval); 3] = [
    ("Allow once", Approval::Once),
    ("Allow for this session", Approval::Session),
    ("Deny", Approval::Deny),
];
/// For what is asked about every time.
pub const ONCE_APPROVALS: [(&str, Approval); 2] =
    [("Allow", Approval::Once), ("Deny", Approval::Deny)];
pub type Choices = &'static [(&'static str, Approval)];

pub enum Overlay {
    Menu(Menu),
    Prompt(Prompt),
    Approval(Permission),
    Question(Ask),
}

/// A request for permission waiting for an answer.
pub struct Permission {
    pub action: String,
    pub reply: Option<oneshot::Sender<Approval>>,
    pub selected: usize,
    pub choices: Choices,
    /// The first line of a long `action` on screen, and how many lines the
    /// screen had room for. Both are settled when it is drawn.
    pub scroll: Cell<usize>,
    pub page: Cell<usize>,
}

pub(crate) fn prompt(title: impl Into<String>, value: impl Into<String>, field: Field) -> Overlay {
    Overlay::Prompt(Prompt {
        title: title.into(),
        value: value.into(),
        field,
    })
}

pub fn rename_prompt(id: String, title: String) -> Overlay {
    prompt("Rename session", title, Field::Rename(id))
}

pub fn discovered(provider: &str, models: Vec<ModelInfo>) -> Menu {
    let items = models
        .into_iter()
        .map(|model| {
            let window = model
                .context_window
                .map_or(String::new(), |w| format!("{}k context", w / 1000));
            let act = Act::NewModel(provider.into(), model.id.clone(), model.context_window);
            (model.id, window, act)
        })
        .collect();
    Menu::new(format!("Models from {provider} (type to filter)"), items)
}

const LIMITS: [&str; 8] = [
    "Max agent steps (build)",
    "Max agent steps (goal)",
    "Max retries",
    "Max runtime (seconds)",
    "Command timeout (seconds)",
    "Context budget (tokens)",
    "Subagents at once",
    "Subagent max steps",
];

fn limit(app: &mut App, index: usize, set: Option<u64>) -> u64 {
    let l = &mut app.config.limits;
    macro_rules! field {
        ($f:expr) => {{
            if let Some(v) = set {
                // Too large means as large as possible, never 0 (unlimited).
                $f = v.try_into().unwrap_or(!0);
            }
            $f as u64
        }};
    }
    match index {
        0 => field!(l.max_steps),
        1 => field!(l.goal_max_steps),
        2 => field!(l.max_retries),
        3 => field!(l.max_runtime_secs),
        4 => field!(l.command_timeout_secs),
        5 => field!(l.context_tokens),
        6 => field!(l.max_subagents),
        _ => field!(l.subagent_max_steps),
    }
}

fn config_menu(app: &mut App) -> Menu {
    let mut items: Vec<_> = LIMITS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let value = match limit(app, i, None) {
                0 => "unlimited".into(),
                n => n.to_string(),
            };
            (name.to_string(), value, Act::Limit(i))
        })
        .collect();
    let on = |value: bool| if value { "on" } else { "off" };
    items.push((
        "Check unverified changes".into(),
        on(app.config.limits.verify_changes).into(),
        Act::Verify,
    ));
    items.push((
        "Reduced motion".into(),
        on(app.config.reduced_motion).into(),
        Act::Motion,
    ));
    items.push((
        "Use subagents".into(),
        on(app.config.limits.delegation).into(),
        Act::Delegation,
    ));
    Menu::page("Agent configuration", items, Page::Config)
}

fn build(app: &mut App, page: &Page) -> Menu {
    match page {
        Page::Config => config_menu(app),
        Page::Web => web::web_menu(app),
        Page::Service(service) => web::service_menu(app, *service),
        Page::Keys => web::keys_menu(app),
        Page::Key(target) => web::key_menu(app, target),
        Page::Providers => providers::list(app),
        Page::Provider(name) => providers::provider(app, name),
        Page::Model(key) => providers::entry(app, key),
    }
}

/// Menus show values, so build the open ones afresh after a change.
pub(crate) fn refresh(app: &mut App) {
    for i in 0..app.overlays.len() {
        let Overlay::Menu(old) = &app.overlays[i] else {
            continue;
        };
        let Some(page) = old.page.clone() else {
            continue;
        };
        let (selected, filter) = (old.selected, old.filter.clone());
        let mut menu = build(app, &page);
        menu.filter = filter;
        menu.selected = selected.min(menu.visible().len().saturating_sub(1));
        app.overlays[i] = Overlay::Menu(menu);
    }
}

fn model_menu(app: &App) -> Menu {
    let mut items: Vec<_> = app
        .config
        .models
        .iter()
        .map(|m| {
            let current = if m.key() == app.config.model {
                " · current"
            } else {
                ""
            };
            (
                m.id.clone(),
                format!("{}{current}", m.provider),
                Act::Model(m.key()),
            )
        })
        .collect();
    items.push((
        "Add a model…".into(),
        "From a configured provider".into(),
        Act::AddModel,
    ));
    items.push((
        "Add a provider…".into(),
        "Any supported or OpenAI-compatible API".into(),
        Act::AddProvider,
    ));
    items.push((
        "Manage providers…".into(),
        "Test, change or remove providers and models".into(),
        Act::Manage(Manage::List),
    ));
    items.push((
        "API keys…".into(),
        "Save, replace or remove provider keys".into(),
        Act::KeyList,
    ));
    Menu::new("Select model", items)
}

fn help(app: &mut App) {
    let mut text = String::new();
    for (name, about) in COMMANDS {
        text.push_str(&format!("{name:<15}{about}\n"));
    }
    text.push_str(
        "\nEnter send · Alt+Enter new line · Esc interrupt\n\
         Ctrl+O open activity · Tab browse activity\n\
         Ctrl+B or ← (empty input) sessions\n\
         Ctrl+X remove last queued message · PgUp/PgDn scroll",
    );
    app.notice(text);
}

/// Run a slash command by name.
pub fn run(app: &mut App, line: &str) {
    let name = line.split_whitespace().next().unwrap_or("");
    let busy = app.running.is_some();
    if busy
        && matches!(
            name,
            "/new" | "/session" | "/workspace" | "/clear" | "/compact"
        )
    {
        app.notice("Interrupt the current task first (Esc).");
        return;
    }
    let menu = match name {
        "/help" => return help(app),
        "/quit" | "/exit" => return app.quit = true,
        "/model" => model_menu(app),
        "/mode" => Menu::new(
            "Agent mode",
            Mode::ALL
                .iter()
                .map(|m| (m.label().into(), m.help().into(), Act::Mode(*m)))
                .collect(),
        ),
        "/permissions" => Menu::new(
            "Update permissions",
            Profile::ALL
                .iter()
                .map(|p| {
                    let act = match p {
                        Profile::Unrestricted => Act::ConfirmUnrestricted,
                        p => Act::Profile(*p),
                    };
                    (p.label().into(), p.help().into(), act)
                })
                .collect(),
        ),
        "/sessions" => return app.open_sidebar(),
        "/context" => return app.show_context(),
        "/subagents" => return app.show_subagents(),
        "/processes" => {
            let list = app.processes.list();
            if list.is_empty() {
                return app.notice(
                    "No background processes. Ask Nirmaan to start a server or watcher and it \
                     will be listed here.",
                );
            }
            Menu::new(
                "Background processes",
                list.iter()
                    .map(|p| {
                        let url = p.url.as_ref().map_or(String::new(), |u| format!(" · {u}"));
                        (
                            p.command.clone(),
                            format!("process {} · {}{url}", p.id, p.state.describe()),
                            Act::Process(p.id),
                        )
                    })
                    .collect(),
            )
        }
        "/init" | "/review" | "/plan" => return app.command_task(line),
        "/compact" => {
            let focus = line[name.len()..].trim().to_string();
            return app.compact(focus);
        }
        "/session" => Menu::new(
            "Session management",
            [
                ("New session", Act::NewSession),
                ("All sessions", Act::AllSessions),
                ("Rename session", Act::Rename),
                ("Delete session", Act::DeleteCurrent),
                ("Clear session", Act::Clear),
                ("Export session", Act::Export),
                ("Back", Act::Cancel),
            ]
            .into_iter()
            .map(|(label, act)| (label.to_string(), String::new(), act))
            .collect(),
        ),
        "/new" => return app.new_session(),
        "/workspace" => {
            let current = app
                .workspace
                .as_ref()
                .map(|w| w.root().display().to_string())
                .unwrap_or_default();
            app.overlays
                .push(prompt("Workspace directory", current, Field::Workspace));
            return;
        }
        "/memory" => {
            let Some(workspace) = &app.workspace else {
                return app.notice("No workspace, so there are no project notes.");
            };
            let notes = app.store.notes(workspace.root());
            let Some(notes) = app.report(notes) else {
                return;
            };
            if notes.is_empty() {
                return app.notice("No notes saved for this project yet.");
            }
            Menu::new(
                "Project notes (Enter to delete)",
                notes
                    .into_iter()
                    .map(|(id, note)| (note.clone(), String::new(), Act::Note(id, note)))
                    .collect(),
            )
        }
        "/agent-config" => config_menu(app),
        "/web-search" => web::web_menu(app),
        "/undo" => return app.preview_undo(Direction::Undo),
        "/redo" => return app.preview_undo(Direction::Redo),
        "/diff" => return app.show_diff(line[name.len()..].trim()),
        "/git" => return app.show_git(line[name.len()..].trim()),
        "/queue" => {
            let queued: Vec<String> = app
                .follow_ups
                .lock()
                .expect("queue")
                .iter()
                .cloned()
                .collect();
            if queued.is_empty() {
                return app.notice("Nothing is queued.");
            }
            Menu::new(
                "Queued messages (Enter to remove)",
                queued
                    .into_iter()
                    .enumerate()
                    .map(|(i, text)| (text, String::new(), Act::Unqueue(i)))
                    .collect(),
            )
        }
        "/export" => return export(app),
        "/clear" => Menu::confirm(
            "Clear this session's history? Project notes are kept.".into(),
            "Clear",
            Act::ConfirmClear,
        ),
        "/doctor" => return doctor(app),
        "/update" => return update(app),
        other => return app.notice(format!("Unknown command {other}. Try /help.")),
    };
    app.overlays.push(Overlay::Menu(menu));
}

fn export(app: &mut App) {
    let Some(id) = app.current_session().map(String::from) else {
        return app.notice("There is nothing to export yet.");
    };
    let name = format!("nirmaan-session-{}.md", &id[..8.min(id.len())]);
    let dir = app
        .workspace
        .as_ref()
        .map(|w| w.root().to_path_buf())
        .unwrap_or_else(|| ".".into());
    let path = dir.join(name);
    let result = app.store.export_markdown(&id).and_then(|text| {
        std::fs::write(&path, text)?;
        Ok(())
    });
    if app.report(result).is_some() {
        app.notice(format!("Exported to {}", path.display()));
    }
}

fn doctor(app: &mut App) {
    let mut text = format!(
        "Nirmaan {} on {}/{}\nConfig: {}\nWorkspace: {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        app.config_path.display(),
        app.workspace
            .as_ref()
            .map_or("none (chat only)".into(), |w| w
                .root()
                .display()
                .to_string()),
    );
    for p in &app.config.providers {
        let target = KeyTarget::provider(p);
        let known = app.secrets.source(target.env.as_deref(), &target.account);
        let key = match (&p.api_key_env, known) {
            (_, Some(_)) => web::key_status(app, &target),
            (Some(env), None) => format!("no API key ({env} is not set)"),
            (None, None) => "no key needed".into(),
        };
        text.push_str(&format!("{}: {key}\n", p.name));
    }
    let service = app.web();
    if service.enabled() {
        let search: Vec<&str> = service.searchers().iter().map(|s| s.name()).collect();
        let search = if search.is_empty() {
            "not set up (/web-search)".into()
        } else {
            search.join(", then ")
        };
        text.push_str(&format!(
            "Web search: {search}\nPage reading: {}\n",
            app.config.web.fetch.label()
        ));
    } else {
        text.push_str("Web tools: off\n");
    }
    text.push_str(&format!(
        "Undo: {}\n",
        nirmaan_agent::undo_status(&app.config)
    ));
    text.push_str(&format!(
        "Git: {}\nGitHub: {}\n",
        nirmaan_tools::git::version().unwrap_or_else(|| "not installed".into()),
        nirmaan_tools::github::status(app.workspace.as_ref().map(|w| w.root()))
    ));
    app.notice(text);
}

/// Asks GitHub in the background, so the interface stays usable.
fn update(app: &mut App) {
    app.notice("Checking for a newer release…");
    let requests = app.requests.clone();
    tokio::spawn(async move {
        let said = nirmaan_web::release::report(env!("CARGO_PKG_VERSION")).await;
        let _ = requests.send(Request::Notice(said));
    });
}

fn set_model(app: &mut App, key: String) {
    app.config.model = key;
    app.save_config();
}

fn choose(app: &mut App, act: Act) {
    match act {
        Act::Cancel => {}
        Act::Restore(direction, id) => app.restore_files(direction, id),
        Act::Mode(mode) => {
            app.config.mode = mode;
            app.save_config();
        }
        Act::Profile(profile) => {
            app.config.permissions = profile;
            app.reset_grants();
            app.save_config();
        }
        Act::ConfirmUnrestricted => app.overlays.push(Overlay::Menu(Menu::confirm(
            "Run commands and change files without asking?".into(),
            "Yes, unrestricted",
            Act::Profile(Profile::Unrestricted),
        ))),
        Act::Model(key) => {
            let Some(model) = app.config.models.iter().find(|m| m.key() == key) else {
                return;
            };
            let levels = model.thinking.levels();
            if levels.is_empty() {
                return set_model(app, key);
            }
            let items = levels
                .iter()
                .map(|l| {
                    let act = Act::Level(key.clone(), Some(l.to_string()));
                    (l.to_string(), String::new(), act)
                })
                .collect();
            app.overlays
                .push(Overlay::Menu(Menu::new("Thinking level", items)));
        }
        Act::Level(key, level) => {
            if let Some(model) = app.config.models.iter_mut().find(|m| m.key() == key) {
                model.level = level;
            }
            set_model(app, key);
        }
        Act::AddModel => {
            let items = app
                .config
                .providers
                .iter()
                .map(|p| {
                    (
                        p.name.clone(),
                        p.url().to_string(),
                        Act::ModelSource(p.name.clone()),
                    )
                })
                .collect();
            app.overlays
                .push(Overlay::Menu(Menu::new("Which provider?", items)));
        }
        Act::ModelSource(provider) => app.overlays.push(Overlay::Menu(Menu::new(
            "Add a model",
            vec![
                (
                    "Discover".into(),
                    "Ask the provider for its models".into(),
                    Act::Discover(provider.clone()),
                ),
                (
                    "Type an id".into(),
                    "Enter the model identifier".into(),
                    Act::TypeModel(provider),
                ),
            ],
        ))),
        Act::Discover(name) => {
            let Some(config) = app.config.providers.iter().find(|p| p.name == name) else {
                return;
            };
            let placeholder = ModelConfig {
                provider: name.clone(),
                id: String::new(),
                thinking: ThinkingStyle::None,
                level: None,
                context_window: None,
            };
            let connected = connect(config, &placeholder, &app.secrets);
            let requests = app.requests.clone();
            app.notice(format!("Asking {name} for its models…"));
            tokio::spawn(async move {
                let result = match connected {
                    Ok(provider) => provider.list_models().await.map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = requests.send(Request::Models(name, result));
            });
        }
        Act::TypeModel(provider) => {
            app.overlays
                .push(prompt("Model id", "", Field::ModelId(provider)));
        }
        Act::NewModel(provider, id, window) => {
            let items = [
                (ThinkingStyle::None, "none", "No reasoning control"),
                (ThinkingStyle::Effort, "effort", "Named effort levels"),
                (
                    ThinkingStyle::Budget,
                    "budget",
                    "Token budget (older Claude models)",
                ),
            ]
            .into_iter()
            .map(|(style, label, about)| {
                let act = Act::Thinking(provider.clone(), id.clone(), window, style);
                (label.to_string(), about.to_string(), act)
            })
            .collect();
            app.overlays.push(Overlay::Menu(Menu::new(
                "Which reasoning control does this model support?",
                items,
            )));
        }
        Act::Thinking(provider, id, context_window, thinking) => {
            let model = ModelConfig {
                provider,
                id,
                thinking,
                level: None,
                context_window,
            };
            let key = model.key();
            app.config.models.retain(|m| m.key() != key);
            app.config.models.push(model);
            set_model(app, key);
        }
        Act::AddProvider => app.overlays.push(prompt(
            "Provider name (no spaces or /)",
            "",
            Field::ProviderName,
        )),
        Act::ProviderKind(name, kind) => {
            let mut provider = ProviderConfig::preset(kind);
            provider.name = name;
            app.overlays.push(prompt(
                "Base URL",
                kind.default_base_url(),
                Field::ProviderUrl(provider),
            ));
        }
        Act::Manage(act) => providers::choose(app, act),
        Act::NewSession => app.new_session(),
        Act::AllSessions => app.open_sidebar(),
        Act::Rename => match app.current_session().map(String::from) {
            Some(id) => {
                let title = app
                    .store
                    .session(&id)
                    .ok()
                    .flatten()
                    .map(|s| s.title)
                    .unwrap_or_default();
                app.overlays.push(rename_prompt(id, title));
            }
            None => app.notice("This session is empty."),
        },
        Act::DeleteCurrent => match app.current_session().map(String::from) {
            Some(id) => app.overlays.push(Overlay::Menu(Menu::confirm(
                "Delete this session? This cannot be undone.".into(),
                "Delete",
                Act::DeleteSession(id),
            ))),
            None => app.notice("This session is empty."),
        },
        Act::DeleteSession(id) => app.delete_session(&id),
        Act::Clear => run(app, "/clear"),
        Act::ConfirmClear => {
            if let Some(id) = app.current_session().map(String::from) {
                if app.report(app.store.clear(&id)).is_some() {
                    app.entries.clear();
                    app.reset_grants();
                    app.focus = None;
                }
            }
        }
        Act::Export => export(app),
        Act::Note(id, note) => app.overlays.push(Overlay::Menu(Menu::confirm(
            format!("Delete the note “{note}”?"),
            "Delete",
            Act::DeleteNote(id),
        ))),
        Act::DeleteNote(id) => {
            let result = app.store.delete_note(id);
            app.report(result);
        }
        Act::Unqueue(index) => {
            app.follow_ups.lock().expect("queue").remove(index);
        }
        Act::Limit(index) => {
            let value = limit(app, index, None).to_string();
            app.overlays.push(prompt(
                format!("{} (0 = unlimited)", LIMITS[index]),
                value,
                Field::Limit(index),
            ));
        }
        Act::Verify => {
            app.config.limits.verify_changes = !app.config.limits.verify_changes;
            app.save_config();
            refresh(app);
        }
        Act::Motion => {
            app.config.reduced_motion = !app.config.reduced_motion;
            app.save_config();
            refresh(app);
        }
        Act::Process(id) => {
            let Some(info) = app.processes.info(id) else {
                return;
            };
            let running = info.state == State::Running;
            let mut items = vec![(
                "View output".to_string(),
                String::new(),
                Act::ProcessOutput(id),
            )];
            if running {
                items.push(("Stop".into(), String::new(), Act::ProcessStop(id)));
            }
            let again = if running { "Restart" } else { "Start again" };
            items.push((again.into(), String::new(), Act::ProcessRestart(id)));
            let title = format!("Process {id}: {}", info.command);
            app.overlays.push(Overlay::Menu(Menu::new(title, items)));
        }
        Act::ProcessOutput(id) => {
            let Some(info) = app.processes.info(id) else {
                return;
            };
            let output = app.processes.output(id, 40).unwrap_or_default();
            let output = if output.is_empty() {
                "No output yet.".into()
            } else {
                output
            };
            app.notice(format!(
                "{}\nin {}\n{output}",
                process::summary(&info),
                info.dir.display()
            ));
        }
        Act::ProcessStop(id) => {
            let (processes, requests) = (app.processes.clone(), app.requests.clone());
            tokio::spawn(async move {
                processes.stop(id).await;
                if let Some(info) = processes.info(id) {
                    let _ = requests.send(Request::Notice(process::summary(&info)));
                }
            });
        }
        Act::ProcessRestart(id) => {
            let (processes, requests) = (app.processes.clone(), app.requests.clone());
            let secrets = app.config.secret_envs();
            tokio::spawn(async move {
                let said = match processes.restart(id, &secrets).await {
                    Ok(()) => {
                        processes.settle(id, &CancellationToken::new()).await;
                        processes
                            .info(id)
                            .map_or_else(String::new, |info| process::summary(&info))
                    }
                    Err(error) => error,
                };
                let _ = requests.send(Request::Notice(said));
            });
        }
        Act::Delegation => {
            app.config.limits.delegation = !app.config.limits.delegation;
            app.save_config();
            refresh(app);
        }
        Act::WebToggle => {
            app.config.web.enabled = !app.config.web.enabled;
            app.save_config();
            refresh(app);
        }
        Act::WebSearchChoice => {
            app.config.web.search = app.config.web.search.next();
            app.save_config();
            refresh(app);
        }
        Act::WebFetchMethod => {
            app.config.web.fetch = app.config.web.fetch.next();
            app.save_config();
            refresh(app);
        }
        Act::WebResults => {
            let value = app.config.web.results.to_string();
            app.overlays.push(prompt(
                "Results per search (1-20)",
                value,
                Field::WebResults,
            ));
        }
        Act::WebService(service) => {
            let menu = web::service_menu(app, service);
            app.overlays.push(Overlay::Menu(menu));
        }
        Act::WebEnable(service) => {
            let setting = app.config.web.service_mut(service);
            setting.enabled = !setting.enabled;
            app.save_config();
            refresh(app);
        }
        Act::WebDeep => {
            app.config.web.deep_search = !app.config.web.deep_search;
            app.save_config();
            refresh(app);
        }
        Act::WebUrl(service) => {
            let url = app.config.web.url(service).to_string();
            app.overlays.push(prompt(
                "Server URL (empty for the default)",
                url,
                Field::WebUrl(service),
            ));
        }
        Act::WebEnv(service) => {
            let env = app.config.web.key_env(service).to_string();
            app.overlays.push(prompt(
                "Environment variable holding the API key (empty for the default)",
                env,
                Field::WebEnv(service),
            ));
        }
        Act::WebTest(service) => web::test(app, service),
        Act::KeyList => {
            let menu = web::keys_menu(app);
            app.overlays.push(Overlay::Menu(menu));
        }
        Act::Key(target) => {
            let menu = web::key_menu(app, &target);
            app.overlays.push(Overlay::Menu(menu));
        }
        Act::KeyEdit(target) => app.overlays.push(web::key_prompt(target)),
        Act::KeyRemove(target) => app.overlays.push(Overlay::Menu(Menu::confirm(
            format!("Remove the saved {} key?", target.name),
            "Remove",
            Act::ConfirmKeyRemove(target),
        ))),
        Act::ConfirmKeyRemove(target) => {
            // Close the question and leave the menus beneath it open.
            app.overlays.pop();
            web::remove_key(app, &target);
        }
    }
}

fn submit_prompt(app: &mut App, field: Field, value: String) {
    let value = value.trim().to_string();
    match field {
        Field::Rename(id) if !value.is_empty() => {
            let result = app.store.rename(&id, &value);
            app.report(result);
            app.after_rename();
        }
        Field::Workspace => match Workspace::open(value.as_ref()) {
            Ok(workspace) => {
                app.new_session();
                app.notice(format!("Workspace: {}", workspace.root().display()));
                app.workspace = Some(workspace);
            }
            Err(error) => app.notice(error),
        },
        Field::Limit(index) => match value.parse() {
            Ok(n) => {
                limit(app, index, Some(n));
                app.save_config();
                refresh(app);
            }
            Err(_) => app.notice("Enter a whole number."),
        },
        Field::ModelId(provider) if !value.is_empty() => {
            choose(app, Act::NewModel(provider, value, None))
        }
        Field::ProviderName => {
            if value.is_empty() || value.contains(['/', ' ']) {
                return app.notice("The name cannot be empty or contain spaces or /.");
            }
            if app.config.providers.iter().any(|p| p.name == value) {
                return app.notice(format!(
                    "There is already a provider called {value}. Change it under /model, \
                     Manage providers."
                ));
            }
            let items = ProviderKind::ALL
                .iter()
                .map(|k| {
                    let act = Act::ProviderKind(value.clone(), *k);
                    (k.label().into(), k.default_base_url().into(), act)
                })
                .collect();
            app.overlays
                .push(Overlay::Menu(Menu::new("Provider type", items)));
        }
        Field::ProviderUrl(mut provider) => {
            provider.base_url =
                (!value.is_empty() && value != provider.kind.default_base_url()).then_some(value);
            let env = provider.api_key_env.clone().unwrap_or_default();
            app.overlays.push(prompt(
                "Environment variable holding the API key (empty for none)",
                env,
                Field::ProviderEnv(provider),
            ));
        }
        Field::ProviderEnv(mut provider) => {
            provider.api_key_env = (!value.is_empty()).then_some(value);
            let name = provider.name.clone();
            let target = KeyTarget::provider(&provider);
            let takes_key = provider.kind.default_key_env().is_some()
                || provider.kind == ProviderKind::OpenaiCompatible;
            app.config.providers.retain(|p| p.name != name);
            app.config.providers.push(provider);
            app.save_config();
            let missing = app
                .secrets
                .source(target.env.as_deref(), &target.account)
                .is_none();
            if takes_key && missing {
                app.overlays.push(prompt(
                    format!("Paste the {name} API key, or press Enter to skip"),
                    "",
                    Field::NewProviderKey(name, target),
                ));
            } else {
                choose(app, Act::ModelSource(name));
            }
        }
        field @ (Field::EditUrl(_) | Field::EditKeyVariable(_) | Field::EditWindow(_)) => {
            providers::submit(app, field, &value)
        }
        Field::ApiKey(target) => web::save_key(app, &target, &value),
        Field::NewProviderKey(name, target) => {
            web::save_key(app, &target, &value);
            choose(app, Act::ModelSource(name));
        }
        Field::WebResults => match value.parse::<u8>() {
            Ok(n @ 1..=20) => {
                app.config.web.results = n;
                app.save_config();
                refresh(app);
            }
            _ => app.notice("Enter a number from 1 to 20."),
        },
        Field::WebUrl(service) => {
            let url = value.trim_end_matches('/');
            if !url.is_empty() && !url.starts_with("https://") && !url.starts_with("http://") {
                return app.notice("The server URL must start with https:// or http://.");
            }
            let changed = url != service.default_base_url() && !url.is_empty();
            app.config.web.service_mut(service).base_url = changed.then(|| url.to_string());
            app.save_config();
            refresh(app);
        }
        Field::WebEnv(service) => {
            let custom = !value.is_empty() && value != service.default_key_env();
            app.config.web.service_mut(service).api_key_env = custom.then_some(value);
            app.save_config();
            refresh(app);
        }
        _ => {}
    }
}

/// Keys while a menu, prompt or dialog is open.
pub fn overlay_key(app: &mut App, key: KeyEvent) {
    let dialog = matches!(
        app.overlays.last(),
        Some(Overlay::Approval(..) | Overlay::Question(..))
    );
    // Moving through a long request answers nothing, so it needs no guard.
    let reading = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
    if dialog && !reading && app.guarded(key.code) {
        return;
    }
    let Some(mut overlay) = app.overlays.pop() else {
        return;
    };
    // Each arm either returns (closing the overlay) or falls through to keep it.
    match &mut overlay {
        Overlay::Menu(menu) => {
            let count = menu.visible().len();
            match key.code {
                KeyCode::Esc => return,
                KeyCode::Up if count > 0 => {
                    menu.selected = menu.selected.checked_sub(1).unwrap_or(count - 1)
                }
                KeyCode::Down if count > 0 => menu.selected = (menu.selected + 1) % count,
                KeyCode::Enter => {
                    if let Some((label, _, act)) = menu.visible().get(menu.selected) {
                        let (label, act) = (label.clone(), act.clone());
                        // Submenus keep their parent so Esc goes back.
                        let parent = matches!(
                            act,
                            Act::AddModel
                                | Act::ModelSource(_)
                                | Act::Limit(_)
                                | Act::Verify
                                | Act::Motion
                                | Act::Delegation
                                | Act::ConfirmUnrestricted
                                | Act::WebToggle
                                | Act::WebSearchChoice
                                | Act::WebFetchMethod
                                | Act::WebResults
                                | Act::WebService(_)
                                | Act::WebEnable(_)
                                | Act::WebUrl(_)
                                | Act::WebEnv(_)
                                | Act::WebDeep
                                | Act::KeyList
                                | Act::Key(_)
                                | Act::KeyEdit(_)
                                | Act::KeyRemove(_)
                                | Act::ConfirmKeyRemove(_)
                        ) || matches!(&act, Act::Manage(manage) if manage.keeps_menu());
                        if parent {
                            // Come back to the whole list, on the entry taken.
                            menu.filter.clear();
                            menu.selected = menu
                                .items
                                .iter()
                                .position(|(l, _, _)| *l == label)
                                .unwrap_or(0);
                            app.overlays.push(overlay);
                            return choose(app, act);
                        }
                        // A waiting dialog is not part of this menu.
                        app.overlays
                            .retain(|o| matches!(o, Overlay::Approval(..) | Overlay::Question(..)));
                        return choose(app, act);
                    }
                }
                KeyCode::Backspace => {
                    menu.filter.pop();
                    menu.selected = 0;
                }
                KeyCode::Char(c) => {
                    // Digits pick an entry directly.
                    match c.to_digit(10) {
                        Some(n) if menu.filter.is_empty() && n >= 1 && n as usize <= count => {
                            menu.selected = n as usize - 1
                        }
                        _ => {
                            menu.filter.push(c);
                            menu.selected = 0;
                        }
                    }
                }
                _ => {}
            }
        }
        Overlay::Prompt(p) => match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => return submit_prompt(app, p.field.clone(), p.value.clone()),
            KeyCode::Backspace => {
                p.value.pop();
            }
            KeyCode::Char(c) => p.value.push(c),
            _ => {}
        },
        Overlay::Approval(Permission {
            reply,
            selected,
            choices,
            scroll,
            page,
            ..
        }) => {
            let offered = |wanted| choices.iter().any(|(_, answer)| *answer == wanted);
            let decided = match key.code {
                KeyCode::PageUp => {
                    scroll.set(scroll.get().saturating_sub(page.get().max(1)));
                    None
                }
                KeyCode::PageDown => {
                    scroll.set(scroll.get().saturating_add(page.get().max(1)));
                    None
                }
                KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    None
                }
                KeyCode::Down => {
                    *selected = (*selected + 1).min(choices.len() - 1);
                    None
                }
                KeyCode::Enter => Some(choices[*selected].1),
                KeyCode::Char('y') => Some(Approval::Once),
                KeyCode::Char('a') if offered(Approval::Session) => Some(Approval::Session),
                KeyCode::Char('n') | KeyCode::Esc => Some(Approval::Deny),
                // A number picks the choice shown beside it.
                KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < choices.len() => {
                    Some(choices[c as usize - '1' as usize].1)
                }
                // Any other key means someone is typing, not answering, so
                // the letters that follow must not count as a choice.
                _ => {
                    app.guard = Some(Instant::now());
                    None
                }
            };
            if let Some(answer) = decided {
                if let Some(reply) = reply.take() {
                    let _ = reply.send(answer);
                }
                return;
            }
        }
        Overlay::Question(ask) => {
            let options = ask.question.options.len();
            match key.code {
                KeyCode::Esc => return,
                KeyCode::Up => ask.selected = ask.selected.saturating_sub(1),
                KeyCode::Down => ask.selected = (ask.selected + 1).min(options.saturating_sub(1)),
                KeyCode::Char(' ') if ask.question.multiple && ask.typed.is_empty() => {
                    if let Some(c) = ask.checked.get_mut(ask.selected) {
                        *c = !*c;
                    }
                }
                KeyCode::Backspace => {
                    ask.typed.pop();
                }
                KeyCode::Char(c) => ask.typed.push(c),
                KeyCode::Enter => {
                    let picked = ask.question.options.iter().zip(&ask.checked);
                    let answer: Vec<String> = if !ask.typed.is_empty() {
                        vec![ask.typed.clone()]
                    } else if ask.question.multiple {
                        picked
                            .filter(|(_, c)| **c)
                            .map(|(o, _)| o.clone())
                            .collect()
                    } else {
                        ask.question
                            .options
                            .get(ask.selected)
                            .cloned()
                            .into_iter()
                            .collect()
                    };
                    if !answer.is_empty() {
                        if let Some(reply) = ask.reply.take() {
                            let _ = reply.send(Some(answer));
                        }
                        return;
                    }
                }
                _ => {}
            }
        }
    }
    app.overlays.push(overlay);
}
