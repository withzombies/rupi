use super::*;

#[tokio::test(start_paused = true)]
async fn board_recap_is_scoped_bounded_and_does_not_keep_waking_waiters() {
    let board = Board::default();
    let send = |name: &str, message: &str| {
        board.post(Post {
            from: "api".into(),
            to: Some(name.into()),
            message: message.into(),
        })
    };
    for i in 0..6 {
        send("client", &format!("version {i}"));
    }
    send("docs", "separate task");
    let mut client = Run {
        who: "client",
        progress: None,
        prefill: None,
        board: &board,
        owners: None,
        handoffs: HashSet::new(),
        mode: Mode::Swarm,
        cursor: board.read("client", 0).0,
        last_check: 0,
    };
    let start = tokio::time::Instant::now();
    let recent = client.check_board(5, &()).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(recent.contains("already delivered"));
    assert_eq!(recent.matches("api → client").count(), 4);
    assert!(!recent.contains("version 1") && !recent.contains("separate task"));
    assert!(recent.find("version 2").unwrap() < recent.find("version 5").unwrap());

    let still = client.check_board(5, &()).await;
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert!(still.contains("No new posts") && still.contains("version 5"));
    send("client", "new revision");
    let fresh = client.check_board(5, &()).await;
    assert_eq!(fresh.matches("new revision").count(), 1);
    assert!(!fresh.contains("separate task"));
}

#[test]
fn paged_board_preserves_late_warnings_and_direct_message_scope() {
    let board = Board::default();
    for (from, to, message) in [
        ("tests", Some("lead"), "λ".repeat(16_000)),
        ("api", Some("lead"), "β".repeat(16_000)),
        ("dev", Some("docs"), "changed return type".into()),
        ("dev", None, "all clear".into()),
    ] {
        board.post(Post {
            from: from.into(),
            to: to.map(str::to_owned),
            message,
        });
    }
    let (next, page1) = board.read("lead", 0);
    assert_eq!(next, 1);
    assert!(page1.contains("#1 tests → lead"));
    assert_eq!(page1.matches('λ').count(), 16_000);
    let (end, page2) = board.read("lead", next);
    assert_eq!(end, 4);
    assert_eq!(page2.matches('β').count(), 16_000);
    assert!(page2.contains("#3 dev → docs: changed return type"));
    assert!(page2.contains("#4 dev → all: all clear"));
    assert!(!board.read("tests", 0).1.contains("changed return type"));
    assert!(board.read("docs", 0).1.contains("changed return type"));
}
