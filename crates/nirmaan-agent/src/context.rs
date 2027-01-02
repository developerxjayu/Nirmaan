//! What is sent to the model. The store keeps the full history; this keeps the
//! request inside the window without losing what matters.
//! See `docs/architecture/CONTEXT_MANAGEMENT.md`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use nirmaan_core::config::Limits;
use nirmaan_core::{Block, Event, Message, PlanStep, Role, StepStatus, ToolSpec};
use nirmaan_permissions::Workspace;
use nirmaan_providers::{ProviderError, Request};
use nirmaan_store::Store;
use nirmaan_tools::{patched_files, truncate, Registry, ToolContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::delegate;
use crate::instructions::{self, Folders};
use crate::{prompt, Engine, Run, Stop};

/// Marks text the harness wrote, so it is never mistaken for the user's words.
pub(crate) const HARNESS: &str = "[Nirmaan]";
/// Tool results and written file contents longer than this can become stubs.
const STUB_OVER: usize = 400;
/// Marks a stub, so it is not stubbed again.
const PRUNED: &str = "[pruned]";

const SUMMARY_PROMPT: &str = "You write the hand-off for the agent that will continue a coding task. \
It will not see the transcript. If a previous summary is given, update it with what happened since: \
newer information wins, remove what is no longer true, keep unfinished work.
Use exactly these headings:
## Objective
## Constraints and preferences
## Decisions
## Done
## In progress
## Blocked
## Next steps
## Files
## Critical details
Write terse bullets. Keep exact paths, commands, error messages, names and values. State only what \
the transcript shows and mark guesses as unverified. Write 'none' under an empty heading. \
Reply with the summary only.";

/// What replaced the older turns.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Digest {
    /// The user's messages, verbatim.
    requests: Vec<String>,
    summary: String,
    /// Taken from tool records, not from anyone's memory of them.
    changed: Vec<String>,
    /// Commits, pushes and posts, which must not be done twice.
    published: Vec<String>,
    read: Vec<String>,
    plan: Vec<PlanStep>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    digest: Option<Digest>,
    tail: Vec<Message>,
}

#[derive(Default)]
pub(crate) struct Context {
    digest: Option<Digest>,
    tail: Vec<Message>,
    /// The last stored message that `digest` and `tail` account for.
    through: i64,
    /// Measured tokens per estimated token, once a provider has reported.
    ratio: Option<f64>,
    /// Automatic compactions in a row that did not get under budget.
    ineffective: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    /// Zero means no limit is known.
    window: usize,
    /// Kept free for the reply.
    reserve: usize,
}

impl Budget {
    pub fn new(window: usize) -> Self {
        Self {
            window,
            reserve: (window * 15 / 100).max(16_000).min(window / 4),
        }
    }

    fn ceiling(self) -> usize {
        self.window - self.reserve
    }

    /// The output limit to ask the model for.
    pub fn reply(self, asked: u32) -> u32 {
        if self.window == 0 {
            return asked;
        }
        asked.min(self.reserve.max(1_024).try_into().unwrap_or(u32::MAX))
    }
}

pub(crate) enum Trigger<'a> {
    Auto,
    /// The provider refused the request; shrink to this share of it.
    Overflow(f64),
    /// The user asked. The text says what to keep.
    Manual(&'a str),
}

fn size(block: &Block) -> usize {
    16 + match block {
        Block::Text { text } => text.len(),
        Block::ToolUse { name, input, .. } => name.len() + input.to_string().len(),
        Block::ToolResult { content, .. } => content.len(),
        Block::Opaque { value, .. } => value.to_string().len(),
    }
}

/// Rough and provider-independent: four bytes per token.
pub(crate) fn estimate(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.blocks)
        .map(size)
        .sum::<usize>()
        / 4
}

/// The part of every request that compaction cannot shrink.
pub(crate) fn overhead(system: &str, tools: &[ToolSpec]) -> usize {
    let tools: usize = tools
        .iter()
        .map(|t| t.name.len() + t.description.len() + t.schema.to_string().len())
        .sum();
    (system.len() + tools) / 4
}

