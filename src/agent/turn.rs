//! A single assignment. Keep the input, recovery and dispatch decisions
//! separate so every mode follows the same inference and settlement order.
use super::*;
use step::Step;
impl Agent {
    pub(super) fn steps<'a>(
        &'a self,
        mut run: Run<'a>,
        history: &'a mut Vec<Message>,
        objective: &'a str,
        turn_input: overflow::TurnInput,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let first_step = history.len();
            let who = run.who;
            let mut files = self.workspace.clone();
            files.history = Some(run.board.files.clone());
            files.observations = Some(
                run.board
                    .observations
                    .lock()
                    .unwrap()
                    .entry(who.to_owned())
                    .or_default()
                    .clone(),
            );
            let mut reviewer = review::Reviewer::for_run(self, &run, objective);
            let limit = if run.lead() {
                self.step_limit(&run)
            } else {
                run.board.pool.remaining(who, self.step_limit(&run))
            };
            let mut turn = TurnState {
                evidence: Default::default(),
                files,
                objective,
                limit,
                first_step,
                stage: Stage::opening(self, &run, history).await?,
                turn_input,
                persistence: Default::default(),
                recovery: Default::default(),
                progress_check: Default::default(),
                uncoordinated: 0,
                quiet_polls: 0,
                notified_of_join: false,
                retried_launch: false,
                retried_assignment: false,
                plan_draft: None,
            };
            for budget in (1..=limit).rev() {
                // A self-review consumes a normal step. Keep the provisional
                // answer out of the conversation and the approval flow.
                if let Some(draft) = turn.plan_draft.take()
                    && !run.board.has_messages()
                    // Like a final report, the last available review must
                    // close admission before starting its model request.
                    && ((budget > 1 && run.board.remaining_requests(self) > 1)
                        || run.board.seal_if_empty())
                {
                    let checked = review::plan(
                        self,
                        &run,
                        &turn.files,
                        turn.turn_input.messages(history),
                        draft,
                    )
                    .await;
                    if let Some(reply) = checked
                        && run.board.seal_if_empty()
                    {
                        self.observer.event(who, Event::Delta(&reply.text));
                        let answer = reply.text.clone();
                        history.push(Message::Assistant(reply));
                        return Ok(answer);
                    }
                    continue;
                }
                let remaining = turn.advance(self, &run, history, budget)?;
                let (step, reminder) = turn.prepare(self, &mut run, history, remaining).await;
                let final_swarm_report = step.stage == Stage::SwarmReport;
                let stage = step.stage;
                let result = step
                    .infer(&run, history, &mut turn.turn_input, reminder)
                    .await;
                let result = if final_swarm_report
                    || (run.lead() && stage.report() && run.mode.is_persistent())
                {
                    Ok(run.board.final_report(run.mode, history, result)?)
                } else {
                    result
                };
                let Some(reply) = turn.accept(self, &run, history, result, remaining).await? else {
                    continue;
                };
                history.push(Message::Assistant(reply.clone()));
                let answer = if reply.calls.is_empty() {
                    turn.answer(self, &run, history, reply, remaining, &mut reviewer)
                        .await?
                } else {
                    turn.dispatch(self, &mut run, history, &reply, &step)
                        .await?
                };
                if let Some(answer) = answer {
                    return Ok(answer);
                }
            }
            bail!("{who} reached the {} step limit without finishing", limit)
        })
    }
}

/// Close admission before announcing a stop. An already accepted message
/// supersedes the proposal, even when the tool arguments were valid.
fn resolve_finish(
    proposal: persistent::Finish,
    run: &Run<'_>,
    agent: &Agent,
) -> (FinishDecision, String) {
    match proposal {
        persistent::Finish::Stop(status, answer) if run.board.seal_if_empty() => {
            (FinishDecision::Stop(status), answer)
        }
        persistent::Finish::Stop(_, _) => (
            FinishDecision::Continue,
            "Review the newly received input before finishing.".into(),
        ),
        persistent::Finish::Continue { notice, prompt } => {
            agent.observer.event(run.who, Event::Next(notice));
            (FinishDecision::Continue, prompt)
        }
    }
}

struct TurnState<'a> {
    evidence: evidence::Evidence,
    files: Workspace,
    objective: &'a str,
    first_step: usize,
    limit: usize,
    stage: Stage,
    turn_input: overflow::TurnInput,
    persistence: persistent::Work,
    recovery: recovery::Recovery,
    progress_check: prompt::ProgressCheck,
    uncoordinated: usize,
    quiet_polls: usize,
    notified_of_join: bool,
    retried_launch: bool,
    retried_assignment: bool,
    plan_draft: Option<Reply>,
}

