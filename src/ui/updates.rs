//! Translate agent events into terminal state. The recorder and model run
//! independently, including while the user is editing or inspecting a panel.
use super::*;

impl Member {
    fn tool(&mut self, call: &Call, root: &std::path::Path) -> Line<'static> {
        let action = activity::Action::begin(call, root);
        let name = if call.name == "update_plan" {
            "checklist"
        } else {
            &call.name
        };
        let detail = action.label.strip_prefix(&call.name).unwrap_or("").trim();
        let line = Line::from(vec![
            "  → ".fg(MUTED),
            clean(name).fg(MINT).bold(),
            format!("  {detail}").fg(MUTED),
        ]);
        self.phase = Phase::Working;
        self.action = Some(action);
        self.transcript.push(line.clone());
        self.transcript
            .extend(activity::details(call).into_iter().map(|s| {
                let color = match name {
                    "write" => code::ADDED,
                    "edit" if s.starts_with("− ") => code::REMOVED,
                    "edit" if s.starts_with("+ ") => code::ADDED,
                    _ => MUTED,
                };
                Line::from(s).fg(color)
            }));
        line
    }

    /// Full diagnostics stay in the member viewer. The main transcript
    /// receives a compact failure or background handle.
    fn tool_result(&mut self, result: &ToolResult, prefix: &str) -> Option<Line<'static>> {
        self.shell = None;
        self.phase = Phase::Working;
        let action = self.action.take();
        if self
            .operation
            .as_ref()
            .is_some_and(|op| op.decision.is_some())
        {
            // The lead shows the next action or the unabridged final answer.
            return None;
        }
        let color = if result.error { Color::LightRed } else { MUTED };
        self.transcript.extend(
            activity::excerpt(&result.content)
                .into_iter()
                .map(|s| Line::from(s).fg(color)),
        );
        if result.error {
            let label = action
                .as_ref()
                .filter(|_| result.name != "bash")
                .map_or(&result.name, |a| &a.label);
            Some(
                Line::from(format!(
                    "  ! {prefix}{} · {}",
                    clean(label),
                    activity::failure(&result.content)
                ))
                .fg(color),
            )
        } else if result.name == "bash" && action.is_some_and(|a| a.background()) {
            Some(Line::from(short(&result.content, 100)).fg(LILAC))
        } else {
            None
        }
    }
}

impl Ui {
    pub(super) fn finish_partial(&mut self, who: &str) {
        if let Some(m) = self.members.get_mut(who)
            && let Some(line) = m.transcript.finish(self.thinking)
            && who == "lead"
        {
            self.pending.push(line);
        }
    }

