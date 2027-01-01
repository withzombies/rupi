//! Commands shared by the main editor and the live command line.
use super::*;

pub(in crate::ui) fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    let (name, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    match (name, arg.trim()) {
        ("/", "") => ("/help", ""),
        ("/swarm", "board") => ("/board", ""),
        pair => pair,
    }
}

pub(in crate::ui) fn toggle(current: bool, arg: &str) -> Option<bool> {
    match arg {
        "on" => Some(true),
        "off" => Some(false),
        "" => Some(!current),
        _ => None,
    }
}

impl Ui {
    pub(in crate::ui) fn set_access(&mut self, access: Access) {
        if let Some(run) = &self.run {
            if run.purpose.mode() == Mode::Plan {
                self.hint = "Plan remains read-only".into();
                return;
            }
            run.access.send_if_modified(|a| {
                let changed = *a != access;
                *a = access;
                changed
            });
        } else {
            self.leave_plan();
        }
        self.settings.access = access;
    }

    pub(in crate::ui) fn cycle_access(&mut self) {
        let next = match self.settings.access {
            _ if !self.busy() && self.default_mode == Mode::Plan => Access::Ask,
            Access::Read => Access::Ask,
            Access::Ask => Access::Write,
            Access::Write => Access::All,
            Access::All if self.busy() => Access::Read,
            Access::All => {
                self.default_mode = Mode::Plan;
                self.settings.access = Access::Ask;
                return;
            }
        };
        self.set_access(next);
    }

    fn control_error(&mut self, message: impl Into<String>) {
        if self.busy() {
            self.hint = message.into();
        } else {
            self.note(message, GOLD);
        }
    }

    pub(in crate::ui) fn control_command(
        &mut self,
        cmd: &str,
        arg: &str,
        origin: input::Source,
    ) -> bool {
        match cmd {
            "/queue" => self.queue_command(arg, origin),
            "/usage" if arg.is_empty() => self.show_usage(),
            "/limits" | "/effort" | "/tokens" => self.model_command(cmd, arg),
            "/background" => self.bash_command(cmd, arg),
            "/bg" => self.bash_command(cmd, &origin.text(&self.pastes, arg)),
            "/jobs" if !arg.is_empty() => self.bash_command(cmd, arg),
            "/timeout" | "/kill" | "/logs" => self.bash_command(cmd, arg),
            "/objective" => {
                if let Err(e) = self.objective(arg) {
                    self.control_error(e.to_string());
                }
            }
            "/cancel" => {
                match self
                    .swarm()
                    .context("No active swarm")
                    .and_then(|s| s.cancel(arg))
                {
                    Ok(()) => self.hint = format!("Cancelling {arg}"),
                    Err(e) => self.control_error(e.to_string()),
                }
            }
            "/access" if arg.is_empty() => {
                if let Some(check) = &self.commands.check {
                    self.note(
                        format!("Session · ask · sandboxed lead check · {check}"),
                        GOLD,
                    );
                }
                let ws = &self.settings.workspace;
                let mode = self
                    .run
                    .as_ref()
                    .map_or(self.default_mode, |run| run.purpose.mode());
                let access = if mode == Mode::Plan {
                    Access::Read
                } else {
                    self.settings.access
                };
                let roots = ws
                    .roots()
                    .iter()
                    .map(|p| {
                        format!(
                            "{} · {}",
                            p.display(),
                            if ws.is_read_only(p) {
                                "read only"
                            } else {
                                "project grant"
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                self.note(
                    format!(
                        "Workspace · {access:?} · Bash {}\n{roots}",
                        if ws.shell_sandbox() {
                            "sandboxed"
                        } else {
                            "on host"
                        }
                    ),
                    LILAC,
                );
            }
            "/access" => match Access::from_str(arg, true) {
                Ok(access) => self.set_access(access),
                Err(_) => self.control_error("Choose read, ask, auto or yolo"),
            },
            "/ask" | "/auto" | "/read" | "/yolo" if arg.is_empty() => {
                self.set_access(Access::from_str(&cmd[1..], false).unwrap());
            }
            "/thinking" => match toggle(self.thinking, arg) {
                Some(enabled) => self.thinking = enabled,
                None => self.control_error("Use /thinking [on|off]"),
            },
            "/retry" => {
                self.hint = self.retry_model(arg).unwrap_or_else(|e| e.to_string());
            }
            "/copy" => {
                if let Err(e) = self.copy(arg) {
                    self.control_error(e.to_string());
                }
            }
            "/post" if !self.busy() => self.note("Start /swarm to post", GOLD),
            "/post" if arg.is_empty() => self.commands.set_live("/post "),
            "/post" => {
                if let Err(e) = self.send_post(arg) {
                    self.commands.set_live(&format!("/post {arg}"));
                    self.hint = e.to_string();
                }
            }
            _ if !arg.is_empty() => return false,
            "/decide" if !self.inputs.is_empty() => self.review_input(),
            "/decide" => {
                if !self.review_plan() {
                    self.control_error("No plan or question is waiting");
                }
            }
            "/draft" => {
                if self.panel == Panel::Question {
                    self.panel = Panel::None;
                }
            }
            "/stop" if self.busy() => self.cancel(),
            _ if !self.inputs.is_empty() => self.hint = "Answer the question first".into(),
            "/answer" => self.read_answer(),
            "/select" => self.select_output(),
            "/activity" => self.toggle_activity(),
            "/jobs" => self.open(Panel::Jobs),
            "/agents" => self.open(Panel::Agents),
            "/board" => self.open(Panel::Board),
            "/todo" => self.open(Panel::Todos),
            "/help" => self.open(Panel::Help),
            _ => return false,
        }
        true
    }

    pub(super) fn live_submit(&mut self, text: &str) {
        let (name, arg) = split(text);
        if !self.control_command(name, arg, input::Source::Literal) {
            // A message can start with a path. Nothing else has two slashes.
            let path = name.get(1..).is_some_and(|s| s.contains('/'));
            if path
                && self.edit.is_empty()
                && !text.contains(paste::PREFIX)
                && self.steer_turn(text)
            {
                return;
            }
            self.commands.set_live(text);
            if !path || self.hint.is_empty() {
                self.hint = "Unknown or unavailable command · /help".into();
            }
        }
    }
}
