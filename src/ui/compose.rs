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
    /// A composer paste can fold both the leading file paths and their caption.
    /// Review the expanded text but keep the exact draft for cancellation.
    pub(super) fn import_uploads(&mut self, draft: &str) -> bool {
        let expanded;
        let text = if draft.contains("[pasted ") {
            expanded = self.pastes.expand(draft);
            expanded.as_str()
        } else {
            draft
        };
        let (paths, rest) = clipboard::uploads(text);
        if paths.is_empty() {
            return false;
        }
        let caption = if rest.is_empty() {
            "Describe the attached images."
        } else {
            rest
        };
        self.attach(paths, draft, Some(caption.into()), self.mode);
        true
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
mod tests {
    use super::*;
    use crate::ui::{testing::ui, view::tests::render};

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
mod attachments;

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    fn copied(ui: &mut Ui) -> String {
        let Content::Text(text) = ui.clipboard.paste().unwrap() else {
            panic!("expected text")
        };
        text
    }

    #[test]
    fn copy_and_paste_shortcuts_use_the_current_answer_and_respect_focus() {
        let mut ui = testing::ui();
        ui.last_answer = "previous answer".into();
        ui.partial_answer = "now streaming λ".into();
        ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
        assert_eq!(copied(&mut ui), "now streaming λ");
        ui.key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
        assert_eq!(ui.edit.lines(), ["now streaming λ"]);
        ui.clear_draft();
        ui.commands.set_live("/queue");
        ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
        assert!(ui.edit.is_empty());
        ui.commands.set_live("");
        ui.key(KeyEvent::new(K::Char('y'), Mod::CONTROL));
        assert_eq!(ui.edit.lines(), ["now streaming λ"]);
    }

    #[tokio::test]
    async fn repeated_copy_of_a_selection_does_not_cancel_the_active_turn() {
        let mut ui = testing::ui_with_model();
        ui.start("working", Mode::Chat);
        ui.edit = editor("first\nλ雪");
        ui.edit.select_all();
        for _ in 0..2 {
            ui.key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
            assert!(ui.busy());
            assert_eq!(copied(&mut ui), "first\nλ雪");
        }
        ui.cancel();
    }

    #[test]
    fn only_main_editor_selections_expand_folded_text() {
        let mut ui = testing::ui();
        let body = "my draft\n".repeat(200);
        ui.paste_text(&body);
        let marker = ui.edit.lines()[0].clone();
        ui.edit.select_all();
        ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
        assert_eq!(copied(&mut ui), body);
        ui.panel = Panel::Question;
        ui.answer = editor(&marker);
        ui.answer.select_all();
        ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
        assert_eq!(copied(&mut ui), marker);
        ui.commands.set_live(&format!("/post {marker}"));
        ui.commands.live.select_all();
        ui.clipboard_key(KeyEvent::new(K::Char('c'), Mod::CONTROL));
        assert_eq!(copied(&mut ui), format!("/post {marker}"));
    }

    #[test]
    fn pasting_into_a_live_command_cannot_attach_an_image_to_a_different_draft() -> Result<()> {
        let mut ui = testing::ui_with_model();
        ui.submit("/vision on");
        ui.clipboard = Box::new(testing::MemoryClipboard(Some(Content::Picture(
            Image::new("image/png", b"example")?,
        ))));
        ui.commands.set_live("/queue edit 1 ");
        ui.clipboard_key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
        assert!(ui.images.is_empty());
        assert!(ui.hint.contains("main prompt"));
        ui.commands.set_live("");
        ui.clipboard_key(KeyEvent::new(K::Char('v'), Mod::CONTROL));
        assert_eq!(ui.images.len(), 1);
        Ok(())
    }
}
