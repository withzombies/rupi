//! Tab completes workspace paths in the composer. Keep the shell's argument
//! boundaries intact and only insert the suffix, so undo restores the draft.
use super::*;
use std::path::Path;

fn candidates(root: &Path, word: &str) -> Vec<String> {
    let (dir, stem) = word.split_at(word.rfind('/').map_or(0, |i| i + 1));
    if dir.starts_with('/') || dir.split('/').any(|p| p == "..") {
        return vec![];
    }
    let Ok(path) = root.join(dir).canonicalize() else {
        return vec![];
    };
    if !path.starts_with(root) {
        return vec![];
    }
    let Ok(files) = std::fs::read_dir(path) else {
        return vec![];
    };
    let mut matches: Vec<_> = files
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            if !name.starts_with(stem) || name.contains(char::is_control) {
                return None;
            }
            let suffix = if f.file_type().is_ok_and(|t| t.is_dir()) {
                "/"
            } else {
                ""
            };
            Some(format!("{dir}{name}{suffix}"))
        })
        .take(100)
        .collect();
    matches.sort();
    matches
}

impl Ui {
    pub(super) fn complete(&mut self) {
        let (left, right) = input::cursor_line(&self.edit);
        if self.edit.is_selecting()
            || left.is_empty()
            || left.ends_with(char::is_whitespace)
            || right.starts_with(|c: char| !c.is_whitespace())
        {
            return;
        }
        let lines = self.edit.lines();
        let shell = self.shell_draft();
        let command = commands::split(&lines[0]).0;
        let quoted = shell.is_some() || matches!(command, "/bg" | "/attach");
        let word = if quoted {
            let prefix = lines[..self.edit.cursor().0]
                .iter()
                .map(String::as_str)
                .chain([left])
                .collect::<Vec<_>>()
                .join("\n");
            let prefix = shell
                .and_then(|sharing| prefix.strip_prefix(sharing.prefix()))
                .unwrap_or(&prefix);
            let Some(last) = shlex::split(prefix).and_then(|mut args| args.pop()) else {
                return;
            };
            last
        } else {
            left.rsplit(char::is_whitespace)
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        if word.is_empty() {
            return;
        }
        let matches = candidates(self.settings.workspace.root(), &word);
        match matches.as_slice() {
            [] => (),
            [path] => {
                let extra = &path[word.len()..];
                if extra.is_empty() {
                    return;
                }
                let suffix = if quoted {
                    let Ok(quoted) = shlex::try_quote(extra) else {
                        return;
                    };
                    quoted.into_owned()
                } else {
                    extra.to_owned()
                };
                // /attach consumes its path directly. Other drafts expand
                // folded pastes once, including markers in completed names.
                let suffix = if command != "/attach" && path.contains(paste::PREFIX) {
                    self.pastes.marker(suffix)
                } else {
                    suffix
                };
                self.edit.insert_str(suffix);
                self.can_restore = false;
            }
            _ => self.note(matches.join("   "), MUTED),
        }
    }
}

#[cfg(test)]
mod tests;
