//! Reading one page, directly or through Firecrawl.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use reqwest::{redirect, Client, Response, Url};
use serde_json::{json, Value};

use crate::address::{self, Reach, Target};
use crate::{extract, service, WebError};

/// Enough for any page worth reading; the rest is dropped.
const MAX_BYTES: usize = 5 * 1024 * 1024;
const MAX_REDIRECTS: usize = 8;

#[derive(Debug, Clone)]
pub struct Page {
    /// Where it came from, after redirects.
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub title: Option<String>,
    pub text: String,
    /// The download stopped at the size limit.
    pub cut: bool,
    /// How it was read: `direct` or `firecrawl`.
    pub via: &'static str,
}

#[derive(Debug, Clone)]
pub enum Fetched {
    Page(Page),
    /// It sent us to another site, which needs its own permission.
    Moved(String),
}

pub(crate) async fn direct(target: &Target) -> Result<Fetched, WebError> {
    let mut url = target.url.clone();
    for _ in 0..MAX_REDIRECTS {
        let client = client(&url, target.reach).await?;
        let response = client
            .get(url.clone())
            .header(
                ACCEPT,
                "text/markdown,text/html,application/xhtml+xml,text/plain;q=0.9,\
                 application/json;q=0.8,*/*;q=0.5",
            )
            .send()
            .await
            .map_err(|e| WebError::Failed(format!("could not reach {url}: {}", cause(&e))))?;
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok());
        if let (true, Some(location)) = (response.status().is_redirection(), location) {
            let next = url
                .join(location)
                .map_err(|e| WebError::Failed(format!("bad redirect from {url}: {e}")))?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(WebError::Blocked(format!(
                    "{url} redirects to a {} address",
                    next.scheme()
                )));
            }
            let reach = address::reach(&next).map_err(WebError::Blocked)?;
            if reach != target.reach || !same_site(&url, &next) {
                return Ok(Fetched::Moved(next.into()));
            }
            url = next;
            continue;
        }
        return read(response, url).await.map(Fetched::Page);
    }
    Err(WebError::Failed(format!(
        "{} redirects too many times",
        target.url
    )))
}

/// The same place for permission purposes: `http` may become `https`, and
/// `www.` may come or go, but nothing else changes.
fn same_site(from: &Url, to: &Url) -> bool {
    let host = |u: &Url| {
        let host = u.host_str().unwrap_or_default();
        host.strip_prefix("www.").unwrap_or(host).to_string()
    };
    let upgrade = from.scheme() == "http"
        && to.scheme() == "https"
        && from.port().is_none()
        && to.port().is_none();
    let unchanged =
        from.scheme() == to.scheme() && from.port_or_known_default() == to.port_or_known_default();
    host(from) == host(to) && (upgrade || unchanged)
}

/// A client that connects only where the address was checked to lead.
async fn client(url: &Url, reach: Reach) -> Result<Client, WebError> {
    let mut builder = Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("Nirmaan/", env!("CARGO_PKG_VERSION")));
    if reach != Reach::Public {
        builder = builder.no_proxy();
    } else {
        let host = url.host_str().unwrap_or_default();
        let literal = host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
        if !literal {
            let port = url.port_or_known_default().unwrap_or(443);
            match tokio::net::lookup_host((host, port)).await {
                Ok(found) => {
                    let found: Vec<SocketAddr> = found.collect();
                    public_only(host, &found)?;
                    // Pinned, so a second lookup cannot answer differently.
                    let pinned: Vec<SocketAddr> =
                        found.iter().map(|a| SocketAddr::new(a.ip(), 0)).collect();
                    builder = builder.resolve_to_addrs(host, &pinned);
                }
                // A proxy does its own lookups.
                Err(_) if proxied() => {}
                Err(e) => return Err(WebError::Failed(format!("cannot resolve {host}: {e}"))),
            }
        }
    }
    builder.build().map_err(|e| WebError::Failed(e.to_string()))
}

/// A public name must not lead back into this machine or its network.
fn public_only(host: &str, addresses: &[SocketAddr]) -> Result<(), WebError> {
    if addresses.is_empty() {
        return Err(WebError::Failed(format!("{host} has no address")));
    }
    for address in addresses {
        if address::of_ip(address.ip()) != Ok(Reach::Public) {
            return Err(WebError::Blocked(format!(
                "{host} resolves to a local or private address, so it was not fetched. To reach \
                 your own network, use the IP address in the URL."
            )));
        }
    }
    Ok(())
}

fn proxied() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

pub(crate) fn cause(error: &reqwest::Error) -> String {
    nirmaan_core::net::why(error, error.is_timeout(), error.is_connect())
}

