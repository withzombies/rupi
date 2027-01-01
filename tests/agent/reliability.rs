use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

#[tokio::test]
async fn correction_during_assignment_precedes_delegation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.workers = 1;
    a.max_steps = 4;
    a.access = Access::Write;
    let inbox = LeadInbox::default();
    let input = inbox.sender();
    a.model = respond(move |r| {
        if r.agent == "lead" {
            if r.tools.len() == 1 && r.tools[0].name == "subagent" {
                input.send("Hold off on this change. Review only.")?;
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"write marker"}]}),
                ));
            }
            return Ok(say("holding off"));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "write",
                json!({"path":"marker","content":"old assignment"}),
            ));
        }
        Ok(say("worker finished"))
    });
    let mut s = Session::default();
    let result = a
        .run_with_inbox(
            &mut s,
            "create marker",
            vec![],
            Mode::Swarm,
            std::future::ready(vec![]),
            inbox,
        )
        .await;
    assert_eq!(result?, "holding off");
    assert!(
        !temp.path().join("marker").exists(),
        "obsolete assignment wrote the marker"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn identical_writes_do_not_renew_search() -> Result<()> {
    verify_unchanged_files(1, 20).await
}

#[tokio::test(start_paused = true)]
async fn rotating_unchanged_files_does_not_renew_search() -> Result<()> {
    verify_unchanged_files(17, 48).await
}

async fn verify_unchanged_files(files: usize, steps: usize) -> Result<()> {
    let temp = tempfile::tempdir()?;
    for i in 0..files {
        std::fs::write(temp.path().join(format!("already-{i}")), "same")?;
    }
    let mut a = agent(&temp);
    a.access = Access::Write;
    a.max_steps = steps;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    a.model = respond(move |r| {
        let n = count.fetch_add(1, SeqCst);
        if r.tools.is_empty() {
            return Ok(say("forced report"));
        }
        if n.is_multiple_of(2) {
            return Ok(call(
                "write",
                json!({"path":format!("already-{}",(n/2)%files),"content":"same"}),
            ));
        }
        Ok(call(
            "finish_persistent",
            json!({"status":"blocked","summary":"blocked","evidence":"missing input","alternatives":"no alternate data"}),
        ))
    });
    let mut s = Session::default();
    let answer = a.run(&mut s, "try alternatives", Mode::Persistent).await?;
    assert!(answer.starts_with("blocked"), "{answer}");
    let n=s.messages.iter().filter(|m| {
        matches!(m,Message::Results(rs) if rs[0].content.contains("[Persistent follow-up]"))
    }).count();
    assert!(n <= 3, "{n} followups with zero changes");
    Ok(())
}

#[tokio::test]
async fn step_limit_survives_worker_reuse() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.max_steps = 6;
    a.workers = 1;
    let count = Arc::new(AtomicUsize::new(0));
    let n = count.clone();
    a.model = respond(move |r| {
        if r.agent != "lead" {
            n.fetch_add(1, SeqCst);
            return Ok(if r.tools.is_empty() {
                say("finished assignment")
            } else {
                call("ls", json!({}))
            });
        }
        if r.tools.is_empty() {
            return Ok(say("final"));
        }
        if !r.tools.iter().any(|t| t.name == "subagent") {
            return Ok(call("board", json!({"wait":5})));
        }
        Ok(call(
            "subagent",
            json!({"tasks":[{"name":"dev","task":"inspect again"}]}),
        ))
    });
    let mut s = Session::default();
    a.run(&mut s, "inspect", Mode::Swarm).await?;
    let n = count.load(SeqCst);
    assert!(n <= a.max_steps, "{n} requests by dev for max_steps=6");
    Ok(())
}

#[tokio::test]
async fn interrupted_after_successful_write_keeps_context() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.access = Access::Write;
    a.model = respond(|r| {
        if r.messages.len() == 1 {
            Ok(call("write", json!({"path":"marker","content":"created"})))
        } else {
            anyhow::bail!("provider offline")
        }
    });
    let mut s = Session::default();
    let err = a
        .run(&mut s, "create marker", Mode::Chat)
        .await
        .unwrap_err();
    assert!(temp.path().join("marker").exists());
    assert!(
        !s.messages.is_empty(),
        "disk changed, transcript empty after {err}"
    );
    Ok(())
}

