use super::*;

#[test]
fn web_key_is_never_parsed_as_the_prompt() {
    let cli = Cli::try_parse_from([
        "rupi",
        "--base-url",
        "http://127.0.0.1:8080/v1",
        "--web",
        "test-exa-key",
    ])
    .unwrap();
    assert!(cli.prompt.is_empty());
    let cli = Cli::try_parse_from(["rupi", "--web", "--", "look up this topic"]).unwrap();
    assert_eq!(cli.prompt, ["look up this topic"]);
}
