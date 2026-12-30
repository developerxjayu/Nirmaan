//! Wording for network failures, shared by model providers and web tools.

use std::error::Error;

/// Why a request failed, in words a person can act on. The outer layers of an
/// HTTP client's error only repeat that it failed; the innermost one says why.
pub fn why(error: &(dyn Error + 'static), timed_out: bool, connecting: bool) -> String {
    let mut chain = Vec::new();
    let mut source = error.source();
    while let Some(inner) = source {
        chain.push(inner.to_string());
        source = inner.source();
    }
    let root = chain.last().cloned().unwrap_or_else(|| error.to_string());
    if timed_out {
        "timed out".into()
    } else if chain.iter().any(|m| m.contains("tunnel error")) {
        "the proxy refused the connection (check HTTPS_PROXY and the hosts it allows)".into()
    } else if connecting {
        format!("no connection: {root}")
    } else {
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);

    impl std::fmt::Display for Layer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl Error for Layer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref().map(|e| e as _)
        }
    }

    fn chain(messages: &[&'static str]) -> Layer {
        let (first, rest) = messages.split_first().unwrap();
        Layer(first, (!rest.is_empty()).then(|| Box::new(chain(rest))))
    }

    #[test]
    fn the_innermost_reason_is_the_one_reported() {
        let refused = chain(&[
            "error sending request",
            "client error",
            "Connection refused",
        ]);
        assert_eq!(
            why(&refused, false, true),
            "no connection: Connection refused"
        );
        assert_eq!(why(&refused, false, false), "Connection refused");
        assert_eq!(why(&refused, true, false), "timed out");
        let proxy = chain(&["error sending request", "tunnel error", "unsuccessful"]);
        assert!(why(&proxy, false, true).starts_with("the proxy refused"));
        assert_eq!(why(&chain(&["only this"]), false, false), "only this");
    }
}
