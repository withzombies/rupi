//! Dispatch an advertised action. The workspace path owns the final
//! permission and steering checks for both the lead and workers.
use super::*;
use tools::{count, flag, optional_field};

impl Agent {
    pub(super) async fn invoke(
        &self,
        run: &mut Run<'_>,
        call: &Call,
        files: &mut Workspace,
    ) -> Result<String> {
        let a = &call.args;
        match call.name.as_str() {
            "references" => {
                files
                    .references(
                        self.lsp_socket
                            .as_deref()
                            .context("Language server disabled")?,
                        a,
                    )
                    .await
            }
            "current_time" => Ok(time::OffsetDateTime::now_utc().to_string()),
            "sleep" => self.rest(run, count(a, "duration_ms", 0)?).await,
            "update_plan" => {
                let todos: Vec<Todo> = serde_json::from_value(a["plan"].clone())?;
                ensure!(
                    todos.len() <= 100
                        && todos.iter().all(|t| !t.step.trim().is_empty())
                        && todos
                            .iter()
                            .filter(|t| t.status == Status::InProgress)
                            .count()
                            <= 1,
                    "expected up to 100 steps and at most one in progress"
                );
                self.observer.event(run.who, Event::Plan(&todos));
                *run.board.todos.lock().unwrap() = todos;
                Ok("Plan updated".into())
            }
            "ask_user" | "ask_user_async" => {
                ensure!(
                    !run.lead() || !run.board.decision.pending(),
                    "a question is already pending"
                );
                let question = field(a, "question")?;
                let options: Vec<String> = a
                    .get("options")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?
                    .unwrap_or_default();
                // The terminal strips control characters before displaying
                // a choice. A recommendation must still have visible text.
                let has_text = |s: &str| s.chars().any(|c| !c.is_whitespace() && !c.is_control());
                ensure!(has_text(question), "expected a nonempty question");
                ensure!(
                    options.len() <= 9 && options.iter().all(|s| has_text(s)),
                    "expected at most nine nonempty options"
                );
                let persistent = run.mode.is_persistent();
                let recommendation = if persistent
                    || !options.is_empty()
                    || a.get("recommended").is_some()
                {
                    let n = count(a, "recommended", 0usize)?;
                    ensure!(
                        (1..=options.len()).contains(&n),
                        "supply options and set recommended to the number of your preferred answer (1 = first option)"
                    );
                    Some(Recommendation {
                        index: n - 1,
                        timeout: persistent.then(|| Duration::from_secs(60)),
                    })
                } else {
                    None
                };
                if call.name == "ask_user_async" {
                    return run.board.decision.request(
                        question.into(),
                        options,
                        recommendation.context("provide a recommendation")?,
                    );
                }
                self.observer.phase(run.who, RunPhase::WaitingForAnswer);
                self.observer
                    .ask_with_recommendation(run.who, question, &options, recommendation)
                    .await
                    .ok_or_else(|| anyhow::anyhow!("user dismissed the question"))
            }
            "web_page" => {
                self.search
                    .as_ref()
                    .context("Search disabled")?
                    .page(field(a, "url")?)
                    .await
            }
            "web_search" => {
                let limit = count(a, "limit", 5)?;
                ensure!((1..=10).contains(&limit), "expected limit between 1 and 10");
                self.search
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("search disabled"))?
                    .search(field(a, "query")?, limit)
                    .await
            }
            "wait_for_workers" => {
                if !run.board.pool.pending() {
                    return Ok("No workers are running. Use the reports already delivered.".into());
                }
                run.board
                    .pool
                    .wait_for_report(run.board, &*self.observer)
                    .await;
                Ok("Resumed. Check incoming reports and messages.".into())
            }
            "post" => {
                let p = Post {
                    from: run.who.into(),
                    to: optional_field(a, "to")?.map(str::to_owned),
                    message: field(a, "message")?.into(),
                };
                ensure!(!p.message.trim().is_empty(), "expected a nonempty post");
                run.board.publish(self, p)
            }
            "shell_log" => run.board.jobs.log(
                optional_field(a, "id")?.unwrap_or(""),
                optional_field(a, "query")?.unwrap_or(""),
                count(a, "offset", 0)?,
            ),
            "shell_status" => {
                let id = optional_field(a, "id")?.unwrap_or("");
                let seconds = count(a, "wait", 0)?;
                let stop = flag(a, "stop")?;
                if id.is_empty() {
                    ensure!(!stop, "stop needs the id of one job");
                    return run.board.jobs.status("");
                }
                if stop {
                    run.board.jobs.stop_from_agent(id, run.who)?;
                    return run.board.jobs.wait(id, 5, run.who).await;
                }
                tokio::select! {
                    result=run.board.jobs.wait(id,seconds,run.who)=>result,
                    _=run.board.steering(), if run.lead()=>run.board.jobs.wait(id, 0, run.who).await,
                }
            }
            "board" => Ok(run.check_board(count(a, "wait", 0)?, &*self.observer).await),
            _ => self.workspace_tool(run, call, files).await,
        }
    }

    async fn workspace_tool(
        &self,
        run: &mut Run<'_>,
        call: &Call,
        files: &mut Workspace,
    ) -> Result<String> {
        let (name, a) = (call.name.as_str(), &call.args);
        if name == "bash" {
            files.prepare_shell_scratch()?;
        }
        if matches!(name, "read" | "write" | "edit")
            && let Some(path) = a["path"].as_str()
        {
            if files.discover(path) {
                self.observer
                    .event(run.who, Event::Next(&files.nested_context()));
            }
            if name != "read" && files.needs_review(path) {
                bail!(
                    "New nested project instructions discovered. Review them before retrying this change."
                );
            }
        }
        let preview = self.prepare(run, call, files).await?;
        if call.is_background_shell() {
            let (command, timeout) = files.bash_request(a, preview.as_ref())?;
            let id = run
                .board
                .jobs
                .start_resolved(files.clone(), command, timeout, run.who)?;
            return Ok(format!(
                "Started background shell {id}. Completion will be reported. Use shell_status with id {id} for output or to wait."
            ));
        }
        let claim = run.claim(files, call)?;
        let mut launched = false;
        let mut log = None;
        let result = if name == "bash" {
            let (command, seconds) = files.bash_request(a, preview.as_ref())?;
            let observer = self.observer.clone();
            let who = run.who.to_owned();
            match run
                .board
                .jobs
                .foreground(
                    files.clone(),
                    command.into(),
                    seconds,
                    move |c| observer.event(&who, Event::Shell(c)),
                    run.who,
                    FOREGROUND_SHELL,
                )
                .await?
            {
                tools::Foreground::Moved(id, overdue) => {
                    let mut text = format!(
                        "Moved to background shell {id}. Still running. Use shell_status to verify its exit."
                    );
                    if overdue {
                        text.push_str(" It ran for 1 minute. Its result will arrive automatically. Do independent work, or call sleep to wait. If its output shows it is stuck, set stop to true and fix the cause before running it again.");
                    }
                    return Ok(text);
                }
                tools::Foreground::Finished {
                    result,
                    log: id,
                    launched: ran,
                } => {
                    launched = ran;
                    log = id;
                    result
                }
            }
        } else if name == "write" && !run.lead() && self.current_access() == Access::Write {
            files.write_with_readback(a, preview).await
        } else {
            files.execute_checked(name, a, preview, |_| ()).await
        };
        if let Some(progress) = &mut run.progress
            && let Err(error) = &result
            && let Some(stop) = error.downcast_ref::<tools::ShellInterrupted>()
        {
            progress.interrupted(stop);
        }
        if launched {
            self.observer
                .shell_boundary(run.who, call, ShellPhase::After)
                .await;
        }
        let result = if let Some(id) = log {
            result
                .map(|s| format!("[shell_log {id}]\n{s}"))
                .with_context(|| format!("shell_log {id}"))
        } else {
            result
        };
        let changed = result.as_deref().is_ok_and(|text| text != tools::UNCHANGED);
        claim.finish(run, changed);
        if changed && run.mode.is_swarm() && !run.lead() {
            run.board.pool.remember_file(run.who, files, call);
        }
        result
    }

    // Steering can arrive before, during, or on the last poll of approval
    // and observation. Only commands that have actually started may continue.
    async fn prepare(
        &self,
        run: &Run<'_>,
        call: &Call,
        files: &Workspace,
    ) -> Result<Option<tools::Preview>> {
        if !matches!(call.name.as_str(), "bash" | "write" | "edit") {
            return Ok(None);
        }
        let authorize = self.authorize(run, call, files);
        if !run.lead() {
            return authorize.await;
        }
        const STEERED: &str =
            "Skipped before execution due to user steering. Reconsider the pending request.";
        tokio::select! {
            biased;
            _ = run.board.steering() => bail!(STEERED),
            decision = authorize => {
                ensure!(!run.board.has_steering(), STEERED);
                decision
            }
        }
    }

    async fn authorize(
        &self,
        run: &Run<'_>,
        call: &Call,
        files: &Workspace,
    ) -> Result<Option<tools::Preview>> {
        ensure!(run.mode != Mode::Plan, "plan is read only");
        let mut changes = self.live_access.clone();
        loop {
            let access = changes
                .as_mut()
                .map_or_else(|| self.current_access(), |rx| *rx.borrow_and_update());
            let preview = match access {
                Access::All => None,
                Access::Write if call.name != "bash" => None,
                Access::Ask
                    if call.name == "bash"
                        && run.lead()
                        && files.shell_sandbox()
                        && !call.is_background_shell()
                        && call.args.get("timeout").is_none()
                        && self
                            .approved_check
                            .as_deref()
                            .is_some_and(|cmd| Some(cmd) == call.args["command"].as_str()) =>
                {
                    Some(files.preview(&call.name, &call.args)?)
                }
                Access::Ask => {
                    let preview = files.preview(&call.name, &call.args)?;
                    self.observer.phase(run.who, RunPhase::WaitingForApproval);
                    let decision = self.observer.approve_preview(run.who, call, &preview);
                    let approved = if let Some(rx) = &mut changes {
                        tokio::select! {
                            biased;
                            changed=rx.changed()=>{if changed.is_err(){changes=None}continue},
                            answer=decision=>answer,
                        }
                    } else {
                        decision.await
                    };
                    ensure!(approved, "permission denied for {}", call.name);
                    Some(preview)
                }
                _ => bail!("permission denied for {}", call.name),
            };
            if call.name == "bash" && !call.is_background_shell() {
                self.observer
                    .shell_boundary(run.who, call, ShellPhase::Before)
                    .await;
            }
            // The watch can change even on the final poll of a decision.
            // Re-evaluate the active policy before dispatching the mutation.
            if self.current_access() == access {
                return Ok(preview);
            }
        }
    }
}

