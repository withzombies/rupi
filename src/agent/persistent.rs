//! The lead keeps one conversation. Prose is a progress report while there
//! is time to work. External waits are interruptible and use no inference.
use super::*;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use tokio::time::Instant;

mod limit;
mod next;

const MAX_SLEEP_MS: u64 = 12 * 60 * 60 * 1_000;
/// Longest rest outside a persistent lead, which may monitor for hours.
pub(super) const MAX_WAIT_MS: u64 = 60 * 60 * 1_000;
/// Check in on a slow command this often when there is nothing else to do.
const AWAIT_SHELL: Duration = Duration::from_secs(600);
// Allow a short integration cycle (test, reproduce, fix, verify) before
// asking for assignments again, even if the lead never sends a report.
const SOLO_STEPS: u8 = 4;

pub(super) const GUIDANCE: &str = "In persistent mode, continue after progress reports. Answer questions, apply corrections and resume the user's goal. \
After the original task, suggest one useful improvement at a time and act on it within scope and permissions. \
If a checklist item is blocked, keep it open and look for independent work beyond the checklist. \
Repeat passing checks only for new changes or unresolved risks. Use sleep for external waits. \
Use finish_persistent only for an explicit user limit or evidence that all useful work is blocked.";

const SHOW_TASK: &str = "Before starting, send the full checklist with update_plan. Retain completed entries and keep blocked items pending. \
Mark one specific new task in_progress and say why it helps.";

pub(super) fn tools(stage: Stage) -> [Tool; 3] {
    let string = json!({"type":"string"});
    let limit = json!({"type":"string","description":"Required for user_limit. Quote the complete affirmative stopping instruction exactly, including 'stop after' or 'until'. Never quote negations or examples."});
    let finish = if stage == Stage::Regroup {
        Tool::new(
            "finish_persistent",
            "Call alone only when an explicit user limit was reached. To verify a blocker, use continue_solo.",
            json!({
                "status":{"type":"string","enum":["user_limit"]},
                "summary":string, "evidence":string, "limit":limit
            }),
            &["status", "summary", "evidence", "limit"],
        )
    } else {
        Tool::new(
            "finish_persistent",
            "Call alone only if every useful avenue is blocked or an explicit user limit was reached. A blocked request may return another direction to try. Follow it and keep working.",
            json!({
                "status":{"type":"string","enum":["blocked","user_limit"]},
                "summary":string, "evidence":string,
                "alternatives":{"type":"string","description":"For blocked, explain each open item and the independent improvements you tried beyond the checklist. What prevents each?"},
                "limit":limit
            }),
            &["status", "summary", "evidence"],
        )
    };
    [
        Tool::new(
            "current_time",
            "Read the current UTC time for a deadline or monitoring task.",
            json!({}),
            &[],
        ),
        sleep_tool(MAX_SLEEP_MS),
        finish,
    ]
}

pub(super) fn sleep_tool(max: u64) -> Tool {
    Tool::new(
        "sleep",
        "Rest until the next check without polling. New input, worker reports and background results wake you early. Do independent work first.",
        json!({
            "duration_ms":{"type":"integer","minimum":1,"maximum":max},
            "next":{"type":"string","description":"Briefly say what you will check after waking."}
        }),
        &["duration_ms"],
    )
}

pub(super) fn solo(args: &Value, count: usize) -> Result<String> {
    ensure!(count == 1, "call continue_solo alone");
    let reason = field(args, "reason")?.trim();
    ensure!(
        !reason.is_empty(),
        "explain the serial dependency, lead-only work or blocker to verify"
    );
    Ok(format!(
        "Continue this step yourself. Reassess independent work within {SOLO_STEPS} steps."
    ))
}

impl Board {
    pub(super) fn has_queued_turn(&self) -> bool {
        self.queued_turn.as_ref().is_some_and(|q| *q.borrow())
    }

    pub(super) async fn queued(&self) {
        if let Some(mut rx) = self.queued_turn.clone()
            && rx.wait_for(|pending| *pending).await.is_ok()
        {
            return;
        }
        std::future::pending().await
    }
}

