use super::*;
use anyhow::Context;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Style,
};
use tokio::sync::watch;

type Entry = (&'static str, &'static str);
const ALWAYS: &[Entry] = &[
    ("/ask", "Confirm changes"),
    ("/auto", "Allow file changes"),
    ("/yolo", "Allow Bash without approval"),
    ("/read", "Inspect only"),
    ("/agents", "Browse workers"),
    ("/board", "Swarm posts"),
    ("/post", "Message the swarm"),
    ("/stop", "Stop this turn"),
    ("/timeout", "Bash limits or timer"),
    ("/kill", "Stop a bash command"),
    ("/bg", "Run background Bash and share its result"),
    ("/queue", "Inspect, pause, edit or remove waiting turns"),
    ("/logs", "Retain or search output · on/off/#ID query"),
    ("/jobs", "List background shells or inspect #ID"),
    ("/retry", "Restart one model request"),
    ("/todo", "Task progress"),
    ("/effort", "Model reasoning level"),
    ("/limits", "See token limits"),
    ("/tokens", "Set output token cap"),
    ("/thinking", "Toggle thoughts"),
    ("/copy", "Copy last answer"),
    ("/select", "Select output to copy"),
    ("/help", "Commands and keys"),
];
const IDLE: &[Entry] = &[
    (
        "/fork",
        "Branch this conversation · optional --worktree NAME",
    ),
    ("/scope", "Preview repository instructions and Git scope"),
    ("/changes", "Show last turn diff"),
    ("/review", "Review last turn read-only"),
    ("/compact", "Shorten history locally · undo to restore"),
    ("/context", "Project instructions · full or default"),
    ("/plan", "Inspect and plan"),
    ("/goal", "Run to verification"),
    ("/swarm", "Coordinate workers"),
    ("/persistent", "Review and continue"),
    ("/chat", "Ordinary chat"),
    ("/model", "Switch models"),
    ("/models", "Refresh HTTP catalog"),
    ("/sandbox", "Bash isolation and file grants"),
    ("/attach", "Attach image path"),
    ("/detach", "Remove image"),
    ("/vision", "Image support"),
    ("/history", "Search prompts"),
    ("/paste", "Paste locally"),
    ("/suggest", "Next prompt on/off"),
    ("/next", "Load next prompt"),
    ("/sessions", "Browse saved chats"),
    ("/resume", "Continue by ID"),
    ("/restart", "Reload current or latest"),
    ("/new", "New conversation"),
    ("/clear", "Clear session"),
    ("/access", "Set permissions"),
    ("/quit", "Exit"),
];

fn matches(query: &str, live: bool) -> Vec<Entry> {
    if !query.starts_with('/') || query.len() > 22 || query.contains(char::is_whitespace) {
        return vec![];
    }
    let mut found = vec![];
    for &(cmd, desc) in ALWAYS.iter().chain(IDLE.iter().filter(|_| !live)) {
        let score = if cmd == query {
            0
        } else if cmd.starts_with(query) {
            1
        } else if query.len() >= 4 {
            let distance = strsim::damerau_levenshtein(query, cmd);
            if distance > 2 {
                continue;
            }
            distance + 1
        } else {
            continue;
        };
        found.push((score, (cmd, desc)));
    }
    found.sort_by_key(|p| p.0);
    found.into_iter().map(|(_, e)| e).collect()
}

