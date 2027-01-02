mod board;
mod bridge;
mod clipboard;
mod code;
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
mod message;
mod model;
mod monitor;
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
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};
use view::{GOLD, LILAC, MINT, MUTED, Screen};

use crate::activity::short;
type ModelFactory = Arc<dyn Fn(&Choice, Option<bridge::Channel>) -> Arc<dyn Model> + Send + Sync>;

struct Ui {
    model_for: ModelFactory,
    commands: commands::Commands,
    changes: String,
    plan: plan::PlanPrompt,
    last_prompt: String,
    planning: plan::Planning,
    /// When the user last typed a message or command.
    composed: Option<Instant>,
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
    /// A reply means the server has loaded the model.
    check_loaded: bool,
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
    monitor: monitor::Monitor,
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
            model_for: Arc::new(model::http),
            commands: Default::default(),
            changes: String::new(),
            plan: Default::default(),
            last_prompt: String::new(),
            planning: Default::default(),
            composed: None,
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
            check_loaded: false,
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
            monitor: Default::default(),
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
        self.planning = Default::default();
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
        self.commands.check = None;
        self.last_answer.clear();
        self.partial_answer.clear();
        self.last_error.clear();
        self.scrollback = Default::default();
        self.settings.workspace.full_documents = false;
        self.session = Session::default();
        self.context = Default::default();
        self.monitor = Default::default();
        self.clear_members();
        self.board = Default::default();
        self.meter = Meter::default()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod activity_tests;

#[cfg(test)]
mod reliability;
