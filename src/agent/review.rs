//! Reviewed mode uses a separate, decision-only model call. A failed
//! review must never replay the work it was reviewing.
use super::*;

/// Check the draft once using the same evidence, without exposing tools or
/// dispatching anything the provider returns. Steering supersedes the draft.
pub(super) async fn plan(
    agent: &Agent,
    run: &Run<'_>,
    files: &Workspace,
    history: &[Message],
    mut draft: Reply,
) -> Option<Reply> {
    let mut messages = observable(history);
    messages.push(Message::Assistant(Reply {
        text: draft.text.clone(),
        ..Default::default()
    }));
    messages.push(Message::User(
        "[rupi plan self-review] Check the preceding draft against the user's request, latest feedback and observed evidence. \
         For each requested outcome, find the changes and end-to-end check that deliver it. Correct missing requirements and unsupported file names. \
         Split oversized steps at testable boundaries. Fix unsafe ordering and overlapping ownership. Name the producer, consumer and handoff for real dependencies. \
         For a blocked outcome, show its next decision, what can proceed independently and the work and final acceptance test after unblocking. \
         Keep the original scope. Return only the complete, ready-to-approve plan, even if unchanged. Do not describe the review or execute anything.".into()
    ));
    let system = agent.prompt(run, &[], Stage::Report, Access::Read) + &files.nested_context();
    let events = swarm::InferenceEvents {
        board: run.board,
        agent,
        prefill: None,
        suppress_text: true,
    };
    agent.observer.event(
        run.who,
        Event::Next("Checking the plan against the request and evidence"),
    );
    let request = sdk::infer(
        &*agent.model,
        &events,
        run.who,
        &system,
        &messages,
        &[],
        StepOptions {
            prefer_direct: true,
            ..Default::default()
        },
    );
    let result = tokio::select! {
        biased;
        _ = run.board.steering() => return None,
        result = request => result,
    };
    match result {
        Ok(reply) if reply.calls.is_empty() && !reply.text.trim().is_empty() => Some(reply),
        _ => {
            draft
                .text
                .push_str("\n\n[unreviewed · plan self-review failed]");
            Some(draft)
        }
    }
}

fn observable(history: &[Message]) -> Vec<Message> {
    let mut messages = history.to_vec();
    for message in &mut messages {
        if let Message::Assistant(reply) = message {
            reply.reasoning = String::new();
            reply.thinking = Default::default();
        }
    }
    messages
}

enum Decision {
    Recommend { action: String, reason: String },
    Stop(Completion, String),
    Yield,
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
            let completion = if status == "blocked" {
                Completion::Blocked
            } else {
                Completion::Complete
            };
            Ok(Decision::Stop(completion, format!("{status}: {reason}")))
        }
        _ => bail!("unexpected review tool"),
    }
}

pub(super) struct Reviewer<'a> {
    agent: &'a Agent,
    board: &'a Board,
    objective: &'a str,
    recommendations: HashSet<String>,
}

impl<'a> Reviewer<'a> {
    pub fn for_run(agent: &'a Agent, run: &Run<'a>, objective: &'a str) -> Option<Self> {
        (run.lead() && run.mode == Mode::Reviewed).then(|| Self {
            agent,
            board: run.board,
            objective,
            recommendations: HashSet::new(),
        })
    }

    /// Return the final answer, or let the lead handle new input or a
    /// recommendation. A review never adds its own replies to history.
    pub async fn after_answer(
        &mut self,
        history: &mut Vec<Message>,
        input: &mut overflow::TurnInput,
        remaining: usize,
    ) -> Result<Option<String>> {
        let decision = self.decide(history, input).await;
        if self.board.has_messages() {
            return Ok(None);
        }
        let observer = &self.agent.observer;
        let mut completion = None;
        let stop = match decision {
            Ok(Decision::Recommend { action, reason }) => {
                let normalized = action
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                if !self.recommendations.insert(normalized) {
                    Ok(Some(format!(
                        "Stopped on repeated recommendation: {action}"
                    )))
                } else if remaining <= 2 {
                    // Reserve a work step and a report step after this answer.
                    Ok(Some(format!(
                        "Stopped at the step limit. Next recommendation: {action}"
                    )))
                } else {
                    observer.event("lead", Event::Next(&action));
                    history.push(Message::User(format!(
                        "[Automatic follow-up for {}] {action}\nReason: {reason}\nExecute and verify within the original scope and permissions.",
                        self.objective
                    )));
                    return Ok(None);
                }
            }
            Ok(Decision::Yield) => Ok(None),
            Ok(Decision::Stop(status, message)) => {
                completion = Some(status);
                Ok(Some(message))
            }
            Err(e) => Err(e),
        };
        // Never finish over an Enter accepted while deciding to stop.
        if !self.board.seal_if_empty() {
            return Ok(None);
        }
        *self.board.completion.lock().unwrap() = completion;
        // Write a single answer for the user, journal and resumed thread.
        let answer = last_answer(history);
        let note = stop.map_err(|cause| {
            answer.push_str("\n[unreviewed · review failed]");
            cause.context(PartialAnswer {
                answer: answer.clone(),
                reason: "review failed",
            })
        })?;
        observer.event(
            "lead",
            Event::Stop(note.as_deref().unwrap_or("Continuing with queued chat")),
        );
        if let Some(note) = note {
            answer.push('\n');
            answer.push_str(&note);
        }
        Ok(Some(answer.clone()))
    }

