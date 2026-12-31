//! Keyboard navigation and return positions for temporary views.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Panel {
    #[default]
    None,
    Help,
    Agents,
    Jobs,
    Board,
    Todos,
    History,
    Sessions,
    Select,
    Models,
    Question,
    Sandbox,
    Import,
}

#[derive(Default)]
pub(super) struct Scroll {
    pub offset: usize,
    pub follow: bool,
    maximum: usize,
    seen: usize,
}

impl Scroll {
    pub fn for_panel(panel: Panel) -> Self {
        Self {
            follow: panel.activity(),
            ..Self::default()
        }
    }

    pub fn mark_seen(&mut self, count: usize) {
        self.seen = count;
    }
    pub fn unseen(&mut self, count: usize) -> usize {
        if self.follow {
            self.mark_seen(count);
        }
        count.saturating_sub(self.seen)
    }

    pub fn by(&mut self, lines: isize) {
        self.follow = false;
        self.offset = self.offset.saturating_add_signed(lines);
    }

    pub fn end(&mut self) {
        self.follow = true;
        self.offset = self.maximum;
    }

    /// Use the last rendered boundary for keyboard navigation. A resize
    /// or a shorter live preview alone must never unpause a reader.
    pub fn page_live(&mut self, lines: isize) {
        if lines < 0 && self.offset > 0 {
            self.follow = false;
        }
        self.offset = self.offset.saturating_add_signed(lines);
        if lines > 0 && self.offset >= self.maximum {
            self.follow = true;
        }
    }

    pub fn position(&mut self, maximum: usize) -> usize {
        self.maximum = maximum;
        self.offset = if self.follow {
            maximum
        } else {
            self.offset.min(maximum)
        };
        self.offset
    }
}

/// A sorted roster can grow while another view covers it. Remember the name
/// so opening a question over a selection doesn't lose the original worker.
#[derive(Default)]
pub(super) struct Bookmark {
    expanded: bool,
    panel: Panel,
    index: usize,
    worker: Option<String>,
    scroll: Scroll,
    query: String,
}

impl Ui {
    pub(super) fn bookmark(&mut self) -> Bookmark {
        Bookmark {
            expanded: self.monitor.expanded,
            panel: self.panel,
            index: self.index,
            worker: if self.panel == Panel::Agents {
                self.members.keys().nth(self.index).cloned()
            } else {
                None
            },
            scroll: std::mem::take(&mut self.scroll),
            query: std::mem::take(&mut self.query),
        }
    }

    pub(super) fn return_to(&mut self, saved: Bookmark) {
        self.monitor.expanded = saved.expanded;
        self.panel = saved.panel;
        self.index = saved.index;
        self.scroll = saved.scroll;
        self.query = saved.query;
        if self.panel == Panel::Agents {
            if let Some(index) = saved
                .worker
                .and_then(|name| self.members.keys().position(|s| *s == name))
            {
                self.index = index;
            } else {
                self.open(Panel::Agents);
            }
        }
    }

    /// A queued turn can replace the entire roster while the viewer is open.
    pub(super) fn clear_members(&mut self) {
        self.members.clear();
        self.monitor.agent = None;
        if self.panel == Panel::Agents {
            self.open(Panel::Agents);
        }
    }

    pub(super) fn keep_worker_selected(&mut self, who: &str) {
        if self.panel == Panel::Agents
            && !self.members.contains_key(who)
            && self
                .members
                .keys()
                .nth(self.index)
                .is_some_and(|name| name.as_str() > who)
        {
            self.index += 1;
        }
    }

    pub(super) fn load_history(&mut self) {
        if !self.history_loaded {
            self.history_loaded = true;
            if let Some(log) = &self.journal
                && let Ok(prompts) = log.prompts()
            {
                self.history.older(prompts);
            }
        }
    }
    pub(super) fn open(&mut self, p: Panel) {
        if p == Panel::History {
            self.load_history()
        }
        self.monitor.dismiss();
        if self.panel == Panel::Agents
            && let Some(name) = self.members.keys().nth(self.index)
        {
            self.monitor.agent = Some((name.clone(), std::mem::take(&mut self.scroll)));
        }
        if p.activity() {
            self.monitor.last = Some(p)
        }
        self.panel = p;
        self.scroll = Scroll::for_panel(p);
        self.index = 0;
        if p == Panel::Agents {
            self.index = self.roster().first().copied().unwrap_or(0);
            if let Some((name, scroll)) = self.monitor.agent.take()
                && let Some(i) = self.members.keys().position(|s| s == &name)
            {
                self.index = i;
                self.scroll = scroll;
            }
        }
        self.query.clear();
        if p == Panel::Question {
            self.answer = editor("");
            self.answer.set_placeholder_text("Type your own answer");
        }
        if p == Panel::Models
            && let Some(c) = &self.choice
        {
            self.index = sessions::Target::from(c).index(&self.list).unwrap_or(0);
        }
    }

