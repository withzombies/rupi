use super::*;
use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint::*, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};
use std::io::{Stdout, stdout};
type Term = Terminal<CrosstermBackend<Stdout>>;
pub(super) const MINT: Color = Color::Rgb(77, 201, 169);
pub(super) const MUTED: Color = Color::Rgb(131, 146, 164);
pub(super) const LILAC: Color = Color::Rgb(169, 148, 240);
pub(super) const GOLD: Color = Color::Rgb(232, 172, 84);
const INK: Color = Color::Rgb(24, 34, 42);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableBracketedPaste, Show);
        let _ = terminal::disable_raw_mode();
    }
}
pub(super) struct Screen {
    main: inline::Inline,
    overlay: Option<Term>,
    _guard: Guard,
}
impl Screen {
    pub fn new() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Guard;
        execute!(stdout(), DisableMouseCapture, EnableBracketedPaste)?;
        Ok(Self {
            main: inline::Inline::default(),
            overlay: None,
            _guard: guard,
        })
    }
    fn close_panel(&mut self) -> Result<()> {
        if self.overlay.take().is_some() {
            execute!(stdout(), LeaveAlternateScreen)?;
            self.main.invalidate()
        }
        Ok(())
    }
    pub fn draw(&mut self, ui: &mut Ui) -> Result<()> {
        if ui.panel != Panel::None {
            if self.overlay.is_none() {
                let mut term = Terminal::new(CrosstermBackend::new(stdout()))?;
                execute!(stdout(), EnterAlternateScreen)?;
                term.clear()?;
                self.overlay = Some(term);
            }
            self.overlay.as_mut().unwrap().draw(|f| panel(f, ui))?;
            return Ok(());
        }
        self.close_panel()?;
        self.main.draw(ui)?;
        Ok(())
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.close_panel();
        let _ = execute!(
            stdout(),
            crossterm::style::Print("\r"),
            terminal::Clear(terminal::ClearType::FromCursorDown)
        );
    }
}
fn status(ui: &Ui, width: u16) -> Line<'static> {
    let mode = if ui.busy() { ui.active } else { ui.mode };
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
    if ui.context.tokens > 0
        && let Some((limit, reserve)) = ui.budget()
    {
        let pct = ui.context.tokens.saturating_mul(100) / limit;
        if pct >= 80 {
            spans.push(format!(" ~{pct}% ctx · /compact").fg(Color::LightRed));
        } else if !narrow {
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
    let mut total = 0;
    let mut active = 0;
    let mut failed = 0;
    for (name, worker) in &ui.members {
        if matches!(name.as_str(), "lead" | "review") {
            continue;
        }
        total += 1;
        if worker.failed {
            failed += 1;
        } else if !worker.done {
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
        let pending: usize = ui.members.values().map(|m| m.estimate).sum();
        let tokens = ui.meter.tokens + pending.div_ceil(4) as u64;
        let mark = if ui.meter.estimated || pending > 0 {
            "~"
        } else {
            ""
        };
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
pub(super) fn footer(f: &mut Frame, ui: &Ui) {
    let [head, body, keys] = Layout::vertical([Length(1), Min(1), Length(1)]).areas(f.area());
    f.render_widget(status(ui, head.width), head);
    let narrow = head.width < 64 || f.area().height < 6;
    let menu = Rect {
        height: f.area().height.saturating_sub(1),
        y: head.y + 1,
        ..f.area()
    };
    if commands::picker(f, ui, menu) {
        return;
    }
    let body = if let Some((turn, _)) = ui.queue.steering.first()
        && body.height >= 2
    {
        let [row, rest] = Layout::vertical([Length(1), Min(1)]).areas(body);
        f.render_widget(
            format!(
                " {} before next step · {}",
                ui.queue.steering.len(),
                short(&turn.draft, row.width as usize)
            )
            .fg(GOLD),
            row,
        );
        rest
    } else {
        body
    };
    let body = if let Some(next) = ui.queue.items.front()
        && body.height >= 2
    {
        let [queued, rest] = Layout::vertical([Length(1), Min(1)]).areas(body);
        let state = if ui.queue.paused {
            "paused"
        } else {
            "queued after answer"
        };
        f.render_widget(
            Line::from(vec![
                format!(" {} {state} · ", ui.queue.items.len()).fg(GOLD),
                short(&next.draft, queued.width as usize).fg(MUTED),
            ]),
            queued,
        );
        rest
    } else {
        body
    };
    let block = Block::default()
        .borders(if narrow || body.height < 4 {
            Borders::NONE
        } else {
            Borders::TOP | Borders::BOTTOM
        })
        .border_style(Style::default().fg(MUTED));
    let area = block.inner(body);
    f.render_widget(block, body);
    let running = ui.shells().min_by_key(|(_, shell)| shell.remaining());
    let slowest = ui
        .members
        .iter()
        .filter_map(|(name, m)| Some((name, m.request?, m.slow_request()?)))
        .min_by_key(|(_, started, _)| *started);
    if (ui.busy() || ui.user_shell.is_some()) && ui.edit.is_empty() {
        let [top, bottom] = Layout::vertical([Length(1), Min(0)]).areas(area);
        let elapsed = running.map_or_else(|| ui.meter.time(), |(_, shell)| shell.elapsed());
        let spin = SPINNER[(elapsed.as_millis() / 90) as usize % SPINNER.len()];
        let lead = ui.members.get("lead");
        let mut state = lead.map(|m| m.state.as_str()).unwrap_or("working");
        if ui.active == Mode::Swarm
            && matches!(
                state.split_whitespace().next(),
                Some("working" | "thinking" | "replying" | "board" | "subagent")
            )
        {
            let mut workers = ui
                .members
                .iter()
                .filter(|(name, _)| name.as_str() != "lead");
            state = if ui.members.len() <= 1 {
                "lead assigning"
            } else if workers.any(|(_, m)| !m.done) {
                "lead coordinating"
            } else {
                "lead integrating"
            }
        }
        let mut text = vec![format!(" {spin} ").fg(MINT)];
        if let Some((name, shell)) = running {
            text.push(
                format!(
                    "bash {}s · {}s left ",
                    shell.elapsed().as_secs(),
                    shell.remaining().as_millis().div_ceil(1000)
                )
                .bold(),
            );
            let label = if name == "you" && ui.user_shell.as_ref().is_some_and(|s| s.private) {
                "you · private"
            } else {
                name
            };
            if label != "lead" || ui.active == Mode::Swarm {
                text.push(label.to_owned().fg(LILAC));
            }
        } else if let Some((name, _, progress)) = &slowest {
            if name.as_str() != "lead" || ui.active == Mode::Swarm {
                text.push(format!("{name} ").fg(LILAC));
            }
            text.push(progress.clone().bold());
        } else {
            text.push(format!(" {state}  ").bold());
            text.push(format!("{:.0}s", elapsed.as_secs_f64()).fg(MUTED));
        }
        for (name, m) in ui.members.iter().filter(|(name, m)| {
            name.as_str() != "lead"
                && !m.done
                && running.is_none_or(|(owner, _)| owner != name.as_str())
                && (running.is_some() || slowest.as_ref().is_none_or(|(owner, ..)| owner != name))
        }) {
            text.push(format!("   {name} ").fg(LILAC));
            text.push(short(&m.activity(), 24).fg(MUTED));
        }
        f.render_widget(Line::from(text), top);
        if let Some((name, shell)) = running {
            let recent = shell.recent();
            let latest = recent
                .rsplit(['\r', '\n'])
                .find(|l| !l.trim().is_empty())
                .map(|s| short(s, usize::from(bottom.width)))
                .unwrap_or_else(|| {
                    ui.members.get(name).map_or_else(
                        || "Waiting for output".to_owned(),
                        |member| member.state.clone(),
                    )
                });
            f.render_widget(Line::from(format!(" {latest}")).fg(MUTED), bottom);
        } else if let Some(m) = lead
            && (!m.thinking || ui.thinking)
        {
            let s = &m.partial[m.partial.ceil_char_boundary(
                m.partial
                    .len()
                    .saturating_sub(usize::from(bottom.width) * 2),
            )..];
            let line = if m.thinking {
                format!("  ┊ {s}").fg(MUTED).italic()
            } else {
                s.to_string().fg(Color::Reset)
            };
            f.render_widget(Paragraph::new(line).wrap(Wrap { trim: false }), bottom)
        }
    } else {
        let [icon, edit] = Layout::horizontal([Length(3), Min(0)]).areas(area);
        f.render_widget(" › ".fg(MINT).bold(), icon);
        f.render_widget(&ui.edit, edit)
    }
    let mut hints = vec![" /help".fg(MUTED)];
    if ui.busy() {
        hints.push("   Enter steer · Tab queue · Esc stop".fg(GOLD))
    } else {
        hints.push("   ! shell   ⇧Tab mode   ^R history".fg(MUTED))
    }
    hints.push(
        format!("   ^T thinking {}", if ui.thinking { "on" } else { "off" }).fg(if ui.thinking {
            LILAC
        } else {
            MUTED
        }),
    );
    hints.push("   ⌥A agents   ⌥T tasks".fg(MUTED));
    f.render_widget(
        if !ui.hint.is_empty() {
            Line::from(ui.hint.clone()).fg(GOLD)
        } else if ui.shell_draft() {
            let scope = if ui.settings.workspace.shell_sandbox() {
                "sandbox"
            } else {
                "host"
            };
            let share = if ui.edit.lines()[0].starts_with("!!") {
                "private"
            } else {
                "share with next message"
            };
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
        } else if !ui.inputs.is_empty() {
            Line::from(" F2 question · Esc stop · Enter steer · Tab queue").fg(GOLD)
        } else if ui.queue.paused && !ui.busy() {
            Line::from(" /queue · ⌥↓ resume · Esc clear draft").fg(GOLD)
        } else if ui.busy() && !ui.edit.is_empty() {
            Line::from(" Enter steer · Tab queue · Esc stop").fg(GOLD)
        } else if !ui.queue.items.is_empty() {
            Line::from(" /queue · ⌥↑ recall last · Esc stop & pause").fg(GOLD)
        } else if running.is_some() {
            Line::from(
                " Esc stop · Enter steer · Tab queue · /kill [name] · /timeout name N · ⌥A agents",
            )
            .fg(GOLD)
        } else if ui.busy() && slowest.is_some() {
            Line::from(" Enter steer · Tab queue · /retry [name] · ⌥A agents · Esc stop").fg(GOLD)
        } else if !ui.busy() && !ui.edit.is_empty() {
            Line::from(" Esc clear draft · Enter send · /help").fg(MUTED)
        } else if narrow {
            Line::from(if ui.busy() {
                " Enter steer · Tab queue · Esc stop"
            } else if !ui.images.is_empty() {
                " Return send · ⌫ remove · /detach all"
            } else {
                " /help · /copy · /attach · /history"
            })
            .fg(MUTED)
        } else {
            Line::from(hints)
        },
        keys,
    )
}

fn choices(f: &mut Frame, area: Rect, items: Vec<Line<'static>>, index: usize) {
    let mut state = ListState::default().with_selected(Some(index));
    let list = List::new(items.into_iter().map(ListItem::new))
        .highlight_symbol(" › ")
        .highlight_style(Style::new().bg(MINT).fg(INK).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, area, &mut state)
}
fn detail(f: &mut Frame, area: Rect, lines: Vec<Line<'static>>, scroll: &mut usize) {
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max = p
        .line_count(area.width.max(1))
        .saturating_sub(area.height as usize);
    let pos = (*scroll).min(max);
    if *scroll != usize::MAX {
        *scroll = pos
    }
    f.render_widget(p.scroll((pos.min(u16::MAX as usize) as u16, 0)), area)
}
const HELP: &[(&str, &str)] = &[
    (
        "/changes · /review",
        "Show the last turn diff or review it read-only",
    ),
    (
        "/scope",
        "Preview parent instructions and Git scope · repo or local",
    ),
    (
        "/logs on",
        "Retain logs · /logs #1 query · /logs off clears them",
    ),
    (
        "/fork",
        "Copy conversation · --worktree NAME also creates a branch",
    ),
    (
        "/queue save on",
        "Recover waiting text prompts paused on resume",
    ),
    (
        "/queue",
        "List waiting turns · pause, resume, edit N text or remove N",
    ),
    (
        "/context",
        "See project files and input estimate · full or default",
    ),
    (
        "/compact",
        "Shorten history locally · /compact undo restores it",
    ),
    (
        "/bg COMMAND",
        "Run shared background Bash · /jobs lists commands",
    ),
    (
        "/jobs #1",
        "Inspect output · /kill #1 stops it · /timeout #1 300 extends it",
    ),
    (
        "!cmd / !!cmd",
        "Run Bash now. ! shares with your next message. !! stays private.",
    ),
    (
        "/",
        "Choose with arrows, a number or Tab. Available during work.",
    ),
    (
        "/suggest on",
        "Request a follow-up draft · Tab or /next to accept",
    ),
    (
        "/copy · Ctrl-Y",
        "Copy selection or latest answer. /copy code copies the first fenced block.",
    ),
    (
        "Paste · Ctrl-V",
        "Paste text or an image. In Rex use Paste or Compose.",
    ),
    (
        "/attach PATH",
        "Review and attach a picture. /detach removes the last one.",
    ),
    (
        "/vision",
        "Check image support. /vision on confirms unknown models.",
    ),
    (
        "Enter during work",
        "Send a message to the lead between steps.",
    ),
    (
        "Tab during work",
        "Queue a separate turn. In persistent mode, chat runs after the current answer, before more automatic work.",
    ),
    (
        "Alt-Up / Alt-Down",
        "Recall newest queued turn / resume a paused queue.",
    ),
    ("Alt-A / B / T", "Open agents, board or tasks."),
    (
        "/select",
        "Freeze output and select text. In /agents use c.",
    ),
    (
        "/copy error",
        "Copy the latest failure. /copy prompt copies your last task.",
    ),
    (
        "/post [@name] text",
        "Message the running swarm. On the board press m.",
    ),
    (
        "Board 1/2/3",
        "Select roster, posts or detail · p filter · f follow",
    ),
    ("Board z / o / c", "Zoom message, open worker, copy post"),
    ("/stop", "Cancel a run, keeping completed edits"),
    (
        "/retry [name]",
        "Discard one unfinished model reply and retry with current settings",
    ),
    (
        "/kill [name]",
        "Stop one bash command and let the agent continue",
    ),
    (
        "/timeout",
        "Show timers · SECONDS or default for new commands",
    ),
    (
        "/timeout name N",
        "Give a running command N seconds from now",
    ),
    (
        "Ctrl-X",
        "Copy the highlighted history item, session prompt, post or agent transcript",
    ),
    (
        "Ctrl-U / K / W",
        "Clear to start, end or previous word. Ctrl-Y restores.",
    ),
    (
        "Up / Down",
        "Recall a prompt or restore your draft · also Ctrl-P / Ctrl-N",
    ),
    (
        "Ctrl-R",
        "Search session history · repeat to go farther back",
    ),
    (
        "Tab / Ctrl-J",
        "Complete a path or command / insert a newline (also Alt-Enter)",
    ),
    (
        "Ctrl-A / Ctrl-E",
        "Beginning or end of the current line · Ctrl-B / Ctrl-F move a character",
    ),
    (
        "Ctrl-C / Ctrl-V",
        "Copy selected text or paste · Cmd-C / Cmd-V when forwarded",
    ),
    (
        "Shift-Tab",
        "Previous option in a question. Otherwise cycle permissions.",
    ),
    ("Ctrl-T", "Toggle provider thinking blocks"),
    (
        "/effort low",
        "Set effort · auto for rupi's profile · none for direct · default for server settings",
    ),
    ("Alt-A / Alt-B", "Browse agents / swarm messages"),
    ("Alt-T / Alt-M", "Task list / model picker"),
    ("Esc / Ctrl-C", "Back, cancel a run or clear the prompt"),
    ("/plan", "Inspect only · no execution or writes"),
    ("/chat", "Return to ordinary conversation"),
    ("/goal", "Continue through verification or a blocker"),
    (
        "/persistent",
        "Review progress and execute useful follow-ups",
    ),
    ("/swarm", "Coordinate independent workers on a shared board"),
    (
        "/agents /board /todo",
        "Browse activity with Tab, arrows and Page Up/Down",
    ),
    ("/read /ask", "Read only / approve changes individually"),
    ("/auto /yolo", "Approve file edits / also allow Bash"),
    (
        "/sandbox",
        "Bash isolation on/off · add, read, toolchain, loopback, reset",
    ),
    ("/model /models", "Pick an HTTP model / refresh discovery"),
    (
        "/limits /tokens N",
        "Show limits or set the budget for new requests, even during work",
    ),
    ("/thinking on|off", "Control display of thinking blocks"),
    ("/sessions", "Choose a conversation from this workspace"),
    ("/resume ID", "Open a saved conversation by ID"),
    ("/restart", "Reload the current or most recent session"),
    ("/new /clear", "Start fresh and keep saved conversations"),
    ("/quit", "Exit"),
    ("", "Modes with a task apply once. Bare modes persist."),
    ("", "Rates combine all agents. ~ means estimated tokens."),
];
fn panel(f: &mut Frame, ui: &mut Ui) {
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
    if !ui.commands.live().is_empty() {
        commands::picker(
            f,
            ui,
            Rect {
                y: title.y,
                height: area.height.saturating_sub(1),
                ..area
            },
        );
        return;
    }
    if ui.panel == Panel::Board {
        board::draw(
            f,
            ui,
            Rect {
                y: title.y,
                height: area.height.saturating_sub(1),
                ..area
            },
        );
        return;
    }
    let (name, help) = match ui.panel {
        Panel::Import => ("Review image upload", "Enter accept   Esc cancel"),
        Panel::Help => ("Keyboard & commands", "↑ ↓ scroll"),
        Panel::Agents => (
            "Agents",
            "↑ ↓ select   PgUp PgDn scroll   End follow   c copy text",
        ),
        Panel::Board => ("Swarm board", "PgUp PgDn scroll   Tab tasks"),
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
        _ => return,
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
            Panel::Question if ui.inputs.front().is_some_and(|p| p.permission) => {
                " Esc deny · F2 message · Enter select"
            }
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
                if ui.inputs[0].permission {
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
            HELP.iter()
                .map(|(key, help)| {
                    let k = if narrow {
                        format!(" {key}  ")
                    } else {
                        format!(" {key:<22}")
                    };
                    Line::from(vec![k.fg(MINT), Span::raw(*help)])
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
            if let Some((name, m)) = ui.members.iter().nth(ui.index) {
                let [status, transcript] = Layout::vertical([Length(1), Min(0)]).areas(right);
                f.render_widget(
                    Line::from(format!("  {}", m.activity())).fg(MINT).bold(),
                    status,
                );
                let mut lines = Vec::new();
                lines.extend(
                    m.lines
                        .iter()
                        .filter(|l| ui.thinking || !l.style.add_modifier.contains(Modifier::ITALIC))
                        .cloned(),
                );
                if !m.thinking || ui.thinking {
                    lines.push(Line::from(m.partial.clone()))
                }
                if let Some(shell) = m.shell.as_ref().filter(|s| s.active()) {
                    lines.extend(
                        clean(&shell.recent())
                            .lines()
                            .map(|s| Line::from(s.to_owned()).fg(MUTED)),
                    );
                    lines.push(
                        Line::from(format!(
                            "{}s left · /kill {name} · /timeout {name} N",
                            shell.remaining().as_millis().div_ceil(1000)
                        ))
                        .fg(GOLD),
                    );
                }
                detail(f, transcript, lines, &mut ui.scroll)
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
                Length(if p.permission { 1 } else { 3 }),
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
                        if !p.permission {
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
                        Line::from(if p.permission {
                            o.clone()
                        } else {
                            format!("{}  {o}", i + 1)
                        })
                    })
                    .collect(),
                ui.index,
            );
            if p.permission {
                f.render_widget(" y allow once   n deny   / mode".fg(GOLD), answer)
            } else {
                f.render_widget(&ui.answer, answer)
            }
        }
        Panel::None => (),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    pub(in crate::ui) fn ui() -> Ui {
        let settings = Settings {
            workspace: Workspace::new(".").unwrap(),
            access: Access::Ask,
            workers: 4,
            max_steps: 8,
            search: None,
        };
        Ui::new(settings, Mode::Chat, None, Catalog::default(), false)
    }
    pub(in crate::ui) fn render(ui: &mut Ui, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            if ui.panel == Panel::None {
                footer(f, ui)
            } else {
                panel(f, ui)
            }
        })
        .unwrap();
        t.backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect()
    }
    #[test]
    fn a_failed_worker_has_a_distinct_status_until_its_next_assignment() {
        let mut u = ui();
        u.active = Mode::Swarm;
        u.update("dev".into(), Update::Start("test".into()));
        u.update(
            "dev".into(),
            Update::WorkerFailed("inference unavailable".into()),
        );
        u.update("dev".into(), Update::Done);
        let text = u
            .pending
            .iter()
            .map(ToString::to_string)
            .collect::<String>();
        assert!(text.contains("inference unavailable") && !text.contains("✓ dev"));
        assert_eq!(u.last_error, "inference unavailable");
        assert!(u.members["dev"].done);
        u.open(Panel::Board);
        assert!(render(&mut u, 100, 20).contains("! dev  failed"));
        u.update("dev".into(), Update::Start("try again".into()));
        assert!(render(&mut u, 100, 20).contains("● dev  working"));
    }
    #[tokio::test(start_paused = true)]
    async fn swarm_status_shows_active_workers_and_failures_on_a_phone() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        u.active = Mode::Swarm;
        u.meter.started = Some(Instant::now());
        u.meter.tokens = 500;
        u.update(
            "lead".into(),
            Update::Tool(Call {
                id: "wait".into(),
                name: "board".into(),
                args: serde_json::json!({"wait":120}),
            }),
        );
        for name in ["backend", "client", "tests"] {
            u.update(name.into(), Update::Start("implement".into()));
        }
        u.update("client".into(), Update::Done);
        u.update(
            "tests".into(),
            Update::WorkerFailed("lost connection".into()),
        );
        u.update("tests".into(), Update::Done);
        let screen = render(&mut u, 40, 5);
        assert!(screen.contains("1/3w") && screen.contains("!1"), "{screen}");
        assert!(screen.contains("lead coordinating"), "{screen}");
        let wide = render(&mut u, 100, 6);
        assert!(
            wide.contains("1/3 workers active") && wide.contains("1 failed"),
            "{wide}"
        );
        u.update("tests".into(), Update::Start("retry".into()));
        let retry = render(&mut u, 40, 5);
        assert!(retry.contains("2/3w") && !retry.contains("!1"), "{retry}");
        u.update("backend".into(), Update::Done);
        u.update("tests".into(), Update::Done);
        let integrating = render(&mut u, 40, 5);
        assert!(
            integrating.contains("0/3w") && integrating.contains("lead integrating"),
            "{integrating}"
        );
        u.cancel();
    }
    #[tokio::test(start_paused = true)]
    async fn slow_requests_are_distinct_from_elapsed_turn_time_and_never_reveal_reasoning() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        u.active = Mode::Swarm;
        u.update("docs".into(), Update::Start("review docs".into()));
        u.update(
            "docs".into(),
            Update::Inference(
                tokio::time::Instant::now(),
                tokio::sync::oneshot::channel().0,
            ),
        );
        assert!(!render(&mut u, 40, 5).contains("waiting"));
        tokio::time::advance(Duration::from_secs(74)).await;
        assert!(render(&mut u, 40, 5).contains("docs model 74s"));
        u.open(Panel::Agents);
        let pending = render(&mut u, 40, 12);
        assert!(
            pending.contains("model 74s") && pending.contains("waiting"),
            "{pending}"
        );
        u.open(Panel::Board);
        assert!(render(&mut u, 40, 20).contains("model 74s"));
        u.update("docs".into(), Update::Text("secret".repeat(512), true));
        u.open(Panel::Agents);
        let generating = render(&mut u, 40, 12);
        assert!(
            generating.contains("thinking 74s") && generating.contains("3.0 KiB"),
            "{generating}"
        );
        assert!(!generating.contains("secret"));
        u.update("docs".into(), Update::Usage(Some(120), 3072));
        assert!(!render(&mut u, 40, 12).contains("74s"));
        u.cancel();
    }
    #[test]
    fn panels_render_and_switch_at_small_sizes() {
        let mut ui = ui();
        ui.update("worker".into(), Update::Start("Review docs".into()));
        ui.update(
            "worker".into(),
            Update::Text("thinking detail".into(), true),
        );
        ui.update("worker".into(), Update::Usage(Some(15), 0));
        ui.open(Panel::Agents);
        let text = render(&mut ui, 90, 22);
        assert!(text.contains("Review docs"));
        assert!(!text.contains("thinking detail"));
        ui.key(KeyEvent::new(K::Char('t'), Mod::CONTROL));
        assert!(render(&mut ui, 90, 22).contains("thinking detail"));
        ui.key(KeyEvent::new(K::Tab, Mod::NONE));
        assert!(render(&mut ui, 90, 22).contains("Swarm board"));
        for p in [
            Panel::None,
            Panel::Help,
            Panel::Board,
            Panel::Agents,
            Panel::Models,
            Panel::Sandbox,
            Panel::Todos,
            Panel::History,
            Panel::Sessions,
        ] {
            ui.open(p);
            for (w, h) in [(16, 5), (40, 10), (90, 25)] {
                render(&mut ui, w, h);
            }
        }
    }
    #[test]
    fn approvals_and_user_questions_queue_separately() {
        let mut u = ui();
        let (tx, mut one) = tokio::sync::oneshot::channel();
        let (tx2, mut two) = tokio::sync::oneshot::channel();
        for (answer, permission) in [(tx, false), (tx2, true)] {
            u.update(
                "worker".into(),
                Update::Input(Prompt {
                    title: "Question".into(),
                    options: vec!["Deny".into(), "Allow once".into()],
                    permission,
                    answer,
                }),
            );
        }
        u.key(KeyEvent::new(K::Char('y'), Mod::NONE));
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(one.try_recv().unwrap().as_deref(), Some("y"));
        assert!(render(&mut u, 80, 24).contains("allow once"));
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(two.try_recv().unwrap().as_deref(), Some("Deny"));
        assert!(u.panel == Panel::None)
    }
}
#[cfg(test)]
mod live_tests {
    use super::tests::{render, ui};
    use super::*;
    #[test]
    fn joining_workers_preserve_the_selected_transcript_even_during_approval() {
        let mut u = ui();
        u.update("tests".into(), Update::Start("regression cases".into()));
        u.open(Panel::Agents);
        u.scroll = 3;
        u.update("api".into(), Update::Start("implementation".into()));
        assert_eq!(u.members.keys().nth(u.index).unwrap(), "tests");

        let (answer, mut rx) = tokio::sync::oneshot::channel();
        u.update(
            "api".into(),
            Update::Input(Prompt {
                title: "Compile?".into(),
                permission: true,
                options: vec!["Deny".into(), "Allow once".into()],
                answer,
            }),
        );
        u.update("docs".into(), Update::Start("guide".into()));
        u.answer(false);
        assert_eq!(rx.try_recv().unwrap().as_deref(), Some("Deny"));
        assert!(u.panel == Panel::Agents);
        assert_eq!(u.members.keys().nth(u.index).unwrap(), "tests");
        assert_eq!(u.scroll, 3);
    }

    #[test]
    fn opening_a_user_post_shows_the_message_without_selecting_another_author() {
        let mut u = ui();
        u.active = Mode::Swarm;
        u.update("dev".into(), Update::Start("implementation".into()));
        u.update(
            "you".into(),
            Update::Post(Post {
                from: "you".into(),
                to: Some("dev".into()),
                message: "preserve the API".into(),
            }),
        );
        u.open(Panel::Board);
        u.key(KeyEvent::new(K::Char('o'), Mod::NONE));
        assert!(u.panel == Panel::Board);
        let text = render(&mut u, 40, 22);
        assert!(
            text.contains("preserve the API") && !text.contains("Roster"),
            "{text}"
        );
    }

    #[test]
    fn board_roster_filter_follow_and_zoom() {
        let mut u = ui();
        u.update("alpha".into(), Update::Start("Test".into()));
        u.update("beta".into(), Update::Start("Docs".into()));
        for name in ["alpha", "beta"] {
            u.update(
                name.into(),
                Update::Post(Post {
                    from: name.into(),
                    to: Some("lead".into()),
                    message: format!("{name} status"),
                }),
            );
        }
        u.open(Panel::Board);
        for w in [40, 110] {
            let text = render(&mut u, w, 24);
            for s in ["Roster", "Posts", "Message", "beta status"] {
                assert!(text.contains(s), "{s} absent")
            }
        }
        for k in ['1', 'j', 'p'] {
            u.key(KeyEvent::new(K::Char(k), Mod::NONE));
        }
        let text = render(&mut u, 90, 24);
        assert!(text.contains("alpha status") && !text.contains("beta status"));
        u.key(KeyEvent::new(K::Char('z'), Mod::NONE));
        assert!(!render(&mut u, 40, 24).contains("Roster"));
    }
    #[tokio::test]
    async fn permissions_cannot_unlock_a_running_plan_and_preserve_other_modes() {
        let mut u = ui();
        u.submit("/plan");
        u.active = u.mode;
        assert_eq!(u.active, Mode::Plan);
        u.job = Some(tokio::spawn(std::future::pending()));
        let (tx, rx) = tokio::sync::watch::channel(Access::Ask);
        u.commands.control = Some(tx);
        for c in "/yolo".chars() {
            u.key(KeyEvent::new(K::Char(c), Mod::NONE));
        }
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(*rx.borrow(), Access::Ask);
        assert_eq!(u.settings.access, Access::Ask);
        assert!(render(&mut u, 40, 18).contains("plan"));
        u.cancel();

        u.submit("/auto");
        assert_eq!((u.mode, u.settings.access), (Mode::Chat, Access::Write));
        for (command, mode) in [
            ("/persistent", Mode::Persistent),
            ("/goal", Mode::Goal),
            ("/swarm", Mode::Swarm),
        ] {
            u.submit(command);
            for (permission, access) in [("/yolo", Access::All), ("/auto", Access::Write)] {
                u.submit(permission);
                assert_eq!((u.mode, u.settings.access), (mode, access));
                let line = render(&mut u, 40, 18);
                assert!(
                    line.to_lowercase().contains(&command[1..]) && line.contains(&permission[1..]),
                    "{line}"
                );
            }
        }
    }

    #[tokio::test]
    async fn live_commands_even_during_approval() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        let (tx, rx) = tokio::sync::watch::channel(Access::Ask);
        u.commands.control = Some(tx);
        let (answer, _wait) = tokio::sync::oneshot::channel();
        u.update(
            "alpha".into(),
            Update::Input(Prompt {
                title: "Review".into(),
                options: vec![],
                permission: true,
                answer,
            }),
        );
        for (cmd, mode) in [
            ("/auto", Access::Write),
            ("/yolo", Access::All),
            ("/read", Access::Read),
        ] {
            for c in cmd.chars() {
                u.key(KeyEvent::new(K::Char(c), Mod::NONE));
            }
            assert!(render(&mut u, 40, 18).contains(cmd));
            u.key(KeyEvent::new(K::Enter, Mod::NONE));
            assert_eq!(*rx.borrow(), mode);
        }
        u.cancel()
    }
    #[tokio::test]
    async fn approval_preserves_board_and_pastes_require_enter() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        u.active = Mode::Swarm;
        u.open(Panel::Board);
        let (answer, mut wait) = tokio::sync::oneshot::channel();
        u.update(
            "alpha".into(),
            Update::Input(Prompt {
                title: "Edit file?".into(),
                options: vec!["Deny".into(), "Allow once".into()],
                permission: true,
                answer,
            }),
        );
        u.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
        assert!(wait.try_recv().is_err());
        u.paste_text("y");
        assert!(wait.try_recv().is_err());
        u.paste_text("/auto");
        assert_eq!(u.settings.access, Access::Ask);
        assert!(render(&mut u, 40, 18).contains("/auto"));
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(u.settings.access, Access::Write);
        drop(wait);
        u.prune_prompts();
        assert!(u.panel == Panel::Board);
        u.meter.started = Some(Instant::now());
        u.meter.tokens = 500;
        u.update(
            "alpha".into(),
            Update::Plan(vec![Todo {
                step: "test".into(),
                status: Status::Completed,
            }]),
        );
        for w in [28, 32, 40, 60] {
            assert!(status(&u, w).width() <= usize::from(w));
        }
        u.cancel();
    }
    #[tokio::test]
    async fn typing_through_an_approval_cannot_accept_it() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        u.edit = editor("onl");
        let (answer, mut wait) = tokio::sync::oneshot::channel();
        u.update(
            "lead".into(),
            Update::Input(Prompt {
                title: "Edit?".into(),
                options: vec!["Deny".into(), "Allow".into()],
                permission: true,
                answer,
            }),
        );
        u.key(KeyEvent::new(K::Char('y'), Mod::NONE));
        assert_eq!(u.edit.lines(), ["only"]);
        assert!(wait.try_recv().is_err());
        u.key(KeyEvent::new(K::F(2), Mod::NONE));
        assert!(u.panel == Panel::Question);
        u.key(KeyEvent::new(K::Char('n'), Mod::NONE));
        assert_eq!(wait.try_recv().unwrap(), None);
        assert_eq!(u.edit.lines(), ["only"]);
        u.cancel();
    }

    #[tokio::test]
    async fn busy_editor_keeps_shortcut_letters_paths_and_unsent_text() {
        let mut u = ui();
        u.job = Some(tokio::spawn(std::future::pending()));
        u.active = Mode::Swarm;
        let message = "also test a/b?";
        for c in message.chars() {
            assert!(u.key(KeyEvent::new(K::Char(c), Mod::NONE)).is_none());
        }
        assert!(render(&mut u, 40, 6).contains(message));
        assert!(u.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
        assert_eq!(u.edit.lines(), [message]);
        u.key(KeyEvent::new(K::Char('b'), Mod::ALT));
        assert!(u.panel == Panel::Board);
        u.cancel();
    }

    #[tokio::test]
    async fn control_commands_are_not_prompts_and_busy_paste_stays_a_draft() {
        let mut u = ui();
        u.history.push("last coding prompt");
        for cmd in ["/auto", "/thinking", "/yolo", "/clear", "/quit"] {
            u.submit(cmd);
        }
        u.key(KeyEvent::new(K::Up, Mod::NONE));
        assert_eq!(u.edit.lines(), ["last coding prompt"]);
        u.edit = editor("");
        u.job = Some(tokio::spawn(std::future::pending()));
        u.paste_text("please review\nthis code");
        u.cancel();
        assert_eq!(u.edit.lines(), ["please review", "this code"]);
    }
}
