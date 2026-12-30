//! The tools advertised to the model also gate dispatch of its reply.
//! A later permission change is checked separately before any side effect.
use super::*;

impl Run<'_> {
    pub(super) fn toolset(
        &self,
        agent: &Agent,
        workspace: &Workspace,
        stage: Stage,
        remaining: usize,
    ) -> (Access, Vec<Tool>) {
        let access = if self.mode == Mode::Plan {
            Access::Read
        } else {
            agent.current_access()
        };
        if stage.report() {
            return (access, vec![]);
        }
        let delegate = |slots| self.delegation_tool(stage.minimum_tasks(agent.workers), slots);
        if stage == Stage::Assign {
            return (access, vec![delegate(agent.workers)]);
        }
        let mut tools = self.available_tools(agent, access, workspace);
        match stage {
            Stage::Inspect => tools.retain(|tool| {
                matches!(
                    tool.name.as_str(),
                    "ls" | "read" | "grep" | "find" | "git_status" | "git_diff"
                )
            }),
            Stage::FinishGoal => tools.retain(|tool| tool.name == "finish_goal"),
            Stage::Integrate => {
                tools.retain(|tool| !matches!(tool.name.as_str(), "board" | "post"))
            }
            Stage::Work if self.lead() && remaining > 1 => {
                let available = self.board.pool.available(agent.workers);
                if available > 0 {
                    tools.push(delegate(available));
                }
            }
            _ => (),
        }
        (access, tools)
    }

    fn delegation_tool(&self, min: usize, max: usize) -> Tool {
        let string = json!({"type":"string"});
        let task = json!({
            "type":"object","properties":{"name":string,"task":string},
            "required":["name","task"]
        });
        let description = if self.mode == Mode::Swarm {
            "Start named workers in the background. Returns immediately. Reuse an idle name for follow-up work with its context. Reports arrive on the board."
        } else {
            "Start independent background workers and return immediately. Give each a distinct name and files. Workers share your permissions and report directly to you as they finish."
        };
        Tool::new(
            "subagent",
            description,
            json!({"tasks":{"type":"array","minItems":min,"maxItems":max,"items":task}}),
            &["tasks"],
        )
    }

    fn available_tools(&self, agent: &Agent, access: Access, workspace: &Workspace) -> Vec<Tool> {
        let mut ts = tools::definitions_for(access != Access::Read, workspace.bash_limits());
        if self.board.jobs.logging() {
            ts.push(Tool::new("shell_log","Read 8 KiB from a retained command log. Use query for literal search, offset for a zero-based byte position. Omit id to list logs.",json!({"id":{"type":"string"},"query":{"type":"string"},"offset":{"type":"integer","minimum":0}}),&[]));
        }
        if workspace.git_root() {
            ts.push(Tool::new(
                "git_status",
                "Local changes. INDEX means staged and WT means working tree. Excludes submodules.",
                json!({}),
                &[],
            ));
            ts.push(Tool::new(
                "git_diff",
                "Inspect local tracked changes. Set staged=true for the index against HEAD.",
                json!({"staged":{"type":"boolean"}}),
                &[],
            ));
        }
        if access == Access::Write {
            ts.retain(|t| t.name != "bash");
        }
        let string = json!({"type":"string"});
        if self.lead() {
            if let Some(bash) = ts.iter_mut().find(|t| t.name == "bash") {
                bash.schema["properties"]["background"] = json!({"type":"boolean","description":"Return a job ID immediately and notify the lead when done. Do not use a trailing &."});
            }
            if !self.board.jobs.is_empty() {
                ts.push(Tool::new("shell_status","List background jobs or inspect one by ID, including recent output. Optionally wait up to 120 seconds for that job.",
                    json!({"id":string,"wait":{"type":"integer","minimum":0,"maximum":120}}),&[]));
            }
            if self.mode != Mode::Swarm && self.board.pool.pending() {
                ts.push(Tool::new(
                    "wait_for_workers",
                    "Yield until any worker finishes or new input arrives. Reports arrive automatically before your next step.",
                    json!({}), &[],
                ));
            }
            ts.push(Tool::new(
                "update_plan","Track multi-step work. Send the full ordered list with at most one step in progress.",
                json!({"plan":{"type":"array","items":{
                    "type":"object","properties":{"step":string,"status":{"type":"string","enum":["pending","in_progress","completed"]}},
                    "required":["step","status"]
                }}}),&["plan"]
            ));
            if self.mode == Mode::Goal {
                ts.push(Tool::new(
                    "finish_goal",
                    "Call alone when verified or blocked. Give a summary and concrete evidence or blocker.",
                    json!({
                        "status":{"type":"string","enum":["complete","blocked"]},
                        "summary":string,"evidence":string
                    }),
                    &["status","summary","evidence"],
                ));
            }
        }
        if self.mode == Mode::Swarm {
            ts.push(Tool::new(
                "post",
                "Send a finding, its impact and the next step to an affected worker or lead. Omit to only for team-wide updates.",
                json!({"to":string,"message":string}),
                &["message"],
            ));
            ts.push(Tool::new(
                "board",
                if self.lead() {
                    "Read worker activity and new posts. Use wait=120 to yield until the next update (up to 120 seconds)."
                } else {
                    "Read new posts, recent direct messages and team activity. Optionally wait up to 30 seconds for a dependency."
                },
                json!({"wait":{"type":"integer","minimum":0}}),
                &[],
            ));
        }
        if agent.observer.can_ask() {
            ts.push(Tool::new(
                    "ask_user",
                    "Ask the user when a decision is needed. Optionally suggest a few answers.",
                    json!({"question":{"type":"string"},"options":{"type":"array","items":{"type":"string"}}}),
                    &["question"]
                ));
        }
        if agent.search.is_some() {
            ts.push(Tool::new(
                    "web_search",
                    "Search the public web. Keep private data out of queries. Cite relevant URLs. Limit 1–10.",
                    json!({"query":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":10}}),
                    &["query"],
                ));
        }
        ts
    }
}
