use anyhow::Result;
use rupi::*;
use serde_json::{Value, json};
use std::sync::Arc;

fn batch_reports(messages: &[Message]) -> String {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::Results(v) if v[0].name == "subagent" => Some(v[0].content.as_str()),
            Message::User(text) => text.strip_prefix("[Worker reports]"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep deterministic request/response tests next to their assertions. Tests
/// that need to suspend or coordinate providers implement Model directly.
fn respond(f: impl Fn(Request<'_>) -> Result<Reply> + Send + Sync + 'static) -> Arc<dyn Model> {
    struct Responder<F>(F);
    #[async_trait::async_trait]
    impl<F> Model for Responder<F>
    where
        F: Fn(Request<'_>) -> Result<Reply> + Send + Sync,
    {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            (self.0)(request)
        }
    }
    Arc::new(Responder(f))
}

struct Fake(tokio::sync::Barrier);
fn calls<const N: usize>(tools: [(&str, Value); N]) -> Reply {
    Reply {
        calls: tools
            .into_iter()
            .enumerate()
            .map(|(i, (name, args))| Call {
                id: if i == 0 {
                    "id".into()
                } else {
                    format!("id-{i}")
                },
                name: name.into(),
                args,
            })
            .collect(),
        ..Default::default()
    }
}
fn call(name: &str, args: Value) -> Reply {
    calls([(name, args)])
}
fn say(text: &str) -> Reply {
    Reply {
        text: text.into(),
        ..Default::default()
    }
}
#[async_trait::async_trait]
impl Model for Fake {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let Message::User(first) = &r.messages[0] else {
            panic!()
        };
        let first = first.lines().next().unwrap();
        if first == "plan" || r.system.contains("Plan only") {
            assert!(!r.system.contains("implement requested changes"));
            assert!(!r.system.contains("write a working first part"));
            assert!(r.system.contains("Plan only"));
        }
        let result = match r
            .messages
            .iter()
            .rev()
            .find(|m| matches!(m, Message::Results(_)))
            .unwrap_or(&r.messages[0])
        {
            Message::Results(v) => Some(&v[0]),
            _ => None,
        };
        if first == "goal" {
            assert!(r.tools.iter().any(|t| t.name == "finish_goal"));
            return Ok(if r.messages.len() == 1 {
                say("almost")
            } else {
                call(
                    "finish_goal",
                    json!({"status":"answered","summary":"done","evidence":"verified"}),
                )
            });
        }
        if r.agent == "lead" && first == "do it" && result.is_some() {
            let posts = r
                .messages
                .iter()
                .filter_map(|m| {
                    if let Message::User(s) = m {
                        Some(s.as_str())
                    } else {
                        None
                    }
                })
                .collect::<String>();
            return Ok(say(&posts));
        }
        if r.agent == "lead" {
            if result.is_some() {
                return Ok(say(&batch_reports(r.messages)));
            }
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"a","task":"alpha"},{"name":"b","task":"beta"}]}),
            ));
        }
        if r.messages.len() == 1 {
            self.0.wait().await;
            if first == "alpha" && r.tools.iter().any(|t| t.name == "post") {
                return Ok(call("post", json!({"message":"hello","to":"b"})));
            }
            if first == "beta" && r.tools.iter().any(|t| t.name == "board") {
                return Ok(call("board", json!({"wait":2})));
            }
        }
        if let Some(result) = result {
            if result.name == "write" {
                return Ok(say(if result.error { "denied" } else { "written" }));
            }
            if result.name == "board" {
                assert!(result.content.contains("hello"))
            }
        }
        Ok(call("write", json!({"path":r.agent,"content":first})))
    }
}
fn agent(d: &tempfile::TempDir) -> Agent {
    Agent::new(
        Arc::new(Fake(tokio::sync::Barrier::new(2))),
        tools::Workspace::new(d.path()).unwrap(),
    )
}

mod approvals;
mod background;
mod concurrency;
mod continuation;
mod coordination;
mod delegation;
mod focus;
mod interaction;
mod launch;
mod modes;
mod ownership;
mod persistent;
mod planning;
mod prefix;
mod reliability;
mod reports;
mod reviewed;
mod worker_context;
mod worker_recovery;
mod workflow;
mod workspace;