/// Read up to `limit` bytes. The flag says there was more.
pub(crate) async fn body(response: Response, limit: usize) -> Result<(Vec<u8>, bool), String> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("the download failed: {}", cause(&e)))?;
        let room = limit - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            return Ok((bytes, true));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, false))
}

async fn read(response: Response, url: Url) -> Result<Page, WebError> {
    let status = response.status().as_u16();
    let header = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let kind = header
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let (bytes, cut) = body(response, MAX_BYTES).await.map_err(WebError::Failed)?;
    let (title, text) = convert(&kind, &header, &bytes, &url);
    Ok(Page {
        url: url.into(),
        status,
        content_type: if kind.is_empty() {
            "unknown type".into()
        } else {
            kind
        },
        title,
        text,
        cut,
        via: "direct",
    })
}

fn convert(kind: &str, header: &str, bytes: &[u8], url: &Url) -> (Option<String>, String) {
    let html = matches!(kind, "text/html" | "application/xhtml+xml")
        || (kind.is_empty() && bytes.trim_ascii_start().starts_with(b"<"));
    let textual = html
        || kind.starts_with("text/")
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
        || matches!(
            kind,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/yaml"
                | "application/x-yaml"
                | "application/toml"
        )
        || (kind.is_empty() && !bytes.contains(&0));
    if !textual {
        let note = format!(
            "[{} bytes of {kind} data; only text can be shown]",
            bytes.len()
        );
        return (None, note);
    }
    let text = decode(header, bytes);
    if html {
        let page = extract::html(&text, url);
        (page.title, page.text)
    } else {
        (None, text)
    }
}

/// By the charset the server declared, else the page's own, else UTF-8.
fn decode(header: &str, bytes: &[u8]) -> String {
    let declared = |text: &str| {
        let text = text.to_ascii_lowercase();
        let after = text.split_once("charset=")?.1;
        let label: String = after
            .trim_start_matches(['"', '\''])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        encoding_rs::Encoding::for_label(label.as_bytes())
    };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]);
    let encoding = declared(header)
        .or_else(|| declared(&head))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(bytes).0.into_owned()
}

/// Firecrawl renders JavaScript and returns Markdown.
pub(crate) async fn firecrawl(
    base: &str,
    key: Option<&str>,
    target: &Target,
) -> Result<Page, WebError> {
    let body = json!({
        "url": target.url.as_str(),
        "formats": ["markdown"],
        "onlyMainContent": true,
    });
    let client = service::client(base).map_err(WebError::Failed)?;
    let mut request = client
        .post(format!("{base}/v2/scrape"))
        .timeout(Duration::from_secs(90))
        .json(&body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let answer = service::json(request).await.map_err(WebError::Failed)?;
    let data = &answer["data"];
    let Some(text) = data["markdown"].as_str() else {
        let error = answer["error"].as_str().unwrap_or("no page came back");
        return Err(WebError::Failed(format!("firecrawl: {error}")));
    };
    let metadata = &data["metadata"];
    let string = |value: &Value| value.as_str().map(String::from);
    Ok(Page {
        url: string(&metadata["url"])
            .or_else(|| string(&metadata["sourceURL"]))
            .unwrap_or_else(|| target.url.to_string()),
        status: metadata["statusCode"].as_u64().unwrap_or(200) as u16,
        content_type: "text/markdown".into(),
        title: string(&metadata["title"]),
        text: text.to_string(),
        cut: false,
        via: "firecrawl",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_name_cannot_lead_inside() {
        let at = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 443);
        assert!(public_only("a.example", &[at("93.184.216.34")]).is_ok());
        for inside in ["127.0.0.1", "10.1.2.3", "169.254.169.254", "::1"] {
            let mixed = [at("93.184.216.34"), at(inside)];
            assert!(public_only("a.example", &mixed).is_err(), "{inside}");
        }
        assert!(public_only("a.example", &[]).is_err());
    }

    #[test]
    fn redirects_stay_on_their_site() {
        let same = |a: &str, b: &str| same_site(&Url::parse(a).unwrap(), &Url::parse(b).unwrap());
        assert!(same("http://a.example/x", "https://a.example/y"));
        assert!(same("https://a.example", "https://www.a.example/en"));
        assert!(!same("https://a.example", "http://a.example"));
        assert!(!same("https://a.example", "https://b.example"));
        assert!(!same("https://a.example", "https://evil.a.example"));
        assert!(!same("http://localhost:3000", "http://localhost:4000"));
    }

    #[test]
    fn decodes_the_declared_charset() {
        assert_eq!(decode("text/plain; charset=ISO-8859-1", b"caf\xe9"), "café");
        assert_eq!(
            decode("text/html", b"<meta charset=\"windows-1252\">\x93hi\x94"),
            "<meta charset=\"windows-1252\">\u{201c}hi\u{201d}"
        );
        assert_eq!(decode("", "naïve".as_bytes()), "naïve");
    }
}
