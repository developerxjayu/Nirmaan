//! "Manage providers": test, change and remove providers and their models.

use std::time::{Duration, Instant};

use nirmaan_core::config::{ModelConfig, ProviderConfig, ThinkingStyle};
use nirmaan_core::Message;
use nirmaan_providers::{connect, Request as ModelRequest};

use crate::app::{App, Request};
use crate::commands::{prompt, refresh, Act, Field, Menu, Overlay, Page};
use crate::web::{key_status, KeyTarget};

/// How long a connection test waits for an answer.
const PATIENCE: Duration = Duration::from_secs(60);

/// What can be chosen on these screens.
#[derive(Clone)]
pub enum Manage {
    List,
    Provider(String),
    /// Try a provider: its current or first model, or else its model list.
    Test(String),
    Url(String),
    KeyVariable(String),
    Remove(String),
    ConfirmRemove(String),
    /// A model, as `provider/id`.
    Model(String),
    TestModel(String),
    Reasoning(String),
    SetReasoning(String, ThinkingStyle),
    Window(String),
    RemoveModel(String),
    ConfirmRemoveModel(String),
}

impl Manage {
    /// Whether the menu it was chosen from stays open beneath what follows.
    pub fn keeps_menu(&self) -> bool {
        matches!(
            self,
            Self::List
                | Self::Provider(_)
                | Self::Model(_)
                | Self::Url(_)
                | Self::KeyVariable(_)
                | Self::Window(_)
        )
    }
}

fn item(label: impl Into<String>, help: impl Into<String>, act: Manage) -> (String, String, Act) {
    (label.into(), help.into(), Act::Manage(act))
}

fn find<'a>(app: &'a App, name: &str) -> Option<&'a ProviderConfig> {
    app.config.providers.iter().find(|p| p.name == name)
}

fn model<'a>(app: &'a App, key: &str) -> Option<&'a ModelConfig> {
    app.config.models.iter().find(|m| m.key() == key)
}

pub fn list(app: &App) -> Menu {
    let items = app
        .config
        .providers
        .iter()
        .map(|p| {
            let models = app.config.models.iter().filter(|m| m.provider == p.name);
            let help = format!(
                "{} · {} · models: {}",
                p.kind.label(),
                key_status(app, &KeyTarget::provider(p)),
                models.count()
            );
            item(p.name.clone(), help, Manage::Provider(p.name.clone()))
        })
        .collect();
    Menu::page("Manage providers", items, Page::Providers)
}

pub fn provider(app: &App, name: &str) -> Menu {
    let page = Page::Provider(name.into());
    let Some(p) = find(app, name) else {
        return Menu::page(format!("{name} was removed"), Vec::new(), page);
    };
    let target = KeyTarget::provider(p);
    let mut items = vec![
        item(
            "Test connection",
            "Sends a very short request",
            Manage::Test(name.into()),
        ),
        item("Server address", p.url(), Manage::Url(name.into())),
        ("API key".into(), key_status(app, &target), Act::Key(target)),
        item(
            "Key variable",
            p.api_key_env.as_deref().unwrap_or("none"),
            Manage::KeyVariable(name.into()),
        ),
        (
            "Add a model from it".into(),
            "Ask the provider, or type an id".into(),
            Act::ModelSource(name.into()),
        ),
    ];
    for m in app.config.models.iter().filter(|m| m.provider == name) {
        let current = match m.key() == app.config.model {
            true => "current · ",
            false => "",
        };
        let help = format!("{current}reasoning: {}", style(m.thinking));
        items.push(item(m.id.clone(), help, Manage::Model(m.key())));
    }
    items.push(item(
        "Remove this provider…",
        "",
        Manage::Remove(name.into()),
    ));
    Menu::page(format!("{name} ({})", p.kind.label()), items, page)
}