    pub(super) fn history_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        match key.code {
            K::Esc => self.open(Panel::None),
            K::Char('r') if ctrl => {
                let n = self.history.search(&self.query).len().max(1);
                self.index = (self.index + 1) % n
            }
            K::Char(c) if !ctrl => {
                self.query.push(c);
                self.index = 0
            }
            K::Backspace => {
                self.query.pop();
                self.index = 0
            }
            K::Up => self.index = self.index.saturating_sub(1),
            K::Down => {
                self.index =
                    (self.index + 1).min(self.history.search(&self.query).len().saturating_sub(1))
            }
            K::Enter => {
                if let Some(s) = self.history.search(&self.query).get(self.index) {
                    self.edit = self.pastes.recall(s);
                    self.can_restore = false;
                    self.history.reset();
                    self.open(Panel::None)
                }
            }
            _ => (),
        }
    }

    pub(super) fn panel_shortcut(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        let alt = key.modifiers.contains(Mod::ALT);
        if ctrl && key.code == K::Char('o') {
            self.toggle_activity();
            return true;
        }
        if alt && key.code == K::Char('r') {
            self.read_answer();
            return true;
        }
        let toggle = match key.code {
            K::F(1) => Some(Panel::Help),
            K::Char('a') if alt => Some(Panel::Agents),
            K::Char('b') if alt => Some(Panel::Board),
            K::Char('t') if alt => Some(Panel::Todos),
            K::Char('r') if ctrl && !self.busy() => Some(Panel::History),
            K::Char('m') if alt && !self.busy() => Some(Panel::Models),
            _ => None,
        };
        if let Some(p) = toggle {
            self.open(if self.panel == p { Panel::None } else { p });
            return true;
        }

        false
    }

    pub(super) fn select_row(&mut self, index: usize) {
        if self.index != index {
            self.index = index;
            self.scroll = Scroll::for_panel(self.panel);
        }
    }

    pub(super) fn panel_key(&mut self, code: K) -> Option<String> {
        let n = match self.panel {
            Panel::Models => self.list.models.len(),
            Panel::Sessions => self.saved_sessions.len(),
            _ => 0,
        };
        match code {
            K::Esc | K::Char('q') => self.open(Panel::None),
            K::Char('a') => self.open(Panel::Agents),
            K::Char('b') => self.open(Panel::Board),
            K::Char('t') => self.open(Panel::Todos),
            K::Char(' ') => self.scroll.by(5),
            K::Char('u') => self.scroll.by(-5),
            K::Char('r') if self.panel == Panel::Models => return Some("/models".into()),
            K::Enter if self.panel == Panel::Models => self.choose(self.index),
            K::Enter if self.panel == Panel::Sessions => {
                if let Some(id) = self.saved_sessions.get(self.index).map(|e| e.id.clone())
                    && let Err(e) = self.session_command("/resume", &id)
                {
                    // Successful restore closes the picker. Keep this row
                    // selected when the writer is busy or a model is missing.
                    self.hint = clean(&format!("{e:#}"));
                }
            }
            K::Tab | K::Right if self.panel != Panel::Models => self.open(Panel::Agents),
            K::Up | K::Char('k') if n > 0 => self.select_row(self.index.saturating_sub(1)),
            K::Down | K::Char('j') if n > 0 => self.select_row((self.index + 1).min(n - 1)),
            K::Up | K::Char('k') | K::PageUp => self.scroll.by(-8),
            K::Down | K::Char('j') | K::PageDown => self.scroll.by(8),
            K::End => self.scroll.end(),
            K::Home => {
                self.scroll.follow = false;
                self.scroll.offset = 0;
            }
            _ => (),
        }

        None
    }
}

#[cfg(test)]
mod tests;
