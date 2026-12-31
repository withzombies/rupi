use super::*;

#[tokio::test]
async fn shell_scratch_is_private_and_authored_tests_stay_in_the_project() -> Result<()> {
    struct ApproveProject(std::path::PathBuf);
    #[async_trait::async_trait]
    impl Observer for ApproveProject {
        async fn approve_preview(&self, _: &str, _: &Call, preview: &tools::Preview) -> bool {
            match preview {
                tools::Preview::Shell { cwd, .. } => assert_eq!(cwd, &self.0),
                tools::Preview::File { path, .. } => {
                    assert_eq!(path, &self.0.join("tests/probe.cpp"))
                }
            }
            true
        }
    }
    for (sandbox, access) in [
        (true, Access::All),
        (false, Access::All),
        (true, Access::Ask),
    ] {
        let d = tempfile::tempdir()?;
        let mut a = agent(&d);
        a.access = access;
        a.observer = Arc::new(ApproveProject(a.workspace.root().into()));
        a.workspace.set_shell_sandbox(sandbox);
        a.model = respond(|r| {
            let results: Vec<_> = r
                .messages
                .iter()
                .filter_map(|m| match m {
                    Message::Results(items) => Some(items.as_slice()),
                    _ => None,
                })
                .collect();
            let write = |path: &str| json!({"path":path,"content":"int main(){}"});
            Ok(match results.len() {
                0 => call(
                    "bash",
                    json!({"command":r#"printf compiled >"$TMPDIR/object" && printf '%s' "$TMPDIR""#}),
                ),
                1 => {
                    let dir = &results[0][0].content;
                    assert!(std::path::Path::new(dir).is_absolute(), "{dir}");
                    calls([
                        ("write", write("$TMPDIR/probe.cpp")),
                        ("write", write("${TMPDIR}/probe.cpp")),
                        ("write", write(&format!("{dir}/probe.cpp"))),
                        (
                            "edit",
                            json!({"path":format!("{dir}/object"), "edits":[{"oldText":"compiled","newText":"wrong"}]}),
                        ),
                    ])
                }
                2 => {
                    assert_eq!(results[1].len(), 4);
                    for res in results[1] {
                        assert!(
                            res.error
                                && res.content.contains("active project")
                                && res.content.contains("test"),
                            "{res:?}"
                        );
                    }
                    call("write", write("tests/probe.cpp"))
                }
                3 => {
                    assert!(!results[2][0].error);
                    call(
                        "bash",
                        json!({"command":r#"test -s tests/probe.cpp && test ! -e "$TMPDIR/probe.cpp" && test "$(cat "$TMPDIR/object")" = compiled"#}),
                    )
                }
                _ => {
                    assert!(!results[3][0].error);
                    say(&results[0][0].content)
                }
            })
        });
        let path = a
            .run(&mut Session::default(), "add a regression", Mode::Chat)
            .await?;
        assert!(
            !std::path::Path::new(&path).exists(),
            "scratch outlived its assignment"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("tests/probe.cpp"))?,
            "int main(){}"
        );
        assert_eq!(std::fs::read_dir(d.path())?.count(), 1);
    }
    Ok(())
}

struct ProjectDocs {
    root: std::path::PathBuf,
    seen: std::sync::Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl Model for ProjectDocs {
    async fn complete(&self, r: Request<'_>) -> Result<Reply> {
        let mut seen = self.seen.lock().unwrap();
        let context = r
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(s) if s.starts_with("AGENTS.md (") => Some(s),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(context.len(), 1);
        let docs = context[0];
        assert!(docs.contains("project overview") && docs.contains("Excerpt ends here"));
        assert!(!docs.contains("outside excerpt") && !docs.contains('�'));
        assert!(!r.system.contains("project overview"));
        if seen.is_empty() {
            std::fs::write(self.root.join("AGENTS.md"), "updated guidance")?;
        }
        let second_turn = r
            .messages
            .iter()
            .any(|m| matches!(m,Message::User(s) if s == "review"));
        assert!(docs.contains(if second_turn {
            "updated guidance"
        } else {
            "initial guidance"
        }));
        seen.push(r.agent.into());
        Ok(match r.agent {
            "review" => call("stop", json!({"status":"complete","reason":"checked"})),
            "lead" if !second_turn && r.tools.iter().any(|t| t.name == "subagent") => {
                call("subagent", json!({"tasks":[{"name":"dev","task":"check"}]}))
            }
            _ => say("done"),
        })
    }
}
#[tokio::test]
async fn git_workers_can_target_their_diff_without_copying_the_project_patch() -> Result<()> {
    let observed = Arc::new(std::sync::OnceLock::new());
    let worker = observed.clone();
    let dir = tempfile::tempdir()?;
    let repo = git2::Repository::init(dir.path())?;
    let mut index = repo.index()?;
    for name in ["mine", "other"] {
        std::fs::write(dir.path().join(name), format!("{name} staged\n"))?;
        index.add_path(std::path::Path::new(name))?;
    }
    index.write()?;
    let mut a = agent(&dir);
    a.access = Access::Write;
    a.model = respond(move |r| {
        if r.agent == "lead" && r.tools.iter().any(|t| t.name == "subagent") {
            if r.tools.len() == 1 {
                return Ok(call(
                    "subagent",
                    json!({"tasks":[{"name":"logic","task":"check mine"}]}),
                ));
            }
            return Ok(say("done"));
        }
        if let Some(Message::Results(results)) = r.messages.last() {
            if r.agent == "logic" {
                assert!(!results[0].error);
                assert!(results[0].content.contains("+mine staged"));
                assert!(!results[0].content.contains("other staged"));
                worker.set(()).unwrap();
            }
            return Ok(say("done"));
        }
        let diff = r.tools.iter().find(|t| t.name == "git_diff").unwrap();
        assert_eq!(diff.schema["properties"]["path"]["type"], "string");
        assert!(diff.description.contains("path"));
        if r.agent == "lead" {
            return Ok(call("git_status", json!({})));
        }
        assert!(r.system.contains("git_diff") && r.system.contains("assigned files"));
        assert!(
            !r.system
                .contains("Check dirty targets with the git_status and git_diff tools")
        );
        assert!(r.system.contains("Preserve") && r.system.contains("staged"));
        Ok(call("git_diff", json!({"staged":true,"path":"mine"})))
    });
    a.run(
        &mut Session::default(),
        "Inspect the staged patch",
        Mode::Swarm,
    )
    .await?;
    assert!(observed.get().is_some());
    Ok(())
}

#[tokio::test]
async fn project_docs_are_shared_per_turn_and_never_accumulate_in_sessions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("AGENTS.md"), "initial guidance")?;
    let readme = format!("{:x<2047}🦀outside excerpt", "project overview");
    std::fs::write(dir.path().join("README.md"), readme)?;
    let model = Arc::new(ProjectDocs {
        root: dir.path().into(),
        seen: Default::default(),
    });
    let mut a = agent(&dir);
    a.model = model.clone();
    a.workers = 1;
    a.max_steps = 2;
    let mut session = Session::default();
    a.run(&mut session, "start", Mode::Swarm).await?;
    a.run(&mut session, "review", Mode::Reviewed).await?;
    assert!(!format!("{:?}", session.messages).contains("project overview"));
    let seen = model.seen.lock().unwrap();
    assert!(seen.iter().any(|name| name == "dev") && seen.iter().any(|name| name == "review"));
    Ok(())
}

#[tokio::test]
async fn plan_can_inspect_git_with_no_shell() -> Result<()> {
    let d = tempfile::tempdir()?;
    git2::Repository::init(d.path())?;
    std::fs::write(d.path().join("preexisting"), "existing edit")?;
    let mut a = agent(&d);
    a.access = Access::All;
    a.model = respond(|r| {
        if r.tools.is_empty() {
            assert!(format!("{:?}", r.messages).contains("preexisting"));
            return Ok(say("inspected"));
        }
        if let Some(Message::Results(results)) = r.messages.last() {
            assert!(!results[0].error);
            assert!(results[0].content.contains("preexisting"));
            return Ok(say("inspected"));
        }
        let has = |name: &str| r.tools.iter().any(|t| t.name == name);
        assert!(has("git_status") && has("git_diff"));
        assert!(!has("bash") && !has("edit") && !has("write"));
        assert!(r.system.contains("git_status and git_diff tools"));
        assert!(!r.system.contains("git status") && !r.system.contains("git diff"));
        Ok(call("git_status", json!({})))
    });
    assert_eq!(
        a.run(&mut Session::default(), "plan changes", Mode::Plan)
            .await?,
        "inspected"
    );
    Ok(())
}

#[tokio::test]
async fn host_shell_search_guidance_reaches_the_lead_and_its_workers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.workspace.set_shell_sandbox(false);
    a.workers = 1;
    a.max_steps = 3;
    let agents = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let seen = agents.clone();
    a.model = respond(move |r| {
        let has = |name: &str| r.tools.iter().any(|t| t.name == name);
        if has("bash") {
            seen.lock().unwrap().insert(r.agent.to_owned());
            for part in [
                "host shell",
                "workspace and granted paths",
                "shell history",
                "session logs",
                "explicit user request",
                "PATH",
                "missing tools",
            ] {
                assert!(
                    r.system.contains(part),
                    "{} missing {part:?} in {}",
                    r.agent,
                    r.system
                );
            }
        } else {
            assert!(!r.system.contains("workspace and granted paths"));
        }
        if r.tools.len() == 1 && has("subagent") {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"build","task":"Check the compiler"}]}),
            ));
        }
        Ok(say("checked"))
    });
    a.run(&mut Session::default(), "check dependencies", Mode::Swarm)
        .await?;
    assert_eq!(
        *agents.lock().unwrap(),
        ["lead".into(), "build".into()].into()
    );
    Ok(())
}

