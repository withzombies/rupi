use super::*;
use anyhow::Context;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Style,
};
use tokio::sync::{oneshot, watch};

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

// A request snapshots its settings before entering the HTTP queue. Replacing
// the choice leaves active streams and the endpoint's shared capacity intact.
struct LiveModel {
    choice: watch::Receiver<Choice>,
    updates: bridge::Channel,
}

#[async_trait::async_trait]
impl Model for LiveModel {
    async fn complete(&self, request: Request<'_>) -> Result<Reply> {
        if request.agent == "lead" {
            let bytes = request.system.len()
                + request
                    .tools
                    .iter()
                    .map(|t| t.name.len() + t.description.len() + t.schema.to_string().len())
                    .sum::<usize>();
            let _ = self.updates.send((
                "lead".into(),
                Update::Context(
                    context::estimate(request.messages),
                    (bytes as u64).div_ceil(4),
                ),
            ));
        }
        let mut options = request.options;
        loop {
            // The handle belongs to this attempt only. A late keypress must
            // never cancel the next request or replay an executed tool.
            let (tx, mut retry) = oneshot::channel();
            let _ = self.updates.send((
                request.agent.into(),
                Update::Inference(tokio::time::Instant::now(), tx),
            ));
            let model = {
                let choice = self.choice.borrow();
                choice.endpoint.model(&choice.id)
            };
            tokio::select! {
                biased;
                Ok(()) = &mut retry => (),
                result = model.complete(Request { options, ..request }) => {
                    // A restart accepted while polling a completed HTTP body
                    // must still discard that body's calls before dispatch.
                    retry.close();
                    if retry.try_recv().is_err() {
                        return result;
                    }
                }
            }
            options.prefer_direct = true;
            let _ = self.updates.send((
                request.agent.into(),
                Update::Note(format!(
                    "  ↻ {} · discarded partial reply, retrying",
                    request.agent
                )),
            ));
        }
    }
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
    pub fn start_model(&mut self, choice: &Choice, updates: bridge::Channel) -> Arc<dyn Model> {
        let (tx, rx) = watch::channel(choice.clone());
        self.model = Some(tx);
        Arc::new(LiveModel {
            choice: rx,
            updates,
        })
    }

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
        let mut endpoint = c.endpoint.clone();
        endpoint.max_tokens = endpoint.max_tokens.min(160);
        let model = endpoint.model(&c.id);
        let last = short(&self.last_answer, 1800);
        let prompt = short(&self.last_prompt, 600);
        self.commands.task = Some(tokio::spawn(async move {
            let mut d = sdk::Driver::new(
                Arc::new(model),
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
            let id = self.session.jobs.start(
                ws.clone(),
                &self.pastes.expand(arg),
                ws.bash_limits().0 as usize,
            )?;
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
            info.push_str(&format!(
                " · {name} {}s left",
                shell.remaining().as_millis().div_ceil(1000)
            ));
        }
        Ok(info)
    }
    pub(super) fn bash_command(&mut self, cmd: &str, arg: &str) {
        let msg = self.adjust_bash(cmd, arg).unwrap_or_else(|e| e.to_string());
        self.note(&msg, GOLD);
        self.hint = short(&msg, 100);
    }
    fn adjust_model(&mut self, cmd: &str, arg: &str) -> Result<String> {
        let choice = self.choice.as_mut().context("No model selected")?;
        let changed = !arg.is_empty() && cmd != "/limits";
        if changed {
            if cmd == "/effort" {
                choice.endpoint.effort = if arg.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(Effort::from_str(arg, true).map_err(|_| {
                        anyhow::anyhow!(
                            "Use /effort auto, default, none, low, medium, high, xhigh or max"
                        )
                    })?)
                };
            } else {
                let n = arg
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .context("Use /tokens followed by a positive number")?;
                choice.endpoint.set_max_tokens(n);
                choice.cap_output();
            }
            if let Some(entry) = self
                .list
                .models
                .iter_mut()
                .find(|m| m.label() == choice.label())
            {
                *entry = choice.clone();
            }
            if let Some(model) = &self.commands.model {
                model.send_replace(choice.clone());
            }
        }
        let info = if cmd == "/effort" {
            let level = choice
                .endpoint
                .reasoning_effort()
                .unwrap_or(Effort::Default)
                .label();
            if choice.endpoint.effort.is_none() {
                format!("Reasoning effort · auto ({level})")
            } else {
                format!("Reasoning effort · {level}")
            }
        } else {
            choice.limits()
        };
        Ok(if changed && self.busy() {
            format!("Next requests · {info}")
        } else {
            info
        })
    }
    pub(super) fn model_command(&mut self, cmd: &str, arg: &str) {
        let (message, color) = match self.adjust_model(cmd, arg) {
            Ok(s) => (s, MINT),
            Err(e) => (e.to_string(), GOLD),
        };
        self.note(&message, color);
        if self.busy() {
            self.hint = message;
        }
    }
    fn retry_model(&mut self, name: &str) -> Result<String> {
        let active = self
            .members
            .iter()
            .filter(|(_, m)| m.retry.as_ref().is_some_and(|tx| !tx.is_closed()))
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>();
        let target = if name.is_empty() {
            ensure!(!active.is_empty(), "No model request in progress");
            ensure!(active.len() == 1, "Use /retry name · {}", active.join(" "));
            &active[0]
        } else {
            name
        };
        let tx = self
            .members
            .get_mut(target)
            .and_then(|m| m.retry.take())
            .with_context(|| format!("No model request for {target}"))?;
        ensure!(tx.send(()).is_ok(), "{target}'s request already finished");
        Ok(format!("Retrying {target}"))
    }
    fn live_submit(&mut self, cmd: &str) {
        match cmd.trim() {
            "/auto" | "/yolo" | "/ask" | "/read" => {
                self.set_access(Access::from_str(&cmd.trim()[1..], true).unwrap())
            }
            "/thinking" => self.thinking = !self.thinking,
            "/stop" => self.cancel(),
            s if s.split_whitespace().next() == Some("/queue") => self.queue_command(&s[6..]),
            s if s.split_whitespace().next() == Some("/retry") => {
                self.hint = self
                    .retry_model(s["/retry".len()..].trim())
                    .unwrap_or_else(|e| e.to_string());
            }
            s if matches!(
                s.split_whitespace().next(),
                Some("/limits" | "/effort" | "/tokens")
            ) =>
            {
                let (cmd, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
                self.model_command(cmd, arg.trim())
            }
            s if matches!(
                s.split_whitespace().next(),
                Some("/timeout" | "/kill" | "/jobs" | "/bg" | "/logs")
            ) =>
            {
                let (cmd, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
                self.bash_command(cmd, arg.trim())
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
        if self.busy()
            && self.commands.live().is_empty()
            && code == K::Char('/')
            && (self.panel != Panel::None || self.edit.is_empty())
            && (self.panel != Panel::Question || self.inputs.front().is_some_and(|p| p.permission))
        {
            self.commands.set_live("/");
            self.commands.selected = 0;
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

#[test]
fn fuzzy_and_live() {
    assert_eq!(matches("/persistnt", false)[0].0, "/persistent");
    assert_eq!(matches("/yol", true)[0].0, "/yolo");
    assert!(matches("/persistent", true).is_empty());
    assert!(matches("/tmp/image.png", false).is_empty());
    assert!(matches("/plan do something", false).is_empty());
}

#[tokio::test]
async fn retry_targets_one_live_inference_and_ignores_stale_handles() {
    let mut ui = view::tests::ui();
    ui.job = Some(tokio::spawn(std::future::pending()));
    let now = tokio::time::Instant::now();
    let (lead, mut lead_rx) = oneshot::channel();
    let (peer, mut peer_rx) = oneshot::channel();
    ui.update("lead".into(), Update::Inference(now, lead));
    ui.update("peer".into(), Update::Inference(now, peer));
    ui.live_submit("/retry");
    assert!(ui.hint.contains("lead peer"));
    assert!(peer_rx.try_recv().is_err() && lead_rx.try_recv().is_err());
    ui.live_submit("/retry peer");
    assert!(peer_rx.try_recv().is_ok());
    ui.live_submit("/retry peer");
    assert!(ui.hint.contains("No model request"));
    lead_rx.close();
    ui.live_submit("/retry lead");
    assert!(ui.hint.contains("finished"));
    let (fresh, mut fresh_rx) = oneshot::channel();
    ui.update("lead".into(), Update::Inference(now, fresh));
    assert!(fresh_rx.try_recv().is_err());
    ui.live_submit("/retry");
    assert!(fresh_rx.try_recv().is_ok());
    ui.cancel();
}

#[test]
fn copy_buffer_excludes_discarded_text_but_keeps_the_previous_step() {
    let mut ui = view::tests::ui();
    let start = || Update::Inference(tokio::time::Instant::now(), oneshot::channel().0);
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::Text("Verified ✓\n".into(), false));
    ui.update("lead".into(), Update::Usage(Some(2), 12));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::Text("unfinished".into(), false));
    ui.update("lead".into(), start());
    ui.update("lead".into(), Update::Text("done".into(), false));
    assert_eq!(ui.partial_answer, "Verified ✓\ndone");
}

#[tokio::test]
async fn stop_discards_updates_queued_between_a_draw_and_the_stop_key() {
    let mut ui = view::tests::ui();
    let (tx, rx) = mpsc::unbounded_channel();
    ui.rx = rx;
    ui.job = Some(tokio::spawn(std::future::pending()));
    ui.last_answer = "previous".into();
    // Inference can complete while the terminal is waiting for keyboard
    // input. The journal will have marked this turn interrupted on stop.
    tx.send(("lead".into(), Update::Text("late text".into(), false)))
        .unwrap();
    tx.send((
        "lead".into(),
        Update::Finished(Session::default(), Ok("late answer".into())),
    ))
    .unwrap();
    ui.live_submit("/stop");
    while let Ok((who, update)) = ui.rx.try_recv() {
        ui.update(who, update);
    }
    assert!(tx.is_closed() && !ui.busy());
    assert_eq!(ui.last_answer, "previous");
    assert!(ui.partial_answer.is_empty());
}

#[cfg(test)]
pub(super) fn ui_with_model() -> Ui {
    let mut ui = view::tests::ui();
    let mut endpoint = Endpoint::new(Api::OpenAi, "http://127.0.0.1:1/v1", None).unwrap();
    endpoint.set_max_concurrency(2).unwrap();
    let choice = Choice {
        vision: None,
        provider: "local".into(),
        id: "test".into(),
        loaded: true,
        endpoint,
        context: Some(8192),
        input_limit: None,
        output_limit: Some(3072),
    };
    ui.choice = Some(choice.clone());
    ui.list.models.push(choice);
    ui
}

#[tokio::test]
async fn saved_board_ignores_reused_names_in_later_turns() {
    let mut ui = ui_with_model();
    ui.start("first team", Mode::Swarm);
    ui.update("dev".into(), Update::Start("implement".into()));
    ui.update(
        "dev".into(),
        Update::Post(Post {
            from: "dev".into(),
            to: Some("lead".into()),
            message: "build passed".into(),
        }),
    );
    ui.open(Panel::Board);
    ui.board_key(K::Char('o'));
    assert!(ui.panel == Panel::Agents);
    assert_eq!(ui.members.keys().nth(ui.index).unwrap(), "dev");
    ui.cancel();

    ui.start("unrelated task", Mode::Chat);
    ui.update("dev".into(), Update::Start("different assignment".into()));
    ui.open(Panel::Board);
    let text = view::tests::render(&mut ui, 40, 22);
    assert!(
        text.contains("build passed") && !text.contains("dev  working"),
        "{text}"
    );
    ui.board_key(K::Char('o'));
    assert!(ui.panel == Panel::Board);
    assert!(view::tests::render(&mut ui, 40, 22).contains("build passed"));
    for key in [K::Char('1'), K::Down, K::Enter] {
        ui.board_key(key);
    }
    assert!(ui.panel == Panel::Board);
    let text = view::tests::render(&mut ui, 40, 22);
    assert!(
        text.contains("·  dev") && text.contains("build passed"),
        "{text}"
    );
    ui.cancel();

    ui.start("new team", Mode::Swarm);
    ui.update("dev".into(), Update::Start("new assignment".into()));
    ui.open(Panel::Board);
    let text = view::tests::render(&mut ui, 40, 22);
    assert!(
        text.contains("dev  working") && !text.contains("build passed"),
        "{text}"
    );
    ui.cancel();
}

#[tokio::test]
async fn live_model_controls_keep_the_swarm_and_cap_the_request_size() {
    let mut ui = ui_with_model();
    ui.start("work together", Mode::Swarm);
    let job = ui.job.as_ref().unwrap().id();
    for command in ["/effort", "/tokens", "/limits"] {
        ui.commands.set_live(command);
        assert!(
            ui.entries().iter().any(|(name, _)| *name == command),
            "missing {command}"
        );
    }
    ui.commands.set_live("");
    ui.live_submit("/effort none");
    ui.live_submit("/tokens 8192");
    ui.live_submit("/limits");
    assert!(ui.hint.contains("3072"), "{}", ui.hint);
    assert_eq!(
        ui.choice.as_ref().unwrap().endpoint.effort,
        Some(Effort::None)
    );
    ui.live_submit("/effort bad");
    ui.live_submit("/tokens 0");
    let endpoint = &ui.list.models[0].endpoint;
    assert_eq!(endpoint.max_tokens, 3072);
    assert_eq!(endpoint.effort, Some(Effort::None));
    assert_eq!(endpoint.max_concurrency(), Some(2));
    let active = ui.commands.model.as_ref().unwrap().borrow().clone();
    assert_eq!(active.endpoint.max_tokens, 3072);
    assert_eq!(active.endpoint.effort, Some(Effort::None));
    assert_eq!(job, ui.job.as_ref().unwrap().id());
    ui.live_submit("/effort auto");
    assert!(ui.choice.as_ref().unwrap().endpoint.effort.is_none());
    assert!(ui.list.models[0].endpoint.effort.is_none());
    assert!(
        ui.commands
            .model
            .as_ref()
            .unwrap()
            .borrow()
            .endpoint
            .effort
            .is_none()
    );
    assert!(ui.hint.contains("auto"));
    ui.cancel();
    ui.submit("/effort default");
    assert_eq!(ui.list.models[0].endpoint.effort, Some(Effort::Default));
}

#[tokio::test]
async fn live_bash_controls_target_one_worker_and_keep_the_others_running() {
    use serde_json::json;
    struct TwoBuilds;
    #[async_trait::async_trait]
    impl Model for TwoBuilds {
        async fn complete(&self, request: Request<'_>) -> Result<Reply> {
            if let Some(Message::Results(results)) = request.messages.last() {
                return Ok(Reply {
                    text: results[0].content.clone(),
                    ..Default::default()
                });
            }
            let (name, args) = if request.agent == "lead" {
                (
                    "subagent",
                    json!({"tasks":[{"name":"a","task":"first"},{"name":"b","task":"second"}]}),
                )
            } else {
                (
                    "bash",
                    json!({"command":"echo linking; sleep 30", "timeout": 20}),
                )
            };
            Ok(Reply {
                calls: vec![Call {
                    name: name.into(),
                    id: "call".into(),
                    args,
                }],
                ..Default::default()
            })
        }
    }

    let mut ui = view::tests::ui();
    let tmp = tempfile::tempdir().unwrap();
    ui.settings.workspace = Workspace::new(tmp.path()).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut agent = Agent::new(Arc::new(TwoBuilds), ui.settings.workspace.clone());
    agent.access = Access::All;
    agent.observer = Arc::new(Bridge(tx, tmp.path().to_owned(), Default::default()));
    let job = tokio::spawn(async move {
        agent
            .run(&mut Session::default(), "build", Mode::Chat)
            .await
    });
    ui.job = Some(tokio::spawn(std::future::pending()));
    tokio::time::timeout(Duration::from_secs(6), async {
        while ui.shells().count() < 2 {
            let (who, update) = rx.recv().await.unwrap();
            ui.update(who, update);
        }
        while !ui.shells().all(|(_, c)| c.recent().contains("linking")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let screen = view::tests::render(&mut ui, 40, 5);
    assert!(
        screen.contains("linking") && screen.contains("left"),
        "{screen}"
    );
    ui.live_submit("/kill");
    assert!(ui.hint.contains("name"));
    assert_eq!(ui.shells().count(), 2);
    ui.live_submit("/timeout 50");
    assert_eq!(ui.settings.workspace.bash_limits(), (50, 50));
    ui.live_submit("/timeout b 200");
    assert!(
        ui.members["b"]
            .shell
            .as_ref()
            .unwrap()
            .remaining()
            .as_secs()
            > 190
    );
    let a = ui.members["a"].shell.clone().unwrap();
    assert!(a.remaining().as_secs() < 21);
    ui.live_submit("/kill a");
    assert!(!a.active());
    assert!(a.set_remaining(60).is_err());
    assert_eq!(ui.shells().count(), 1);
    ui.live_submit("/timeout b 1");
    let report = tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        report.contains("stopped by user") && report.contains("timed out"),
        "{report}"
    );
    assert_eq!(ui.shells().count(), 0);
    ui.live_submit("/timeout default");
    assert_eq!(ui.settings.workspace.bash_limits(), (120, 600));
    ui.cancel();
}

#[tokio::test]
async fn kill_before_background_task_first_poll() -> Result<()> {
    let mut ui = ui_with_model();
    let dir = tempfile::tempdir()?;
    ui.settings.workspace = Workspace::new(dir.path())?;
    ui.adjust_bash("/bg", "touch unwanted")?;
    ui.adjust_bash("/kill", "#1")?;
    tokio::time::timeout(Duration::from_secs(2), async {
        while ui.session.jobs.running() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(!dir.path().join("unwanted").exists());
    assert!(ui.session.jobs.status("#1")?.contains("stopped"));
    assert_eq!(ui.session.jobs.notifications().len(), 1);
    Ok(())
}
