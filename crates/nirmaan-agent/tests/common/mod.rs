//! A scripted model and a throwaway project for whole agent runs.

// Each test file uses its own subset.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_agent::{tools, Checkpoints, Engine, FollowUps, RoleModel, Task};
use nirmaan_core::config::Limits;
use nirmaan_core::{
    Approval, Block, Event, Interactor, Message, Mode, Outcome, Profile, Question, Role, ToolSpec,
};
use nirmaan_permissions::Workspace;
use nirmaan_providers::{
    ModelInfo, OnText, Provider, ProviderError, Request, Response, StopReason,
};
use nirmaan_store::Store;
use nirmaan_tools::{CancellationToken, Processes, ToolContext, Web};
use serde_json::Value;

pub type Step = Result<Vec<Block>, ProviderError>;

#[derive(Default)]
pub struct Script {
    pub steps: Mutex<VecDeque<Step>>,
    /// Repeated forever once the steps run out.
    pub then: Option<Vec<Block>>,
    /// The instructions and messages of each request.
    pub seen: Mutex<Vec<(String, Vec<Message>)>>,
    /// The tools offered with each request.
    pub offered: Mutex<Vec<Vec<ToolSpec>>>,
    /// Makes every request for a summary fail.
    pub no_summary: bool,
}

#[async_trait]
impl Provider for Script {
    async fn complete(&self, r: Request<'_>, _: OnText<'_>) -> Result<Response, ProviderError> {
        self.seen
            .lock()
            .unwrap()
            .push((r.system.into(), r.messages.to_vec()));
        self.offered.lock().unwrap().push(r.tools.to_vec());
        // A real reply takes time, so agents running side by side interleave.
        tokio::task::yield_now().await;
        // Requests without tools are the engine asking for a summary.
        let blocks = if r.tools.is_empty() {
            if self.no_summary {
                return Err(ProviderError::Invalid("no summaries today".into()));
            }
            say("## Objective\nSUMMARY OF EARLIER WORK")
        } else {
            match self.steps.lock().unwrap().pop_front() {
                Some(step) => step?,
                None => self.then.clone().unwrap_or_else(|| say("Done.")),
            }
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
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![])
    }
}

/// Allows everything once and records what was asked.
#[derive(Default)]
pub struct Yes(pub Mutex<Vec<String>>);

#[async_trait]
impl Interactor for Yes {
    async fn approve(&self, action: &str) -> Approval {
        self.0.lock().unwrap().push(action.into());
        Approval::Once
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

/// A command that exits 0 and is not just looking at things.
pub const SUCCEEDS: &str = if cfg!(windows) { "exit 0" } else { "true" };

/// A command that runs until it is interrupted.
pub const SLEEPS: &str = if cfg!(windows) {
    "Start-Sleep 30"
} else {
    "sleep 30"
};

pub fn say(text: &str) -> Vec<Block> {
    vec![Block::Text { text: text.into() }]
}

pub fn call(id: &str, name: &str, input: Value) -> Vec<Block> {
    vec![Block::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }]
}

pub struct Run {
    pub outcome: Outcome,
    pub events: Vec<Event>,
    pub script: Arc<Script>,
}

impl Run {
    pub fn summary(&self) -> &str {
        match self.events.last() {
            Some(Event::TaskFinished { summary, .. }) => summary,
            other => panic!("no finish event: {other:?}"),
        }
    }
}

pub struct Setup {
    pub store: Arc<Store>,
    pub dir: tempfile::TempDir,
    pub session: String,
    pub mode: Mode,
    pub cancel: CancellationToken,
    pub follow_ups: FollowUps,
    pub limits: Limits,
    pub roles: HashMap<String, RoleModel>,
    pub user: Arc<Yes>,
    pub processes: Arc<Processes>,
    pub web: Arc<Web>,
    /// Set to save undo points.
    pub checkpoints: Option<Checkpoints>,
    /// Holds the user's own instruction file.
    pub home: Option<std::path::PathBuf>,
    pub guidance: Option<String>,
}

impl Setup {
    pub fn new() -> Self {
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
            roles: HashMap::new(),
            user: Arc::default(),
            processes: Arc::default(),
            web: Arc::default(),
            checkpoints: None,
            home: None,
            guidance: None,
        }
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub async fn run(&self, prompt: &str, script: Script) -> Run {
        let script = Arc::new(script);
        let engine = Engine {
            roles: self.roles.clone(),
            provider: script.clone(),
            tools: Arc::new(tools(self.store.clone())),
            store: self.store.clone(),
            limits: self.limits.clone(),
            retry_base: Duration::from_millis(1),
            checkpoints: self.checkpoints.clone(),
            home: self.home.clone(),
        };
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let outcome = engine
            .run(Task {
                session: self.session.clone(),
                prompt: prompt.into(),
                guidance: self.guidance.clone(),
                context: ToolContext {
                    workspace: Some(Workspace::open(self.root()).unwrap()),
                    mode: self.mode,
                    profile: Profile::Balanced,
                    interactor: self.user.clone(),
                    cancel: self.cancel.clone(),
                    command_timeout: Duration::from_secs(60),
                    secret_envs: vec![],
                    session: Arc::default(),
                    processes: self.processes.clone(),
                    web: self.web.clone(),
                    scratch: None,
                    checkpoint: None,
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

pub fn script(steps: Vec<Step>) -> Script {
    Script {
        steps: Mutex::new(steps.into()),
        ..Default::default()
    }
}

/// Calls and results must pair up in every request.
pub fn assert_paired(script: &Script) {
    for (_, messages) in script.seen.lock().unwrap().iter() {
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

pub fn sent(messages: &[Message]) -> String {
    serde_json::to_string(messages).unwrap()
}

/// The output of every finished call, in order.
pub fn outputs(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ToolFinished { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect()
}
