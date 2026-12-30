//! Live and idle commands must validate the entire request before changing
//! delivery, particularly when resuming a queue recovered from disk.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action<'a> {
    Show,
    Save(bool),
    Pause,
    Resume,
    Edit(usize, &'a str),
    Remove(usize),
}

pub(super) fn parse(arg: &str, count: usize) -> Result<Action<'_>, &'static str> {
    let arg = arg.trim();
    let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
    match (verb, rest.trim_start()) {
        ("", "") => Ok(Action::Show),
        ("pause", "") => Ok(Action::Pause),
        ("resume", "") => Ok(Action::Resume),
        ("save", "on") => Ok(Action::Save(true)),
        ("save", "off") => Ok(Action::Save(false)),
        ("remove" | "edit", args) => {
            let (number, text) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
            let index = number
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .filter(|i| *i < count)
                .ok_or("Use /queue to see waiting prompt numbers")?;
            match verb {
                "remove" if text.is_empty() => Ok(Action::Remove(index)),
                "edit" if !text.is_empty() => Ok(Action::Edit(index, text)),
                _ => Err("Use /queue edit N text or /queue remove N"),
            }
        }
        _ => Err(
            "Use /queue, /queue pause, /queue resume, /queue edit N text, /queue remove N or /queue save on|off",
        ),
    }
}

#[cfg(test)]
mod tests;