#[tokio::test]
async fn reusing_an_old_read_cannot_silently_replace_a_newer_version() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("config");
    std::fs::write(&path, "old")?;
    let mut a = agent(&temp);
    a.access = Access::Write;
    let other = path.clone();
    a.model = respond(move |r| {
        Ok(match r.messages.len() {
            1 => call("read", json!({"path":"config"})),
            3 => {
                std::fs::write(&other, "external change")?;
                call("write", json!({"path":"config","content":"based on old"}))
            }
            _ => say("done"),
        })
    });
    let _ = a
        .run(&mut Session::default(), "edit config", Mode::Chat)
        .await?;
    assert_eq!(std::fs::read_to_string(path)?, "external change");
    Ok(())
}

#[tokio::test]
async fn byte_limited_read_keeps_a_continuation_offset() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = rupi::tools::Workspace::new(temp.path())?;
    let line = "x".repeat(999) + "\n";
    std::fs::write(temp.path().join("long"), line.repeat(65))?;
    let out = workspace.execute("read", &json!({"path":"long"})).await?;
    assert!(out.len() > 100);
    assert!(
        out.contains("continue with offset="),
        "end of first page {:?}",
        &out[out.len() - 80..]
    );
    Ok(())
}

#[tokio::test]
async fn a_partial_read_does_not_authorize_a_full_overwrite() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("config");
    std::fs::write(&path, "alpha\nbeta")?;
    let mut a = agent(&temp);
    a.access = Access::Write;
    a.model = respond(|r| {
        Ok(match r.messages.len() {
            1 => call("read", json!({"path":"config","limit":1})),
            3 => call("write", json!({"path":"config","content":"alpha"})),
            _ => say("done"),
        })
    });
    let mut s = Session::default();
    a.run(&mut s, "update", Mode::Chat).await?;
    assert!(matches!(&s.messages[4],Message::Results(rs) if rs[0].error));
    assert_eq!(std::fs::read_to_string(path)?, "alpha\nbeta");
    Ok(())
}

#[tokio::test]
async fn a_long_unicode_line_is_recoverable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let w = rupi::tools::Workspace::new(temp.path())?;
    let original = "✨".repeat(40000) + "\nlast\n";
    std::fs::write(temp.path().join("large"), &original)?;
    let mut result = String::new();
    for _ in 0..4 {
        let page = w
            .execute("read", &json!({"path":"large","byte_offset":result.len()}))
            .await?;
        assert!(page.len() <= 50 * 1024);
        if let Some((text, rest)) = page.rsplit_once("\n[continue with byte_offset=") {
            result.push_str(text);
            assert_eq!(rest, format!("{}]", result.len()));
        } else {
            result.push_str(&page);
            break;
        }
    }
    assert_eq!(result.len(), original.len());
    assert_eq!(result, original);
    Ok(())
}
#[tokio::test]
async fn accepted_stop_is_distinct_from_an_intermediate_tool_result() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.model = respond(|_| {
        Ok(call(
            "finish_goal",
            json!({"status":"blocked","summary":"cannot build","evidence":"missing compiler"}),
        ))
    });
    let mut s = Session::default();
    a.run(&mut s, "build", Mode::Goal).await?;
    assert_eq!(s.completion, Some(Completion::Blocked));
    a.model = respond(|_| Ok(say("ok")));
    a.run(&mut s, "thanks", Mode::Chat).await?;
    assert_eq!(s.completion, None);
    Ok(())
}
#[tokio::test]
async fn instructions_follow_a_read_into_a_subtree() -> Result<()> {
    let temp = tempfile::tempdir()?;
    std::fs::create_dir(temp.path().join("app"))?;
    std::fs::write(temp.path().join("app/AGENTS.md"), "use test-app")?;
    std::fs::write(temp.path().join("app/foo"), "code")?;
    let mut a = agent(&temp);
    a.model = respond(|r| {
        Ok(if r.messages.len() == 1 {
            call("read", json!({"path":"app/foo"}))
        } else {
            assert!(r.system.contains("use test-app"), "{}", r.system);
            say("done")
        })
    });
    a.run(&mut Session::default(), "read foo", Mode::Chat)
        .await?;
    Ok(())
}
#[tokio::test(start_paused = true)]
async fn persistent_default_renews_the_worker_allowance_between_assignments() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.workers = 1;
    let worker_steps = Arc::new(AtomicUsize::new(0));
    let seen = worker_steps.clone();
    a.model = respond(move |r| {
        if r.agent != "lead" {
            let index = seen.fetch_add(1, SeqCst);
            return Ok(if index < 47 {
                call("ls", json!({}))
            } else {
                say("round done")
            });
        }
        let started = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(rs) if rs[0].name == "subagent" => {
                    assert!(!rs[0].error, "{:?}", rs[0]);
                    Some(())
                }
                _ => None,
            })
            .count();
        let completed = format!("{:?}", r.messages)
            .matches("Report: round done")
            .count();
        if completed < started {
            return Ok(call("board", json!({"wait":30})));
        }
        if completed == 2 {
            return Ok(call(
                "finish_persistent",
                json!({"status":"user_limit","summary":"done","evidence":"two rounds","limit":"two rounds"}),
            ));
        }
        assert!(r.tools.iter().any(|t| t.name == "subagent"));
        Ok(call(
            "subagent",
            json!({"tasks":[{"name":"dev","task":"review"}]}),
        ))
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        a.run(&mut Session::default(), "two rounds", Mode::PersistentSwarm),
    )
    .await??;
    assert_eq!(worker_steps.load(SeqCst), 49);
    Ok(())
}
#[tokio::test]
async fn restore_only_reverts_our_selected_change() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.access = Access::Write;
    let path = temp.path().join("a");
    std::fs::write(&path, "initial")?;
    a.model = respond(|r| {
        Ok(if r.messages.len() == 1 {
            calls([
                (
                    "edit",
                    json!({"path":"a","oldText":"initial","newText":"changed"}),
                ),
                ("write", json!({"path":"b","content":"new file"})),
            ])
        } else {
            say("done")
        })
    });
    let mut s = Session::default();
    a.run(&mut s, "change", Mode::Chat).await?;
    let preview = s.files.preview(&a.workspace, "a")?;
    assert!(preview.contains("initial") && preview.contains("changed"));
    assert_eq!(std::fs::read_to_string(&path)?, "changed");
    s.files.restore(&a.workspace, "a")?;
    assert_eq!(std::fs::read_to_string(&path)?, "initial");
    let b = temp.path().join("b");
    std::fs::write(&b, "newer")?;
    assert!(s.files.restore(&a.workspace, "b").is_err());
    assert_eq!(std::fs::read_to_string(b)?, "newer");
    Ok(())
}

