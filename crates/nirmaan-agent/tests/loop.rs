//! Whole agent runs with a scripted model and real tools.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_agent::{tools, Engine, FollowUps, Task};
use nirmaan_core::config::Limits;
use nirmaan_core::{
    Approval, Block, Event, Interactor, Message, Mode, Outcome, Profile, Question, Role,
};
use nirmaan_permissions::Workspace;
use nirmaan_providers::{OnText, Provider, ProviderError, Request, Response, StopReason};
use nirmaan_store::Store;
use nirmaan_tools::{CancellationToken, ToolContext};
use serde_json::{json, Value};

type Step = Result<Vec<Block>, ProviderError>;

#[derive(Default)]
struct Script {
    steps: Mutex<VecDeque<Step>>,
    /// Repeated forever once the steps run out.
    then: Option<Vec<Block>>,
    seen: Mutex<Vec<(String, Vec<Message>)>>,
}

#[async_trait]
impl Provider for Script {
    async fn complete(&self, r: Request<'_>, _: OnText<'_>) -> Result<Response, ProviderError> {
        self.seen
            .lock()
            .unwrap()
            .push((r.system.into(), r.messages.to_vec()));
        let blocks = match self.steps.lock().unwrap().pop_front() {
            Some(step) => step?,
            None => self.then.clone().unwrap_or_else(|| say("Done.")),
        };
        Ok(Response {
            message: Message {
                role: Role::Assistant,
                blocks,
            },
            stop: StopReason::EndTurn,
            input_tokens: 0,
            output_tokens: 0,
        })
    }
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
}

struct Yes;

