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
            assert!(
                status,
                "the first background job must not change the tool prefix"
            );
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

#[tokio::test]
async fn retained_shell_results_support_exact_reads_and_reject_invalid_arguments() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::All;
    let mut session = Session::default();
    session.jobs.retain_logs(true);
    a.model = respond(|r| {
        assert!(r.tools.iter().any(|t| t.name == "shell_log"));
        let Some(Message::Results(results)) = r.messages.last() else {
            return Ok(calls([
                ("bash", json!({"command":"printf abcdef"})),
                ("bash", json!({"command":"printf logtext; exit 3"})),
            ]));
        };
        if results[0].name == "bash" {
            assert!(results[0].content.contains("[shell_log #1]\nabcdef"));
            assert!(results[1].error && results[1].content.contains("shell_log #2"));
            return Ok(calls([
                ("shell_log", json!({})),
                ("shell_log", json!({"id":"#1","offset":3})),
                ("shell_log", json!({"id":"#2","query":"text"})),
                ("shell_log", json!({"id":"#1","offset":-1})),
                ("shell_log", json!({"id":"#1","query":10})),
                ("shell_log", json!({"id":42})),
            ]));
        }
        assert!(results[0].content.contains("#1 #2"));
        assert!(results[1].content.ends_with("\ndef"));
        assert!(results[2].content.ends_with("\nlogtext"));
        for (r, key) in results[3..].iter().zip(["offset", "query", "id"]) {
            assert!(r.error && r.content.contains(key), "{key} got {r:?}");
        }
        Ok(say("logs checked"))
    });
    assert_eq!(
        a.run(&mut session, "run and verify", Mode::Chat).await?,
        "logs checked"
    );
    Ok(())
}

#[tokio::test]
async fn agent_can_list_inspect_and_await_a_job_without_repeating_its_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let mut session = Session::default();
    let release = dir.path().join("done");
    session.jobs.start(
        a.workspace.clone(),
        "while [ ! -e done ]; do sleep 0.01; done; printf complete",
        5,
    )?;
    a.model = respond(move |r| {
        let Some(Message::Results(results)) = r.messages.last() else {
            assert_eq!(r.messages.len(), 1, "a delivered result was sent twice");
            return Ok(calls([
                ("shell_status", json!({})),
                ("shell_status", json!({"id":"#1"})),
                ("shell_status", json!({"id":"#1","wait":"120"})),
                ("shell_status", json!({"id":1})),
            ]));
        };
        if results.len() > 1 {
            assert!(results[0].content.contains("#1") && results[0].content.contains("running"));
            assert!(results[1].content.contains("running"));
            assert!(results[2].error && results[2].content.contains("wait"));
            assert!(results[3].error && results[3].content.contains("id"));
            std::fs::write(&release, "")?;
            return Ok(call("shell_status", json!({"id":"#1","wait":4})));
        }
        assert!(
            results[0].content.ends_with("exit 0\ncomplete"),
            "{results:?}"
        );
        Ok(say("done"))
    });
    assert_eq!(a.run(&mut session, "check jobs", Mode::Chat).await?, "done");
    assert_eq!(session.jobs.notifications().len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_approved_background_command_keeps_the_timer_the_user_saw() -> Result<()> {
    struct ChangeFutureDefault(tools::Workspace);
    #[async_trait::async_trait]
    impl Observer for ChangeFutureDefault {
        async fn approve_preview(&self, _: &str, _: &Call, preview: &tools::Preview) -> bool {
            assert!(matches!(preview, tools::Preview::Shell { timeout: 0, .. }));
            self.0.set_bash_timeout(Some(45)).unwrap();
            true
        }
    }
    let dir = tempfile::tempdir()?;
    let mut agent = agent(&dir);
    agent.access = Access::Ask;
    agent.observer = Arc::new(ChangeFutureDefault(agent.workspace.clone()));
    agent.model = respond(|r| {
        if r.messages.len() == 1 {
            Ok(call(
                "bash",
                json!({"command":"sleep 30", "background":true}),
            ))
        } else {
            Ok(say("running"))
        }
    });
    let mut session = Session::default();
    agent
        .run(&mut session, "run a long check", Mode::Chat)
        .await?;
    assert_eq!(agent.workspace.bash_limits(), (45, 45));
    let control = session.jobs.control("#1")?;
    assert_eq!(control.time_left(), None);
    session.jobs.stop("#1")?;
    tokio::time::timeout(std::time::Duration::from_secs(5), control.finished()).await?;
    Ok(())
}

/// The clock is paused, so only the timers under test decide when an agent
/// gets its turn back. The command itself never exits.
const SERVER_WAIT: &str = "echo serving; sleep 300 & wait";

fn last_results<'a>(r: &'a Request<'_>) -> Option<&'a [ToolResult]> {
    r.messages.iter().rev().find_map(|m| match m {
        Message::Results(results) => Some(results.as_slice()),
        _ => None,
    })
}
fn stop() -> Reply {
    call("shell_status", json!({"id":"#1","stop":true}))
}

#[tokio::test(start_paused = true)]
async fn a_stuck_command_returns_to_any_agent_after_a_minute() -> Result<()> {
    for (mode, worker) in [
        (Mode::Persistent, false),
        (Mode::Chat, false),
        (Mode::Chat, true),
        (Mode::Swarm, true),
    ] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        a.access = Access::All;
        a.max_steps = 6;
        a.model = respond(move |r| {
            if worker && r.agent == "lead" {
                if r.messages.len() == 1 {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[{"name":"bench","task":"benchmark"}]}),
                    ));
                }
                return Ok(say("done"));
            }
            if r.tools.is_empty() {
                return Ok(say("recovered"));
            }
            assert!(r.tools.iter().any(|t| t.name == "sleep"));
            let Some(results) = last_results(&r) else {
                return Ok(call("bash", json!({"command":SERVER_WAIT})));
            };
            if results[0].name == "bash" {
                assert!(results[0].moved_to_background(), "{results:?}");
                assert!(results[0].content.contains("1 minute"), "{results:?}");
                return Ok(stop());
            }
            assert!(!results[0].error, "{results:?}");
            Ok(say("recovered"))
        });
        let mut session = Session::default();
        let start = tokio::time::Instant::now();
        a.run(&mut session, "benchmark the server", mode).await?;
        assert!(start.elapsed().as_secs() >= 60, "{mode:?}");
        assert!(session.jobs.control("#1").is_err(), "the job was stopped");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn user_input_reaches_the_lead_while_its_command_keeps_running() -> Result<()> {
    #[derive(Default)]
    struct Impatient(std::sync::Mutex<Option<LeadInput>>);
    impl Observer for Impatient {
        fn lead_input(&self, input: LeadInput) {
            *self.0.lock().unwrap() = Some(input);
        }
        fn event(&self, _: &str, event: Event<'_>) {
            if matches!(event, Event::Shell(_)) {
                let input = self.0.lock().unwrap();
                input.as_ref().unwrap().send("i think its stuck").unwrap();
            }
        }
    }
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.observer = Arc::new(Impatient::default());
    a.model = respond(|r| {
        let Some(results) = last_results(&r) else {
            return Ok(call("bash", json!({"command":SERVER_WAIT})));
        };
        if results[0].name == "bash" {
            assert!(results[0].moved_to_background());
            assert!(
                matches!(r.messages.last(), Some(Message::User(s)) if s == "i think its stuck")
            );
            return Ok(stop());
        }
        Ok(say("stopped it"))
    });
    let mut session = Session::default();
    assert_eq!(
        a.run(&mut session, "run it", Mode::Chat).await?,
        "stopped it"
    );
    Ok(())
}