fn page_id(result: &ToolResult) -> &str {
    result
        .content
        .split_once("result_page id=")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap()
}

#[tokio::test]
async fn batch_evidence_is_bounded_retrievable_and_cannot_authorize_an_overwrite() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for i in 0..5 {
        std::fs::write(
            temp.path().join(format!("doc{i}")),
            format!(
                "header{i} {}hidden{i} {}tail{i}",
                "λ".repeat(10000),
                "z".repeat(20000)
            ),
        )?;
    }
    let mut a = agent(&temp);
    a.access = Access::Write;
    let pass = AtomicUsize::new(0);
    let initial = std::sync::OnceLock::new();
    a.model = respond(move |r| {
        let prefix = prefix::prefix(&r);
        assert_eq!(
            initial.get_or_init(|| prefix.clone()),
            &prefix,
            "paging changed tool definitions"
        );
        let last = || {
            r.messages
                .iter()
                .rev()
                .find_map(|m| {
                    if let Message::Results(v) = m {
                        Some(v)
                    } else {
                        None
                    }
                })
                .unwrap()
        };
        Ok(match pass.fetch_add(1, SeqCst) {
            0 => calls::<5>(std::array::from_fn(|i| {
                ("read", json!({"path":format!("doc{i}")}))
            })),
            1 => {
                let results = last();
                assert!(results.iter().map(|r| r.content.len()).sum::<usize>() <= 96 * 1024);
                for (i, result) in results.iter().enumerate() {
                    assert!(
                        result.content.contains(&format!("header{i}"))
                            && result.content.contains(&format!("tail{i}"))
                    );
                }
                let id = page_id(&results[4]);
                assert!(r.tools.iter().any(|t| t.name == "result_page"));
                calls([
                    ("result_page", json!({"id":id,"query":"hidden4"})),
                    ("result_page", json!({"id":id,"offset":20008})),
                    ("write", json!({"path":"doc4","content":"oops"})),
                ])
            }
            _ => {
                let v = last();
                assert!(v[0].content.contains("hidden4") && v[1].content.contains("hidden4"));
                assert!(v[2].error);
                say("done")
            }
        })
    });
    a.run(&mut Session::default(), "read", Mode::Chat).await?;
    Ok(())
}

