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
    pub(super) fn reconsider(&mut self, run: &Run<'_>, step: &step::Step<'_>) -> Option<Finish> {
        if step.stage != Stage::Work || step.remaining <= 2 || run.board.has_queued_turn() {
            return None;
        }
        let (changes, found_context) = {
            let progress = run.board.progress.lock().unwrap();
            (progress.changes, progress.found_context)
        };
        if self.changes != changes {
            self.changes = changes;
            self.tried = 0;
        }
        let todos = run.board.todos.lock().unwrap();
        // An empty project or missing input can block even the initial
        // inspection. Don't make a short, unstarted task cycle through ideas.
        if self.tried == DIRECTIONS.len() || (changes == 0 && todos.is_empty() && !found_context) {
            return None;
        }
        let open = open_items(&todos);
        let (notice, suggestion) = DIRECTIONS[self.direction];
        self.direction = (self.direction + 1) % DIRECTIONS.len();
        self.tried += 1;

        let action = if step.access == Access::Read {
            "Stay read-only. Investigate a new question and report concrete evidence."
        } else if run.mode.is_swarm() {
            "For requested changes, start with an unresolved finding from existing reports if available. \
             Give one owner the whole task in named files. For example, reproduce the gap, add the missing regression to the project, \
             implement a fix if confirmed, run the test and report the result. Skip another review round. \
             For review-only work or questions, report evidence without editing."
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
                 Open checklist items: {open}. Complete any actionable ones. Keep blocked items open and look beyond them. \
                 {suggestion}{research} {SHOW_TASK} \
                 {action}{team} Avoid repeating reviews or passing checks. If nothing useful remains, explain each blocker and the alternatives you tried."
            ),
        })
    }
}
