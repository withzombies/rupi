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
            .map(|p| clipboard::read_image(p))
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
        let s = clipboard::normalize(s);
        self.pasted_during_run = false;
        if !self.commands.live.is_empty() {
            self.commands.live.push_str(&s.replace('\n', " "));
            self.commands.selected = 0;
            return;
        }
        if self.busy()
            && s.starts_with('/')
            && (s.starts_with("/post ") || !s[1..].contains('/'))
            && !s.contains('\n')
            && (self.panel != Panel::Question || self.inputs.front().is_some_and(|p| p.permission))
        {
            // A Rex paste prepares a command. Only a separate Enter submits it.
            self.commands.live = s;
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
                self.edit.insert_str(s);
                self.pasted_during_run = true;
                self.hint = "Paste saved for your next prompt".into();
            }
            Panel::None => {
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
                    self.edit.insert_str(s);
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
                let editor = if self.panel == Panel::Question {
                    &mut self.answer
                } else {
                    &mut self.edit
                };
                editor.copy();
                editor.yank_text()
            }
            "draft" => self.edit.lines().join("\n"),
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
        if !matches!(self.panel, Panel::None | Panel::Question | Panel::History) {
            return false;
        }
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let command = k.modifiers.contains(Mod::SUPER);
        let selected = match self.panel {
            Panel::Question => self.answer.selection_range().is_some(),
            Panel::None => self.edit.selection_range().is_some(),
            _ => false,
        };
        let action = match k.code {
            K::Char('v' | 'V') if ctrl || command => self.paste(),
            K::Char('c' | 'C') if (ctrl || command) && selected => self.copy("selection"),
            K::Char('y') if ctrl && self.panel == Panel::None => {
                self.copy(if selected { "selection" } else { "" })
            }
            K::Char('c' | 'C') if command || ctrl && k.modifiers.contains(Mod::SHIFT) => {
                self.copy("")
            }
            K::Char('a') if command => {
                self.edit.select_all();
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
