//! An interactive plan ends with a user decision. A read-only diff review
//! uses the same agent mode but never offers to execute its findings.
use super::*;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
};

const IMPLEMENTATIONS: &[(Mode, &str)] = &[
    (Mode::Chat, "Chat"),
    (Mode::Swarm, "Swarm"),
    (Mode::PersistentSwarm, "Persistent Swarm"),
];

#[derive(Clone, Copy, Default)]
pub(super) struct Decision {
    implementation: usize,
    revising: bool,
}

const REVISE: &str = "Revise the plan based on this feedback:\n";

/// What the user asked for while planning. A revision refines the request
/// rather than replacing it, so implementation needs all of it.
#[derive(Default)]
pub(super) struct Planning {
    request: String,
    active: bool,
}

impl Planning {
    pub(super) fn begin(&mut self, mode: Mode, text: &str) {
        self.active = mode == Mode::Plan;
        if !self.active {
            return;
        }
        let resumed = !self.request.is_empty();
        match text.strip_prefix(REVISE) {
            Some(feedback) if resumed => self.add(feedback),
            _ if resumed && text.trim().eq_ignore_ascii_case("continue") => (),
            _ => self.request = text.into(),
        }
    }

    /// Record corrections that reached the current turn.
    pub(super) fn steer(&mut self, messages: &[String]) {
        if self.active {
            messages.iter().for_each(|s| self.add(s));
        }
    }

    fn add(&mut self, text: &str) {
        self.request.push_str("\n\n");
        self.request.push_str(text);
    }
}

#[derive(Default)]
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

    pub(super) fn revise(&mut self) {
        if let Self::Focused(choice) = self {
            choice.revising = true;
        }
    }
}

