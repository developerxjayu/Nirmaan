mod init;

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use clap::{Parser, Subcommand};
use nirmaan_agent::{
    describe_plan, describe_report, note_undo, role_models, tools, Direction, Engine, FollowUps,
    Shadow, Task,
};
use nirmaan_core::config::{
    config_dir, config_path, database_path, Config, ProviderConfig, ProviderKind, Service,
};
use nirmaan_core::secrets::{Secrets, Source};
use nirmaan_core::{Approval, Event, Interactor, Mode, Outcome, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_providers::connect;
use nirmaan_store::Store;
use nirmaan_tools::{CancellationToken, Processes, ToolContext, Web};

/// A terminal coding agent.
#[derive(Parser)]
#[command(name = "nirmaan", version)]
struct Cli {
    /// Project directory (default: the current one, unless it is home or a system directory)
    #[arg(long, global = true)]
    workspace: Option<PathBuf>,
    /// Model as provider/id, overriding the configuration
    #[arg(long, global = true)]
    model: Option<String>,
    /// Reopen the most recent session of this workspace
    #[arg(long = "continue")]
    resume_latest: bool,
    /// Reopen a session by id
    #[arg(long)]
    resume: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run one task without the interface
    Run {
        prompt: String,
        #[arg(long)]
        mode: Option<Mode>,
        #[arg(long)]
        permissions: Option<Profile>,
        /// Print every event as a JSON line
        #[arg(long)]
        json: bool,
    },
    /// Write a starter AGENTS.md for this project, without a model
    Init,
    /// List saved sessions
    Sessions,
    /// Take back what the last task changed in this project
    Undo {
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
    /// Put undone changes back
    Redo {
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
    /// Show what the last task changed in this project
    Diff,
    /// Check for a newer release and show how to update
    Update,
    /// Save API keys, so they need not be in the environment
    Keys {
        #[command(subcommand)]
        action: Keys,
    },
}

#[derive(Subcommand)]
enum Keys {
    /// Save a key for a provider (anthropic, openrouter, …) or a web service
    /// (tavily, brave, firecrawl). The key is read hidden, or from a pipe.
    Set { name: String },
    /// Forget a saved key
    Remove { name: String },
    /// Show which keys are set, never their values
    List,
}

/// The names a key can be saved for, each with its account and variable.
fn key_holders(config: &Config) -> Vec<(String, String, Option<String>)> {
    let mut holders: Vec<(String, String, Option<String>)> = config
        .providers
        .iter()
        .map(|p| (p.name.clone(), p.account(), p.api_key_env.clone()))
        .collect();
    for &kind in ProviderKind::ALL {
        let preset = ProviderConfig::preset(kind);
        let takes_key = preset.api_key_env.is_some();
        if takes_key && !holders.iter().any(|(name, ..)| *name == preset.name) {
            holders.push((preset.name.clone(), preset.account(), preset.api_key_env));
        }
    }
    for service in Service::ALL {
        holders.push((
            service.name().into(),
            config.web.account(service),
            Some(config.web.key_env(service).into()),
        ));
    }
    holders
}

fn keys(config: &Config, secrets: &Secrets, action: Keys) -> Result<()> {
    let holders = key_holders(config);
    let find = |name: &str| {
        holders
            .iter()
            .find(|(known, ..)| known == name)
            .with_context(|| {
                let names: Vec<&str> = holders.iter().map(|(n, ..)| n.as_str()).collect();
                format!(
                    "no provider or web service is called `{name}`; use one of {}",
                    names.join(", ")
                )
            })
    };
    match action {
        Keys::Set { name } => {
            let (_, account, env) = find(&name)?;
            let key = read_key(&name)?;
            match secrets.save(account, &key)? {
                Source::Keychain => println!("Saved the {name} key in the system keychain."),
                _ => println!(
                    "Saved the {name} key in {} (readable only by you; not encrypted).",
                    secrets.file().display()
                ),
            }
            if let Some(env) = env {
                if std::env::var(env).is_ok_and(|v| !v.is_empty()) {
                    println!("Note: {env} is set and takes priority over the saved key.");
                }
            }
        }
        Keys::Remove { name } => {
            let (_, account, _) = find(&name)?;
            anyhow::ensure!(secrets.saved(account), "no key is saved for {name}");
            secrets.remove(account)?;
            println!("Removed the saved {name} key.");
        }
        Keys::List => {
            for (name, account, env) in &holders {
                let state = match (secrets.source(env.as_deref(), account), env) {
                    (Some(Source::Env), Some(env)) => format!("from {env}"),
                    (Some(source), _) => format!("saved in the {}", source.label()),
                    (None, _) => "not set".into(),
                };
                println!("{name:<20} {state}");
            }
        }
    }
    Ok(())
}

fn read_key(name: &str) -> Result<String> {
    let key = if std::io::stdin().is_terminal() {
        nirmaan_tui::read_hidden(&format!("Paste the {name} API key (hidden), then Enter: "))?
            .context("cancelled")?
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line
    };
    Ok(key.trim().to_string())
}

/// Asks on the terminal; without one, everything that needs approval is refused.
struct Console;

fn read_line(prompt: String) -> Option<String> {
    if !std::io::stdin().is_terminal() {
        return None;
    }
    eprint!("{prompt}");
    std::io::stderr().flush().ok()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    Some(line.trim().to_string())
}

/// Strip control characters so output cannot drive the terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

async fn answer_to(action: &str, choices: &str) -> Option<String> {
    let action = nirmaan_core::for_approval(action);
    let question = format!("\n{action}\nAllow? {choices}: ");
    tokio::task::spawn_blocking(move || read_line(question))
        .await
        .ok()
        .flatten()
}

#[async_trait]
impl Interactor for Console {
    async fn approve(&self, action: &str) -> Approval {
        let choices = "[y]es / [a]lways this session / [N]o";
        match answer_to(action, choices).await.as_deref() {
            Some("y" | "yes") => Approval::Once,
            Some("a" | "always") => Approval::Session,
            _ => Approval::Deny,
        }
    }

    async fn approve_this_time(&self, action: &str) -> Approval {
        match answer_to(action, "[y]es / [N]o").await.as_deref() {
            Some("y" | "yes") => Approval::Once,
            _ => Approval::Deny,
        }
    }

    async fn ask(&self, q: Question) -> Option<Vec<String>> {
        let mut prompt = format!("\n{}\n", printable(&q.text));
        for (i, option) in q.options.iter().enumerate() {
            prompt.push_str(&format!("  {}. {}\n", i + 1, printable(option)));
        }
        prompt.push_str("> ");
        let answer = tokio::task::spawn_blocking(move || read_line(prompt))
            .await
            .ok()??;
        let picked = answer
            .parse::<usize>()
            .ok()
            .and_then(|n| q.options.get(n.checked_sub(1)?).cloned());
        (!answer.is_empty()).then(|| vec![picked.unwrap_or(answer)])
    }
}

fn workspace(explicit: Option<PathBuf>) -> Result<Option<Workspace>> {
    match explicit {
        Some(path) => Workspace::open(&path).map(Some).map_err(anyhow::Error::msg),
        None => {
            let cwd = std::env::current_dir().context("cannot read the current directory")?;
            Ok(Workspace::detect(&cwd, dirs::home_dir().as_deref()))
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if matches!(cli.command, Some(Command::Init)) {
        let Some(workspace) = workspace(cli.workspace)? else {
            anyhow::bail!(
                "this folder is not used as a project (it is your home or a system folder). \
                 Go into a project folder, or pass --workspace <folder>."
            );
        };
        return init::init(workspace.root());
    }
    // Works even when the configuration does not load: a newer version may be the fix.
    if matches!(cli.command, Some(Command::Update)) {
        println!(
            "{}",
            nirmaan_web::release::report(env!("CARGO_PKG_VERSION")).await
        );
        return Ok(());
    }
    let path = config_path();
    let mut config = Config::load(&path)?;
    if let Some(model) = cli.model {
        config.model = model;
    }
    let secrets = Arc::new(Secrets::open());
    // Managing keys needs no session store or project.
    let command = match cli.command {
        Some(Command::Keys { action }) => return keys(&config, &secrets, action),
        other => other,
    };
    let (store, notice) = Store::open(&database_path())?;
    let store = Arc::new(store);
    let workspace = workspace(cli.workspace)?;

    match command {
        Some(Command::Keys { .. } | Command::Update | Command::Init) => {}
        Some(Command::Undo { yes }) => {
            restore(&config, &store, workspace, Direction::Undo, yes).await?
        }
        Some(Command::Redo { yes }) => {
            restore(&config, &store, workspace, Direction::Redo, yes).await?
        }
        Some(Command::Diff) => diff(&config, workspace).await?,
        Some(Command::Sessions) => {
            for s in store.sessions("")? {
                let at = s.workspace.unwrap_or_else(|| "chat".into());
                println!("{}  {}  [{at}]", s.id, printable(&s.title));
            }
        }
        Some(Command::Run {
            prompt,
            mode,
            permissions,
            json,
        }) => {
            if let Some(note) = notice {
                eprintln!("{note}");
            }
            secrets.preload();
            let task = Headless {
                prompt,
                mode,
                permissions,
                json,
            };
            let outcome = headless(config, secrets, store, workspace, task).await?;
            if outcome != Outcome::Completed {
                std::process::exit(1);
            }
        }
        None => {
            anyhow::ensure!(
                std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
                "the interface needs a terminal; use `nirmaan run \"…\"` in scripts"
            );
            let resume = match (cli.resume, cli.resume_latest) {
                (Some(id), _) => Some(id),
                (None, true) => {
                    let here = workspace
                        .as_ref()
                        .map(|w| w.root().to_string_lossy().into_owned());
                    store
                        .sessions("")?
                        .into_iter()
                        .find(|s| s.workspace == here)
                        .map(|s| s.id)
                }
                (None, false) => None,
            };
            secrets.preload();
            nirmaan_tui::run(nirmaan_tui::Options {
                secrets,
                config,
                config_path: path,
                store,
                workspace,
                resume,
                notice,
            })
            .await?;
        }
    }
    Ok(())
}

/// The undo history of the workspace, or why there is none.
async fn history(config: &Config, workspace: Option<Workspace>) -> Result<Option<Shadow>> {
    let workspace = workspace.context("there is no workspace; pass --workspace")?;
    let store = nirmaan_agent::checkpoints(config)
        .context("undo is turned off ([checkpoints] enabled = false in the settings)")?;
    if !store.exists(workspace.root()) {
        println!("No task has changed files here yet.");
        return Ok(None);
    }
    Ok(Some(store.open(workspace.root()).await?))
}

async fn restore(
    config: &Config,
    store: &Store,
    workspace: Option<Workspace>,
    direction: Direction,
    yes: bool,
) -> Result<()> {
    let Some(shadow) = history(config, workspace).await? else {
        return Ok(());
    };
    let word = match direction {
        Direction::Undo => "undo",
        Direction::Redo => "redo",
    };
    let Some(checkpoint) = shadow.next(direction).await? else {
        println!("Nothing to {word}.");
        return Ok(());
    };
    let plan = shadow.plan(&checkpoint, direction).await?;
    println!(
        "{}",
        printable(&describe_plan(direction, &checkpoint, &plan))
    );
    if !yes {
        let answer = read_line("\nGo ahead? [y]es / [N]o: ".into())
            .context("there is no terminal to ask on; pass --yes to go ahead")?;
        if !matches!(answer.as_str(), "y" | "yes") {
            println!("Nothing was changed.");
            return Ok(());
        }
    }
    let report = shadow.apply(&checkpoint, direction).await?;
    println!(
        "{}",
        printable(&describe_report(direction, &checkpoint, &report))
    );
    let files: Vec<String> = report.done.iter().map(|c| c.path.clone()).collect();
    // The conversation that made the changes must hear that they moved.
    if !files.is_empty() && store.session(&checkpoint.session)?.is_some() {
        note_undo(store, &checkpoint.session, direction, &files)?;
    }
    anyhow::ensure!(report.failed.is_empty(), "some files could not be changed");
    Ok(())
}

async fn diff(config: &Config, workspace: Option<Workspace>) -> Result<()> {
    let Some(shadow) = history(config, workspace).await? else {
        return Ok(());
    };
    match shadow.next(Direction::Undo).await? {
        Some(latest) => print!("{}", printable(&shadow.diff(&latest).await?)),
        None => println!("There are no changes to show."),
    }
    Ok(())
}

/// What `nirmaan run` was asked to do.
struct Headless {
    prompt: String,
    mode: Option<Mode>,
    permissions: Option<Profile>,
    json: bool,
}

async fn headless(
    config: Config,
    secrets: Arc<Secrets>,
    store: Arc<Store>,
    workspace: Option<Workspace>,
    task: Headless,
) -> Result<Outcome> {
    let Headless {
        prompt,
        mode,
        permissions,
        json,
    } = task;
    let (provider, model) = config.active()?;
    let provider = connect(provider, model, &secrets)?;
    let session = store.create_session(workspace.as_ref().map(|w| w.root()))?;
    let cancel = CancellationToken::new();
    let interrupt = cancel.clone();
    tokio::spawn(async move {
        stop_signal().await;
        interrupt.cancel();
    });
    let processes: Arc<Processes> = Arc::default();
    let (roles, problems) = role_models(&config, &secrets);
    for problem in problems {
        eprintln!("! {}", printable(&problem));
    }
    let engine = Engine {
        provider: Arc::from(provider),
        tools: Arc::new(tools(store.clone())),
        store,
        limits: config.active_limits(),
        retry_base: Duration::from_secs(1),
        roles,
        checkpoints: nirmaan_agent::checkpoints(&config),
        home: Some(config_dir()),
    };
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let task = Task {
        session,
        prompt,
        guidance: None,
        context: ToolContext {
            workspace,
            mode: mode.unwrap_or(config.mode),
            profile: permissions.unwrap_or(config.permissions),
            interactor: Arc::new(Console),
            cancel,
            command_timeout: Duration::from_secs(config.limits.command_timeout_secs),
            secret_envs: config.secret_envs(),
            session: Arc::default(),
            processes: processes.clone(),
            web: Arc::new(Web::new(config.web.clone(), secrets)),
            scratch: None,
            checkpoint: None,
        },
        follow_ups: FollowUps::default(),
        events,
    };
    let running = tokio::spawn(async move { engine.run(task).await });
    // Subagents can work side by side, so their lines are told apart by number.
    let mut agents: Vec<(String, String)> = Vec::new();
    let mut undo_point = false;
    while let Some(event) = received.recv().await {
        if json {
            println!("{}", serde_json::to_string(&event)?);
            continue;
        }
        match event {
            Event::Message { text } => println!("{}", printable(&text)),
            Event::ToolStarted { title, .. } => eprintln!("• {}", printable(&title)),
            Event::AgentStarted { id, role, .. } => agents.push((id, role)),
            Event::AgentActivity { id, text } => {
                let who = agents
                    .iter()
                    .rposition(|(known, _)| *known == id)
                    .map_or_else(String::new, |i| format!("{} {}: ", agents[i].1, i + 1));
                eprintln!("    {who}{}", printable(&text));
            }
            Event::ToolFinished {
                ok: false, output, ..
            } => eprintln!(
                "  failed: {}",
                printable(output.lines().next().unwrap_or(""))
            ),
            Event::Retry { reason, .. } => eprintln!("• retrying: {}", printable(&reason)),
            Event::Checkpoint { .. } => undo_point = true,
            Event::TaskFinished { summary, .. } => {
                eprintln!("\n{}", printable(&summary));
                if undo_point {
                    eprintln!("`nirmaan diff` shows the changes, `nirmaan undo` takes them back.");
                }
            }
            _ => {}
        }
    }
    let outcome = running.await;
    // A one-off run has nowhere to manage them from afterwards.
    let stopped = processes.kill_all();
    if stopped > 0 {
        eprintln!(
            "Stopped {stopped} background process(es) started by this run. To keep a server \
             running, start it from the interactive `nirmaan`."
        );
    }
    Ok(outcome?)
}

/// Resolves on Ctrl+C or when the system asks Nirmaan to end.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
                _ = hup.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
