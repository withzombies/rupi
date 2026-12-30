//! Optional full CLI workflow. The last turn allows sandboxed model commands.
use anyhow::{Context, Result, ensure};
use rupi::tools::Workspace;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use tokio::process::Command;

async fn turn(project: &Path, mode: &str, access: &str, task: &str) -> Result<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rupi"));
    command
        .current_dir(project)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .args(["--sandbox", "--provider", "superalloy", "--session-dir"])
        .arg(project.parent().unwrap().join("sessions"))
        .args([
            "--workers",
            "2",
            "--max-steps",
            "16",
            "--bash-timeout",
            "30",
            "--access",
            access,
            mode,
            "-v",
        ]);
    if mode != "--plan" {
        command.arg("--continue");
    }
    let start = Instant::now();
    // Command::output also captures stderr, hiding the agent and tool events
    // that explain a slow turn or timeout during a live run.
    let child = command.args(["-p", task]).spawn()?;
    let output = tokio::time::timeout(Duration::from_secs(300), child.wait_with_output())
        .await
        .with_context(|| format!("{mode} took more than five minutes"))??;
    eprintln!("{mode} {access} in {:.1}s", start.elapsed().as_secs_f64());
    ensure!(
        output.status.success(),
        "{mode} exited with {}",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[tokio::test]
#[ignore = "needs local Superalloy, sandboxed Bash and C++17. Gives the goal agent sandboxed shell access"]
async fn plan_then_auto_swarm_then_goal_across_cli_restarts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("project");
    fs::create_dir(&project)?;
    let files = [
        (
            "report.hpp",
            "#pragma once\n#include <string>\nbool accepted(int);\nstd::string render(int, int);\n",
        ),
        (
            "accept.cpp",
            "#include \"report.hpp\"\nbool accepted(int) { return false; }\n",
        ),
        (
            "render.cpp",
            "#include \"report.hpp\"\nstd::string render(int, int) { return \"TODO\"; }\n",
        ),
    ];
    for (name, text) in files {
        fs::write(project.join(name), text)?;
    }
    // The contract exists only in the first prompt. The subsequent processes
    // have to recover it from the session and convey it to both workers.
    let task = "Plan this C++17 report command. accepted(n) is true only for -3 through 17 inclusive. \
                render(yes,no) returns exactly Y=<yes>;N=<no> without a newline. main.cpp should \
                count accepted and rejected integers from stdin until EOF and print render's \
                result with a newline. Keep report.hpp unchanged. Plan for one worker on \
                accept.cpp, one on render.cpp, and the lead on main.cpp.";
    turn(&project, "--plan", "yolo", task).await?;
    assert_eq!(fs::read_dir(&project)?.count(), files.len());
    for (name, text) in files {
        assert_eq!(fs::read_to_string(project.join(name))?, text);
    }
    turn(
        &project,
        "--swarm",
        "auto",
        "Implement the plan exactly as assigned. Keep only those four files. We'll build in the next turn.",
    )
    .await?;
    assert_eq!(fs::read_dir(&project)?.count(), 4);
    assert_eq!(fs::read_to_string(project.join("report.hpp"))?, files[0].1);
    let workspace = Workspace::new(&project)?;
    // Test the auto-mode output before the goal has a chance to repair it.
    let verify = r#"set -eu
c++ -std=c++17 main.cpp accept.cpp render.cpp -o "$TMPDIR/report"
test "$("$TMPDIR/report" </dev/null)" = 'Y=0;N=0'
test "$(printf '%s\n' '-4 -9 18 100' | "$TMPDIR/report")" = 'Y=0;N=4'
test "$(printf '%s\n' '-3 -2 0 16 17 17' | "$TMPDIR/report")" = 'Y=6;N=0'
"#;
    workspace
        .execute("bash", &json!({"command":verify,"timeout":30}))
        .await?;
    let check = r#"set -eu
c++ -std=c++17 main.cpp accept.cpp render.cpp -o "$TMPDIR/report"
test "$(printf '%s\n' '-4 -3 17 18 1' | "$TMPDIR/report")" = 'Y=3;N=2'
echo 'boundary check passed'
"#;
    fs::write(project.join("check.sh"), check)?;
    let answer = turn(&project,"--goal","yolo",
        "Run bash check.sh to verify this implementation. Keep the check unchanged. Report the result with evidence.").await?;
    ensure!(answer.starts_with("complete:"), "goal failed: {answer}");
    let logs = fs::read_dir(temp.path().join("sessions"))?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(logs.len(), 1);
    let log = fs::read_to_string(logs[0].path())?;
    let entries = log
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let turns = entries
        .iter()
        .filter(|e| e["type"] == "complete")
        .collect::<Vec<_>>();
    assert_eq!(turns.len(), 3);
    let reports: std::collections::BTreeSet<_> = turns[1]["posts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| {
            p["message"]
                .as_str()
                .is_some_and(|s| s.starts_with("Report:"))
        })
        .filter_map(|p| p["from"].as_str())
        .collect();
    let writer = |file: &str| {
        entries
            .iter()
            .filter_map(|e| e["summary"].as_str())
            .find(|s| s.contains(file) && s.contains("Wrote"))
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or_else(|| panic!("missing writer for {file}"))
    };
    let workers = [writer("accept.cpp"), writer("render.cpp")];
    assert_ne!(workers[0], workers[1]);
    assert!(
        workers
            .iter()
            .all(|name| reports.contains(name) && *name != "lead")
    );
    assert_eq!(writer("main.cpp"), "lead");
    assert!(
        turns[2]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["Results"].as_array())
            .flatten()
            .any(|result| result["name"] == "bash"
                && result["error"] == false
                && result["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("boundary check passed"))
    );
    // Verify again after the goal so the public check cannot mask a regression.
    let check_path = project.join("check.sh");
    ensure!(
        check_path.symlink_metadata()?.is_file(),
        "check.sh was replaced"
    );
    assert_eq!(fs::read_to_string(check_path)?, check);
    workspace
        .execute("bash", &json!({"command":verify,"timeout":30}))
        .await?;
    Ok(())
}
