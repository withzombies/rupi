//! Compact tool summaries for scrollback, plus full diagnostics in the browser.
mod checks;
use crate::clean;
pub(crate) use checks::reported_counts;
use rupi::{Call, Post, ToolResult};
use std::path::Path;

fn single_line(s: &str) -> String {
    clean(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn short(s: &str, n: usize) -> String {
    let s = single_line(s);
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s
    }
}

/// Keep the root and the filename, including a read's line number.
pub(crate) fn short_path(s: &str) -> String {
    const LIMIT: usize = 96;
    const PREFIX: usize = 16;
    let s = single_line(s);
    let n = s.chars().count();
    if n <= LIMIT {
        return s;
    }
    let mut path = s.chars().take(PREFIX).collect::<String>();
    path.push('…');
    path.extend(s.chars().skip(n - (LIMIT - PREFIX - 1)));
    path
}

pub(crate) fn post_preview(post: &Post) -> String {
    format!("{}  {}", clean(&post.heading()), short(&post.message, 90))
}

/// Last nonempty logical line, including progress that redraws with CR.
pub(crate) fn latest(output: &str, width: usize) -> Option<String> {
    output
        .rsplit(['\r', '\n'])
        .map(|line| short(line, width))
        .find(|line| !line.is_empty())
}

/// A journal stores short effects, without the contents of an edit or the
/// full output of a command. Starting a job says nothing about its exit code.
pub(crate) struct Action {
    pub label: String,
    kind: Kind,
}

enum Kind {
    Background,
    Rest(String),
    Coordination,
    Other,
}

impl Action {
    pub fn begin(call: &Call, root: &Path) -> Self {
        Self {
            label: summary(call, root),
            kind: match call.name.as_str() {
                "sleep" => Kind::Rest(short(call.args["next"].as_str().unwrap_or_default(), 96)),
                "board" | "subagent" => Kind::Coordination,
                _ if call.is_background_shell() => Kind::Background,
                _ => Kind::Other,
            },
        }
    }

    pub fn background(&self) -> bool {
        matches!(self.kind, Kind::Background)
    }

    pub fn coordinating(&self) -> bool {
        matches!(self.kind, Kind::Coordination)
    }

    pub fn next_check(&self) -> Option<&str> {
        match &self.kind {
            Kind::Rest(next) if !next.is_empty() => Some(next),
            _ => None,
        }
    }

    pub fn finish(self, who: &str, result: &ToolResult) -> Option<String> {
        let outcome = if result.error {
            failure(&result.content)
        } else {
            match result.name.as_str() {
                "bash" if self.background() || result.moved_to_background() => {
                    short(&result.content, 144)
                }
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
            let p = match a.get("path") {
                None if c.name != "ls" => "[missing path]",
                Some(_) if text("path").is_empty() => "[invalid path]",
                _ if rel.is_empty() => ".",
                _ => &rel,
            };
            if let Some(offset) = a["offset"].as_u64() {
                format!("{p} · line {offset}")
            } else {
                p.to_owned()
            }
        }
        "shell_status" => text("id").to_owned(),
        "sleep" => text("next").to_owned(),
        "bash" if c.is_background_shell() => format!("background · {}", text("command")),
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
            .filter_map(|j| match j["reuse_for"].as_str() {
                Some(path) => Some(format!("reuse for {path}")),
                None => j["name"].as_str().map(str::to_owned),
            })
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
        "continue_solo" => a["reason"].as_str().unwrap_or_default().to_owned(),
        // A request to stop can return another task. The final report
        // carries the outcome once the lead has actually stopped.
        "finish_persistent" if text("status").trim() == "blocked" => "checking blockers".into(),
        _ => ["query", "question", "status", "message"]
            .iter()
            .find_map(|k| a[k].as_str())
            .unwrap_or("")
            .to_owned(),
    };
    let detail = if matches!(c.name.as_str(), "read" | "write" | "edit" | "ls") {
        short_path(&detail)
    } else {
        short(&detail, 96)
    };
    format!("{}  {detail}", clean(&c.name))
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
    let mut lines = body.lines().map(str::trim_end).filter(|s| !s.is_empty());
    let mut rest = lines.clone();
    let diagnostic = rest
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
        // CMake often prints a location, a description and a missing path
        // on three separate lines. Stop at the first complete diagnostic.
        let mut detail = detail.trim_start().to_owned();
        if detail.starts_with("CMake Error") {
            for line in rest.take(2) {
                if !detail.ends_with(':') || !line.starts_with(char::is_whitespace) {
                    break;
                }
                detail.push(' ');
                detail.push_str(line.trim_start());
            }
        }
        format!("exit {status} · {}", short(&detail, 140))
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

#[cfg(test)]
mod tests;