#[tokio::test]
async fn batch_inspections_keep_order_across_writes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    a.access = Access::Write;
    std::fs::write(temp.path().join("a"), "before")?;
    a.model = respond(move |r| {
        if let Some(Message::Results(v)) = r.messages.last() {
            assert_eq!(v[0].content, "before");
            assert!(v[1].error);
            assert!(!v[2].error);
            assert_eq!(v[3].content, "after");
            assert_eq!(v[4].content, "a");
            return Ok(say("done"));
        }
        Ok(calls([
            ("read", json!({"path":"a"})),
            ("read", json!({"path":"missing"})),
            ("write", json!({"path":"a","content":"after"})),
            ("read", json!({"path":"a"})),
            ("ls", json!({})),
        ]))
    });
    a.run(&mut Session::default(), "update", Mode::Chat).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "timing experiment with four independent local reads"]
async fn profile_batch_reads() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for i in 0..4 {
        std::fs::write(
            temp.path().join(format!("f{i}")),
            "abcdefghij\n".repeat(100000),
        )?;
    }
    let mut a = agent(&temp);
    a.model = respond(move |r| {
        if let Some(Message::Results(v)) = r.messages.last() {
            assert_eq!(v.len(), 4);
            assert!(v.iter().all(|result| !result.error));
            return Ok(say("done"));
        }
        Ok(calls::<4>(std::array::from_fn(|i| {
            ("read", json!({"path":format!("f{i}")}))
        })))
    });
    let mut times = vec![];
    for _ in 0..41 {
        let start = std::time::Instant::now();
        a.run(&mut Session::default(), "inspect", Mode::Chat)
            .await?;
        times.push(start.elapsed());
    }
    let cold = times.remove(0);
    times.sort();
    eprintln!(
        "first {cold:?}, warm median {:?}, p95 {:?}",
        times[20], times[37]
    );
    Ok(())
}

#[tokio::test]
async fn opt_in_worker_worktree_keeps_changes_out_of_the_lead_checkout() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let repo = git2::Repository::init(temp.path())?;
    let sig = git2::Signature::now("tester", "test@example.org")?;
    let tree = repo.find_tree(repo.index()?.write_tree()?)?;
    repo.commit(Some("HEAD"), &sig, &sig, "base", &tree, &[])?;
    std::fs::write(temp.path().join("marker"), "uncommitted")?;
    let mut a = agent(&temp);
    a.worker_worktrees = true;
    a.workers = 1;
    a.access = Access::Write;
    let sent = AtomicUsize::new(0);
    a.model = respond(move |r| {
        if r.agent == "lead" {
            if sent.fetch_add(1, SeqCst) == 0 {
                assert!(r.system.contains("separate worktrees"));
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"dev","task":"write marker"}]}),
                ));
            }
            return Ok(say(&batch_reports(r.messages)));
        }
        if r.messages.len() == 1 {
            assert!(matches!(&r.messages[0],Message::User(s) if s.contains("HEAD only")));
            return Ok(call("write", json!({"path":"marker","content":"worker"})));
        }
        Ok(say("worker done"))
    });
    let result = a
        .run(&mut Session::default(), "write marker", Mode::Chat)
        .await?;
    assert_eq!(
        std::fs::read_to_string(temp.path().join("marker"))?,
        "uncommitted"
    );
    let pool = temp.path().join(".agents/worktrees");
    let child = std::fs::read_dir(pool)?
        .filter_map(|p| p.ok())
        .find(|p| p.path().is_dir())
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(child.path().join("marker"))?,
        "worker"
    );
    assert!(
        result.contains(child.file_name().to_str().unwrap()),
        "{result}"
    );
    Ok(())
}

