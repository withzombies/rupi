//! Run with cargo run --example plan -- 'How should we test this project?'
use anyhow::{Context, Result};
use rupi::{Agent, Mode, Session, discovery::Config, tools::Workspace};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let prompt = std::env::args()
        .nth(1)
        .context("provide a planning prompt")?;
    let catalog = Config::local()?.discover().await;
    let first = catalog
        .models
        .first()
        .context("no local models advertised")?;
    let model = first.endpoint.model(&first.id);
    let mut agent = Agent::new(Arc::new(model), Workspace::new(".")?);
    agent.instructions = "Cite relevant file paths in your plan.".into();
    let mut session = Session::default();
    let plan = agent.run(&mut session, &prompt, Mode::Plan).await?;
    println!("{plan}");
    Ok(())
}
