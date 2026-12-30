mod board;
mod bridge;
mod changes;
mod clipboard;
mod commands;
mod completion;
mod compose;
mod context;
mod driver;
pub(super) use driver::run;
mod fork;
mod inline;
mod input;
mod member;
use member::{End, Member, Meter, Phase};
mod model;
mod navigation;
use navigation::{Bookmark, Panel, Scroll};
mod paste;
mod plan;
mod question;
use question::Prompt;
mod queue;
mod resume;
mod selection;
mod shell;
mod suggest;
mod task;
use task::Task;
#[cfg(test)]
mod testing;
mod transcript;
mod turn;
use turn::Turn;
mod updates;
mod view;
use super::*;
use bridge::{Bridge, Update};
use crossterm::event::{self, KeyCode as K, KeyEvent, KeyModifiers as Mod};
use input::{History, editor};
use ratatui::{
    style::{Color, Stylize},
    text::Line,
};
use ratatui_textarea::TextArea;
use rupi::discovery::Choice;
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use view::{GOLD, LILAC, MINT, MUTED, Screen};

use crate::activity::short;
type ModelFactory = Arc<dyn Fn(&Choice) -> Arc<dyn Model> + Send + Sync>;

struct Ui {
    model_for: ModelFactory,
    commands: commands::Commands,
    changes: String,
    plan: plan::PlanPrompt,
    last_prompt: String,
    images: Vec<Image>,
    import: Option<compose::Import>,
    clipboard: Box<dyn clipboard::Clipboard>,
    last_answer: String,
    partial_answer: String,
    partial_start: usize,
    last_error: String,
    selection: Option<selection::Selection>,
    scrollback: selection::Scrollback,
    check_model: bool,
    settings: Settings,
    default_mode: Mode,
    choice: Option<Choice>,
    list: Catalog,
    session: Session,
    context: context::Context,
    journal: Option<sessions::Journal>,
    saved_sessions: Vec<sessions::Entry>,
    edit: TextArea<'static>,
    queue: queue::TurnQueue,
    user_shell: Option<shell::Running>,
    staged: shell::Staged,
    history: History,
    history_loaded: bool,
    pastes: paste::Pastes,
    can_restore: bool,
    pasted_during_run: bool,
    panel: Panel,
    index: usize,
    scroll: Scroll,
    query: String,
    answer: TextArea<'static>,
    inputs: VecDeque<Prompt>,
    return_panel: Bookmark,
    thinking: bool,
    members: BTreeMap<String, Member>,
    board: board::Board,
    pending: Vec<Line<'static>>,
    meter: Meter,
    run: Option<turn::Running>,
    hint: String,
}
impl Ui {
    fn new(
        settings: Settings,
        mode: Mode,
        choice: Option<Choice>,
        mut list: Catalog,
        thinking: bool,
        clipboard: Box<dyn clipboard::Clipboard>,
    ) -> Self {
        if let Some(selected) = &choice {
            model::remember(&mut list, selected);
        }
        Self {
            model_for: Arc::new(|c| Arc::new(c.endpoint.model(&c.id))),
            commands: Default::default(),
            changes: String::new(),
            plan: Default::default(),
            last_prompt: String::new(),
            images: vec![],
            import: None,
            clipboard,
            last_answer: String::new(),
            partial_answer: String::new(),
            partial_start: 0,
            last_error: String::new(),
            selection: None,
            scrollback: Default::default(),
            check_model: false,
            settings,
            default_mode: mode,
            choice,
            list,
            session: Session::default(),
            context: Default::default(),
            journal: None,
            saved_sessions: vec![],
            edit: editor(""),
            queue: Default::default(),
            user_shell: None,
            staged: Default::default(),
            history: History::default(),
            history_loaded: false,
            pastes: Default::default(),
            can_restore: false,
            pasted_during_run: false,
            panel: Panel::None,
            index: 0,
            scroll: Default::default(),
            query: String::new(),
            answer: editor(""),
            inputs: VecDeque::new(),
            return_panel: Default::default(),
            thinking,
            members: BTreeMap::new(),
            board: Default::default(),
            pending: vec![],
            meter: Meter::default(),
            run: None,
            hint: String::new(),
        }
    }
    fn busy(&self) -> bool {
        self.run.is_some()
    }
    fn note(&mut self, text: impl Into<String>, color: Color) {
        self.pending.extend(
            clean(&text.into())
                .lines()
                .map(|s| Line::from(s.to_owned()).fg(color)),
        )
    }

