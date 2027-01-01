use super::*;
mod catalog;
mod control;
mod submit;
mod workflow;
use anyhow::Context;
pub(super) use catalog::help;
use catalog::{Entry, matches};
pub(super) use control::split;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Style,
};

pub(super) fn mode_command(cmd: &str) -> Option<Mode> {
    Mode::from_str(cmd.strip_prefix('/')?, false).ok()
}

#[derive(Default)]
pub(super) struct Commands {
    pub live: TextArea<'static>,
    pub selected: usize,
    pub suggest: bool,
    pub check: Option<String>,
    pub next: suggest::Suggestion,
}
impl Commands {
    pub fn live(&self) -> &str {
        &self.live.lines()[0]
    }
    fn mode_draft(&self) -> bool {
        mode_command(split(self.live()).0).is_some()
    }
    pub fn set_live(&mut self, text: &str) {
        self.live = editor(text);
        self.live.set_style(Style::new().fg(MINT).bold());
        self.selected = 0;
    }
    pub fn clear_next(&mut self) {
        self.next = Default::default();
    }
}
impl Ui {
    fn send_post(&self, arg: &str) -> Result<()> {
        let swarm = self.swarm().context("No active swarm")?;
        let (to, body) = match arg.trim().strip_prefix('@') {
            Some(addressed) => {
                let (name, text) = addressed
                    .split_once(char::is_whitespace)
                    .context("Use /post @name message")?;
                (if name == "all" { None } else { Some(name) }, text)
            }
            None => (None, arg),
        };
        if let Some(name) = to {
            ensure!(
                name == "lead" || self.members.contains_key(name),
                "Unknown swarm member {name} · try @lead"
            )
        }
        swarm.post(to, body.trim())
    }
    pub(super) fn shells(&self) -> impl Iterator<Item = (&str, &tools::ShellControl)> {
        let user = self.user_shell.as_ref().and_then(shell::Running::control);
        user.map(|shell| ("you", shell))
            .into_iter()
            .chain(self.members.iter().filter_map(|(name, member)| {
                let shell = member.shell()?;
                Some((name.as_str(), shell))
            }))
    }
    fn shell_for(&self, name: &str) -> Result<(&str, &tools::ShellControl)> {
        if !name.is_empty() {
            return self
                .shells()
                .find(|(n, _)| *n == name)
                .with_context(|| format!("No running bash command for {name}"));
        }
        let mut shells = self.shells();
        let shell = shells.next().context("No running bash command")?;
        ensure!(
            shells.next().is_none(),
            "Use /kill name · {}",
            self.shells()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
                .join(" ")
        );
        Ok(shell)
    }
    fn adjust_bash(&self, cmd: &str, arg: &str) -> Result<String> {
        if cmd == "/logs" {
            let jobs = &self.session.jobs;
            if matches!(arg, "on" | "off") {
                jobs.retain_logs(arg == "on");
                return Ok(format!("Shell log retention {arg}"));
            }
            let (id, query) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
            let query = query.trim_start();
            if let Some(n) = query
                .strip_prefix("offset")
                .and_then(|rest| rest.strip_prefix(char::is_whitespace))
            {
                let bytes = n.trim().parse().context("Use /logs #ID offset BYTES")?;
                return jobs.log(id, "", bytes);
            }
            return jobs.log(id, query, 0);
        }
        if cmd == "/jobs" {
            return self.session.jobs.status(arg);
        }
        if cmd == "/background" {
            ensure!(arg.is_empty(), "Use /background for the lead");
            ensure!(
                self.session.jobs.running() < 16,
                "Background job table full"
            );
            self.shell_for("lead")?.1.background()?;
            return Ok("Moving lead command to background · /jobs".into());
        }
        if cmd == "/bg" {
            let id = self
                .session
                .jobs
                .start(self.settings.workspace.clone(), arg, 0)?;
            let scope = self.shell_scope();
            return Ok(format!("Background {id} · {scope} · shared · /jobs {id}"));
        }
        if cmd == "/kill" {
            if arg.starts_with('#') {
                self.session.jobs.stop(arg)?;
                return Ok(format!("Stopping {arg}"));
            }
            let (name, shell) = self.shell_for(arg)?;
            ensure!(shell.cancel(), "Command already stopped");
            if name == "you" {
                return Ok("Stopping your command".into());
            }
            return Ok(format!("Stopping {name}'s command · agent continues"));
        }
        match arg.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => (),
            ["default" | "off"] => self.settings.workspace.set_bash_timeout(None)?,
            [s] => self.settings.workspace.set_bash_timeout(Some(
                s.parse()
                    .context("Use /timeout SECONDS or /timeout NAME SECONDS")?,
            ))?,
            [name, s] => {
                let shell = if name.starts_with('#') {
                    self.session.jobs.control(name)?
                } else {
                    self.shell_for(name)?.1.clone()
                };
                if *s == "off" {
                    shell.clear_timeout()?;
                } else {
                    shell.set_remaining(
                        s.parse()
                            .context("Use /timeout NAME SECONDS or /timeout NAME off")?,
                    )?;
                }
                return Ok(format!("{name} · {}", shell.countdown()));
            }
            _ => bail!("Use /timeout [NAME] SECONDS|off or /timeout default"),
        }
        let mut info = format!(
            "New commands · {}",
            self.settings.workspace.bash_timeout_label()
        );
        for (name, shell) in self.shells() {
            info.push_str(&format!(" · {name} {}", shell.countdown()));
        }
        Ok(info)
    }
    pub(super) fn bash_command(&mut self, cmd: &str, arg: &str) {
        let msg = self.adjust_bash(cmd, arg).unwrap_or_else(|e| e.to_string());
        self.note(&msg, GOLD);
        self.hint = short(&msg, 100);
    }
    pub fn command_text(&self) -> &str {
        if !self.commands.live().is_empty() {
            self.commands.live()
        } else if self.panel == Panel::None && !self.busy() && self.edit.lines().len() == 1 {
            &self.edit.lines()[0]
        } else {
            ""
        }
    }
    /// A recalled or pasted command in a busy composer is a message.
    /// Match exact names only, never picker suggestions or absolute paths.
    pub(super) fn literal_command(&self) -> Option<&str> {
        let name = self
            .edit
            .lines()
            .iter()
            .flat_map(|s| s.split_whitespace())
            .next()?;
        (name.starts_with('/') && catalog::known(name)).then_some(name)
    }
    pub fn entries(&self) -> Vec<Entry> {
        if self.commands.mode_draft() {
            return vec![];
        }
        let mut entries = matches(self.command_text(), !self.commands.live().is_empty());
        if !self.busy() {
            entries.retain(|(cmd, _)| {
                !matches!(*cmd, "/stop" | "/retry")
                    && (*cmd != "/kill"
                        || self.user_shell.is_some()
                        || self.session.jobs.running() > 0)
            })
        }
        if self.swarm().is_none() {
            entries.retain(|(cmd, _)| *cmd != "/post")
        }
        entries
    }
    /// The live line is literal, so restore it like history. Never execute a
    /// mode automatically, consume a waiting prompt or replace a second draft.
    pub(super) fn restore_mode_draft(&mut self) {
        if !self.busy() && self.edit.is_empty() && self.commands.mode_draft() {
            self.edit = self.pastes.recall(self.commands.live());
            self.commands.set_live("");
            self.can_restore = false;
            self.history.reset();
        }
    }
    pub(super) fn can_start_live_command(&self) -> bool {
        self.busy()
            && self.commands.live().is_empty()
            && (self.panel != Panel::None || self.edit.is_empty())
            && (self.panel != Panel::Question || self.approving())
    }

    /// Consume picker navigation before the text editor or a waiting permission.
    pub fn command_key(&mut self, k: KeyEvent) -> bool {
        // The run can end between the slash and the last letter of a mode.
        self.restore_mode_draft();
        let code = k.code;
        if code == K::Char('/') && self.can_start_live_command() {
            self.commands.set_live("/");
            return true;
        }
        let live = !self.commands.live().is_empty();
        let entries = self.entries();
        if !entries.is_empty() {
            let n = entries.len();
            let selected = self.commands.selected.min(n - 1);
            let choose = match code {
                K::Down => {
                    self.commands.selected = (selected + 1) % n;
                    return true;
                }
                K::Up => {
                    self.commands.selected = (selected + n - 1) % n;
                    return true;
                }
                K::Tab => Some(selected),
                K::Char(c @ '1'..='4') => Some(selected / 4 * 4 + (c as usize - '1' as usize)),
                K::Enter
                    if entries[selected].0 != self.command_text()
                        && (selected != 0 || self.command_text() != "/") =>
                {
                    Some(selected)
                }
                _ => None,
            };
            if let Some(i) = choose
                && let Some((cmd, _)) = entries.get(i)
            {
                self.commands.selected = 0;
                if live {
                    self.commands.set_live(cmd)
                } else {
                    self.edit = editor(cmd)
                }
                return true;
            }
        }
        self.commands.selected = 0;
        if live {
            self.composed = Some(Instant::now());
            match code {
                K::Esc => self.commands.set_live(""),
                K::Enter if self.commands.mode_draft() => (),
                K::Enter => {
                    let cmd = self.commands.live().to_owned();
                    self.commands.set_live("");
                    self.live_submit(&cmd)
                }
                K::Tab | K::BackTab => (),
                _ => {
                    self.commands.live.input(k);
                }
            }
            return true;
        }
        false
    }
}
pub(super) fn picker(f: &mut Frame, ui: &Ui, area: Rect) -> bool {
    let entries = ui.entries();
    let live = !ui.commands.live().is_empty();
    if entries.is_empty() && !live {
        return false;
    }
    if ui.commands.live().starts_with("/post ") {
        let [body, keys] = Layout::vertical([Min(1), Length(1)]).areas(area);
        let [prefix, editor] = Layout::horizontal([Length(3), Min(1)]).areas(body);
        f.render_widget(" › ".fg(MINT), prefix);
        f.render_widget(&ui.commands.live, editor);
        let hint = if !ui.hint.is_empty() {
            ui.hint.as_str()
        } else if ui.swarm().is_none() {
            " Swarm ended · Esc back"
        } else {
            " @name or all · Enter send · Esc"
        };
        f.render_widget(hint.fg(GOLD), keys);
        return true;
    }
    let [prompt, menu] = Layout::vertical([Length(1), Min(0)]).areas(area);
    let [prefix, field] = Layout::horizontal([Length(3), Min(1)]).areas(prompt);
    f.render_widget(" › ".fg(MINT).bold(), prefix);
    if live {
        f.render_widget(&ui.commands.live, field)
    } else {
        f.render_widget(&ui.edit, field)
    }
    if ui.commands.mode_draft() {
        let hint = if ui.edit.is_empty() {
            " Enter when idle · Tab can't queue a mode · Esc discard"
        } else {
            " Another draft is open · Esc back to keep it"
        };
        f.render_widget(hint.fg(GOLD), menu);
        return true;
    }
    if entries.is_empty() && !ui.hint.is_empty() {
        f.render_widget(format!(" {}", ui.hint).fg(GOLD), menu);
        return true;
    }
    let selected = ui.commands.selected.min(entries.len().saturating_sub(1));
    let start = selected / 4 * 4;
    let rows = entries
        .iter()
        .skip(start)
        .take(4)
        .enumerate()
        .map(|(i, (cmd, desc))| {
            let style = if start + i == selected {
                Style::new().fg(Color::Black).bg(MINT).bold()
            } else {
                Style::new().fg(MUTED)
            };
            Line::from(format!(" {} {cmd:<12} {desc}", i + 1)).style(style)
        })
        .collect::<Vec<_>>();
    f.render_widget(ratatui::widgets::Paragraph::new(rows), menu);
    true
}

#[cfg(test)]
mod tests;