/// Every agent gets its turn back from a slow command after this long. The
/// command keeps running with the same deadline.
const FOREGROUND_SHELL: Duration = Duration::from_secs(60);

// Only the lead with no live workers can skip claim and affinity handling.
// Never look past another tool, an unresolvable path or a repeated target.
fn read_group(calls: &[Call], resolve: impl Fn(&str) -> Result<PathBuf>) -> usize {
    let mut seen = HashSet::new();
    for call in calls.iter().take(4) {
        if call.name != "read" {
            break;
        }
        let Some(path) = call.args["path"].as_str().and_then(|s| resolve(s).ok()) else {
            break;
        };
        if !seen.insert(path) {
            break;
        }
    }
    seen.len()
}

pub(super) async fn reads(
    files: &mut Workspace,
    calls: &[Call],
    observer: &dyn Observer,
) -> std::collections::VecDeque<Result<String>> {
    let width = read_group(calls, |p| files.resolve(p));
    if width < 2 {
        return Default::default();
    }
    let group = &calls[..width];
    for call in group {
        if let Some(path) = call.args["path"].as_str()
            && files.discover(path)
        {
            observer.event("lead", Event::Next(&files.nested_context()));
        }
    }
    let mut snapshot = files.clone();
    snapshot.observations = files
        .observations
        .as_ref()
        .map(tools::Observations::pending);
    let results =
        futures_util::future::join_all(group.iter().map(|c| snapshot.execute("read", &c.args)))
            .await;
    if let (Some(seen), Some(pending)) = (&files.observations, snapshot.observations) {
        seen.publish(pending);
    }
    results.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn read_group_respects_barriers_aliases_and_concurrency_bound() {
        let paths = ["a", "b", "c", "d", "e", "a"];
        let mut calls = paths.map(|p| Call {
            id: p.into(),
            name: "read".into(),
            args: json!({"path":p}),
        });
        let width = |calls: &[Call]| read_group(calls, |p| Ok(PathBuf::from(p)));
        assert_eq!(width(&calls), 4);
        calls[2].name = "bash".into();
        assert_eq!(width(&calls), 2);
        assert_eq!(width(&calls[2..]), 0);
        assert_eq!(read_group(&calls, |_| Ok("alias".into())), 1);
    }
}
