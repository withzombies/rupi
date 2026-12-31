//! Inference retries consume steps, never dispatch partial tools, and reset
//! when the model returns a usable reply.
use super::*;

#[derive(Default)]
pub(super) struct Recovery {
    truncated: bool,
    invalid: bool,
    direct: bool,
}

pub(super) enum Decision {
    Ready(Reply),
    Delegate,
    Retry {
        notice: String,
        prompt: &'static str,
    },
}

impl Recovery {
    pub fn options(&mut self, mode: Mode, stage: Stage, workers: usize) -> StepOptions {
        let cap = match stage {
            Stage::Inspect => Some(1024),
            // Keep room for a single batch of up to 32 named assignments.
            Stage::Assign | Stage::Regroup if workers > 16 => Some(4096),
            Stage::Assign | Stage::Regroup | Stage::FinishGoal => Some(2048),
            _ => None,
        };
        StepOptions {
            require_tool: cap.is_some(),
            max_tokens: cap.map(|n| if self.truncated { n * 2 } else { n }),
            // Inspection chooses files. Let the lead plan assignments once
            // it has their contents, without an earlier speculative plan.
            prefer_direct: std::mem::take(&mut self.direct)
                || stage.launching()
                || (mode == Mode::Plan && !self.invalid),
        }
    }

    pub fn accept(
        &mut self,
        result: Result<Reply>,
        stage: Stage,
        remaining: usize,
    ) -> Result<Decision> {
        let can_retry = remaining > 1;
        match result {
            Err(e) if e.is::<sdk::InvalidCall>() && !self.invalid && can_retry => {
                self.invalid = true;
                Ok(Decision::Retry {
                    notice: "Invalid tool calls. Discarding the batch and retrying once.".into(),
                    prompt: "[rupi] Invalid tool call. No tool from that reply ran. Retry with one tool. Use its exact name, a unique call ID and a separate JSON object for arguments.",
                })
            }
            Err(e)
                if e.is::<http::OutputLimit>()
                    && stage == Stage::Inspect
                    && (self.truncated || remaining == 3) =>
            {
                *self = Self::default();
                Ok(Decision::Delegate)
            }
            Err(e) if e.is::<http::OutputLimit>() && !self.truncated && can_retry => {
                self.truncated = true;
                self.direct = true;
                Ok(Decision::Retry {
                    notice: "Output limit reached. Discarding incomplete calls and retrying once with a smaller step.".into(),
                    // The launch stages cannot edit files. Ask only for an
                    // action the retry can actually execute.
                    prompt: match stage {
                        Stage::Inspect => "[rupi] Inspection reached the output limit. Nothing ran. Make one brief inspection call for the most useful missing fact.",
                        Stage::Assign => r#"[rupi] The assignment was cut off. Nothing ran. Call subagent once with a tasks array. Start only independent work now. Omit inputs and after on this retry. Use one sentence per task and put the user request and constraints in shared. If blocked, delegate the investigation itself. For review-only work ask for findings only. Example: {"tasks":[{"name":"scope","task":"Check project constraints and report what can proceed without editing."}]}"#,
                        Stage::Regroup => "[rupi] Regrouping was cut off. Nothing ran. Call subagent for independent work or continue_solo for a serial check. Respect stops and limits.",
                        _ => "[rupi] Your last response hit the output limit. No tool from it ran. Use minimal reasoning and a single small, complete tool call or a concise answer. Split large files across focused edits.",
                    },
                })
            }
            Err(e) => Err(e),
            Ok(reply) if reply.calls.is_empty() && reply.text.trim().is_empty() => {
                self.direct = !reply.reasoning.trim().is_empty();
                let problem = if self.direct {
                    "Model returned only reasoning, with no answer or tool call."
                } else {
                    "Empty response from model."
                };
                ensure!(!self.invalid && can_retry, "{problem}");
                self.invalid = true;
                Ok(Decision::Retry {
                    notice: format!("{problem} Retrying once."),
                    prompt: "[rupi] Your response was empty. Return a concrete tool call or a brief final report.",
                })
            }
            Ok(reply) => {
                *self = Self::default();
                Ok(Decision::Ready(reply))
            }
        }
    }
}

#[cfg(test)]
mod tests;
