//! Anthropic Messages API.

use std::collections::BTreeMap;

use async_trait::async_trait;
use nirmaan_core::config::{ModelConfig, ThinkingStyle};
use nirmaan_core::{Block, Message, Role};
use serde_json::{json, Value};

use crate::http::{arguments, Http};
use crate::{ModelInfo, OnText, Provider, ProviderError, Request, Response, StopReason};

pub(crate) struct Anthropic {
    http: Http,
    model: ModelConfig,
}

impl Anthropic {
    pub fn new(http: Http, model: ModelConfig) -> Self {
        Self { http, model }
    }

    fn body(&self, request: &Request<'_>) -> Value {
        let mut messages: Vec<Value> = request
            .messages
            .iter()
            .filter_map(|m| self.message(m))
            .collect();
        // Cache the conversation prefix between steps.
        if let Some(last) = messages
            .last_mut()
            .and_then(|m| m["content"].as_array_mut())
            .and_then(|c| c.last_mut())
        {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        let mut body = json!({
            "model": self.model.id,
            "max_tokens": request.max_output_tokens,
            "stream": true,
            "system": [{"type": "text", "text": request.system, "cache_control": {"type": "ephemeral"}}],
            "messages": messages,
        });
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema}))
                .collect();
        }
        match (self.model.thinking, self.model.level.as_deref()) {
            (_, None | Some("default")) | (ThinkingStyle::None, _) => {}
            (ThinkingStyle::Effort, Some(level)) => {
                body["thinking"] = json!({"type": "adaptive"});
                body["output_config"] = json!({"effort": level});
            }
            (ThinkingStyle::Budget, Some(level)) => {
                let budget: u32 = match level {
                    "low" => 4_096,
                    "high" => 24_000,
                    _ => 10_000,
                };
                body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
                body["max_tokens"] = request.max_output_tokens.max(budget + 4_096).into();
            }
        }
        body
    }

    fn message(&self, message: &Message) -> Option<Value> {
        let content: Vec<Value> = message
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text { text } if text.is_empty() => None,
                Block::Text { text } => Some(json!({"type": "text", "text": text})),
                Block::ToolUse { id, name, input } => {
                    Some(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
                }
                Block::ToolResult {
                    id,
                    content,
                    is_error,
                } => Some(json!({"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error})),
                Block::Opaque { model, value } => {
                    (*model == self.model.key()).then(|| value.clone())
                }
            })
            .collect();
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        (!content.is_empty()).then(|| json!({"role": role, "content": content}))
    }
}

/// A content block being streamed.
struct Partial {
    start: Value,
    text: String,
    signature: String,
}

#[derive(Default)]
struct Turn {
    blocks: BTreeMap<u64, Partial>,
    stop: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    done: bool,
}

impl Turn {
    fn apply(&mut self, event: &Value, on_text: OnText<'_>) -> Result<(), ProviderError> {
        let index = event["index"].as_u64().unwrap_or(0);
        match event["type"].as_str().unwrap_or("") {
            "message_start" => {
                let usage = &event["message"]["usage"];
                self.input_tokens = [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .filter_map(|k| usage[*k].as_u64())
                .sum();
            }
            "content_block_start" => {
                self.blocks.insert(
                    index,
                    Partial {
                        start: event["content_block"].clone(),
                        text: String::new(),
                        signature: String::new(),
                    },
                );
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                let Some(block) = self.blocks.get_mut(&index) else {
                    return Ok(());
                };
                let field = match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => "text",
                    "input_json_delta" => "partial_json",
                    "thinking_delta" => "thinking",
                    "signature_delta" => {
                        block
                            .signature
                            .push_str(delta["signature"].as_str().unwrap_or(""));
                        return Ok(());
                    }
                    _ => return Ok(()),
                };
                let piece = delta[field].as_str().unwrap_or("");
                block.text.push_str(piece);
                if field == "text" {
                    on_text(piece);
                }
            }
            "message_delta" => {
                if let Some(stop) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(stop.into());
                }
                if let Some(tokens) = event["usage"]["output_tokens"].as_u64() {
                    self.output_tokens = tokens;
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                return Err(ProviderError::Server(
                    event["error"]["message"]
                        .as_str()
                        .unwrap_or("stream error")
                        .into(),
                ))
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self, model: String) -> Result<Response, ProviderError> {
        if !self.done {
            return Err(ProviderError::Network("the response ended early".into()));
        }
        let blocks = self
            .blocks
            .into_values()
            .filter_map(|b| match b.start["type"].as_str()? {
                "text" => Some(Block::Text { text: b.text }),
                "tool_use" => Some(Block::ToolUse {
                    id: b.start["id"].as_str()?.into(),
                    name: b.start["name"].as_str()?.into(),
                    input: arguments(&b.text),
                }),
                "thinking" => Some(Block::Opaque {
                    model: model.clone(),
                    value: json!({"type": "thinking", "thinking": b.text, "signature": b.signature}),
                }),
                "redacted_thinking" => Some(Block::Opaque {
                    model: model.clone(),
                    value: b.start,
                }),
                _ => None,
            })
            .collect();
        Ok(Response {
            message: Message {
                role: Role::Assistant,
                blocks,
            },
            stop: match self.stop.as_deref() {
                Some("tool_use") => StopReason::ToolUse,
                Some("max_tokens") => StopReason::MaxTokens,
                Some("refusal") => StopReason::Refusal,
                _ => StopReason::EndTurn,
            },
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

#[async_trait]
impl Provider for Anthropic {
    async fn complete(
        &self,
        request: Request<'_>,
        on_text: OnText<'_>,
    ) -> Result<Response, ProviderError> {
        let body = self.body(&request);
        let response = self
            .http
            .send(self.http.post("/v1/messages", &body))
            .await?;
        let mut turn = Turn::default();
        self.http
            .events(response, |data| {
                if let Ok(event) = serde_json::from_str::<Value>(data) {
                    turn.apply(&event, on_text)?;
                }
                Ok(turn.done)
            })
            .await?;
        turn.finish(self.model.key())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let response = self
            .http
            .send(self.http.get("/v1/models?limit=1000"))
            .await?;
        models(response).await
    }
}

pub(crate) async fn models(response: reqwest::Response) -> Result<Vec<ModelInfo>, ProviderError> {
    let text = response
        .text()
        .await
        .map_err(|e| ProviderError::Network(e.to_string()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| ProviderError::Invalid("the model list was not JSON".into()))?;
    Ok(value["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            // Servers that report a window do so under different names.
            let window = [
                "context_length",
                "context_window",
                "max_input_tokens",
                "max_context_length",
            ]
            .iter()
            .find_map(|k| m[*k].as_u64())
            .filter(|n| *n > 0);
            Some(ModelInfo {
                id: m["id"].as_str()?.into(),
                context_window: window.map(|n| n as usize),
            })
        })
        .collect())
}
