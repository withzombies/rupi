//! Activity tabs share navigation. Each reader owns its own follow position.
use super::*;

const TABS: [Panel; 3] = [Panel::Agents, Panel::Jobs, Panel::Board];

impl Panel {
    pub fn activity(self) -> bool {
        TABS.contains(&self)
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    pub last: Option<Panel>,
    pub agent: Option<(String, Scroll)>,
    pub expanded: bool,
    pub jobs: Jobs,
    confirm: Option<Action>,
}

enum Action {
    Stop(String, tools::ShellControl),
    Retry(String, Arc<()>),
}

impl Monitor {
    pub fn prompt(&self) -> Option<String> {
        Some(match self.confirm.as_ref()? {
            Action::Stop(name, _) => format!("Stop {name}? y/N"),
            Action::Retry(name, _) => format!("Retry {name}? y/N"),
        })
    }
    pub fn dismiss(&mut self) {
        self.confirm = None;
        self.expanded = false;
    }
}

#[derive(Default)]
pub(super) struct Jobs {
    pub selected: Option<tools::ShellControl>,
    pub text: String,
    pub latest: String,
    pub changes: usize,
    pub scroll: Scroll,
}

impl Jobs {
    pub fn index(&mut self, rows: &[tools::JobSnapshot]) -> usize {
        if let Some(i) = self
            .selected
            .as_ref()
            .and_then(|c| rows.iter().position(|r| c.same_command(&r.control)))
        {
            return i;
        }
        self.select(rows.first());
        0
    }
    fn select(&mut self, row: Option<&tools::JobSnapshot>) {
        self.text.clear();
        self.latest.clear();
        self.changes = 0;
        self.selected = row.map(|r| r.control.clone());
        self.scroll = Scroll::for_panel(Panel::Jobs);
    }
}

impl Ui {
    pub(super) fn job_rows(&self) -> Vec<tools::JobSnapshot> {
        let mut rows = self
            .shells()
            .map(|(name, c)| tools::JobSnapshot {
                id: String::new(),
                owner: if name == "you" {
                    format!(
                        "you · {}",
                        self.user_shell.as_ref().unwrap().sharing.label()
                    )
                } else {
                    name.into()
                },
                control: c.clone(),
                elapsed: c.elapsed(),
                success: None,
            })
            .collect::<Vec<_>>();
        rows.extend(self.session.jobs.snapshots().into_iter().rev());
        rows.sort_by_key(|r| r.success.is_some());
        rows
    }
    pub(super) fn toggle_activity(&mut self) {
        self.open(if self.panel.activity() {
            Panel::None
        } else {
            self.monitor.last.unwrap_or(Panel::Agents)
        });
    }
    pub(super) fn activity_confirm(&mut self, key: KeyEvent) -> bool {
        if !self.panel.activity() || self.monitor.confirm.is_none() {
            return false;
        }
        if key.kind != event::KeyEventKind::Press {
            return true;
        }
        let action = self.monitor.confirm.take().unwrap();
        if key.code != K::Char('y') || !key.modifiers.is_empty() {
            return !matches!(key.code, K::Char('q' | 'o'));
        }
        self.hint = match action {
            Action::Stop(name, c)
                if self.job_rows().iter().any(|r| r.control.same_command(&c)) && c.cancel() =>
            {
                format!("Stopping {name}")
            }
            Action::Retry(name, id)
                if self
                    .members
                    .get(&name)
                    .and_then(Member::request_id)
                    .is_some_and(|current| Arc::ptr_eq(&id, &current)) =>
            {
                self.retry_model(&name).unwrap_or_else(|e| e.to_string())
            }
            _ => "Request or command already finished".into(),
        };
        true
    }
    pub(super) fn message_member(&mut self, name: Option<&str>) {
        if self.swarm().is_none() {
            self.hint = "Start /swarm to post".into();
            return;
        }
        if let Some(name) = name {
            if name != "lead" && self.members.get(name).is_none_or(Member::done) {
                self.hint = format!("{name} is idle · try @lead");
                return;
            }
            self.commands.set_live(&format!("/post @{name} "));
        } else {
            self.commands.set_live("/post ")
        }
    }
    pub(super) fn activity_key(&mut self, code: K) {
        let tab = TABS.iter().position(|&p| self.panel == p).unwrap();
        match code {
            K::Char(c @ '1'..='3') => self.open(TABS[c as usize - '1' as usize]),
            K::Tab | K::Right => self.open(TABS[(tab + 1) % 3]),
            K::BackTab | K::Left => self.open(TABS[(tab + 2) % 3]),
            K::Esc if self.monitor.expanded => self.monitor.expanded = false,
            K::Esc | K::Char('q') => self.open(Panel::None),
            K::Enter | K::Char('z') => self.monitor.expanded = !self.monitor.expanded,
            K::Char('a') => self.open(Panel::Agents),
            K::Char('b') => self.open(Panel::Board),
            K::Char('t') => self.open(Panel::Todos),
            _ if self.panel == Panel::Board => self.board_key(code),
            K::Char('m') if self.panel == Panel::Agents => {
                if let Some(name) = self.members.keys().nth(self.index).cloned() {
                    self.message_member(Some(&name))
                }
            }
            K::Char('c') if self.panel == Panel::Agents => self.select_output(),
            K::Char('r') if self.panel == Panel::Agents => {
                if let Some((name, m)) = self.members.iter().nth(self.index) {
                    if let Some(id) = m.request_id() {
                        self.monitor.confirm = Some(Action::Retry(name.clone(), id))
                    } else {
                        self.hint = "No active model request".into()
                    }
                }
            }
            K::Char('x') if self.panel == Panel::Jobs => {
                let rows = self.job_rows();
                if let Some(row) = rows.iter().find(|r| {
                    self.monitor
                        .jobs
                        .selected
                        .as_ref()
                        .is_some_and(|c| c.same_command(&r.control))
                        && r.control.active()
                }) {
                    self.monitor.confirm = Some(Action::Stop(
                        if row.id.is_empty() {
                            row.owner.clone()
                        } else {
                            row.id.clone()
                        },
                        row.control.clone(),
                    ))
                } else {
                    self.hint = "No running command selected".into()
                }
            }
            K::Up | K::Down | K::Char('j' | 'k') if !self.monitor.expanded => {
                let delta = if matches!(code, K::Up | K::Char('k')) {
                    -1
                } else {
                    1
                };
                if self.panel == Panel::Jobs {
                    let rows = self.job_rows();
                    let i = self.monitor.jobs.index(&rows);
                    if let Some(row) = rows.get(i.saturating_add_signed(delta))
                        && (i != 0 || delta > 0)
                    {
                        self.monitor.jobs.select(Some(row))
                    }
                } else {
                    let order = self.roster();
                    let i = order.iter().position(|&i| i == self.index).unwrap_or(0);
                    if let Some(&next) = order.get(i.saturating_add_signed(delta)) {
                        self.select_row(next)
                    }
                }
            }
            _ => {
                let scroll = if self.panel == Panel::Jobs {
                    &mut self.monitor.jobs.scroll
                } else {
                    &mut self.scroll
                };
                scroll.navigate(code, true);
            }
        }
    }
    pub(super) fn roster(&self) -> Vec<usize> {
        let mut indices = (0..self.members.len()).collect::<Vec<_>>();
        if let Some(i) = self.members.keys().position(|n| n == "lead") {
            indices[..=i].rotate_right(1)
        }
        indices
    }
}

impl Scroll {
    pub(super) fn navigate(&mut self, code: K, latest: bool) {
        let delta = match code {
            K::PageDown | K::Char(' ') => 8,
            K::PageUp | K::Char('u') => -8,
            K::Down | K::Char('j') => 1,
            K::Up | K::Char('k') => -1,
            K::Home => {
                self.follow = false;
                self.offset = 0;
                return;
            }
            K::Char('f') if self.follow => {
                self.follow = false;
                return;
            }
            K::End | K::Char('f') => {
                self.end();
                return;
            }
            _ => return,
        };
        if latest {
            self.page_live(delta)
        } else {
            self.by(delta)
        }
    }
}
