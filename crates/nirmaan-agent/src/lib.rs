//! The execution loop: call the model, run its tools, observe, repeat, and
//! report only what actually happened.

mod context;
mod memory;
mod prompt;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use context::{Budget, Context, Trigger, HARNESS};
use nirmaan_core::config::Limits;
use nirmaan_core::{Block, Event, Message, Mode, Outcome, Role};
use nirmaan_providers::{OnText, Provider, ProviderError, Request, Response, StopReason};
use nirmaan_store::Store;
use nirmaan_tools::{Registry, ToolContext, ToolError};
use tokio::sync::mpsc::UnboundedSender;

pub use context::report as context_report;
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

/// One agent's run.
pub(crate) struct Run {
    /// Where messages and events are saved, if anywhere.
    session: Option<String>,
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
    fn start(&self, task: Task) -> (Run, String) {
        let mut ctx = task.context;
        ctx.scratch = Some(self.store.outputs_dir(&task.session));
        let run = Run {
            session: Some(task.session),
            ctx,
            follow_ups: task.follow_ups,
            events: task.events,
        };
        (run, task.prompt)
    }

    pub async fn run(&self, task: Task) -> Outcome {
        let (run, prompt) = self.start(task);
        let mut evidence = Evidence::default();
        let (outcome, reason) = match self.drive(&run, &prompt, &mut evidence).await {
            Ok((outcome, reason)) => (outcome, reason),
            Err(Stop::Cancelled) => (Outcome::Cancelled, "Interrupted by you.".into()),
            Err(Stop::Failed(error)) => (Outcome::Failed, error),
        };
        let summary = format!("{reason} {}", evidence.summary())
            .trim()
            .to_string();
        self.emit(&run, Event::TaskFinished { outcome, summary });
        outcome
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
        let system = prompt::system(&run.ctx, &self.store);
        let tools = self.tools.specs(run.ctx.mode, run.ctx.workspace.is_some());
        let overhead = context::overhead(&system, &tools);
        self.compact(run, &mut context, overhead, Trigger::Manual(focus))
            .await
    }

    fn load(&self, run: &Run) -> Result<Context, Stop> {
        match &run.session {
            Some(session) => Context::load(&self.store, session)
                .map_err(|e| Stop::Failed(format!("could not load the session: {e}"))),
            None => Ok(Context::default()),
        }
    }

    fn emit(&self, run: &Run, event: Event) {
        if let (Some(session), false) = (&run.session, matches!(event, Event::TextDelta { .. })) {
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
        evidence: &mut Evidence,
    ) -> Result<(Outcome, String), Stop> {
        let ctx = &run.ctx;
        let goal = ctx.mode == Mode::Goal;
        let mut context = self.load(run)?;
        self.emit(
            run,
            Event::TaskStarted {
                prompt: prompt.into(),
            },
        );
        self.record(run, &mut context, Message::user(prompt))?;

        let system = prompt::system(ctx, &self.store);
        let tools = self.tools.specs(ctx.mode, ctx.workspace.is_some());
        let overhead = context::overhead(&system, &tools);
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
            self.compact(run, &mut context, overhead, Trigger::Auto)
                .await?;
            let response = self
                .turn(run, &mut context, &system, &tools, overhead)
                .await?;
            steps += 1;
            let text = response.message.text();
            let calls = response.message.tool_uses();
            if !response.message.blocks.is_empty() {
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
            if !text.is_empty() {
                self.emit(run, Event::Message { text });
            }

            if calls.is_empty() {
                if response.stop == StopReason::Refusal {
                    return Ok((Outcome::Failed, "The model declined the request.".into()));
                }
                let mut next = Vec::new();
                if response.stop == StopReason::MaxTokens && continuations < 2 {
                    continuations += 1;
                    next.push(Block::Text {
                        text: format!("{HARNESS} Continue from where you stopped."),
                    });
                }
                next.extend(self.take_follow_ups(run));
                // In goal mode, "done" is checked once, and again if nothing was run.
                if next.is_empty()
                    && goal
                    && (reviews == 0 || (reviews == 1 && evidence.unverified()))
                {
                    reviews += 1;
                    self.emit(
                        run,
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
                self.record(run, &mut context, message)?;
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
                    run,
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
                    run,
                    Event::ToolFinished {
                        id: id.clone(),
                        ok: !is_error,
                        output: content.clone(),
                        elapsed_ms: clock.elapsed().as_millis() as u64,
                    },
                );
                if let Some(steps) = plan {
                    self.emit(run, Event::PlanUpdated { steps });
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
                        run,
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
        let events = run.events.clone();
        let on_text = move |text: &str| {
            let _ = events.send(Event::TextDelta { text: text.into() });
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