#[tokio::test]
async fn a_shell_check_requires_ready_dependencies_and_assertions_that_can_fail() -> Result<()> {
    let d = tempfile::tempdir()?;
    let mut a = agent(&d);
    a.model = respond(|request| {
        assert!(!request.system.contains("host shell"));
        assert!(!request.system.contains("workspace and granted paths"));
        let bash = request
            .tools
            .iter()
            .find(|tool| tool.name == "bash")
            .unwrap();
        let guidance = format!("{} {}", request.system, bash.description).to_lowercase();
        for expected in [
            "wait for dependencies",
            "http status",
            "body",
            "exit nonzero",
            "set -o pipefail",
            "trailing echo",
            "tests discovered",
            "actually ran",
            "dependency paths",
            "full log",
            "warnings",
        ] {
            assert!(
                guidance.contains(expected),
                "missing {expected:?} in {guidance}"
            );
        }
        Ok(say("ready"))
    });
    a.access = Access::All;
    a.run(&mut Session::default(), "test the proxy", Mode::Chat)
        .await?;
    Ok(())
}

#[tokio::test]
async fn commit_guidance_uses_the_index_at_turn_start_and_keeps_the_worktree_separate() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let repo = git2::Repository::init(dir.path())?;
    let file = dir.path().join("file.txt");
    std::fs::write(&file, "pre-existing text\n")?;
    let mut index = repo.index()?;
    index.add_path(std::path::Path::new("file.txt"))?;
    index.write()?;
    std::fs::write(&file, "unstaged text\n")?;
    let mut a = agent(&dir);
    a.access = Access::All;
    a.model = respond(|request| {
        let second_turn = request
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(t) if t == "check again"));
        let starting = request.messages.len() == 1;
        let bash = request.tools.iter().find(|t| t.name == "bash").unwrap();
        let guidance = format!("{} {}", request.system, bash.description).to_lowercase();
        assert_eq!(
            request.system.contains("Already staged at turn start"),
            !second_turn,
            "{}",
            request.system
        );
        assert!(!request.system.contains("pre-existing text"));
        // The shell needs the native command names. The model can also call
        // the read-only tools directly with no shell approval.
        assert!(request.system.contains("git_status and git_diff tools"));
        assert!(request.system.contains("git status") && request.system.contains("git diff"));
        // The index can change while an assignment is running, even when
        // nothing was staged at its start. Git status can't identify an actor.
        assert!(request.system.contains("unexpected staging"));
        assert!(request.system.contains("who staged"));
        for rule in ["requested hunks", "same file", "report commit scope"] {
            assert!(guidance.contains(rule), "missing {rule} in {guidance}");
        }
        if starting {
            return Ok(call("git_diff", json!({"staged":true})));
        }
        if let Some(Message::Results(results)) = request.messages.last() {
            assert!(results[0].content.contains("pre-existing text"));
            assert!(!results[0].content.contains("unstaged text"));
        }
        Ok(say("checked"))
    });
    let mut session = Session::default();
    a.run(&mut session, "test and commit it", Mode::Chat)
        .await?;
    assert_eq!(std::fs::read_to_string(&file)?, "unstaged text\n");
    assert_eq!(repo.index()?.len(), 1);
    index.clear()?;
    index.write()?;
    a.run(&mut session, "check again", Mode::Chat).await?;
    Ok(())
}

