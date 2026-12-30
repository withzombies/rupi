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
    Deferred(Decision),
    Focused(Decision),
}

impl PlanPrompt {
    pub(super) fn focused(&self) -> bool {
        matches!(self, Self::Focused(_))
    }
}

impl Ui {
    pub(super) fn defer_plan(&mut self) {
        self.answer = editor("");
        self.answer.set_placeholder_text("What should change?");
        self.plan = PlanPrompt::Deferred(Implement);
    }

    pub(super) fn offer_plan(&mut self) {
        self.defer_plan();
        // Don't interpret Enter on a draft or another panel as approval.
        if self.panel == Panel::None
            && self.edit.is_empty()
            && self.images.is_empty()
            && self.commands.live().is_empty()
            && self.user_shell.is_none()
        {
            self.plan = PlanPrompt::Focused(Implement);
        }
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
        let draft = if choice == Implement {
            if self.settings.access == Access::Read {
                self.hint = "Read only · F2 then /ask to enable edits".into();
                return;
            }
            "Implement the plan you just proposed. Verify the changes and report any blockers."
                .to_owned()
        } else {
            let revision = self.answer.lines().join("\n");
            if revision.trim().is_empty() {
                self.hint = "Revise · type what should change".into();
                return;
            }
            // Revision text is literal. It cannot invoke a command or expand
            // a paste marker from the separate, possibly unfinished draft.
            self.pastes.fold(format!(
                "Revise the plan based on this feedback:\n{revision}"
            ))
        };
        // A plan decision has no attachments or shell results of its own.
        // Preserve everything the user was composing for a later message.
        match self.launch(&mut Turn::decision(draft, choice)) {
            Ok(()) => self.answer = editor(""),
            Err(error) => self.hint = format!("Couldn't start · {error:#}"),
        }
    }
}

pub(super) fn draw(f: &mut Frame, ui: &Ui, area: Rect) {
    let selected = ui.plan == PlanPrompt::Focused(Implement);
    let read_only = ui.settings.access == Access::Read;
    let action = match (selected, read_only) {
        (false, _) => "Enter revise",
        (true, true) => "F2 then /ask",
        (true, false) if area.width < 51 => "Enter run",
        (true, false) => "Enter implement",
    };
    if area.height < 4 {
        if !selected && area.height == 1 {
            let [label, edit] = Layout::horizontal([Length(16), Min(0)]).areas(area);
            f.render_widget(" Enter revise › ".fg(MINT), label);
            f.render_widget(&ui.answer, edit);
            return;
        }
        let [title, body] = Layout::vertical([Length(1), Min(0)]).areas(area);
        f.render_widget(format!(" Plan ready · {action}").fg(MINT).bold(), title);
        if selected {
            let hint = if ui.hint.is_empty() {
                " Type to revise · Esc dismiss"
            } else {
                &ui.hint
            };
            f.render_widget(hint.fg(GOLD), body);
        } else {
            f.render_widget(&ui.answer, body);
        }
        return;
    }
    let [title, approve, revise, keys] =
        Layout::vertical([Length(1), Length(1), Min(1), Length(1)]).areas(area);
    f.render_widget(" Plan ready · Implement this plan?".fg(MINT).bold(), title);
    let access = match ui.settings.access {
        Access::Ask => "ask before edits and commands",
        Access::Write => "auto edits",
        Access::All => "yolo",
        Access::Read => "read-only · switch with /ask first",
    };
    let prefix = if selected { "›" } else { " " };
    let label = if read_only {
        format!(" {prefix} {access}")
    } else {
        format!(" {prefix} Implement now · {access}")
    };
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
        ui.hint.clone()
    } else if !selected {
        format!(" {action} · Esc dismiss")
    } else if area.width < 51 {
        format!(" {action} · Type to revise · Esc")
    } else if read_only {
        format!(" {action} · Type to revise · Esc dismiss")
    } else {
        format!(" {action} · Type to revise · Esc dismiss · F2 draft")
    };
    f.render_widget(hint.fg(GOLD), keys);
}

#[cfg(test)]
mod tests;
