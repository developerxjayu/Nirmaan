//! Files that usually hold credentials. They are never copied into a checkpoint.

/// Judged by name, so it works for files that no longer exist.
pub fn is_secret(path: &str) -> bool {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    if let Some(rest) = name.strip_prefix(".env") {
        // Templates are written to be shared.
        let template = [".example", ".sample", ".template", ".dist"];
        return (rest.is_empty() || rest.starts_with('.'))
            && !template.iter().any(|end| rest.ends_with(end));
    }
    const EXACT: &[&str] = &[
        ".netrc",
        ".npmrc",
        ".pypirc",
        "credentials",
        "credentials.json",
        "secrets.toml",
        "secrets.yaml",
        "secrets.yml",
        "secrets.json",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
    ];
    const ENDINGS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"];
    EXACT.contains(&name.as_str()) || ENDINGS.iter().any(|end| name.ends_with(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_recognised_by_name() {
        for path in [
            ".env",
            "app/.env.local",
            "certs/server.pem",
            "id_ed25519",
            "a/credentials.json",
        ] {
            assert!(is_secret(path), "{path}");
        }
        for path in [
            ".env.example",
            ".envrc",
            "src/env.rs",
            "keys.md",
            "src/secrets.rs",
        ] {
            assert!(!is_secret(path), "{path}");
        }
    }
}