    async fn decide(
        &self,
        history: &[Message],
        input: &mut overflow::TurnInput,
    ) -> Result<Decision> {
        let Self {
            agent,
            board,
            objective,
            ..
        } = self;
        // A review is decision-only. Either kind of user input can drop it
        // without cancelling a tool or losing the completed answer.
        let superseded =
            || board.has_steering() || agent.queued_turn.as_ref().is_some_and(|q| *q.borrow());
        if superseded() {
            return Ok(Decision::Yield);
        }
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
        // The reviewer starts a separate conversation. Give it the lead's
        // observable actions, results and answers. Keep prior reasoning on
        // the lead's own thread for subsequent implementation steps.
        let mut messages = observable(input.messages(history));
        messages.push(Message::User(format!(
            "Original request: {objective}\nIf asked to keep going, what should the agent do next?"
        )));
        agent.observer.event("lead", Event::Review);
        for attempt in 0..=1 {
            let access = match agent.current_access() {
                Access::Read => "Read-only. No commands or edits.",
                Access::Write => "File edits allowed. Bash unavailable.",
                Access::Ask => "Edits and commands require approval.",
                Access::All => "File edits and Bash available.",
            };
            let instructions = format!(
                "Review the last answer against the request and tool results. Check tests, paths, numbers and claims. Recommend one concrete action for a material gap. Respect scope and denied permissions. Stop if complete, blocked or repeating work. Call exactly one of recommend or stop. {access}"
            );
            let events = swarm::InferenceEvents {
                board,
                agent,
                prefill: None,
                suppress_text: false,
            };
            let request = sdk::infer(
                &*agent.model,
                &events,
                "review",
                &instructions,
                &messages,
                &tools,
                StepOptions {
                    require_tool: true,
                    max_tokens: Some(if attempt == 0 { 2048 } else { 4096 }),
                    prefer_direct: attempt > 0,
                    direct_retry: attempt > 0,
                },
            );
            let queued = async {
                let mut signal = agent.queued_turn.clone()?;
                signal.wait_for(|pending| *pending).await.ok()?;
                Some(())
            };
            let result = tokio::select! {
                biased;
                _ = board.steering() => return Ok(Decision::Yield),
                Some(()) = queued => return Ok(Decision::Yield),
                result = request => result,
            };
            // Input can also arrive while polling a ready response. Check
            // before processing a failure or starting a retry.
            if superseded() {
                return Ok(Decision::Yield);
            }
            match result {
                Ok(reply) => match parse(reply) {
                    Ok(decision) => return Ok(decision),
                    Err(error) if attempt > 0 => {
                        return Err(error.context("invalid review decision"));
                    }
                    Err(_) => (),
                },
                Err(e) if attempt == 0 && e.is::<http::InputOverflow>() => {
                    messages = input.reduce(history);
                }
                Err(e)
                    if attempt == 0
                        && (e.is::<http::OutputLimit>() || e.is::<sdk::InvalidCall>()) => {}
                Err(e) => return Err(e),
            }
            agent.observer.event(
                "lead",
                Event::Next("Incomplete review. Retrying the review once."),
            );
            messages.push(Message::User("Your last review was incomplete. Call recommend with action and reason, or stop with status and reason. Be brief.".into()));
        }
        unreachable!()
    }
}

fn last_answer(history: &mut [Message]) -> &mut String {
    let Some(Message::Assistant(reply)) = history.last_mut() else {
        unreachable!("only completed lead answers are reviewed")
    };
    &mut reply.text
}