    fn clear(&mut self) {
        if let Some(log) = &mut self.journal {
            log.reset();
        }
        self.changes.clear();
        self.plan = Default::default();
        self.last_prompt.clear();
        self.queue = Default::default();
        self.user_shell = None;
        self.staged = Default::default();
        self.images.clear();
        let draft = self.pastes.expand(&self.edit.lines().join("\n"));
        self.pastes = Default::default();
        self.edit = self.pastes.recall(&draft);
        self.history.reset();
        self.can_restore = false;
        self.commands.clear_next();
        self.last_answer.clear();
        self.partial_answer.clear();
        self.last_error.clear();
        self.scrollback = Default::default();
        self.settings.workspace.full_documents = false;
        self.session = Session::default();
        self.context = Default::default();
        self.clear_members();
        self.board = Default::default();
        self.meter = Meter::default()
    }
    fn submit(&mut self, draft: &str) -> bool {
        let draft = attachments::caption(draft, self.images.len());
        let (cmd, arg) = commands::split(draft);
        if cmd.is_empty() {
            return false;
        }
        if self.import_uploads(draft) || self.control_command(cmd, arg, input::Source::Composer) {
            return false;
        }
        match cmd {
            "/paste" => {
                if let Err(e) = self.paste() {
                    self.note(e.to_string(), GOLD)
                }
            }
            "/vision" | "/attach" | "/detach" => self.image_command(cmd, arg, draft),
            "/suggest" => {
                let Some(enabled) = commands::toggle(self.commands.suggest, arg) else {
                    self.note("Use /suggest [on|off]", GOLD);
                    return false;
                };
                self.commands.suggest = enabled;
                self.suggest();
                self.hint = if self.commands.suggest {
                    "Suggestions on"
                } else {
                    "Suggestions off"
                }
                .into()
            }
            "/next" => self.accept_suggestion(),
            "/changes" | "/review" if self.changes.is_empty() => {
                self.note("No completed turn snapshot in this conversation", GOLD)
            }
            "/changes" => self.note(self.changes.clone(), LILAC),
            "/review" => self.start_command(Turn::review(arg), Some(draft)),
            "/fork" => {
                if let Err(e) = self.fork(arg) {
                    self.note(format!("{e:#}"), GOLD)
                }
            }
            "/compact" => self.compact(arg),
            "/scope" => match self.settings.workspace.repository_scope(arg) {
                Ok(s) => self.note(s, LILAC),
                Err(e) => self.note(e.to_string(), GOLD),
            },
            "/context" => {
                self.note(self.usage_label(), GOLD);
                match arg {
                    "full" => self.settings.workspace.full_documents = true,
                    "default" => self.settings.workspace.full_documents = false,
                    "" => (),
                    _ => {
                        self.note("Use /context [full|default]", GOLD);
                        return false;
                    }
                }
                if !self.session.last_documents.is_empty() {
                    self.note(format!("Last turn\n{}", self.session.last_documents), LILAC);
                }
                self.note(
                    format!(
                        "Next turn ({}) · /context full (256 KiB each) or /context default\n{}",
                        if self.settings.workspace.full_documents {
                            "full"
                        } else {
                            "default"
                        },
                        self.settings.workspace.project_context().1
                    ),
                    MINT,
                );
            }
            "/quit" | "/exit" | "/new" | "/clear" => return self.leave_session(cmd, arg),
            "/sessions" | "/resume" | "/restart" => {
                if let Err(e) = self.session_command(cmd, arg) {
                    self.note(format!("{e:#}"), GOLD);
                }
            }
            "/history" => self.open(Panel::History),
            "/sandbox" => {
                let ws = &mut self.settings.workspace;
                let update = match arg {
                    "" => Ok(()),
                    "reset" => {
                        ws.reset_grants();
                        Ok(())
                    }
                    "on" | "off" => {
                        ws.set_shell_sandbox(arg == "on");
                        Ok(())
                    }
                    "loopback on" | "loopback off" => {
                        ws.allow_loopback(arg == "loopback on");
                        Ok(())
                    }
                    _ if arg.starts_with("add ") => ws.grant(ws.root().join(arg[4..].trim())),
                    _ if arg.starts_with("read ") => {
                        let path = arg[5..].trim();
                        let expanded = path
                            .strip_prefix("~/")
                            .and_then(|rest| std::env::home_dir().map(|home| home.join(rest)));
                        ws.grant_read(expanded.unwrap_or_else(|| ws.root().join(path)))
                    }
                    _ if arg.starts_with("toolchain ") => {
                        ws.grant_toolchain(ws.root().join(arg[10..].trim()))
                    }
                    _ => Err(anyhow::anyhow!(
                        "Use /sandbox on|off, add|toolchain DIR, read PATH, loopback on|off, or reset"
                    )),
                };
                if let Err(e) = update {
                    self.note(format!("Sandbox · {e}"), GOLD);
                    return false;
                }
                self.open(Panel::Sandbox)
            }
            "/model" | "/models" => {
                if arg.is_empty() {
                    self.open(Panel::Models)
                } else {
                    match self.list.select(arg) {
                        Ok(m) => {
                            let i = self
                                .list
                                .models
                                .iter()
                                .position(|v| v.label() == m.label())
                                .unwrap();
                            self.choose(i)
                        }
                        Err(e) => self.note(e.to_string(), GOLD),
                    }
                }
            }
            _ if let Some(name) = cmd.strip_prefix('/')
                && let Ok(mode) = Mode::from_str(name, false) =>
            {
                if arg.is_empty() {
                    self.default_mode = mode
                } else {
                    self.start_command(Turn::new(arg, mode), Some(draft))
                }
            }
            _ if cmd.starts_with('/') => self.note("Unknown command · /help", GOLD),
            // Trim command syntax, but preserve significant whitespace in
            // ordinary prompts (including pasted source and trailing lines).
            _ => self.start(input::unquote_prompt(draft), self.default_mode),
        }
        false
    }
    fn key(&mut self, mut k: KeyEvent) -> Option<String> {
        // A held key can cross a focus change when a turn finishes or the
        // next approval arrives. Only a fresh press may commit a decision.
        if k.kind != event::KeyEventKind::Press
            && (matches!(k.code, K::Enter | K::Esc | K::BackTab)
                || (self.panel == Panel::Import || self.approving())
                    && matches!(k.code, K::Char('y' | 'n' | 'q' | 'c')))
        {
            return None;
        }
        self.hint.clear();
        if k.modifiers == Mod::CONTROL && !self.plan.focused() {
            match k.code {
                K::Char('j') if self.panel == Panel::None && self.commands.live().is_empty() => {
                    self.can_restore = false;
                    self.edit.insert_newline();
                    return None;
                }
                K::Char('p') => k = KeyEvent::new(K::Up, Mod::NONE),
                K::Char('n') => k = KeyEvent::new(K::Down, Mod::NONE),
                K::Char('x') if self.panel == Panel::Select => {
                    k = KeyEvent::new(K::Char('y'), Mod::NONE)
                }
                K::Char('x') => {
                    if let Some(text) = self.picker_text() {
                        self.hint = self
                            .clipboard
                            .copy(&text)
                            .map(str::to_owned)
                            .unwrap_or_else(|e| e.to_string());
                    }
                    return None;
                }
                _ => (),
            }
        }
        if self.panel == Panel::Select {
            self.select_key(k);
            return None;
        }
        if std::mem::take(&mut self.pasted_during_run) && matches!(k.code, K::Enter | K::Tab) {
            self.hint = "Paste kept as a draft".into();
            return None;
        }
        if self.panel == Panel::Import {
            match k.code {
                K::Enter | K::Char('y') if k.modifiers.is_empty() => self.finish_import(true),
                K::Esc | K::Char('n' | 'q' | 'c') => self.finish_import(false),
                K::PageDown | K::Down => self.scroll.by(3),
                K::PageUp | K::Up => self.scroll.by(-3),
                _ => (),
            }
            return None;
        }
        if self.clipboard_key(k) || self.plan_key(k) {
            return None;
        }
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let alt = k.modifiers.contains(Mod::ALT);
        let code = k.code;
        if ctrl && code == K::Char('c') {
            if let Some(run) = &self.user_shell {
                run.stop()
            } else if self.busy() {
                self.cancel()
            } else if self.panel != Panel::None {
                self.open(Panel::None)
            } else {
                self.clear_draft()
            }
            return None;
        }
        if self.command_key(k) {
            return None;
        }
        if code == K::F(2)
            && !self.inputs.is_empty()
            && matches!(self.panel, Panel::Question | Panel::None)
        {
            self.panel = if self.panel == Panel::Question {
                Panel::None
            } else {
                Panel::Question
            };
            return None;
        }
        if self.panel == Panel::Question {
            self.question_key(k);
            return None;
        }
        if self.panel == Panel::History {
            self.history_key(k);
            return None;
        }
        if ctrl && code == K::Char('t') {
            self.thinking = !self.thinking;
            return None;
        }
        if self.panel_shortcut(k) {
            return None;
        }
        match self.panel {
            Panel::Board => {
                self.board_key(code);
                return None;
            }
            Panel::None => (),
            _ => return self.panel_key(code),
        }
        if code == K::Esc
            && let Some(run) = &self.user_shell
        {
            run.stop();
            return None;
        }
        if self.busy() && code == K::Esc {
            self.cancel();
            return None;
        }
        match code {
            K::Char('u' | 'k' | 'w') if ctrl => {
                self.can_restore = match code {
                    K::Char('u') => self.edit.delete_line_by_head(),
                    K::Char('k') => self.edit.delete_line_by_end(),
                    _ => self.edit.delete_word(),
                };
            }
            K::Char('d') if ctrl && !self.busy() && self.edit.is_empty() => {
                return Some("/quit".into());
            }
            K::BackTab if self.inputs.is_empty() => self.cycle_access(),
            K::Backspace if self.pastes.backspace(&mut self.edit) => self.can_restore = false,
            K::Backspace if self.edit.lines().join("\n").is_empty() && !self.images.is_empty() => {
                self.images.pop();
            }
            K::Tab if self.shell_draft().is_some() => self.complete(),
            K::Tab if self.busy() && k.modifiers.is_empty() => self.queue_turn(),
            K::Up if alt && !self.queue.items.is_empty() => self.recall_queued(),
            K::Down if alt && self.queue.paused => self.resume_queued(),
            K::Enter if alt || k.modifiers.contains(Mod::SHIFT) => {
                self.can_restore = false;
                self.edit.insert_newline();
            }
            K::Enter => {
                self.can_restore = false;
                let s = self.edit.lines().join("\n");
                if let Some(sharing) = self.shell_draft() {
                    self.run_command(&s, sharing);
                    return None;
                }
                if self.busy() {
                    if !self.images.is_empty() {
                        self.hint = "Tab queues images for the next turn".into();
                        return None;
                    }
                    let s = input::unquote_prompt(&s);
                    let message = self.pastes.expand(s);
                    if message.trim().is_empty() {
                        return None;
                    }
                    match self
                        .run
                        .as_ref()
                        .and_then(|run| run.lead.as_ref())
                        .context("turn starting")
                        .and_then(|input| {
                            input.send_tracked(&message, self.staged.clone().resolve())
                        }) {
                        Ok(receipt) => {
                            self.queue.steering.push((
                                Turn {
                                    staged: std::mem::take(&mut self.staged),
                                    ..Turn::correction(s, self.mode())
                                },
                                receipt,
                            ));
                            self.history.push(&message);
                            self.edit = editor("");
                            self.note(format!("› {s}"), MINT);
                            self.hint = "Queued for the lead".into();
                            if !self.inputs.is_empty() {
                                self.panel = Panel::Question;
                            }
                        }
                        Err(e) => self.hint = format!("{e} · draft kept · Tab queues a new turn"),
                    }
                    return None;
                }
                self.edit = editor("");
                return Some(s);
            }
            K::Up if self.edit.cursor().0 == 0 => {
                self.load_history();
                self.recall_prompt(true);
            }
            K::Down if self.edit.cursor().0 + 1 == self.edit.lines().len() => {
                self.recall_prompt(false);
            }
            K::Esc => self.clear_draft(),
            K::Tab if self.edit.is_empty() && self.commands.next.text().is_some() => {
                self.accept_suggestion()
            }
            K::Tab => self.complete(),
            _ => {
                if self.edit.input(k) {
                    self.can_restore = false;
                }
            }
        }
        None
    }
    fn recall_prompt(&mut self, up: bool) {
        self.can_restore = false;
        let text = self.history.recall(up, self.edit.lines().join("\n"));
        self.edit = if self.history.browsing() {
            self.pastes.recall(&text)
        } else {
            // The unsent draft still has its own, current markers.
            editor(&text)
        };
    }
}

#[cfg(test)]
mod tests;