impl Context {
    pub fn load(store: &Store, session: &str) -> Result<Self> {
        let (through, saved) = match store.load_context(session)? {
            Some((through, json)) => match serde_json::from_str::<Saved>(&json) {
                Ok(saved) => (through, saved),
                // Unreadable: start again from the full history.
                Err(_) => (0, Saved::default()),
            },
            None => (0, Saved::default()),
        };
        let mut context = Self {
            digest: saved.digest,
            tail: saved.tail,
            through,
            ..Self::default()
        };
        for (seq, message) in store.messages_after(session, through)? {
            context.push(message, Some(seq));
        }
        repair(&mut context.tail);
        Ok(context)
    }

    fn save(&self, store: &Store, session: &str) -> Result<()> {
        let saved = serde_json::to_string(&Saved {
            digest: self.digest.clone(),
            tail: self.tail.clone(),
        })?;
        store.save_context(session, self.through, &saved)
    }

    /// Load the instructions of the folders this conversation has worked in,
    /// oldest work first.
    pub fn recall(&self, workspace: &Workspace, folders: &mut Folders) {
        let digest = self.digest.iter();
        let earlier = digest.flat_map(|d| d.read.iter().chain(&d.changed).cloned());
        let recent = self.tail.iter().flat_map(|message| {
            message
                .tool_uses()
                .into_iter()
                .flat_map(|(_, name, input)| instructions::paths_in(&name, &input))
        });
        for path in earlier.chain(recent) {
            folders.touch(&instructions::covering(workspace, &path));
        }
    }

    pub fn push(&mut self, message: Message, seq: Option<i64>) {
        if let Some(seq) = seq {
            self.through = seq;
        }
        self.tail.push(message);
    }

    /// What to send: the digest, then the recent turns.
    pub fn messages(&self) -> Vec<Message> {
        let mut out = self.tail.clone();
        if let Some(digest) = &self.digest {
            let note = digest.render();
            let plain = |m: &Message| {
                m.role == Role::User
                    && !m
                        .blocks
                        .iter()
                        .any(|b| matches!(b, Block::ToolResult { .. }))
            };
            match out.first_mut() {
                Some(first) if plain(first) => {
                    first.blocks.splice(0..0, note.blocks);
                }
                _ => out.insert(0, note),
            }
        }
        out
    }

    /// Estimated size of a whole request.
    pub fn tokens(&self, overhead: usize) -> usize {
        let raw = overhead + estimate(&self.messages());
        (raw as f64 * self.ratio.unwrap_or(1.0)) as usize
    }

    /// Correct the estimate with what the provider counted for `raw`.
    pub fn observe(&mut self, raw: usize, measured: u64) {
        // Tiny requests say little about how tokens relate to bytes.
        if measured > 0 && raw > 200 {
            self.ratio = Some((measured as f64 / raw as f64).clamp(0.5, 3.0));
        }
    }
}

/// Give every tool call a result, as after a crash mid-run.
pub(crate) fn repair(history: &mut Vec<Message>) {
    let mut i = 0;
    while i < history.len() {
        let calls = history[i].tool_uses();
        if !calls.is_empty() {
            if history.get(i + 1).map(|m| m.role) != Some(Role::User) {
                history.insert(
                    i + 1,
                    Message {
                        role: Role::User,
                        blocks: Vec::new(),
                    },
                );
            }
            let reply = &mut history[i + 1];
            for (at, (call, _, _)) in calls.into_iter().enumerate() {
                let answered = reply
                    .blocks
                    .iter()
                    .any(|b| matches!(b, Block::ToolResult { id, .. } if *id == call));
                if !answered {
                    let at = at.min(reply.blocks.len());
                    reply.blocks.insert(
                        at,
                        Block::ToolResult {
                            id: call,
                            content: "No result: the previous run was interrupted.".into(),
                            is_error: true,
                        },
                    );
                }
            }
        }
        i += 1;
    }
}

/// Where the protected recent turns start.
fn protected_from(tail: &[Message], budget: usize) -> usize {
    let mut used = 0;
    let mut from = tail.len();
    while from > 0 {
        used += estimate(std::slice::from_ref(&tail[from - 1]));
        if used > budget {
            break;
        }
        from -= 1;
    }
    // The last exchange is always kept.
    from.min(tail.len().saturating_sub(2))
}

