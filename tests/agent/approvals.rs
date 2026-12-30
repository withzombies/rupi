use super::*;

struct Waiting(tokio::sync::Barrier);
#[async_trait::async_trait]
impl Observer for Waiting {
    async fn approve(&self, _: &str, _: &Call) -> bool {
        self.0.wait().await;
        std::future::pending().await
    }
}
#[async_trait::async_trait]
impl Model for Waiting {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "lead" {
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"writer","task":"write it"},{"name":"builder","task":"run the check"}]}),
                ));
            }
            if format!("{:?}", r.messages).matches("Report:").count() == 2 {
                return Ok(say("finished"));
            }
            return Ok(call("board", json!({"wait":10})));
        }
        let Some(result) = r.messages.iter().find_map(|m| match m {
            Message::Results(results) => Some(&results[0]),
            _ => None,
        }) else {
            return Ok(if r.agent == "writer" {
                call("write", json!({"path":"live","content":"new"}))
            } else {
                call("bash", json!({"command":"mkdir shell-ran"}))
            });
        };
        // The next request must advertise the same permissions that decided
        // this pending approval.
        assert_eq!(r.tools.iter().any(|t| t.name == result.name), !result.error);
        if result.error {
            assert!(result.content.contains("permission denied"));
        }
        Ok(say("updated"))
    }
}
#[tokio::test]
async fn changing_access_resolves_concurrent_file_and_shell_approvals_individually() {
    for next in [Access::Write, Access::Read, Access::All] {
        let d = tempfile::tempdir().unwrap();
        let mut a = agent(&d);
        let observer = Arc::new(Waiting(tokio::sync::Barrier::new(3)));
        a.model = observer.clone();
        a.observer = observer.clone();
        a.access = Access::Ask;
        let control = a.access_channel();
        let mut session = Session::default();
        let work = a.run(&mut session, "work", Mode::Swarm);
        let switch = async {
            observer.0.wait().await;
            control.send_replace(next);
        };
        let (answer, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(work, switch)
        })
        .await
        .unwrap();
        assert_eq!(answer.unwrap(), "finished");
        assert_eq!(d.path().join("shell-ran").is_dir(), next == Access::All);
        let file = d.path().join("live");
        if next == Access::Read {
            assert!(!file.exists());
        } else {
            assert_eq!(std::fs::read_to_string(file).unwrap(), "new");
        }
    }
}

struct Stale(std::path::PathBuf);
#[async_trait::async_trait]
impl Observer for Stale {
    async fn approve(&self, _: &str, _: &Call) -> bool {
        std::fs::write(&self.0, "newer edit").unwrap();
        true
    }
}
#[async_trait::async_trait]
impl Model for Stale {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        Ok(if let Some(Message::Results(v)) = r.messages.last() {
            say(&v[0].content)
        } else {
            call("write", json!({"path":"note","content":"approved"}))
        })
    }
}
#[tokio::test]
async fn approval_cannot_overwrite_an_intervening_edit() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("note");
    std::fs::write(&path, "before").unwrap();
    let mut a = agent(&d);
    a.access = Access::Ask;
    let model = Arc::new(Stale(path.clone()));
    a.observer = model.clone();
    a.model = model;
    let out = a
        .run(&mut Session::default(), "update", Mode::Chat)
        .await
        .unwrap();
    assert!(out.contains("changed"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "newer edit");
}

struct InvalidBatch;
#[async_trait::async_trait]
impl Model for InvalidBatch {
    async fn complete(&self, _: Request<'_>) -> Result<Reply> {
        let mut r = call("write", json!({"path":"must-not-exist","content":"first"}));
        r.calls.push(Call {
            id: "id".into(),
            name: "write".into(),
            args: json!({"path":"also-missing","content":"second"}),
        });
        Ok(r)
    }
}
#[tokio::test]
async fn malformed_batch_is_rejected_before_any_tool_runs() {
    let d = tempfile::tempdir().unwrap();
    let mut a = agent(&d);
    a.model = Arc::new(InvalidBatch);
    a.access = Access::All;
    a.max_steps = 1;
    let mut s = Session::default();
    let err = a.run(&mut s, "test", Mode::Chat).await.unwrap_err();
    assert!(err.to_string().contains("duplicate"), "{err}");
    assert!(s.messages.is_empty());
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn pending_shell_observation_cannot_outlive_authorization() -> Result<()> {
    struct Revoke(tokio::sync::watch::Sender<Access>);
    #[async_trait::async_trait]
    impl Observer for Revoke {
        async fn approve(&self, _: &str, _: &Call) -> bool {
            true
        }
        async fn shell_boundary(&self, _: &str, _: &Call, phase: ShellPhase) {
            if phase == ShellPhase::Before {
                self.0.send_replace(Access::Read);
            }
        }
    }
    for initial in [Access::Ask, Access::All] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.access = initial;
        a.observer = Arc::new(Revoke(a.access_channel()));
        a.model = respond(|r| {
            if let Some(Message::Results(v)) = r.messages.last() {
                return Ok(say(&v[0].content));
            }
            Ok(call(
                "bash",
                json!({"command":"touch forbidden && echo ran"}),
            ))
        });
        let out = a.run(&mut Session::default(), "run", Mode::Chat).await?;
        assert!(!d.path().join("forbidden").exists(), "{initial:?}: {out}");
        assert!(out.contains("permission denied"), "{out}");
    }
    Ok(())
}
