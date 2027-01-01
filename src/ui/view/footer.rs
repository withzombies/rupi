//! Keep the editor and its queue previews visible during a run.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::Style,
    widgets::{Block, Borders, Paragraph, Wrap},
};
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(in crate::ui) fn footer(f: &mut Frame, ui: &Ui) {
    let mut area = f.area();
    if area.height >= 8
        && let Some((who, draft)) = ui.file_draft()
    {
        let height = draft.height().min(area.height - 6);
        let [preview, rest] = Layout::vertical([Length(height), Min(6)]).areas(area);
        draft.draw(f, who, preview);
        area = rest;
    }
    let [head, body, keys] = Layout::vertical([Length(1), Min(1), Length(1)]).areas(area);
    f.render_widget(status(ui, head.width), head);
    let narrow = head.width < 64 || area.height < 6;
    let menu = Rect {
        height: area.height.saturating_sub(1),
        y: head.y + 1,
        ..area
    };
    if ui.plan.focused() {
        // Give a short terminal's last rows to the decision and its editor.
        let area = if menu.height < 4 { area } else { menu };
        return plan::draw(f, ui, area);
    }
    if commands::picker(f, ui, menu) {
        return;
    }
    let body = queue_previews(f, &ui.queue, body);
    let block = Block::default()
        .borders(if narrow || body.height < 4 {
            Borders::NONE
        } else {
            Borders::TOP | Borders::BOTTOM
        })
        .border_style(Style::default().fg(MUTED));
    let area = block.inner(body);
    f.render_widget(block, body);
    let activity = Activity::current(ui);
    if (ui.busy() || ui.user_shell.is_some()) && ui.edit.is_empty() {
        draw_activity(f, ui, area, &activity);
    } else {
        let [icon, edit] = Layout::horizontal([Length(3), Min(0)]).areas(area);
        f.render_widget(" › ".fg(MINT).bold(), icon);
        f.render_widget(&ui.edit, edit)
    }
    f.render_widget(hints(ui, narrow, &activity), keys);
}

fn queue_previews(f: &mut Frame, queue: &queue::TurnQueue, mut body: Rect) -> Rect {
    let steering = queue
        .steering
        .first()
        .map(|(turn, _)| (turn, queue.steering.len(), "before next step"));
    let waiting = queue.items.front().map(|turn| {
        let state = if queue.paused {
            "paused"
        } else {
            "queued after answer"
        };
        (turn, queue.items.len(), state)
    });
    for (turn, count, state) in [steering, waiting].into_iter().flatten() {
        // Keep at least one row free for typing.
        if body.height < 2 {
            break;
        }
        let [row, rest] = Layout::vertical([Length(1), Min(1)]).areas(body);
        let label = format!(" {count} {state} · ").fg(GOLD);
        let room = (row.width as usize).saturating_sub(label.width());
        f.render_widget(
            Line::from(vec![label, short(&turn.draft, room).fg(MUTED)]),
            row,
        );
        body = rest;
    }
    body
}

// A running command takes priority over a slow model. The status and
// available shortcuts must refer to the same operation.
enum Activity<'a> {
    Shell(&'a str, &'a tools::ShellControl),
    Request(&'a str, String),
    Turn,
}

impl<'a> Activity<'a> {
    fn current(ui: &'a Ui) -> Self {
        if let Some((owner, shell)) = ui.shells().min_by_key(|(_, shell)| shell.remaining()) {
            return Self::Shell(owner, shell);
        }
        ui.members
            .iter()
            .filter_map(|(name, m)| m.slow_request().map(|(time, text)| (name, time, text)))
            .min_by_key(|(_, started, _)| *started)
            .map_or(Self::Turn, |(name, _, text)| Self::Request(name, text))
    }
}