impl TurnState<'_> {
    fn start_assignment(&mut self, agent: &Agent, history: &mut Vec<Message>) {
        self.stage = Stage::Assign;
        let mut hint = agent.launch_hint();
        if self.evidence.has_pages() {
            hint.push_str(" Some results are excerpts. Give workers file paths and what to check. Only you can use these result_page IDs after launch.");
        }
        // A short request can be buried under many pages of inspection.
        // Repeat it whole or not at all. A trailing constraint can reverse
        // the meaning, and intervening user input can change the scope.
        if self.objective.len() <= 512 && !self.turn_input.any_steer(history, |_| true) {
            hint.push_str("\n\nUser request\n");
            hint.push_str(self.objective);
        }
        history.push(Message::User(hint));
    }

    fn advance(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
        budget: usize,
    ) -> Result<usize> {
        let who = run.who;
        if run.lead()
            && run.mode.is_persistent()
            && !run.board.has_messages()
            && !run.board.has_queued_turn()
        {
            self.persistence.check_idle(agent)?;
        }
        if !run.lead() && (!run.mode.is_persistent() || agent.max_steps != usize::MAX) {
            run.board.pool.spend(who, budget - 1);
        }
        // A queue request shortens an open-ended turn to its final
        // report, even if the model would keep issuing tools. Reuse
        // normal final-step handling to collect all worker results.
        let remaining = if budget < self.limit
            && run.lead()
            && run.mode.is_persistent()
            && run.board.has_queued_turn()
        {
            self.stage = Stage::Work;
            1
        } else {
            budget
        };
        self.stage = self.stage.with_budget(run, remaining, self.limit)?;
        if self.stage == Stage::Work && self.persistence.regroup(run, remaining) {
            self.stage = Stage::Regroup;
            agent.observer.phase(who, RunPhase::PlanningAssignments);
            agent
                .observer
                .event(who, Event::Next("Planning the next swarm assignments"));
            history.push(Message::User(format!(
                "[Swarm] {} {}",
                run.board.pool.status(who),
                prompt::REGROUP_HINT
            )));
        }
        Ok(remaining)
    }
    async fn prepare<'a>(
        &mut self,
        agent: &'a Agent,
        run: &mut Run<'_>,
        history: &mut Vec<Message>,
        remaining: usize,
    ) -> (Step<'a>, Option<Message>) {
        let who = run.who;
        let integrating = self.stage.integrating();
        let final_swarm_report = self.stage == Stage::SwarmReport;
        if integrating && !run.board.finishing() {
            if run.board.pool.active() {
                agent.observer.event(
                    who,
                    Event::Next("Waiting for final worker reports before integration."),
                );
            }
            run.board.join_workers(&*agent.observer).await;
            self.turn_input.after_join(history);
        }
        if run.mode.is_swarm() {
            // Once only the final report remains there is no step
            // available for another correction. Deliver queued posts.
            run.board.deliver(agent, final_swarm_report);
            // A lead repeatedly requesting empty polls is waiting,
            // not doing work. Park *between* calls without another
            // inference. Any worker report or user post wakes it.
            if run.lead() && run.board.pool.active() && self.quiet_polls >= 2 {
                let mut cursor = run.cursor;
                let _ = run
                    .board
                    .wait(who, &mut cursor, LEAD_BOARD_WAIT, &*agent.observer)
                    .await;
            }
            loop {
                let (end, posts) = run.board.read(who, run.cursor);
                run.cursor = end;
                if posts.is_empty() {
                    break;
                }
                self.quiet_polls = 0;
                self.turn_input
                    .swarm_posts(history, &run.board.pool.board_status(who), &posts);
                if !integrating {
                    break;
                }
            }
            // The lead starts waiting once. Keep the worker's existing
            // prefix intact even if it needs several more tools to finish.
            if !run.lead()
                && !self.stage.report()
                && !self.notified_of_join
                && run.board.finishing()
            {
                history.push(Message::User(
                    "[rupi] The lead is waiting. Finish your work and report without polling."
                        .into(),
                ));
                self.notified_of_join = true;
            }
        }
        let before_input = history.len();
        if run.lead() {
            if remaining == 1 && run.board.decision.pending() {
                run.board.decision.wait().await;
            }
            if let Some(answer) = run.board.decision.take() {
                history.push(Message::User(answer));
            }
            if remaining == 1 && !run.mode.is_swarm() && run.board.pool.active() {
                run.board.join_workers(&*agent.observer).await;
            }
            run.board.append_shell_results(history, who);
            run.board
                .append_messages(
                    history,
                    &mut self.turn_input,
                    remaining == 1,
                    &*agent.observer,
                )
                .await;
            // A worker can finish while a steering command is running.
            if !run.mode.is_swarm()
                && let Some((count, reports)) = run.board.pool.take_reports()
            {
                history.push(Message::User(format!("[Worker reports]\n{reports}")));
                agent.observer.phase(who, RunPhase::WorkerReports(count));
            }
        } else {
            run.board.append_shell_results(history, who);
        }
        let step = agent.step(run, &self.files, self.stage, remaining, &mut self.recovery);
        // Keep fresh instructions and answers last. A swarm-wide
        // check can accompany a board update or a regroup step.
        let reminder = if final_swarm_report {
            Some(run.board.progress.lock().unwrap().swarm_report_hint())
        } else if self.stage.report() && !run.lead() {
            Some(Message::User(
                "[rupi] No tools remain. Give your final report now, including unfinished work."
                    .into(),
            ))
        } else if remaining <= 2 || run.board.has_queued_turn() || history.len() != before_input {
            None
        } else if self.stage == Stage::Inspect && step.allows("git_status") {
            // Keep the variable count after reusable project instructions and
            // out of later turns. The preservation rule stays in the system prompt.
            run.board
                .staged_notice()
                .map(|s| Message::User(format!("[rupi] {s}")))
        } else if step.can_assign_changes()
            && let Some(hint) = self.progress_check.swarm_reminder(run, &*agent.observer)
        {
            Some(hint)
        } else if step.allows("edit") && matches!(history.last(), Some(Message::Results(_))) {
            let hint = self.progress_check.reminder(run);
            if run.lead() {
                hint
            } else {
                // Only a worker's private history can retain this check.
                // Keep its prefix intact through retries and reassignment.
                history.extend(hint);
                None
            }
        } else {
            None
        };
        (step, reminder)
    }
    async fn accept(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
        result: Result<Reply>,
        remaining: usize,
    ) -> Result<Option<Reply>> {
        let who = run.who;
        // Inspection has a tiny budget, so a cutoff there is not a loop.
        let looped = self.stage != Stage::Inspect
            && result
                .as_ref()
                .is_err_and(|e| e.is::<http::ReasoningOnly>());
        let hint = |prompt: &str| {
            let mut hint = prompt.to_owned();
            if self.stage == Stage::Assign {
                hint.push(' ');
                hint.push_str(agent.assignment_example());
            }
            hint
        };
        // A local server can take minutes to restart. Unattended work should
        // still be there afterwards, with its conversation intact.
        if let Err(error) = &result
            && run.mode.is_persistent()
            && !run.board.has_queued_turn()
            && run.board.remaining_requests(agent) > 0
            && let Some(delay_ms) = self.recovery.outage(error, self.stage, remaining)
        {
            self.persistence.outage(agent, run, error, delay_ms).await;
            return Ok(None);
        }
        let decision = self.recovery.accept(result, self.stage, remaining);
        if let Err(error) = &decision
            && run.lead()
            && run.mode.is_persistent()
            && run.board.remaining_requests(agent) > 0
            && let Some(stall) = self.recovery.stall(error, self.stage, remaining)
        {
            let hint = hint(stall.prompt);
            self.persistence
                .recover(
                    agent,
                    run,
                    history,
                    &mut self.turn_input,
                    stall.delay_ms,
                    hint,
                )
                .await;
            return Ok(None);
        }
        let mut reply = match decision {
            Err(error)
                if run.lead()
                    && run.mode.is_persistent()
                    && history[self.first_step..]
                        .iter()
                        .any(|m| matches!(m, Message::Assistant(_))) =>
            {
                let heading = if self.stage == Stage::Assign && error.is::<http::OutputLimit>() {
                    "The swarm assignment reached the model output limit. No workers started."
                } else {
                    "Persistent work interrupted. Check the completed steps before resuming."
                };
                return Err(error.context(run.board.partial_answer(
                    history,
                    heading,
                    "persistent request failed",
                )));
            }
            Err(error) if self.stage == Stage::Assign => {
                return Err(error.context("Swarm launch failed. No workers started."));
            }
            Err(error) => return Err(error),
            Ok(recovery::Decision::Ready(reply)) => reply,
            Ok(recovery::Decision::Retry { notice, prompt }) => {
                agent.observer.event(who, Event::Next(&notice));
                let hint = hint(prompt);
                // Reasoning returns after one usable reply. Over the same long
                // context it can loop again, so shorten that context now.
                if looped
                    && run.lead()
                    && run.mode.is_persistent()
                    && self.turn_input.is_large(history)
                {
                    agent.observer.event(
                        who,
                        Event::Next("The model got stuck reasoning over a long context. Continuing from a shorter one. Full transcript retained."),
                    );
                    persistent::Work::restart(run, history, &mut self.turn_input, hint);
                } else {
                    history.push(Message::User(hint));
                }
                return Ok(None);
            }
            Ok(recovery::Decision::Delegate) => {
                agent.observer.event(
                    who,
                    Event::Next("Inspection hit the output limit. Moving to worker assignment."),
                );
                self.start_assignment(agent, history);
                return Ok(None);
            }
        };
        // The assignment response is obsolete. Resume with ordinary
        // tools so a correction can withdraw delegation altogether.
        if self.stage.launching() && run.board.has_steering() {
            self.stage = Stage::Work;
            return Ok(None);
        }
        ensure!(
            reply.calls.len() <= 512,
            "Too many calls in one reply (maximum 512)"
        );
        for call in &mut reply.calls {
            tools::normalize_inspection_keys(call);
            normalize_assignment(call);
        }
        // Some servers accept a forced tool choice but return prose
        // or calls from the previous tool set.
        // Replaying an inspection-time claim that workers are unavailable
        // can trap the model in a loop after its tool set changes.
        if self.stage == Stage::Assign && !reply.calls.iter().any(|c| c.name == "subagent") {
            ensure!(
                !self.retried_launch && remaining > 2,
                "Swarm launch failed. The model did not call subagent. No workers started."
            );
            self.retried_launch = true;
            agent.observer.event(
                who,
                Event::Next("No assignments received. Retrying swarm launch once."),
            );
        }
        if self.stage.launching() && reply.calls.is_empty() {
            if self.stage == Stage::Inspect {
                self.start_assignment(agent, history);
            } else {
                history.push(Message::User(agent.launch_retry_hint()));
            }
            return Ok(None);
        }
        Ok(Some(reply))
    }
    async fn answer(
        &mut self,
        agent: &Agent,
        run: &Run<'_>,
        history: &mut Vec<Message>,
        reply: Reply,
        remaining: usize,
        reviewer: &mut Option<review::Reviewer<'_>>,
    ) -> Result<Option<String>> {
        let who = run.who;

        if run.lead() && run.board.has_messages() {
            return Ok(None);
        }
        if run.lead() && run.board.decision.pending() && !run.board.has_queued_turn() {
            agent.observer.phase(who, RunPhase::WaitingForAnswer);
            agent.wait_for_input(run).await;
            if !run.board.has_queued_turn() {
                return Ok(None);
            }
        }
        // A persistent lead has other work to choose from instead.
        if remaining > 1
            && !(run.lead() && run.mode.is_persistent())
            && agent.await_shell(run, history).await
        {
            return Ok(None);
        }
        if run.lead() && !run.mode.is_swarm() && run.board.pool.pending() {
            run.board
                .pool
                .wait_for_report(run.board, &*agent.observer)
                .await;
            return Ok(None);
        }
        if run.lead() && run.mode == Mode::Goal {
            history.push(Message::User("Continue toward the goal. Call finish_goal with evidence when complete, answered or blocked.".into()));
            return Ok(None);
        }
        if run.mode.is_swarm() {
            // Messages may arrive during generation. Never finalize over an
            // unread update or while another worker is still active.
            run.board.deliver(agent, false);
            let (_, unread) = run.board.read(who, run.cursor);
            if !unread.is_empty() {
                if !run.lead() && remaining == 1 {
                    history.push(Message::User(format!(
                        "[Swarm posts during final report]\n{unread}"
                    )));
                    return Ok(Some(format!(
                        "{}\n[Posts arrived during the final step and remain unhandled.]",
                        reply.text
                    )));
                }
                return Ok(None);
            }
            if run.lead() && run.board.pool.active() {
                let mut cursor = run.cursor;
                let _ = run.board.wait(who, &mut cursor, 30, &*agent.observer).await;
                if run.board.read(who, run.cursor).1.is_empty() {
                    history.push(Message::User(format!(
                        "Continue coordinating. {}",
                        run.board.pool.status(who)
                    )));
                }
                return Ok(None);
            }
        }
        if let Some(reviewer) = reviewer {
            if let Some(answer) = reviewer
                .after_answer(history, &mut self.turn_input, remaining)
                .await?
            {
                return Ok(Some(answer));
            }
            return Ok(None);
        }
        if run.lead() && run.mode.is_persistent() && remaining > 1 && !run.board.has_queued_turn() {
            if remaining > 2 {
                self.persistence.follow_up(agent, run, history).await;
            } else if !run.mode.is_swarm() {
                // SwarmReport supplies its own final instruction.
                history.push(Message::User(
                    "[rupi] The step limit leaves only a report. Summarize verified results and unfinished work.".into()
                ));
            }
            return Ok(None);
        }
        if run.proposes_plan(agent) && remaining > 1 && run.board.remaining_requests(agent) > 0 {
            history.pop();
            self.plan_draft = Some(reply);
            return Ok(None);
        }
        if run.lead() && !run.board.seal_if_empty() {
            return Ok(None);
        }
        if run.proposes_plan(agent) {
            agent.observer.event(who, Event::Delta(&reply.text));
        }
        Ok(Some(reply.text))
    }
    async fn dispatch(
        &mut self,
        agent: &Agent,
        run: &mut Run<'_>,
        history: &mut Vec<Message>,
        reply: &Reply,
        step: &Step<'_>,
    ) -> Result<Option<String>> {
        let who = run.who;
        let remaining = step.remaining;
        let cursor_before_tools = run.cursor;
        let mut results = vec![];
        let mut finish = None;
        self.files.instructions_sent();
        let mut reads = std::collections::VecDeque::new();
        for (index, call) in reply.calls.iter().enumerate() {
            if run.mode.is_swarm() && !run.lead() {
                run.board.pool.activity(who, Some(&call.name));
            }
            agent.observer.event(who, Event::Tool(call));
            if reads.is_empty()
                && call.name == "read"
                && step.allows("read")
                && run.lead()
                && !run.board.pool.active()
                && reply.calls.get(index + 1).is_some_and(|c| c.name == "read")
            {
                reads =
                    invoke::reads(&mut self.files, &reply.calls[index..], &*agent.observer).await;
            }
            let outcome = if let Some(read) = reads.pop_front() {
                read
            } else if !step.allows(&call.name) {
                // Keep a result for every stale call, but give the recovery
                // instruction once. Inspection already ends in a launch hint.
                Err(anyhow::anyhow!(if self.stage == Stage::Assign
                    && index + 1 == reply.calls.len()
                    && !reply.calls.iter().any(|c| c.name == "subagent")
                {
                    agent.launch_retry_hint()
                } else if self.stage.launching() {
                    "Not run. Assign workers with subagent first.".to_owned()
                } else if self.stage == Stage::Regroup {
                    prompt::REGROUP_HINT.to_owned()
                } else {
                    "tool unavailable in this mode".to_owned()
                }))
            } else if call.name == "result_page" {
                self.evidence.read(&call.args)
            } else if call.name == "subagent" {
                agent.delegate(run, self.stage, &call.args).await
            } else if call.name == "continue_solo" {
                persistent::solo(&call.args, reply.calls.len())
            } else if matches!(call.name.as_str(), "finish_persistent" | "finish_goal") {
                let proposal = if call.name == "finish_persistent" {
                    self.persistence.finish(
                        run,
                        step,
                        &reply.calls,
                        self.objective,
                        &self.turn_input,
                        history,
                    )
                } else if run.board.pool.pending() {
                    Err(anyhow::anyhow!(
                        "Review outstanding worker reports before finishing."
                    ))
                } else {
                    goal::finish(&call.args, reply.calls.len(), run.board, remaining)
                };
                proposal.map(|proposal| {
                    let (decision, text) = resolve_finish(proposal, run, agent);
                    if let FinishDecision::Stop(status) = decision {
                        *run.board.completion.lock().unwrap() = Some(status);
                        finish = Some(text.clone());
                    }
                    agent.observer.event(
                        who,
                        Event::FinishDecision {
                            call_id: &call.id,
                            decision,
                        },
                    );
                    text
                })
            } else {
                agent.invoke(run, call, &mut self.files).await
            };
            if call.name == "subagent" && outcome.is_ok() {
                // A follow-up may put any former writer back to work.
                run.handoffs.clear();
                self.stage = Stage::Work;
            }
            let mut result = ToolResult::from_call(call, outcome);
            if result.error
                && call.name == "edit"
                && step.allows("edit")
                && agent.observer.tracks_edit_retries()
                && !call.id.is_empty()
                && call.id.len() <= 128
            {
                result.content.push_str(&format!(
                    "\nIf correcting this same edit, include \"supersedes\":{} in the retry.",
                    json!(call.id)
                ));
            }
            result.content = clip(result.content);
            if self
                .evidence
                .limit(&mut result, step.stage, reply.calls.len())
                && call.name == "read"
                && let Some(name) = call.args["path"].as_str()
                && let Ok(path) = self.files.resolve(name)
                && let Some(seen) = &self.files.observations
            {
                seen.mark_partial(&path);
            }
            if result.error {
                agent.observer.event(who, Event::Error(&result.content))
            }
            agent.observer.event(who, Event::Result(&result));
            if agent.workflow
                && run.mode.is_swarm()
                && !run.lead()
                && let Some(path) = swarm::project_change(call, &result)
                && let Ok(file) = agent
                    .workspace
                    .root()
                    .join(path)
                    .strip_prefix(agent.workspace.root())
            {
                run.board.pool.published(who, file);
            }
            if run.mode.is_persistent() && run.lead() {
                self.persistence.record(call, &result);
            }
            if result.name == "bash"
                && !result.error
                && !call.is_background_shell()
                && !result.moved_to_background()
            {
                run.board.jobs.resolve_failures(call);
            }
            if run.mode == Mode::Goal {
                run.board.checks.record(who, call, &result);
            }
            if step.allows("edit") {
                self.progress_check.record(call, &result);
            }
            if run.mode.is_swarm() || run.mode.is_persistent() {
                let changed = {
                    let mut progress = run.board.progress.lock().unwrap();
                    let before = progress.changes;
                    progress.record(&agent.workspace, call, &result);
                    progress.changes != before
                };
                if run.mode == Mode::PersistentSwarm && changed {
                    run.board.pool.project_changed();
                }
            }
            if let Some(progress) = &mut run.progress
                && let Some(path) = progress.record(&agent.workspace, call, &result)
                && run.mode.is_swarm()
            {
                let post = Post {
                    from: who.into(),
                    to: Some("lead".into()),
                    message: format!("[Progress] Changed {path}. Work is still in progress."),
                };
                agent.observer.board_post(who, &post, PostKind::FirstEdit);
                run.board.post(post);
            }
            results.push(result);
        }
        // A model that just recovered from a stale tool choice can
        // still need one correction to its first assignment batch.
        if self.stage == Stage::Assign && run.board.has_steering() {
            self.stage = Stage::Work;
        }
        if self.stage == Stage::Assign
            && let Some(rejected) = results.iter().find(|r| r.name == "subagent")
        {
            ensure!(
                !self.retried_assignment && remaining > 2,
                "Swarm launch failed. No workers started. {}",
                rejected.content
            );
            self.retried_assignment = true;
            agent
                .observer
                .event(who, Event::Next("Retrying rejected assignments once."));
        }
        if run.lead() && run.mode.is_swarm() {
            // A full wait already paid the polling backoff. Never
            // park for another interval before returning control.
            let empty_poll = results.len() == 1
                && results[0].name == "board"
                && !results[0].error
                && reply.calls[0].args["wait"].as_u64().unwrap_or(0) < LEAD_BOARD_WAIT
                && run.cursor == cursor_before_tools;
            self.quiet_polls = if empty_poll { self.quiet_polls + 1 } else { 0 };
        }
        history.push(Message::Results(results));
        if run.lead() && run.mode.is_persistent() && remaining > 2 && finish.is_none() {
            self.persistence.after_step(agent, run, history).await;
        }
        if self.stage == Stage::Inspect {
            self.start_assignment(agent, history);
        }
        if run.lead() && run.mode.is_swarm() && run.board.pool.active() {
            if reply
                .calls
                .iter()
                .any(|c| matches!(c.name.as_str(), "board" | "post" | "subagent"))
            {
                self.uncoordinated = 0;
            } else {
                self.uncoordinated += 1;
                if self.uncoordinated == 4 {
                    history.push(Message::User(format!(
                        "[Swarm] {} Check progress and unblock workers before continuing your work.",
                        run.board.pool.status(who)
                    )));
                }
            }
        }
        if let Some(answer) = finish {
            history.push(Message::Assistant(Reply {
                text: answer.clone(),
                ..Default::default()
            }));
            return Ok(Some(answer));
        }
        Ok(None)
    }
}