#[tokio::test]
async fn opt_in_references_limit_results_to_workspace_and_decline_server_edits() -> Result<()> {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };
    let temp = tempfile::tempdir()?;
    std::fs::write(temp.path().join("code.rs"), "fn sample() {}")?;
    let mut a = agent(&temp);
    let socket = temp.path().join("lang");
    let server = UnixListener::bind(&socket)?;
    a.lsp_socket = Some(socket);
    let mock = tokio::spawn(async move {
        let (conn, _) = server.accept().await?;
        let mut io = BufReader::new(conn);
        let mut uri = Value::Null;
        let mut declined = false;
        loop {
            let mut header = String::new();
            io.read_line(&mut header).await?;
            let n: usize = header
                .strip_prefix("Content-Length: ")
                .unwrap()
                .trim()
                .parse()?;
            header.clear();
            io.read_line(&mut header).await?;
            let mut bytes = vec![0; n];
            io.read_exact(&mut bytes).await?;
            let request: Value = serde_json::from_slice(&bytes)?;
            let response = match request["method"].as_str() {
                Some("initialize") => {
                    json!({"id":1,"result":{"capabilities":{"referencesProvider":true}}})
                }
                Some("initialized") => continue,
                Some("textDocument/didOpen") => {
                    uri = request["params"]["textDocument"]["uri"].clone();
                    json!({"id":25,"method":"workspace/applyEdit","params":{}})
                }
                None => {
                    assert_eq!(request["id"], 25);
                    assert!(request["error"].is_object());
                    declined = true;
                    continue;
                }
                Some("textDocument/references") => {
                    assert_eq!(
                        request["params"]["position"],
                        json!({"line":0,"character":3})
                    );
                    let range =
                        json!({"start":{"line":0,"character":3},"end":{"line":0,"character":9}});
                    json!({"id":2,"result":[{"uri":uri,"range":range},{"uri":"file:///other","range":range}]})
                }
                Some("shutdown") => json!({"id":3,"result":null}),
                Some("exit") => break,
                _ => panic!(),
            };
            let text = response.to_string();
            io.write_all(format!("Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes())
                .await?;
        }
        assert!(declined);
        Ok::<_, anyhow::Error>(())
    });
    a.model = respond(move |r| {
        if let Some(Message::Results(v)) = r.messages.last() {
            assert_eq!(v[0].content, "code.rs:1:4");
            return Ok(say("done"));
        }
        assert!(r.tools.iter().any(|t| t.name == "references"));
        Ok(call(
            "references",
            json!({"path":"code.rs","line":1,"column":4}),
        ))
    });
    a.run(&mut Session::default(), "find", Mode::Chat).await?;
    mock.await??;
    Ok(())
}

#[tokio::test]
async fn newly_discovered_instructions_cover_every_change_in_the_same_batch() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::create_dir(root.path().join("nested"))?;
    std::fs::write(
        root.path().join("nested/AGENTS.md"),
        "Inspect child before writing",
    )?;
    std::fs::write(root.path().join("nested/input"), "source")?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.model = respond(move |r| {
        if let Some(Message::Results(v)) = r.messages.last() {
            assert!(v[1].error);
            return Ok(say("review"));
        }
        Ok(calls([
            ("read", json!({"path":"nested/input"})),
            (
                "write",
                json!({"path":"nested/output","content":"too early"}),
            ),
        ]))
    });
    a.run(&mut Session::default(), "inspect", Mode::Chat)
        .await?;
    assert!(!root.path().join("nested/output").exists());
    Ok(())
}

#[tokio::test]
async fn targeted_edit_does_not_implicitly_read_the_whole_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(root.path().join("data"), "change me\nkeep me")?;
    let mut a = agent(&root);
    a.access = Access::Write;
    a.model = respond(move |r| {
        if let Some(Message::Results(v)) = r.messages.last() {
            assert!(!v[0].error && v[1].error);
            return Ok(say("done"));
        }
        Ok(calls([
            (
                "edit",
                json!({"path":"data","oldText":"change me","newText":"changed"}),
            ),
            ("write", json!({"path":"data","content":"truncated"})),
        ]))
    });
    a.run(&mut Session::default(), "edit", Mode::Chat).await?;
    assert_eq!(
        std::fs::read_to_string(root.path().join("data"))?,
        "changed\nkeep me"
    );
    Ok(())
}

#[tokio::test]
async fn an_unsupported_goal_completion_returns_to_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::Write;
    a.max_steps = 4;
    let steps = AtomicUsize::new(0);
    a.model = respond(move |r| {
        Ok(match steps.fetch_add(1, SeqCst) {
            0 => call(
                "finish_goal",
                json!({"status":"complete","summary":"Created the file","evidence":"Verified it"}),
            ),
            1 => {
                let Some(Message::Results(results)) = r.messages.last() else {
                    panic!("expected a chance to verify the claim");
                };
                assert!(!results[0].error);
                call("write", json!({"path":"result","content":"ready"}))
            }
            2 => call("read", json!({"path":"result"})),
            _ => call(
                "finish_goal",
                json!({"status":"complete","summary":"Created and checked","evidence":"Read ready from result"}),
            ),
        })
    });
    let mut session = Session::default();
    let answer = a
        .run(
            &mut session,
            "Create result and verify its contents",
            Mode::Goal,
        )
        .await?;
    assert!(answer.contains("Created and checked"), "{answer}");
    assert_eq!(std::fs::read_to_string(dir.path().join("result"))?, "ready");
    assert_eq!(session.completion, Some(Completion::Complete));
    Ok(())
}