#[tokio::test]
async fn a_refactor_checks_moved_references_and_observes_grants() -> Result<()> {
    let project = tempfile::tempdir()?;
    let grants = tempfile::tempdir()?;
    let read = grants.path().join("reference");
    let write = grants.path().join("scratch");
    let file = grants.path().join("config");
    std::fs::create_dir(&read)?;
    std::fs::create_dir(&write)?;
    std::fs::write(&file, "sensitive contents")?;
    std::fs::write(project.path().join("AGENTS.md"), "Parser in original.cpp")?;
    let mut a = agent(&project);
    a.access = Access::Write;
    a.workspace.grant_read(&read)?;
    a.workspace.grant(&write)?;
    a.workspace.grant_read_file(&file)?;
    a.model = respond(move |r| {
        for (label, path) in [
            ("Extra read-only directory", &read),
            ("Extra writable directory", &write),
            ("Read-only file", &file),
        ] {
            let expected = format!("{label}: {}", path.canonicalize()?.display());
            assert!(
                r.system.contains(&expected),
                "missing {expected} in {}",
                r.system
            );
        }
        assert!(!r.system.contains("sensitive contents"));
        for phrase in ["moved or renamed", "AGENTS.md", "README.md", "build files"] {
            assert!(
                r.system.contains(phrase),
                "missing {phrase} in {}",
                r.system
            );
        }
        Ok(say("reviewed"))
    });
    a.run(&mut Session::default(), "move the parser", Mode::Chat)
        .await?;
    Ok(())
}

