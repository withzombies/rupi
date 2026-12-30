//! Keep policy in Rust. The model only needs its job and the tools available now.
use super::*;

impl Agent {
    pub(super) fn prompt(&self, run: &Run<'_>, tools: &[Tool]) -> String {
        let has = |name: &str| tools.iter().any(|tool| tool.name == name);
        let mut lines = vec![];
        if run.lead() {
            lines.push("You are rupi, a coding agent. Do the task. When asked to build or fix something, inspect relevant code, implement it, verify and report briefly.".to_owned());
        } else {
            lines.push(format!("You are {}, a rupi worker. Complete your assignment. Report changes, evidence and blockers to the lead.",run.who));
        }
        lines.push(format!("Workspace: {}", self.workspace.root().display()));
        if self.workspace.roots().len() > 1 {
            lines.push(format!(
                "Extra directories: {:?}",
                &self.workspace.roots()[1..]
            ));
        }
        if has("write") {
            lines.push("Use read, grep, find and ls to inspect. Use edit for focused changes and write for new files. Start as soon as you have enough context.".into());
        } else {
            lines.push("Read-only. Inspect with read, grep, find and ls.".into());
        }
        if has("bash") {
            lines.push("Run checks with bash (offline, temporary HOME).".into());
        }
        if run.lead() {
            lines.push(format!("Track complex work with update_plan. Delegate independent tasks with subagent (up to {} workers).",self.workers));
        }
        if has("ask_user") {
            lines.push("Use ask_user only for blocking decisions.".into());
        }
        if has("web_search") {
            lines.push("Use web_search for external sources.".into());
        }
        match run.mode {
            Mode::Plan => lines.push("Plan only. Return concrete steps.".into()),
            Mode::Goal if run.lead() => lines.push("Keep going until verified or blocked. Call finish_goal with evidence.".into()),
            Mode::Swarm if run.lead() => lines.push("Launch workers on separate files. Stay active. Coordinate via post, await reports with board, reuse idle names for follow-ups and verify integration.".into()),
            Mode::Swarm => lines.push("Use post to tell affected peers about interfaces, blockers and failed approaches early. Broadcast shared findings only. Check board for updates.".into()),
            _ => (),
        }
        if !run.roster.is_empty() {
            lines.push(format!("Team: lead, {}", run.roster.join(", ")));
        }
        if !self.instructions.is_empty() {
            lines.push(self.instructions.clone())
        }
        lines.join("\n")
    }
}
