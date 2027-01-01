//! Approximate text usage and reversible, local transcript compaction.
use super::*;

/// Compact JSON size is a reproducible local estimate, independent of the
/// provider's wire encoding. Count bytes without buffering a second history.
#[derive(Default)]
pub(super) struct HistorySize {
    bytes: usize,
    tools: usize,
}

impl HistorySize {
    pub fn measure(messages: &[Message]) -> Self {
        Self::for_route(messages, false)
    }
    pub fn for_route(messages: &[Message], sends_reasoning: bool) -> Self {
        let mut count = ByteCount(2 + messages.len().saturating_sub(1)); // brackets and commas
        let mut tools = 0;
        for message in messages {
            let start = count.0;
            if serde_json::to_writer(&mut count, message).is_err() {
                return Self::default();
            }
            if sends_reasoning && let Message::Assistant(reply) = message {
                count.0 += reply.reasoning.len();
            } else if let Message::Assistant(reply) = message {
                count.0 += reply.thinking.bytes();
            }
            if matches!(message, Message::Results(_)) {
                tools += count.0 - start;
            }
        }
        Self {
            bytes: count.0,
            tools,
        }
    }

    fn tokens(&self) -> u64 {
        (self.bytes as u64).div_ceil(4)
    }

    pub fn breakdown(&self) -> String {
        let size = |n: usize| {
            if n < 1024 {
                format!("{n} B")
            } else {
                format!("{} KiB", n / 1024)
            }
        };
        let pct = self.tools.saturating_mul(100) / self.bytes.max(1);
        format!(
            "History {} · tool results {} ({pct}%)",
            size(self.bytes),
            size(self.tools)
        )
    }

    pub fn resume_hint(&self) -> Option<String> {
        (self.tools >= 64 * 1024 && self.tools >= self.bytes.div_ceil(2)).then(|| {
            format!(
                "{} · /compact to shorten · /compact undo to restore",
                self.breakdown()
            )
        })
    }
}

struct ByteCount(usize);
impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Context {
    pub history: HistorySize,
    pub overhead: u64,
    // Baseline estimate and measured prompt for the last lead request.
    pub calibration: Option<(u64, u64)>,
    pub auto: bool,
    original: Vec<Message>,
    summary_len: usize,
    // Keep the latest interrupted task, delivered steering and action recap
    // intact until the next completed response. This count comes from the
    // journal, never from recognizing a prefix in model-generated text.
    pub recovery: usize,
    pub followup: sessions::Followup,
}

impl Context {
    pub fn tokens(&self) -> u64 {
        let raw = self.history.tokens().saturating_add(self.overhead);
        match self.calibration {
            Some((estimate, actual)) => raw.saturating_mul(actual).div_ceil(estimate.max(1)),
            None => raw,
        }
    }
    pub fn measured(&mut self, actual: u64) {
        let estimate = self.history.tokens().saturating_add(self.overhead);
        self.calibration = (estimate > 0 && actual > 0).then_some((estimate, actual));
    }

    // On a second compaction, add only the turns since the previous one.
    // Never fold a generated summary back into the source transcript.
    fn replace_summary(&mut self, live: &mut Vec<Message>, summary: Vec<Message>) {
        let previous = std::mem::replace(live, summary);
        self.original
            .extend(previous.into_iter().skip(self.summary_len));
        self.summary_len = live.len();
    }
}

pub(super) struct Budget {
    limit: u64,
    pub reserve: u64,
    pub percent: u64,
}

impl Budget {
    pub fn warn(&self) -> bool {
        self.percent >= 80
    }
}

impl Ui {
    pub(super) fn budget(&self) -> Option<Budget> {
        let c = self.choice.as_ref()?;
        let reserve = u64::from(c.endpoint.max_tokens);
        let limit = c
            .context
            .map(|n| n.saturating_sub(reserve))
            .into_iter()
            .chain(c.input_limit)
            .min()?
            .max(1);
        Some(Budget {
            limit,
            reserve,
            percent: self.context.tokens().saturating_mul(100) / limit,
        })
    }
    pub(super) fn recount(&mut self) {
        let open = self
            .choice
            .as_ref()
            .is_some_and(|c| c.endpoint.api() == rupi::http::Api::OpenAi);
        self.context.history = HistorySize::for_route(&self.session.messages, open);
    }
    pub(super) fn usage_label(&self) -> String {
        let used = self.context.tokens();
        let mut label = if let Some(budget) = self.budget() {
            let Budget {
                limit,
                reserve,
                percent,
            } = budget;
            format!(
                "~{used}/{limit} input ({percent}%) · {reserve} output reserved{}",
                if budget.warn() { " · /compact" } else { "" }
            )
        } else {
            format!("~{used} input · window unknown")
        };
        if let Some((_, actual)) = self.context.calibration {
            label.push_str(&format!(" · {actual} reported last request"));
        }
        label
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
        if matches!(arg, "auto" | "off") {
            self.context.auto = arg == "auto";
            return self.note(format!("Automatic local compaction · {arg}"), MINT);
        }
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
            self.note("Use /compact [undo|auto|off]", GOLD);
            return;
        }
        // Allocate separate space so a large worker report can't evict the
        // latest user correction or the final tool diagnostic.
        let cap = self.budget().map_or(8192, |budget| {
            budget
                .limit
                .saturating_sub(self.context.overhead)
                .saturating_mul(2)
                .clamp(256, 8192) as usize
        });
        let history = self
            .context
            .original
            .iter()
            .chain(self.session.messages.iter().skip(self.context.summary_len));
        let live = &self.session.messages;
        let keep_from = live.len().saturating_sub(self.context.recovery);
        let count = self.context.original.len() + keep_from - self.context.summary_len;
        let mut summary = rupi::compact_history(history.take(count), &self.session.posts, cap);
        summary.extend_from_slice(&live[keep_from..]);
        let size = HistorySize::measure(&summary);
        if size.bytes >= HistorySize::measure(live).bytes {
            self.note("History already short · nothing changed", MUTED);
            return;
        }
        self.context
            .replace_summary(&mut self.session.messages, summary);
        self.context.history = size;
        self.note(
            format!("Compacted locally · /compact undo · {}", self.usage_label()),
            MINT,
        );
    }
}

#[cfg(test)]
mod tests;