#[tokio::test]
async fn goals_accept_a_direct_answer_without_claiming_project_verification() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::Read;
    a.max_steps = 1;
    a.model = respond(|r| {
        let finish = r
            .tools
            .iter()
            .find(|tool| tool.name == "finish_goal")
            .unwrap();
        assert!(
            finish.schema["properties"]["status"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("answered"))
        );
        Ok(call(
            "finish_goal",
            json!({
                "status":"answered","summary":"Four","evidence":"Two plus two equals four."
            }),
        ))
    });
    let mut s = Session::default();
    let answer = a.run(&mut s, "What is two plus two?", Mode::Goal).await?;
    assert!(
        answer.contains("Four") && answer.contains("conversation"),
        "{answer}"
    );
    assert_eq!(s.completion, Some(Completion::Complete));
    Ok(())
}

#[tokio::test]
async fn goal_evidence_requires_a_successful_observation_in_the_current_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("existing"), "ready")?;
    for (first, status, expected) in [
        (
            call("read", json!({"path":"existing"})),
            "complete",
            Completion::Complete,
        ),
        (
            call("read", json!({"path":"missing"})),
            "complete",
            Completion::Blocked,
        ),
        (
            call("read", json!({"path":"missing"})),
            "answered",
            Completion::Blocked,
        ),
        (
            call(
                "update_plan",
                json!({"plan":[{"step":"verify","status":"completed"}]}),
            ),
            "complete",
            Completion::Blocked,
        ),
        (
            call("write", json!({"path":"existing","content":"ready"})),
            "complete",
            Completion::Blocked,
        ),
        (
            call(
                "finish_goal",
                json!({"status":"complete","summary":"done","evidence":"verified"}),
            ),
            "complete",
            Completion::Blocked,
        ),
    ] {
        let mut a = agent(&dir);
        a.access = Access::Write;
        a.max_steps = 2;
        let step = AtomicUsize::new(0);
        let label = format!("{:?} -> {status}", first.calls);
        a.model = respond(move |_| {
            if step.fetch_add(1, SeqCst) == 0 {
                return Ok(first.clone());
            }
            Ok(call(
                "finish_goal",
                json!({"status":status,"summary":"done","evidence":"verified"}),
            ))
        });
        let mut s = Session::default();
        let answer = a.run(&mut s, "Verify the file", Mode::Goal).await?;
        assert_eq!(s.completion, Some(expected), "{label}: {answer}");
        if expected == Completion::Complete {
            a.max_steps = 1;
            let retry = a.run(&mut s, "Verify a different file", Mode::Goal).await?;
            assert_eq!(s.completion, Some(Completion::Blocked), "{retry}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_goal_accepts_a_workers_check_but_not_just_its_claim() -> Result<()> {
    for verify in [true, false] {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("existing"), "ready")?;
        let mut a = agent(&dir);
        a.workers = 1;
        a.max_steps = 4;
        a.access = Access::Read;
        a.model = respond(move |r| {
            if r.agent != "lead" {
                if verify && r.messages.len() == 1 {
                    return Ok(call("read", json!({"path":"existing"})));
                }
                return Ok(say("Verified ready"));
            }
            if r.messages.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"helper","task":"Check existing"}]}),
                ));
            }
            Ok(call(
                "finish_goal",
                json!({"status":"complete","summary":"done","evidence":"helper verified ready"}),
            ))
        });
        let mut s = Session::default();
        let answer = a.run(&mut s, "Check existing", Mode::Goal).await?;
        let expected = if verify {
            Completion::Complete
        } else {
            Completion::Blocked
        };
        assert_eq!(s.completion, Some(expected), "{verify}: {answer}");
    }
    Ok(())
}

#[tokio::test]
async fn unfinished_goal_requires_verification_or_an_explicit_blocker() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    let calls = AtomicUsize::new(0);
    a.model = respond(move |r| {
        Ok(match calls.fetch_add(1, SeqCst) {
            0 => call(
                "update_plan",
                json!({"plan":[{"step":"exercise HTTP","status":"in_progress"}]}),
            ),
            1 => call(
                "finish_goal",
                json!({"status":"complete","summary":"done","evidence":"HTTP failed to bind"}),
            ),
            _ => {
                let Some(Message::Results(results)) = r.messages.last() else {
                    panic!("expected correction")
                };
                assert!(results[0].content.contains("exercise HTTP"));
                call(
                    "finish_goal",
                    json!({"status":"blocked","summary":"HTTP still unchecked","evidence":"failed to bind"}),
                )
            }
        })
    });
    let mut s = Session::default();
    a.run(&mut s, "exercise the server", Mode::Goal).await?;
    assert_eq!(s.completion, Some(Completion::Blocked));
    assert_eq!(s.todos[0].status, Status::InProgress);
    Ok(())
}

