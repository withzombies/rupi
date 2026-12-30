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
    original: Option<Vec<Message>>,
}

fn excerpt(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.into();
    }
    format!(
        "{} … {}",
        &s[..s.floor_char_boundary(limit / 2)],
        &s[s.ceil_char_boundary(s.len() - limit / 2)..]
    )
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
            if let Some(mut original) = self.context.original.take() {
                original.extend(self.session.messages.drain(2..));
                self.session.messages = original;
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
        let mut requests = vec![];
        let mut actions = vec![];
        let mut answers = vec![];
        for message in &self.session.messages {
            match message {
                Message::User(s) => requests.push(excerpt(s, 640)),
                Message::UserImages { text, .. } => {
                    requests.push(format!("{} [images omitted]", excerpt(text, 640)))
                }
                Message::Assistant(r) if !r.text.is_empty() => answers.push(excerpt(&r.text, 640)),
                Message::Results(results) => {
                    for r in results {
                        actions.push(format!(
                            "{} {} · {}",
                            r.name,
                            if r.error { "failed" } else { "result" },
                            excerpt(&r.content, 640)
                        ));
                    }
                }
                _ => (),
            }
        }
        let posts = self
            .session
            .posts
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|p| format!("{} · {}", p.from, excerpt(&p.message, 480)))
            .collect::<Vec<_>>();
        let sections = [
            ("Requests and context", requests),
            ("Tool results", actions),
            ("Answers", answers),
            ("Worker reports", posts),
        ];
        let share = cap
            / sections
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .count()
                .max(1);
        let mut digest = String::new();
        for (label, entries) in sections {
            if !entries.is_empty() {
                digest.push_str(&format!(
                    "{label}\n{}\n",
                    excerpt(&entries.join("\n"), share)
                ));
            }
        }
        let summary = vec![
            Message::User("Review the previous conversation summary.".into()),
            Message::Assistant(Reply {
                text: format!(
                    "[History excerpts only. Actions already attempted. Verify current state.]\n{digest}"
                ),
                ..Default::default()
            }),
        ];
        if estimate(&summary) >= estimate(&self.session.messages) {
            self.note("History already short · nothing changed", MUTED);
            return;
        }
        let mut previous = std::mem::replace(&mut self.session.messages, summary);
        if let Some(original) = &mut self.context.original {
            original.extend(previous.drain(2..));
        } else {
            self.context.original = Some(previous);
        }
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
    fn compact_preserves_results_and_queued_input() {
        let mut ui = commands::ui_with_model();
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
