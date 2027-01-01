use super::*;
use testing::{copied, key, render, ui, ui_with_model};

#[test]
fn refreshing_reapplies_the_requested_budget_not_the_previous_cap() {
    let mut u = ui_with_model();
    u.submit("/tokens 7000");
    u.submit("/effort low");
    assert_eq!(u.choice.as_ref().unwrap().endpoint.max_tokens, 3072);
    for (window, ceiling, expected) in
        [(65536, 9000, 7000), (6000, 6000, 3000), (65536, 8000, 7000)]
    {
        let mut fresh = ui_with_model().list;
        let m = &mut fresh.models[0];
        m.output_limit = Some(ceiling);
        m.context = Some(window);
        m.cap_output();
        u.refresh_models(fresh);
        for model in [&u.list.models[0], u.choice.as_ref().unwrap()] {
            assert_eq!(model.endpoint.max_tokens, expected);
            assert_eq!(model.endpoint.effort, Some(Effort::Low));
        }
    }
}

#[test]
fn exact_labels_unique_ids_and_numbers_select_the_same_model_as_the_picker() {
    let mut u = ui();
    let mut list = ui_with_model().list;
    let mut second = list.models[0].clone();
    second.provider = "other".into();
    list.models.push(second);
    u.refresh_models(list);
    assert_eq!(u.choice.as_ref().unwrap().label(), "local/test");
    u.submit("/model test");
    assert!(u.pending.pop().unwrap().to_string().contains("ambiguous"));
    assert_eq!(u.choice.as_ref().unwrap().provider, "local");
    u.submit("/model other/test");
    assert_eq!(u.choice.as_ref().unwrap().provider, "other");
    u.submit("/model 1");
    assert_eq!(u.choice.as_ref().unwrap().provider, "local");
    u.submit("/models");
    key(&mut u, K::Char('j'), Mod::NONE);
    key(&mut u, K::Char('x'), Mod::CONTROL);
    assert_eq!(copied(&mut u), "other/test");
    assert!(render(&mut u, 100, 20).contains("other/test"));
    key(&mut u, K::Enter, Mod::NONE);
    assert_eq!(u.choice.as_ref().unwrap().provider, "other");
    assert!(u.panel == Panel::None && u.check_model);
    u.submit("/model 0");
    assert!(
        u.pending
            .pop()
            .unwrap()
            .to_string()
            .contains("unknown model")
    );
    u.submit("/models");
    assert_eq!(u.index, 1);
    assert_eq!(
        u.key(KeyEvent::new(K::Char('r'), Mod::NONE)).as_deref(),
        Some("/models")
    );
}

#[test]
fn refreshing_while_another_model_is_selected_retains_overrides_per_model() {
    let mut u = ui_with_model();
    let mut second = u.list.models[0].clone();
    second.id = "other".into();
    u.list.models.push(second.clone());
    u.submit("/tokens 1111");
    u.submit("/effort low");
    u.submit("/model other");
    u.submit("/tokens 2222");
    let mut fresh = ui_with_model().list;
    fresh.models.insert(0, second);
    u.refresh_models(fresh);
    assert_eq!(u.choice.as_ref().unwrap().endpoint.max_tokens, 2222);
    u.submit("/model test");
    assert_eq!(u.choice.as_ref().unwrap().endpoint.max_tokens, 1111);
    assert_eq!(
        u.choice.as_ref().unwrap().endpoint.effort,
        Some(Effort::Low)
    );
}

#[tokio::test]
async fn model_outage_and_switch_keep_state() {
    let mut ui = testing::ui_with_model();
    ui.session.messages.push(Message::User("original".into()));
    ui.edit = editor("waiting");
    ui.queue_turn();
    ui.queue.pause();
    ui.refresh_models(Catalog::default());
    assert!(ui.list.errors[0].contains("retry"));
    let mut other = ui.choice.clone().unwrap();
    other.id = "other".into();
    ui.list.models.push(other);
    ui.choose(1);
    assert_eq!(ui.choice.unwrap().id, "other");
    assert_eq!(ui.queue.items[0].draft, "waiting");
    assert_eq!(ui.session.messages.len(), 1);
}

#[test]
fn a_reused_label_on_a_different_server_is_a_different_choice() -> Result<()> {
    let mut u = ui_with_model();
    u.submit("/tokens 1234");
    let mut discovered = ui_with_model().list;
    let new = &mut discovered.models[0];
    new.endpoint = Endpoint::new(Api::OpenAi, "http://127.0.0.1:2/v1", None)?;
    new.cap_output();
    u.refresh_models(discovered);
    assert!(u.list.errors[0].contains("Stale model"));
    assert_eq!(u.list.models.len(), 2);
    assert_eq!(u.list.models[0].endpoint.max_tokens, 1234);
    assert_eq!(u.list.models[1].endpoint.max_tokens, 3072);
    u.submit("/model 2");
    assert_eq!(
        u.choice.as_ref().unwrap().endpoint.origin(),
        "http://127.0.0.1:2"
    );
    u.submit("/tokens 2345");
    u.submit("/models");
    assert_eq!(u.index, 1);
    assert_eq!(u.list.models[0].endpoint.max_tokens, 1234);
    assert_eq!(u.list.models[1].endpoint.max_tokens, 2345);
    Ok(())
}

#[tokio::test]
async fn the_first_ollama_reply_replaces_the_maximum_window_with_the_loaded_one() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_root, mut ui, mut model) = testing::project()?;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", socket.local_addr()?);
    let server = tokio::spawn(async move {
        let (mut conn, _) = socket.accept().await.unwrap();
        let mut request = [0; 2048];
        let n = conn.read(&mut request).await.unwrap();
        let body = r#"{"models":[{"name":"test","context_length":4096}]}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        conn.write_all((head + body).as_bytes()).await.unwrap();
        String::from_utf8_lossy(&request[..n]).into_owned()
    });
    let choice = ui.choice.as_mut().unwrap();
    choice.provider = "ollama".into();
    choice.loaded = false;
    choice.context = Some(262_144);
    choice.endpoint = Endpoint::new(Api::OpenAi, base, None)?;
    ui.submit("hello");
    model.complete(&mut ui, "hi").await;
    ui.tick().await;
    let choice = ui.choice.as_ref().unwrap();
    assert_eq!(choice.context, Some(4096));
    assert_eq!(choice.endpoint.max_tokens, 2048);
    assert!(server.await?.starts_with("GET /api/ps "));
    Ok(())
}
