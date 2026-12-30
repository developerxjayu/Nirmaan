use std::time::Duration;

use futures_util::StreamExt;
use nirmaan_core::config::{ProviderConfig, ProviderKind};
use nirmaan_core::secrets::Secrets;
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::Value;

use crate::ProviderError;

pub(crate) struct Http {
    client: reqwest::Client,
    base: String,
    kind: ProviderKind,
    key: Option<String>,
}

impl Http {
    pub fn new(config: &ProviderConfig, secrets: &Secrets) -> Result<Self, ProviderError> {
        let base = config.url().to_string();
        if base.is_empty() {
            return Err(ProviderError::Config(format!(
                "provider `{}` needs a base_url",
                config.name
            )));
        }
        // The environment variable wins; a saved key stands in for it.
        let key = secrets
            .key(config.api_key_env.as_deref(), &config.account())
            .map(|(key, _)| key);
        if let (None, Some(env)) = (&key, &config.api_key_env) {
            return Err(ProviderError::Config(format!(
                "no API key for `{}`: save one with `nirmaan keys set {}` (or /model → API keys), \
                 or set the {env} environment variable",
                config.name, config.name
            )));
        }
        let loopback = is_loopback(&base);
        if key.is_some() && !loopback && !base.starts_with("https://") {
            return Err(ProviderError::Config(
                "refusing to send an API key over unencrypted HTTP".into(),
            ));
        }
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(300))
            // A redirect could carry the key to another host.
            .redirect(reqwest::redirect::Policy::none())
            // Compressed event streams arrive in lumps.
            .no_gzip();
        if loopback {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder
                .build()
                .map_err(|e| ProviderError::Config(e.to_string()))?,
            base,
            kind: config.kind,
            key,
        })
    }

    pub fn post(&self, path: &str, body: &Value) -> RequestBuilder {
        self.authorize(self.client.post(format!("{}{path}", self.base)))
            .json(body)
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.authorize(self.client.get(format!("{}{path}", self.base)))
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match (self.kind, &self.key) {
            (ProviderKind::Anthropic, Some(key)) => request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            (_, Some(key)) => request.bearer_auth(key),
            (_, None) => request,
        }
    }

    /// The key is removed before the text is cut, so a cut cannot leave part of it.
    fn scrub(&self, text: &str) -> String {
        let clean = match &self.key {
            Some(key) => text.replace(key.as_str(), "[redacted]"),
            None => text.to_string(),
        };
        clean.chars().take(600).collect()
    }

    /// Which server could not be reached, and why.
    fn unreachable(&self, error: reqwest::Error) -> ProviderError {
        let why = nirmaan_core::net::why(&error, error.is_timeout(), error.is_connect());
        // The path and query stay out: only the server matters here.
        let server = error
            .url()
            .map(|url| format!("{}: ", url.origin().ascii_serialization()))
            .unwrap_or_default();
        ProviderError::Network(self.scrub(&format!("{server}{why}")))
    }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ProviderError> {
        let response = request.send().await.map_err(|e| self.unreachable(e))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .map(Duration::from_secs);
        let body = response.text().await.unwrap_or_default();
        let message = format!("HTTP {}: {}", status.as_u16(), self.scrub(&body));
        Err(classify(status, &body.to_lowercase(), message, retry_after))
    }

    /// Call `on_data` with each server-sent event payload until it returns `true`.
    pub async fn events(
        &self,
        response: Response,
        mut on_data: impl FnMut(&str) -> Result<bool, ProviderError> + Send,
    ) -> Result<(), ProviderError> {
        let mut stream = response.bytes_stream();
        let mut buffer: Vec<u8> = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| self.unreachable(e))?;
            buffer.extend_from_slice(&chunk);
            // Decode whole lines only, so split UTF-8 sequences stay intact.
            while let Some(end) = buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                if let Some(data) = line.trim_end().strip_prefix("data:") {
                    if on_data(data.trim_start())? {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

/// Plain HTTP to this machine. The host is parsed, so that
/// `localhost.example.com` does not count.
fn is_loopback(base: &str) -> bool {
    reqwest::Url::parse(base).is_ok_and(|url| {
        url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    })
}

fn classify(
    status: StatusCode,
    body: &str,
    message: String,
    retry_after: Option<Duration>,
) -> ProviderError {
    let too_long = [
        "context_length",
        "context window",
        "maximum context",
        "prompt is too long",
    ];
    match status.as_u16() {
        401 | 403 => ProviderError::Auth(message),
        // An exhausted quota will not recover by waiting.
        429 if body.contains("insufficient_quota") => ProviderError::Invalid(message),
        429 => ProviderError::RateLimited {
            message,
            retry_after,
        },
        408 | 500..=599 => ProviderError::Server(message),
        413 => ProviderError::ContextTooLong(message),
        400 if too_long.iter().any(|t| body.contains(t)) => ProviderError::ContextTooLong(message),
        _ => ProviderError::Invalid(message),
    }
}

/// Tool arguments as an object, keeping unparseable text visible to the model.
pub(crate) fn arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return serde_json::json!({});
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(value @ Value::Object(_)) => value,
        _ => serde_json::json!({ "_invalid_arguments": raw }),
    }
}

#[cfg(test)]
mod tests {
    use super::is_loopback;

    #[test]
    fn only_this_machine_counts_as_loopback() {
        assert!(is_loopback("http://localhost:11434/v1"));
        assert!(is_loopback("http://127.0.0.1:8000"));
        assert!(is_loopback("http://[::1]:8000/v1"));
        assert!(!is_loopback("http://localhost.example.com/v1"));
        assert!(!is_loopback("http://127.0.0.1.example.com/v1"));
        assert!(!is_loopback("http://localhost@example.com/v1"));
        assert!(!is_loopback("https://localhost/v1"));
    }
}
