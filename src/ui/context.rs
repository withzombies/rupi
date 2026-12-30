//! Approximate text usage and reversible, local transcript compaction.
use super::*;

pub(super) fn estimate(messages: &[Message]) -> u64 {
    // Include structured tool arguments and results. Images are provider-specific.
    let bytes = serde_json::to_vec(messages).map_or(0, |v| v.len());
    (bytes as u64).div_ceil(4)
}

#[derive(Default)]
pub(super) struct Context {
    pub tokens: u64,
    pub overhead: u64,
    original: Vec<Message>,
    summary_len: usize,
}

impl Context {
    // On a second compaction, add only the turns since the previous one.
    // Never fold a generated summary back into the source transcript.
    fn replace_summary(&mut self, live: &mut Vec<Message>, summary: Vec<Message>) {
        let previous = std::mem::replace(live, summary);
        self.original
            .extend(previous.into_iter().skip(self.summary_len));
        self.summary_len = live.len();
    }
}

impl Ui {
    pub(super) fn budget(&self) -> Option<(u64, u64)> {
        let c = self.choice.as_ref()?;
        let reserve = u64::from(c.endpoint.max_tokens);
        let limit = c
            .context
            .map(|n| n.saturating_sub(reserve))
            .into_iter()
            .chain(c.input_limit)
            .min()?;
        Some((limit.max(1), reserve))
    }
    pub(super) fn recount(&mut self) {
        self.context.tokens = estimate(&self.session.messages) + self.context.overhead;
    }
    pub(super) fn usage_label(&self) -> String {
        let used = self.context.tokens;
        if let Some((limit, reserve)) = self.budget() {
            let percent = used.saturating_mul(100) / limit;
            format!(
                "~{used}/{limit} input ({percent}%) · {reserve} output reserved{}",
                if percent >= 80 { " · /compact" } else { "" }
            )
        } else {
            format!("~{used} input · window unknown")
        }
    }
    pub(super) fn compact(&mut self, arg: &str) {
        if arg == "undo" {
            if self.context.summary_len != 0 {
                self.context
                    .replace_summary(&mut self.session.messages, Vec::new());
                self.session.messages = std::mem::take(&mut self.context.original);
                self.recount();
                self.note("Full history restored", MINT);
            } else {
                self.note("No compacted history", GOLD);
            }
            return;
        }
        if !arg.is_empty() {
            self.note("Use /compact or /compact undo", GOLD);
            return;
        }
        // Allocate separate space so a large worker report can't evict the
        // latest user correction or the final tool diagnostic.
        let cap = self.budget().map_or(8192, |(limit, _)| {
            limit
                .saturating_sub(self.context.overhead)
                .saturating_mul(2)
                .clamp(256, 8192) as usize
        });
        let history = self
            .context
            .original
            .iter()
            .chain(self.session.messages.iter().skip(self.context.summary_len));
        let summary = rupi::compact_history(history, &self.session.posts, cap);
        if estimate(&summary) >= estimate(&self.session.messages) {
            self.note("History already short · nothing changed", MUTED);
            return;
        }
        self.context
            .replace_summary(&mut self.session.messages, summary);
        self.recount();
        self.note(
            format!("Compacted locally · /compact undo · {}", self.usage_label()),
            MINT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_keeps_user_guidance_separate_from_automatic_followups_and_swarm_reports() {
        let mut ui = testing::ui_with_model();
        ui.choice.as_mut().unwrap().input_limit = Some(512);
        ui.session
            .messages
            .push(Message::User("original task ".repeat(2000)));
        ui.session
            .messages
            .push(Message::User("leave the files unchanged".into()));
        for n in 0..10 {
            ui.session.messages.push(Message::User(format!(
                "[Swarm posts] qa: report {n} {}",
                "status ".repeat(300)
            )));
            ui.session.messages.push(Message::User(format!(
                "[Automatic follow-up for original task] run check {n}"
            )));
        }
        ui.compact("");
        assert_eq!(ui.session.messages.len(), 2);
        let Message::Assistant(summary) = &ui.session.messages[1] else {
            panic!()
        };
        assert!(summary.text.contains("leave the files unchanged"));
        assert!(summary.text.contains("qa: report"));
        ui.session.messages.push(Message::Assistant(Reply {
            text: "the next response".repeat(2500),
            ..Default::default()
        }));
        ui.compact("");
        let Message::Assistant(summary) = &ui.session.messages[1] else {
            panic!()
        };
        assert!(summary.text.contains("leave the files unchanged"));
        assert!(summary.text.contains("the next response"));
        assert!(
            !summary
                .text
                .contains("Review the previous conversation summary.")
        );
        ui.compact("undo");
        assert_eq!(ui.session.messages.len(), 23);
        assert!(
            matches!(&ui.session.messages[1], Message::User(s) if s == "leave the files unchanged")
        );
    }

    #[test]
    fn compact_preserves_results_and_queued_input() {
        let mut ui = testing::ui_with_model();
        ui.choice.as_mut().unwrap().input_limit = Some(1024);
        ui.session.messages.push(Message::User("old ".repeat(4000)));
        ui.session.messages.push(Message::Results(vec![ToolResult {
            id: "x".into(),
            name: "bash".into(),
            content: "tool diagnostic".into(),
            error: true,
        }]));
        ui.session.posts.push(Post {
            from: "dev".into(),
            message: "worker report".into(),
            to: None,
        });
        ui.edit = editor("pending correction");
        ui.queue_turn();
        ui.recount();
        assert!(ui.usage_label().contains("/compact"));
        ui.compact("");
        let summary = format!("{:?}", ui.session.messages);
        assert!(summary.contains("worker report") && summary.contains("tool diagnostic"));
        assert!(ui.context.tokens < 1024);
        assert_eq!(ui.queue.items[0].draft, "pending correction");
        ui.session.messages.push(Message::User("later".into()));
        ui.compact("undo");
        assert_eq!(ui.session.messages.len(), 3);
        assert!(matches!(ui.session.messages[1], Message::Results(_)));
    }
}
