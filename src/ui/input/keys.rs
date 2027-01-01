//! Route one key to the focused editor, decision or panel. A returned
//! submission always comes from the idle editor or a panel shortcut.
use crate::ui::*;

impl Ui {
    pub(in crate::ui) fn key(&mut self, k: KeyEvent) -> Option<String> {
        // A held key can cross a focus change when a turn finishes or the
        // next approval arrives. Only a fresh press may commit a decision.
        if k.kind != event::KeyEventKind::Press
            && (matches!(k.code, K::Enter | K::Esc | K::BackTab)
                || k.code == K::Char('c') && k.modifiers.contains(Mod::CONTROL)
                || (self.panel == Panel::Import || self.approving())
                    && matches!(k.code, K::Char('y' | 'n' | 'q' | 'c')))
        {
            return None;
        }
        self.hint.clear();
        let k = self.shortcut(k)?;
        if self.panel == Panel::Select {
            self.select_key(k);
            return None;
        }
        if std::mem::take(&mut self.pasted_during_run) && matches!(k.code, K::Enter | K::Tab) {
            self.hint = "Paste kept as a draft".into();
            return None;
        }
        if input::newline(k) {
            self.insert_newline();
            return None;
        }
        if self.panel == Panel::Import {
            match k.code {
                K::Enter | K::Char('y') if k.modifiers.is_empty() => self.finish_import(true),
                K::Esc | K::Char('n' | 'q' | 'c') => self.finish_import(false),
                K::PageDown | K::Down => self.scroll.by(3),
                K::PageUp | K::Up => self.scroll.by(-3),
                _ => (),
            }
            return None;
        }
        if self.clipboard_key(k) || self.plan_key(k) {
            return None;
        }
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let code = k.code;
        if ctrl && code == K::Char('c') {
            self.interrupt();
            return None;
        }
        if self.activity_confirm(k) {
            return None;
        }
        if self.command_key(k) {
            return None;
        }
        if code == K::F(2)
            && !self.inputs.is_empty()
            && matches!(self.panel, Panel::Question | Panel::None)
        {
            // Switching on purpose is not typing on by accident.
            self.composed = None;
            self.panel = if self.panel == Panel::Question {
                Panel::None
            } else {
                Panel::Question
            };
            return None;
        }
        if self.panel == Panel::Question {
            self.question_key(k);
            return None;
        }
        if self.panel == Panel::History {
            self.history_key(k);
            return None;
        }
        if ctrl && code == K::Char('t') {
            self.thinking = !self.thinking;
            return None;
        }
        if self.panel_shortcut(k) {
            return None;
        }
        match self.panel {
            p if p.activity() => {
                self.activity_key(code);
                return None;
            }
            Panel::None => (),
            _ => return self.panel_key(code),
        }
        self.composer_key(k)
    }

    fn composer_key(&mut self, k: KeyEvent) -> Option<String> {
        self.composed = Some(Instant::now());
        let ctrl = k.modifiers.contains(Mod::CONTROL);
        let alt = k.modifiers.contains(Mod::ALT);
        let code = k.code;
        match code {
            K::Char('u' | 'k' | 'w') if ctrl => {
                self.can_restore = match code {
                    K::Char('u') => self.edit.delete_line_by_head(),
                    K::Char('k') => self.edit.delete_line_by_end(),
                    _ => self.edit.delete_word(),
                };
            }
            K::Char('d') if ctrl && !self.busy() && self.edit.is_empty() => {
                return Some("/quit".into());
            }
            K::BackTab if self.inputs.is_empty() => self.cycle_access(),
            K::Backspace if self.pastes.backspace(&mut self.edit) => self.can_restore = false,
            K::Backspace if self.edit.is_empty() && !self.images.is_empty() => {
                self.images.pop();
            }
            K::Tab if self.shell_draft().is_some() => self.complete(),
            K::Tab if self.busy() && k.modifiers.is_empty() => self.queue_turn(),
            K::Up if alt && !self.queue.items.is_empty() => self.recall_queued(),
            K::Down if alt && self.queue.paused => self.resume_queued(),
            K::Enter => return self.submit_editor(),
            K::Up if self.edit.cursor().0 == 0 => {
                self.load_history();
                self.recall_prompt(true);
            }
            K::Down if self.edit.cursor().0 + 1 == self.edit.lines().len() => {
                self.recall_prompt(false);
            }
            K::Esc => self.interrupt(),
            K::Tab if self.edit.is_empty() && self.commands.next.text().is_some() => {
                self.accept_suggestion()
            }
            K::Tab => self.complete(),
            _ => {
                if self.edit.input(k) {
                    self.can_restore = false;
                }
            }
        }
        None
    }

    fn recall_prompt(&mut self, up: bool) {
        self.can_restore = false;
        let text = self.history.recall(up, self.edit.lines().join("\n"));
        self.edit = if self.history.browsing() {
            self.pastes.recall(&text)
        } else {
            // The unsent draft still has its own, current markers.
            editor(&text)
        };
    }

    fn interrupt(&mut self) {
        if let Some(run) = &self.user_shell {
            run.stop()
        } else if self.busy() {
            self.cancel()
        } else if self.panel != Panel::None {
            self.open(Panel::None)
        } else {
            self.clear_draft()
        }
    }

    fn submit_editor(&mut self) -> Option<String> {
        self.can_restore = false;
        let draft = self.edit.lines().join("\n");
        if let Some(sharing) = self.shell_draft() {
            self.run_command(&draft, sharing);
        } else if self.busy() {
            self.steer_turn(&draft);
        } else {
            self.edit = editor("");
            return Some(draft);
        }
        None
    }

    fn shortcut(&mut self, mut k: KeyEvent) -> Option<KeyEvent> {
        if k.modifiers == Mod::CONTROL && !self.plan.focused() {
            match k.code {
                K::Char('p') => k = KeyEvent::new(K::Up, Mod::NONE),
                K::Char('n') => k = KeyEvent::new(K::Down, Mod::NONE),
                K::Char('x') if self.panel == Panel::Select => {
                    k = KeyEvent::new(K::Char('y'), Mod::NONE)
                }
                K::Char('x') => {
                    if let Some(text) = self.picker_text() {
                        self.hint = self
                            .clipboard
                            .copy(&text)
                            .map(str::to_owned)
                            .unwrap_or_else(|e| e.to_string());
                    }
                    return None;
                }
                _ => (),
            }
        }
        Some(k)
    }
}