#[derive(Default)]
pub(super) struct Commands {
    pub live: TextArea<'static>,
    pub selected: usize,
    pub control: Option<watch::Sender<Access>>,
    pub model: Option<watch::Sender<Choice>>,
    pub lead: Option<LeadInput>,
    pub swarm: Option<SwarmInput>,
    pub suggest: bool,
    pub next: String,
    pub task: Option<JoinHandle<Result<String>>>,
}
impl Commands {
    pub fn live(&self) -> &str {
        &self.live.lines()[0]
    }
    pub fn set_live(&mut self, text: &str) {
        self.live = editor(text);
        self.live.set_style(Style::new().fg(MINT).bold());
        self.selected = 0;
    }
    pub fn clear_next(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort()
        }
        self.next.clear();
    }
}
impl Ui {
    pub(super) fn suggest(&mut self) {
        self.commands.clear_next();
        if !self.commands.suggest || self.last_answer.is_empty() {
            return;
        }
        let Some(c) = &self.choice else { return };
        let mut choice = c.clone();
        choice.endpoint.max_tokens = choice.endpoint.max_tokens.min(160);
        let model = (self.model_for)(&choice);
        let last = short(&self.last_answer, 1800);
        let prompt = short(&self.last_prompt, 600);
        self.commands.task = Some(tokio::spawn(async move {
            let mut d = sdk::Driver::new(
                model,
                "Suggest a natural, useful next user prompt. Reply with one short sentence only, no formatting or slash commands. Do not perform the task.",
            );
            d.user(format!("Previous user request: {prompt}\nAnswer: {last}"))?;
            let reply = d.step().await?;
            let s = clean(&reply.text).trim().trim_matches('"').to_owned();
            ensure!(
                !s.is_empty() && !s.starts_with(['/', '!']) && !s.contains('\n') && s.len() <= 512,
                "no usable suggestion"
            );
            Ok(s)
        }))
    }
    pub fn accept_suggestion(&mut self) {
        if self.commands.next.is_empty() {
            self.hint = "No suggestion yet · /suggest on".into()
        } else {
            self.edit = editor(&std::mem::take(&mut self.commands.next))
        }
    }
    pub(super) fn set_access(&mut self, access: Access) {
        if self.busy() && self.active == Mode::Plan {
            self.hint = "Plan remains read-only".into();
            return;
        }
        self.settings.access = access;
        if let Some(tx) = &self.commands.control {
            tx.send_if_modified(|a| {
                let changed = *a != access;
                *a = access;
                changed
            });
        }
        if !self.busy() && self.mode == Mode::Plan {
            self.mode = Mode::Chat
        }
    }
    pub(super) fn prune_prompts(&mut self) {
        let stale = self.inputs.front().is_some_and(|p| p.answer.is_closed());
        self.inputs.retain(|p| !p.answer.is_closed());
        if stale {
            self.next_question()
        }
    }
    fn send_post(&self, arg: &str) -> Result<()> {
        let swarm = self.commands.swarm.as_ref().context("No active swarm")?;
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
                name == "lead" || self.members.get(name).is_some_and(|m| !m.done),
                "{name} is idle · try @lead"
            )
        }
        swarm.post(to, body.trim())
    }
    pub(super) fn shells(&self) -> impl Iterator<Item = (&str, &tools::ShellControl)> {
        let user = self.user_shell.as_ref().and_then(shell::Running::control);
        user.map(|shell| ("you", shell))
            .into_iter()
            .chain(self.members.iter().filter_map(|(name, member)| {
                let shell = member.shell.as_ref().filter(|s| s.active())?;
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
            let (id, query) = arg.split_once(' ').unwrap_or((arg, ""));
            if let Some(n) = query.strip_prefix("offset ") {
                return jobs.log(id, "", n.parse()?);
            }
            return jobs.log(id, query, 0);
        }
        if cmd == "/jobs" {
            return self.session.jobs.status(arg);
        }
        if cmd == "/bg" {
            let ws = &self.settings.workspace;
            let id = self
                .session
                .jobs
                .start(ws.clone(), arg, ws.bash_limits().0 as usize)?;
            let scope = if ws.shell_sandbox() {
                "sandbox"
            } else {
                "host"
            };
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
            ["default"] => self.settings.workspace.set_bash_timeout(None)?,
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
                let seconds = s.parse().context("Use /timeout NAME SECONDS")?;
                shell.set_remaining(seconds)?;
                return Ok(format!("{name} · {seconds}s left"));
            }
            _ => bail!("Use /timeout [NAME] SECONDS or /timeout default"),
        }
        let (default, max) = self.settings.workspace.bash_limits();
        let mut info = format!("New commands · {default}s default · {max}s max");
        for (name, shell) in self.shells() {
            info.push_str(&format!(" · {name} {}s left", shell.remaining_seconds()));
        }
        Ok(info)
    }
    pub(super) fn bash_command(&mut self, cmd: &str, arg: &str) {
        let msg = self.adjust_bash(cmd, arg).unwrap_or_else(|e| e.to_string());
        self.note(&msg, GOLD);
        self.hint = short(&msg, 100);
    }
    pub(super) fn control_command(&mut self, cmd: &str, arg: &str, origin: input::Source) -> bool {
        match cmd {
            "/queue" => self.queue_command(arg, origin),
            "/limits" | "/effort" | "/tokens" => self.model_command(cmd, arg),
            "/bg" => self.bash_command(cmd, &origin.text(&self.pastes, arg)),
            "/timeout" | "/kill" | "/jobs" | "/logs" => self.bash_command(cmd, arg),
            _ => return false,
        }
        true
    }
    fn live_submit(&mut self, cmd: &str) {
        let s = cmd.trim();
        let (name, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
        if self.control_command(name, arg.trim(), input::Source::Literal) {
            return;
        }
        match s {
            "/auto" | "/yolo" | "/ask" | "/read" => {
                self.set_access(Access::from_str(&cmd.trim()[1..], true).unwrap())
            }
            "/thinking" => self.thinking = !self.thinking,
            "/stop" => self.cancel(),
            _ if name == "/retry" => {
                self.hint = self
                    .retry_model(arg.trim())
                    .unwrap_or_else(|e| e.to_string());
            }
            "/post" => self.commands.set_live("/post "),
            s if s.starts_with("/post ") => {
                if let Err(e) = self.send_post(&s[6..]) {
                    self.commands.set_live(cmd);
                    self.hint = e.to_string()
                }
            }
            s if s == "/copy" || s.starts_with("/copy ") => {
                if let Err(e) = self.copy(s[5..].trim()) {
                    self.hint = e.to_string()
                }
            }
            _ if !self.inputs.is_empty() => self.hint = "Answer the question first".into(),
            "/select" => self.select_output(),
            "/agents" => self.open(Panel::Agents),
            "/board" | "/swarm board" => self.open(Panel::Board),
            "/todo" => self.open(Panel::Todos),
            "/help" | "/" => self.open(Panel::Help),
            _ => self.hint = "During work use /auto /yolo /ask /read".into(),
        }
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
    pub fn entries(&self) -> Vec<Entry> {
        let mut entries = matches(self.command_text(), !self.commands.live().is_empty());
        if !self.busy() {
            entries.retain(|(cmd, _)| {
                !matches!(*cmd, "/stop" | "/retry")
                    && (*cmd != "/kill"
                        || self.user_shell.is_some()
                        || self.session.jobs.running() > 0)
            })
        }
        if self.commands.swarm.is_none() {
            entries.retain(|(cmd, _)| *cmd != "/post")
        }
        entries
    }
    pub(super) fn can_start_live_command(&self) -> bool {
        self.busy()
            && self.commands.live().is_empty()
            && (self.panel != Panel::None || self.edit.is_empty())
            && (self.panel != Panel::Question || self.inputs.front().is_some_and(|p| p.permission))
    }

    /// Consume picker navigation before the text editor or a waiting permission.
    pub fn command_key(&mut self, k: KeyEvent) -> bool {
        let code = k.code;
        if code == K::BackTab && (self.busy() || !self.inputs.is_empty()) {
            if !self.inputs.is_empty() {
                if self.panel == Panel::Question && self.commands.live().is_empty() {
                    let n = self.inputs[0].options.len().max(1);
                    self.index = (self.index + n - 1) % n;
                }
                return true;
            }
            let next = match self.settings.access {
                Access::Ask => Access::Write,
                Access::Write => Access::All,
                Access::All => Access::Read,
                Access::Read => Access::Ask,
            };
            self.set_access(next);
            return true;
        }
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
            match code {
                K::Esc => self.commands.set_live(""),
                K::Enter => {
                    let cmd = self.commands.live().to_owned();
                    self.commands.set_live("");
                    self.live_submit(&cmd)
                }
                K::Tab => (),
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
        } else if ui.commands.swarm.is_none() {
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
