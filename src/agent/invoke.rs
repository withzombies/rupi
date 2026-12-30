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
                run.board
                    .pool
                    .wait_for_report(run.board, &*self.observer)
                    .await;
                Ok("Resumed. Check incoming reports and messages.".into())
            }
            "post" => {
                let to = optional_field(a, "to")?.map(str::to_owned);
                if let Some(t) = &to
                    && t != "lead"
                    && !run.board.pool.is_active(t)
                {
                    let advice = if run.lead() {
                        "Use subagent to resume idle workers."
                    } else {
                        "Check board for earlier messages or ask the lead."
                    };
                    bail!("member {t} is not active. {advice}")
                }
                let p = Post {
                    from: run.who.into(),
                    to,
                    message: field(a, "message")?.into(),
                };
                ensure!(
                    !p.message.trim().is_empty() && p.message.len() <= 4096,
                    "expected a post of 1–4096 bytes"
                );
                self.observer.board_post(run.who, &p, PostKind::Update);
                run.board.post(p);
                Ok("Posted".into())
            }
            "shell_log" => run.board.jobs.log(
                optional_field(a, "id")?.unwrap_or(""),
                optional_field(a, "query")?.unwrap_or(""),
                count(a, "offset", 0)?,
            ),
            "shell_status" => {
                let id = optional_field(a, "id")?.unwrap_or("");
                let seconds = count(a, "wait", 0)?;
                if id.is_empty() {
                    return run.board.jobs.status("");
                }
                tokio::select! {
                    result=run.board.jobs.wait(id,seconds)=>result,
                    _=run.board.steering()=>run.board.jobs.wait(id, 0).await,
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
        if name == "bash" && flag(a, "background")? {
            ensure!(run.lead(), "Only the lead can start a background shell");
        }
        if name == "bash"
            || a["path"]
                .as_str()
                .is_some_and(|p| std::path::Path::new(p).starts_with("$TMPDIR"))
        {
            files.prepare_scratch()?;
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
        let result = files
            .execute_checked(name, a, preview, |control| {
                launched = true;
                log = run.board.jobs.capture(&control);
                self.observer.event(run.who, Event::Shell(control))
            })
            .await;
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
        claim.finish(run, result.is_ok());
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
