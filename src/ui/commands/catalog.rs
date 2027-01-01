//! The picker inserts the first word of each usage. Help shows the full
//! syntax with exactly the same description.
pub(in crate::ui) type Entry = (&'static str, &'static str);

const SHORTCUTS: &[Entry] = &[
    (
        "Plan ready",
        "On Implement, use ←/→ for Chat, Swarm or Persistent Swarm. Enter starts work. Type to revise.",
    ),
    (
        "Ctrl-G",
        "Switch between a plan or question and your draft, like /decide and /draft. Esc dismisses a plan.",
    ),
    (
        "Enter during work",
        "Send guidance before the next model step.",
    ),
    (
        "Tab during work",
        "Queue text, including literal slash commands. Persistent mode runs queued turns as chat.",
    ),
    (
        "Alt-Up / Alt-Down",
        "Recall the newest queued turn or resume a paused queue.",
    ),
    (
        "!cmd / !!cmd",
        "Run Bash now. ! shares with your next message. !! stays private.",
    ),
    (
        "/",
        "Choose a command with arrows, a number or Tab. Available during work.",
    ),
    (
        "Up / Down",
        "Recall a prompt or restore your draft. Ctrl-P and Ctrl-N also work.",
    ),
    (
        "Ctrl-R",
        "Search prompt history. Repeat to go further back.",
    ),
    (
        "Tab / Ctrl-J",
        "Complete a path or command / insert a newline (also Alt-Enter).",
    ),
    (
        "Ctrl-A / Ctrl-E",
        "Start or end of line. Ctrl-B / Ctrl-F move one character.",
    ),
    (
        "Ctrl-U / K / W",
        "Clear to start, end or previous word. Ctrl-Y restores or copies the selection or answer.",
    ),
    (
        "Ctrl-C / Ctrl-V",
        "Copy selection or paste text or an image. Cmd-C / Cmd-V when forwarded.",
    ),
    (
        "Ctrl-X",
        "Copy highlighted prompt, session, post or agent transcript.",
    ),
    (
        "Shift-Tab",
        "Previous option in a question. Otherwise cycle permissions.",
    ),
    ("Ctrl-T", "Toggle display of provider thinking blocks."),
    ("Ctrl-O", "Activity · 1 Agents  2 Jobs  3 Board · Esc back"),
    ("Alt-R", "Read the last complete answer from the start."),
    ("Alt-T / Alt-M", "Task list or model picker."),
    (
        "Activity",
        "← → tabs · Enter expand · PgUp scroll · f follow · x stop job",
    ),
    (
        "Board p / m / o / c",
        "Filter by participant, reply, open sender, copy post",
    ),
    ("Esc / Ctrl-C", "Back, cancel a run or clear the prompt."),
    ("Modes", "Add a task to apply once. Bare modes persist."),
    ("Rates", "Combined across agents. ~ means estimated tokens."),
];

const ALWAYS: &[Entry] = &[
    ("/ask", "Ask before edits and Bash commands"),
    ("/auto", "Allow file edits"),
    ("/yolo", "Allow edits and Bash without approval"),
    ("/read", "Inspect only"),
    ("/cancel NAME", "Stop one active swarm assignment"),
    (
        "/access [MODE]",
        "Set permissions · read, ask, auto or yolo",
    ),
    ("/activity", "Browse agents, jobs and swarm messages"),
    ("/agents", "Browse workers · c selects output to copy"),
    ("/board", "Browse swarm posts · m to message"),
    ("/post [@name] text", "Message the running swarm"),
    (
        "/decide",
        "Return to the waiting plan, question or approval",
    ),
    (
        "/draft",
        "Leave a plan or question open and edit your message",
    ),
    ("/stop", "Cancel this turn and keep completed edits"),
    (
        "/timeout [name] N|off",
        "Set seconds from now or remove a timer · omit name for future commands · /timeout lists timers",
    ),
    (
        "/kill [name]",
        "Stop a Bash command or job #ID and let the agent continue",
    ),
    ("/bg COMMAND", "Run background Bash and share the result"),
    (
        "/queue",
        "List, pause, resume, edit N text or remove N · save on/off for text recovery",
    ),
    (
        "/logs on|off",
        "Retain output · /logs #1 query to search · off clears logs",
    ),
    ("/background", "Move the running lead command into /jobs"),
    ("/jobs [#ID]", "Browse shells or inspect one background job"),
    (
        "/retry [name]",
        "Restart one unfinished model request with current settings",
    ),
    (
        "/objective [pause|revise TASK|resume|clear]",
        "Manage the last goal or persistent task",
    ),
    ("/todo", "Show task progress"),
    (
        "/effort LEVEL",
        "Set reasoning effort · auto for profile · none for direct · default for server settings",
    ),
    (
        "/usage",
        "Show output tokens, turn and 1m rates, wait and stream times",
    ),
    ("/limits", "Show model limits and token budget"),
    ("/tokens N", "Set output token cap for new requests"),
    ("/thinking [on|off]", "Toggle display of thinking blocks"),
    (
        "/copy",
        "Copy last answer · code for first fenced block · error, prompt or draft",
    ),
    ("/answer", "Read the last complete answer · Alt-R"),
    ("/select", "Freeze output and select text to copy"),
    ("/help", "Show commands and keys"),
];

