//! A blocker can end one task while the rest of the project is actionable.
//! Search different parts of the original goal. Don't count planning, waiting
//! or the passage of time as new work that renews the search.
use super::*;

const DIRECTIONS: [(&str, &str); 3] = [
    (
        "Looking for a missing regression case",
        "Try a different component. Find a missing regression case for an observable failure or boundary condition.",
    ),
    (
        "Checking the next user-facing improvement",
        "Compare a real user workflow with the original goal. Look for a missing feature or usability improvement you can verify locally.",
    ),
    (
        "Checking for another reliability improvement",
        "Look for a reliability or performance gap on a different path, such as cleanup after failure, cancellation or repeated use.",
    ),
];

#[derive(Default)]
pub(super) struct Search {
    changes: usize,
    tried: usize,
    direction: usize,
}

impl Search {
    pub(super) fn reconsider(
        &mut self,
        run: &Run<'_>,
        step: &step::Step<'_>,
        recent: usize,
    ) -> Option<Finish> {
        if step.stage != Stage::Work || step.remaining <= 2 || run.board.has_queued_turn() {
            return None;
        }
        let changes = run.board.progress.lock().unwrap().changes;
        if self.changes != changes {
            self.changes = changes;
            self.tried = 0;
        }
        let todos = run.board.todos.lock().unwrap();
        // An empty project or missing input can block even the initial
        // inspection. Don't make a short, unstarted task cycle through ideas.
        if self.tried == DIRECTIONS.len() || (changes == 0 && todos.is_empty() && recent < 8) {
            return None;
        }
        let open = todos
            .iter()
            .filter(|t| t.status != Status::Completed)
            .take(6)
            .map(|t| t.step.chars().take(160).collect::<String>())
            .collect::<Vec<_>>();
        let (notice, suggestion) = DIRECTIONS[self.direction];
        self.direction = (self.direction + 1) % DIRECTIONS.len();
        self.tried += 1;

        let action = if step.access == Access::Read {
            "Stay read-only. Investigate a new question and report concrete evidence."
        } else {
            "For requested changes, implement and verify the smallest valuable improvement now. For review-only work or questions, report evidence without editing."
        };
        let team = if run.mode.is_swarm() {
            " Reuse idle workers for independent tasks within the same constraints."
        } else {
            ""
        };
        let research = if step.allows("web_search") && self.tried == DIRECTIONS.len() {
            " Use web_search on a relevant open question if useful, without private project data."
        } else {
            ""
        };
        Some(Finish::Continue {
            notice,
            prompt: format!(
                "[Persistent follow-up] Keep working within the user's scope and permissions. \
                 Open checklist items: {}. Complete any actionable ones. Keep blocked items open and look beyond them. \
                 {suggestion}{research} State the next task and why it helps. Track it with update_plan. \
                 {action}{team} Avoid repeating reviews or passing checks. If nothing useful remains, explain each blocker and the alternatives you tried.",
                json!(open)
            ),
        })
    }
}
