use super::*;
use anyhow::Context;
use clipboard::{Content, MAX_IMAGES};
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
    pub(super) fn vision(&self) -> Result<()> {
        let c = self.choice.as_ref().context("Select a model first")?;
        match c.vision {
            Some(true) => Ok(()),
            Some(false) => bail!("Text-only model · /model to switch"),
            None => bail!("Vision unknown · /vision on to confirm"),
        }
    }
    pub(super) fn attach(
        &mut self,
        paths: Vec<PathBuf>,
        draft: &str,
        prompt: Option<String>,
        mode: Mode,
    ) {
        if let Err(e) = self.vision() {
            self.edit = editor(draft);
            self.note(e.to_string(), GOLD);
            return;
        }
        if paths.len() + self.images.len() > MAX_IMAGES {
            self.edit = editor(draft);
            self.note("Up to four images per prompt", GOLD);
            return;
        }
        self.import = Some(Import {
            paths,
            draft: draft.into(),
            prompt,
            mode,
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
            .map(|p| clipboard::read_image(&self.settings.workspace.root().join(p)))
            .collect::<Result<Vec<_>>>();
        match images {
            Ok(images) => {
                self.images.extend(images);
                if let Some(prompt) = import.prompt {
                    self.start(&prompt, import.mode)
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
        self.can_restore = false;
        let s = clipboard::normalize(s);
        self.pasted_during_run = false;
        if !self.commands.live().is_empty() {
            self.commands.live.insert_str(s.replace('\n', " "));
            self.commands.selected = 0;
            return;
        }
        if self.busy()
            && (self.panel != Panel::None || self.edit.is_empty())
            && s.starts_with('/')
            && (s.starts_with("/post ") || !s[1..].contains('/'))
            && !s.contains('\n')
            && (self.panel != Panel::Question || self.inputs.front().is_some_and(|p| p.permission))
        {
            // A Rex paste prepares a command. Only a separate Enter submits it.
            self.commands.set_live(&s);
            self.commands.selected = 0;
            return;
        }
        match self.panel {
            Panel::History => {
                self.query.push_str(&s);
                self.index = 0
            }
            Panel::Question if !self.inputs[0].permission => {
                self.answer.insert_str(s);
            }
            _ if self.busy() => {
                self.edit.insert_str(self.pastes.fold(s));
                self.pasted_during_run = self.panel != Panel::None;
                if !self.shell_draft() {
                    self.hint = "Enter steer · Tab queue next turn".into();
                }
            }
            Panel::None => {
                if self.shell_draft() {
                    self.edit.insert_str(self.pastes.fold(s));
                    return;
                }
                let (paths, rest) = clipboard::uploads(&s);
                // Keep independently pasted paths separate from the following composer text.
                if !paths.is_empty()
                    && rest.is_empty()
                    && !self.edit.lines().join("\n").trim().is_empty()
                {
                    let draft = self.edit.lines().join("\n");
                    self.attach(paths, &draft, None, self.mode);
                } else if !paths.is_empty() && rest.is_empty() && !s.ends_with(char::is_whitespace)
                {
                    self.edit.insert_str(format!("{s} "));
                } else {
                    self.edit.insert_str(self.pastes.fold(s));
                }
            }
            _ => (),
        }
    }
    pub(super) fn paste(&mut self) -> Result<()> {
        match self.clipboard.paste()? {
            Content::Text(s) => self.paste_text(&s),
            Content::Picture(image) => {
                ensure!(
                    self.panel == Panel::None,
                    "paste images into the main prompt"
                );
                self.vision()?;
                ensure!(
                    self.images.len() < MAX_IMAGES,
                    "up to four images per prompt"
                );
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
                let editor = if !self.commands.live().is_empty() {
                    &mut self.commands.live
                } else if self.panel == Panel::Question {
                    &mut self.answer
                } else {
                    &mut self.edit
                };
                editor.copy();
                self.pastes.expand(&editor.yank_text())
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
        let selected = if !self.commands.live().is_empty() {
            self.commands.live.selection_range().is_some()
        } else {
            match self.panel {
                Panel::Question => self.answer.selection_range().is_some(),
                Panel::None => self.edit.selection_range().is_some(),
                _ => false,
            }
        };
        let action = match k.code {
            K::Char('v' | 'V') if ctrl || command => self.paste(),
            K::Char('c' | 'C') if (ctrl || command) && selected => self.copy("selection"),
            K::Char('y') if ctrl && self.panel == Panel::None => {
                if self.can_restore && !selected {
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
                if !self.commands.live().is_empty() {
                    self.commands.live.select_all()
                } else if self.panel == Panel::Question {
                    self.answer.select_all()
                } else {
                    self.edit.select_all()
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
mod tests {
    use super::super::view::tests::{render, ui};
    use super::*;

    #[test]
    fn long_paste_is_one_edit_and_history_resolves_it_again() {
        let mut u = ui();
        u.edit = editor("λ before ");
        let body = " body\n".repeat(300);
        u.paste_text(&body);
        assert_eq!(u.edit.lines(), ["λ before [pasted 301 lines #1]"]);
        assert!(render(&mut u, 40, 8).contains("[pasted 301 lines #1]"));
        u.key(KeyEvent::new(K::Backspace, Mod::NONE));
        assert_eq!(u.edit.lines(), ["λ before "]);
        u.paste_text(&body);
        u.edit.insert_str("after");
        let expected = format!("λ before {body}after");
        let sent = u.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
        assert_eq!(u.pastes.expand(&sent), expected);
        u.history.push(&expected);
        u.key(KeyEvent::new(K::Char('p'), Mod::CONTROL));
        assert!(u.edit.lines()[0].contains("[pasted 301 lines #"));
        assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), expected);
        u.key(KeyEvent::new(K::Char('n'), Mod::CONTROL));
        assert_eq!(u.edit.lines(), [""]);
    }
    #[test]
    fn short_paste_keeps_indentation_and_final_newline_on_submit() {
        let mut u = ui();
        u.paste_text("    line one\r\n\tline two\r\n");
        let draft = u.key(KeyEvent::new(K::Enter, Mod::NONE)).unwrap();
        u.submit(&draft);
        // No model is selected, so the exact submitted prompt is restored.
        assert_eq!(u.edit.lines().join("\n"), "    line one\n\tline two\n");
    }

    #[test]
    fn recalled_text_cannot_expand_a_marker_from_a_different_paste() {
        let mut u = ui();
        let draft = "important draft\n".repeat(220);
        u.paste_text(&draft);
        let marker = u.edit.lines()[0].clone();
        let literal = format!("Documentation says {marker}");
        u.history.push(&literal);
        u.key(KeyEvent::new(K::Up, Mod::NONE));
        assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), literal);
        u.key(KeyEvent::new(K::Down, Mod::NONE));
        assert_eq!(u.edit.lines(), [marker]);
        assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), draft);
    }

    #[test]
    fn large_saved_prompts_fold_on_search_and_survive_a_model_change() {
        let mut u = ui();
        let prior = "  prior λ\n".repeat(1800);
        u.history.push(&prior);
        u.open(Panel::History);
        u.key(KeyEvent::new(K::Enter, Mod::NONE));
        assert_eq!(u.edit.lines().len(), 1);
        u.clear();
        assert_eq!(u.pastes.expand(&u.edit.lines().join("\n")), prior);
    }

    #[test]
    fn picker_copy_and_kill_undo_preserve_the_whole_message() {
        let mut u = ui();
        let long = "λ word\n".repeat(80);
        u.history.push(&long);
        u.open(Panel::History);
        assert_eq!(u.picker_text().unwrap(), long);
        u.open(Panel::None);
        u.edit = editor("restore this");
        for key in [K::Char('w'), K::Char('u'), K::Esc] {
            u.key(KeyEvent::new(
                key,
                if key == K::Esc {
                    Mod::NONE
                } else {
                    Mod::CONTROL
                },
            ));
            assert_ne!(u.edit.lines(), ["restore this"]);
            u.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
            assert_eq!(u.edit.lines(), ["restore this"]);
        }
        u.key(KeyEvent::new(K::Char('j'), Mod::CONTROL));
        assert_eq!(u.edit.lines(), ["restore this", ""]);
    }
}

#[cfg(test)]
mod attachments {
    use super::*;

    #[tokio::test]
    async fn text_only_switch_keeps_a_queued_image_out_of_the_journal() -> Result<()> {
        let mut ui = testing::ui_with_model();
        ui.submit("/vision on");
        let logs = tempfile::tempdir()?;
        ui.journal = Some(sessions::Journal::new(
            logs.path().into(),
            ui.settings.workspace.root().into(),
        ));
        ui.images.push(Image::new("image/png", b"example")?);
        ui.edit = editor("inspect this");
        ui.queue_turn();
        ui.queue.pause();
        let mut other = ui.choice.clone().unwrap();
        other.id = "text".into();
        other.vision = Some(false);
        ui.list.models.push(other);
        ui.choose(1);
        ui.resume_queued();
        assert!(!ui.busy(), "sent an image to a text-only model");
        assert!(ui.queue.paused);
        assert_eq!(ui.queue.items[0].images.len(), 1);
        assert!(ui.journal.as_ref().unwrap().list()?.is_empty());
        ui.choose(0);
        ui.resume_queued();
        assert!(ui.busy(), "lost the user's vision confirmation");
        assert_eq!(ui.last_prompt, "inspect this");
        ui.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn text_model_gets_previous_captions_but_only_a_vision_model_gets_the_pixels()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut ui = testing::ui_with_model();
        ui.settings.workspace = Workspace::new(dir.path())?;
        ui.submit("/vision on");
        let mut text = ui.choice.clone().unwrap();
        text.id = "text".into();
        text.vision = Some(false);
        ui.list.models.push(text);
        let mut model = testing::script(&mut ui);
        ui.images.push(Image::new("image/png", b"pixels")?);
        tokio::time::timeout(Duration::from_secs(5), async {
            for (id, prompt, images) in
                [(0, "caption", 1), (1, "follow up", 0), (0, "look again", 1)]
            {
                ui.choose(id);
                ui.submit(prompt);
                let request = model.next(&mut ui).await;
                assert_eq!(request.images, images);
                assert!(request.users[0].starts_with("caption"));
                request.answer("done");
                model.finish(&mut ui).await;
            }
        })
        .await?;
        Ok(())
    }
}
