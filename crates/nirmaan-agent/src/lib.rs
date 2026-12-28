//! The execution loop: call the model, run its tools, observe, repeat, and
//! report only what actually happened.

mod context;
mod memory;
mod prompt;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nirmaan_core::config::Limits;
use nirmaan_core::{Block, Event, Message, Mode, Outcome, Role};
use nirmaan_providers::{Provider, ProviderError, Request, Response, StopReason};
use nirmaan_store::Store;
use nirmaan_tools::{Registry, ToolContext, ToolError};
use tokio::sync::mpsc::UnboundedSender;

pub use memory::Remember;

/// Messages typed while the agent is working.
pub type FollowUps = Arc<Mutex<VecDeque<String>>>;

/// How often an identical call with an identical result is tolerated.
const REPEAT_WARNING: u32 = 3;
const REPEAT_LIMIT: u32 = 5;
const ERROR_STREAK_LIMIT: u32 = 8;

pub struct Engine {
    pub provider: Arc<dyn Provider>,
    pub tools: Arc<Registry>,
    pub store: Arc<Store>,
    pub limits: Limits,
    /// First backoff delay; doubles on each retry up to a minute.
    pub retry_base: Duration,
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
    pub context: ToolContext,
    pub follow_ups: FollowUps,
    pub events: UnboundedSender<Event>,
}

enum Stop {
    Cancelled,
    Failed(String),
}

/// Evidence gathered from tool results, independent of what the model claims.
#[derive(Default)]
struct Evidence {
    changed: BTreeSet<String>,
    /// Commands run since the last file change, and whether each exited 0.
    checks: Vec<(String, bool)>,
}

impl Evidence {
    fn unverified(&self) -> bool {
        !self.changed.is_empty() && !self.checks.iter().any(|(_, ok)| *ok)
    }

    fn summary(&self) -> String {
        if self.changed.is_empty() {
            return "No files were changed.".into();
        }
        let files: Vec<&str> = self.changed.iter().map(String::as_str).collect();
        let checks = if self.checks.is_empty() {
            "No command was run after the last change, so it is unverified.".into()
        } else {
            let list: Vec<String> = self
                .checks
                .iter()
                .map(|(c, ok)| format!("`{c}` {}", if *ok { "exited 0" } else { "failed" }))
                .collect();
            format!("After the last change: {}.", list.join(", "))
        };
        format!("Files changed: {}. {checks}", files.join(", "))
    }
}

impl Engine {
    pub async fn run(&self, task: Task) -> Outcome {
        let mut evidence = Evidence::default();
        let (outcome, reason) = match self.drive(&task, &mut evidence).await {
            Ok((outcome, reason)) => (outcome, reason),
            Err(Stop::Cancelled) => (Outcome::Cancelled, "Interrupted by you.".into()),
            Err(Stop::Failed(error)) => (Outcome::Failed, error),
        };
        let summary = format!("{reason} {}", evidence.summary())
            .trim()
            .to_string();
        self.emit(&task, Event::TaskFinished { outcome, summary });
        outcome
    }

    fn emit(&self, task: &Task, event: Event) {
        if !matches!(event, Event::TextDelta { .. }) {
            // Losing a timeline entry must not stop the work.
            let _ = self.store.append_event(&task.session, &event);
        }
        let _ = task.events.send(event);
    }

    fn record(
        &self,
        task: &Task,
        history: &mut Vec<Message>,
        message: Message,
    ) -> Result<(), Stop> {
        self.store
            .append_message(&task.session, &message)
            .map_err(|e| Stop::Failed(format!("could not save the session: {e}")))?;
        history.push(message);
        Ok(())
    }

    fn take_follow_ups(&self, task: &Task) -> Vec<Block> {
        let queued: Vec<String> = task.follow_ups.lock().expect("queue").drain(..).collect();
        queued
            .into_iter()
            .map(|text| {
                self.emit(task, Event::FollowUpAccepted { text: text.clone() });
                Block::Text { text }
            })
            .collect()
    }

