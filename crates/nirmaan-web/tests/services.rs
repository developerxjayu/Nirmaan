//! The search services and page reading, against a local stand-in server. No
//! real service is contacted and no real key is used.

use std::sync::{Arc, Mutex};

use nirmaan_core::config::{FetchMethod, SearchChoice, Service, WebConfig};
use nirmaan_core::secrets::Secrets;
use nirmaan_web::{Fetched, Page, Web, WebError};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Status, content type, extra header lines and body for a request.
type Reply = (u16, &'static str, String, Vec<u8>);

fn ok_json(value: Value) -> Reply {
    (
        200,
        "application/json",
        String::new(),
        value.to_string().into_bytes(),
    )
}

/// Serve `respond` until the test ends; returns the address and what arrived.
async fn server(
    respond: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (log, respond) = (seen.clone(), Arc::new(respond));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (log, respond) = (log.clone(), respond.clone());
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    request.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&request);
                    let Some(head) = text.find("\r\n\r\n") else {
                        if n == 0 {
                            return;
                        }
                        continue;
                    };
                    let length: usize = text[..head]
                        .lines()
                        .find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    if request.len() >= head + 4 + length || n == 0 {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let (status, kind, headers, body) = respond(&request);
                log.lock().unwrap().push(request);
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\n{headers}\
                     content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    (base, seen)
}

/// A web service whose keys are saved in a temporary file.
fn web(config: WebConfig, keys: &[(Service, &str)]) -> (Web, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Secrets::in_file(dir.path().join("secrets.toml"));
    for (service, key) in keys {
        secrets.save(&config.account(*service), key).unwrap();
    }
    (Web::new(config, Arc::new(secrets)), dir)
}

/// Point a service at the stand-in, with a variable no test machine sets.
fn at(config: &mut WebConfig, service: Service, base: &str) {
    let setting = config.service_mut(service);
    setting.base_url = Some(base.into());
    setting.api_key_env = Some(format!("NIRMAAN_TEST_UNSET_{}", service.name()));
}

/// Only the services named are switched on, whatever the environment holds.
fn only(services: &[(Service, &str)]) -> WebConfig {
    let mut config = WebConfig::default();
    for service in Service::ALL {
        config.service_mut(service).enabled = false;
    }
    for (service, base) in services {
        config.service_mut(*service).enabled = true;
        at(&mut config, *service, base);
    }
    config
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().find_map(|line| {
        let (found, value) = line.split_once(':')?;
        found.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn body(request: &str) -> Value {
    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[tokio::test]
async fn each_service_is_asked_its_own_way() {
    let (base, seen) = server(|request| {
        if request.starts_with("POST /search ") {
            ok_json(json!({"results": [
                {"title": "Tavily hit", "url": "https://t.example/a",
                 "content": "About   the\nthing", "published_date": "2026-11-02"}
            ]}))
        } else if request.starts_with("GET /res/v1/web/search?") {
            ok_json(json!({"web": {"results": [
                {"title": "Brave <strong>hit</strong>", "url": "https://b.example/",
                 "description": "A &amp; B", "age": "3 days ago"}
            ]}}))
        } else {
            ok_json(json!({"success": true, "data": {"web": [
                {"title": "Firecrawl hit", "url": "https://f.example/", "description": "d"}
            ]}}))
        }
    })
    .await;

    for service in Service::ALL {
        let (web, _dir) = web(only(&[(service, &base)]), &[(service, "secret-key-123456")]);
        let results = web.search("rust async", Some(3)).await.unwrap();
        assert_eq!(results.service, service);
        assert_eq!(results.hits.len(), 1);
        let hit = &results.hits[0];
        match service {
            Service::Tavily => {
                assert_eq!(hit.snippet, "About the thing");
                assert_eq!(hit.published.as_deref(), Some("2026-11-02"));
            }
            Service::Brave => {
                assert_eq!(
                    (hit.title.as_str(), hit.snippet.as_str()),
                    ("Brave hit", "A & B")
                );
                assert_eq!(hit.published.as_deref(), Some("3 days ago"));
            }
            Service::Firecrawl => assert_eq!(hit.url, "https://f.example/"),
        }
    }

    let seen = seen.lock().unwrap();
    assert_eq!(
        header(&seen[0], "authorization"),
        Some("Bearer secret-key-123456")
    );
    assert_eq!(
        body(&seen[0]),
        json!({"query": "rust async", "max_results": 3, "search_depth": "basic"})
    );
    assert!(
        seen[1].starts_with("GET /res/v1/web/search?q=rust+async&count=3&"),
        "{}",
        seen[1]
    );
    assert_eq!(
        header(&seen[1], "x-subscription-token"),
        Some("secret-key-123456")
    );
    assert!(seen[2].starts_with("POST /v2/search "));
    assert_eq!(body(&seen[2]), json!({"query": "rust async", "limit": 3}));
}

#[tokio::test]
async fn a_failing_service_hands_over_to_the_next() {
    let (rejecting, _) = server(|_| {
        (
            401,
            "application/json",
            String::new(),
            json!({"detail": {"error": "invalid api key"}})
                .to_string()
                .into_bytes(),
        )
    })
    .await;
    let (working, _) = server(|_| {
        ok_json(json!({"web": {"results": [{"title": "t", "url": "https://x.example"}]}}))
    })
    .await;
    let mut config = only(&[(Service::Tavily, &rejecting), (Service::Brave, &working)]);
    let keys = [
        (Service::Tavily, "tvly-key-000000"),
        (Service::Brave, "brave-key-000000"),
    ];
    let (service, _dir) = web(config.clone(), &keys);
    let results = service.search("q", None).await.unwrap();
    assert_eq!(results.service, Service::Brave);
    assert_eq!(results.failed.len(), 1);
    assert!(
        results.failed[0].contains("the API key was rejected")
            && results.failed[0].contains("invalid api key"),
        "{}",
        results.failed[0]
    );

    // The chosen service is tried first.
    config.search = SearchChoice::Brave;
    let (service, _dir) = web(config, &keys);
    assert_eq!(service.searchers(), [Service::Brave, Service::Tavily]);
    assert!(service.search("q", None).await.unwrap().failed.is_empty());
}

#[tokio::test]
async fn nothing_set_up_or_a_key_in_the_query_sends_nothing() {
    let (none, _dir) = web(only(&[]), &[]);
    let error = none.search("q", None).await.unwrap_err().to_string();
    assert!(error.contains("/web-search"), "{error}");

    let (base, seen) = server(|_| ok_json(json!({"results": []}))).await;
    let (web, _dir) = web(
        only(&[(Service::Tavily, &base)]),
        &[(Service::Tavily, "tvly-key-111111")],
    );
    let error = web
        .search("why does tvly-key-111111 fail", None)
        .await
        .unwrap_err();
    assert!(matches!(error, WebError::Blocked(_)), "{error:?}");
    let target = nirmaan_web::target(&format!("{base}/?k=tvly-key-111111")).unwrap();
    assert!(matches!(
        web.fetch(&target).await,
        Err(WebError::Blocked(_))
    ));
    assert!(seen.lock().unwrap().is_empty());
}

fn page(fetched: Fetched) -> Page {
    match fetched {
        Fetched::Page(page) => page,
        Fetched::Moved(to) => panic!("moved to {to}"),
    }
}

#[tokio::test]
async fn reads_pages_and_follows_only_redirects_that_stay() {
    let (base, _) = server(|request| {
        let path = request.split_whitespace().nth(1).unwrap_or_default();
        let none = String::new;
        match path {
            "/old" => (301, "text/plain", "location: /docs\r\n".into(), Vec::new()),
            "/away" => (
                302,
                "text/plain",
                "location: https://elsewhere.example/x\r\n".into(),
                Vec::new(),
            ),
            "/metadata" => (
                302,
                "text/plain",
                "location: http://169.254.169.254/latest/\r\n".into(),
                Vec::new(),
            ),
            "/loop" => (302, "text/plain", "location: /loop\r\n".into(), Vec::new()),
            "/docs" => (
                200,
                "text/html; charset=utf-8",
                none(),
                b"<html><head><title>Docs</title></head><body><h1>Install</h1>\
                  <p>Run <code>cargo add thing</code>.</p><a href=\"/next\">next</a></body></html>"
                    .to_vec(),
            ),
            "/image" => (200, "image/png", none(), vec![0x89, b'P', b'N', b'G', 0, 1]),
            "/huge" => (200, "text/plain", none(), vec![b'a'; 6 * 1024 * 1024]),
            "/api" => (
                500,
                "application/json",
                none(),
                br#"{"oops": true}"#.to_vec(),
            ),
            _ => (404, "text/plain", none(), b"nothing here".to_vec()),
        }
    })
    .await;
    let (web, _dir) = web(only(&[]), &[]);
    let fetch = |path: &str| {
        let target = nirmaan_web::target(&format!("{base}{path}")).unwrap();
        let web = &web;
        async move { web.fetch(&target).await }
    };

    let docs = page(fetch("/old").await.unwrap());
    assert!(docs.url.ends_with("/docs"), "{}", docs.url);
    assert_eq!(docs.title.as_deref(), Some("Docs"));
    assert!(docs.text.contains("# Install") && docs.text.contains("`cargo add thing`"));
    assert!(
        docs.text.contains(&format!("[next]({base}/next)")),
        "{}",
        docs.text
    );

    match fetch("/away").await.unwrap() {
        Fetched::Moved(to) => assert_eq!(to, "https://elsewhere.example/x"),
        Fetched::Page(page) => panic!("followed to {}", page.url),
    }
    assert!(matches!(
        fetch("/metadata").await,
        Err(WebError::Blocked(_))
    ));
    let error = fetch("/loop").await.unwrap_err().to_string();
    assert!(error.contains("too many times"), "{error}");

    let image = page(fetch("/image").await.unwrap());
    assert_eq!(
        image.text,
        "[6 bytes of image/png data; only text can be shown]"
    );
    let huge = page(fetch("/huge").await.unwrap());
    assert!(huge.cut);
    assert_eq!(huge.text.len(), 5 * 1024 * 1024);
    let api = page(fetch("/api").await.unwrap());
    assert_eq!((api.status, api.text.as_str()), (500, r#"{"oops": true}"#));
    assert_eq!(page(fetch("/missing").await.unwrap()).status, 404);
}

#[tokio::test]
async fn firecrawl_reads_public_pages_only() {
    let (base, seen) = server(|_| {
        ok_json(json!({"success": true, "data": {
            "markdown": "# Rendered",
            "metadata": {"title": "T", "sourceURL": "https://app.example/", "statusCode": 200}
        }}))
    })
    .await;
    let mut config = only(&[(Service::Firecrawl, &base)]);
    config.fetch = FetchMethod::Firecrawl;
    // A server of the user's own needs no key.
    let (web, _dir) = web(config, &[]);
    let target = nirmaan_web::target("https://app.example/").unwrap();
    let rendered = page(web.fetch(&target).await.unwrap());
    assert_eq!(
        (rendered.text.as_str(), rendered.via),
        ("# Rendered", "firecrawl")
    );
    assert_eq!(header(&seen.lock().unwrap()[0], "authorization"), None);
    assert_eq!(
        body(&seen.lock().unwrap()[0]),
        json!({"url": "https://app.example/", "formats": ["markdown"], "onlyMainContent": true})
    );

    // A local address is read directly: it is not the service's business.
    let target = nirmaan_web::target(&format!("{base}/status")).unwrap();
    assert_eq!(page(web.fetch(&target).await.unwrap()).via, "direct");
}

#[tokio::test]
async fn a_key_is_never_sent_unencrypted_to_another_machine() {
    let mut config = only(&[(Service::Tavily, "http://search.internal.example")]);
    config.tavily.base_url = Some("http://search.internal.example".into());
    let (web, _dir) = web(config, &[(Service::Tavily, "tvly-key-222222")]);
    let error = web.search("q", None).await.unwrap_err().to_string();
    assert!(error.contains("unencrypted"), "{error}");
}

#[tokio::test]
async fn testing_a_service_reports_what_happened() {
    let (base, _) = server(|_| ok_json(json!({"results": []}))).await;
    let (ready, _dir) = web(only(&[(Service::Tavily, &base)]), &[]);
    let said = ready.test(Service::Tavily).await.unwrap();
    assert!(said.starts_with("answered with no result in"), "{said}");
    assert_eq!(ready.test(Service::Brave).await.unwrap_err(), "turned off");
    let (plain, _dir) = web(WebConfig::default(), &[]);
    if std::env::var_os("BRAVE_API_KEY").is_none() {
        assert_eq!(plain.test(Service::Brave).await.unwrap_err(), "no API key");
    }
}
