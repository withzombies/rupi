//! Resolve input from the idle composer. Live commands share the control
//! dispatcher. Queued turns and plan decisions never go through this parser.
use super::*;

impl Ui {
    pub(in crate::ui) fn submit(&mut self, draft: &str) -> bool {
        let draft = attachments::caption(draft, self.images.len());
        let (cmd, arg) = split(draft);
        if cmd.is_empty()
            || self.import_uploads(draft)
            || self.control_command(cmd, arg, input::Source::Composer)
        {
            return false;
        }
        self.dispatch(cmd, arg, draft).unwrap_or_else(|error| {
            self.note(format!("{error:#}"), GOLD);
            if !arg.is_empty() && self.edit.is_empty() {
                self.edit = editor(draft);
            }
            false
        })
    }

    fn dispatch(&mut self, cmd: &str, arg: &str, draft: &str) -> Result<bool> {
        match cmd {
            "/paste" => self.paste()?,
            "/vision" | "/attach" | "/detach" => self.image_command(cmd, arg, draft),
            "/suggest" => {
                let enabled =
                    control::toggle(self.commands.suggest, arg).context("Use /suggest [on|off]")?;
                self.commands.suggest = enabled;
                self.suggest();
                self.hint = if enabled {
                    "Suggestions on"
                } else {
                    "Suggestions off"
                }
                .into();
            }
            "/next" => self.accept_suggestion(),
            "/changes" | "/review" if self.changes.is_empty() => {
                bail!("No completed turn snapshot in this conversation")
            }
            "/changes" => self.note(self.changes.clone(), LILAC),
            "/review" => self.start_command(Turn::review(arg), Some(draft)),
            "/fork" => self.fork(arg)?,
            "/compact" => self.compact(arg),
            "/scope" => {
                let preview = self.settings.workspace.repository_scope(arg)?;
                self.note(preview, LILAC);
            }
            "/context" => self.show_context(arg),
            "/quit" | "/exit" | "/new" | "/clear" => return Ok(self.leave_session(cmd, arg)),
            "/sessions" | "/resume" | "/restart" => self.session_command(cmd, arg)?,
            "/history" => self.open(Panel::History),
            "/sandbox" => {
                crate::workspace::sandbox_command(&mut self.settings.workspace, arg)
                    .map_err(|e| anyhow::anyhow!("Sandbox · {e}"))?;
                self.open(Panel::Sandbox);
            }
            "/model" | "/models" => self.select_model(arg),
            _ if cmd.starts_with('/') => {
                let requested = mode_command(cmd).context("Unknown command · /help")?;
                let mode = match (requested, self.default_mode) {
                    (Mode::Persistent, Mode::Persistent) if arg.is_empty() => Mode::Chat,
                    (Mode::Persistent, Mode::PersistentSwarm) if arg.is_empty() => Mode::Swarm,
                    (Mode::Persistent, current) if current.is_swarm() => Mode::PersistentSwarm,
                    (Mode::Swarm, current) if current.is_persistent() => Mode::PersistentSwarm,
                    _ => requested,
                };
                if arg.is_empty() {
                    self.default_mode = mode;
                    if mode.is_persistent() {
                        self.hint =
                            "Persistent ready · send a task to start · /stop to cancel".into();
                    } else if requested == Mode::Persistent {
                        self.hint = format!("Persistent off · {mode:?}");
                    }
                } else {
                    self.start_command(Turn::command(arg, mode), Some(draft))
                }
            }
            // Preserve significant whitespace in ordinary prompts.
            _ => self.start(input::unquote_prompt(draft), self.default_mode),
        }
        Ok(false)
    }
}