/// A one-shot run exits after the answer, which would kill a slow build.
#[tokio::test(start_paused = true)]
async fn an_early_answer_waits_for_the_slow_command_and_checks_in() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.model = respond(|r| {
        let Some(results) = last_results(&r) else {
            return Ok(call("bash", json!({"command":SERVER_WAIT})));
        };
        if results[0].name != "bash" {
            return Ok(say("finished"));
        }
        if matches!(r.messages.last(), Some(Message::User(s)) if s.contains("still running after 11 minutes"))
        {
            return Ok(stop());
        }
        Ok(say("The build is running"))
    });
    let mut session = Session::default();
    assert_eq!(a.run(&mut session, "build", Mode::Chat).await?, "finished");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stopping_the_turn_stops_its_slow_command() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.model = respond(|r| {
        Ok(if last_results(&r).is_none() {
            call("bash", json!({"command":SERVER_WAIT}))
        } else {
            call("sleep", json!({"duration_ms":3_600_000}))
        })
    });
    let mut session = Session::default();
    let jobs = session.jobs.clone();
    let turn = a.run(&mut session, "build", Mode::Chat);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(90), turn)
            .await
            .is_err()
    );
    assert_eq!(jobs.snapshots().len(), 1);
    assert!(jobs.control("#1").is_err());
    Ok(())
}

#[tokio::test]
async fn a_worker_sleeps_until_its_own_result_arrives_and_leaves_nothing_running() -> Result<()> {
    for mode in [Mode::Chat, Mode::Swarm] {
        let dir = tempfile::tempdir()?;
        let release = dir.path().join("release");
        let mut a = agent(&dir);
        a.access = Access::All;
        a.model = respond(move |r| {
            let all = format!("{:?}", r.messages);
            if r.agent == "lead" {
                assert!(!all.contains("[Background Bash result"), "{all}");
                if r.messages.len() == 1 {
                    return Ok(call(
                        "subagent",
                        json!({"tasks":[{"name":"tests","task":"run the tests"}]}),
                    ));
                }
                if all.contains("suite passed") {
                    assert!(all.contains("Stopped with the assignment: background shell #2"));
                }
                return Ok(say("done"));
            }
            let Some(results) = last_results(&r) else {
                return Ok(calls([
                    (
                        "bash",
                        json!({"command":"while [ ! -f release ]; do sleep 0.02; done; echo all-green","background":true}),
                    ),
                    ("bash", json!({"command":"sleep 30","background":true})),
                ]));
            };
            if results[0].name == "bash" {
                std::fs::write(&release, "")?;
                return Ok(call("sleep", json!({"duration_ms":20_000})));
            }
            assert!(
                results[0].content.contains("background job completed"),
                "{results:?}"
            );
            assert!(all.contains("[Background Bash result") && all.contains("all-green"));
            Ok(say("suite passed"))
        });
        let mut session = Session::default();
        let run = a.run(&mut session, "check", mode);
        tokio::time::timeout(std::time::Duration::from_secs(10), run).await??;
        assert!(session.jobs.control("#2").is_err());
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_cannot_stop_a_job_the_user_started() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    let mut session = Session::default();
    session.jobs.start(a.workspace.clone(), "sleep 20", 25)?;
    a.model = respond(|r| {
        let Some(Message::Results(results)) = r.messages.last() else {
            return Ok(calls([
                ("shell_status", json!({"id":"#1","stop":true})),
                ("shell_status", json!({"stop":true})),
            ]));
        };
        assert!(results[0].error && results[0].content.contains("user started"));
        assert!(results[1].error && results[1].content.contains("needs the id"));
        Ok(say("left alone"))
    });
    a.run(&mut session, "check", Mode::Chat).await?;
    assert!(session.jobs.control("#1")?.active());
    session.jobs.stop("#1")?;
    Ok(())
}
