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
    pub(super) fn scope(&mut self, arg: &str) {
        match self.settings.workspace.repository_scope(arg) {
            Ok(s) => self.note(s, LILAC),
            Err(e) => self.note(e.to_string(), GOLD),
        }
    }

    pub(super) fn show_context(&mut self, arg: &str) {
        self.note(self.usage_label(), GOLD);
        let ws = &mut self.settings.workspace;
        match arg {
            "full" | "default" => ws.full_documents = arg == "full",
            "" => (),
            _ => return self.note("Use /context [full|default]", GOLD),
        }
        let mode = if ws.full_documents { "full" } else { "default" };
        let (_, documents) = ws.project_context();
        if !self.session.last_documents.is_empty() {
            self.note(format!("Last turn\n{}", self.session.last_documents), LILAC);
        }
        self.note(
            format!(
                "Next turn ({mode}) · /context full (256 KiB each) or /context default\n{documents}"
            ),
            MINT,
        );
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
mod tests;
