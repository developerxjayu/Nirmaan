//! Keeping the conversation valid and within the model's window. The store
//! keeps the full history; only what is sent gets smaller.

use nirmaan_core::{Block, Event, Message, Role};
use nirmaan_providers::Request;

use crate::{Engine, Stop, Task};

/// Rough, provider-independent estimate: four bytes per token.
pub(crate) fn tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.blocks)
        .map(|b| serde_json::to_string(b).map_or(0, |s| s.len()))
        .sum::<usize>()
        / 4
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

fn shorten_old_results(history: &mut [Message]) {
    let keep_from = history.len().saturating_sub(4);
    for message in &mut history[..keep_from] {
        for block in &mut message.blocks {
            if let Block::ToolResult { content, .. } = block {
                if content.len() > 600 {
                    let head: String = content.chars().take(200).collect();
                    *content =
                        format!("{head}\n[older output removed; run the tool again if needed]");
                }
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

/// Where the verbatim tail starts. Cutting before an assistant message never
/// separates a call from its result.
fn cut_point(history: &[Message], budget: usize) -> Option<usize> {
    let mut candidates = (1..history.len()).filter(|&i| history[i].role == Role::Assistant);
    let last = candidates.clone().next_back();
    candidates
        .find(|&i| tokens(&history[i..]) <= budget)
        .or(last)
}

fn transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        for block in &message.blocks {
            let line = match block {
                Block::Text { text } => format!("{:?}: {text}", message.role),
                Block::ToolUse { name, input, .. } => format!("Call {name} {input}"),
                Block::ToolResult { content, .. } => format!("Result: {content}"),
                Block::Opaque { .. } => continue,
            };
            out.extend(line.chars().take(1500));
            out.push('\n');
        }
    }
    out
}

/// What the user asked, verbatim, so no summary can lose it.
fn requests(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(Message::text)
        .filter(|t| !t.is_empty())
        .map(|t| format!("- {}", t.chars().take(2000).collect::<String>()))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Engine {
    pub(crate) async fn compact(
        &self,
        task: &Task,
        history: &mut Vec<Message>,
        system: &str,
        forced: bool,
    ) -> Result<(), Stop> {
        let window = self.limits.context_tokens;
        let before = system.len() / 4 + tokens(history);
        let threshold = window * 4 / 5;
        if !forced && (window == 0 || before <= threshold) {
            return Ok(());
        }
        shorten_old_results(history);
        drop_old_opaque(history);
        if forced || system.len() / 4 + tokens(history) > threshold {
            let budget = if window == 0 {
                tokens(history) / 3
            } else {
                window * 3 / 10
            };
            if let Some(cut) = cut_point(history, budget) {
                let older = &history[..cut];
                let asked = requests(older);
                let mut source = transcript(older);
                let room = (window.max(20_000)) * 2;
                if source.len() > room {
                    let skip = source.chars().count().saturating_sub(room);
                    source = source.chars().skip(skip).collect();
                }
                let question = [Message::user(source)];
                let request = Request {
                    system: "Summarise this coding session for the agent that will continue it. State the objective, decisions, files changed, command results, open problems and next steps. Include only what the transcript shows.",
                    messages: &question,
                    tools: &[],
                    max_output_tokens: 2_000,
                };
                let silent = |_: &str| {};
                let result = tokio::select! {
                    _ = task.context.cancel.cancelled() => return Err(Stop::Cancelled),
                    result = self.provider.complete(request, &silent) => result,
                };
                let summary = result.map_or_else(
                    |_| "(Earlier steps were dropped and could not be summarised. Inspect the files again.)".into(),
                    |r| r.message.text(),
                );
                let note = Message::user(format!(
                    "[Earlier conversation, compacted]\nRequests so far:\n{asked}\n\nSummary:\n{summary}"
                ));
                history.splice(..cut, [note]);
            }
        }
        let after = system.len() / 4 + tokens(history);
        if after < before {
            self.emit(
                task,
                Event::Compacted {
                    before_tokens: before,
                    after_tokens: after,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interrupted_calls_get_results_once() {
        let call = |id: &str| Block::ToolUse {
            id: id.into(),
            name: "x".into(),
            input: json!({}),
        };
        let mut history = vec![
            Message::user("go"),
            Message {
                role: Role::Assistant,
                blocks: vec![call("a"), call("b")],
            },
            Message::user("again"),
        ];
        repair(&mut history);
        repair(&mut history);
        assert_eq!(history.len(), 3);
        assert_eq!(history[2].blocks.len(), 3);
        assert!(matches!(&history[2].blocks[1], Block::ToolResult { id, .. } if id == "b"));
    }
}
