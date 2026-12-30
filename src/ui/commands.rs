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
    ("/yolo", "Allow sandboxed Bash too"),
    ("/read", "Inspect only"),
    ("/agents", "Browse workers"),
    ("/board", "Swarm posts"),
    ("/post", "Message the swarm"),
    ("/stop", "Stop this turn"),
    ("/todo", "Task progress"),
    ("/thinking", "Toggle thoughts"),
    ("/copy", "Copy last answer"),
    ("/select", "Select output to copy"),
    ("/help", "Commands and keys"),
];
const IDLE: &[Entry] = &[
    ("/plan", "Inspect and plan"),
    ("/goal", "Run to verification"),
    ("/swarm", "Coordinate workers"),
    ("/persistent", "Review and continue"),
    ("/chat", "Ordinary chat"),
    ("/model", "Switch models"),
    ("/models", "Refresh HTTP catalog"),
    ("/sandbox", "Directory grants"),
    ("/attach", "Attach image path"),
    ("/detach", "Remove image"),
    ("/vision", "Image support"),
    ("/effort", "Model reasoning level"),
    ("/limits", "See token limits"),
    ("/tokens", "Set output token cap"),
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
    pub live: String,
    pub selected: usize,
    pub control: Option<watch::Sender<Access>>,
    pub swarm: Option<SwarmInput>,
    pub suggest: bool,
    pub next: String,
    pub task: Option<JoinHandle<Result<String>>>,
}
impl Commands {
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
                !s.is_empty() && !s.starts_with('/') && !s.contains('\n') && s.len() <= 512,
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
    fn live_submit(&mut self, cmd: &str) {
        match cmd.trim() {
            "/auto" | "/yolo" | "/ask" | "/read" => {
                self.set_access(Access::from_str(&cmd.trim()[1..], true).unwrap())
            }
            "/thinking" => self.thinking = !self.thinking,
            "/stop" => self.cancel(),
            "/post" => self.commands.live = "/post ".into(),
            s if s.starts_with("/post ") => {
                if let Err(e) = self.send_post(&s[6..]) {
                    self.commands.live = cmd.to_owned();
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
        if !self.commands.live.is_empty() {
            &self.commands.live
        } else if self.panel == Panel::None && !self.busy() && self.edit.lines().len() == 1 {
            &self.edit.lines()[0]
        } else {
            ""
        }
    }
    pub fn entries(&self) -> Vec<Entry> {
        let mut entries = matches(self.command_text(), !self.commands.live.is_empty());
        if !self.busy() {
            entries.retain(|(cmd, _)| *cmd != "/stop")
        }
        if self.commands.swarm.is_none() {
            entries.retain(|(cmd, _)| *cmd != "/post")
        }
        entries
    }
    /// Consume picker navigation before the text editor or a waiting permission.
    pub fn command_key(&mut self, k: KeyEvent) -> bool {
        let code = k.code;
        if self.busy() && code == K::BackTab {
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
            && self.commands.live.is_empty()
            && code == K::Char('/')
            && (self.panel != Panel::Question || self.inputs.front().is_some_and(|p| p.permission))
        {
            self.commands.live = "/".into();
            self.commands.selected = 0;
            return true;
        }
        let live = !self.commands.live.is_empty();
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
                    self.commands.live = cmd.to_string()
                } else {
                    self.edit = editor(cmd)
                }
                return true;
            }
        }
        self.commands.selected = 0;
        if live {
            match code {
                K::Esc => self.commands.live.clear(),
                K::Enter => {
                    let cmd = std::mem::take(&mut self.commands.live);
                    self.live_submit(&cmd)
                }
                K::Backspace => {
                    self.commands.live.pop();
                }
                K::Char(c) if !k.modifiers.contains(Mod::CONTROL) => self.commands.live.push(c),
                _ => (),
            }
            return true;
        }
        false
    }
}
pub(super) fn picker(f: &mut Frame, ui: &Ui, area: Rect) -> bool {
    let entries = ui.entries();
    let live = !ui.commands.live.is_empty();
    if entries.is_empty() && !live {
        return false;
    }
    if ui.commands.live.starts_with("/post ") {
        use ratatui::widgets::{Paragraph, Wrap};
        let [body, keys] = Layout::vertical([Min(1), Length(1)]).areas(area);
        let text = Paragraph::new(format!(" › {}▏", ui.commands.live))
            .fg(MINT)
            .wrap(Wrap { trim: false });
        let scroll = text
            .line_count(body.width.max(1))
            .saturating_sub(body.height as usize);
        f.render_widget(text.scroll((scroll as u16, 0)), body);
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
        f.render_widget(format!("{}▏", ui.commands.live).fg(MINT).bold(), field)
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
