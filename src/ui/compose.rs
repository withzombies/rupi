use super::*;
use anyhow::Context;
use clipboard::Content;
pub(super) struct Import {
    pub paths: Vec<PathBuf>,
    pub draft: String,
    pub prompt: Option<String>,
    pub mode: Mode,
}
impl Ui {
    pub(super) fn clear_draft(&mut self) {
        self.edit.select_all();
        self.can_restore = self.edit.cut();
        self.history.reset();
        if self.can_restore {
            self.hint = "Draft cleared · Ctrl-Y restores".into();
        }
    }
    pub(super) fn picker_text(&self) -> Option<String> {
        Some(match self.panel {
            Panel::History => self
                .history
                .search(&self.query)
                .get(self.index)?
                .to_string(),
            Panel::Sessions => {
                let entry = self.saved_sessions.get(self.index)?;
                self.journal
                    .as_ref()?
                    .load(&entry.id)
                    .ok()?
                    .turns
                    .first()?
                    .prompt
                    .clone()
            }
            Panel::Agents => self.agent_lines()?.join("\n"),
            Panel::Board => self.board.post()?.message.clone(),
            Panel::Models => self.list.models.get(self.index)?.label(),
            Panel::Question => self.inputs.front()?.options.get(self.index)?.clone(),
            _ => return None,
        })
    }
    pub(super) fn image_command(&mut self, cmd: &str, arg: &str, draft: &str) {
        match (cmd, arg) {
            ("/detach", "all") => self.images.clear(),
            ("/detach", "") => {
                self.images.pop();
            }
            ("/detach", _) => self.note("Use /detach or /detach all", GOLD),
            ("/attach", "") => self.note("Use /attach PATH", GOLD),
            ("/attach", path) => {
                let path = match shlex::split(path).as_deref() {
                    Some([one]) => PathBuf::from(one),
                    _ => PathBuf::from(path),
                };
                self.attach(vec![path], draft, None);
            }
            ("/vision", "" | "on") => {
                if let Some(c) = &mut self.choice
                    && c.vision.is_none()
                    && arg == "on"
                {
                    c.vision = Some(true);
                    model::remember(&mut self.list, c);
                }
                match attachments::validate(self.choice.as_ref(), 1) {
                    Ok(()) => self.note("Vision on", MINT),
                    Err(error) => self.note(error.to_string(), GOLD),
                }
            }
            _ => self.note("Use /vision or /vision on", GOLD),
        }
    }
    /// A composer paste can fold both the leading file paths and their caption.
    /// Review the expanded text but keep the exact draft for cancellation.
    pub(super) fn import_uploads(&mut self, draft: &str) -> bool {
        let expanded;
        let text = if draft.contains(paste::PREFIX) {
            expanded = self.pastes.expand(draft);
            expanded.as_str()
        } else {
            draft
        };
        let (paths, rest) = clipboard::uploads(text);
        if paths.is_empty() {
            return false;
        }
        let caption = attachments::caption(rest, paths.len()).to_owned();
        self.attach(paths, draft, Some(caption));
        true
    }

    pub(super) fn attach(&mut self, paths: Vec<PathBuf>, draft: &str, prompt: Option<String>) {
        if let Err(error) =
            attachments::validate(self.choice.as_ref(), paths.len() + self.images.len())
        {
            self.edit = editor(draft);
            self.note(error.to_string(), GOLD);
            return;
        }
        self.import = Some(Import {
            paths,
            draft: draft.into(),
            prompt,
            mode: self.default_mode,
        });
        self.open(Panel::Import);
    }
    pub(super) fn finish_import(&mut self, allow: bool) {
        let Some(import) = self.import.take() else {
            return;
        };
        self.open(Panel::None);
        if !allow {
            self.edit = editor(&import.draft);
            return;
        }
        let images = import
            .paths
            .iter()
            .map(|p| attachments::read_image(&self.settings.workspace.root().join(p)))
            .collect::<Result<Vec<_>>>();
        match images {
            Ok(images) => {
                self.images.extend(images);
                if let Some(prompt) = import.prompt {
                    let draft = self.pastes.fold(prompt);
                    self.start(&draft, import.mode)
                }
            }
            Err(e) => {
                self.edit = editor(&import.draft);
                self.note(format!("Image: {e:#}"), GOLD)
            }
        }
    }
    pub(super) fn paste_text(&mut self, s: &str) {
        if s.len() > paste::MAX_BYTES {
            self.hint = "Paste exceeds 4 MiB · paste a smaller selection".into();
            self.pasted_during_run = true;
            return;
        }
        self.hint.clear();
        self.can_restore = false;
        let s = clipboard::normalize(s);
        self.pasted_during_run = false;
        if !self.commands.live().is_empty() {
            self.commands.live.insert_str(s.replace('\n', " "));
            self.commands.selected = 0;
            return;
        }
        if self.can_start_live_command()
            && s.starts_with('/')
            && (s.starts_with("/post ") || !s[1..].contains('/'))
            && !s.contains('\n')
        {
            // A Rex paste prepares a command. Only a separate Enter submits it.
            self.commands.set_live(&s);
            return;
        }
        match self.panel {
            Panel::History => {
                self.query.push_str(&s);
                self.index = 0
            }
            _ if self.plan.focused() => {
                self.plan = plan::PlanPrompt::Focused(plan::Decision::Revise);
                self.answer.insert_str(s);
            }
            Panel::Question if !self.approving() => {
                self.answer.insert_str(s);
            }
            _ if self.busy() => {
                self.insert_paste(s);
                self.pasted_during_run = self.panel != Panel::None;
                if self.shell_draft().is_none() && self.literal_command().is_none() {
                    self.hint = "Enter steer · Tab queue next turn".into();
                }
            }
            Panel::None => {
                if self.shell_draft().is_some() {
                    self.insert_paste(s);
                    return;
                }
                let (paths, rest) = clipboard::uploads(&s);
                // Keep independently pasted paths separate from the following composer text.
                if !paths.is_empty()
                    && rest.is_empty()
                    && !self.edit.lines().join("\n").trim().is_empty()
                {
                    let draft = self.edit.lines().join("\n");
                    self.attach(paths, &draft, None);
                } else if !paths.is_empty() && rest.is_empty() && !s.ends_with(char::is_whitespace)
                {
                    self.edit.insert_str(format!("{s} "));
                } else {
                    self.insert_paste(s);
                }
            }
            _ => (),
        }
    }

