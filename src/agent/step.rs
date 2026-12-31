//! Snapshot the request contract once. An input overflow replaces only
//! messages. Later dispatch uses the tools this exact request advertised.
use super::*;

pub(super) struct Step<'a> {
    agent: &'a Agent,
    pub stage: Stage,
    pub remaining: usize,
    pub access: Access,
    tools: Vec<Tool>,
    system: String,
    options: StepOptions,
}

impl Agent {
    pub(super) fn step(
        &self,
        run: &Run<'_>,
        files: &Workspace,
        stage: Stage,
        remaining: usize,
        recovery: &mut recovery::Recovery,
    ) -> Step<'_> {
        let (access, tools) = run.toolset(self, files, stage, remaining);
        Step {
            agent: self,
            stage,
            remaining,
            access,
            system: self.prompt(run, &tools, stage, access) + &files.nested_context(),
            options: recovery.options(run.mode, stage, self.workers),
            tools,
        }
    }
}

impl Step<'_> {
    pub fn can_assign_changes(&self) -> bool {
        self.access != Access::Read && self.allows("subagent")
    }

    pub fn allows(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.name == name)
    }

    pub async fn infer(
        &self,
        run: &Run<'_>,
        history: &[Message],
        input: &mut overflow::TurnInput,
        reminder: Option<Message>,
    ) -> Result<Reply> {
        let events = swarm::InferenceEvents {
            board: run.board,
            agent: self.agent,
            prefill: run.prefill,
            suppress_text: self.stage.launching() || run.proposes_plan(self.agent),
        };
        if run.mode.is_swarm() && !run.lead() {
            run.board.pool.activity(run.who, None);
        }
        loop {
            let messages = input.messages(history);
            let mut view = match self.stage {
                Stage::SwarmReport => run.board.progress.lock().unwrap().report_input(messages),
                Stage::Report => run.progress.as_ref().and_then(|p| p.report_input(messages)),
                _ => None,
            };
            if !run.lead() && view.is_none() {
                view = evidence::worker_view(messages, &run.board.project_context);
            }
            // Lead reminders and final report instructions apply only to this
            // request. A reassigned worker has tools again.
            if let Some(hint) = &reminder {
                let messages = view.get_or_insert_with(|| {
                    let mut view = Vec::with_capacity(messages.len() + 1);
                    view.extend_from_slice(messages);
                    view
                });
                messages.push(hint.clone());
            }
            let result = sdk::infer(
                &*self.agent.model,
                &events,
                run.who,
                &self.system,
                view.as_deref().unwrap_or(messages),
                &self.tools,
                self.options,
            )
            .await;
            if let Err(e) = &result
                && input.retry_overflow(history, e, run.lead() && run.mode.is_persistent())
            {
                self.agent.observer.event(run.who, Event::Next(
                    "Context full. Retrying inference once with local excerpts. Full transcript retained."
                ));
                continue;
            }
            return result;
        }
    }
}
