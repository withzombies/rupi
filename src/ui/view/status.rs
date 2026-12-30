//! The inline editor and every full-screen panel share the same status line.
use super::*;
use ratatui::text::Span;

pub(super) fn status(ui: &Ui, width: u16) -> Line<'static> {
    let mode = ui.mode();
    let (label, color) = if mode == Mode::Plan {
        ("plan", LILAC)
    } else {
        match ui.settings.access {
            Access::Read => ("read", MUTED),
            Access::Ask => ("ask", MINT),
            Access::Write => ("auto", GOLD),
            Access::All => ("yolo", Color::LightRed),
        }
    };
    let narrow = width < 64;
    let mut spans = vec![
        " rupi ".fg(MINT).bold(),
        format!(" {label} ").fg(INK).bg(color).bold(),
    ];
    if mode != Mode::Plan {
        spans.push(format!(" {mode:?}").fg(LILAC));
    }
    if mode != Mode::Plan && matches!(ui.settings.access, Access::Ask | Access::All) {
        if ui.settings.workspace.shell_sandbox() {
            spans.push(" sandbox".fg(MUTED));
        } else {
            spans.push(" host".fg(GOLD));
        }
    }
    if ui.context.tokens() > 0
        && let Some(budget) = ui.budget()
    {
        let pct = budget.percent;
        if budget.warn() {
            if narrow {
                let warning = " /compact".fg(Color::LightRed);
                if spans.iter().map(Span::width).sum::<usize>() + warning.width() > width as usize {
                    spans.remove(0); // The application name can give way to a warning.
                }
                spans.push(warning);
            } else {
                spans.push(format!(" ~{pct}% ctx · /compact").fg(Color::LightRed));
            }
        } else if !narrow {
            let reserve = budget.reserve;
            spans.push(format!(" ~{pct}% ctx +{reserve} out").fg(MUTED));
        }
    }
    let jobs = ui.session.jobs.running();
    if jobs > 0 {
        spans.push(format!("  {jobs} bg · /jobs").fg(LILAC));
    }
    if ui.staged.len() > 0 {
        let noun = if ui.staged.len() == 1 {
            "command"
        } else {
            "commands"
        };
        spans.push(format!("  {} {noun} staged", ui.staged.len()).fg(LILAC));
    }
    if ui.settings.search.is_some() && !narrow {
        spans.push("  web".fg(MINT));
    }
    if !ui.images.is_empty() {
        for i in 1..=ui.images.len() {
            spans.push(format!(" [image #{i}]").fg(LILAC))
        }
    }
    worker_progress(ui, narrow, &mut spans);
    if !ui.session.todos.is_empty() {
        let done = ui
            .session
            .todos
            .iter()
            .filter(|t| t.status == Status::Completed)
            .count();
        let suffix = " checklist";
        spans.push(format!("  {done}/{}{suffix}", ui.session.todos.len()).fg(GOLD))
    }
    let time = ui.meter.time().as_secs_f64();
    if time > 0.0 && (!narrow || ui.busy()) {
        let (tokens, mark) = ui.output_tokens();
        if tokens > 0 {
            let rate = tokens as f64 / time.max(0.1);
            let speed = if narrow {
                format!("  {mark}{rate:.0} t/s")
            } else {
                format!("  {mark}{rate:.1} tok/s")
            };
            spans.push(speed.fg(MINT))
        }
    }
    if narrow && ui.busy() {
        let mut left = width as usize;
        spans.retain(|span| {
            if span.width() > left {
                return false;
            }
            left -= span.width();
            true
        });
        return Line::from(spans);
    }
    if !narrow
        && let Some(choice) = &ui.choice
        && let Some(effort) = choice
            .endpoint
            .reasoning_effort()
            .filter(|e| *e != Effort::Default)
    {
        let label = if mode == Mode::Plan && choice.endpoint.effort.is_none() {
            "auto"
        } else {
            effort.label()
        };
        spans.push(format!("  {label} effort").fg(LILAC))
    }
    spans.push("  ·  ".fg(MUTED));
    spans.push(
        ui.choice
            .as_ref()
            .map(|c| {
                if narrow {
                    clean(&c.id)
                } else {
                    clean(&c.label())
                }
            })
            .unwrap_or_else(|| "no model · /models to refresh".into())
            .fg(MUTED),
    );
    Line::from(spans)
}

fn worker_progress(ui: &Ui, narrow: bool, spans: &mut Vec<Span<'static>>) {
    let mut total = 0;
    let mut active = 0;
    let mut failed = 0;
    for (name, worker) in &ui.members {
        if matches!(name.as_str(), "lead" | "review") {
            continue;
        }
        total += 1;
        if worker.failed() {
            failed += 1;
        } else if !worker.done() {
            active += 1;
        }
    }
    // Prioritize worker progress over throughput on narrow screens.
    if total > 0 && (!narrow || ui.busy()) {
        let noun = if total == 1 { "worker" } else { "workers" };
        let count = if narrow {
            format!("  {active}/{total}w")
        } else if ui.busy() {
            format!("  {active}/{total} {noun} active")
        } else {
            format!("  {total} {noun}")
        };
        spans.push(count.fg(LILAC));
        if failed > 0 {
            let warning = if narrow {
                format!(" !{failed}")
            } else {
                format!("  {failed} failed")
            };
            spans.push(warning.fg(Color::LightRed));
        }
    }
}