impl Ui {
    pub(super) fn defer_plan(&mut self) {
        self.answer = editor("");
        self.answer.set_placeholder_text("What should change?");
        self.plan = PlanPrompt::Deferred(Decision::default());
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
            self.plan = PlanPrompt::Focused(Decision::default());
        }
    }

    pub(super) fn plan_key(&mut self, key: KeyEvent) -> bool {
        use PlanPrompt::*;
        if let Deferred(choice) = self.plan
            && self.panel == Panel::None
            && self.commands.live().is_empty()
            && input::switch(key)
        {
            self.plan = Focused(choice);
            return true;
        }
        let Focused(mut choice) = self.plan else {
            return false;
        };
        match key.code {
            _ if input::switch(key) => self.plan = Deferred(choice),
            K::Esc => self.dismiss_plan(),
            K::Char('c') if key.modifiers.contains(Mod::CONTROL) => self.dismiss_plan(),
            K::Left | K::Right if !choice.revising && key.modifiers.is_empty() => {
                let count = IMPLEMENTATIONS.len();
                let step = if key.code == K::Right { 1 } else { count - 1 };
                choice.implementation = (choice.implementation + step) % count;
                self.plan = Focused(choice);
            }
            K::Tab | K::BackTab | K::Up | K::Down if self.answer.is_empty() => {
                choice.revising = !choice.revising;
                self.plan = Focused(choice);
            }
            K::Enter if key.modifiers.is_empty() => self.submit_decision(choice),
            _ => {
                if self.answer.input(key) {
                    self.plan.revise();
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

    /// Reopen the offer from the composer. Returns false if there is none.
    pub(super) fn review_plan(&mut self) -> bool {
        if let PlanPrompt::Deferred(choice) = self.plan {
            self.plan = PlanPrompt::Focused(choice);
        }
        self.plan.focused()
    }

    fn submit_decision(&mut self, mut choice: Decision) {
        // The revision box is the only editor here, so accept the commands
        // that lead out of it. Any other text is feedback.
        let typed = self.answer.lines().join("\n");
        let typed = typed.trim();
        if choice.revising
            && (typed == "/draft" || typed == "/ask" && self.settings.access == Access::Read)
        {
            self.answer = editor("");
            choice.revising = false;
            self.plan = if typed == "/draft" {
                PlanPrompt::Deferred(choice)
            } else {
                self.set_access(Access::Ask);
                PlanPrompt::Focused(choice)
            };
            return;
        }
        let (mode, text) = if choice.revising {
            let revision = self.answer.lines().join("\n");
            if revision.trim().is_empty() {
                self.hint = "Revise · type what should change".into();
                return;
            }
            (Mode::Plan, format!("{REVISE}{revision}"))
        } else {
            if self.settings.access == Access::Read {
                self.hint = "Read only · type /ask to enable edits".into();
                return;
            }
            let mode = IMPLEMENTATIONS[choice.implementation].0;
            (mode, self.implementation_task(mode))
        };
        // The decision is literal. Never expand markers or take attachments
        // from the separate, possibly unfinished composer draft.
        let draft = self.pastes.fold(text);
        match self.launch(&mut Turn::decision(draft, mode)) {
            Ok(()) => self.answer = editor(""),
            Err(error) => self.hint = format!("Couldn't start · {error:#}"),
        }
    }

    fn implementation_task(&self, mode: Mode) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let task =
            "Implement the plan you just proposed. Verify the changes and report any blockers.";
        if mode != Mode::PersistentSwarm {
            return task.into();
        }
        // Persistent checklists are keyed by task text. Distinguish proposals
        // for the same request without repeating the assistant's plan as user input.
        let mut id = DefaultHasher::new();
        self.last_answer.hash(&mut id);
        format!(
            "{task}\n\n[Planning request for plan {:016x}]\n{}",
            id.finish(),
            self.planning.request
        )
    }
}

pub(super) fn draw(f: &mut Frame, ui: &Ui, area: Rect) {
    let PlanPrompt::Focused(choice) = ui.plan else {
        return;
    };
    let selected = !choice.revising;
    let (mode, name) = IMPLEMENTATIONS[choice.implementation];
    let read_only = ui.settings.access == Access::Read;
    let narrow = area.width < 52;
    let action = match (selected, read_only) {
        (false, _) => "Enter revise",
        (true, true) => "Type /ask",
        (true, false) if narrow => "Enter run",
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
        if selected {
            let key = if read_only { "/ask" } else { "Enter" };
            let mut label = format!(" Plan ready ←{name}→ {key}");
            if label.chars().count() > usize::from(area.width) {
                label = format!(" ←{name}→ {key}");
            }
            f.render_widget(label.fg(MINT).bold(), title);
            let hint = if ui.hint.is_empty() {
                " Type to revise · Esc dismiss"
            } else {
                &ui.hint
            };
            f.render_widget(hint.fg(GOLD), body);
        } else {
            f.render_widget(format!(" Plan ready · {action}").fg(MINT).bold(), title);
            f.render_widget(&ui.answer, body);
        }
        return;
    }
    let [title, approve, revise, keys] =
        Layout::vertical([Length(1), Length(1), Min(1), Length(1)]).areas(area);
    let heading = match (
        selected && mode == Mode::PersistentSwarm && !read_only,
        narrow,
    ) {
        (true, true) => " Plan ready · Ongoing work",
        (true, false) => " Plan ready · Keeps working after implementation",
        (false, true) => " Plan ready · Implement?",
        (false, false) => " Plan ready · Implement this plan?",
    };
    f.render_widget(heading.fg(MINT).bold(), title);
    let access = match ui.settings.access {
        Access::Ask if area.width < 72 => "ask",
        Access::Write if narrow => "auto",
        Access::Read if narrow => "read",
        Access::Ask => "ask before edits and commands",
        Access::Write => "auto edits",
        Access::All => "yolo",
        Access::Read => "read-only",
    };
    let prefix = if selected { "›" } else { " " };
    let label = if narrow || read_only {
        format!(" {prefix} ←{name}→ · {access}")
    } else {
        format!(" {prefix} Implement now · ← {name} → · {access}")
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
    } else if narrow || read_only {
        format!(" {action} · ←/→ Mode · Esc")
    } else if area.width < 70 {
        format!(" {action} · ←/→ Mode · Esc · ^G draft")
    } else {
        format!(" ←/→ Mode · {action} · Type to revise · Esc dismiss · ^G draft")
    };
    f.render_widget(hint.fg(GOLD), keys);
}

#[cfg(test)]
mod tests;
