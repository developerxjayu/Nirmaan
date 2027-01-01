//! Spotting credentials in text that is about to leave the machine or enter
//! history. This catches common formats, not every secret.

use std::sync::OnceLock;

use regex::Regex;

fn patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", "a private key"),
            (r"\bAKIA[0-9A-Z]{16}\b", "an AWS access key"),
            (r"\bgh[pousr]_[A-Za-z0-9]{36,}", "a GitHub token"),
            (r"\bgithub_pat_[A-Za-z0-9_]{40,}", "a GitHub token"),
            (r"\bsk-(?:ant-|or-|proj-)?[A-Za-z0-9_-]{32,}", "an API key"),
            (r"\bxox[abprs]-[A-Za-z0-9-]{20,}", "a Slack token"),
            (r"\bAIza[0-9A-Za-z_-]{35}", "a Google API key"),
        ]
        .into_iter()
        .map(|(pattern, what)| (Regex::new(pattern).expect("pattern"), what))
        .collect()
    })
}

/// What kind of credential `text` seems to hold, if any.
pub(crate) fn find(text: &str) -> Option<&'static str> {
    patterns()
        .iter()
        .find(|(pattern, _)| pattern.is_match(text))
        .map(|(_, what)| *what)
}

/// Remove a user name or token written into an address.
pub(crate) fn hide_in_addresses(text: &str) -> String {
    static USER: OnceLock<Regex> = OnceLock::new();
    USER.get_or_init(|| {
        Regex::new(r"\b([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s@'\x22]+@").expect("pattern")
    })
    .replace_all(text, "$1")
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_formats_are_found_and_ordinary_text_is_not() {
        let key = format!("token = \"ghp_{}\"", "a".repeat(36));
        assert_eq!(find(&key), Some("a GitHub token"));
        assert_eq!(
            find(&format!("-----BEGIN OPENSSH {} KEY-----", "PRIVATE")),
            Some("a private key")
        );
        assert_eq!(
            find(&format!("sk-ant-{}", "x".repeat(40))),
            Some("an API key")
        );
        for ordinary in ["let task = sk-1;", "AKIA is a prefix", "ghp_short", "AIza"] {
            assert_eq!(find(ordinary), None, "{ordinary}");
        }
    }

    #[test]
    fn tokens_in_addresses_are_hidden() {
        assert_eq!(
            hide_in_addresses("origin https://x-token:abc123@github.com/o/r.git (push)"),
            "origin https://github.com/o/r.git (push)"
        );
        assert_eq!(
            hide_in_addresses("git@github.com:o/r"),
            "git@github.com:o/r"
        );
    }
}
