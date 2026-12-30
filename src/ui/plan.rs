//! An interactive plan ends with a user decision. A read-only diff review
//! uses the same agent mode but never offers to execute its findings.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Implement,
    Revise,
}
use Decision::*;

#[derive(Default, PartialEq, Eq)]
pub(super) enum PlanPrompt {
    #[default]
    Closed,
    Preparing,
    Deferred(Decision),
    Focused(Decision),
}

impl PlanPrompt {
    pub(super) fn starting(mode: Mode, diff_review: bool) -> Self {
        if mode == Mode::Plan && !diff_review {
            Self::Preparing
        } else {
            Self::Closed
        }
    }

    pub(super) fn focused(&self) -> bool {
        matches!(self, Self::Focused(_))
    }
}

impl Ui {
    pub(super) fn offer_plan(&mut self) {
        self.answer = editor("");
        self.answer.set_placeholder_text("What should change?");
        self.plan = if self.panel == Panel::None
            && self.edit.is_empty()
            && self.images.is_empty()
            && self.commands.live().is_empty()
            && self.user_shell.is_none()
        {
            PlanPrompt::Focused(Implement)
        } else {
            // Don't interpret Enter on a draft or another panel as approval.
            PlanPrompt::Deferred(Implement)
        };
    }

    pub(super) fn plan_key(&mut self, key: KeyEvent) -> bool {
        use PlanPrompt::*;
        if let Deferred(choice) = self.plan
            && self.panel == Panel::None
            && self.commands.live().is_empty()
            && key.code == K::F(2)
        {
            self.plan = Focused(choice);
            return true;
        }
        let Focused(choice) = self.plan else {
            return false;
        };
        match key.code {
            K::Esc => self.dismiss_plan(),
            K::Char('c') if key.modifiers.contains(Mod::CONTROL) => self.dismiss_plan(),
            K::F(2) => self.plan = Deferred(choice),
            K::Tab | K::BackTab | K::Up | K::Down if self.answer.is_empty() => {
                self.plan = Focused(if choice == Implement {
                    Revise
                } else {
                    Implement
                });
            }
            K::Enter if key.kind != event::KeyEventKind::Press => (),
            K::Enter if key.modifiers.is_empty() => self.submit_decision(choice),
            K::Enter | K::Char('j')
                if key
                    .modifiers
                    .intersects(Mod::ALT | Mod::SHIFT | Mod::CONTROL) =>
            {
                self.plan = Focused(Revise);
                self.answer.insert_newline();
            }
            _ => {
                if self.answer.input(key) {
                    self.plan = Focused(Revise);
                }
            }
        }
        true
    }

    fn dismiss_plan(&mut self) {
        self.plan = PlanPrompt::Closed;
        self.answer = editor("");
        self.hint = "Plan kept · implementation skipped".into();
    }

    fn submit_decision(&mut self, choice: Decision) {
        let (draft, mode) = if choice == Implement {
            if self.settings.access == Access::Read {
                self.hint = "Read only · F2 then /ask to enable edits".into();
                return;
            }
            (
                "Implement the plan you just proposed. Verify the changes and report any blockers."
                    .to_owned(),
                Mode::Chat,
            )
        } else {
            let revision = self.answer.lines().join("\n");
            if revision.trim().is_empty() {
                self.hint = "Revise · type what should change".into();
                return;
            }
            // Revision text is literal. It cannot invoke a command or expand
            // a paste marker from the separate, possibly unfinished draft.
            (
                self.pastes.fold(format!(
                    "Revise the plan based on this feedback:\n{revision}"
                )),
                Mode::Plan,
            )
        };
        // A plan decision has no attachments or shell results of its own.
        // Preserve everything the user was composing for a later message.
        match self.launch(&draft, mode, &mut vec![], &mut shell::Staged::default()) {
            Ok(()) => {
                self.answer = editor("");
                if mode == Mode::Chat && self.mode == Mode::Plan {
                    self.mode = Mode::Chat;
                }
            }
            Err(error) => self.hint = format!("Couldn't start · {error:#}"),
        }
    }
}

pub(super) fn draw(f: &mut Frame, ui: &Ui, area: Rect) {
    let [title, approve, revise, keys] =
        Layout::vertical([Length(1), Length(1), Min(1), Length(1)]).areas(area);
    f.render_widget(" Plan ready · Implement this plan?".fg(MINT).bold(), title);
    let selected = ui.plan == PlanPrompt::Focused(Implement);
    let access = match ui.settings.access {
        Access::Ask => "ask before edits and commands",
        Access::Write => "auto edits",
        Access::All => "yolo",
        Access::Read => "read-only · switch with /ask first",
    };
    let label = format!(
        " {} Implement now · {access}",
        if selected { "›" } else { " " }
    );
    f.render_widget(
        if selected {
            label.fg(MINT).bold()
        } else {
            label.fg(MUTED)
        },
        approve,
    );
    let [label, edit] = Layout::horizontal([Length(11), Min(0)]).areas(revise);
    f.render_widget(
        if selected {
            "   Revise".fg(MUTED)
        } else {
            " › Revise".fg(MINT).bold()
        },
        label,
    );
    if selected {
        f.render_widget("Type what should change".fg(MUTED), edit);
    } else {
        f.render_widget(&ui.answer, edit);
    }
    let hint = if !ui.hint.is_empty() {
        ui.hint.as_str()
    } else if area.width < 51 {
        if selected {
            " Enter run · Type changes · Esc"
        } else {
            " Enter revise · Esc skip"
        }
    } else if selected {
        " Enter implement · Type to revise · Esc dismiss · F2 draft"
    } else {
        " Enter revise · Esc dismiss"
    };
    f.render_widget(hint.fg(GOLD), keys);
}

#[cfg(test)]
mod tests;
