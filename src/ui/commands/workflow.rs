use super::*;

impl Ui {
    pub(super) fn objective(&mut self, arg: &str) -> Result<()> {
        let (mode, text) = self
            .session
            .objective
            .clone()
            .context("Start a goal or persistent task first")?;
        if arg.is_empty() {
            self.note(format!("Objective · {mode:?}\n{text}"), LILAC);
            return Ok(());
        }
        if arg == "pause" {
            ensure!(
                self.run.as_ref().is_some_and(|r| r.purpose.mode() == mode),
                "Objective is not running"
            );
            self.cancel();
            self.note("Objective paused · /objective resume to continue", MINT);
            return Ok(());
        }
        ensure!(!self.busy(), "Use /objective pause first");
        if arg == "resume" {
            self.start_command(Turn::command(text, mode), Some("/objective resume"));
            return Ok(());
        }
        let updated = if arg == "clear" {
            None
        } else {
            let task = arg
                .strip_prefix("revise ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("Use /objective [pause|resume|revise TASK|clear]")?;
            Some((mode, self.pastes.expand(task)))
        };
        if let Some(log) = &mut self.journal {
            log.save_objective(updated.clone())?;
        }
        self.session.replace_objective(updated);
        self.note(
            if self.session.objective.is_some() {
                "Objective revised · /objective resume to start"
            } else {
                "Objective cleared"
            },
            MINT,
        );
        Ok(())
    }

    pub(super) fn allow_check(&mut self, arg: &str) -> Result<()> {
        if arg == "clear" {
            self.commands.check = None;
            self.note("Session approval cleared", MINT);
            return Ok(());
        }
        ensure!(
            self.settings.access == Access::Ask && self.settings.workspace.shell_sandbox(),
            "Use ask access and sandboxed Bash"
        );
        ensure!(
            !arg.is_empty()
                && arg.len() <= 512
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" -_./=:+,".contains(&b)),
            "Use /allow-check with a single literal command and arguments"
        );
        self.commands.check = Some(arg.into());
        self.note(format!("Approved exact foreground command for the lead in this session · {arg}\nThe project can change what it runs. Use /allow-check clear to revoke."),GOLD);
        Ok(())
    }
}