impl Agent {
    /// A question's deadline belongs to the interface displaying it. There
    /// may be earlier questions or permissions in front of this one.
    pub(super) async fn wait_for_input(&self, run: &Run<'_>) -> &'static str {
        tokio::select! {
            biased;
            reason = self.news(run) => reason,
            _ = run.board.queued(), if run.lead() => "queued input, wrap up now",
        }
    }

    /// Anything the next step would deliver to this agent.
    async fn news(&self, run: &Run<'_>) -> &'static str {
        let board = run.board;
        if !run.lead() {
            let finishing = board.finishing();
            loop {
                let wake = board.wake.notified();
                if run.mode.is_swarm() && !board.read(run.who, run.cursor).1.is_empty() {
                    return "new posts";
                }
                if board.finishing() && !finishing {
                    return "the lead is waiting for your report";
                }
                tokio::select! {
                    biased;
                    _ = board.jobs.completion(run.who) => return "background job completed",
                    _ = wake => (),
                }
            }
        }
        let wake = board.wake.notified();
        if board.pool.has_reports()
            || (run.mode.is_swarm() && !board.read(run.who, run.cursor).1.is_empty())
        {
            return "team update";
        }
        tokio::select! {
            biased;
            _ = board.steering() => "new user input",
            _ = board.decision.wait() => "question answered",
            _ = board.jobs.completion(run.who) => "background job completed",
            _ = wake => "team update",
        }
    }

    /// An agent that stops talking while its slow command runs is waiting for
    /// it. Hold the turn open without inference, and check in now and then in
    /// case the command is stuck. Returns false if nothing is outstanding.
    pub(super) async fn await_shell(&self, run: &Run<'_>, history: &mut Vec<Message>) -> bool {
        if run.board.jobs.awaited(run.who).is_none() {
            return false;
        }
        self.observer.phase(run.who, RunPhase::Resting(AWAIT_SHELL));
        let news = tokio::time::timeout(AWAIT_SHELL, self.news(run)).await;
        if news.is_err()
            && let Some((id, elapsed)) = run.board.jobs.awaited(run.who)
        {
            history.push(Message::User(format!(
                "[rupi] Background shell {id} is still running after {} minutes. Check its output with shell_status. Stop it if it is stuck. Otherwise call sleep to keep waiting.",
                elapsed.as_secs() / 60
            )));
        }
        true
    }

    pub(super) async fn rest(&self, run: &Run<'_>, millis: u64) -> Result<String> {
        let max = if run.lead() && run.mode.is_persistent() {
            MAX_SLEEP_MS
        } else {
            MAX_WAIT_MS
        };
        ensure!(
            (1..=max).contains(&millis),
            "duration_ms must be between 1 and {max}"
        );
        let start = Instant::now();
        let wait = Duration::from_millis(millis);
        self.observer.phase(run.who, RunPhase::Resting(wait));
        let reason = tokio::select! {
            biased;
            reason = self.wait_for_input(run) => reason,
            _ = tokio::time::sleep(wait) => "timer elapsed",
        };
        Ok(format!(
            "Woke after {} ms ({reason}). UTC {}",
            start.elapsed().as_millis(),
            time::OffsetDateTime::now_utc()
        ))
    }
}

#[derive(Default)]
pub(super) struct Recent(VecDeque<u64>);

impl Recent {
    // Ignore call IDs. New content at the same path or different results
    // for the same check are evidence. Never retain file contents here.
    pub(super) fn record(&mut self, call: &Call, result: &ToolResult) -> bool {
        let mut hash = DefaultHasher::new();
        (&call.name, &call.args, &result.content).hash(&mut hash);
        let fingerprint = hash.finish();
        let new = !self.0.contains(&fingerprint);
        self.0.push_back(fingerprint);
        if self.0.len() > 16 {
            self.0.pop_front();
        }
        new
    }
}

#[derive(Default)]
pub(super) struct Work {
    warned_active: bool,
    reports: usize,
    solo_steps: u8,
    idle: u32,
    stalls: u32,
    recent: Recent,
    progressed: bool,
    checked: bool,
    next: next::Search,
}

pub(super) enum Finish {
    Stop(Completion, String),
    Continue {
        notice: &'static str,
        prompt: String,
    },
}

fn open_items(todos: &[Todo]) -> Value {
    Value::Array(
        todos
            .iter()
            .filter(|t| t.status != Status::Completed)
            .take(6)
            .map(|t| Value::String(t.step.chars().take(160).collect()))
            .collect(),
    )
}

impl Work {
    pub(super) fn finish(
        &mut self,
        run: &Run<'_>,
        step: &step::Step<'_>,
        calls: &[Call],
        objective: &str,
        input: &overflow::TurnInput,
        history: &[Message],
    ) -> Result<Finish> {
        let [call] = calls else {
            bail!("call finish_persistent alone");
        };
        let args = &call.args;
        ensure!(
            !run.board.decision.pending(),
            "wait for the pending answer before finishing"
        );
        ensure!(
            !run.board.has_messages()
                && (!run.mode.is_swarm() || run.board.read(run.who, run.cursor).1.is_empty()),
            "review the new input and results before finishing"
        );
        let required = |name| -> Result<&str> {
            let s = field(args, name)?.trim();
            ensure!(!s.is_empty(), "expected nonempty {name}");
            Ok(s)
        };
        let summary = required("summary")?;
        let evidence = required("evidence")?;
        match required("status")? {
            "blocked" => {
                // Some providers repeat calls from the previous tool set.
                // Check the blocker with the lead's normal tools in view.
                if step.stage == Stage::Regroup {
                    self.solo_steps = 0;
                    bail!(
                        "The assignment step temporarily hid your work tools. Your permitted tools are available again. Check the blocker and try an independent improvement within scope. Finish only if all useful work is blocked."
                    );
                }
                ensure!(
                    !run.board.pool.pending() && run.board.jobs.running() == 0,
                    "wait for outstanding workers and background jobs before declaring a blocker"
                );
                let tried = required("alternatives")?;
                // Challenge a bare assertion once. Sometimes even inspection
                // is impossible or the user explicitly ruled it out.
                if !self.checked {
                    self.checked = true;
                    bail!(
                        "No checks recorded yet. Try a relevant permitted investigation or alternative. If even inspection is blocked, explain why before confirming."
                    );
                }
                if let Some(next) = self.next.reconsider(run, step) {
                    // Give a swarm lead room to act before the next regroup.
                    self.solo_steps = 0;
                    return Ok(next);
                }
                Ok(Finish::Stop(
                    Completion::Blocked,
                    format!("{summary}\nBlocked: {evidence}\nAlternatives: {tried}"),
                ))
            }
            "user_limit" => {
                let limit = required("limit")?;
                let quoted = |text: &str| limit::matches(text, limit);
                ensure!(
                    quoted(objective)
                        || quoted(&run.board.objective)
                        || input.any_steer(history, quoted),
                    "quote the full explicit stopping condition from the user, or continue working"
                );
                // Finishing drops active workers. Warn once, but never let a
                // stuck worker hold up the user's limit.
                let active = run.board.pool.active_names();
                if !active.is_empty() && !std::mem::replace(&mut self.warned_active, true) {
                    // Not an error. One-shot runs report unresolved errors.
                    return Ok(Finish::Continue {
                        notice: "Checking active workers before stopping",
                        prompt: format!(
                            "Workers still active: {}. Finishing now stops them and loses unfinished work. Wait for their reports with board, or repeat this call to stop them now.",
                            active.join(", ")
                        ),
                    });
                }
                Ok(Finish::Stop(
                    Completion::UserLimit,
                    format!("{summary}\nUser limit reached: {limit}\n{evidence}"),
                ))
            }
            _ => bail!("continue improving the project until a user limit or an evidenced blocker"),
        }
    }

    pub(super) fn regroup(&mut self, run: &Run<'_>, remaining: usize) -> bool {
        if !run.lead() || run.mode != Mode::PersistentSwarm || remaining <= 2 {
            return false;
        }
        let board = run.board;
        if board.pool.active()
            || board.has_messages()
            || board.decision.pending()
            || board.has_queued_turn()
        {
            self.solo_steps = 0;
            return false;
        }
        if self.solo_steps == SOLO_STEPS {
            return true;
        }
        self.solo_steps += 1;
        false
    }

    pub(super) fn record(&mut self, call: &Call, result: &ToolResult) {
        if !result.error
            && matches!(
                call.name.as_str(),
                "subagent" | "continue_solo" | "sleep" | "ask_user_async" | "ask_user"
            )
        {
            self.solo_steps = 0;
        }
        if !result.error && call.name == "subagent" {
            self.warned_active = false;
        }
        self.checked |= !matches!(
            call.name.as_str(),
            "finish_persistent" | "sleep" | "current_time" | "update_plan"
        );
        if result.error
            || result.content == tools::UNCHANGED
            || matches!(call.name.as_str(), "current_time" | "update_plan")
        {
            return;
        }
        self.progressed |= self.recent.record(call, result);
    }

    pub(super) fn check_idle(&self, agent: &Agent) -> Result<()> {
        let idle = self.idle.saturating_add(self.stalls);
        ensure!(
            agent.max_idle_steps.is_none_or(|n| idle < n),
            "Persistent lead stopped after {idle} steps with no new evidence"
        );
        Ok(())
    }

    /// Continue from a short context, since a long one can hold the pattern
    /// the model keeps repeating. Workers, the board and the checklist stay.
    pub(super) fn restart(
        run: &Run<'_>,
        history: &mut Vec<Message>,
        input: &mut overflow::TurnInput,
        mut hint: String,
    ) {
        input.restart(history);
        hint.push_str(" Earlier context was shortened. Check current files before relying on it.");
        let open = open_items(&run.board.todos.lock().unwrap());
        if open.as_array().is_some_and(|items| !items.is_empty()) {
            hint.push_str(&format!(" Remaining checklist: {open}."));
        }
        if run.mode.is_swarm() {
            hint.push_str(&format!(" {}", run.board.pool.status(run.who)));
        }
        history.push(Message::User(hint));
    }

    /// Keep the run alive when the model repeatedly spends its whole output
    /// budget. These steps count as idle.
    pub(super) async fn recover(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
        input: &mut overflow::TurnInput,
        delay_ms: u64,
        hint: String,
    ) {
        self.stalls = self.stalls.saturating_add(1);
        Self::restart(run, history, input, hint);
        if agent
            .max_idle_steps
            .is_some_and(|n| self.idle.saturating_add(self.stalls) >= n)
            || run.board.has_queued_turn()
        {
            return;
        }
        agent.observer.event(
            run.who,
            Event::Next(&format!(
                "Output limit reached again. Resting {}s, then continuing from a shorter context. Full transcript retained.",
                delay_ms / 1000
            )),
        );
        let _ = agent.rest(run, delay_ms).await;
    }

    /// Wait for the server without changing the conversation. New input
    /// retries at once. These steps count as idle.
    pub(super) async fn outage(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        error: &anyhow::Error,
        delay_ms: u64,
    ) {
        self.stalls = self.stalls.saturating_add(1);
        if run.lead()
            && agent
                .max_idle_steps
                .is_some_and(|n| self.idle.saturating_add(self.stalls) >= n)
        {
            return;
        }
        agent.observer.event(
            run.who,
            Event::Next(&format!(
                "Model server unavailable. Retrying in {}s. {}",
                delay_ms / 1000,
                context::excerpt(&error.to_string(), 320)
            )),
        );
        let _ = agent.rest(run, delay_ms).await;
    }

    pub(super) async fn after_step(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
    ) {
        if std::mem::take(&mut self.progressed) || run.board.has_messages() {
            self.idle = 0;
            self.stalls = 0;
            return;
        }
        self.idle = self.idle.saturating_add(1);
        if agent.max_idle_steps.is_some_and(|n| self.idle >= n) {
            return;
        }
        if self.idle < 3 || run.board.has_queued_turn() {
            return;
        }
        if self.idle == 3 || self.idle.is_multiple_of(8) {
            // Marking an item done, reporting progress, then choosing the
            // next task can hit the idle threshold before the first action.
            let planned = matches!(history.last(), Some(Message::Results(rs))
                if rs.iter().any(|r| r.name == "update_plan" && !r.error))
                && run
                    .board
                    .todos
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|t| t.status == Status::InProgress);
            let reminder = if planned {
                "[Persistent follow-up] The plan is set. Act on the in_progress task now. Use the available tools to deliver and verify that task before replanning. Respect the user's constraints and change direction only if blocked."
            } else {
                "[Persistent follow-up] Avoid repeating the same calls or reports. Choose a different test, research question or concrete improvement. If all useful paths are blocked, explain the evidence and alternatives with finish_persistent."
            };
            history.push(Message::User(reminder.into()));
        }
        let delay = 1_000 << (self.idle - 3).min(6);
        agent.observer.event(
            "lead",
            Event::Next(&format!(
                "No new evidence. Resting {}s before retrying.",
                delay / 1000
            )),
        );
        let _ = agent.rest(run, delay).await;
    }

    pub(super) async fn follow_up(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
    ) {
        let next = self.reports % if agent.search.is_some() { 4 } else { 3 };
        let suggestion = match (agent.current_access(), next) {
            (_, 3) => {
                "Use web_search for an open design question if relevant. Apply the evidence within your permissions."
            }
            (Access::Read, _) => {
                "Stay read-only. Check the next unresolved question and report specific evidence and file locations."
            }
            (_, 0) => "For requested changes, turn a finding into a failing test and fix it now.",
            (_, 1) => {
                "For requested changes, fix one robustness or code quality gap and verify it."
            }
            _ => {
                "For requested changes, build one useful feature or usability improvement and verify it."
            }
        };
        self.reports += 1;
        self.after_step(agent, run, history).await;
        if run.mode.is_swarm() {
            self.solo_steps = SOLO_STEPS;
        } else if self.reports == 1 || self.idle <= 1 {
            agent.observer.event(
                "lead",
                Event::Next("Checking for more work · persistent mode"),
            );
        }
        let open = open_items(&run.board.todos.lock().unwrap());
        history.push(Message::User(format!(
            "[Persistent follow-up] Honor user constraints, including review-only scope. Finish open requirements first. \
             Remaining checklist: {open}. Choose one useful improvement. {suggestion} {SHOW_TASK}"
        )));
    }
}
