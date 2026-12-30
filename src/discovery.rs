//! In-memory model catalog. Only HTTP responses supply model IDs and metadata.
use crate::http::{Api, Endpoint};
use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Config {
    pub providers: BTreeMap<String, Endpoint>,
}
#[derive(Clone)]
pub struct Choice {
    pub vision: Option<bool>,
    pub provider: String,
    pub id: String,
    pub loaded: bool,
    pub endpoint: Endpoint,
    pub context: Option<u64>,
}
impl Choice {
    /// Ollama advertises modalities separately from the model catalog.
    pub async fn check_vision(&mut self) -> Option<bool> {
        if self.vision.is_none() && self.provider == "ollama" {
            self.vision = self.endpoint.ollama_vision(&self.id).await.ok().flatten();
        }
        self.vision
    }
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}
#[derive(Default)]
pub struct Catalog {
    pub models: Vec<Choice>,
    pub errors: Vec<String>,
}
impl Catalog {
    pub fn select(&self, s: &str) -> Result<&Choice> {
        if let Some(m) = self.models.iter().find(|m| m.label() == s) {
            return Ok(m);
        }
        let mut matches = self.models.iter().filter(|m| m.id == s);
        if let Some(first) = matches.next() {
            ensure!(matches.next().is_none(), "ambiguous id; use provider/model");
            return Ok(first);
        }
        s.parse::<usize>()
            .ok()
            .and_then(|i| self.models.get(i.checked_sub(1)?))
            .context("unknown model; list available models with --models")
    }
}
pub fn preset(name: &str) -> Result<(Api, &'static str)> {
    Ok(match name {
        "openai" => (Api::OpenAi, "https://api.openai.com/v1"),
        "anthropic" => (Api::Anthropic, "https://api.anthropic.com/v1"),
        "ollama" => (Api::OpenAi, "http://127.0.0.1:11434/v1"),
        "superalloy" => (Api::OpenAi, "http://127.0.0.1:8080/v1"),
        "local" | "mtplx" | "ds4" => (Api::OpenAi, "http://127.0.0.1:8000/v1"),
        _ => anyhow::bail!("unknown provider {name}; supply --base-url"),
    })
}
impl Config {
    pub fn local() -> Result<Self> {
        let mut config = Self::default();
        for name in ["local", "ollama", "superalloy"] {
            let (api, url) = preset(name)?;
            config
                .providers
                .insert(name.into(), Endpoint::new(api, url, None)?);
        }
        Ok(config)
    }
    pub async fn discover(&self) -> Catalog {
        let mut all = Catalog::default();
        let futures = self.providers.iter().map(|(name, ep)| async move {
            let models = ep.catalog(name == "ollama").await;
            (name, ep, models)
        });
        for (name, ep, result) in join_all(futures).await {
            match result {
                Ok(entries) => {
                    let mut seen = std::collections::HashSet::new();
                    for entry in entries {
                        if entry.id.trim().is_empty() || !seen.insert(entry.id.clone()) {
                            continue;
                        }
                        let mut endpoint = ep.clone();
                        endpoint.effort = endpoint.effort.or(entry.effort);
                        if let Some(limit) = entry.output_limit {
                            endpoint.max_tokens = endpoint.max_tokens.min(limit)
                        }
                        if let Some(context) = entry.context {
                            endpoint.max_tokens = endpoint
                                .max_tokens
                                .min((context / 2).max(1).min(u32::MAX as u64) as u32)
                        }
                        all.models.push(Choice {
                            vision: entry.vision,
                            provider: name.clone(),
                            id: entry.id,
                            loaded: entry.loaded,
                            endpoint,
                            context: entry.context,
                        })
                    }
                }
                Err(e) => all.errors.push(format!("{name}: {e:#}")),
            }
        }
        all.models.sort_by_key(|m| !m.loaded);
        all
    }
}