pub fn entry(app: &App, key: &str) -> Menu {
    let page = Page::Model(key.into());
    let Some(m) = model(app, key) else {
        return Menu::page(format!("{key} was removed"), Vec::new(), page);
    };
    let window = match m.context_window {
        Some(tokens) => format!("{tokens} tokens"),
        None => "not known; the context budget applies".into(),
    };
    let items = vec![
        (
            "Use this model".into(),
            String::new(),
            Act::Model(key.into()),
        ),
        item(
            "Test this model",
            "Sends a very short request",
            Manage::TestModel(key.into()),
        ),
        item(
            "Reasoning control",
            style(m.thinking),
            Manage::Reasoning(key.into()),
        ),
        item("Context window", window, Manage::Window(key.into())),
        item("Remove this model…", "", Manage::RemoveModel(key.into())),
    ];
    Menu::page(key.to_string(), items, page)
}

fn style(thinking: ThinkingStyle) -> &'static str {
    match thinking {
        ThinkingStyle::None => "none",
        ThinkingStyle::Effort => "effort",
        ThinkingStyle::Budget => "budget",
    }
}

fn open(app: &mut App, menu: Menu) {
    app.overlays.push(Overlay::Menu(menu));
}

pub fn choose(app: &mut App, act: Manage) {
    match act {
        Manage::List => {
            let menu = list(app);
            open(app, menu);
        }
        Manage::Provider(name) => {
            let menu = provider(app, &name);
            open(app, menu);
        }
        Manage::Model(key) => {
            let menu = entry(app, &key);
            open(app, menu);
        }
        Manage::Test(name) => test_provider(app, &name),
        Manage::TestModel(key) => test(app, &key),
        Manage::Url(name) => {
            if let Some(url) = find(app, &name).map(|p| p.url().to_string()) {
                app.overlays.push(prompt(
                    format!("Server address for {name} (empty for the default)"),
                    url,
                    Field::EditUrl(name),
                ));
            }
        }
        Manage::KeyVariable(name) => {
            if let Some(env) = find(app, &name).map(|p| p.api_key_env.clone().unwrap_or_default()) {
                app.overlays.push(prompt(
                    "Environment variable holding the API key (empty for none)",
                    env,
                    Field::EditKeyVariable(name),
                ));
            }
        }
        Manage::Window(key) => {
            if let Some(window) = model(app, &key).map(|m| m.context_window) {
                app.overlays.push(prompt(
                    "Context window in tokens, such as 128000 or 128k (empty if unknown)",
                    window.map_or(String::new(), |w| w.to_string()),
                    Field::EditWindow(key),
                ));
            }
        }
        Manage::Remove(name) => {
            let models = app.config.models.iter().filter(|m| m.provider == name);
            let saved = find(app, &name).is_some_and(|p| app.secrets.saved(&p.account()));
            let key = match saved {
                true => " and delete its saved API key",
                false => "",
            };
            let title = format!(
                "Remove the provider {name} with its {} model(s){key}?",
                models.count()
            );
            let yes = Act::Manage(Manage::ConfirmRemove(name));
            open(app, Menu::confirm(title, "Remove", yes));
        }
        Manage::ConfirmRemove(name) => {
            remove_provider(app, &name);
            let menu = list(app);
            open(app, menu);
        }
        Manage::RemoveModel(key) => {
            let title = format!("Remove {key} from your models?");
            let yes = Act::Manage(Manage::ConfirmRemoveModel(key));
            open(app, Menu::confirm(title, "Remove", yes));
        }
        Manage::ConfirmRemoveModel(key) => {
            let Some(name) = model(app, &key).map(|m| m.provider.clone()) else {
                return;
            };
            app.config.models.retain(|m| m.key() != key);
            app.notice(format!("Removed {key}."));
            let gone = key.clone();
            repair(app, move |model| model == gone);
            app.save_config();
            let menu = provider(app, &name);
            open(app, menu);
        }
        Manage::Reasoning(key) => {
            let items = [
                (ThinkingStyle::None, "No reasoning control"),
                (ThinkingStyle::Effort, "Named effort levels"),
                (ThinkingStyle::Budget, "Token budget (older Claude models)"),
            ]
            .into_iter()
            .map(|(value, about)| {
                item(
                    style(value),
                    about,
                    Manage::SetReasoning(key.clone(), value),
                )
            })
            .collect();
            let title = format!("Reasoning control of {key}");
            open(app, Menu::new(title, items));
        }
        Manage::SetReasoning(key, thinking) => {
            if let Some(m) = app.config.models.iter_mut().find(|m| m.key() == key) {
                m.thinking = thinking;
                m.level = None;
                app.save_config();
            }
            let menu = entry(app, &key);
            open(app, menu);
        }
    }
}

