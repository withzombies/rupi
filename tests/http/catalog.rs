use super::*;

#[tokio::test]
async fn discovery_uses_only_advertised_models_and_prioritizes_resident_models() {
    use rupi::discovery::*;
    let (base, h) = server(vec![
        json!({"data":[{"id":"cold"},{"id":"warm"}]}).to_string(),
        json!({"models":[{"name":"warm"}]}).to_string(),
    ]);
    let config = Config {
        providers: [(
            "ollama".into(),
            Endpoint::new(Api::OpenAi, base, None).unwrap(),
        )]
        .into(),
    };
    let list = config.discover().await;
    assert_eq!(
        list.models.iter().map(|m| m.label()).collect::<Vec<_>>(),
        ["ollama/warm", "ollama/cold"]
    );
    assert!(list.models[0].loaded);
    h.join().unwrap();
}
#[tokio::test]
async fn anthropic_paginates_and_respects_advertised_limits() {
    let (base,h)=server(vec![
json!({"data":[{"id":"alpha","max_input_tokens":32000,"max_output_tokens":1200}],"has_more":true,"last_id":"alpha"}).to_string(),
json!({"data":[{"id":"beta","context_window":4096}],"has_more":false}).to_string()
]);
    let config = discovery::Config {
        providers: [(
            "test".into(),
            Endpoint::new(Api::Anthropic, base, None).unwrap(),
        )]
        .into(),
    };
    let list = config.discover().await;
    assert_eq!(list.select("alpha").unwrap().endpoint.max_tokens, 1200);
    assert_eq!(list.select("test/beta").unwrap().endpoint.max_tokens, 2048);
    assert!(h.join().unwrap()[1].0.contains("after_id=alpha"));
}
#[test]
fn multiple_named_http_servers_and_ambiguous_ids() {
    let (one, h1) = server(vec![json!({"data":[{"id":"shared"}]}).to_string()]);
    let (two, h2) = server(vec![json!({"data":[{"id":"shared"}]}).to_string()]);
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"))
        .args([
            "--endpoint",
            &format!("ds4={one}"),
            "--endpoint",
            &format!("mtplx={two}"),
            "-m",
            "shared",
            "-p",
            "test",
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&result.stderr).contains("ambiguous id"));
    h1.join().unwrap();
    h2.join().unwrap();
}

#[tokio::test]
async fn vision_metadata_and_image_blocks() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let (url,h)=server(vec![
json!({"data":[{"id":"v","architecture":{"input_modalities":["text","image"]}},{"id":"t","input_modalities":["text"]},{"id":"u"}]}).to_string(),
json!({"choices":[{"message":{"content":"ok"}}],"content":[{"type":"text","text":"ok"}]}).to_string()]);
        let config = discovery::Config {
            providers: [("test".into(), Endpoint::new(api, url, None).unwrap())].into(),
        };
        let list = config.discover().await;
        assert_eq!(list.select("v").unwrap().vision, Some(true));
        assert_eq!(list.select("t").unwrap().vision, Some(false));
        assert_eq!(list.select("u").unwrap().vision, None);
        let m = list.select("v").unwrap();
        let mut d = sdk::Driver::new(Arc::new(m.endpoint.model("v")), "describe");
        let pic = Image::new("image/png", b"abc").unwrap();
        d.user_with_images("what?", vec![pic.clone(), pic]).unwrap();
        assert_eq!(d.step().await.unwrap().text, "ok");
        let req = h.join().unwrap();
        let msg = req[1].1["messages"].as_array().unwrap().last().unwrap();
        let content = &msg["content"];
        assert_eq!(content.as_array().unwrap().len(), 3);
        assert_eq!(content[0]["text"], "what?");
        match api {
            Api::OpenAi => assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,YWJj"),
            Api::Anthropic => assert_eq!(
                content[2]["source"],
                json!({"type":"base64","media_type":"image/png","data":"YWJj"})
            ),
        }
    }
}