fn draw_activity(f: &mut Frame, ui: &Ui, area: Rect, activity: &Activity<'_>) {
    let [top, bottom] = Layout::vertical([Length(1), Min(0)]).areas(area);
    let elapsed = match activity {
        Activity::Shell(_, shell) => shell.elapsed(),
        _ => ui.meter.time(),
    };
    let lead = ui.members.get("lead");
    let resting = matches!(activity, Activity::Turn) && lead.is_some_and(Member::resting);
    let spin = if resting {
        "◷"
    } else {
        SPINNER[(elapsed.as_millis() / 90) as usize % SPINNER.len()]
    };
    let mut text = vec![format!(" {spin} ").fg(MINT)];
    let owner = match *activity {
        Activity::Shell(name, shell) => {
            text.push(
                format!(
                    "bash {}s · {} ",
                    shell.elapsed().as_secs(),
                    shell.countdown()
                )
                .bold(),
            );
            let label = if name == "you"
                && ui
                    .user_shell
                    .as_ref()
                    .is_some_and(|s| s.sharing == shell::Sharing::Private)
            {
                "you · private"
            } else {
                name
            };
            if label != "lead" || ui.mode().is_swarm() {
                text.push(label.to_owned().fg(LILAC));
            }
            Some(name)
        }
        Activity::Request(name, ref progress) => {
            if name != "lead" || ui.mode().is_swarm() {
                text.push(format!("{name} ").fg(LILAC));
            }
            text.push(progress.as_str().bold());
            Some(name)
        }
        Activity::Turn => {
            let state = if ui.mode().is_swarm() && lead.is_none_or(Member::coordinating) {
                let mut workers = ui
                    .members
                    .iter()
                    .filter(|(name, _)| name.as_str() != "lead");
                if ui.members.len() <= 1
                    || lead.is_some_and(|m| matches!(m.phase, Phase::Assigning))
                {
                    "lead assigning"
                } else if workers.any(|(_, m)| !m.done()) {
                    "lead coordinating"
                } else {
                    "lead integrating"
                }
                .to_owned()
            } else {
                lead.map(Member::activity)
                    .unwrap_or_else(|| "working".to_owned())
            };

            text.push(format!(" {state}  ").bold());
            if !resting {
                text.push(format!("{:.0}s", elapsed.as_secs_f64()).fg(MUTED));
            }
            None
        }
    };
    for (name, m) in ui
        .members
        .iter()
        .filter(|(name, m)| name.as_str() != "lead" && !m.done() && Some(name.as_str()) != owner)
    {
        text.push(format!("   {name} ").fg(LILAC));
        text.push(short(&m.activity(), 24).fg(MUTED));
    }
    f.render_widget(Line::from(text), top);
    if let Activity::Shell(name, shell) = *activity {
        let latest =
            activity::latest(&shell.recent(), usize::from(bottom.width)).unwrap_or_else(|| {
                ui.members.get(name).map_or_else(
                    || "Waiting for output".to_owned(),
                    |member| member.state().to_owned(),
                )
            });
        f.render_widget(Line::from(format!(" {latest}")).fg(MUTED), bottom);
    } else if let Some(m) = lead
        && let Some(line) = m
            .transcript
            .preview(ui.thinking, usize::from(bottom.width) * 2)
    {
        let preview = Paragraph::new(line).wrap(Wrap { trim: false });
        let top = preview
            .line_count(bottom.width.max(1))
            .saturating_sub(usize::from(bottom.height));
        f.render_widget(
            preview.scroll((top.try_into().unwrap_or(u16::MAX), 0)),
            bottom,
        )
    }
}
fn hints(ui: &Ui, narrow: bool, activity: &Activity<'_>) -> Line<'static> {
    // A slash only starts a command in an empty editor.
    let switch = if ui.edit.is_empty() { "/decide" } else { "^G" };
    if !ui.hint.is_empty() {
        Line::from(ui.hint.clone()).fg(GOLD)
    } else if let Some(timer) = ui.inputs.front().and_then(Prompt::countdown) {
        Line::from(format!(
            " {switch} question · {timer} · Enter steer · Tab queue"
        ))
        .fg(GOLD)
    } else if matches!(ui.plan, plan::PlanPrompt::Deferred(_)) && ui.shell_draft().is_none() {
        Line::from(format!(" Plan ready · {switch}")).fg(GOLD)
    } else if let Some(sharing) = ui.shell_draft() {
        let scope = ui.shell_scope();
        let share = sharing.label();
        Line::from(format!(
            " Enter run · {scope} · {share} · Esc {}",
            if ui.user_shell.is_some() {
                "stop command"
            } else if ui.busy() {
                "stop run"
            } else {
                "clear draft"
            }
        ))
        .fg(LILAC)
    } else if ui.user_shell.is_some() {
        Line::from(" Esc stop your command · /timeout you N").fg(GOLD)
    } else if ui.busy()
        && let Some(cmd) = ui.literal_command()
    {
        Line::from(format!(
            " {cmd} is text · Tab queues {:?} · Enter steers",
            ui.queued_mode()
        ))
        .fg(GOLD)
    } else if !ui.inputs.is_empty() {
        Line::from(format!(
            " {switch} question · Esc stop · Enter steer · Tab queue"
        ))
        .fg(GOLD)
    } else if ui.queue.paused && !ui.busy() {
        Line::from(" /queue · ⌥↓ resume · Esc clear draft").fg(GOLD)
    } else if ui.busy() && !ui.edit.is_empty() {
        Line::from(" Enter steer · Tab queue · Esc stop").fg(GOLD)
    } else if !ui.queue.items.is_empty() {
        Line::from(" /queue · ⌥↑ recall last · Esc stop & pause").fg(GOLD)
    } else if matches!(activity, Activity::Shell(..)) {
        Line::from(
            " Esc stop · Enter steer · Tab queue · /kill [name] · /timeout name N · ^O activity",
        )
        .fg(GOLD)
    } else if ui.busy() && matches!(activity, Activity::Request(..)) {
        Line::from(" Enter steer · Tab queue · /retry [name] · ^O activity · Esc stop").fg(GOLD)
    } else if !ui.busy() && !ui.edit.is_empty() {
        Line::from(" Esc clear draft · Enter send · /help").fg(MUTED)
    } else if narrow {
        Line::from(if ui.busy() {
            " Enter steer · Tab queue · Esc stop"
        } else if !ui.images.is_empty() {
            " Return send · ⌫ remove · /detach all"
        } else {
            " /help · ^O activity · /history"
        })
        .fg(MUTED)
    } else {
        let mut hints = vec![" /help".fg(MUTED)];
        if ui.busy() {
            hints.push("   Enter steer · Tab queue · Esc stop".fg(GOLD))
        } else {
            hints.push("   ! shell   ⇧Tab mode   ^R history".fg(MUTED))
        }
        hints.push(
            format!("   ^T thinking {}", if ui.thinking { "on" } else { "off" })
                .fg(if ui.thinking { LILAC } else { MUTED }),
        );
        hints.push("   ^O activity   ⌥T tasks".fg(MUTED));
        Line::from(hints)
    }
}