#[async_trait]
impl Interactor for Yes {
    async fn approve(&self, _: &str) -> Approval {
        Approval::Once
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn say(text: &str) -> Vec<Block> {
    vec![Block::Text { text: text.into() }]
}

fn call(id: &str, name: &str, input: Value) -> Vec<Block> {
    vec![Block::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }]
}

struct Run {
    outcome: Outcome,
    events: Vec<Event>,
    script: Arc<Script>,
}

impl Run {
    fn summary(&self) -> &str {
        match self.events.last() {
            Some(Event::TaskFinished { summary, .. }) => summary,
            other => panic!("no finish event: {other:?}"),
        }
    }
}

struct Setup {
    store: Arc<Store>,
    dir: tempfile::TempDir,
    session: String,
    mode: Mode,
    cancel: CancellationToken,
    follow_ups: FollowUps,
    limits: Limits,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(&dir.path().join("state/n.db")).unwrap();
        let session = store.create_session(None).unwrap();
        Self {
            store: Arc::new(store),
            dir,
            session,
            mode: Mode::Build,
            cancel: CancellationToken::new(),
            follow_ups: FollowUps::default(),
            limits: Limits::default(),
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    async fn run(&self, prompt: &str, script: Script) -> Run {
        let script = Arc::new(script);
        let engine = Engine {
            provider: script.clone(),
            tools: Arc::new(tools(self.store.clone())),
            store: self.store.clone(),
            limits: self.limits.clone(),
            retry_base: Duration::from_millis(1),
        };
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let outcome = engine
            .run(Task {
                session: self.session.clone(),
                prompt: prompt.into(),
                context: ToolContext {
                    workspace: Some(Workspace::open(self.root()).unwrap()),
                    mode: self.mode,
                    profile: Profile::Balanced,
                    interactor: Arc::new(Yes),
                    cancel: self.cancel.clone(),
                    command_timeout: Duration::from_secs(60),
                    secret_envs: vec![],
                    approvals: Arc::new(Mutex::new(HashSet::new())),
                },
                follow_ups: self.follow_ups.clone(),
                events,
            })
            .await;
        let mut all = Vec::new();
        while let Ok(event) = received.try_recv() {
            all.push(event);
        }
        Run {
            outcome,
            events: all,
            script,
        }
    }
}

fn script(steps: Vec<Step>) -> Script {
    Script {
        steps: Mutex::new(steps.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn writes_files_and_reports_them_as_unverified() {
    let setup = Setup::new();
    let run = setup
        .run(
            "make a page",
            script(vec![Ok(call(
                "1",
                "write_file",
                json!({"path": "index.html", "content": "<h1>Hi</h1>"}),
            ))]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    assert!(setup.root().join("index.html").exists());
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::FileChanged { .. })));
    assert!(run.summary().contains("unverified"), "{}", run.summary());
}

#[tokio::test]
async fn a_command_after_the_change_counts_as_the_check() {
    let setup = Setup::new();
    let run = setup
        .run(
            "make and check",
            script(vec![
                Ok(call(
                    "1",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call("2", "run_command", json!({"command": "echo ok"}))),
            ]),
        )
        .await;
    assert!(
        run.summary().contains("`echo ok` exited 0"),
        "{}",
        run.summary()
    );
}

#[tokio::test]
async fn chat_mode_refuses_writes() {
    let mut setup = Setup::new();
    setup.mode = Mode::Chat;
    let run = setup
        .run(
            "change it",
            script(vec![Ok(call(
                "1",
                "write_file",
                json!({"path": "a", "content": "x"}),
            ))]),
        )
        .await;
    assert!(!setup.root().join("a").exists());
    assert!(run.events.iter().any(
        |e| matches!(e, Event::ToolFinished { ok: false, output, .. } if output.contains("read-only"))
    ));
}

#[tokio::test]
async fn errors_are_fed_back_so_the_model_can_recover() {
    let setup = Setup::new();
    let run = setup
        .run(
            "fix",
            script(vec![
                Ok(call("1", "read_file", json!({"path": "missing"}))),
                Ok(call(
                    "2",
                    "write_file",
                    json!({"path": "missing", "content": "now"}),
                )),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    let seen = run.script.seen.lock().unwrap();
    assert!(matches!(
        seen[1].1.last().unwrap().blocks[0],
        Block::ToolResult { is_error: true, .. }
    ));
}

#[tokio::test]
async fn repeating_the_same_failure_stops_as_stalled() {
    let setup = Setup::new();
    let endless = Script {
        then: Some(call("1", "read_file", json!({"path": "missing"}))),
        ..Default::default()
    };
    let run = setup.run("loop", endless).await;
    assert_eq!(run.outcome, Outcome::Stalled);
    assert_eq!(run.script.seen.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn transient_errors_retry_and_auth_errors_do_not() {
    let setup = Setup::new();
    let run = setup
        .run(
            "hi",
            script(vec![Err(ProviderError::Server("busy".into()))]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Retry { attempt: 1, .. })));

    let run = setup
        .run("hi", script(vec![Err(ProviderError::Auth("no".into()))]))
        .await;
    assert_eq!(run.outcome, Outcome::Failed);
    assert_eq!(run.script.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelling_stops_the_command_and_keeps_history_valid() {
    let setup = Setup::new();
    let sleep = if cfg!(windows) {
        "Start-Sleep 30"
    } else {
        "sleep 30"
    };
    let mut both = call("1", "run_command", json!({"command": sleep}));
    both.extend(call(
        "2",
        "write_file",
        json!({"path": "never", "content": ""}),
    ));
    let cancel = setup.cancel.clone();
    let queue = setup.follow_ups.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        queue.lock().unwrap().push_back("then deploy".into());
        cancel.cancel();
    });
    let run = setup.run("wait", script(vec![Ok(both)])).await;
    assert_eq!(run.outcome, Outcome::Cancelled);
    // A message queued during an interrupted run is not silently used up.
    assert_eq!(setup.follow_ups.lock().unwrap().len(), 1);
    assert!(!setup.root().join("never").exists());
    let saved = setup.store.messages(&setup.session).unwrap();
    assert_eq!(saved.last().unwrap().blocks.len(), 2);
}

#[tokio::test]
async fn follow_ups_join_the_running_task() {
    let setup = Setup::new();
    setup
        .follow_ups
        .lock()
        .unwrap()
        .push_back("use a dark theme".into());
    let run = setup.run("site", script(vec![])).await;
    let seen = run.script.seen.lock().unwrap();
    assert_eq!(
        seen.last().unwrap().1.last().unwrap().text(),
        "use a dark theme"
    );
}

#[tokio::test]
async fn step_limit_applies() {
    let mut setup = Setup::new();
    setup.limits.max_steps = 2;
    let endless = Script {
        then: Some(call("1", "list_dir", json!({}))),
        ..Default::default()
    };
    assert_eq!(
        setup.run("go", endless).await.outcome,
        Outcome::LimitReached
    );
}

#[tokio::test]
async fn goal_mode_reviews_before_finishing() {
    let mut setup = Setup::new();
    setup.mode = Mode::Goal;
    let run = setup.run("goal", script(vec![])).await;
    let seen = run.script.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[1]
        .1
        .last()
        .unwrap()
        .text()
        .contains("success criterion"));
}

#[tokio::test]
async fn a_new_session_gets_the_project_notes() {
    let mut setup = Setup::new();
    setup
        .run(
            "learn",
            script(vec![Ok(call(
                "1",
                "remember",
                json!({"note": "Uses plain CSS"}),
            ))]),
        )
        .await;
    setup.session = setup.store.create_session(None).unwrap();
    let run = setup.run("what next?", script(vec![])).await;
    assert!(run.script.seen.lock().unwrap()[0]
        .0
        .contains("Uses plain CSS"));
}

#[tokio::test]
async fn long_conversations_are_compacted_without_orphaning_results() {
    let mut setup = Setup::new();
    setup.limits.context_tokens = 2_000;
    std::fs::write(setup.root().join("big"), "line of text\n".repeat(400)).unwrap();
    let read = |n: u32| {
        Ok(call(
            &n.to_string(),
            "read_file",
            json!({"path": "big", "limit": 300 + n}),
        ))
    };
    let run = setup
        .run("read a lot", script((1..=5).map(read).collect()))
        .await;
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Compacted { .. })));
    for (_, messages) in run.script.seen.lock().unwrap().iter() {
        let mut open = HashSet::new();
        for block in messages.iter().flat_map(|m| &m.blocks) {
            match block {
                Block::ToolUse { id, .. } => {
                    open.insert(id.clone());
                }
                Block::ToolResult { id, .. } => assert!(open.remove(id), "orphan result {id}"),
                _ => {}
            }
        }
        assert!(open.is_empty(), "unanswered calls");
    }
}
