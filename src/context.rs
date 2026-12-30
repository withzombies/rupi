//! Bounded text for both manual compaction and provider overflow recovery.
use crate::{Message, Post, Reply};

pub(crate) const ENTRY_BYTES: usize = 640;

pub(crate) fn excerpt(text: &str, limit: usize) -> String {
    with_marker(text, limit, " … ")
}

pub(crate) fn with_marker(text: &str, limit: usize, marker: &str) -> String {
    if text.len() <= limit {
        return text.into();
    }
    let Some(room) = limit.checked_sub(marker.len()) else {
        return text[..text.floor_char_boundary(limit)].into();
    };
    let (head, tail) = edges(text, room);
    format!("{head}{marker}{tail}")
}

pub(crate) fn edges(text: &str, room: usize) -> (&str, &str) {
    let room = room.min(text.len());
    let head = text.floor_char_boundary(room / 2);
    let tail = text.ceil_char_boundary(text.len() - (room - head));
    (&text[..head], &text[tail..])
}

pub(crate) enum Notice {
    Worker,
    Tool,
    Automatic,
}

// Historical transcripts use the user role for both input and context.
// These labels only group excerpts. Live corrections have exact positions.
pub(crate) fn notice(text: &str) -> Option<Notice> {
    if text.starts_with("[Swarm posts") || text.starts_with("[Worker reports]") {
        Some(Notice::Worker)
    } else if ["[Background Bash", "[User command", "[Turn diff"]
        .iter()
        .any(|s| text.starts_with(s))
    {
        Some(Notice::Tool)
    } else if [
        "[Automatic follow-up for ",
        "[Persistent follow-up]",
        "[Question response]",
        "[Swarm] ",
        "[rupi progress check]",
        "[rupi] ",
        "[Workspace file names, for reference]",
        "Continue toward the goal. Call finish_goal ",
        "Continue coordinating. ",
    ]
    .iter()
    .any(|s| text.starts_with(s))
    {
        Some(Notice::Automatic)
    } else {
        None
    }
}

/// Best effort for journals written before delivered corrections were
/// recorded separately. Only inspect messages following the actual prompt.
/// Use for display, never to authorize or dispatch input.
#[cfg(feature = "cli")]
pub fn legacy_steering(prompt: &str, messages: &[Message]) -> Vec<String> {
    messages.iter()
        .skip_while(|m| !matches!(m, Message::User(text) | Message::UserImages { text, .. } if text == prompt))
        .skip(1)
        .filter_map(|m| match m {
            Message::User(s) if notice(s).is_none() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// Build a local, text-only summary. The byte budget is shared between
/// nonempty sections and excludes their labels and the message envelope.
pub fn compact_history<'a>(
    history: impl IntoIterator<Item = &'a Message>,
    posts: &[Post],
    cap: usize,
) -> Vec<Message> {
    let mut requests = vec![];
    let mut actions = vec![];
    let mut workers = vec![];
    let mut automatic = vec![];
    let mut answers = vec![];
    for message in history {
        match message {
            Message::User(s) => {
                let entries = match notice(s) {
                    Some(Notice::Worker) => &mut workers,
                    Some(Notice::Tool) => &mut actions,
                    Some(Notice::Automatic) => &mut automatic,
                    None => &mut requests,
                };
                entries.push(excerpt(s, ENTRY_BYTES));
            }
            Message::UserImages { text, .. } => {
                requests.push(format!("{} [images omitted]", excerpt(text, ENTRY_BYTES)))
            }
            Message::Assistant(r) if !r.text.is_empty() => {
                answers.push(excerpt(&r.text, ENTRY_BYTES))
            }
            Message::Results(results) => {
                for r in results {
                    actions.push(format!(
                        "{} {} · {}",
                        r.name,
                        if r.error { "failed" } else { "result" },
                        excerpt(&r.content, ENTRY_BYTES)
                    ));
                }
            }
            _ => (),
        }
    }
    workers.extend(
        posts
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(|p| format!("{} · {}", p.from, excerpt(&p.message, 480))),
    );
    let sections = [
        ("Requests and context", requests),
        ("Tool results", actions),
        ("Answers", answers),
        ("Worker reports", workers),
        ("Automatic follow-ups", automatic),
    ];
    let share = cap
        / sections
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .count()
            .max(1);
    let mut digest = String::new();
    for (label, entries) in sections {
        if !entries.is_empty() {
            digest.push_str(&format!(
                "{label}\n{}\n",
                excerpt(&entries.join("\n"), share)
            ));
        }
    }
    vec![
        Message::User("Review the previous conversation summary.".into()),
        Message::Assistant(Reply {
            text: format!(
                "[History excerpts only. Actions already attempted. Verify current state.]\n{digest}"
            ),
            ..Default::default()
        }),
    ]
}

#[cfg(test)]
mod tests;
