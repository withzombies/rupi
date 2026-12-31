//! Check the lead's proposed status against observable work in this turn.
use super::*;

#[derive(Default)]
pub(super) struct Checks {
    failed: Mutex<HashSet<(String, String)>>,
    initial_failures: u64,
}

impl Checks {
    pub(super) fn new(jobs: &tools::ShellJobs) -> Self {
        Self {
            initial_failures: jobs.failure_count(),
            ..Self::default()
        }
    }

    pub(super) fn record(&self, who: &str, call: &Call, result: &ToolResult) {
        if call.name != "bash" || call.is_background_shell() || result.moved_to_background() {
            return;
        }
        let Some(command) = call.args["command"].as_str() else {
            return;
        };
        let mut failed = self.failed.lock().unwrap();
        if result.error {
            failed.insert((who.to_owned(), command.to_owned()));
        } else {
            failed.retain(|(owner, old)| owner != who || !call.covers_shell_check(old));
        }
    }
}

fn outstanding(board: &Board) -> Option<String> {
    if board.jobs.running() > 0 {
        return Some("A background shell is still running. Wait with shell_status".into());
    }
    if board.jobs.failure_count() > board.checks.initial_failures {
        return Some("A background shell failed during this goal".into());
    }
    if !board.checks.failed.lock().unwrap().is_empty() {
        return Some("A foreground shell check still needs verification. Use supersedes for a different equivalent check".into());
    }
    let todos = board.todos.lock().unwrap();
    todos
        .iter()
        .find(|t| t.status != Status::Completed)
        .map(|t| {
            format!(
                "Unfinished checklist item: {}",
                context::excerpt(&t.step, 320)
            )
        })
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
        matches!(status, "complete" | "blocked")
            && !summary.trim().is_empty()
            && !evidence.trim().is_empty(),
        "expected complete or blocked, summary and evidence"
    );
    if status == "complete"
        && let Some(reason) = outstanding(board)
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
    let completion = if status == "blocked" {
        Completion::Blocked
    } else {
        Completion::Complete
    };
    Ok(persistent::Finish::Stop(
        completion,
        format!("{status}: {summary}\n{evidence}"),
    ))
}