/// Take a provider out, with its models and its saved key.
fn remove_provider(app: &mut App, name: &str) {
    let Some(account) = find(app, name).map(ProviderConfig::account) else {
        return;
    };
    app.config.models.retain(|m| m.provider != name);
    app.config.providers.retain(|p| p.name != name);
    app.notice(format!("Removed the provider {name}."));
    let prefix = format!("{name}/");
    repair(app, move |model| model.starts_with(&prefix));
    app.save_config();
    if app.secrets.saved(&account) {
        let removed = app.secrets.remove(&account);
        app.report(removed);
    }
}

/// Nothing may go on pointing at a model for which `gone` is true.
fn repair(app: &mut App, gone: impl Fn(&str) -> bool) {
    let roles: Vec<String> = app
        .config
        .agents
        .iter()
        .filter(|(_, model)| gone(model))
        .map(|(role, _)| role.clone())
        .collect();
    for role in roles {
        app.config.agents.remove(&role);
        app.notice(format!("The {role} subagent now uses the main model."));
    }
    if gone(&app.config.model) {
        match app.config.models.first().map(ModelConfig::key) {
            Some(next) => {
                app.notice(format!("The current model is now {next}."));
                app.config.model = next;
            }
            None => app.notice("No model is left. Add one with /model."),
        }
    }
}

/// A new server address or key variable, from its prompt.
pub fn submit(app: &mut App, field: Field, value: &str) {
    match field {
        Field::EditUrl(name) => {
            let url = value.trim_end_matches('/');
            if !url.is_empty() && !url.starts_with("https://") && !url.starts_with("http://") {
                return app.notice("The server address must start with https:// or http://.");
            }
            let Some(p) = app.config.providers.iter_mut().find(|p| p.name == name) else {
                return;
            };
            let before = p.account();
            let custom = !url.is_empty() && url != p.kind.default_base_url();
            p.base_url = custom.then(|| url.to_string());
            let after = p.account();
            app.save_config();
            // A saved key is only ever sent to the server it was saved for.
            if before != after && app.secrets.saved(&before) && !app.secrets.saved(&after) {
                app.notice(format!(
                    "The saved key was for the old server and will not be sent to this one. Add \
                     its key under API key if {name} needs one."
                ));
            }
        }
        Field::EditKeyVariable(name) => {
            let plain = value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !plain {
                // The likely mistake is pasting the key here, where it would
                // be saved in the configuration.
                return app.notice(
                    "Enter the name of a variable, such as MY_API_KEY, not the key. Paste a key \
                     under API key.",
                );
            }
            if let Some(p) = app.config.providers.iter_mut().find(|p| p.name == name) {
                p.api_key_env = (!value.is_empty()).then(|| value.to_string());
                app.save_config();
            }
        }
        Field::EditWindow(key) => {
            let Some(window) = tokens(value) else {
                return app.notice("Enter a number of tokens, such as 128000 or 128k.");
            };
            if let Some(m) = app.config.models.iter_mut().find(|m| m.key() == key) {
                m.context_window = window;
                app.save_config();
            }
        }
        _ => return,
    }
    refresh(app);
}