#[tokio::test]
async fn a_new_objective_does_not_inherit_an_unrelated_plan() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut a = agent(&temp);
    let count = AtomicUsize::new(0);
    a.model = respond(move |_| {
        Ok(match count.fetch_add(1, SeqCst) {
            0 => call(
                "update_plan",
                json!({"plan":[{"step":"OLD_TASK","status":"pending"}]}),
            ),
            1 | 3 => call(
                "finish_goal",
                json!({"status":"blocked","summary":"not ready","evidence":"unavailable"}),
            ),
            2 => say("unrelated answer"),
            4 => say("progress"),
            _ => say("report"),
        })
    });
    let mut s = Session::default();
    a.run(&mut s, "first task", Mode::Goal).await?;
    a.run(&mut s, "general question", Mode::Chat).await?;
    a.run(&mut s, "continue", Mode::Goal).await?;
    assert_eq!(s.todos[0].step, "OLD_TASK");
    assert_eq!(s.objective, Some((Mode::Goal, "first task".into())));
    a.max_steps = 2;
    a.run(&mut s, "new review", Mode::Persistent).await?;
    assert!(s.todos.is_empty());
    assert_eq!(s.objective, Some((Mode::Persistent, "new review".into())));
    Ok(())
}

#[tokio::test]
async fn a_completed_checklist_does_not_override_a_failed_shell_check() -> Result<()> {
    for (retry, expected) in [(false, Completion::Blocked), (true, Completion::Complete)] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        a.access = Access::All;
        a.max_steps = 4;
        let step = AtomicUsize::new(0);
        a.model = respond(move |_| {
            Ok(match step.fetch_add(1, SeqCst) {
                0 => call(
                    "bash",
                    json!({"command":"test -f marker || { touch marker; exit 7; }"}),
                ),
                1 => call(
                    "update_plan",
                    json!({"plan":[{"step":"run test","status":"completed"}]}),
                ),
                2 => call(
                    "bash",
                    json!({"command": if retry {"test -f marker || { touch marker; exit 7; }"}else{"pwd"}}),
                ),
                _ => call(
                    "finish_goal",
                    json!({"status":"complete","summary":"done","evidence":"test run"}),
                ),
            })
        });
        let mut state = Session::default();
        a.run(&mut state, "verify", Mode::Goal).await?;
        assert_eq!(state.completion, Some(expected));
    }
    Ok(())
}

