//! Three linked views, with the same navigation at phone and desktop widths.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Block, Borders, List, ListState, Paragraph, Wrap},
};

pub(super) struct Board {
    // The board survives ordinary turns, but their agent names can overlap.
    pub(super) detached: bool,
    names: Vec<String>,
    tasks: BTreeMap<String, String>,
    posts: Vec<Post>,
    focus: usize,
    member: usize,
    selected: usize,
    filter: Option<String>,
    follow: bool,
    zoom: bool,
    offset: usize,
}
impl Default for Board {
    fn default() -> Self {
        Self {
            detached: false,
            names: vec!["lead".into()],
            tasks: Default::default(),
            posts: vec![],
            focus: 1,
            member: 0,
            selected: 0,
            filter: None,
            follow: true,
            zoom: false,
            offset: 0,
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
    pub fn push(&mut self, p: Post) {
        self.add(&p.from);
        if let Some(t) = &p.to {
            self.add(t)
        }
        self.posts.push(p);
        if self.follow {
            self.latest()
        }
    }
    fn latest(&mut self) {
        self.selected = if self.filter.is_none() {
            self.posts.len()
        } else {
            self.visible().len()
        }
        .saturating_sub(1);
        self.offset = 0
    }
    fn visible(&self) -> Vec<usize> {
        self.posts
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                self.filter.as_ref().is_none_or(|n| {
                    p.from == *n || p.to.as_ref() == Some(n) || p.message.contains(&format!("@{n}"))
                })
            })
            .map(|(i, _)| i)
            .collect()
    }
    pub(super) fn post(&self) -> Option<&Post> {
        self.visible().get(self.selected).map(|i| &self.posts[*i])
    }
    fn move_selection(&mut self, delta: isize) {
        match self.focus {
            0 => {
                self.member = self
                    .member
                    .saturating_add_signed(delta)
                    .min(self.names.len() - 1)
            }
            1 => {
                self.follow = false;
                self.selected = self
                    .selected
                    .saturating_add_signed(delta)
                    .min(self.visible().len().saturating_sub(1));
                self.offset = 0
            }
            _ => self.offset = self.offset.saturating_add_signed(delta),
        }
    }
}
impl Ui {
    pub(super) fn board_key(&mut self, code: K) {
        let live = self.swarm().is_some();
        let b = &mut self.board;
        match code {
            K::Esc | K::Char('q') if b.zoom => b.zoom = false,
            K::Esc | K::Char('q') => self.open(Panel::None),
            K::Char('1' | '2' | '3') | K::Tab | K::Right | K::BackTab | K::Left => {
                b.zoom = false;
                b.focus = match code {
                    K::Char(c) => c as usize - '1' as usize,
                    K::BackTab | K::Left => (b.focus + 2) % 3,
                    _ => (b.focus + 1) % 3,
                };
            }
            K::Up | K::Char('k') => b.move_selection(-1),
            K::Down | K::Char('j') => b.move_selection(1),
            K::Char('[' | ']') => {
                b.focus = 1;
                b.move_selection(if code == K::Char('[') { -1 } else { 1 });
                if b.zoom {
                    b.focus = 2
                }
            }
            K::PageDown | K::Char(' ') => b.offset = b.offset.saturating_add(5),
            K::PageUp | K::Char('u') => b.offset = b.offset.saturating_sub(5),
            K::Char('p') => {
                let name = &b.names[b.member];
                b.filter = (b.filter.as_ref() != Some(name)).then(|| name.clone());
                b.latest()
            }
            K::Char('f') => {
                b.follow = !b.follow;
                if b.follow {
                    b.latest()
                }
            }
            K::Char('z') => {
                b.zoom = !b.zoom;
                b.focus = 2
            }
            K::Char('o') | K::Enter if b.focus == 0 || code == K::Char('o') => {
                let name = if b.focus == 0 {
                    &b.names[b.member]
                } else if let Some(post) = b.post() {
                    &post.from
                } else {
                    self.hint = "No post selected".into();
                    return;
                };
                if !b.detached
                    && let Some(i) = self.members.keys().position(|s| s == name)
                {
                    self.open(Panel::Agents);
                    self.index = i;
                } else if b.focus == 0 {
                    b.filter = Some(name.clone());
                    b.focus = 1;
                    b.latest();
                } else {
                    b.focus = 2;
                    b.zoom = true;
                    b.offset = 0;
                }
            }
            K::Enter => {
                b.focus = 2;
                b.zoom = !b.zoom
            }
            K::Char('m') => {
                if live {
                    let msg = if b.focus == 0 {
                        format!("/post @{} ", b.names[b.member])
                    } else {
                        "/post ".into()
                    };
                    self.commands.set_live(&msg);
                } else {
                    self.hint = "Start /swarm to post".into();
                }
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
            K::Char('t') => self.open(Panel::Todos),
            K::Char('a') => self.open(Panel::Agents),
            _ => (),
        }
    }
}

fn section(f: &mut Frame, area: Rect, title: String, active: bool) -> Rect {
    let block = Block::default()
        .borders(Borders::TOP)
        .title(title)
        .fg(if active { MINT } else { MUTED });
    let inside = block.inner(area);
    f.render_widget(block, area);
    inside
}
fn list(f: &mut Frame, area: Rect, items: Vec<String>, i: usize, active: bool) {
    let mut state = ListState::default().with_selected(Some(i));
    let style = Style::default()
        .bg(if active { MINT } else { LILAC })
        .fg(Color::Black)
        .add_modifier(Modifier::BOLD);
    f.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(style),
        area,
        &mut state,
    )
}
pub(super) fn draw(f: &mut Frame, ui: &mut Ui, area: Rect) {
    let live = ui.swarm().is_some();
    let b = &mut ui.board;
    let narrow = area.width < 78;
    let [head, body, hints] =
        Layout::vertical([Length(1), Min(1), Length(if narrow { 2 } else { 1 })]).areas(area);
    let follow = if !live {
        "saved"
    } else if b.follow {
        "● live"
    } else {
        "paused"
    };
    let scope = b.filter.as_deref().unwrap_or("all");
    f.render_widget(
        format!(" Swarm board  {follow}  ·  {scope}")
            .fg(MINT)
            .bold(),
        head,
    );
    let visible = b.visible();
    let msg = if b.zoom || body.height < 7 {
        body
    } else {
        let (roster, feed, message) = if narrow {
            let [r, p, m] = Layout::vertical([
                Length((body.height / 4).clamp(2, 5)),
                Length((body.height / 3).clamp(2, 7)),
                Min(2),
            ])
            .areas(body);
            (r, p, m)
        } else {
            let [r, rest] = Layout::horizontal([Length(26), Min(1)]).areas(body);
            let [p, m] = Layout::vertical([Percentage(42), Min(2)]).areas(rest);
            (r, p, m)
        };
        let r = section(
            f,
            roster,
            format!(" 1 Roster · {} ", b.names.len()),
            b.focus == 0,
        );
        let items = b
            .names
            .iter()
            .map(|name| {
                if b.detached {
                    return format!("· {name}");
                }
                let state = ui.members.get(name);
                let icon = state.map_or("·", Member::icon);
                let activity = state
                    .map(|m| short(&m.activity(), 24))
                    .unwrap_or_else(|| "idle".into());
                format!("{icon} {name}  {activity}")
            })
            .collect();
        list(f, r, items, b.member, b.focus == 0);
        let p = section(
            f,
            feed,
            format!(" 2 Posts · {} ", visible.len()),
            b.focus == 1,
        );
        let items = visible
            .iter()
            .map(|i| {
                let post = &b.posts[*i];
                format!(
                    "{} → {}  {}",
                    post.from,
                    post.to.as_deref().unwrap_or("all"),
                    short(&post.message, 90)
                )
            })
            .collect();
        list(f, p, items, b.selected, b.focus == 1);
        message
    };
    let content = section(f, msg, " 3 Message ".into(), b.focus == 2);
    let mut lines = Vec::new();
    if b.focus == 0
        && let Some(task) = b.tasks.get(&b.names[b.member])
    {
        lines.push(Line::from(format!(" {} · {}", b.names[b.member], task)).fg(GOLD));
    }
    if let Some(&i) = visible.get(b.selected) {
        let p = &b.posts[i];
        lines.push(
            Line::from(format!(
                " #{}  {} → {}",
                i + 1,
                p.from,
                p.to.as_deref().unwrap_or("all")
            ))
            .fg(LILAC)
            .bold(),
        );
        lines.extend(clean(&p.message).lines().map(|s| Line::from(s.to_owned())));
    } else {
        lines.push(Line::from(" Waiting for posts…").fg(MUTED))
    }
    let message = Paragraph::new(lines).wrap(Wrap { trim: false });
    b.offset = b.offset.min(
        message
            .line_count(content.width.max(1))
            .saturating_sub(content.height as usize),
    );
    f.render_widget(message.scroll((b.offset as u16, 0)), content);
    let hints_text: &str = if !ui.hint.is_empty() {
        &ui.hint
    } else if narrow {
        " 1/2/3 pane · j/k move · m post · q\n p filter · f live · z zoom · o open"
    } else {
        " 1/2/3 pane   ↑↓ move   p filter   f live   z zoom   m post   o open   c copy   q"
    };
    f.render_widget(Paragraph::new(hints_text).fg(MUTED), hints)
}
