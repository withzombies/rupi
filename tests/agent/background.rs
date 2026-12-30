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
