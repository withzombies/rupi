//! A research agent with a private corpus, custom tool and its own control loop.
//! cargo run --no-default-features --example research -- 'Which result needs replication?'
use anyhow::{Context, Result, bail};
use rupi::{Tool, discovery::Config, sdk::Driver};
use serde_json::json;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let question = std::env::args()
        .nth(1)
        .context("pass a question as one argument")?;
    let catalog = Config::local()?.discover().await;
    let choice = catalog
        .models
        .first()
        .context("no local model advertised")?;
    let model = choice.endpoint.model(&choice.id);
    let mut research = Driver::new(
        Arc::new(model),
        "Consult the sample research notes before answering. Cite note IDs. Distinguish evidence from speculation.",
    );
    // Replace this in-memory index with your own data source.
    let notes = Arc::new([
        "[A] The pilot saw faster retrieval on one machine. Replication is pending.",
        "[B] Three independent runs reproduced the memory measurements.",
    ]);
    research.tools.register(
        Tool::new(
            "search_notes",
            "Search notes by substring. Empty query lists all notes.",
            json!({"query":{"type":"string"}}),
            &["query"],
        ),
        move |args| {
            let notes = notes.clone();
            async move {
                let q = args["query"]
                    .as_str()
                    .context("missing query")?
                    .to_lowercase();
                let matches = notes
                    .iter()
                    .filter(|s| s.to_lowercase().contains(&q))
                    .collect::<Vec<_>>();
                Ok(serde_json::to_string(&matches)?)
            }
        },
    )?;
    research.user(question)?;
    for _ in 0..6 {
        let reply = research.step().await?;
        if reply.calls.is_empty() {
            println!("{}", reply.text);
            return Ok(());
        }
        // Independent lookups can overlap. Keep results in the original order.
        let limit = std::num::NonZeroUsize::new(4).unwrap();
        let results = research.tools.execute_parallel(&reply.calls, limit).await;
        research.results(results)?;
    }
    bail!("research budget exhausted")
}
