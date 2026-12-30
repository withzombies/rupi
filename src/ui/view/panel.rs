//! Full-screen panels, with a shared heading and scroll behavior.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

fn choices(f: &mut Frame, area: Rect, items: Vec<Line<'static>>, index: usize) {
    let mut state = ListState::default().with_selected(Some(index));
    let list = List::new(items.into_iter().map(ListItem::new))
        .highlight_symbol(" › ")
        .highlight_style(Style::new().bg(MINT).fg(INK).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, area, &mut state)
}
fn detail(f: &mut Frame, area: Rect, lines: Vec<Line<'static>>, scroll: &mut Scroll) {
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max = p
        .line_count(area.width.max(1))
        .saturating_sub(area.height as usize);
    f.render_widget(
        p.scroll((scroll.position(max).try_into().unwrap_or(u16::MAX), 0)),
        area,
    )
}
pub(in crate::ui) fn panel(f: &mut Frame, ui: &mut Ui) {
    if ui.panel == Panel::Select {
        return selection::draw(f, ui);
    }
    let narrow = f.area().width < 64 || f.area().height < 16;
    let area = if narrow {
        f.area()
    } else {
        f.area().inner(Margin::new(1, 1))
    };
    let [head, title, body, keys] = Layout::vertical([
        Length(1),
        Length(if narrow { 1 } else { 3 }),
        Min(1),
        Length(if narrow { 1 } else { 2 }),
    ])
    .areas(area);
    f.render_widget(status(ui, head.width), head);
    let content = Rect {
        y: title.y,
        height: area.height.saturating_sub(1),
        ..area
    };
    if !ui.commands.live().is_empty() {
        commands::picker(f, ui, content);
        return;
    }
    if ui.panel == Panel::Board {
        return board::draw(f, ui, content);
    }
    let (name, help) = match ui.panel {
        Panel::Import => ("Review image upload", "Enter accept   Esc cancel"),
        Panel::Help => ("Keyboard & commands", "↑ ↓ scroll"),
        Panel::Agents => (
            "Agents",
            "↑ ↓ select   PgUp PgDn scroll   End follow   c copy text",
        ),
        Panel::Todos => ("Tasks", "PgUp PgDn scroll   Tab agents"),
        Panel::Sandbox => ("Sandbox", " /sandbox reset · q back"),
        Panel::Sessions => ("Sessions", "j/k select   Enter resume   q back"),
        Panel::History => ("History", "Ctrl-R next   ↑ ↓ select   Enter restore"),
        Panel::Models => (
            "Models",
            "↑ ↓ select   Enter share history with model   r retry",
        ),
        Panel::Question => (
            "Waiting for you",
            "↑ ↓ choose   Enter send   F2 message lead   PgUp PgDn scroll",
        ),
        Panel::None | Panel::Board | Panel::Select => return,
    };
    let pending = if ui.panel == Panel::Question && ui.inputs.len() > 1 {
        format!(" · +{} waiting", ui.inputs.len() - 1)
    } else {
        String::new()
    };
    let name = format!("{name}{pending}");
    if narrow {
        f.render_widget(
            Line::from(format!(" {name}  {}", ui.query)).fg(MINT).bold(),
            title,
        );
        let hint = match ui.panel {
            Panel::Sessions => " j/k choose · Enter resume · q",
            Panel::History => " ↑↓ choose · Enter · Esc",
            Panel::Models => " Enter share history · r retry · Esc",
            Panel::Import => " Enter accept · Esc cancel",
            Panel::Question if ui.approving() => " Esc deny · F2 message · Enter select",
            Panel::Question => " Esc dismiss · ↑↓ choose · Enter",
            Panel::Agents => " j/k agent · c select · q",
            _ => " j/k scroll · a/b/t views · q",
        };
        f.render_widget(hint.fg(MUTED), keys)
    } else {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                format!(" {name}  ").fg(MINT).bold(),
                ui.query.clone().bold(),
            ]))
            .block(
                Block::default()
                    .borders(Borders::TOP | Borders::BOTTOM)
                    .fg(MUTED),
            ),
            title,
        );
        f.render_widget(
            Paragraph::new(if ui.panel == Panel::Question {
                if ui.approving() {
                    " Esc deny · Tab / Shift-Tab choose · Enter confirm · F2 message".to_owned()
                } else {
                    " Esc dismiss · Tab / Shift-Tab choose · Enter send · F2 message".to_owned()
                }
            } else {
                format!(" {help}   Esc back")
            })
            .fg(MUTED)
            .block(Block::default().borders(Borders::TOP)),
            keys,
        );
    }
    if !ui.hint.is_empty() {
        f.render_widget(Paragraph::new(ui.hint.as_str()).fg(GOLD), keys);
    }
    match ui.panel {
        Panel::Import => {
            let import = ui.import.as_ref().unwrap();
            let mut lines = vec![
                Line::from(if import.prompt.is_some() {
                    "Read and send to the selected model?"
                } else {
                    "Read into this draft?"
                })
                .fg(GOLD),
            ];
            lines.extend(
                import
                    .paths
                    .iter()
                    .map(|p| Line::from(clean(&p.display().to_string()))),
            );
            if let Some(s) = &import.prompt {
                lines.push(Line::from(short(s, 300)).fg(MINT))
            }
            lines.push(Line::from("Only these images. Directory grants stay unchanged.").fg(MUTED));
            detail(f, body, lines, &mut ui.scroll)
        }
        Panel::Help => detail(
            f,
            body,
            commands::help()
                .map(|(key, help)| {
                    let k = if narrow {
                        format!(" {key}  ")
                    } else {
                        format!(" {key:<22}")
                    };
                    Line::from(vec![k.fg(MINT), Span::raw(help)])
                })
                .collect(),
            &mut ui.scroll,
        ),
        Panel::Sessions => {
            let [list, info] =
                Layout::vertical([Min(1), Length(if narrow { 2 } else { 1 })]).areas(body);
            choices(
                f,
                list,
                ui.saved_sessions
                    .iter()
                    .map(|e| Line::from(format!("{:>4}  {}", e.age(), clean(&e.title))))
                    .collect(),
                ui.index,
            );
            if let Some(e) = ui.saved_sessions.get(ui.index) {
                let sep = if narrow { "\n" } else { "   " };
                f.render_widget(
                    Paragraph::new(format!(" {}{sep} {}", e.id, clean(&e.target.label))).fg(MUTED),
                    info,
                )
            }
        }
        Panel::History => choices(
            f,
            body,
            ui.history
                .search(&ui.query)
                .into_iter()
                .map(|s| Line::from(short(s, body.width as usize)))
                .collect(),
            ui.index,
        ),
        Panel::Models => {
            let options = ui
                .list
                .models
                .iter()
                .map(|m| {
                    Line::from(format!(
                        "{}{}  {} {}",
                        if m.vision == Some(true) { "◈ " } else { "" },
                        clean(&m.label()),
                        if m.loaded { "● loaded" } else { "" },
                        m.context.map(|n| format!("{n} ctx")).unwrap_or_default()
                    ))
                })
                .collect();
            let [models, limits, errors] = Layout::vertical([
                Min(1),
                Length(if narrow { 3 } else { 1 }),
                Length(ui.list.errors.len().min(4) as u16),
            ])
            .areas(body);
            choices(f, models, options, ui.index);
            if let Some(c) = ui.list.models.get(ui.index) {
                f.render_widget(
                    Paragraph::new(c.limits())
                        .wrap(Wrap { trim: true })
                        .fg(MINT),
                    limits,
                );
            }
            f.render_widget(
                Paragraph::new(clean(&ui.list.errors.join("\n"))).fg(GOLD),
                errors,
            )
        }
        Panel::Sandbox => {
            let ws = &ui.settings.workspace;
            let mut lines = vec![
                if ws.shell_sandbox() {
                    Line::from(format!(
                        "  Sandbox on · {} · temporary HOME",
                        ws.network_scope()
                    ))
                    .fg(MINT)
                    .bold()
                } else {
                    Line::from("  Sandbox off · Bash uses host files, environment and network")
                        .fg(GOLD)
                        .bold()
                },
                Line::from("  /sandbox on|off · file tool grants below").fg(MUTED),
            ];
            for path in ws.roots().iter().chain(ws.read_files()) {
                let kind = if ws.toolchains().contains(path) {
                    "toolchain (read only)"
                } else if ws.is_read_only(path) {
                    "read only"
                } else {
                    "writable"
                };
                lines.push(Line::from(format!(
                    "  {kind} · {}",
                    clean(&path.display().to_string())
                )));
            }
            lines.push(Line::from("  /sandbox add DIR · read PATH · toolchain DIR").fg(MUTED));
            if ws.shell_sandbox() && cfg!(target_os = "macos") {
                lines.push(
                    Line::from(
                        "  /sandbox loopback on|off grants access to host localhost services.",
                    )
                    .fg(GOLD),
                );
            }
            lines.push(Line::from("  /sandbox reset removes extra grants.").fg(MUTED));
            detail(f, body, lines, &mut ui.scroll)
        }
        Panel::Agents => {
            if ui.members.is_empty() {
                f.render_widget(" No agent activity yet.".fg(MUTED), body);
                return;
            }
            let [left, right] = if narrow {
                Layout::vertical([Length((ui.members.len() as u16).min(3)), Min(1)]).areas(body)
            } else {
                Layout::horizontal([Percentage(28), Min(1)]).areas(body)
            };
            let items = ui
                .members
                .iter()
                .map(|(name, m)| Line::from(format!("{} {name}", m.icon())))
                .collect();
            choices(f, left, items, ui.index);
            if let Some((name, m)) = ui.members.iter_mut().nth(ui.index) {
                let [status, transcript] = Layout::vertical([Length(1), Min(0)]).areas(right);
                f.render_widget(
                    Line::from(format!("  {}", m.activity())).fg(MINT).bold(),
                    status,
                );
                let mut lines = m.live_lines(ui.thinking);
                if let Some(shell) = m.shell() {
                    lines.push(
                        Line::from(format!(
                            "{}s left · /kill {name} · /timeout {name} N",
                            shell.remaining_seconds()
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
        Panel::Select | Panel::Board => unreachable!(),
        Panel::Todos => {
            let lines = ui
                .session
                .todos
                .iter()
                .map(|t| {
                    let (icon, color) = match t.status {
                        Status::Pending => ("○", MUTED),
                        Status::InProgress => ("◉", GOLD),
                        Status::Completed => ("✓", MINT),
                    };
                    Line::from(format!(" {icon}  {}", clean(&t.step))).fg(color)
                })
                .collect::<Vec<_>>();
            if lines.is_empty() {
                f.render_widget(" No tasks yet. Ask rupi to plan a task.".fg(MUTED), body)
            } else {
                detail(f, body, lines, &mut ui.scroll)
            }
        }
        Panel::Question => {
            let p = &ui.inputs[0];
            let [question, options, answer] = Layout::vertical([
                Min(2),
                Length((p.options.len() as u16).min(body.height / 2)),
                Length(if p.permission() { 1 } else { 3 }),
            ])
            .areas(body);
            detail(
                f,
                question,
                p.title
                    .lines()
                    .enumerate()
                    .map(|(i, s)| {
                        let line = Line::from(s.to_owned());
                        if !p.permission() {
                            line
                        } else if i == 0 {
                            line.fg(GOLD).bold()
                        } else if s.starts_with('+') {
                            line.fg(MINT)
                        } else if s.starts_with('-') {
                            line.fg(Color::LightRed)
                        } else if s.starts_with("@@") {
                            line.fg(LILAC)
                        } else {
                            line
                        }
                    })
                    .collect(),
                &mut ui.scroll,
            );
            choices(
                f,
                options,
                p.options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        Line::from(if p.permission() {
                            o.clone()
                        } else {
                            format!("{}  {o}", i + 1)
                        })
                    })
                    .collect(),
                ui.index,
            );
            if p.permission() {
                f.render_widget(" y allow once   n deny   / mode".fg(GOLD), answer)
            } else {
                f.render_widget(&ui.answer, answer)
            }
        }
        Panel::None => (),
    }
}
