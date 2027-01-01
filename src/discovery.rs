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
    pub input_limit: Option<u64>,
    pub output_limit: Option<u32>,
}
impl Choice {
    /// Ollama advertises modalities separately from the model catalog.
    pub async fn check_vision(&mut self) -> Option<bool> {
        if (self.vision.is_none() || self.context.is_none())
            && self.provider == "ollama"
            && let Ok((vision, context)) = self.endpoint.ollama_details(&self.id).await
        {
            self.vision = self.vision.or(vision);
            self.context = self.context.or(context);
            self.cap_output();
        }
        self.vision
    }
    /// Ollama picks the real window when it loads a model, often far below the
    /// architecture's maximum, then silently drops older messages. Returns
    /// true if the known window changed.
    pub async fn check_loaded(&mut self) -> bool {
        if self.loaded || self.provider != "ollama" {
            return false;
        }
        let Ok(Some(context)) = self.endpoint.ollama_loaded(&self.id).await else {
            return false;
        };
        self.loaded = true;
        let changed = context.is_some() && context != self.context;
        self.context = context.or(self.context);
        self.cap_output();
        changed
    }
    /// A context window and a generation limit describe different things.
    /// Leave room for input in a shared window. Never infer an output
    /// ceiling from a limit that applies only to input tokens.
    pub fn cap_output(&mut self) {
        let mut n = self.endpoint.max_tokens;
        if let Some(limit) = self.output_limit {
            n = n.min(limit);
        }
        if let Some(context) = self.context {
            n = n.min((context / 2).clamp(1, u32::MAX as u64) as u32);
        }
        self.endpoint.max_tokens = n;
    }
    pub fn limits(&self) -> String {
        let mut limits = vec![];
        if let Some(n) = self.context {
            let maximum = self.provider == "ollama" && !self.loaded;
            limits.push(format!("{n} ctx{}", if maximum { " max" } else { "" }));
        }
        if let Some(n) = self.input_limit {
            limits.push(format!("{n} input"));
        }
        if limits.is_empty() {
            limits.push("ctx unknown".into());
        }
        limits.push(format!(
            "output {}",
            self.output_limit
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown".into())
        ));
        limits.push(format!("request {}", self.endpoint.max_tokens));
        if let Some(n) = self.endpoint.max_concurrency() {
            limits.push(format!("{n} parallel"));
        }
        if let Some(n) = self.endpoint.suggested_workers() {
            let unit = if n == 1 { "worker" } else { "workers" };
            limits.push(format!("{n} {unit} by default"));
        }
        limits.join(" · ")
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
                        endpoint.profile = entry.profile;
                        if let Some(limit) = entry.max_concurrency
                            && endpoint.max_concurrency().is_none_or(|n| n > limit)
                        {
                            // Already validated against Semaphore::MAX_PERMITS.
                            endpoint
                                .set_max_concurrency(limit)
                                .expect("validated nonzero concurrency");
                        }
                        // These Superalloy models need room for reasoning
                        // and a complete edit. A caller's explicit limit wins.
                        if let Some(profile) = entry.profile
                            && endpoint.requested_max_tokens().is_none()
                            && endpoint.max_tokens == 8192
                        {
                            endpoint.max_tokens = profile.max_tokens;
                        }
                        let mut choice = Choice {
                            vision: entry.vision,
                            provider: name.clone(),
                            id: entry.id,
                            loaded: entry.loaded,
                            endpoint,
                            context: entry.context,
                            output_limit: entry.output_limit,
                            input_limit: entry.input_limit,
                        };
                        choice.cap_output();
                        all.models.push(choice)
                    }
                }
                Err(e) => all.errors.push(format!("{name}: {e:#}")),
            }
        }
        all.models.sort_by_key(|m| !m.loaded);
        all
    }
}
