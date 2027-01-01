//! Check the lead's proposed status against observable work in this turn.
use super::*;

#[derive(Default)]
pub(super) struct Checks {
    actions: Mutex<Actions>,
    initial_failures: u64,
}

#[derive(Default)]
struct Actions {
    attempted: bool,
    observed: bool,
    failed: HashSet<(String, String)>,
}

impl Checks {
    pub(super) fn new(jobs: &tools::ShellJobs) -> Self {
        Self {
            initial_failures: jobs.failure_count(),
            ..Self::default()
        }
    }

    pub(super) fn record(
        &self,
        who: &str,
        call: &Call,
        result: &ToolResult,
        jobs: &tools::ShellJobs,
    ) {
        // Count actual results across the team. Plans, delegation and reports
        // alone say nothing about the state of the project.
        let check = prompt::inspection(call)
            || matches!(call.name.as_str(), "references" | "web_page" | "shell_log");
        if !check && !matches!(call.name.as_str(), "write" | "edit") {
            return;
        }
        let mut actions = self.actions.lock().unwrap();
        actions.attempted = true;
        actions.observed |= (check && !result.error) || result.changed_file();
        // Running or failed background checks independently prevent completion.
        if call.name != "bash" || call.is_background_shell() || result.moved_to_background() {
            return;
        }
        let Some(command) = call.args["command"].as_str() else {
            return;
        };
        if result.error {
            actions.failed.insert((who.to_owned(), command.to_owned()));
        } else {
            jobs.resolve_failures(call);
            actions
                .failed
                .retain(|(owner, old)| owner != who || !call.covers_shell_check(old));
        }
    }
}

fn outstanding(board: &Board, status: &str) -> Option<String> {
    if board.jobs.running() > 0 {
        return Some("A background shell is still running. Wait with shell_status".into());
    }
    if let Some(command) = board.jobs.unresolved_since(board.checks.initial_failures) {
        return Some(format!(
            "A background shell failed during this goal: {}\nRerun it after fixing the cause, or pass its exact text as supersedes in an equivalent foreground check",
            context::excerpt(&command, 320)
        ));
    }
    if let Some(todo) = board
        .todos
        .lock()
        .unwrap()
        .iter()
        .find(|t| t.status != Status::Completed)
    {
        return Some(format!(
            "Unfinished checklist item: {}",
            context::excerpt(&todo.step, 320)
        ));
    }
    let actions = board.checks.actions.lock().unwrap();
    if !actions.failed.is_empty() {
        return Some("A foreground shell check still needs verification. Use supersedes for a different equivalent check".into());
    }
    if status == "answered" {
        return actions.attempted.then(|| "Use answered only for questions solved from the conversation alone. Verify the work and cite the result with complete".into());
    }
    (!actions.observed).then(|| "No successful check or file change was observed this turn. Do the requested work and verify it, or check that it is already done. For a question requiring only the conversation, use answered".into())
}

pub(super) fn finish(
    a: &Value,
    n: usize,
    board: &Board,
    remaining: usize,
) -> Result<persistent::Finish> {
    ensure!(n == 1, "finish_goal must be called alone");
    let status = field(a, "status")?;
    let summary = field(a, "summary")?;
    let evidence = field(a, "evidence")?;
    ensure!(
        matches!(status, "complete" | "answered" | "blocked")
            && !summary.trim().is_empty()
            && !evidence.trim().is_empty(),
        "expected complete, answered or blocked, summary and evidence"
    );
    if status != "blocked"
        && let Some(reason) = outstanding(board, status)
    {
        if remaining <= 1 {
            return Ok(persistent::Finish::Stop(
                Completion::Blocked,
                format!("Blocked at the step limit. {reason}\nReported evidence: {evidence}"),
            ));
        }
        return Ok(persistent::Finish::Continue {
            notice: "Checking unfinished goal steps",
            prompt: format!(
                "{reason}. Review outstanding results. Verify safely and update the checklist. Do not retry commands with side effects just to clear an error. If a required check cannot run, use finish_goal with status blocked and explain why."
            ),
        });
    }
    let (completion, label) = match status {
        "blocked" => (Completion::Blocked, "blocked"),
        "answered" => (Completion::Complete, "Answered from the conversation"),
        _ => (Completion::Complete, "complete"),
    };
    Ok(persistent::Finish::Stop(
        completion,
        format!("{label}: {summary}\n{evidence}"),
    ))
}
