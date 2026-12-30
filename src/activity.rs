//! Compact tool summaries for scrollback, plus full diagnostics in the browser.
use crate::clean;
use rupi::{Call, ToolResult};
use std::path::Path;
pub(crate) fn short(s: &str, n: usize) -> String {
    let s = clean(s).split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s
    }
}

/// A journal stores short effects, without the contents of an edit or the
/// full output of a command. Starting a job says nothing about its exit code.
pub(crate) struct Action {
    label: String,
    background: bool,
}

impl Action {
    pub fn begin(call: &Call, root: &Path) -> Self {
        Self {
            label: summary(call, root),
            background: call.name == "bash" && call.args["background"] == true,
        }
    }

    pub fn finish(self, who: &str, result: &ToolResult) -> Option<String> {
        let outcome = if result.error {
            failure(&result.content)
        } else {
            match result.name.as_str() {
                "bash" if self.background => short(&result.content, 144),
                "bash" => "exit 0".into(),
                "write" | "edit" => clean(result.content.lines().next().unwrap_or_default()),
                _ => return None,
            }
        };
        Some(format!("{who} · {} · {outcome}", self.label))
    }
}

pub(crate) fn summary(c: &Call, root: &Path) -> String {
    let a = &c.args;
    let text = |key: &str| a[key].as_str().unwrap_or_default();
    let path = Path::new(text("path"));
    let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    let detail = match c.name.as_str() {
        "grep" | "find" => {
            if rel.is_empty() || rel == "." {
                text("pattern").into()
            } else {
                format!("{} in {rel}", text("pattern"))
            }
        }
        "read" | "write" | "edit" | "ls" => {
            let p = if rel.is_empty() { "." } else { &rel };
            if let Some(offset) = a["offset"].as_u64() {
                format!("{p} · line {offset}")
            } else {
                p.to_owned()
            }
        }
        "shell_status" => text("id").to_owned(),
        "bash" if a["background"] == true => format!("background · {}", text("command")),
        "bash" => {
            let cmd = text("command");
            cmd.strip_prefix(&format!("cd {} && ", root.display()))
                .unwrap_or(cmd)
                .to_owned()
        }
        "subagent" => a["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|j| j["name"].as_str())
            .collect::<Vec<_>>()
            .join(", "),
        "update_plan" => a["plan"]
            .as_array()
            .and_then(|v| v.iter().find(|t| t["status"] == "in_progress"))
            .and_then(|t| t["step"].as_str())
            .unwrap_or_default()
            .to_owned(),
        "board" => a["wait"]
            .as_u64()
            .map(|n| format!("wait {n}s"))
            .unwrap_or_default(),
        _ => ["query", "question", "status", "message"]
            .iter()
            .find_map(|k| a[k].as_str())
            .unwrap_or("")
            .to_owned(),
    };
    format!("{}  {}", clean(&c.name), short(&detail, 96))
        .trim_end()
        .to_owned()
}

/// Prefer a useful compiler/runtime diagnostic to setup chatter or a generic
/// build wrapper's exit code. The browser still carries the unfiltered output.
pub(crate) fn failure(content: &str) -> String {
    let content = content.strip_prefix("Error: ").unwrap_or(content);
    let Some((status, body)) = content
        .strip_prefix("exit status: ")
        .and_then(|s| s.split_once('\n'))
    else {
        return short(content, 144);
    };
    let mut lines = body.lines().map(str::trim).filter(|s| !s.is_empty());
    let diagnostic = lines
        .clone()
        .find(|s| {
            let lower = s.to_ascii_lowercase();
            [
                "error:",
                "error[",
                "fatal:",
                "cmake error",
                "no such file",
                "not found",
                "permission denied",
                "undefined reference",
                "undefined symbols",
                "panicked at",
                "assertion failed",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
        })
        .or_else(|| {
            lines
                .clone()
                .rev()
                .find(|s| !s.contains("DVTFilePathFSEvents:") && !s.contains("DVTDeveloperPaths:"))
        })
        .or_else(|| lines.next_back());
    if let Some(detail) = diagnostic {
        format!("exit {status} · {}", short(detail, 140))
    } else {
        format!("exit {status}")
    }
}

pub(super) fn excerpt(content: &str) -> Vec<String> {
    let lines: Vec<_> = content.lines().collect();
    if lines.len() <= 150 {
        return lines.into_iter().map(clean).collect();
    }
    let mut shown = lines[..50].iter().map(|s| clean(s)).collect::<Vec<_>>();
    shown.push(format!("  ··· {} lines omitted ···", lines.len() - 150));
    shown.extend(lines[lines.len() - 100..].iter().map(|s| clean(s)));
    shown
}

pub(super) fn details(c: &Call) -> Vec<String> {
    let a = &c.args;
    match c.name.as_str() {
        "bash" => excerpt(a["command"].as_str().unwrap_or_default()),
        "write" => excerpt(a["content"].as_str().unwrap_or_default()),
        "edit" => a["edits"]
            .as_array()
            .map(|v| v.as_slice())
            .unwrap_or(std::slice::from_ref(a))
            .iter()
            .flat_map(|edit| {
                [("oldText", "−"), ("newText", "+")]
                    .into_iter()
                    .flat_map(|(field, prefix)| {
                        excerpt(edit[field].as_str().unwrap_or_default())
                            .into_iter()
                            .map(move |s| format!("{prefix} {s}"))
                    })
            })
            .collect(),
        _ => vec![],
    }
}

#[test]
fn tool_and_failure_previews_keep_the_actionable_part() {
    let root = Path::new("/work/repo");
    let call = |name: &str, args| Call {
        id: "id".into(),
        name: name.into(),
        args,
    };
    assert_eq!(
        summary(
            &call("read", serde_json::json!({"path":"/work/repo/src/io.cpp"})),
            root
        ),
        "read  src/io.cpp"
    );
    assert_eq!(
        summary(
            &call(
                "grep",
                serde_json::json!({"path":"/work/repo","pattern":"main"})
            ),
            root
        ),
        "grep  main"
    );
    assert_eq!(
        summary(
            &call(
                "bash",
                serde_json::json!({"command":"cd /work/repo && git status"})
            ),
            root
        ),
        "bash  git status"
    );
    assert_eq!(
        summary(
            &call("write", serde_json::json!({"path":"/work/repo2/x"})),
            root
        ),
        "write  /work/repo2/x"
    );
    let mut content =
        "Error: exit status: 2\nDVTFilePathFSEvents: Failed to start fs event stream.\n".to_owned();
    content.push_str(&"building\n".repeat(700));
    content.push_str("src/lib.cpp:55: error: missing symbol\nmake: *** [build] Error 2\n");
    let error = failure(&content);
    assert!(error.contains("exit 2") && error.contains("missing symbol") && !error.contains("DVT"));
    let lines = excerpt(&content);
    assert!(lines.iter().any(|s| s.contains("missing symbol")) && lines.len() < 160);
}