#[tokio::test]
async fn persistent_limit_must_be_an_affirmative_instruction() -> Result<()> {
    for (task, limit) in [
        ("Do not stop after one test", "stop after one test"),
        ("Do not stop after one test", "Do not stop after one test"),
        (
            "Run checks, don't stop after one test.",
            "stop after one test",
        ),
        ("Work on project Aurora 42 until fixed", "Aurora 42"),
        (
            "Review the example \"stop after one test\" in the docs",
            "stop after one test",
        ),
        (
            "Review the project 'stop after one test'",
            "stop after one test",
        ),
        ("Improve release 42", "42"),
        (
            "Run checks and stop after one test and a full integration run",
            "stop after one test",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        a.max_steps = 2;
        a.model = respond(move |r| {
            Ok(if r.tools.is_empty() {
                assert!(matches!(r.messages.last(),Some(Message::Results(v)) if v[0].error));
                say("at limit")
            } else {
                call(
                    "finish_persistent",
                    json!({"status":"user_limit","summary":"done","evidence":"checked","limit":limit}),
                )
            })
        });
        let mut s = Session::default();
        let out = a.run(&mut s, task, Mode::Persistent).await?;
        assert_eq!(out, "at limit", "{task}");
    }
    Ok(())
}

#[tokio::test]
async fn opening_inspection_pages_large_reads_only_until_the_lead_needs_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    for i in 0..4 {
        std::fs::write(
            root.path().join(format!("unit{i}")),
            format!(
                "first{i} {}missing{i} {}last{i}",
                "界".repeat(2200),
                "λ".repeat(3300)
            ),
        )?;
    }
    let mut a = agent(&root);
    a.access = Access::Write;
    a.workers = 1;
    a.model = respond(move |r| {
        if r.agent != "lead" {
            return Ok(say("checked"));
        }
        let inspect = || {
            calls::<4>(std::array::from_fn(|i| {
                ("read", json!({"path":format!("unit{i}")}))
            }))
        };
        let batches = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Results(v) => Some(v),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(match batches.len() {
            0 => inspect(),
            1 => {
                let results = batches[0];
                assert_eq!(results.len(), 4);
                assert!(results.iter().map(|v| v.content.len()).sum::<usize>() <= 32 * 1024);
                for (i, res) in results.iter().enumerate() {
                    assert!(res.content.starts_with(&format!("first{i}")));
                    assert!(res.content.ends_with(&format!("last{i}")));
                    assert!(!res.content.contains(&format!("missing{i}")));
                }
                assert_eq!(r.tools.len(), 1);
                assert_eq!(r.tools[0].name, "subagent");
                assert!(
                    matches!(r.messages.last(),Some(Message::User(text)) if text.contains("file paths") && text.contains("result_page"))
                );
                call(
                    "subagent",
                    json!({"tasks":[{"name":"checker","task":"Check unit3 independently"}]}),
                )
            }
            2 => {
                assert!(r.tools.iter().any(|t| t.name == "result_page"));
                let id = page_id(&batches[0][0]);
                calls([
                    ("result_page", json!({"id":id,"query":"missing0"})),
                    ("write", json!({"path":"unit0","content":"oops"})),
                ])
            }
            3 => {
                let rs = batches[2];
                assert!(!rs[0].error && rs[0].content.contains("missing0"));
                assert!(rs[1].error, "a paged read authorized a full overwrite");
                inspect()
            }
            4 => {
                for (i, res) in batches[3].iter().enumerate() {
                    assert!(
                        res.content.contains(&format!("missing{i}")),
                        "normal work should get full results"
                    );
                }
                say("verified")
            }
            _ => say("verified"),
        })
    });
    let mut session = Session::default();
    assert_eq!(
        a.run(&mut session, "Check these files", Mode::Swarm)
            .await?,
        "verified"
    );
    assert!(std::fs::read_to_string(root.path().join("unit0"))?.contains("missing0"));
    Ok(())
}

#[tokio::test]
async fn a_background_failure_clears_only_after_an_equivalent_check_passes() -> Result<()> {
    const CHECK: &str = "test -f marker || { touch marker; exit 7; }";
    for (retry, expected) in [
        (json!({"command":CHECK}), Completion::Complete),
        (
            json!({"command":CHECK,"background":true}),
            Completion::Complete,
        ),
        (
            json!({"command":"test -e marker","supersedes":CHECK}),
            Completion::Complete,
        ),
        (json!({"command":"pwd"}), Completion::Blocked),
        (
            json!({"command":"exit 3","supersedes":CHECK}),
            Completion::Blocked,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let mut a = agent(&dir);
        a.access = Access::All;
        a.max_steps = 5;
        let step = AtomicUsize::new(0);
        let command = retry.clone();
        a.model = respond(move |_| {
            Ok(match step.fetch_add(1, SeqCst) {
                0 => call("bash", json!({"command":CHECK,"background":true})),
                1 => call("shell_status", json!({"id":"#1","wait":5})),
                2 => call("bash", command.clone()),
                3 if command["background"] == true => {
                    call("shell_status", json!({"id":"#2","wait":5}))
                }
                3 => call("ls", json!({"path":"."})),
                _ => call(
                    "finish_goal",
                    json!({"status":"complete","summary":"done","evidence":"check passed"}),
                ),
            })
        });
        let mut state = Session::default();
        let answer = a.run(&mut state, "verify", Mode::Goal).await?;
        assert_eq!(state.completion, Some(expected), "{retry}: {answer}");
        if expected == Completion::Blocked {
            assert!(
                answer.contains(CHECK) && answer.contains("supersedes"),
                "{answer}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_background_server_the_user_stopped_does_not_block_a_goal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.max_steps = 4;
    let mut state = Session::default();
    let jobs = state.jobs.clone();
    let step = AtomicUsize::new(0);
    a.model = respond(move |_| {
        Ok(match step.fetch_add(1, SeqCst) {
            0 => call("bash", json!({"command":"sleep 30","background":true})),
            1 => {
                jobs.stop("#1")?;
                call("shell_status", json!({"id":"#1","wait":5}))
            }
            2 => call("bash", json!({"command":"true"})),
            _ => call(
                "finish_goal",
                json!({"status":"complete","summary":"done","evidence":"check passed"}),
            ),
        })
    });
    let answer = a.run(&mut state, "verify", Mode::Goal).await?;
    assert_eq!(state.completion, Some(Completion::Complete), "{answer}");
    Ok(())
}
