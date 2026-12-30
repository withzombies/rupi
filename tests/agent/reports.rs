use super::*;

struct IncompleteWorker;
#[async_trait::async_trait]
impl Model for IncompleteWorker {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let step = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if r.agent == "lead" {
            if step == 0 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"implement"}]}),
                ));
            }
            if format!("{:?}", r.messages).contains("FAILED:") {
                return Ok(say("I can check the partial work"));
            }
            return Ok(call("board", json!({"wait":2})));
        }
        Ok(match step {
            0 => call("write", json!({"path":"$TMPDIR/scratch","content":"local"})),
            1 => call("write", json!({"path":"backend.cpp","content":"partial"})),
            2 => call(
                "edit",
                json!({"path":"backend.cpp","oldText":"partial","newText":"finished"}),
            ),
            3 => call("bash", json!({"command":"test -s backend.cpp"})),
            _ => {
                assert!(r.tools.is_empty());
                // Some local models still emit a tool call on the report-only step.
                call("write", json!({"path":"should-not-run","content":"late"}))
            }
        })
    }
}
#[tokio::test]
async fn partial_work_reaches_the_lead_even_if_the_worker_ignores_the_report_step() {
    for mode in [Mode::Swarm, Mode::Chat] {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(&dir);
        a.model = Arc::new(IncompleteWorker);
        a.workers = 1;
        a.max_steps = 5;
        a.access = Access::All;
        let mut s = Session::default();
        a.run(&mut s, "work", mode).await.unwrap();
        let report = if mode == Mode::Swarm {
            assert_eq!(s.posts.len(), 2);
            assert!(s.posts[0].message.contains("backend.cpp"));
            s.posts[1].message.clone()
        } else {
            let Message::Results(results) = &s.messages[2] else {
                panic!()
            };
            results[0].content.clone()
        };
        assert!(report.contains("FAILED:"), "{report}");
        assert_eq!(report.matches("backend.cpp").count(), 2, "{report}");
        assert!(
            report.contains("succeeded") && report.contains("test -s"),
            "{report}"
        );
        assert!(!report.contains("scratch") && !report.contains("should-not-run"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("backend.cpp")).unwrap(),
            "finished"
        );
        assert!(!dir.path().join("should-not-run").exists());
    }
}

struct WorkerBudget;
#[async_trait::async_trait]
impl Model for WorkerBudget {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        if r.agent == "lead" {
            return Ok(if r.messages.len() == 1 {
                call(
                    "subagent",
                    json!({"tasks":[{"name":"slow","task":"probe"}]}),
                )
            } else if format!("{:?}", r.messages).contains("checks pending") {
                say("received partial report")
            } else {
                call("board", json!({"wait":5}))
            });
        }
        let steps = r
            .messages
            .iter()
            .filter(|m| matches!(m, Message::Assistant(_)))
            .count();
        if steps < 3 {
            return Ok(call("ls", json!({})));
        }
        assert!(r.tools.is_empty(), "save the final step for reporting");
        assert!(r.system.contains("last step"));
        Ok(say("checks pending"))
    }
}
#[tokio::test]
async fn a_worker_can_report_partial_progress_before_its_step_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = agent(&dir);
    a.model = Arc::new(WorkerBudget);
    a.workers = 1;
    a.max_steps = 4;
    let answer = a
        .run(&mut Session::default(), "probe", Mode::Swarm)
        .await
        .unwrap();
    assert_eq!(answer, "received partial report");
}

#[tokio::test]
async fn final_writer_report_keeps_calls_and_checks_but_excerpts_long_reads() -> Result<()> {
    struct Writer;
    #[async_trait::async_trait]
    impl Model for Writer {
        async fn complete(&self, r: Request<'_>) -> Result<Reply> {
            if r.agent == "lead" {
                return Ok(if r.messages.len() == 1 {
                    call(
                        "subagent",
                        json!({"tasks":[{"name":"writer","task":"write numbers"}]}),
                    )
                } else {
                    assert!(format!("{:?}", r.messages).contains("report with evidence"));
                    say("done")
                });
            }
            let body = format!("first line\n{}\nlast line", "零壹".repeat(7900));
            match r.messages.len() {
                1 => {
                    let mut write = call("write", json!({"path":"numbers","content":body}));
                    write.reasoning = "private".repeat(12000);
                    return Ok(write);
                }
                3 => return Ok(call("read", json!({"path":"numbers"}))),
                5 => {
                    let Message::Results(results) = &r.messages[4] else {
                        panic!()
                    };
                    assert_eq!(results[0].content, body);
                    assert!(
                        matches!(&r.messages[1], Message::Assistant(reply) if !reply.reasoning.is_empty())
                    );
                    return Ok(call(
                        "bash",
                        json!({"command":"test -s numbers && echo checked-123"}),
                    ));
                }
                _ => (),
            }
            assert!(r.tools.is_empty());
            let Message::Assistant(write) = &r.messages[1] else {
                panic!()
            };
            assert_eq!(write.calls[0].args["content"], body);
            assert!(write.reasoning.is_empty());
            let Message::Results(read) = &r.messages[4] else {
                panic!()
            };
            let preview: Value = serde_json::from_str(&read[0].content)?;
            assert_eq!(preview["result_bytes"], body.len());
            assert!(
                preview["report_preview_start"]
                    .as_str()
                    .unwrap()
                    .starts_with("first line")
            );
            assert!(
                preview["report_preview_end"]
                    .as_str()
                    .unwrap()
                    .ends_with("last line")
            );
            assert!(
                matches!(&r.messages[6],Message::Results(results) if results[0].content.contains("checked-123"))
            );
            Ok(say("report with evidence"))
        }
    }
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = Arc::new(Writer);
    a.access = Access::All;
    a.max_steps = 4;
    a.run(&mut Session::default(), "try it", Mode::Chat).await?;
    assert_eq!(
        std::fs::read_to_string(d.path().join("numbers"))?,
        format!("first line\n{}\nlast line", "零壹".repeat(7900))
    );
    Ok(())
}
