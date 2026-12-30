//! The adapters against a local server that speaks each wire format.

use std::sync::Mutex;

use nirmaan_core::config::{ModelConfig, ProviderConfig, ProviderKind, ThinkingStyle};
use nirmaan_core::secrets::Secrets;
use nirmaan_core::{Block, Message, ToolSpec};
use nirmaan_providers::{connect, ProviderError, Request, Response, StopReason};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answer one request and hand back the JSON body that was sent.
async fn serve(status: &str, body: String) -> (String, tokio::task::JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let status = status.to_string();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        let request = loop {
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0, "client hung up");
            seen.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&seen);
            if let Some((head, sent)) = text.split_once("\r\n\r\n") {
                if let Ok(value) = serde_json::from_str::<Value>(sent) {
                    assert!(head.starts_with("POST "));
                    break value;
                }
            }
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\nretry-after: 7\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        request
    });
    (url, handle)
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

async fn ask(kind: ProviderKind, url: String) -> (Result<Response, ProviderError>, String) {
    let provider = ProviderConfig {
        name: "p".into(),
        kind,
        base_url: Some(url),
        api_key_env: None,
    };
    let model = ModelConfig {
        provider: "p".into(),
        id: "m".into(),
        thinking: ThinkingStyle::Effort,
        level: Some("high".into()),
        context_window: None,
    };
    let text = Mutex::new(String::new());
    let tools = [ToolSpec {
        name: "read_file".into(),
        description: "read".into(),
        schema: json!({"type": "object"}),
    }];
    let secrets = Secrets::in_file(std::path::PathBuf::new());
    let result = connect(&provider, &model, &secrets)
        .unwrap()
        .complete(
            Request {
                system: "sys",
                messages: &[Message::user("héllo")],
                tools: &tools,
                max_output_tokens: 100,
            },
            &|piece| text.lock().unwrap().push_str(piece),
        )
        .await;
    (result, text.into_inner().unwrap())
}

#[tokio::test]
async fn anthropic_stream_keeps_thinking_text_and_tool_call() {
    let start = |i: u32, block: Value| json!({"type": "content_block_start", "index": i, "content_block": block});
    let delta =
        |i: u32, delta: Value| json!({"type": "content_block_delta", "index": i, "delta": delta});
    let body = sse(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 9}}}),
        start(0, json!({"type": "thinking", "thinking": ""})),
        delta(0, json!({"type": "thinking_delta", "thinking": "hm"})),
        delta(0, json!({"type": "signature_delta", "signature": "sig"})),
        start(1, json!({"type": "text", "text": ""})),
        delta(1, json!({"type": "text_delta", "text": "Reading ✓"})),
        start(
            2,
            json!({"type": "tool_use", "id": "t1", "name": "read_file", "input": {}}),
        ),
        delta(
            2,
            json!({"type": "input_json_delta", "partial_json": "{\"path\":"}),
        ),
        delta(
            2,
            json!({"type": "input_json_delta", "partial_json": "\"a\"}"}),
        ),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 4}}),
        json!({"type": "message_stop"}),
    ]);
    let (url, server) = serve("200 OK", body).await;
    let (result, text) = ask(ProviderKind::Anthropic, url).await;
    let response = result.unwrap();
    assert_eq!(text, "Reading ✓");
    assert_eq!(response.stop, StopReason::ToolUse);
    assert_eq!((response.input_tokens, response.output_tokens), (9, 4));
    assert!(
        matches!(&response.message.blocks[0], Block::Opaque { value, .. } if value["signature"] == "sig")
    );
    assert_eq!(response.message.tool_uses()[0].2, json!({"path": "a"}));

    let sent = server.await.unwrap();
    assert_eq!(sent["output_config"]["effort"], "high");
    assert_eq!(sent["thinking"]["type"], "adaptive");
    assert_eq!(sent["tools"][0]["input_schema"]["type"], "object");
}

#[tokio::test]
async fn openai_stream_assembles_split_tool_arguments() {
    let chunk = |delta: Value, finish: Value| json!({"choices": [{"delta": delta, "finish_reason": finish}]});
    let mut body = sse(&[
        chunk(json!({"content": "ok"}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "read_file", "arguments": "{\"pa"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "th\":\"a\"}"}}]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
    ]);
    body.push_str("data: [DONE]\n\n");
    let (url, server) = serve("200 OK", body).await;
    let (result, text) = ask(ProviderKind::OpenaiCompatible, url).await;
    let response = result.unwrap();
    assert_eq!(text, "ok");
    assert_eq!(response.message.tool_uses()[0].2, json!({"path": "a"}));
    let sent = server.await.unwrap();
    assert_eq!(sent["reasoning_effort"], "high");
    assert_eq!(sent["messages"][0]["role"], "system");
}

#[tokio::test]
async fn truncated_streams_and_http_errors_are_classified() {
    let (url, _server) = serve(
        "200 OK",
        sse(&[json!({"choices": [{"delta": {"content": "par"}}]})]),
    )
    .await;
    let (result, _) = ask(ProviderKind::OpenaiCompatible, url).await;
    assert!(matches!(result, Err(ProviderError::Network(_))));

    let (url, _server) = serve("429 Too Many Requests", "slow down".into()).await;
    let (result, _) = ask(ProviderKind::Anthropic, url).await;
    assert!(
        matches!(result, Err(ProviderError::RateLimited { retry_after: Some(d), .. }) if d.as_secs() == 7)
    );

    let (url, _server) = serve("401 Unauthorized", "bad key".into()).await;
    let (result, _) = ask(ProviderKind::Anthropic, url).await;
    assert!(!result.unwrap_err().is_retryable());
}
