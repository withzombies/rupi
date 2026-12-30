use super::*;

#[test]
fn text_excerpts_respect_the_byte_limit_including_the_ellipsis() {
    let s = "abcλ雪😄".repeat(60);
    for limit in 0..=s.len() {
        let short = excerpt(&s, limit);
        assert!(
            short.len() <= limit,
            "limit {limit} gave {} bytes",
            short.len()
        );
    }
}