fn first_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn last_chars(text: &str, max: usize) -> String {
    let skip = text.chars().count().saturating_sub(max);
    text.chars().skip(skip).collect()
}

/// One line saying what ran and how it ended, in place of its output.
fn stub(call: Option<&(String, Value)>, content: &str, failed: bool) -> String {
    let (name, input) = call.map_or(("tool", &Value::Null), |(n, i)| (n.as_str(), i));
    let arg = |key: &str| first_chars(input[key].as_str().unwrap_or(""), 120);
    let what = match name {
        "read_file" | "write_file" | "edit_file" | "list_dir" => format!("{name} {}", arg("path")),
        "run_command" => format!("run_command `{}`", arg("command")),
        "git" => format!("git {} {} {}", arg("action"), arg("rev"), arg("path")),
        "github" => format!("github {} {}", arg("action"), input["number"]),
        "search_files" => format!("search_files /{}/ {}", arg("pattern"), arg("name")),
        "apply_patch" => {
            let files = patched_files(input["patch"].as_str().unwrap_or(""));
            format!("apply_patch {}", first_chars(&files.join(", "), 120))
        }
        _ => name.into(),
    };
    let lines = content.lines().count();
    let status = if failed { ", which failed" } else { "" };
    let mut out = format!(
        "{PRUNED} {what}{status}: {lines} lines removed to save context. Run it again if you need them."
    );
    // How a command ended, and why something failed, usually matter later.
    if failed || name == "run_command" {
        let first = first_chars(content.lines().next().unwrap_or(""), 120);
        let mut last: Vec<&str> = content
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .collect();
        last.reverse();
        let last = last_chars(&last.join("\n"), 300);
        out.push_str(&format!("\nBegan: {first}\nEnded: {last}"));
    }
    out
}

