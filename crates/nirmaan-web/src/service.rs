//! The search APIs. Each is a request shape and a way to read the answer.

use std::time::Duration;

use nirmaan_core::config::Service;
use reqwest::{redirect, Client, RequestBuilder, Url};
use serde_json::{json, Value};

use crate::address::{self, Reach};
use crate::fetch::{body, cause};
use crate::{extract, Hit};

const MAX_ANSWER: usize = 4 * 1024 * 1024;
const MAX_SNIPPET: usize = 600;

/// Whether a server is on this machine, where plain HTTP is safe.
pub(crate) fn loopback(base: &str) -> bool {
    Url::parse(base).is_ok_and(|url| address::reach(&url) == Ok(Reach::Local))
}

pub(crate) fn client(base: &str) -> Result<Client, String> {
    let mut builder = Client::builder()
        // A redirect could carry the key to another host.
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("Nirmaan/", env!("CARGO_PKG_VERSION")));
    if loopback(base) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}

/// Send, retrying once when the server or the connection failed.
pub(crate) async fn json(request: RequestBuilder) -> Result<Value, String> {
    let again = request.try_clone();
    let first = attempt(request).await;
    match (first, again) {
        (Err((_, true)), Some(again)) => {
            tokio::time::sleep(Duration::from_millis(700)).await;
            attempt(again).await.map_err(|(message, _)| message)
        }
        (first, _) => first.map_err(|(message, _)| message),
    }
}

/// An error also says whether trying again could help.
async fn attempt(request: RequestBuilder) -> Result<Value, (String, bool)> {
    let response = request
        .send()
        .await
        .map_err(|e| (cause(&e), e.is_connect()))?;
    let status = response.status();
    let (bytes, _) = body(response, MAX_ANSWER).await.map_err(|e| (e, true))?;
    let answer: Result<Value, _> = serde_json::from_slice(&bytes);
    if status.is_success() {
        return answer.map_err(|_| ("the answer was not JSON".into(), false));
    }
    let what = match status.as_u16() {
        401 | 403 => "the API key was rejected",
        402 => "the account is out of credits",
        429 => "rate limited",
        _ => "the request failed",
    };
    let detail = answer
        .ok()
        .and_then(|v| detail(&v))
        .map_or(String::new(), |d| format!(": {d}"));
    let message = format!("{what} (HTTP {}){detail}", status.as_u16());
    Err((message, status.is_server_error()))
}

/// The explanation most APIs put somewhere in an error body.
fn detail(value: &Value) -> Option<String> {
    let found = ["error", "message", "detail"]
        .iter()
        .map(|field| &value[*field])
        .find(|v| !v.is_null())?;
    let text = found
        .as_str()
        .or_else(|| found["error"].as_str())
        .or_else(|| found["message"].as_str())
        .or_else(|| found["detail"].as_str())?;
    Some(text.chars().take(200).collect())
}

pub(crate) struct Request<'a> {
    pub service: Service,
    pub base: &'a str,
    pub key: Option<&'a str>,
    pub deep: bool,
    pub query: &'a str,
    pub count: u8,
}

pub(crate) async fn search(request: Request<'_>) -> Result<Vec<Hit>, String> {
    let Request {
        service,
        base,
        key,
        deep,
        query,
        count,
    } = request;
    let client = client(base)?;
    let answer = match service {
        Service::Tavily => {
            let body = json!({
                "query": query,
                "max_results": count,
                "search_depth": if deep { "advanced" } else { "basic" },
            });
            let mut request = client.post(format!("{base}/search")).json(&body);
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            json(request).await?
        }
        Service::Brave => {
            let url = Url::parse_with_params(
                &format!("{base}/res/v1/web/search"),
                &[
                    ("q", query),
                    ("count", &count.to_string()),
                    ("text_decorations", "false"),
                ],
            )
            .map_err(|e| e.to_string())?;
            let mut request = client.get(url).header("Accept", "application/json");
            if let Some(key) = key {
                request = request.header("X-Subscription-Token", key);
            }
            json(request).await?
        }
        Service::Firecrawl => {
            let body = json!({ "query": query, "limit": count });
            let mut request = client.post(format!("{base}/v2/search")).json(&body);
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            json(request).await?
        }
    };
    let mut hits = parse(service, &answer)?;
    hits.truncate(count.into());
    Ok(hits)
}

fn parse(service: Service, answer: &Value) -> Result<Vec<Hit>, String> {
    let (list, snippet): (&Value, &str) = match service {
        Service::Tavily => (&answer["results"], "content"),
        Service::Brave => (&answer["web"]["results"], "description"),
        Service::Firecrawl => {
            let data = &answer["data"];
            let list = if data.is_array() { data } else { &data["web"] };
            (list, "description")
        }
    };
    let Some(list) = list.as_array() else {
        // Brave leaves `web` out when nothing matched.
        if service == Service::Brave && answer["query"].is_object() {
            return Ok(Vec::new());
        }
        let error = detail(answer).unwrap_or_else(|| "no results list in the answer".into());
        return Err(error);
    };
    Ok(list
        .iter()
        .filter_map(|item| {
            let url = item["url"].as_str()?;
            let text = |field: &str| item[field].as_str().map(clean).filter(|t| !t.is_empty());
            Some(Hit {
                title: text("title").unwrap_or_else(|| url.to_string()),
                url: url.chars().filter(|c| !c.is_control()).take(2000).collect(),
                snippet: text(snippet).unwrap_or_default(),
                published: text("published_date")
                    .or_else(|| text("page_age"))
                    .or_else(|| text("age")),
            })
        })
        .collect())
}

/// One line of plain text.
fn clean(text: &str) -> String {
    let text = extract::unescape(&text.replace("<strong>", "").replace("</strong>", ""));
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(MAX_SNIPPET) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}