/// `""` is unknown, `128k` is 128,000. `None` for anything else that is not a
/// window of at least 1,000 tokens.
fn tokens(text: &str) -> Option<Option<usize>> {
    let text = text.trim().to_lowercase().replace([',', '_'], "");
    if text.is_empty() {
        return Some(None);
    }
    let number = match text.strip_suffix('k') {
        Some(thousands) => thousands.parse::<usize>().ok()?.checked_mul(1_000)?,
        None => text.parse().ok()?,
    };
    (number >= 1_000).then_some(Some(number))
}

fn test_provider(app: &mut App, name: &str) {
    let mine = |m: &&ModelConfig| m.provider == name;
    let chosen = model(app, &app.config.model)
        .filter(mine)
        .or_else(|| app.config.models.iter().find(mine))
        .map(ModelConfig::key);
    if let Some(key) = chosen {
        return test(app, &key);
    }
    let Some(config) = find(app, name) else {
        return;
    };
    let placeholder = ModelConfig {
        provider: name.into(),
        id: String::new(),
        thinking: ThinkingStyle::None,
        level: None,
        context_window: None,
    };
    let client = connect(config, &placeholder, &app.secrets);
    let (requests, secrets, name) = (app.requests.clone(), app.secrets.clone(), name.to_string());
    app.notice(format!("Testing {name}…"));
    tokio::spawn(async move {
        let listed = match client {
            Ok(client) => match tokio::time::timeout(PATIENCE, client.list_models()).await {
                Ok(listed) => listed.map_err(|e| e.to_string()),
                Err(_) => Err("no answer in time".into()),
            },
            Err(error) => Err(error.to_string()),
        };
        let said = match listed {
            Ok(models) => format!(
                "{name} answered and lists {} models. Listing does not always check the key: add \
                 a model and test it to be sure.",
                models.len()
            ),
            Err(error) => format!("{name}: failed: {error}"),
        };
        let _ = requests.send(Request::Notice(secrets.redact(said)));
    });
}

/// Send one very short request, which checks the address, the key and the model
/// name together.
fn test(app: &mut App, key: &str) {
    let (provider, model) = match app.config.model_named(key) {
        Ok(found) => found,
        Err(error) => return app.notice(error.to_string()),
    };
    // Without reasoning settings, which have rules of their own about sizes.
    let plain = ModelConfig {
        thinking: ThinkingStyle::None,
        level: None,
        ..model.clone()
    };
    let client = connect(provider, &plain, &app.secrets);
    let (requests, secrets, key) = (app.requests.clone(), app.secrets.clone(), key.to_string());
    app.notice(format!("Testing {key}…"));
    tokio::spawn(async move {
        let started = Instant::now();
        let answered = match client {
            Ok(client) => {
                let messages = [Message::user("Reply with the single word OK.")];
                let request = ModelRequest {
                    system: "This is a connection test.",
                    messages: &messages,
                    tools: &[],
                    max_output_tokens: 64,
                };
                match tokio::time::timeout(PATIENCE, client.complete(request, &|_| {})).await {
                    Ok(answered) => answered.map(drop).map_err(|e| e.to_string()),
                    Err(_) => Err("no answer in time".into()),
                }
            }
            Err(error) => Err(error.to_string()),
        };
        let said = match answered {
            Ok(()) => format!(
                "{key}: working. It answered in {:.1} s.",
                started.elapsed().as_secs_f32()
            ),
            Err(error) => format!("{key}: failed: {error}"),
        };
        let _ = requests.send(Request::Notice(secrets.redact(said)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_a_number_of_tokens() {
        assert_eq!(tokens(""), Some(None));
        assert_eq!(tokens("128k"), Some(Some(128_000)));
        assert_eq!(tokens("200,000"), Some(Some(200_000)));
        for bad in ["12", "lots", "-5", "1.5k"] {
            assert_eq!(tokens(bad), None, "{bad}");
        }
    }
}