/// What a call added to the project's history or showed to others.
pub(crate) fn published(name: &str, input: &Value) -> Option<String> {
    let line = |key: &str| {
        let text = input[key].as_str().unwrap_or("").trim();
        first_chars(text.lines().next().unwrap_or(""), 100)
    };
    let number = || input["number"].as_u64().unwrap_or_default();
    let done = match (name, input["action"].as_str()?) {
        ("git_write", "commit") => format!("committed \"{}\"", line("message")),
        ("git_write", "push") => "pushed the current branch".into(),
        ("git_write", "branch") => format!("created the branch {}", line("branch")),
        ("git_write", "switch") => format!("switched to the branch {}", line("branch")),
        ("git_write", "restore") => {
            let paths: Vec<&str> = input["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let paths = first_chars(&paths.join(", "), 100);
            format!("discarded uncommitted changes in {paths}")
        }
        ("github_write", "pr_create") => format!("opened a pull request \"{}\"", line("title")),
        ("github_write", "issue_create") => format!("opened an issue \"{}\"", line("title")),
        ("github_write", "pr_comment") => format!("commented on pull request #{}", number()),
        ("github_write", "issue_comment") => format!("commented on issue #{}", number()),
        ("github_write", "pr_review") => format!("reviewed pull request #{}", number()),
        _ => return None,
    };
    Some(done)
}

/// Replace old output, and old file contents the agent sent, with stubs.
fn prune(tail: &mut [Message], upto: usize) {
    let calls: HashMap<String, (String, Value)> = tail
        .iter()
        .flat_map(Message::tool_uses)
        .map(|(id, name, input)| (id, (name, input)))
        .collect();
    for message in &mut tail[..upto] {
        for block in &mut message.blocks {
            match block {
                Block::ToolResult {
                    id,
                    content,
                    is_error,
                } if content.len() > STUB_OVER && !content.starts_with(PRUNED) => {
                    *content = stub(calls.get(id.as_str()), content, *is_error);
                }
                Block::ToolUse { input, .. } => {
                    let Some(map) = input.as_object_mut() else {
                        continue;
                    };
                    for key in ["content", "old", "new"] {
                        let Some(value) = map.get_mut(key) else {
                            continue;
                        };
                        if let Some(n) = value.as_str().map(str::len).filter(|n| *n > STUB_OVER) {
                            *value = format!("{PRUNED} {n} bytes, removed to save context").into();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Provider reasoning refers to the unedited history, so drop all but the latest.
fn drop_old_opaque(history: &mut [Message]) {
    let latest = history.iter().rposition(|m| m.role == Role::Assistant);
    for (i, message) in history.iter_mut().enumerate() {
        if Some(i) != latest {
            message
                .blocks
                .retain(|b| !matches!(b, Block::Opaque { .. }));
        }
    }
}

/// Where the verbatim tail starts: before a reply or a plain message, so a call
/// is never separated from its result.
fn cut_point(tail: &[Message], budget: usize) -> Option<usize> {
    let starts_turn = |i: &usize| {
        tail[*i].role == Role::Assistant
            || !tail[*i]
                .blocks
                .iter()
                .any(|b| matches!(b, Block::ToolResult { .. }))
    };
    let candidates: Vec<usize> = (1..tail.len()).filter(starts_turn).collect();
    candidates
        .iter()
        .copied()
        .find(|&i| estimate(&tail[i..]) <= budget)
        .or(candidates.last().copied())
}

/// Move `item` to the end, keeping the list short.
fn latest(list: &mut Vec<String>, item: &str) {
    if item.is_empty() {
        return;
    }
    list.retain(|p| p != item);
    list.push(item.into());
    if list.len() > 40 {
        list.remove(0);
    }
}

impl Digest {
    /// Note what the turns being removed establish. `keep` saves a long request
    /// in full and says where.
    fn absorb(
        &mut self,
        older: &[Message],
        request_room: usize,
        keep: impl Fn(&str) -> Option<PathBuf>,
    ) {
        let failed: HashSet<&str> = older
            .iter()
            .flat_map(|m| &m.blocks)
            .filter_map(|b| match b {
                Block::ToolResult {
                    id, is_error: true, ..
                } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        for message in older {
            for block in &message.blocks {
                match block {
                    Block::Text { text }
                        if message.role == Role::User && !text.starts_with(HARNESS) =>
                    {
                        // The first request is often the whole specification.
                        let limit = match self.requests.is_empty() {
                            true => (request_room * 3 / 4).max(4_000),
                            false => 4_000,
                        };
                        let mut kept = truncate(text.clone(), limit);
                        if kept.len() < text.len() {
                            if let Some(path) = keep(text) {
                                kept.push_str(&format!(
                                    "\n  (Full text: {}. Read it when you need the omitted part.)",
                                    path.display()
                                ));
                            }
                        }
                        self.requests.push(kept);
                    }
                    Block::ToolUse { id, name, input } if !failed.contains(id.as_str()) => {
                        let path = input["path"].as_str().unwrap_or("");
                        if let Some(done) = published(name, input) {
                            // Kept in order and never merged: two alike are two.
                            self.published.push(done);
                            if self.published.len() > 40 {
                                self.published.remove(0);
                            }
                        }
                        match name.as_str() {
                            "write_file" | "edit_file" | "delete_file" => {
                                latest(&mut self.changed, path)
                            }
                            "apply_patch" => {
                                let patch = input["patch"].as_str().unwrap_or("");
                                for file in patched_files(patch) {
                                    latest(&mut self.changed, &file);
                                }
                            }
                            "read_file" => latest(&mut self.read, path),
                            "update_plan" => {
                                if let Ok(plan) = serde_json::from_value(input["steps"].clone()) {
                                    self.plan = plan;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        // The first request usually states the objective, so it always stays.
        let mut total: usize = self.requests.iter().map(String::len).sum();
        while total > request_room && self.requests.len() > 2 {
            total -= self.requests.remove(1).len();
        }
        let changed = &self.changed;
        self.read.retain(|p| !changed.contains(p));
    }

    fn render(&self) -> Message {
        let mut out = format!(
            "{HARNESS} Earlier turns were compacted to save context. This is a record, not a new request.\n"
        );
        if !self.requests.is_empty() {
            out.push_str("\nWhat the user asked, in their words, oldest first:\n");
            for request in &self.requests {
                out.push_str(&format!("- {request}\n"));
            }
        }
        out.push_str(&format!("\nWork so far:\n{}\n", self.summary));
        if !self.changed.is_empty() {
            out.push_str(&format!("\nFiles changed: {}\n", self.changed.join(", ")));
        }
        if !self.published.is_empty() {
            out.push_str("\nAlready done to the repository or GitHub (do not repeat):\n");
            for done in &self.published {
                out.push_str(&format!("- {done}\n"));
            }
        }
        if !self.read.is_empty() {
            out.push_str(&format!(
                "Files read earlier (read again before relying on their contents): {}\n",
                self.read.join(", ")
            ));
        }
        if !self.plan.is_empty() {
            out.push_str("\nCurrent plan:\n");
            for step in &self.plan {
                let mark = match step.status {
                    StepStatus::Done => "[x]",
                    StepStatus::InProgress => "[>]",
                    StepStatus::Pending => "[ ]",
                };
                out.push_str(&format!("{mark} {}\n", step.title));
            }
        }
        out.push_str("\nContinue the task from here.");
        Message::user(out)
    }
}

/// The removed turns as text, keeping the newest when it does not all fit.
fn transcript(messages: &[Message], room: usize) -> String {
    let mut lines = Vec::new();
    for message in messages {
        let who = match message.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
        };
        for block in &message.blocks {
            lines.push(match block {
                Block::Text { text } => format!("{who}: {}", truncate(text.clone(), 2_000)),
                Block::ToolUse { name, input, .. } => {
                    format!("Call {name} {}", truncate(input.to_string(), 500))
                }
                Block::ToolResult {
                    content, is_error, ..
                } => {
                    let label = if *is_error { "Failed" } else { "Result" };
                    format!("{label}: {}", truncate(content.clone(), 800))
                }
                Block::Opaque { .. } => continue,
            });
        }
    }
    let mut used = 0;
    let keep = lines
        .iter()
        .rev()
        .take_while(|line| {
            used += line.len() + 1;
            used <= room
        })
        .count();
    let skipped = lines.len() - keep;
    let mut out = String::new();
    if skipped > 0 {
        out = format!("[{skipped} older entries omitted]\n");
    }
    out.push_str(&lines[skipped..].join("\n"));
    out
}

/// A digest built from the records alone, when the model cannot write one.
fn fallback(previous: &str, older: &[Message], why: &str) -> String {
    let last = older
        .iter()
        .rev()
        .filter(|m| m.role == Role::Assistant)
        .map(Message::text)
        .find(|t| !t.is_empty())
        .unwrap_or_default();
    let mut out = format!(
        "{previous}\n(A summary could not be generated: {why}. Check files before relying on memory of them.)"
    );
    if !last.is_empty() {
        out.push_str(&format!("\nLast progress note: {}", truncate(last, 1_500)));
    }
    out.trim().to_string()
}

impl Engine {
    async fn summarise(
        &self,
        run: &Run,
        previous: &str,
        older: &[Message],
        focus: &str,
    ) -> Result<String, Stop> {
        let window = self.limits.context_tokens;
        // Bytes of transcript that leave room for instructions and the reply.
        let mut room = match window {
            0 => 400_000,
            w => (w * 2).max(4_000),
        };
        let max_output_tokens = u32::try_from(window / 20)
            .unwrap_or(u32::MAX)
            .clamp(1_000, 4_000);
        loop {
            let mut source = String::new();
            if !previous.is_empty() {
                source.push_str(&format!("Previous summary:\n{previous}\n\n"));
            }
            source.push_str(&format!(
                "Transcript since then:\n{}",
                transcript(older, room)
            ));
            if !focus.is_empty() {
                source.push_str(&format!("\n\nThe user asks that the summary keep: {focus}"));
            }
            let question = [Message::user(source)];
            let request = Request {
                system: SUMMARY_PROMPT,
                messages: &question,
                tools: &[],
                max_output_tokens,
            };
            let why = match self.request(run, request, &|_| {}).await? {
                Ok(response) if !response.message.text().trim().is_empty() => {
                    return Ok(response.message.text());
                }
                Ok(_) => "the reply was empty".into(),
                Err(ProviderError::ContextTooLong(_)) if room > 4_000 => {
                    room /= 2;
                    continue;
                }
                Err(error) => error.to_string(),
            };
            return Ok(fallback(previous, older, &why));
        }
    }

    /// Returns the estimated size before and after, if anything was reduced.
    pub(crate) async fn compact(
        &self,
        run: &Run,
        context: &mut Context,
        overhead: usize,
        trigger: Trigger<'_>,
    ) -> Result<Option<(usize, usize)>, Stop> {
        let budget = Budget::new(self.limits.context_tokens);
        let before = context.tokens(overhead);
        let (target, protect) = match trigger {
            Trigger::Auto => {
                let fits = budget.window == 0 || before <= budget.ceiling();
                if fits || context.ineffective >= 2 {
                    return Ok(None);
                }
                (budget.window * 6 / 10, (budget.window / 5).min(40_000))
            }
            Trigger::Overflow(share) => {
                let target = (before as f64 * share) as usize;
                (target, target / 3)
            }
            Trigger::Manual(_) => (0, before / 10),
        };
        // `protect` is in measured tokens; the cuts work on estimates.
        let protect = (protect as f64 / context.ratio.unwrap_or(1.0)) as usize;

        // Cheapest first: stubs for old output.
        let upto = protected_from(&context.tail, protect);
        prune(&mut context.tail, upto);
        drop_old_opaque(&mut context.tail);

        if context.tokens(overhead) > target {
            if let Some(cut) = cut_point(&context.tail, protect) {
                let older: Vec<Message> = context.tail.drain(..cut).collect();
                let mut digest = context.digest.take().unwrap_or_default();
                // Verbatim requests get about a tenth of the window.
                let room = match budget.window {
                    0 => 40_000,
                    w => (w * 4 / 10).clamp(2_000, 80_000),
                };
                digest.absorb(&older, room, |text| run.ctx.save_output(text));
                let focus = match trigger {
                    Trigger::Manual(focus) => focus,
                    _ => "",
                };
                digest.summary = self.summarise(run, &digest.summary, &older, focus).await?;
                context.digest = Some(digest);
            }
        }
        // One enormous message can still be too much.
        if !matches!(trigger, Trigger::Manual(_)) && context.tokens(overhead) > target {
            let limit = target.max(4_000);
            for block in context.tail.iter_mut().flat_map(|m| &mut m.blocks) {
                match block {
                    Block::Text { text } if text.len() > limit => {
                        *text = truncate(std::mem::take(text), limit);
                    }
                    Block::ToolResult { content, .. } if content.len() > limit => {
                        *content = truncate(std::mem::take(content), limit);
                    }
                    _ => {}
                }
            }
        }

        let after = context.tokens(overhead);
        if matches!(trigger, Trigger::Auto) {
            context.ineffective = if after > budget.ceiling() {
                context.ineffective + 1
            } else {
                0
            };
            if context.ineffective == 2 {
                self.emit(
                    run,
                    Event::Status {
                        text: "The context is still over budget after compacting. Raise the \
                               budget in /agent-config, or /clear."
                            .into(),
                    },
                );
            }
        }
        if after >= before {
            return Ok(None);
        }
        run.ctx.session.files.forget_contents();
        if let Some(session) = &run.session {
            context
                .save(&self.store, session)
                .map_err(|e| Stop::Failed(format!("could not save the session: {e}")))?;
        }
        self.emit(
            run,
            Event::Compacted {
                before_tokens: before,
                after_tokens: after,
            },
        );
        Ok(Some((before, after)))
    }
}

/// Where a session's tokens go, for `/context`. `home` holds the user's own
/// instruction file.
pub fn report(
    store: &Store,
    tools: &Registry,
    ctx: &ToolContext,
    limits: &Limits,
    session: Option<&str>,
    home: Option<&Path>,
) -> Result<String> {
    let delegates = limits.delegation && ctx.workspace.is_some();
    let system = prompt::system(ctx, store, None, delegates, &[], "");
    let mut specs = tools.specs(ctx);
    if delegates {
        specs.push(delegate::spec(ctx.mode));
    }
    let context = match session {
        Some(session) => Context::load(store, session)?,
        None => Context::default(),
    };
    let mut folders = Folders::default();
    if let Some(workspace) = &ctx.workspace {
        context.recall(workspace, &mut folders);
    }
    let files = instructions::gather(home, ctx.workspace.as_ref(), &folders);
    let guidance = instructions::render(&files, &folders, limits.context_tokens);
    let (mut yours, mut replies, mut work) = (0, 0, 0);
    for message in &context.tail {
        for block in &message.blocks {
            let bytes = size(block);
            match (block, message.role) {
                (Block::Text { .. }, Role::User) => yours += bytes,
                (Block::Text { .. } | Block::Opaque { .. }, _) => replies += bytes,
                _ => work += bytes,
            }
        }
    }
    let digest = context
        .digest
        .as_ref()
        .map_or(0, |d| estimate(&[d.render()]));
    let rows = [
        ("System prompt", system.len() / 4),
        ("Instruction files", guidance.len() / 4),
        ("Tool definitions", overhead("", &specs)),
        ("Summary of earlier turns", digest),
        ("Your messages", yours / 4),
        ("Replies", replies / 4),
        ("Tool calls and results", work / 4),
    ];
    let total: usize = rows.iter().map(|(_, n)| n).sum();
    let mut out = String::from("Context (estimated tokens)\n");
    for (name, tokens) in rows {
        out.push_str(&format!("{name:<28}{tokens:>8}\n"));
    }
    out.push_str(&format!("{:<28}{total:>8}\n", "Total"));
    let budget = Budget::new(limits.context_tokens);
    if budget.window == 0 {
        out.push_str("No budget set: compaction happens only if the provider refuses a request.");
    } else {
        out.push_str(&format!(
            "Budget {} ({}% used). Compacts automatically above {}.",
            budget.window,
            total * 100 / budget.window,
            budget.ceiling()
        ));
    }
    if !files.is_empty() {
        out.push_str("\nInstruction files in force:");
        for file in &files {
            out.push_str(&format!("\n  {}  ({} characters)", file.name, file.chars()));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, input: Value) -> Message {
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> Message {
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                id: id.into(),
                content: content.into(),
                is_error,
            }],
        }
    }

    fn content(message: &Message) -> &str {
        match &message.blocks[0] {
            Block::ToolResult { content, .. } => content,
            other => panic!("not a result: {other:?}"),
        }
    }

    #[test]
    fn interrupted_calls_get_results_once() {
        let mut both = call("a", "x", json!({}));
        both.blocks.extend(call("b", "x", json!({})).blocks);
        let mut history = vec![Message::user("go"), both, Message::user("again")];
        repair(&mut history);
        repair(&mut history);
        assert_eq!(history.len(), 3);
        assert_eq!(history[2].blocks.len(), 3);
        assert!(matches!(&history[2].blocks[1], Block::ToolResult { id, .. } if id == "b"));
    }

    #[test]
    fn pruning_says_what_ran_and_how_it_ended() {
        let output = format!(
            "exit code: 1\n{}error: no such thing\n",
            "noise\n".repeat(200)
        );
        let mut tail = vec![
            call("1", "run_command", json!({"command": "cargo test"})),
            result("1", &output, true),
            call(
                "2",
                "write_file",
                json!({"path": "a", "content": "x".repeat(900)}),
            ),
            result("2", "created a", false),
        ];
        prune(&mut tail, 4);
        let stubbed = content(&tail[1]).to_string();
        assert!(stubbed.contains("`cargo test`, which failed"), "{stubbed}");
        assert!(stubbed.contains("exit code: 1"));
        assert!(stubbed.contains("error: no such thing"));
        assert!(stubbed.len() < 600);
        assert!(tail[2].tool_uses()[0].2["content"]
            .as_str()
            .unwrap()
            .starts_with(PRUNED));
        // Pruning twice changes nothing.
        prune(&mut tail, 4);
        assert_eq!(content(&tail[1]), stubbed);
    }

    #[test]
    fn the_cut_never_separates_a_call_from_its_result() {
        let tail = vec![
            Message::user("go"),
            call("1", "x", json!({})),
            result("1", &"y".repeat(4_000), false),
            call("2", "x", json!({})),
            result("2", "ok", false),
        ];
        for budget in [0, 10, 100, 2_000, 100_000] {
            let cut = cut_point(&tail, budget).unwrap();
            assert!(tail[cut].role == Role::Assistant, "{budget} cut at {cut}");
        }
    }

    #[test]
    fn the_digest_keeps_requests_files_and_plan() {
        let mut digest = Digest::default();
        digest.absorb(
            &[
                Message::user("Build a blog. No JavaScript."),
                call("1", "read_file", json!({"path": "a"})),
                result("1", "..", false),
                call("2", "write_file", json!({"path": "b"})),
                result("2", "..", false),
                call("3", "write_file", json!({"path": "refused"})),
                result("3", "denied", true),
                call(
                    "4",
                    "update_plan",
                    json!({"steps": [{"title": "Style it", "status": "in_progress"}]}),
                ),
                result("4", "ok", false),
                Message::user("[Nirmaan] Continue from where you stopped."),
            ],
            10_000,
            |_| None,
        );
        let text = digest.render().text();
        assert!(text.contains("Build a blog. No JavaScript."));
        assert!(text.contains("Files changed: b\n"));
        assert!(text.contains("contents): a\n"));
        assert!(text.contains("[>] Style it"));
        assert!(!text.contains("Continue from where"));
        assert!(!text.contains("refused"));

        // When space runs out, the first request survives.
        let later: Vec<Message> = (0..20)
            .map(|n| Message::user(format!("request {n} {}", "z".repeat(100))))
            .collect();
        digest.absorb(&later, 500, |_| None);
        let text = digest.render().text();
        assert!(text.contains("Build a blog") && text.contains("request 19"));
        assert!(!text.contains("request 3 "));
    }

    #[test]
    fn the_digest_remembers_what_was_published() {
        let mut digest = Digest::default();
        let commit = json!({"action": "commit", "message": "Fix the parser\n\nDetails."});
        digest.absorb(
            &[
                call("1", "git_write", commit.clone()),
                result("1", "Committed abc: Fix the parser", false),
                call("2", "git_write", json!({"action": "push"})),
                result("2", "declined", true),
                call(
                    "3",
                    "github_write",
                    json!({"action": "pr_comment", "number": 4}),
                ),
                result("3", "Posted.", false),
                call("4", "git_write", commit),
                result("4", "Committed def: Fix the parser", false),
            ],
            10_000,
            |_| None,
        );
        let text = digest.render().text();
        assert_eq!(
            text.matches("- committed \"Fix the parser\"\n").count(),
            2,
            "{text}"
        );
        assert!(text.contains("commented on pull request #4"));
        assert!(!text.contains("pushed"));
    }

    #[test]
    fn a_long_specification_stays_reachable() {
        let spec = format!("START {} END", "requirement. ".repeat(2_000));
        let mut digest = Digest::default();
        digest.absorb(&[Message::user(&spec)], 8_000, |full| {
            assert_eq!(full, spec);
            Some("/saved/spec.txt".into())
        });
        let text = digest.render().text();
        assert!(text.contains("START") && text.contains("END"));
        assert!(text.contains("Full text: /saved/spec.txt"));
        assert!(text.len() < 8_000);
    }

    #[test]
    fn the_budget_leaves_room_to_reply() {
        assert_eq!(Budget::new(120_000).ceiling(), 102_000);
        assert_eq!(Budget::new(200_000).ceiling(), 170_000);
        assert_eq!(Budget::new(32_000).ceiling(), 24_000);
        assert_eq!(Budget::new(8_000).reply(16_000), 2_000);
        assert_eq!(Budget::new(120_000).reply(16_000), 16_000);
        assert_eq!(Budget::new(0).reply(16_000), 16_000);
    }
}