    async fn drive(&self, task: &Task, evidence: &mut Evidence) -> Result<(Outcome, String), Stop> {
        let ctx = &task.context;
        let goal = ctx.mode == Mode::Goal;
        let mut history = self
            .store
            .messages(&task.session)
            .map_err(|e| Stop::Failed(e.to_string()))?;
        context::repair(&mut history);
        self.emit(
            task,
            Event::TaskStarted {
                prompt: task.prompt.clone(),
            },
        );
        self.record(task, &mut history, Message::user(&task.prompt))?;

        let system = prompt::system(ctx, &self.store);
        let tools = self.tools.specs(ctx.mode, ctx.workspace.is_some());
        let max_steps = if goal {
            self.limits.goal_max_steps
        } else {
            self.limits.max_steps
        };
        let started = Instant::now();
        let (mut steps, mut continuations, mut reviews, mut error_streak) = (0, 0, 0, 0);
        let mut repeats: HashMap<String, u32> = HashMap::new();

        loop {
            if ctx.cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            if max_steps > 0 && steps >= max_steps {
                return Ok((
                    Outcome::LimitReached,
                    format!("Stopped at the {max_steps}-step limit."),
                ));
            }
            let runtime = self.limits.max_runtime_secs;
            if runtime > 0 && started.elapsed().as_secs() >= runtime {
                return Ok((
                    Outcome::LimitReached,
                    format!("Stopped at the {runtime}s runtime limit."),
                ));
            }
            self.compact(task, &mut history, &system, false).await?;
            let response = self.call(task, &mut history, &system, &tools).await?;
            steps += 1;
            let text = response.message.text();
            let calls = response.message.tool_uses();
            if !response.message.blocks.is_empty() {
                self.record(task, &mut history, response.message)?;
            }
            if !text.is_empty() {
                self.emit(task, Event::Message { text });
            }

            if calls.is_empty() {
                if response.stop == StopReason::Refusal {
                    return Ok((Outcome::Failed, "The model declined the request.".into()));
                }
                let mut next = Vec::new();
                if response.stop == StopReason::MaxTokens && continuations < 2 {
                    continuations += 1;
                    next.push(Block::Text {
                        text: "Continue from where you stopped.".into(),
                    });
                }
                next.extend(self.take_follow_ups(task));
                // In goal mode, "done" is checked once, and again if nothing was run.
                if next.is_empty()
                    && goal
                    && (reviews == 0 || (reviews == 1 && evidence.unverified()))
                {
                    reviews += 1;
                    self.emit(
                        task,
                        Event::Status {
                            text: "Checking the result against the objective".into(),
                        },
                    );
                    next.push(Block::Text {
                        text: prompt::goal_review(evidence.unverified()),
                    });
                }
                if next.is_empty() {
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
                    blocks: next,
                };
                self.record(task, &mut history, message)?;
                continue;
            }

            let mut results = Vec::new();
            let mut stalled = false;
            for (id, name, input) in calls {
                if ctx.cancel.is_cancelled() {
                    results.push(Block::ToolResult {
                        id,
                        content: "Not run: the user interrupted.".into(),
                        is_error: true,
                    });
                    continue;
                }
                self.emit(
                    task,
                    Event::ToolStarted {
                        id: id.clone(),
                        title: self.tools.title(&name, &input),
                        detail: serde_json::to_string_pretty(&input).unwrap_or_default(),
                    },
                );
                let clock = Instant::now();
                let signature = format!("{name}\u{0}{input}");
                let command = input["command"].as_str().map(String::from);
                let (mut content, is_error, change, plan) =
                    match self.tools.execute(&name, input, ctx).await {
                        Ok(out) => (out.content, out.failed, out.change, out.plan),
                        Err(ToolError::Cancelled) => (
                            "Interrupted by the user before finishing.".into(),
                            true,
                            None,
                            None,
                        ),
                        Err(error) => (error.to_string(), true, None, None),
                    };
                self.emit(
                    task,
                    Event::ToolFinished {
                        id: id.clone(),
                        ok: !is_error,
                        output: content.clone(),
                        elapsed_ms: clock.elapsed().as_millis() as u64,
                    },
                );
                if let Some(steps) = plan {
                    self.emit(task, Event::PlanUpdated { steps });
                }
                if let (false, Some(command)) = (is_error, &command) {
                    evidence.checks.push((command.clone(), true));
                } else if let (true, Some(command)) = (is_error, &command) {
                    evidence.checks.push((command.clone(), false));
                }
                if let Some(change) = change {
                    evidence.changed.insert(change.path.clone());
                    evidence.checks.clear();
                    // A real change is progress, so earlier repeats no longer count.
                    repeats.clear();
                    self.emit(
                        task,
                        Event::FileChanged {
                            path: change.path,
                            kind: change.kind.into(),
                            diff: change.diff,
                        },
                    );
                }
                error_streak = if is_error { error_streak + 1 } else { 0 };
                let seen = repeats
                    .entry(format!("{signature}\u{0}{content}"))
                    .or_insert(0);
                *seen += 1;
                if *seen >= REPEAT_WARNING {
                    content.push_str("\n\n[Nirmaan: this exact call has returned this exact result several times. Change approach, or explain what is blocking you.]");
                }
                stalled |= *seen >= REPEAT_LIMIT || error_streak >= ERROR_STREAK_LIMIT;
                results.push(Block::ToolResult {
                    id,
                    content,
                    is_error,
                });
            }
            // After an interrupt they stay queued for the user to decide.
            if !ctx.cancel.is_cancelled() {
                results.extend(self.take_follow_ups(task));
            }
            let message = Message {
                role: Role::User,
                blocks: results,
            };
            self.record(task, &mut history, message)?;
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

    /// One model call, retrying only failures that can heal.
    async fn call(
        &self,
        task: &Task,
        history: &mut Vec<Message>,
        system: &str,
        tools: &[nirmaan_core::ToolSpec],
    ) -> Result<Response, Stop> {
        let mut attempt: u32 = 0;
        let mut compacted = false;
        loop {
            let events = task.events.clone();
            let on_text = move |text: &str| {
                let _ = events.send(Event::TextDelta { text: text.into() });
            };
            let request = Request {
                system,
                messages: history,
                tools,
                max_output_tokens: self.limits.max_output_tokens,
            };
            let result = tokio::select! {
                _ = task.context.cancel.cancelled() => return Err(Stop::Cancelled),
                result = self.provider.complete(request, &on_text) => result,
            };
            let error = match result {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if matches!(error, ProviderError::ContextTooLong(_)) && !compacted {
                compacted = true;
                self.compact(task, history, system, true).await?;
                continue;
            }
            let limit = self.limits.max_retries;
            if !error.is_retryable() || (limit > 0 && attempt >= limit) {
                return Err(Stop::Failed(error.to_string()));
            }
            attempt = attempt.saturating_add(1);
            let asked = match &error {
                ProviderError::RateLimited { retry_after, .. } => *retry_after,
                _ => None,
            };
            let backoff = self.retry_base * 2u32.pow((attempt - 1).min(6));
            let delay = asked.unwrap_or_else(|| backoff.min(Duration::from_secs(60)));
            self.emit(
                task,
                Event::Retry {
                    attempt,
                    delay_ms: delay.as_millis() as u64,
                    reason: error.to_string(),
                },
            );
            tokio::select! {
                _ = task.context.cancel.cancelled() => return Err(Stop::Cancelled),
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}
