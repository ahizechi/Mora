//! Shared by the build script and application tests. Never include values in errors.
pub fn parse(value: &str) -> Option<&str> {
    let value = value.trim();
    (value.len() >= 20 && value.len() <= 64 && value.bytes().all(|c| c.is_ascii_alphanumeric()))
        .then_some(value)
}

// unit: build-time client ID validation.
#[cfg(test)]
mod tests {
    #[test]
    fn client_id_accepts_only_trimmed_bounded_ascii_alphanumerics() {
        assert_eq!(
            super::parse("  fixtureClient1234567890\n"),
            Some("fixtureClient1234567890")
        );
        for value in [
            "",
            "short",
            "abcdefghijklmnopqrs_",
            "abcdefghijklmnopqrsé",
            "abcdefghijklmnopqrst\nsecret",
            "abcdefghijklmnopqrst;echo",
        ] {
            assert!(super::parse(value).is_none());
        }
        assert!(super::parse(&"a".repeat(20)).is_some());
        assert!(super::parse(&"a".repeat(64)).is_some());
        assert!(super::parse(&"a".repeat(65)).is_none());
    }
}
