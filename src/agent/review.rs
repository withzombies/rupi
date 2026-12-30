//! Persistent mode uses a separate, decision-only model call. A failed
//! review must never replay the work it was reviewing.
use super::*;

/// The lead answered but persistent review could not reach a decision.
/// Downcast the run error to this type to retrieve the unreviewed answer.
/// The session retains it along with the completed tool exchanges.
#[derive(Debug)]
pub struct ReviewFailed {
    pub answer: String,
}

impl std::fmt::Display for ReviewFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("persistent review failed")
    }
}

pub(super) enum Decision {
    Recommend { action: String, reason: String },
    Stop(String),
}

fn parse(reply: Reply) -> Result<Decision> {
    let [call] = reply.calls.as_slice() else {
        bail!("review must call exactly one of recommend or stop")
    };
    let reason = field(&call.args, "reason")?.trim();
    ensure!(!reason.is_empty(), "empty review reason");
    match call.name.as_str() {
        "recommend" => {
            let action = field(&call.args, "action")?.trim();
            ensure!(!action.is_empty(), "empty recommendation");
            Ok(Decision::Recommend {
                action: action.into(),
                reason: reason.into(),
            })
        }
        "stop" => {
            let status = field(&call.args, "status")?;
            ensure!(
                matches!(status, "complete" | "blocked"),
                "invalid review status"
            );
            Ok(Decision::Stop(format!("{status}: {reason}")))
        }
        _ => bail!("unexpected review tool"),
    }
}

impl Agent {
    pub(super) async fn review(&self, history: &[Message], objective: &str) -> Result<Decision> {
        let string = json!({"type":"string"});
        let tools = [
            Tool::new(
                "recommend",
                "Propose the single most useful unfinished action.",
                json!({"action":string,"reason":string}),
                &["action", "reason"],
            ),
            Tool::new(
                "stop",
                "Stop if verified complete or blocked.",
                json!({"status":{"type":"string","enum":["complete","blocked"]},"reason":string}),
                &["status", "reason"],
            ),
        ];
        let mut messages = history.to_vec();
        messages.push(Message::User(format!(
            "Original request: {objective}\nIf asked to keep going, what should the agent do next?"
        )));
        self.observer.event("lead", Event::Review);
        for attempt in 0..=1 {
            let access = match self.current_access() {
                Access::Read => "Read-only. No commands or edits.",
                Access::Write => "File edits allowed. Bash unavailable.",
                Access::Ask => "Edits and commands require approval.",
                Access::All => "File edits and sandboxed Bash available.",
            };
            let instructions = format!(
                "Review the last answer against the request and tool results. Check tests, paths, numbers and claims. Recommend one concrete action for a material gap. Respect scope and denied permissions. Stop if complete, blocked or repeating work. Call exactly one of recommend or stop. {access}"
            );
            let result = sdk::infer(
                &*self.model,
                &*self.observer,
                "review",
                &instructions,
                &messages,
                &tools,
                StepOptions {
                    require_tool: true,
                    max_tokens: Some(if attempt == 0 { 2048 } else { 4096 }),
                },
            )
            .await;
            match result {
                Ok(reply) => match parse(reply) {
                    Ok(decision) => return Ok(decision),
                    Err(error) if attempt > 0 => {
                        return Err(error.context("invalid persistent review"));
                    }
                    Err(_) => (),
                },
                Err(e)
                    if attempt == 0
                        && (e.is::<http::OutputLimit>() || e.is::<sdk::InvalidCall>()) => {}
                Err(e) => return Err(e),
            }
            self.observer.event(
                "lead",
                Event::Next("Incomplete review. Retrying the review once."),
            );
            messages.push(Message::User("Your last review was incomplete. Call recommend with action and reason, or stop with status and reason. Be brief.".into()));
        }
        unreachable!()
    }
}