const IDLE: &[Entry] = &[
    (
        "/allow-check COMMAND",
        "Approve an exact sandboxed lead command in ask mode · clear to revoke",
    ),
    ("/skills", "List project skills"),
    ("/skill NAME TASK", "Include a project skill for one turn"),
    (
        "/fork",
        "Copy conversation · --worktree NAME also creates a branch",
    ),
    (
        "/scope [repo|local]",
        "Preview or change project instruction and Git scope",
    ),
    ("/changes", "Show the last turn diff"),
    ("/review [focus]", "Review the last turn diff read-only"),
    (
        "/compact [undo|auto|off]",
        "Shorten history locally or restore it",
    ),
    (
        "/context",
        "See project instructions and input estimate · full or default",
    ),
    (
        "/plan [task]",
        "Inspect and plan · confirm before implementation",
    ),
    ("/goal [task]", "Continue through verification or a blocker"),
    ("/swarm [task]", "Coordinate workers on a shared board"),
    (
        "/persistent [task]",
        "Toggle continuous work or run one task until stopped, limited or blocked",
    ),
    ("/persistent-swarm [task]", "Keep improving with a swarm"),
    (
        "/reviewed [task]",
        "Have a reviewer suggest follow-ups after each answer",
    ),
    ("/chat [task]", "Return to ordinary conversation"),
    ("/model [name]", "Pick an HTTP model"),
    ("/models", "Refresh HTTP model discovery"),
    (
        "/sandbox",
        "Bash isolation on/off · add, read, toolchain, loopback or reset",
    ),
    ("/attach PATH", "Review and attach an image"),
    ("/detach [all]", "Remove the last image or all images"),
    (
        "/vision [on]",
        "Check image support or confirm it for unknown models",
    ),
    ("/history", "Search saved prompts"),
    (
        "/paste",
        "Paste text or an image locally · in Rex use Paste or Compose",
    ),
    (
        "/suggest [on|off]",
        "Request a follow-up draft · Tab to accept",
    ),
    ("/next", "Load the suggested prompt for editing"),
    (
        "/restore [--apply] [PATH]",
        "Preview or restore the last file-tool change",
    ),
    ("/search TEXT", "Find text in saved prompts and answers"),
    ("/sessions", "Browse saved conversations in this workspace"),
    ("/resume [ID]", "Open a saved conversation"),
    ("/restart", "Reload the current or most recent conversation"),
    (
        "/new [discard]",
        "Start fresh and keep saved conversations · discard to drop a waiting queue",
    ),
    ("/clear [discard]", "Start a new conversation"),
    ("/quit [discard]", "Exit · discard to drop a waiting queue"),
];

pub(in crate::ui) fn help() -> impl Iterator<Item = Entry> {
    SHORTCUTS.iter().chain(ALWAYS).chain(IDLE).copied()
}

fn commands(live: bool) -> impl Iterator<Item = Entry> {
    ALWAYS
        .iter()
        .chain(IDLE.iter().filter(move |_| !live))
        .map(|&(usage, desc)| (usage.split_once(' ').map_or(usage, |(name, _)| name), desc))
}

pub(super) fn known(name: &str) -> bool {
    matches!(name, "/" | "/exit") || commands(false).any(|(cmd, _)| cmd == name)
}

pub(super) fn matches(query: &str, live: bool) -> Vec<Entry> {
    if !query.starts_with('/') || query.len() > 22 || query.contains(char::is_whitespace) {
        return vec![];
    }
    let mut found = vec![];
    for (cmd, desc) in commands(live) {
        let score = if cmd == query {
            0
        } else if cmd.starts_with(query) {
            1
        } else if query.len() >= 4 {
            let distance = strsim::damerau_levenshtein(query, cmd);
            if distance > 2 {
                continue;
            }
            distance + 1
        } else {
            continue;
        };
        found.push((score, (cmd, desc)));
    }
    found.sort_by_key(|p| p.0);
    found.into_iter().map(|(_, e)| e).collect()
}
