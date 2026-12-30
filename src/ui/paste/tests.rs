use super::*;
use event::{Event, KeyEventKind};

fn batch(mut keys: impl Iterator<Item = Event>) -> VecDeque<Event> {
    collect_batch(keys.next().unwrap(), |_| Ok(keys.next())).unwrap()
}

#[test]
fn ordinary_keys_and_modifiers_keep_their_meaning() {
    let keys = [
        KeyEvent::new(K::Char('A'), Mod::SHIFT),
        KeyEvent::new(K::Enter, Mod::NONE),
        KeyEvent::new(K::Tab, Mod::NONE),
        KeyEvent::new(K::Up, Mod::ALT),
    ]
    .map(Event::Key);
    assert_eq!(batch(keys.clone().into_iter()), keys);
}

#[test]
fn release_events_do_not_split_a_long_paste_into_individual_commands() {
    let text = format!("!printf first\r\t{}", "λ".repeat(THRESHOLD));
    let keys = text.chars().flat_map(|ch| {
        let key = KeyEvent::new(
            match ch {
                '\r' => K::Enter,
                '\t' => K::Tab,
                _ => K::Char(ch),
            },
            Mod::NONE,
        );
        [
            Event::Key(key),
            Event::Key(KeyEvent {
                kind: KeyEventKind::Release,
                ..key
            }),
        ]
    });
    let end = Event::Key(KeyEvent::new(K::Esc, Mod::NONE));
    let events = batch(keys.chain([end.clone()]));
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], Event::Paste(text));
    assert_eq!(events[1], end);
}

#[test]
fn nested_or_unknown_markers_remain_literal() {
    let mut p = Pastes::default();
    let one = p.fold("x".repeat(1025));
    let two = p.fold(format!("{one} literal"));
    assert_eq!(p.expand(&two), format!("{one} literal"));
    assert_eq!(p.expand("[pasted 1 lines #999]"), "[pasted 1 lines #999]");
    assert_eq!(p.fold("a".repeat(1024)), "a".repeat(1024));
}

#[test]
fn history_quotes_command_prefixes_once_even_for_folded_prompts() {
    let mut pastes = Pastes::default();
    for prefix in ["!", "!!", "/plan ", "  /tmp/", r"\!", r"\/", "regular "] {
        for suffix in [
            "a".to_owned(),
            "λ".repeat(2000),
            "[pasted 1 lines #1]".into(),
        ] {
            let text = format!("{prefix}{suffix}");
            let draft = pastes
                .recall(&input::quote_prompt(&text))
                .lines()
                .join("\n");
            assert!(!draft.trim_start().starts_with(['/', '!']));
            assert_eq!(pastes.expand(input::unquote_prompt(&draft)), text);
        }
    }
}
