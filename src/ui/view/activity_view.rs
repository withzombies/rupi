//! One responsive list and reader for every Activity tab.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Style,
    widgets::{Block, Borders, List, ListItem, ListState},
};

pub(super) fn draw(f: &mut Frame, ui: &mut Ui, area: Rect) {
    let [head, state, body, footer] =
        Layout::vertical([Length(1), Length(1), Min(1), Length(1)]).areas(area);
    let narrow = f.area().width < 80;
    let (list, reader) = if ui.monitor.expanded {
        (Rect::default(), body)
    } else if narrow {
        (body, Rect::default())
    } else {
        let [l, r] =
            Layout::horizontal([Length((body.width / 3).clamp(28, 42)), Min(1)]).areas(body);
        let block = Block::default().borders(Borders::LEFT).fg(MUTED);
        let inner = block.inner(r);
        f.render_widget(block, r);
        (l, inner)
    };
    let workers = ui
        .members
        .iter()
        .filter(|(name, _)| name.as_str() != "lead");
    let active = workers.clone().filter(|(_, m)| !m.done()).count();
    let jobs = ui.shells().count() + ui.session.jobs.running();
    let mut spans = vec![];
    if head.width >= 54 {
        spans.push(" Activity   ".bold());
    }
    for (tab, name, count) in [
        (
            Panel::Agents,
            "1 Agents",
            format!("{active}/{}", workers.count()),
        ),
        (Panel::Jobs, "2 Jobs", jobs.to_string()),
        (Panel::Board, "3 Board", ui.board.posts.len().to_string()),
    ] {
        let label = if head.width < 38 {
            format!(" {name} ")
        } else {
            format!(" {name} {count} ")
        };
        spans.push(if tab == ui.panel {
            label.bg(MINT).fg(INK).bold()
        } else {
            label.fg(MUTED)
        });
    }
    f.render_widget(Line::from(spans), head);
    let (actions, brief) = match ui.panel {
        Panel::Agents => {
            agents(f, ui, list, reader);
            ("m message  r retry  c copy", "m msg  r retry")
        }
        Panel::Jobs => {
            jobs_view(f, ui, list, reader);
            ("x stop", "x stop")
        }
        _ => {
            inbox(f, ui, list, reader);
            ("p filter  m reply  o agent  c copy", "p filter  m reply")
        }
    };
    let new = match ui.panel {
        Panel::Board => ui.board.scroll.unseen(ui.board.visible().len()),
        Panel::Jobs => ui.monitor.jobs.scroll.unseen(ui.monitor.jobs.changes),
        _ => ui.scroll.unseen(
            ui.members
                .values()
                .nth(ui.index)
                .map_or(0, |m| m.transcript.line_count()),
        ),
    };
    let badge = if new == 0 {
        String::new()
    } else {
        format!(" · {new} new")
    };
    let (follow, scope) = match ui.panel {
        Panel::Board => (
            ui.board.scroll.follow,
            format!(
                "Swarm board · {}",
                ui.board.filter.as_deref().unwrap_or("all")
            ),
        ),
        Panel::Jobs => (ui.monitor.jobs.scroll.follow, "Shell jobs".into()),
        _ => (ui.scroll.follow, "Agents".into()),
    };
    let mode = if !follow {
        "paused"
    } else if ui.panel == Panel::Board && ui.swarm().is_none() {
        "saved"
    } else {
        "● live"
    };
    f.render_widget(
        format!(" {mode}{badge} · {scope}").fg(if follow { MINT } else { GOLD }),
        state,
    );
    let hint = if let Some(prompt) = ui.monitor.prompt() {
        prompt.fg(GOLD).bold()
    } else if !ui.hint.is_empty() {
        ui.hint.clone().fg(GOLD)
    } else if narrow {
        format!(
            " Enter {}  {brief}  q",
            if ui.monitor.expanded { "list" } else { "open" }
        )
        .fg(MUTED)
    } else {
        format!(" ←→ tabs  ↑↓ move  Enter expand  {actions}  f follow  q back").fg(MUTED)
    };
    f.render_widget(hint, footer)
}

fn rows(f: &mut Frame, area: Rect, items: Vec<ListItem<'static>>, index: usize) {
    let mut state = ListState::default().with_selected(Some(index));
    f.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(Style::new().bg(MINT).fg(INK).bold()),
        area,
        &mut state,
    );
}

