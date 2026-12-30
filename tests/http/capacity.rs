use super::*;

#[tokio::test]
async fn retry_only_transient_http_rejections_before_generation() {
    for api in [Api::OpenAi, Api::Anthropic] {
        let answer = match api {
            Api::OpenAi => json!({"choices":[{"message":{"content":"ok"}}]}),
            Api::Anthropic => json!({"content":[{"type":"text","text":"ok"}]}),
        };
        let (url, h) = status_server(vec![
            (429, "busy".into()),
            (503, "loading".into()),
            (200, answer.to_string()),
        ]);
        let endpoint = Endpoint::new(api, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
        driver.user("hello").unwrap();
        assert_eq!(driver.step().await.unwrap().text, "ok");
        let req = h.join().unwrap();
        assert_eq!(req.len(), 3);
        assert!(req.windows(2).all(|p| p[0].1 == p[1].1));
    }
    for (status, n) in [(401, 1), (400, 1), (503, 3)] {
        let (url, h) = status_server(vec![(status, "unavailable".into()); n]);
        let endpoint = Endpoint::new(Api::OpenAi, url, None).unwrap();
        let mut driver = sdk::Driver::new(Arc::new(endpoint.model("one")), "say ok");
        driver.user("hello").unwrap();
        let err = driver.step().await.unwrap_err();
        assert!(err.to_string().contains(&format!("HTTP {status}")), "{err}");
        assert_eq!(h.join().unwrap().len(), n);
    }
}

#[tokio::test]
async fn discovered_capacity_is_shared_until_the_last_stream_byte() {
    use fixture::{read_request, send_headers};
    use rupi::discovery::Config;
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };
    use tokio::{io::AsyncWriteExt, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut discovery = listener.accept().await.unwrap().0;
        let (headers, _) = read_request(&mut discovery).await;
        assert!(headers.starts_with("GET /v1/models "));
        let catalog =
            json!({"data":[{"id":"local","superalloy":{"max_concurrency":2}}]}).to_string();
        send_headers(&mut discovery, 200, &catalog).await;
        discovery.write_all(catalog.as_bytes()).await.unwrap();
        drop(discovery);
        let inflight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        futures_util::future::join_all((0..8).map(|_| async {
            let mut conn = listener.accept().await.unwrap().0;
            let (headers, _) = read_request(&mut conn).await;
            assert!(headers.starts_with("POST /v1/chat/completions "));
            peak.fetch_max(inflight.fetch_add(1, SeqCst) + 1, SeqCst);
            let body =
                sse(vec![json!({"choices":[{"delta":{"content":"ready"}}]})]) + "data: [DONE]\n\n";
            send_headers(&mut conn, 200, &body).await;
            // A permit released on headers would let all eight requests overlap.
            tokio::time::sleep(Duration::from_millis(60)).await;
            inflight.fetch_sub(1, SeqCst);
            conn.write_all(body.as_bytes()).await.unwrap();
        }))
        .await;
        peak.load(SeqCst)
    });
    let endpoint = Endpoint::new(Api::OpenAi, base, None).unwrap();
    let cfg = Config {
        providers: [("custom".into(), endpoint)].into(),
    };
    let catalog = cfg.discover().await;
    let endpoint = &catalog.models[0].endpoint;
    let team = (0..8).map(|i| {
        let model = endpoint.clone().model("local");
        async move {
            let mut driver = sdk::Driver::new(Arc::new(model), "worker");
            driver.user(i.to_string()).unwrap();
            assert_eq!(driver.step().await.unwrap().text, "ready");
        }
    });
    tokio::time::timeout(Duration::from_secs(8), futures_util::future::join_all(team))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap(),
        2
    );
    assert!(catalog.models[0].limits().contains("2 parallel"));
}