struct EchoSearch;
#[async_trait::async_trait]
impl search::Search for EchoSearch {
    async fn search(&self, query: &str, limit: u64) -> Result<String> {
        Ok(format!("{query} · {limit}"))
    }
}

#[tokio::test(start_paused = true)]
async fn persistent_work_can_research_a_design_question_only_with_web_enabled() -> Result<()> {
    for web in [false, true] {
        let root = tempfile::tempdir()?;
        let mut a = agent(&root);
        a.max_steps = 6;
        if web {
            a.search = Some(Arc::new(EchoSearch));
        }
        a.model = respond(move |r| {
            if r.tools.is_empty() {
                assert_eq!(
                    r.messages.iter().any(|m| matches!(m, Message::Results(rs) if rs[0].content.contains("HTTP keep-alive · 5"))),
                    web
                );
                return Ok(say("verified"));
            }
            assert_eq!(r.tools.iter().any(|t| t.name == "web_search"), web);
            if matches!(r.messages.last(), Some(Message::User(s)) if s.contains("web_search")) {
                assert!(web);
                return Ok(call("web_search", json!({"query":"HTTP keep-alive"})));
            }
            Ok(say("Progress"))
        });
        a.run(
            &mut Session::default(),
            "Improve the HTTP implementation",
            Mode::Persistent,
        )
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn web_guidance_targets_design_decisions_for_leads_and_workers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.access = Access::All;
    a.search = Some(Arc::new(EchoSearch));
    a.model = respond(|r| {
        if r.tools.is_empty() {
            assert_eq!(r.agent, "lead");
            return Ok(say(&batch_reports(r.messages)));
        }
        let web = r.tools.iter().find(|t| t.name == "web_search").unwrap();
        let hint = r
            .system
            .lines()
            .find(|s| s.contains("web_search"))
            .unwrap()
            .to_lowercase();
        for term in [
            "official",
            "implementations",
            "plan",
            "tests",
            "routine local",
        ] {
            assert!(
                hint.contains(term),
                "missing {term} for {} in {hint}",
                r.agent
            );
        }
        assert!(web.description.contains("private") && web.description.contains("URLs"));
        if r.agent != "lead" {
            if let Some(Message::Results(results)) = r.messages.last() {
                return Ok(say(&results[0].content));
            }
            return Ok(call("web_search", json!({"query":"HTTP keep-alive"})));
        }
        if r.messages.len() == 1 {
            return Ok(call(
                "subagent",
                json!({"tasks":[{"name":"research","task":"Compare HTTP implementations"}]}),
            ));
        }
        Ok(say(&batch_reports(r.messages)))
    });
    for mode in [Mode::Plan, Mode::Chat] {
        let answer = a
            .run(&mut Session::default(), "Design keep-alive", mode)
            .await?;
        assert!(
            answer.contains("[research] HTTP keep-alive · 5"),
            "{answer}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn only_valid_search_requests_reach_the_configured_provider() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut a = agent(&root);
    a.search = Some(Arc::new(EchoSearch));
    a.model = respond(|r| {
        let Some(Message::Results(results)) = r.messages.last() else {
            return Ok(calls([
                ("web_search", json!({"query":"docs"})),
                ("web_search", json!({"query":"api","limit":3})),
                ("web_search", json!({"query":"docs","limit":-1})),
                ("web_search", json!({"query":"docs","limit":"1"})),
                ("web_search", json!({"query":"docs","limit":11})),
            ]));
        };
        assert_eq!(results[0].content, "docs · 5");
        assert_eq!(results[1].content, "api · 3");
        assert!(
            results[2..]
                .iter()
                .all(|item| item.error && item.content.contains("limit")),
            "{results:?}"
        );
        Ok(say("done"))
    });
    a.run(&mut Session::default(), "research", Mode::Chat)
        .await?;
    Ok(())
}

#[tokio::test]
async fn bash_describes_the_effective_timer_and_tells_workers_to_omit_it_for_long_tests()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut a = agent(&dir);
    a.access = Access::All;
    for limit in [None, Some(42)] {
        a.workspace.set_bash_timeout(limit)?;
        a.model = respond(move |r| {
            let bash = r.tools.iter().find(|t| t.name == "bash").unwrap();
            let description = bash.description.to_lowercase();
            let timer = &bash.schema["properties"]["timeout"];
            assert_eq!(timer["maximum"], limit.unwrap_or(86_400));
            match limit {
                None => {
                    assert!(description.contains("no default timeout"), "{description}");
                    assert!(description.contains("omit timeout") && description.contains("tests"));
                }
                Some(42) => {
                    assert!(
                        description.contains("42") && !description.contains("no default timeout")
                    );
                }
                _ => unreachable!(),
            }
            Ok(say("checked"))
        });
        a.run(&mut Session::default(), "check", Mode::Chat).await?;
    }
    Ok(())
}
