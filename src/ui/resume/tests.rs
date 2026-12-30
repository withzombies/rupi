use super::*;

fn steer(ui: &mut Ui, message: &str) {
    ui.edit = editor(message);
    assert!(ui.key(KeyEvent::new(K::Enter, Mod::NONE)).is_none());
    assert!(ui.edit.is_empty());
}

#[tokio::test]
async fn interrupt_keeps_delivered_corrections_as_context_and_only_requeues_the_rest() -> Result<()>
{
    for restart in [false, true] {
        let (_root, mut ui, mut script) = testing::project()?;
        if restart {
            ui.submit("/queue save on");
        } else {
            ui.journal = None;
        }
        ui.submit("change the files");
        let first = script.next(&mut ui).await;
        steer(&mut ui, "only review them");
        steer(&mut ui, "keep all files unchanged");
        first.answer("checking");
        let second = script.next(&mut ui).await;
        assert_eq!(
            second.users,
            [
                "change the files",
                "only review them",
                "keep all files unchanged"
            ]
        );
        steer(&mut ui, "next question");
        ui.key(KeyEvent::new(K::Esc, Mod::NONE));
        ui.tick().await;
        if restart {
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            ui.restore(saved);
            assert_eq!(ui.edit.lines(), ["keep all files unchanged"]);
            ui.edit = editor("");
        }
        assert!(ui.queue.paused);
        assert_eq!(ui.queue.items.len(), 1);
        assert_eq!(ui.queue.items[0].draft, "next question");
        ui.submit("continue");
        let resumed = script.next(&mut ui).await;
        assert_eq!(
            resumed.users,
            [
                "change the files",
                "only review them",
                "keep all files unchanged",
                "continue"
            ]
        );
        resumed.answer("done");
        script.finish(&mut ui, "done").await;
        if restart {
            let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
            assert_eq!(
                serde_json::to_value(saved.state.messages).unwrap(),
                serde_json::to_value(&ui.session.messages).unwrap()
            );
        }
    }
    Ok(())
}
#[tokio::test]
async fn failed_inference_saves_only_its_own_delivered_input() -> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    let long = "only review this file\n".repeat(100);
    ui.submit("first task");
    let first = script.next(&mut ui).await;
    steer(&mut ui, "first correction");
    first.answer("initial");
    script.next(&mut ui).await.answer("done");
    script.finish(&mut ui, "done").await;
    ui.submit("second task");
    let initial = script.next(&mut ui).await;
    ui.paste_text(&long);
    ui.key(KeyEvent::new(K::Enter, Mod::NONE));
    initial.answer("checking");
    let failed = script.next(&mut ui).await;
    assert_eq!(failed.users.last().unwrap(), &long);
    failed.fail("provider disconnected");
    script.failed(&mut ui, "provider disconnected").await;
    assert!(ui.queue.items.is_empty());
    let saved = ui.journal.as_ref().unwrap().load("latest").unwrap();
    assert_eq!(saved.turns[0].steering, ["first correction"]);
    assert_eq!(saved.turns[1].steering, [long.as_str()]);
    ui.restore(saved);
    assert_eq!(ui.pastes.expand(&ui.edit.lines().join("\n")), long);
    ui.edit = editor("");
    ui.submit("continue");
    let next = script.next(&mut ui).await;
    assert_eq!(
        next.users,
        [
            "first task",
            "first correction",
            "second task",
            long.as_str(),
            "continue"
        ]
    );
    next.answer("done");
    script.finish(&mut ui, "done").await;
    Ok(())
}

#[tokio::test]
async fn replay_shows_delivered_steering_once_even_when_it_looks_like_an_internal_notice()
-> Result<()> {
    let (_root, mut ui, mut script) = testing::project()?;
    ui.submit("test and commit it");
    let lead = script.next(&mut ui).await;
    let first = "Use 3 subagents";
    let second = "[Worker reports] is text I typed";
    steer(&mut ui, first);
    steer(&mut ui, second);
    lead.answer("checking");
    script.complete(&mut ui, "finished").await;
    let saved = ui.journal.as_ref().unwrap().load("latest")?;
    assert_eq!(saved.turns[0].steering, [first, second]);
    ui.pending.clear();
    ui.restore(saved);
    for input in [first, second] {
        assert_eq!(
            ui.pending
                .iter()
                .filter(|line| line.to_string() == format!("› {input}"))
                .count(),
            1
        );
    }
    ui.submit("continue");
    let next = script.next(&mut ui).await;
    assert_eq!(
        next.users,
        ["test and commit it", first, second, "continue"]
    );
    next.answer("ok");
    script.finish(&mut ui, "ok").await;
    Ok(())
}
