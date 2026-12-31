use super::*;

fn exchange(name: &str, args: Value, content: &str) -> [Message; 2] {
    let call = Call {
        id: "same-id".into(),
        name: name.into(),
        args,
    };
    let result = ToolResult::from_call(&call, Ok(content.into()));
    [
        Message::Assistant(Reply {
            calls: vec![call],
            ..Default::default()
        }),
        Message::Results(vec![result]),
    ]
}

#[test]
fn compact_inspections_only_when_the_worker_still_sees_the_identical_result() {
    let original = "many matches here\n".repeat(100);
    for (name, args) in [
        ("grep", json!({"pattern":"a"})),
        ("find", json!({"pattern":"*.rs"})),
        ("ls", json!({})),
    ] {
        let first = exchange(name, args.clone(), &original);
        let mut history = first.to_vec();
        assert!(worker_view(&history, "").is_none());
        history.extend(exchange(name, json!({"path":"other"}), &original));
        assert!(worker_view(&history, "").is_none());
        history.extend(first.clone());
        let view = worker_view(&history, "").unwrap();
        assert_eq!(
            serde_json::to_value(&history[..4]).unwrap(),
            serde_json::to_value(&view[..4]).unwrap()
        );
        let Message::Results(last) = &view[5] else {
            panic!()
        };
        assert!(last[0].content.len() < 180 && last[0].content.contains(name));
        let Message::Results(full) = &history[5] else {
            panic!()
        };
        assert_eq!(full[0].content, original);
        history.extend(exchange(name, args, "changed"));
        let next = worker_view(&history, "").unwrap();
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::to_value(&next[..6]).unwrap()
        );
        assert!(worker_view(&history[4..], "").is_none());
    }
}

#[test]
fn partial_and_failed_inspections_never_turn_into_a_match() {
    for text in [
        format!("{}\n[continue with offset=2001]", "x".repeat(1000)),
        format!(
            "{}\n[result_page id=r1 · 110000 bytes, excerpt]\n",
            "x".repeat(1000)
        ),
        format!("{}\n[truncated at 50 KiB]", "x".repeat(1000)),
    ] {
        let pair = exchange("read", json!({"path":"x"}), &text);
        let history = [pair.clone(), pair].concat();
        assert!(worker_view(&history, "").is_none());
    }
    let mut failed = exchange("read", json!({"path":"x"}), &"y".repeat(1000));
    let Message::Results(rs) = &mut failed[1] else {
        panic!()
    };
    rs[0].error = true;
    let mut history = failed.to_vec();
    history.extend(exchange("read", json!({"path":"x"}), &"y".repeat(1000)));
    assert!(worker_view(&history, "").is_none());
}

#[test]
fn a_change_back_to_visible_project_text_is_still_a_change() {
    let project = "the original reference\n".repeat(50);
    for other in ["shorter".to_owned(), "different".repeat(90)] {
        let mut history = vec![Message::User(project.clone())];
        for version in [&other, &project] {
            history.extend(exchange("read", json!({"path":"AGENTS.md"}), version));
        }
        assert!(worker_view(&history, &project).is_none());
    }
}
