//! Web search and page reading, behind one [`Web`] service built from the
//! configuration and the saved keys.
//!
//! What comes back is untrusted text. This crate fetches and tidies it; the
//! tool that hands it to a model says where it came from.

pub mod address;
mod extract;
mod fetch;
pub mod release;
mod service;

use std::sync::Arc;

use nirmaan_core::config::{FetchMethod, Service, WebConfig};
use nirmaan_core::secrets::{Secrets, Source};

pub use address::{target, Reach, Target};
pub use fetch::{Fetched, Page};

/// Longer queries are refused by some services.
const MAX_QUERY: usize = 400;
const MAX_RESULTS: u8 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebError {
    /// Refused on safety grounds; no other route should be tried.
    Blocked(String),
    Failed(String),
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blocked(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for WebError {}

#[derive(Debug, Clone)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub published: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Results {
    pub service: Service,
    pub hits: Vec<Hit>,
    /// Services tried first that failed, and why.
    pub failed: Vec<String>,
}

pub struct Web {
    config: WebConfig,
    secrets: Arc<Secrets>,
}

impl Default for Web {
    fn default() -> Self {
        Self::off()
    }
}

impl Web {
    pub fn new(config: WebConfig, secrets: Arc<Secrets>) -> Self {
        Self { config, secrets }
    }

    /// No web tools, for contexts that must stay offline.
    pub fn off() -> Self {
        let config = WebConfig {
            enabled: false,
            ..WebConfig::default()
        };
        Self::new(
            config,
            Arc::new(Secrets::in_file(std::path::PathBuf::new())),
        )
    }

    pub fn config(&self) -> &WebConfig {
        &self.config
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn secrets(&self) -> &Secrets {
        &self.secrets
    }

    /// Where the key for `service` would come from.
    pub fn key_source(&self, service: Service) -> Option<Source> {
        self.secrets.source(
            Some(self.config.key_env(service)),
            &self.config.account(service),
        )
    }

    /// Whether `service` is on and has what it needs. A server of the user's
    /// own may need no key.
    pub fn usable(&self, service: Service) -> bool {
        let own_server = self.config.url(service) != service.default_base_url();
        self.config.service(service).enabled && (own_server || self.key_source(service).is_some())
    }

    /// The search services to try, the chosen one first.
    pub fn searchers(&self) -> Vec<Service> {
        if !self.config.enabled {
            return Vec::new();
        }
        let first = self.config.search.service();
        let mut order: Vec<Service> = first.into_iter().collect();
        order.extend(Service::ALL.into_iter().filter(|s| Some(*s) != first));
        order.retain(|s| self.usable(*s));
        order
    }

    /// The service's address and key, refusing to send a key unencrypted.
    fn credentials(&self, service: Service) -> Result<(&str, Option<String>), String> {
        let base = self.config.url(service);
        let key = self
            .secrets
            .key(
                Some(self.config.key_env(service)),
                &self.config.account(service),
            )
            .map(|(key, _)| key);
        if key.is_some() && !base.starts_with("https://") && !service::loopback(base) {
            return Err("refusing to send an API key over unencrypted HTTP".into());
        }
        Ok((base, key))
    }

    async fn search_with(
        &self,
        service: Service,
        query: &str,
        count: u8,
    ) -> Result<Vec<Hit>, String> {
        let (base, key) = self.credentials(service)?;
        service::search(service::Request {
            service,
            base,
            key: key.as_deref(),
            deep: self.config.deep_search,
            query,
            count,
        })
        .await
    }

    /// Search with the chosen service, falling back to the others that are set up.
    pub async fn search(&self, query: &str, count: Option<u8>) -> Result<Results, WebError> {
        let query: String = query.trim().chars().take(MAX_QUERY).collect();
        if query.is_empty() {
            return Err(WebError::Failed("the query is empty".into()));
        }
        if self.secrets.found_in(&query) {
            return Err(WebError::Blocked(
                "the query contains an API key, so it was not sent".into(),
            ));
        }
        let count = count.unwrap_or(self.config.results).clamp(1, MAX_RESULTS);
        let mut failed = Vec::new();
        for service in self.searchers() {
            match self.search_with(service, &query, count).await {
                Ok(hits) => {
                    return Ok(Results {
                        service,
                        hits,
                        failed,
                    })
                }
                Err(error) => failed.push(format!("{}: {error}", service.name())),
            }
        }
        Err(WebError::Failed(if failed.is_empty() {
            "web search is not set up; the user can add a key with /web-search".into()
        } else {
            format!("the search failed. {}", failed.join("; "))
        }))
    }

    /// Read a page the way the configuration says.
    pub async fn fetch(&self, target: &Target) -> Result<Fetched, WebError> {
        if self.secrets.found_in(target.url.as_str()) {
            return Err(WebError::Blocked(
                "the URL contains an API key, so it was not requested".into(),
            ));
        }
        // Firecrawl is a service elsewhere: it cannot see this network, and
        // local addresses are not its business.
        let firecrawl = target.reach == Reach::Public && self.usable(Service::Firecrawl);
        match self.config.fetch {
            FetchMethod::Firecrawl if firecrawl => self.scrape(target).await.map(Fetched::Page),
            FetchMethod::Firecrawl if target.reach == Reach::Public => Err(WebError::Failed(
                "pages are set to be read with Firecrawl, which is not set up; see /web-search"
                    .into(),
            )),
            FetchMethod::Auto if firecrawl => {
                let direct = fetch::direct(target).await;
                if !unreadable(&direct) {
                    return direct;
                }
                match self.scrape(target).await {
                    Ok(page) => Ok(Fetched::Page(page)),
                    // What the site itself said is the more useful answer.
                    Err(_) => direct,
                }
            }
            _ => fetch::direct(target).await,
        }
    }

    async fn scrape(&self, target: &Target) -> Result<Page, WebError> {
        let (base, key) = self
            .credentials(Service::Firecrawl)
            .map_err(WebError::Failed)?;
        fetch::firecrawl(base, key.as_deref(), target).await
    }

    /// One small search, to show that a service answers.
    pub async fn test(&self, service: Service) -> Result<String, String> {
        if !self.usable(service) {
            return Err(if self.config.service(service).enabled {
                "no API key".into()
            } else {
                "turned off".into()
            });
        }
        let started = std::time::Instant::now();
        let hits = self
            .search_with(service, "rust programming language", 1)
            .await?;
        let found = if hits.is_empty() { "no" } else { "a" };
        Ok(format!(
            "answered with {found} result in {:.1}s",
            started.elapsed().as_secs_f32()
        ))
    }
}

/// Worth another try through a service that renders pages.
fn unreadable(direct: &Result<Fetched, WebError>) -> bool {
    match direct {
        Ok(Fetched::Moved(_)) | Err(WebError::Blocked(_)) => false,
        Ok(Fetched::Page(page)) => {
            matches!(page.status, 403 | 429 | 503)
                || (page.content_type.contains("html") && page.text.len() < 200)
        }
        Err(WebError::Failed(_)) => true,
    }
}
