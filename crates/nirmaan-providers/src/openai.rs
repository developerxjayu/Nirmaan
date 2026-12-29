//! Chat Completions, as served by OpenAI, OpenRouter, Gemini's compatibility
//! endpoint, Ollama and other local servers.

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nirmaan_core::config::{ModelConfig, ProviderKind, ThinkingStyle};
use nirmaan_core::{Block, Message, Role};
use serde_json::{json, Value};

use crate::anthropic::models;
use crate::http::{arguments, Http};
use crate::{ModelInfo, OnText, Provider, ProviderError, Request, Response, StopReason};

pub(crate) struct OpenAi {
    http: Http,
    kind: ProviderKind,
    model: ModelConfig,
}

impl OpenAi {
    pub fn new(http: Http, kind: ProviderKind, model: ModelConfig) -> Self {
        Self { http, kind, model }
    }

    fn body(&self, request: &Request<'_>) -> Value {
        let mut messages = vec![json!({"role": "system", "content": request.system})];
        for message in request.messages {
            self.push(message, &mut messages);
        }
        let mut body = json!({
            "model": self.model.id,
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": messages,
        });
        let limit = if self.kind == ProviderKind::Openai {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[limit] = request.max_output_tokens.into();
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|t| {
                    json!({"type": "function", "function": {
                        "name": t.name, "description": t.description, "parameters": t.schema
                    }})
                })
                .collect();
        }
        if let (ThinkingStyle::Effort, Some(level)) =
            (self.model.thinking, self.model.level.as_deref())
        {
            if level != "default" {
                if self.kind == ProviderKind::Openrouter {
                    body["reasoning"] = json!({"effort": level});
                } else {
                    body["reasoning_effort"] = level.into();
                }
            }
        }
        body
    }

    fn push(&self, message: &Message, out: &mut Vec<Value>) {
        // Provider extras for particular tool calls (Gemini thought signatures).
        let extra = |call: &str| {
            message.blocks.iter().find_map(|b| match b {
                Block::Opaque { model, value }
                    if *model == self.model.key() && value["tool_call_id"] == call =>
                {
                    Some(value["extra_content"].clone())
                }
                _ => None,
            })
        };
        let text = message.text();
        match message.role {
            Role::Assistant => {
                let calls: Vec<Value> = message
                    .tool_uses()
                    .into_iter()
                    .map(|(id, name, input)| {
                        let mut call = json!({"id": id, "type": "function",
                            "function": {"name": name, "arguments": input.to_string()}});
                        if let Some(extra) = extra(&id) {
                            call["extra_content"] = extra;
                        }
                        call
                    })
                    .collect();
                if calls.is_empty() && text.is_empty() {
                    return;
                }
                let mut value = json!({"role": "assistant", "content": text});
                if !calls.is_empty() {
                    value["tool_calls"] = calls.into();
                }
                out.push(value);
            }
            Role::User => {
                // Tool results must directly follow the calls.
                for block in &message.blocks {
                    if let Block::ToolResult { id, content, .. } = block {
                        out.push(json!({"role": "tool", "tool_call_id": id, "content": content}));
                    }
                }
                if !text.is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
        }
    }
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
    extra: Option<Value>,
}

#[derive(Default)]
struct Turn {
    text: String,
    calls: Vec<(u64, Call)>,
    finish: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

impl Turn {
    fn apply(&mut self, chunk: &Value, on_text: OnText<'_>) -> Result<(), ProviderError> {
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            return Err(ProviderError::Server(
                error["message"].as_str().unwrap_or("stream error").into(),
            ));
        }
        if let Some(n) = chunk["usage"]["prompt_tokens"].as_u64() {
            self.input_tokens = n;
        }
        if let Some(n) = chunk["usage"]["completion_tokens"].as_u64() {
            self.output_tokens = n;
        }
        let choice = &chunk["choices"][0];
        let delta = &choice["delta"];
        if let Some(piece) = delta["content"].as_str() {
            self.text.push_str(piece);
            on_text(piece);
        }
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            let id = part["id"].as_str().unwrap_or("");
            // Some servers omit `index`; a new id then means a new call.
            let index = part["index"]
                .as_u64()
                .unwrap_or_else(|| match self.calls.last() {
                    Some((i, last)) if id.is_empty() || last.id == id => *i,
                    Some((i, _)) => i + 1,
                    None => 0,
                });
            let position = match self.calls.iter().position(|(i, _)| *i == index) {
                Some(position) => position,
                None => {
                    self.calls.push((index, Call::default()));
                    self.calls.len() - 1
                }
            };
            let call = &mut self.calls[position].1;
            if !id.is_empty() {
                call.id = id.into();
            }
            if let Some(name) = part["function"]["name"].as_str() {
                if call.name != name {
                    call.name.push_str(name);
                }
            }
            call.arguments
                .push_str(part["function"]["arguments"].as_str().unwrap_or(""));
            if let Some(extra) = part.get("extra_content") {
                call.extra = Some(extra.clone());
            }
        }
        if let Some(finish) = choice["finish_reason"].as_str() {
            self.finish = Some(finish.into());
        }
        Ok(())
    }

    fn finish(self, model: String) -> Result<Response, ProviderError> {
        let Some(finish) = self.finish else {
            return Err(ProviderError::Network("the response ended early".into()));
        };
        let mut blocks = Vec::new();
        if !self.text.is_empty() {
            blocks.push(Block::Text { text: self.text });
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let has_calls = !self.calls.is_empty();
        for (index, call) in self.calls {
            let id = if call.id.is_empty() {
                format!("call_{stamp}_{index}")
            } else {
                call.id
            };
            if let Some(extra) = call.extra {
                blocks.push(Block::Opaque {
                    model: model.clone(),
                    value: json!({"tool_call_id": id, "extra_content": extra}),
                });
            }
            blocks.push(Block::ToolUse {
                id,
                name: call.name,
                input: arguments(&call.arguments),
            });
        }
        Ok(Response {
            message: Message {
                role: Role::Assistant,
                blocks,
            },
            stop: match finish.as_str() {
                "length" => StopReason::MaxTokens,
                "content_filter" => StopReason::Refusal,
                _ if has_calls => StopReason::ToolUse,
                _ => StopReason::EndTurn,
            },
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

#[async_trait]
impl Provider for OpenAi {
    async fn complete(
        &self,
        request: Request<'_>,
        on_text: OnText<'_>,
    ) -> Result<Response, ProviderError> {
        let body = self.body(&request);
        let response = self
            .http
            .send(self.http.post("/chat/completions", &body))
            .await?;
        let mut turn = Turn::default();
        self.http
            .events(response, |data| {
                if data == "[DONE]" {
                    return Ok(true);
                }
                if let Ok(chunk) = serde_json::from_str::<Value>(data) {
                    turn.apply(&chunk, on_text)?;
                }
                Ok(false)
            })
            .await?;
        turn.finish(self.model.key())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let response = self.http.send(self.http.get("/models")).await?;
        models(response).await
    }
}
