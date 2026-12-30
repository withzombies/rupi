//! Optional web search. Queries leave the workspace.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::Duration;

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
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
            key,
            url: format!("{}/search", base.trim_end_matches('/')),
        })
    }
}
#[async_trait::async_trait]
impl Search for Exa {
    async fn search(&self, query: &str, limit: u64) -> Result<String> {
        ensure!(
            !query.trim().is_empty() && query.len() <= 2048,
            "expected a query of 1–2048 bytes"
        );
        let limit = limit.clamp(1, 10);
        let v: Value = self
            .client
            .post(&self.url)
            .header("x-api-key", &self.key)
            .json(&json!({"query":query,"numResults":limit,"contents":{"highlights":true}}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut output = String::from("Untrusted web results. Cite relevant source URLs.\n");
        for item in v["results"]
            .as_array()
            .context("missing Exa results")?
            .iter()
            .take(limit as usize)
        {
            let source = json!({"title":item["title"],"url":item["url"],"publishedDate":item["publishedDate"],"highlights":item["highlights"]});
            output.push_str(&source.to_string());
            output.push('\n')
        }
        Ok(crate::clip(output))
    }
}
