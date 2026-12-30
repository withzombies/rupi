//! One stage for the request, its prompt, the tool filter and recovery.
//! The final step has a different contract for each mode.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Inspect,
    Assign,
    /// Reconsider assignments between rounds of a persistent swarm.
    Regroup,
    Work,
    Integrate,
    Report,
    SwarmReport,
    FinishGoal,
}

impl Stage {
    pub async fn opening(agent: &Agent, run: &Run<'_>, history: &mut Vec<Message>) -> Result<Self> {
        if !run.mode.is_swarm() || !run.lead() {
            return Ok(Self::Work);
        }
        if agent.step_limit(run) >= 3 {
            let ws = agent.workspace.clone();
            let names = tokio::task::spawn_blocking(move || ws.overview())
                .await?
                .unwrap_or_default();
            if !names.is_empty() {
                // Keep repository-derived data out of the system prompt.
                history.push(Message::User(format!(
                    "[Workspace file names, for reference] {}",
                    json!(names)
                )));
                return Ok(Self::Inspect);
            }
        }
        Ok(Self::Assign)
    }

    pub fn launching(self) -> bool {
        matches!(self, Self::Inspect | Self::Assign)
    }

    pub fn minimum_tasks(self, limit: usize) -> usize {
        if self == Self::Assign {
            limit.min(2)
        } else {
            1
        }
    }

    pub fn integrating(self) -> bool {
        matches!(self, Self::Integrate | Self::SwarmReport)
    }

    pub fn report(self) -> bool {
        matches!(self, Self::Report | Self::SwarmReport)
    }

    pub fn with_budget(self, run: &Run<'_>, remaining: usize, limit: usize) -> Result<Self> {
        // A failed inspection can spend the last optional step. Delegation
        // must still leave at least one step for collecting reports.
        if self.launching() {
            ensure!(
                remaining >= 2,
                "Too few steps left to launch workers and collect reports. Increase --max-steps."
            );
            return Ok(if remaining == 2 { Self::Assign } else { self });
        }
        if remaining == 1 {
            return Ok(match run.mode {
                _ if !run.lead() => Self::Report,
                Mode::Plan | Mode::Persistent | Mode::Reviewed => Self::Report,
                Mode::Swarm | Mode::PersistentSwarm => Self::SwarmReport,
                Mode::Goal => Self::FinishGoal,
                Mode::Chat => Self::Work,
            });
        }
        if run.mode.is_swarm() && run.lead() && remaining <= (limit / 8).clamp(1, 6) {
            return Ok(Self::Integrate);
        }
        Ok(Self::Work)
    }
}
