//! Whether a newer Nirmaan has been published, and how to get it. Nothing here
//! downloads or replaces the program: the person runs the command.
//!
//! GitHub is asked only when someone runs `nirmaan update` or `/update`.

use std::path::Path;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::fetch::cause;

const REPOSITORY: &str = "https://github.com/developerxjayu/Nirmaan";
const SCRIPTS: &str = "https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts";
const LATEST: &str = "https://api.github.com/repos/developerxjayu/Nirmaan/releases/latest";

/// The newest published release's tag, or `None` when nothing is published.
pub async fn latest() -> Result<Option<String>, String> {
    latest_at(LATEST).await
}

async fn latest_at(url: &str) -> Result<Option<String>, String> {
    // No key is sent, so following a moved repository is safe.
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("Nirmaan/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| cause(&e))?;
    match response.status() {
        StatusCode::NOT_FOUND => return Ok(None),
        status if !status.is_success() => {
            return Err(format!("GitHub answered HTTP {}", status.as_u16()))
        }
        _ => {}
    }
    let text = response.text().await.map_err(|e| cause(&e))?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v["tag_name"].as_str().map(String::from))
        .map(Some)
        .ok_or_else(|| "GitHub's answer had no release name".into())
}

/// `v0.10.1` as numbers, so that 0.10 is newer than 0.9.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let plain = version.trim().trim_start_matches('v');
    let plain = plain.split(['-', '+']).next()?;
    let mut parts = plain.split('.').map(|p| p.parse().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// Whether the release `tag` is newer than the running `current` version.
pub fn newer(tag: &str, current: &str) -> bool {
    matches!((numbers(tag), numbers(current)), (Some(t), Some(c)) if t > c)
}

/// What the person types to update, judged from where the program sits.
pub fn update_command(exe: &Path, default_dir: Option<&Path>) -> String {
    let parts: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let has = |a: &str, b: &str| parts.windows(2).any(|w| w[0] == a && w[1] == b);
    if has("target", "release") || has("target", "debug") {
        return "git pull && cargo install --path apps/nirmaan-cli --force   (in your copy of the source)"
            .into();
    }
    if has(".cargo", "bin") {
        return format!("cargo install --git {REPOSITORY} --locked --force nirmaan-cli");
    }
    // Naming the folder keeps the update in the same place.
    let elsewhere = exe
        .parent()
        .filter(|dir| default_dir.is_some_and(|usual| usual != *dir));
    if cfg!(windows) {
        let prefix = elsewhere.map_or(String::new(), |dir| {
            format!("$env:NIRMAAN_INSTALL_DIR='{}'; ", dir.display())
        });
        return format!("{prefix}irm {SCRIPTS}/install.ps1 | iex");
    }
    let options = elsewhere.map_or(String::new(), |dir| {
        format!(" -s -- --dir '{}'", dir.display())
    });
    format!("curl -fsSL {SCRIPTS}/install.sh | sh{options}")
}

/// Where the install scripts put the program unless told otherwise.
fn default_dir() -> Option<std::path::PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if cfg!(windows) {
        return var("LOCALAPPDATA").map(|base| Path::new(&base).join("Programs").join("nirmaan"));
    }
    match var("PREFIX") {
        Some(prefix) if prefix.to_string_lossy().contains("com.termux") => {
            Some(Path::new(&prefix).join("bin"))
        }
        _ => var("HOME").map(|home| Path::new(&home).join(".local").join("bin")),
    }
}

/// The whole answer to "am I up to date?", in plain words.
pub async fn report(current: &str) -> String {
    let command = std::env::current_exe()
        .map(|exe| update_command(&exe, default_dir().as_deref()))
        .unwrap_or_else(|_| {
            format!("cargo install --git {REPOSITORY} --locked --force nirmaan-cli")
        });
    words(current, latest().await, &command)
}

fn words(current: &str, latest: Result<Option<String>, String>, command: &str) -> String {
    let news = match latest {
        Ok(Some(tag)) if newer(&tag, current) => format!("A newer release is out: {tag}."),
        Ok(Some(tag)) => format!("The latest release is {tag}; you are not behind it."),
        Ok(None) => "No release has been published yet; updating builds the newest source.".into(),
        Err(error) => format!("Could not check for a newer release: {error}."),
    };
    format!("Nirmaan {current}\n{news}\nTo update, quit Nirmaan and run:\n  {command}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(newer("v0.10.0", "0.9.3"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("v0.2.0", "0.2.0"));
        assert!(!newer("v0.1.9", "0.2.0"));
        for odd in ["nightly", "v1", "1.2.3.4", ""] {
            assert!(!newer(odd, "0.2.0"), "{odd}");
        }
    }

    #[test]
    fn the_command_matches_how_it_was_installed() {
        let usual = Path::new("/home/a/.local/bin");
        let cargo = update_command(Path::new("/home/a/.cargo/bin/nirmaan"), Some(usual));
        assert!(cargo.starts_with("cargo install --git https://"), "{cargo}");
        let clone = update_command(
            Path::new("/src/Nirmaan/target/release/nirmaan"),
            Some(usual),
        );
        assert!(clone.starts_with("git pull"), "{clone}");
        let script = update_command(Path::new("/home/a/.local/bin/nirmaan"), Some(usual));
        assert!(script.contains("install."), "{script}");
        assert!(!script.contains("--dir") && !script.contains("INSTALL_DIR"));
        let moved = update_command(Path::new("/opt/tools/nirmaan"), Some(usual));
        assert!(moved.contains("/opt/tools"), "{moved}");
    }

    #[test]
    fn the_report_says_what_is_known() {
        let newer = words("0.2.0", Ok(Some("v0.3.0".into())), "run-this");
        assert!(newer.contains("newer release is out: v0.3.0"), "{newer}");
        assert!(newer.ends_with("run-this"));
        assert!(words("0.2.0", Ok(None), "x").contains("No release has been published"));
        assert!(words("0.2.0", Err("timed out".into()), "x").contains("timed out"));
    }

    /// A one-request server, enough to check how answers are read.
    async fn serve(status: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 2048]).await;
            let answer = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
        });
        format!("http://{address}/")
    }

    #[tokio::test]
    async fn reads_the_answer_from_github() {
        let found = latest_at(&serve("200 OK", r#"{"tag_name":"v0.3.0"}"#).await).await;
        assert_eq!(found, Ok(Some("v0.3.0".into())));
        let none = latest_at(&serve("404 Not Found", "{}").await).await;
        assert_eq!(none, Ok(None));
        let limited = latest_at(&serve("403 Forbidden", "{}").await).await;
        assert!(limited.unwrap_err().contains("403"));
    }
}
