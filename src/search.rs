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
}
pub struct Exa {
    client: reqwest::Client,
    key: String,
    url: String,
}
impl Exa {
    pub fn new(key: String, base: &str) -> Result<Self> {
        ensure!(!key.trim().is_empty(), "missing Exa API key");
        Ok(Self {
            client: crate::http::client_builder(&reqwest::Url::parse(base)?)?
                .timeout(Duration::from_secs(30))
                .build()?,
            key,
            url: format!("{}/search", base.trim_end_matches('/')),
        })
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
            .post(&self.url)
            .header("x-api-key", &self.key)
            .json(&json!({"query":query,"numResults":limit,"contents":{"highlights":true}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        response.results.truncate(limit as usize);
        Ok(response.results)
    }
}
#[async_trait::async_trait]
impl Search for Exa {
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
