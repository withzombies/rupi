//! Inbox state is retained when the swarm ends.
use super::*;

pub(super) struct Entry {
    pub post: Post,
    kind: Option<PostKind>,
}
impl Entry {
    pub fn preview(&self) -> String {
        let text = &self.post.message;
        let body = match self.kind {
            Some(PostKind::FirstEdit) => text.strip_prefix("[Progress] "),
            Some(PostKind::Report) => text.strip_prefix("Report: "),
            _ => None,
        };
        format!("{} · {}", self.label(), short(body.unwrap_or(text), 48))
    }
    pub fn label(&self) -> &'static str {
        match self.kind {
            Some(PostKind::FirstEdit) => "First edit",
            Some(PostKind::Report) => "Report",
            Some(PostKind::Update) => "Update",
            None => "Saved",
        }
    }
}

pub(super) struct Board {
    // The board survives ordinary turns, but their agent names can overlap.
    pub(super) detached: bool,
    names: Vec<String>,
    pub(super) tasks: BTreeMap<String, String>,
    pub(super) posts: Vec<Entry>,
    pub(super) selected: usize,
    pub(super) filter: Option<String>,
    pub(super) scroll: Scroll,
}
impl Default for Board {
    fn default() -> Self {
        Self {
            detached: false,
            names: vec!["lead".into()],
            tasks: Default::default(),
            posts: vec![],
            selected: 0,
            filter: None,
            scroll: Scroll::for_panel(Panel::Board),
        }
    }
}
impl Board {
    pub fn assign(&mut self, name: &str, task: &str) {
        self.add(name);
        self.tasks.insert(name.into(), short(task, 240));
    }
    pub fn add(&mut self, name: &str) {
        if name == "you" {
            return;
        }
        if !self.names.iter().any(|s| s == name) {
            self.names.push(name.into())
        }
    }
    pub fn push(&mut self, p: Post, kind: Option<PostKind>) {
        self.add(&p.from);
        if let Some(t) = &p.to {
            self.add(t)
        }
        self.posts.push(Entry { post: p, kind });
        if self.scroll.follow {
            self.latest()
        }
    }
    fn last_index(&self) -> usize {
        if self.filter.is_none() {
            self.posts.len()
        } else {
            self.visible().len()
        }
        .saturating_sub(1)
    }
    fn latest(&mut self) {
        self.selected = self.last_index();
        if self.scroll.follow {
            self.scroll.end();
        } else {
            self.scroll.offset = 0;
        }
    }
    pub(super) fn visible(&self) -> Vec<usize> {
        self.posts
            .iter()
            .enumerate()
            .filter(|(_, p)| self.filter.as_ref().is_none_or(|n| p.post.involves(n)))
            .map(|(i, _)| i)
            .collect()
    }
    pub(super) fn post(&self) -> Option<&Post> {
        self.visible()
            .get(self.selected)
            .map(|i| &self.posts[*i].post)
    }

    fn move_selection(&mut self, delta: isize) {
        let last = self.last_index();
        let next = self.selected.saturating_add_signed(delta).min(last);
        if next != self.selected {
            self.selected = next;
            self.scroll = if next == last {
                Scroll::for_panel(Panel::Board)
            } else {
                let mut scroll = Scroll::for_panel(Panel::Board);
                scroll.unseen(last + 1);
                scroll.follow = false;
                scroll
            };
        }
    }
    fn cycle_filter(&mut self) {
        // Workers first, then the lead, then all posts.
        let next = self
            .filter
            .as_ref()
            .and_then(|n| self.names.iter().position(|s| s == n));
        self.filter = match next {
            Some(0) => None,
            i => self
                .names
                .get(i.unwrap_or(0) + 1)
                .or(self.names.first())
                .cloned(),
        };
        self.latest()
    }
}

impl Ui {
    pub(super) fn board_key(&mut self, code: K) {
        let b = &mut self.board;
        match code {
            K::Up | K::Char('k') if !self.monitor.expanded => b.move_selection(-1),
            K::Down | K::Char('j') if !self.monitor.expanded => b.move_selection(1),
            K::Char('[') => b.move_selection(-1),
            K::Char(']') => b.move_selection(1),
            K::Char('p') => b.cycle_filter(),
            K::Char('o') => {
                let Some(p) = b.post() else {
                    self.hint = "No post selected".into();
                    return;
                };
                if !b.detached
                    && let Some(i) = self.members.keys().position(|s| s == &p.from)
                {
                    self.open(Panel::Agents);
                    self.select_row(i);
                } else {
                    self.monitor.expanded = true;
                }
            }
            K::Char('m') => {
                let name = b.post().map(|p| p.from.clone()).filter(|s| s != "you");
                self.message_member(name.as_deref())
            }
            K::Char('c') => {
                if let Some(post) = b.post() {
                    self.hint = self
                        .clipboard
                        .copy(&post.message)
                        .unwrap_or("Copy failed")
                        .into()
                }
            }
            _ => {
                b.scroll.navigate(code, b.selected == b.last_index());
                if b.scroll.follow && matches!(code, K::End | K::Char('f')) {
                    b.latest()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
