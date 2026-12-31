//! Background processes, against real ones.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::{Approval, Interactor, Mode, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_tools::process::State;
use nirmaan_tools::{CancellationToken, Processes, Registry, ToolContext};
use serde_json::{json, Value};

struct Answers(Approval, AtomicUsize);

#[async_trait]
impl Interactor for Answers {
    async fn approve(&self, _: &str) -> Approval {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn context(dir: &std::path::Path, profile: Profile) -> (ToolContext, Arc<Answers>) {
    let user = Arc::new(Answers(Approval::Once, AtomicUsize::new(0)));
    let ctx = ToolContext {
        workspace: Some(Workspace::open(dir).unwrap()),
        mode: Mode::Build,
        profile,
        interactor: user.clone(),
        cancel: CancellationToken::new(),
        command_timeout: Duration::from_secs(60),
        secret_envs: vec!["NIRMAAN_TEST_SECRET".into()],
        session: Arc::default(),
        processes: Arc::default(),
        web: Default::default(),
        scratch: None,
        checkpoint: None,
    };
    (ctx, user)
}

/// Says `ready` and an address, then waits to be stopped.
const SERVER: &str = if cfg!(windows) {
    "echo ready http://localhost:4321/ ; Start-Sleep 30"
} else {
    "echo ready http://localhost:4321/ ; sleep 30"
};

async fn run(registry: &Registry, ctx: &ToolContext, name: &str, input: Value) -> (String, bool) {
    let out = registry.execute(name, input, ctx).await.unwrap();
    (out.content, out.failed)
}

fn start(command: &str) -> Value {
    json!({"command": command, "background": true})
}

/// Wait for something a shell does in its own time.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("waited too long for {what}");
}

#[tokio::test]
async fn a_server_keeps_running_can_be_read_restarted_and_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, _) = context(dir.path(), Profile::Unrestricted);
    let registry = Registry::builtin();

    let (started, failed) = run(&registry, &ctx, "run_command", start(SERVER)).await;
    assert!(!failed, "{started}");
    assert!(started.contains("#1 running"), "{started}");
    until("the server's address", || {
        ctx.processes.info(1).unwrap().url.is_some()
    })
    .await;
    assert_eq!(
        ctx.processes.info(1).unwrap().url.as_deref(),
        Some("http://localhost:4321/")
    );
    assert_eq!(ctx.processes.running().len(), 1);

    let (list, _) = run(&registry, &ctx, "process", json!({"action": "list"})).await;
    assert!(list.contains("#1 running"), "{list}");
    let (output, _) = run(
        &registry,
        &ctx,
        "process",
        json!({"action": "output", "id": 1}),
    )
    .await;
    assert!(output.contains("ready"), "{output}");

    let first = ctx.processes.info(1).unwrap().pid;
    let (again, _) = run(
        &registry,
        &ctx,
        "process",
        json!({"action": "restart", "id": 1}),
    )
    .await;
    assert!(again.contains("#1 running"), "{again}");
    assert_ne!(ctx.processes.info(1).unwrap().pid, first);
    assert_eq!(ctx.processes.list().len(), 1);

    let (stopped, _) = run(
        &registry,
        &ctx,
        "process",
        json!({"action": "stop", "id": 1}),
    )
    .await;
    assert!(stopped.contains("#1 stopped"), "{stopped}");
    assert!(ctx.processes.running().is_empty());
    // Being stopped on request is not news.
    assert!(ctx.processes.ended_for_agent().is_empty());
}

#[tokio::test]
async fn a_command_that_fails_at_once_is_reported_as_failed() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, _) = context(dir.path(), Profile::Unrestricted);
    let registry = Registry::builtin();
    let (report, failed) = run(&registry, &ctx, "run_command", start("exit 7")).await;
    assert!(failed, "{report}");
    assert!(report.contains("exited with code 7"), "{report}");
    // The agent was just told; the user still is.
    assert!(ctx.processes.ended_for_agent().is_empty());
    assert_eq!(ctx.processes.ended_for_user().len(), 1);
}

#[tokio::test]
async fn a_later_crash_is_news_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let processes = Processes::default();
    let command = if cfg!(windows) {
        "Start-Sleep 1; exit 3"
    } else {
        "sleep 1; exit 3"
    };
    let id = processes.start(command, dir.path(), &[]).unwrap();
    assert!(processes.ended_for_agent().is_empty());
    until("the crash", || processes.running().is_empty()).await;
    let news = processes.ended_for_agent();
    assert_eq!(news.len(), 1);
    assert_eq!((news[0].id, news[0].state), (id, State::Exited(Some(3))));
    assert!(processes.ended_for_agent().is_empty());
}

#[tokio::test]
async fn background_commands_always_ask_in_balanced() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, user) = context(dir.path(), Profile::Balanced);
    let registry = Registry::builtin();
    // Looking at things is allowed without asking, but not leaving it running.
    run(&registry, &ctx, "run_command", json!({"command": "pwd"})).await;
    assert_eq!(user.1.load(Ordering::SeqCst), 0);
    run(&registry, &ctx, "run_command", start("pwd")).await;
    assert_eq!(user.1.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn secrets_are_not_handed_to_background_processes() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("NIRMAAN_TEST_SECRET", "hunter2-hunter2");
    let (ctx, _) = context(dir.path(), Profile::Unrestricted);
    let registry = Registry::builtin();
    let command = if cfg!(windows) {
        "echo \"value=[$env:NIRMAAN_TEST_SECRET]\""
    } else {
        "echo \"value=[$NIRMAAN_TEST_SECRET]\""
    };
    run(&registry, &ctx, "run_command", start(command)).await;
    until("the command to finish", || {
        ctx.processes.running().is_empty()
    })
    .await;
    let output = ctx.processes.output(1, 5).unwrap();
    assert!(output.contains("value=[]"), "{output}");
}

/// Whether the process exists and is not just waiting to be collected.
#[cfg(target_os = "linux")]
fn alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|status| {
        !status
            .lines()
            .any(|l| l.starts_with("State:") && l.contains('Z'))
    })
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn leaving_kills_the_whole_tree() {
    let dir = tempfile::tempdir().unwrap();
    let processes = Processes::default();
    let id = processes
        .start("sleep 60 & echo child=$!; wait", dir.path(), &[])
        .unwrap();
    processes.settle(id, &CancellationToken::new()).await;
    let output = processes.output(id, 5).unwrap();
    let child = output.trim().strip_prefix("child=").unwrap().to_string();
    assert!(alive(&child));
    // Dropping is what happens however Nirmaan ends normally.
    drop(processes);
    for _ in 0..100 {
        if !alive(&child) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the child of the background command survived");
}
