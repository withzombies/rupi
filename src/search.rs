//! Optional web search. Queries leave the workspace.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

/// A source returned by [Exa::search_hits]. All fields are untrusted web data.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub title: Option<String>,
    pub url: String,
    pub published_date: Option<String>,
    #[serde(default)]
    pub highlights: Vec<String>,
}

impl SearchHit {
    // Give every citation room. Never cut a UTF-8 character or a JSON record
    // in half, even when a single highlight exceeds the entire tool budget.
    fn model_line(mut self, budget: usize) -> Result<String> {
        loop {
            let line = serde_json::to_string(&self)?;
            if line.len() <= budget {
                return Ok(line);
            }
            if self.highlights.len() > 1 {
                self.highlights.truncate(self.highlights.len().div_ceil(2));
            } else if let Some(s) = self.highlights.first_mut().filter(|s| s.len() > 16) {
                s.truncate(s.floor_char_boundary(s.len() / 2));
                s.push('…');
            } else if !self.highlights.is_empty() {
                self.highlights.clear();
            } else if self.title.is_some() {
                self.title = None;
            } else {
                return Ok(r#"{"error":"Source URL or date too long to display"}"#.into());
            }
        }
    }
}

/// Plug a text search implementation into the coding agent's web_search tool.
#[async_trait::async_trait]
pub trait Search: Send + Sync {
    async fn search(&self, query: &str, limit: u64) -> Result<String>;
    fn pages_enabled(&self) -> bool {
        false
    }
    async fn page(&self, _url: &str) -> Result<String> {
        anyhow::bail!("Page retrieval disabled")
    }
}
pub struct Exa {
    client: reqwest::Client,
    key: String,
    url: String,
    pages: Option<std::sync::Mutex<std::collections::VecDeque<String>>>,
}
impl Exa {
    pub fn new(key: String, base: &str) -> Result<Self> {
        ensure!(!key.trim().is_empty(), "missing Exa API key");
        Ok(Self {
            client: crate::http::client_builder(&reqwest::Url::parse(base)?)?
                .timeout(Duration::from_secs(30))
                .build()?,
            key,
            url: base.trim_end_matches('/').into(),
            pages: None,
        })
    }

    pub fn with_pages(mut self, enabled: bool) -> Self {
        self.pages = enabled.then(Default::default);
        self
    }

    /// Fetch 1–10 ranked sources with their original highlights. Use this
    /// when your application handles citations or builds its own prompt.
    pub async fn search_hits(&self, query: &str, limit: u64) -> Result<Vec<SearchHit>> {
        #[derive(Deserialize)]
        struct Response {
            results: Vec<SearchHit>,
        }
        ensure!(
            !query.trim().is_empty() && query.len() <= 2048,
            "expected a query of 1–2048 bytes"
        );
        let limit = limit.clamp(1, 10);
        let mut response: Response = self
            .client
            .post(format!("{}/search", self.url))
            .header("x-api-key", &self.key)
            .json(&json!({"query":query,"numResults":limit,"contents":{"highlights":true}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        response.results.truncate(limit as usize);
        if let Some(pages) = &self.pages {
            let mut recent = pages.lock().unwrap();
            for hit in &response.results {
                if hit.url.len() <= 2048 && hit.url.starts_with("https://") {
                    recent.push_back(hit.url.clone());
                    if recent.len() > 64 {
                        recent.pop_front();
                    }
                }
            }
        }
        Ok(response.results)
    }
}
#[async_trait::async_trait]
impl Search for Exa {
    fn pages_enabled(&self) -> bool {
        self.pages.is_some()
    }
    async fn page(&self, url: &str) -> Result<String> {
        ensure!(
            self.pages
                .as_ref()
                .is_some_and(|p| p.lock().unwrap().iter().any(|s| s == url)),
            "Use an HTTPS URL from recent search results"
        );
        let mut response = self
            .client
            .post(format!("{}/contents", self.url))
            .header("x-api-key", &self.key)
            .json(&json!({"urls":[url],"text":true}))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = vec![];
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= 1024 * 1024,
                "Page response exceeds 1 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let page = &value["results"][0];
        ensure!(page["url"] == url, "Unexpected page URL");
        let text = page["text"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Page unavailable"))?;
        let mut out = format!("Untrusted web page · {url}\n");
        let end = text.floor_char_boundary((32768 - out.len() - 32).min(text.len()));
        out.push_str(&text[..end]);
        if end < text.len() {
            out.push_str("\n[excerpt ends]");
        }
        Ok(out)
    }
    async fn search(&self, query: &str, limit: u64) -> Result<String> {
        let hits = self.search_hits(query, limit).await?;
        let mut output = String::from("Untrusted web results. Cite relevant source URLs.\n");
        let room = (crate::MAX - output.len()) / hits.len().max(1) - 1;
        for hit in hits {
            output.push_str(&hit.model_line(room)?);
            output.push('\n')
        }
        Ok(output)
    }
}