    pub(super) fn update(&mut self, who: String, update: Update) {
        if !matches!(
            update,
            Update::Text(..) | Update::Batch(_) | Update::Draft(_)
        ) {
            self.finish_partial(&who);
        }
        let mode = self.mode();
        let lead = who == "lead";
        let user = who == "you";
        if !user {
            self.keep_worker_selected(&who);
        }
        // The decision-only reviewer runs between lead requests. A new
        // lead request after steering can supersede it without a Usage event.
        if lead
            && matches!(update, Update::Inference(..))
            && let Some(review) = self.members.get_mut("review")
            && !review.done()
        {
            review.finish(&mut self.meter, End::Cancelled);
            self.finish_partial("review");
        }
        // User notices and board posts are never workers.
        let member = self.members.entry(who.clone());
        match update {
            Update::Operation(op) => member.or_default().operation = Some(op),
            Update::Phase(phase) => member.or_default().phase = phase,
            Update::Changes(diff) => self.changes = diff,
            Update::PromptUsage(tokens) => self.context.measured(tokens),
            Update::Context(history, overhead) => {
                self.context.history = history;
                self.context.overhead = overhead;
            }
            Update::Lead(input) => {
                if let Some(run) = &mut self.run {
                    run.lead = Some(input);
                }
            }
            Update::Swarm(input) => {
                if let Some(run) = &mut self.run {
                    run.swarm = Some(input);
                }
                self.note("  swarm · lead assigning work · ^O activity", LILAC);
            }
            Update::Inference(started, retry) => {
                let replaced = member
                    .or_default()
                    .start_request(&mut self.meter, started, retry);
                if lead {
                    if replaced {
                        self.partial_answer.truncate(self.partial_start);
                    }
                    self.partial_start = self.partial_answer.len();
                }
            }
            update @ (Update::Text(..) | Update::Batch(_)) => {
                let m = member.or_default();
                let (text, thinking) = match update {
                    Update::Text(text, thinking, at) => {
                        m.received(&self.meter, text.len(), at);
                        (text, thinking)
                    }
                    Update::Batch(batch) => {
                        let chunk = batch.take();
                        for (bytes, at) in chunk.received {
                            m.received(&self.meter, bytes, at);
                        }
                        (chunk.text, chunk.thinking)
                    }
                    _ => unreachable!(),
                };
                if lead && !thinking {
                    self.partial_answer.push_str(&text);
                }
                if !matches!(m.phase, Phase::Assigning) {
                    m.phase = if thinking {
                        Phase::Thinking
                    } else {
                        Phase::Replying
                    };
                }
                let lines = m.transcript.write(&text, thinking, self.thinking);
                if lead {
                    self.pending.extend(lines);
                }
            }
            Update::Draft(draft) => member.or_default().preview(draft),
            Update::Preparing(name, bytes, added, at) => {
                let m = member.or_default();
                m.phase = Phase::Preparing(if bytes < 1024 {
                    format!("preparing {name} · {bytes} B")
                } else {
                    format!("preparing {name} · {:.1} KiB", bytes as f64 / 1024.0)
                });
                m.received(&self.meter, added, at);
            }
            Update::Usage(tokens, bytes, at) => {
                let m = member.or_default();
                m.usage(&mut self.meter, &who, tokens, bytes, at);
                if who == "review" {
                    m.finish(&mut self.meter, End::Reviewed);
                }
            }
            Update::Shell(control) => member.or_default().shell = Some(control),
            Update::Tool(call) => {
                let mut line = member
                    .or_default()
                    .tool(&call, self.settings.workspace.root());
                if matches!(call.name.as_str(), "edit" | "write") {
                    if !lead || mode.is_swarm() {
                        line.spans.insert(1, format!("{who} · ").fg(LILAC));
                    }
                    let code = code::preview(&call, &mut line);
                    self.pending.push(line);
                    self.pending.extend(code);
                } else if lead {
                    self.pending.push(line);
                }
            }
            Update::Result(result, recap) => {
                let prefix = if !lead || mode.is_swarm() {
                    format!("{who} · ")
                } else {
                    String::new()
                };
                if result.error {
                    self.last_error = clean(&result.content);
                }
                let m = member.or_default();
                self.pending.extend(m.tool_result(&result, &prefix));
                if let Some(paths) = recap {
                    let line = Line::from(format!("    {prefix}{paths}")).fg(MUTED);
                    m.transcript.push(line.clone());
                    self.pending.push(line);
                }
            }
            Update::Start(task) => {
                if mode.is_swarm() {
                    self.board.assign(&who, &task);
                }
                let m = member.or_default();
                m.started = Some(Instant::now());
                m.phase = Phase::Working;
                m.transcript.push(Line::from(task.clone()).fg(MINT));
                let label = format!("lead → {who} · task");
                self.pending.extend(message::boxed(&label, &task, false));
            }
            Update::WorkerFailed(reason) => {
                let m = member.or_default();
                m.finish(&mut self.meter, End::Failed);
                m.transcript
                    .push(Line::from(reason.clone()).fg(Color::LightRed));
                let label = format!("{who} · failed");
                self.pending.extend(message::boxed(&label, &reason, true));
                self.last_error = reason;
            }
            Update::WorkerCancelled(reason) => {
                let m = member.or_default();
                m.finish(&mut self.meter, End::Cancelled);
                m.transcript.push(Line::from(reason).fg(GOLD));
                self.note(format!("  {who} cancelled"), GOLD);
            }
            Update::Done => {
                let m = member.or_default();
                m.finish(&mut self.meter, End::Done);
                if matches!(m.phase, Phase::Finished(End::Done)) {
                    self.note(format!("  ✓ {who}"), MINT);
                }
            }
            Update::Post(post, kind) => {
                if user {
                    self.hint = if let Some(name) = &post.to
                        && self.members.get(name).is_some_and(Member::done)
                    {
                        format!("Posted · lead notified · {name} is idle until reassigned")
                    } else {
                        "Posted".into()
                    };
                } else {
                    let m = member.or_default();
                    if m.failed() || matches!(m.phase, Phase::Finished(End::Cancelled)) {
                        // The worker failure is already visible in scrollback.
                        self.board.push(post, Some(kind));
                        return;
                    }
                    m.transcript.push(
                        Line::from(format!(
                            "  {}  {}",
                            clean(&post.heading()),
                            clean(&post.message)
                        ))
                        .fg(LILAC),
                    );
                }
                // Show the whole message. Reading it must not require the board.
                // Rupi writes first-edit notices itself, so they stay on one line.
                if matches!(kind, PostKind::FirstEdit) {
                    self.note(format!("  {}  {}", post.heading(), post.message), LILAC);
                } else {
                    let lines = message::boxed(&post.heading(), &post.message, false);
                    self.pending.extend(lines);
                }
                self.board.push(post, Some(kind));
            }
            Update::Plan(t) => self.session.todos = t,
            Update::Review => member.or_default().phase = Phase::Reviewing,
            Update::Note(text) => {
                if user {
                    self.hint = text.clone();
                } else {
                    let m = member.or_default();
                    m.transcript.push(Line::from(text.clone()).fg(GOLD));
                    if matches!(m.phase, Phase::Reviewing) {
                        m.phase = Phase::Working;
                    }
                }
                self.note(text, GOLD);
            }
            Update::Input(prompt) => {
                member.or_default().phase = Phase::Waiting;
                self.request_input(prompt);
            }
            Update::Finished(session, result) => self.finish_turn(session, result),
        }
    }
}

#[cfg(test)]
mod tests;
