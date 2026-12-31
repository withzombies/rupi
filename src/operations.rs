//! One turn-local source of identity for the terminal, print mode and SQLite.
//! Provider call IDs can repeat between requests and between agents.
use rupi::Event;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Started,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Unknown,
    FileChanged,
    Unchanged,
    Backgrounded,
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub turn_id: String,
    pub assignment_id: Option<String>,
    pub operation_id: String,
    pub agent: String,
    pub status: Status,
    pub effect: Effect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<rupi::FinishDecision>,
    /// Absent on an assignment. Never store arguments or output in metadata.
    pub tool: Option<String>,
    pub call_id: Option<String>,
}

impl Operation {
    fn interrupted(mut self) -> Self {
        self.status = Status::Interrupted;
        self.effect = Effect::Unknown;
        self
    }
}

struct PendingCall {
    operation: Operation,
    background: bool,
}

#[derive(Default)]
pub struct Tracker {
    pub turn_id: String,
    assignments: BTreeMap<String, Operation>,
    calls: BTreeMap<(String, String), PendingCall>,
    next_assignment: u64,
    next_call: u64,
    closed: bool,
}

impl Tracker {
    pub fn new(turn_id: String) -> Self {
        Self {
            turn_id,
            ..Self::default()
        }
    }

    pub fn event(&mut self, who: &str, event: &Event<'_>) -> Vec<Operation> {
        if self.closed {
            return vec![];
        }
        match event {
            Event::Start(_) => {
                self.next_assignment += 1;
                let id = format!("assignment-{}", self.next_assignment);
                let op = Operation {
                    turn_id: self.turn_id.clone(),
                    assignment_id: Some(id.clone()),
                    operation_id: id,
                    agent: who.into(),
                    status: Status::Started,
                    effect: Effect::Unknown,
                    decision: None,
                    tool: None,
                    call_id: None,
                };
                self.assignments.insert(who.into(), op.clone());
                vec![op]
            }
            Event::Tool(call) => {
                self.next_call += 1;
                let op = Operation {
                    turn_id: self.turn_id.clone(),
                    assignment_id: self.assignments.get(who).map(|a| a.operation_id.clone()),
                    operation_id: format!("operation-{}", self.next_call),
                    agent: who.into(),
                    status: Status::Started,
                    effect: Effect::Unknown,
                    decision: None,
                    tool: Some(call.name.clone()),
                    call_id: Some(call.id.clone()),
                };
                self.calls.insert(
                    (who.into(), call.id.clone()),
                    PendingCall {
                        operation: op.clone(),
                        background: call.is_background_shell(),
                    },
                );
                vec![op]
            }
            Event::FinishDecision { call_id, decision } => {
                if let Some(call) = self.calls.get_mut(&(who.into(), (*call_id).into())) {
                    call.operation.decision = Some(*decision);
                }
                vec![]
            }
            Event::Result(result) => {
                let Some(PendingCall {
                    operation: mut op,
                    background,
                }) = self.calls.remove(&(who.into(), result.id.clone()))
                else {
                    return vec![];
                };
                op.status = if result.error {
                    Status::Failed
                } else {
                    Status::Completed
                };
                op.effect = if result.error {
                    Effect::Unknown
                } else if result.changed_file() {
                    Effect::FileChanged
                } else if matches!(result.name.as_str(), "edit" | "write") {
                    Effect::Unchanged
                } else if background || result.moved_to_background() {
                    Effect::Backgrounded
                } else if result.name == "bash" {
                    Effect::Unknown
                } else {
                    Effect::None
                };
                vec![op]
            }
            Event::Done | Event::WorkerFailed(_) | Event::WorkerCancelled(_) => {
                let Some(mut assignment) = self.assignments.remove(who) else {
                    return vec![];
                };
                // A worker can be cancelled during a tool. Settle those calls
                // before this name becomes available for another assignment.
                let mut events = vec![];
                self.calls.retain(|(name, _), op| {
                    if name == who {
                        events.push(op.operation.clone().interrupted());
                    }
                    name != who
                });
                assignment.status = match event {
                    Event::WorkerFailed(_) => Status::Failed,
                    Event::WorkerCancelled(_) => Status::Interrupted,
                    _ => Status::Completed,
                };
                events.push(assignment);
                events
            }
            _ => vec![],
        }
    }

    pub fn close(&mut self) -> Vec<Operation> {
        self.closed = true;
        std::mem::take(&mut self.calls)
            .into_values()
            .map(|call| call.operation)
            .chain(std::mem::take(&mut self.assignments).into_values())
            .map(Operation::interrupted)
            .collect()
    }
}
