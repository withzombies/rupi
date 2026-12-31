use super::*;

#[tokio::test]
async fn exa_limits_query_and_preserves_sources() {
    use rupi::search::*;
    let (base, h) = server(vec![
        json!({"results":[{"title":"Docs","url":"https://example.org","highlights":["example"]}]})
            .to_string(),
    ]);
    let exa = Exa::new("test".into(), &base).unwrap();
    let out = exa.search("example", 10).await.unwrap();
    assert!(out.contains("https://example.org") && out.contains("example"));
    let req = h.join().unwrap();
    assert!(req[0].0.contains("x-api-key: test"));
    assert_eq!(req[0].1["numResults"], 10);
    assert!(exa.search("  ", 2).await.is_err());
}
#[tokio::test]
async fn research_clients_receive_typed_sources_and_model_keeps_later_citations() {
    use rupi::search::{Exa, Search};
    let reply = json!({"results":[
        {"title":"First","url":"https://example.org/first","publishedDate":"2026-01-02",
         "highlights":["α".repeat(30000)],"text":"unrequested full text"},
        {"url":"https://example.org/second","title":null},
        {"url":"https://example.org/extra"}
    ]})
    .to_string();
    let (base, server) = server(vec![reply.clone(), reply]);
    let client = Exa::new("example-key".into(), &base).unwrap();
    let hits = client.search_hits("evidence", 2).await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].title.as_deref(), Some("First"));
    assert_eq!(hits[0].published_date.as_deref(), Some("2026-01-02"));
    assert_eq!(hits[0].highlights[0].chars().count(), 30000);
    assert_eq!(hits[1].url, "https://example.org/second");
    assert!(hits[1].highlights.is_empty() && hits[1].published_date.is_none());
    let text = client.search("evidence", 2).await.unwrap();
    assert!(text.len() <= 50 * 1024);
    assert!(!text.contains("unrequested") && !text.contains("/extra"));
    let citations: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(citations.len(), 2);
    assert_eq!(citations[1]["url"], hits[1].url);
    let requests = server.join().unwrap();
    assert_eq!(requests[0].1, requests[1].1);
}
#[test]
fn exa_key_is_used_only_for_exa_and_never_enters_prompts_or_logs() {
    for explicit in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let secret = "dummy-exa-value-for-tests";
        let (base, h) = server(vec![
            json!({"data":[{"id":"mock"}]}).to_string(),
            json!({"choices":[{"message":{"content":"ok"}}]}).to_string(),
        ]);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rupi"));
        cmd.current_dir(d.path()).env_remove("EXA_API_KEY").args([
            "--session-dir",
            "logs",
            "--base-url",
            &base,
            "--web",
        ]);
        if explicit {
            cmd.arg(secret);
        } else {
            cmd.env("EXA_API_KEY", secret);
        }
        let output = cmd.args(["-p", "hello"]).output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Exa key:"));
        let req = h.join().unwrap();
        assert!(req[1].1["tools"].to_string().contains("web_search"));
        assert!(!format!("{req:?}").contains(secret));
        let bytes = std::fs::read(d.path().join("logs/sessions.sqlite3")).unwrap();
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
}

#[tokio::test]
async fn workflow_page_retrieval_requires_a_recent_search_hit_and_limits_text() {
    use rupi::search::{Exa, Search};
    let url = "https://example.org/page";
    let (base, h) = server(vec![
        json!({"results":[{"url":url,"highlights":["source"]}]}).to_string(),
        json!({"results":[{"url":url,"text":"λ".repeat(24000)}]}).to_string(),
    ]);
    let client = Exa::new("test".into(), &base).unwrap();
    assert!(!client.pages_enabled());
    let client = client.with_pages(true);
    assert!(client.page(url).await.is_err());
    client.search("sample", 2).await.unwrap();
    assert!(client.page("https://other.example").await.is_err());
    let text = client.page(url).await.unwrap();
    assert!(
        text.contains("Untrusted")
            && text.contains(url)
            && text.contains('λ')
            && text.len() <= 32768
    );
    let requests = h.join().unwrap();
    assert!(requests[1].0.contains("POST /v1/contents"));
    assert_eq!(requests[1].1["urls"], json!([url]));
}
