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
    pub fn options(&mut self, mode: Mode, require_tool: bool, inspecting: bool) -> StepOptions {
        let cap = if inspecting { 1024 } else { 2048 };
        StepOptions {
            require_tool,
            max_tokens: require_tool.then_some(if self.truncated { cap * 2 } else { cap }),
            prefer_direct: std::mem::take(&mut self.direct)
                || (mode == Mode::Plan && !self.invalid),
        }
    }

    pub fn accept(
        &mut self,
        result: Result<Reply>,
        inspecting: bool,
        remaining: usize,
    ) -> Result<Decision> {
        let can_retry = remaining > 1;
        match result {
            Err(e) if e.is::<sdk::InvalidCall>() && !self.invalid && can_retry => {
                self.invalid = true;
                Ok(Decision::Retry {
                    notice: "Invalid tool calls. Discarding the batch and retrying once.".into(),
                    prompt: "[rupi] Invalid tool call. No tool from that reply ran. Retry with valid JSON object arguments and unique call IDs.",
                })
            }
            Err(e)
                if e.is::<http::OutputLimit>()
                    && inspecting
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
                    prompt: "[rupi] Your last response hit the output limit. No tool from it ran. Use minimal reasoning and a single small, complete tool call or a concise answer. Split large files across focused edits.",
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
mod tests {
    use super::*;

    #[test]
    fn malformed_and_empty_share_one_retry_until_a_valid_reply() {
        let mut policy = Recovery::default();
        assert!(policy.options(Mode::Plan, false, false).prefer_direct);
        assert!(matches!(
            policy.accept(Err(sdk::InvalidCall("bad".into()).into()), false, 3),
            Ok(Decision::Retry { .. })
        ));
        assert!(!policy.options(Mode::Plan, false, false).prefer_direct);
        assert!(policy.accept(Ok(Reply::default()), false, 2).is_err());
        let reply = Reply {
            text: "answer".into(),
            ..Default::default()
        };
        assert!(matches!(
            policy.accept(Ok(reply), false, 2),
            Ok(Decision::Ready(_))
        ));
        assert!(policy.options(Mode::Plan, false, false).prefer_direct);
        assert!(policy.accept(Ok(Reply::default()), false, 1).is_err());
    }

    #[test]
    fn inspection_reserves_enough_steps_to_delegate_and_collect() {
        let mut policy = Recovery::default();
        let truncated = || Err(http::OutputLimit(1024).into());
        assert_eq!(
            policy.options(Mode::Swarm, true, true).max_tokens,
            Some(1024)
        );
        assert!(matches!(
            policy.accept(truncated(), true, 5),
            Ok(Decision::Retry { .. })
        ));
        let retry = policy.options(Mode::Swarm, true, true);
        assert!(retry.prefer_direct && retry.require_tool);
        assert_eq!(retry.max_tokens, Some(2048));
        assert!(matches!(
            policy.accept(truncated(), true, 4),
            Ok(Decision::Delegate)
        ));
        assert!(matches!(
            policy.accept(truncated(), true, 3),
            Ok(Decision::Delegate)
        ));
        assert!(policy.accept(truncated(), false, 1).is_err());
    }
}
