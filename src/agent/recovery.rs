//! Inference retries consume steps, never dispatch partial tools, and reset
//! when the model returns a usable reply.
use super::*;

#[derive(Default)]
pub(super) struct Recovery {
    truncated: bool,
    invalid: bool,
    direct: bool,
    stalls: u32,
    outages: u32,
}

pub(super) enum Decision {
    Ready(Reply),
    Delegate,
    Retry {
        notice: String,
        prompt: &'static str,
    },
}

/// The pause and instruction before another attempt by a persistent lead.
pub(super) struct Stall {
    pub delay_ms: u64,
    pub prompt: &'static str,
}

/// A launch retry still needs a step to collect worker reports.
fn can_retry(stage: Stage, remaining: usize) -> bool {
    remaining > 1 && (stage != Stage::Assign || remaining > 2)
}

fn cutoff_prompt(stage: Stage) -> &'static str {
    match stage {
        Stage::Inspect => {
            "[rupi] Inspection reached the output limit. Nothing ran. Make one brief inspection call for the most useful missing fact."
        }
        Stage::Assign => {
            "[rupi] The assignment was cut off. Nothing ran. Call subagent once with a tasks array. Start independent work now. Omit inputs and after on this retry. Use one sentence per task and put common constraints in shared. Investigate only the blocked part. For review-only work or questions ask for findings only."
        }
        Stage::Regroup => {
            "[rupi] Regrouping was cut off. Nothing ran. Call subagent for independent work or continue_solo for a serial check. Respect stops and limits."
        }
        _ => {
            "[rupi] Your last response hit the output limit. No tool from it ran. Use minimal reasoning and a single small, complete tool call or a concise answer. Split large files across focused edits."
        }
    }
}

impl Recovery {
    pub fn options(&mut self, mode: Mode, stage: Stage) -> StepOptions {
        let (require_tool, cap) = match stage {
            Stage::Inspect => (true, Some(1024)),
            Stage::FinishGoal => (true, Some(2048)),
            // Reasoning and the whole assignment batch share one output
            // budget. Use the endpoint ceiling even on the first attempt.
            Stage::Assign | Stage::Regroup => (true, None),
            _ => (false, None),
        };
        let direct_retry = std::mem::take(&mut self.direct);
        StepOptions {
            require_tool,
            max_tokens: cap.map(|n| if self.truncated { n * 2 } else { n }),
            // Inspection chooses files. Let the lead plan assignments once
            // it has their contents, without an earlier speculative plan.
            prefer_direct: direct_retry
                || stage.launching()
                || (mode == Mode::Plan && !self.invalid),
            direct_retry,
        }
    }

    /// A persistent lead outlives repeated cutoffs. Each one earns a longer
    /// pause, and the next attempt stays direct. Other failures still end
    /// the turn. Call this only after `accept` has returned the error.
    pub fn stall(
        &mut self,
        error: &anyhow::Error,
        stage: Stage,
        remaining: usize,
    ) -> Option<Stall> {
        if !error.is::<http::OutputLimit>() || !can_retry(stage, remaining) {
            return None;
        }
        self.direct = true;
        let delay_ms = (2_000 << self.stalls.min(5)).min(60_000);
        self.stalls = self.stalls.saturating_add(1);
        Some(Stall {
            delay_ms,
            prompt: cutoff_prompt(stage),
        })
    }

    /// How long persistent work waits before repeating a request the server
    /// failed to answer. Nothing from that reply ran.
    pub fn outage(&mut self, error: &anyhow::Error, stage: Stage, remaining: usize) -> Option<u64> {
        if !error.is::<http::Unavailable>() || !can_retry(stage, remaining) {
            return None;
        }
        let delay_ms = (2_000 << self.outages.min(5)).min(60_000);
        self.outages = self.outages.saturating_add(1);
        Some(delay_ms)
    }

    pub fn accept(
        &mut self,
        result: Result<Reply>,
        stage: Stage,
        remaining: usize,
    ) -> Result<Decision> {
        let can_retry = can_retry(stage, remaining);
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
                    prompt: cutoff_prompt(stage),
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
