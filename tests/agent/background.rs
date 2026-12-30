use super::*;

struct BackgroundModel {
    jobs: tools::ShellJobs,
    root: std::path::PathBuf,
}
#[async_trait::async_trait]
impl Model for BackgroundModel {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let status = r.tools.iter().any(|t| t.name == "shell_status");
        if r.messages.len() == 1 {
            assert!(!status);
            let bash = r.tools.iter().find(|t| t.name == "bash").unwrap();
            assert_eq!(bash.schema["properties"]["background"]["type"], "boolean");
            return Ok(call(
                "bash",
                json!({"command":"printf ready; while [ ! -f release ]; do sleep 0.02; done; echo finished","background":true,"timeout":5}),
            ));
        }
        assert!(status);
        if matches!(r.messages.last(), Some(Message::Results(_))) {
            let messages = format!("{:?}", r.messages.last());
            assert!(messages.contains("Started background shell #1"));
            std::fs::write(self.root.join("release"), "")?;
            // Staged work should arrive before the next answer, with no
            // status calls needed from the model.
            tokio::time::timeout(std::time::Duration::from_secs(4), async {
                while self.jobs.running() > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await?;
            return Ok(say("working"));
        }
        let Message::User(notice) = r.messages.last().unwrap() else {
            panic!()
        };
        assert!(notice.contains("exit 0") && notice.ends_with("readyfinished\n"));
        Ok(say("verified"))
    }
}

#[tokio::test]
async fn background_completion_reaches_lead_without_polling_and_is_session_scoped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    let mut session = Session::default();
    let jobs = session.jobs.clone();
    a.model = Arc::new(BackgroundModel {
        root: dir.path().into(),
        jobs: jobs.clone(),
    });
    assert_eq!(
        a.run(&mut session, "run checks", Mode::Chat).await?,
        "verified"
    );
    assert_eq!(jobs.notifications().len(), 1);
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|m| matches!(m,Message::User(s) if s.starts_with("[Background Bash result")))
            .count(),
        1
    );
    assert!(Session::default().jobs.is_empty());
    Ok(())
}

/// A provider that reaches the first request, but never answers it.
struct Offline;
#[async_trait::async_trait]
impl Model for Offline {
    async fn complete(&self, request: Request<'_>) -> Result<Reply> {
        assert!(request.messages.iter().any(is_build_result));
        anyhow::bail!("provider unavailable")
    }
}
struct Answer;
#[async_trait::async_trait]
impl Model for Answer {
    async fn complete(&self, _: Request<'_>) -> Result<Reply> {
        Ok(say("done"))
    }
}
fn is_build_result(message: &Message) -> bool {
    matches!(message, Message::User(s) if s.starts_with("[Background Bash result") && s.contains("build-output"))
}

#[tokio::test]
async fn failed_inference_cannot_consume_a_background_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut agent = agent(&dir);
    let mut session = Session::default();
    session
        .jobs
        .start(agent.workspace.clone(), "printf build-output", 5)?;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while session.jobs.running() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert_eq!(session.jobs.notifications().len(), 1);
    agent.model = Arc::new(Offline);
    let error = agent
        .run(&mut session, "check build", Mode::Chat)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("provider unavailable"));
    assert!(session.messages.is_empty());
    agent.model = Arc::new(Answer);
    for prompt in ["retry", "later"] {
        agent.run(&mut session, prompt, Mode::Chat).await?;
        assert_eq!(
            session
                .messages
                .iter()
                .filter(|m| is_build_result(m))
                .count(),
            1
        );
        assert!(session.jobs.notifications().is_empty());
    }
    Ok(())
}
