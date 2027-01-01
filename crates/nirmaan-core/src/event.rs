//! What the engine tells frontends, and what it asks them.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

macro_rules! choice {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $label:literal : $help:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub fn label(self) -> &'static str { match self { $($name::$variant => $label),+ } }
            pub fn help(self) -> &'static str { match self { $($name::$variant => $help),+ } }
        }

        impl std::str::FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                Self::ALL.iter().copied().find(|v| v.label().eq_ignore_ascii_case(s))
                    .ok_or_else(|| format!("unknown value `{s}`"))
            }
        }
    };
}

choice!(
    /// How the agent is allowed to work.
    Mode {
        Chat = "chat": "Read-only: discuss and explain the project",
        Plan = "plan": "Read-only: investigate and propose a plan",
        Build = "build": "Edit files, run commands and verify",
        Goal = "goal": "Keep working until the objective is verified",
    }
);

choice!(
    /// How much needs the user's approval.
    Profile {
        Ask = "ask": "Approve every change, command and network call",
        Balanced = "balanced": "Edit the workspace freely; ask for commands and risky actions",
        Unrestricted = "unrestricted": "No routine confirmations. Use with care",
    }
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Cancelled,
    Stalled,
    LimitReached,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    InProgress,
    Done,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    pub title: String,
    pub status: StepStatus,
}

/// One thing that actually happened. Frontends render these; the store keeps them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    TaskStarted {
        prompt: String,
    },
    Status {
        text: String,
    },
    TextDelta {
        text: String,
    },
    /// A complete piece of assistant text.
    Message {
        text: String,
    },
    ToolStarted {
        id: String,
        title: String,
        detail: String,
    },
    ToolFinished {
        id: String,
        ok: bool,
        output: String,
        elapsed_ms: u64,
    },
    FileChanged {
        path: String,
        kind: String,
        diff: String,
    },
    PlanUpdated {
        steps: Vec<PlanStep>,
    },
    Retry {
        attempt: u32,
        delay_ms: u64,
        reason: String,
    },
    Compacted {
        before_tokens: usize,
        after_tokens: usize,
    },
    /// A subagent began. `id` is the call that asked for it.
    AgentStarted {
        id: String,
        role: String,
        task: String,
    },
    /// One thing a subagent did.
    AgentActivity {
        id: String,
        text: String,
    },
    /// What one model reply cost, and how full the window now is.
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        context_tokens: usize,
        window: usize,
    },
    FollowUpAccepted {
        text: String,
    },
    /// The task's changes were saved as an undo point.
    Checkpoint {
        files: usize,
    },
    TaskFinished {
        outcome: Outcome,
        summary: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Once,
    Session,
    Deny,
}

#[derive(Debug, Clone)]
pub struct Question {
    pub text: String,
    pub options: Vec<String>,
    pub multiple: bool,
}

/// How the engine reaches a human. A frontend implements this.
#[async_trait]
pub trait Interactor: Send + Sync {
    async fn approve(&self, action: &str) -> Approval;
    /// Ask about something whose answer is never remembered, such as a push.
    /// An interface should not offer "for this session" here.
    async fn approve_this_time(&self, action: &str) -> Approval {
        self.approve(action).await
    }
    /// `None` means no answer is available.
    async fn ask(&self, question: Question) -> Option<Vec<String>>;
}

/// Where a web address leads, which decides what permission reading it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Public,
    /// This machine, such as a development server.
    Local,
    /// Another device on a private network.
    Private,
}
