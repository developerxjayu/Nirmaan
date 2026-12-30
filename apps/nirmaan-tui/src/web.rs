//! `/web-search` and the saved API keys.

use nirmaan_core::config::{ProviderConfig, Service};
use nirmaan_core::secrets::Source;

use crate::app::{App, Request};
use crate::commands::{prompt, refresh, Act, Field, Menu, Overlay, Page};

/// Whose key is being managed.
#[derive(Clone, Debug)]
pub struct KeyTarget {
    pub name: String,
    pub account: String,
    pub env: Option<String>,
}

impl KeyTarget {
    pub fn service(app: &App, service: Service) -> Self {
        Self {
            name: service.label().into(),
            account: app.config.web.account(service),
            env: Some(app.config.web.key_env(service).into()),
        }
    }

    pub fn provider(provider: &ProviderConfig) -> Self {
        Self {
            name: provider.name.clone(),
            account: provider.account(),
            env: provider.api_key_env.clone(),
        }
    }
}

/// Where a key comes from, in a few words.
pub fn key_status(app: &App, target: &KeyTarget) -> String {
    match app.secrets.source(target.env.as_deref(), &target.account) {
        Some(Source::Env) => format!("key from {}", target.env.as_deref().unwrap_or("env")),
        Some(source) => format!("key in {}", source.label()),
        None => "no API key".into(),
    }
}

fn service_status(app: &App, service: Service) -> String {
    let web = app.web();
    if !web.config().service(service).enabled {
        "off".into()
    } else if web.key_source(service).is_some() {
        format!(
            "ready · {}",
            key_status(app, &KeyTarget::service(app, service))
        )
    } else if web.usable(service) {
        "ready · your own server, no key".into()
    } else {
        "no API key".into()
    }
}

fn row(label: &str, value: impl Into<String>, act: Act) -> (String, String, Act) {
    (label.into(), value.into(), act)
}

fn on(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

pub fn web_menu(app: &App) -> Menu {
    let config = &app.config.web;
    let searchers = app.web().searchers();
    let search = match searchers.first() {
        Some(first) if config.search.service() == Some(*first) => first.name().to_string(),
        Some(first) => format!("{} · now {}", config.search.label(), first.name()),
        None => format!("{} · nothing set up yet", config.search.label()),
    };
    let mut items = vec![
        row("Web tools", on(config.enabled), Act::WebToggle),
        row("Search with", search, Act::WebSearchChoice),
        row("Read pages with", config.fetch.label(), Act::WebFetchMethod),
        row(
            "Results per search",
            config.results.to_string(),
            Act::WebResults,
        ),
    ];
    for service in Service::ALL {
        items.push(row(
            service.label(),
            service_status(app, service),
            Act::WebService(service),
        ));
    }
    items.push(row(
        "Test connections",
        "one small search with each service that is set up",
        Act::WebTest(None),
    ));
    Menu::page("Web search and page reading", items, Page::Web)
}

pub fn service_menu(app: &App, service: Service) -> Menu {
    let target = KeyTarget::service(app, service);
    let saved = app.secrets.saved(&target.account);
    let config = &app.config.web;
    let mut items = vec![row(
        if saved {
            "Replace API key"
        } else {
            "Add API key"
        },
        format!("get one at {}", service.key_page()),
        Act::KeyEdit(target.clone()),
    )];
    if saved {
        items.push(row("Remove saved key", "", Act::KeyRemove(target.clone())));
    }
    items.push(row(
        "Enabled",
        on(config.service(service).enabled),
        Act::WebEnable(service),
    ));
    items.push(row("Test connection", "", Act::WebTest(Some(service))));
    items.push(row("Server URL", config.url(service), Act::WebUrl(service)));
    items.push(row(
        "Key variable",
        config.key_env(service),
        Act::WebEnv(service),
    ));
    if service == Service::Tavily {
        let depth = if config.deep_search {
            "advanced · 2 credits per search"
        } else {
            "basic · 1 credit per search"
        };
        items.push(row("Search depth", depth, Act::WebDeep));
    }
    let title = format!("{}: {}", service.label(), service_status(app, service));
    Menu::page(title, items, Page::Service(service))
}

/// The model providers, for their keys.
pub fn keys_menu(app: &App) -> Menu {
    let items = app
        .config
        .providers
        .iter()
        .map(|p| {
            let target = KeyTarget::provider(p);
            let status = key_status(app, &target);
            (p.name.clone(), status, Act::Key(target))
        })
        .collect();
    Menu::page("API keys", items, Page::Keys)
}

pub fn key_menu(app: &App, target: &KeyTarget) -> Menu {
    let saved = app.secrets.saved(&target.account);
    let mut items = vec![row(
        if saved {
            "Replace API key"
        } else {
            "Add API key"
        },
        "",
        Act::KeyEdit(target.clone()),
    )];
    if saved {
        items.push(row("Remove saved key", "", Act::KeyRemove(target.clone())));
    }
    let title = format!("{}: {}", target.name, key_status(app, target));
    Menu::page(title, items, Page::Key(target.clone()))
}

/// Ask for a key, shown as dots.
pub fn key_prompt(target: KeyTarget) -> Overlay {
    let title = format!(
        "Paste the {} API key, then Enter (stored on this device, never in the config)",
        target.name
    );
    prompt(title, "", Field::ApiKey(target))
}

pub fn save_key(app: &mut App, target: &KeyTarget, value: &str) {
    if value.trim().is_empty() {
        return;
    }
    let saved = app.secrets.save(&target.account, value);
    let Some(source) = app.report(saved) else {
        return;
    };
    let place = match source {
        Source::Keychain => "the system keychain".to_string(),
        _ => format!(
            "{} (readable only by you; not encrypted)",
            app.secrets.file().display()
        ),
    };
    app.notice(format!("Saved the {} key in {place}.", target.name));
    if let Some(env) = &target.env {
        if std::env::var(env).is_ok_and(|v| !v.is_empty()) {
            app.notice(format!(
                "{env} is set and takes priority over the saved key."
            ));
        }
    }
    refresh(app);
}

pub fn remove_key(app: &mut App, target: &KeyTarget) {
    let result = app.secrets.remove(&target.account);
    if app.report(result).is_some() {
        app.notice(format!("Removed the saved {} key.", target.name));
    }
    refresh(app);
}

/// Try each service and report back when it answers.
pub fn test(app: &mut App, only: Option<Service>) {
    let web = app.web();
    let services: Vec<Service> = match only {
        Some(service) => vec![service],
        None => Service::ALL
            .into_iter()
            .filter(|s| web.usable(*s))
            .collect(),
    };
    if services.is_empty() {
        return app.notice("No search service is set up yet. Add an API key in /web-search.");
    }
    let names: Vec<&str> = services.iter().map(|s| s.label()).collect();
    app.notice(format!("Testing {}…", names.join(", ")));
    for service in services {
        let (web, requests) = (web.clone(), app.requests.clone());
        tokio::spawn(async move {
            let said = match web.test(service).await {
                Ok(answer) => format!("{}: {answer}", service.label()),
                Err(error) => format!("{}: failed: {error}", service.label()),
            };
            let _ = requests.send(Request::Notice(said));
        });
    }
}