    fn insert_paste(&mut self, text: String) {
        if self.edit.is_empty()
            && let Some(draft) = self.pastes.folded_prefix(&text)
        {
            self.edit.insert_str(draft);
        } else {
            self.edit.insert_str(self.pastes.fold(text));
        }
    }

    pub(super) fn insert_newline(&mut self) {
        if !self.commands.live().is_empty() || self.approving() {
            return;
        }
        if self.plan.focused() {
            self.plan = plan::PlanPrompt::Focused(plan::Decision::Revise);
        }
        if let Some((editor, source)) = self.focused_editor() {
            editor.insert_newline();
            if matches!(source, input::Source::Composer) {
                self.can_restore = false;
            }
        }
    }

    fn focused_editor(&mut self) -> Option<(&mut TextArea<'static>, input::Source)> {
        use input::Source::*;
        if !self.commands.live().is_empty() {
            return Some((&mut self.commands.live, Literal));
        }
        match self.panel {
            _ if self.plan.focused() || self.panel == Panel::Question => {
                Some((&mut self.answer, Literal))
            }
            Panel::None => Some((&mut self.edit, Composer)),
            _ => None,
        }
    }

    pub(super) fn paste(&mut self) -> Result<()> {
        match self.clipboard.paste()? {
            Content::Text(s) => self.paste_text(&s),
            Content::Picture(image) => {
                ensure!(
                    matches!(self.focused_editor(), Some((_, input::Source::Composer))),
                    "paste images into the main prompt"
                );
                attachments::validate(self.choice.as_ref(), self.images.len() + 1)?;
                self.images.push(image);
            }
        }
        Ok(())
    }
    pub(super) fn copy(&mut self, what: &str) -> Result<()> {
        let answer = if self.partial_answer.is_empty() {
            &self.last_answer
        } else {
            &self.partial_answer
        };
        let text = match what {
            "selection" => {
                let (editor, source) = self.focused_editor().context("no editor focused")?;
                let text = input::selected_text(editor).context("nothing selected")?;
                source.text(&self.pastes, &text)
            }
            "draft" => self.pastes.expand(&self.edit.lines().join("\n")),
            "error" => self.last_error.clone(),
            "prompt" => self.last_prompt.clone(),
            "code" => clipboard::code_block(answer)
                .context("no fenced block")?
                .to_owned(),
            "" => answer.clone(),
            _ => bail!("Use /copy, /copy code, /copy error or /copy prompt"),
        };
        self.hint = self.clipboard.copy(&text)?.to_owned();
        Ok(())
    }
    pub(super) fn clipboard_key(&mut self, k: KeyEvent) -> bool {
        if self.commands.live().is_empty()
            && !matches!(self.panel, Panel::None | Panel::Question | Panel::History)
        {
            return false;
        }
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let command = k.modifiers.contains(Mod::SUPER);
        let selected = self
            .focused_editor()
            .is_some_and(|(editor, _)| editor.selection_range().is_some());
        let action = match k.code {
            K::Char('v' | 'V') if ctrl || command => self.paste(),
            K::Char('c' | 'C') if (ctrl || command) && selected => self.copy("selection"),
            K::Char('y') if ctrl && self.panel == Panel::None => {
                if !self.plan.focused()
                    && self.commands.live().is_empty()
                    && self.can_restore
                    && !selected
                {
                    self.can_restore = false;
                    self.edit.undo();
                    Ok(())
                } else {
                    self.copy(if selected { "selection" } else { "" })
                }
            }
            K::Char('c' | 'C') if command || ctrl && k.modifiers.contains(Mod::SHIFT) => {
                self.copy("")
            }
            K::Char('a') if command => {
                if let Some((editor, _)) = self.focused_editor() {
                    editor.select_all();
                }
                Ok(())
            }
            _ => return false,
        };
        if let Err(e) = action {
            self.hint = e.to_string()
        }
        true
    }
}

#[cfg(test)]
mod tests;