fn agents(f: &mut Frame, ui: &mut Ui, list: Rect, reader: Rect) {
    if ui.members.is_empty() {
        f.render_widget(
            " No agent activity yet.".fg(MUTED),
            if list.width > 0 { list } else { reader },
        );
        return;
    }
    if list.width > 0 {
        let order = ui.roster();
        let members = ui.members.iter().collect::<Vec<_>>();
        let items = order
            .iter()
            .map(|&i| {
                let (name, m) = members[i];
                let title = format!("{} {name}", m.icon());
                ListItem::new(vec![
                    Line::from(title),
                    Line::from(format!("  {}", m.timing())),
                ])
            })
            .collect();
        rows(
            f,
            list,
            items,
            order.iter().position(|&i| i == ui.index).unwrap_or(0),
        );
    }
    if reader.width > 0
        && let Some((name, m)) = ui.members.iter_mut().nth(ui.index)
    {
        let [status, transcript] = Layout::vertical([Length(1), Min(0)]).areas(reader);
        let mut title = format!(" {name} · {}", m.timing());
        if let Some(op) = &m.operation {
            if let Some(id) = &op.assignment_id
                && op.tool.is_some()
            {
                title.push_str(&format!(" · {id}"));
            }
            title.push_str(&format!(" · {}", op.operation_id));
        }
        f.render_widget(Line::from(title).fg(MINT).bold(), status);
        let mut lines = m.live_lines(ui.thinking);
        if let Some(draft) = m.draft() {
            lines.extend(draft.live_lines(name))
        }
        if let Some(shell) = m.shell() {
            lines.push(
                Line::from(format!(
                    "{} · /kill {name} · /timeout {name} N",
                    shell.countdown()
                ))
                .fg(GOLD),
            );
        }
        let visible = m
            .transcript
            .viewport(ui.thinking, transcript, &mut ui.scroll, lines);
        f.render_widget(visible, transcript)
    }
}

fn jobs_view(f: &mut Frame, ui: &mut Ui, list: Rect, reader: Rect) {
    let jobs = ui.job_rows();
    let i = ui.monitor.jobs.index(&jobs);
    let Some(job) = jobs.get(i) else {
        f.render_widget(
            " No shell jobs yet.".fg(MUTED),
            if list.width > 0 { list } else { reader },
        );
        return;
    };
    if list.width > 0 {
        rows(
            f,
            list,
            jobs.iter()
                .map(|j| {
                    let icon = match j.success {
                        Some(true) => "✓",
                        Some(false) => "!",
                        None => "●",
                    };
                    ListItem::new(vec![
                        Line::from(format!(
                            "{icon} {} {} · {}s",
                            j.id,
                            j.owner,
                            j.elapsed.as_secs()
                        )),
                        Line::from(format!("  {}", clean(j.control.command()))),
                    ])
                })
                .collect(),
            i,
        )
    }
    if reader.width == 0 {
        return;
    }
    let c = &job.control;
    let kind = if job.id.is_empty() {
        "foreground"
    } else {
        "background"
    };
    let (status, text) = if job.success.is_none() {
        (c.countdown(), format!("$ {}\n{}", c.command(), c.recent()))
    } else {
        (
            if job.success == Some(true) {
                "exit 0"
            } else {
                "failed"
            }
            .into(),
            ui.session
                .jobs
                .status(&job.id)
                .unwrap_or_else(|e| e.to_string()),
        )
    };
    let [head, body] = Layout::vertical([Length(1), Min(0)]).areas(reader);
    f.render_widget(
        format!(
            " {} {} · {kind} · {}s · {status}",
            job.id,
            job.owner,
            job.elapsed.as_secs()
        )
        .fg(MINT)
        .bold(),
        head,
    );
    let view = &mut ui.monitor.jobs;
    let text = clean(&text);
    if view.latest != text {
        view.changes += 1;
        view.latest = text;
    }
    if view.scroll.follow && view.latest != view.text {
        view.text.clone_from(&view.latest);
    }
    panel::detail(
        f,
        body,
        view.text
            .lines()
            .map(|s| Line::from(s.to_owned()))
            .collect(),
        &mut view.scroll,
    )
}

fn inbox(f: &mut Frame, ui: &mut Ui, list: Rect, reader: Rect) {
    let b = &mut ui.board;
    let visible = b.visible();
    if list.width > 0 {
        let items = visible
            .iter()
            .map(|&i| {
                let entry = &b.posts[i];
                ListItem::new(vec![
                    Line::from(entry.route(list.width)),
                    Line::from(format!("{} · {}", entry.label(), entry.preview)),
                ])
            })
            .collect();
        rows(f, list, items, b.selected);
    }
    let Some(&i) = visible.get(b.selected) else {
        f.render_widget(
            " Waiting for posts…".fg(MUTED),
            if list.width > 0 { list } else { reader },
        );
        return;
    };
    if reader.width == 0 {
        return;
    }
    let entry = &b.posts[i];
    let p = &entry.post;
    let [head, body] = Layout::vertical([Length(1), Min(0)]).areas(reader);
    f.render_widget(
        format!(" #{}  {} · {}", i + 1, clean(&p.heading()), entry.label())
            .fg(LILAC)
            .bold(),
        head,
    );
    let body = if let Some(name) = &b.filter
        && let Some(task) = b.tasks.get(name)
    {
        let [assignment, rest] = Layout::vertical([Length(1), Min(1)]).areas(body);
        f.render_widget(format!("{name} · {task}").fg(GOLD), assignment);
        rest
    } else {
        body
    };
    let lines = clean(&p.message)
        .lines()
        .map(|s| Line::from(s.to_owned()))
        .collect();
    panel::detail(f, body, lines, &mut b.scroll)
}
