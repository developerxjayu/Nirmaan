//! API keys: kept in the operating system's credential store where there is one,
//! and otherwise in a file only the user can read. They are never written to
//! the configuration, and every value handed out is redacted from tool output.
//!
//! A saved key is tied to the host it was saved for, so pointing a provider at
//! another server never sends the old key there.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Shorter values would redact ordinary text.
const MIN_REDACTED: usize = 8;

const HEADER: &str = "# Saved by Nirmaan. Keep this file private: it can hold API keys.\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    Keychain,
    File,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Env => "environment variable",
            Self::Keychain => "system keychain",
            Self::File => "private file",
        }
    }
}

/// What a saved key belongs to: `kind` is `provider` or `web`.
pub fn account(kind: &str, name: &str, url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    format!("{kind}:{name}@{}", host.to_ascii_lowercase())
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    /// Accounts whose key is in the system credential store.
    #[serde(default)]
    keychain: BTreeSet<String>,
    /// Accounts whose key is in this file.
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

pub struct Secrets {
    file: PathBuf,
    keychain: bool,
    /// Keys read from the credential store, so it is asked once.
    cache: Mutex<HashMap<String, String>>,
    /// Every key seen, for redaction.
    seen: Mutex<BTreeSet<String>>,
}

impl Secrets {
    /// The store for this installation. A relocated `NIRMAAN_HOME` keeps
    /// everything inside it, so it does not use the system credential store;
    /// neither does `NIRMAAN_SECRETS=file`.
    pub fn open() -> Self {
        let file = crate::config::secrets_path();
        let keychain = std::env::var_os("NIRMAAN_HOME").is_none()
            && std::env::var("NIRMAAN_SECRETS").as_deref() != Ok("file")
            && os::available();
        Self {
            keychain,
            ..Self::in_file(file)
        }
    }

    /// A store that only uses `file`.
    pub fn in_file(file: PathBuf) -> Self {
        Self {
            file,
            keychain: false,
            cache: Mutex::default(),
            seen: Mutex::default(),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The key to use: the environment variable if it is set, else what was saved.
    pub fn key(&self, env: Option<&str>, account: &str) -> Option<(String, Source)> {
        if let Some(value) = env.and_then(|name| std::env::var(name).ok()) {
            if !value.trim().is_empty() {
                self.remember(&value);
                return Some((value.trim().to_string(), Source::Env));
            }
        }
        let saved = self.read().unwrap_or_default();
        if let Some(value) = saved.keys.get(account) {
            self.remember(value);
            return Some((value.clone(), Source::File));
        }
        if !saved.keychain.contains(account) {
            return None;
        }
        let cached = self.cache.lock().expect("cache").get(account).cloned();
        let value = match cached {
            Some(value) => value,
            None => {
                let value = os::get(account)?;
                self.cache
                    .lock()
                    .expect("cache")
                    .insert(account.into(), value.clone());
                value
            }
        };
        self.remember(&value);
        Some((value, Source::Keychain))
    }

    /// Where the key would come from, without unlocking anything.
    pub fn source(&self, env: Option<&str>, account: &str) -> Option<Source> {
        if env.is_some_and(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty())) {
            return Some(Source::Env);
        }
        let saved = self.read().unwrap_or_default();
        if saved.keys.contains_key(account) {
            Some(Source::File)
        } else if saved.keychain.contains(account) {
            Some(Source::Keychain)
        } else {
            None
        }
    }

    /// Whether a key was saved here, whatever the environment says.
    pub fn saved(&self, account: &str) -> bool {
        self.source(None, account).is_some()
    }

    /// Keep a key, and say where it went.
    pub fn save(&self, account: &str, value: &str) -> Result<Source> {
        let value = value.trim();
        if value.is_empty() {
            bail!("the key is empty");
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("an API key cannot contain spaces or line breaks");
        }
        let mut saved = self.read()?;
        // Read back, so a store that silently drops keys is not trusted.
        let stored =
            self.keychain && os::set(account, value) && os::get(account).as_deref() == Some(value);
        let source = if stored {
            saved.keys.remove(account);
            saved.keychain.insert(account.into());
            self.cache
                .lock()
                .expect("cache")
                .insert(account.into(), value.into());
            Source::Keychain
        } else {
            saved.keychain.remove(account);
            saved.keys.insert(account.into(), value.into());
            self.cache.lock().expect("cache").remove(account);
            Source::File
        };
        self.write(&saved)?;
        self.remember(value);
        Ok(source)
    }

    /// Forget a saved key.
    pub fn remove(&self, account: &str) -> Result<()> {
        let mut saved = self.read()?;
        if saved.keychain.remove(account) && !os::delete(account) {
            bail!("the system keychain did not remove the key; remove it there by hand");
        }
        saved.keys.remove(account);
        self.cache.lock().expect("cache").remove(account);
        self.write(&saved)
    }

    /// Read every saved key, so that it is redacted even before it is used.
    pub fn preload(&self) {
        let saved = self.read().unwrap_or_default();
        for value in saved.keys.values() {
            self.remember(value);
        }
        for account in &saved.keychain {
            self.key(None, account);
        }
    }

    pub fn redact(&self, mut text: String) -> String {
        for value in self.seen.lock().expect("seen").iter() {
            text = text.replace(value.as_str(), "[redacted]");
        }
        text
    }

    /// Whether `text` carries a key, which must then not be sent anywhere.
    pub fn found_in(&self, text: &str) -> bool {
        let seen = self.seen.lock().expect("seen");
        seen.iter().any(|value| text.contains(value.as_str()))
    }

    fn remember(&self, value: &str) {
        let value = value.trim();
        if value.len() >= MIN_REDACTED {
            self.seen.lock().expect("seen").insert(value.into());
        }
    }

    fn read(&self) -> Result<Saved> {
        match std::fs::read_to_string(&self.file) {
            // The parse error is dropped: it would quote the line, key and all.
            Ok(text) => toml::from_str(&text).ok().with_context(|| {
                format!(
                    "{} is damaged; fix or delete it, then save the key again",
                    self.file.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", self.file.display())),
        }
    }

    /// Written whole and then renamed, private from the first byte.
    fn write(&self, saved: &Saved) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temporary = self
            .file
            .with_extension(format!("tmp-{}", std::process::id()));
        let _ = std::fs::remove_file(&temporary);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        file.write_all(HEADER.as_bytes())?;
        file.write_all(toml::to_string_pretty(saved)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, &self.file)
            .with_context(|| format!("cannot write {}", self.file.display()))
    }
}

/// macOS Keychain and Windows Credential Manager.
#[cfg(any(target_os = "macos", windows))]
mod os {
    fn entry(account: &str) -> Option<keyring::Entry> {
        keyring::Entry::new("nirmaan", account).ok()
    }

    pub fn available() -> bool {
        true
    }

    pub fn get(account: &str) -> Option<String> {
        entry(account)?.get_password().ok()
    }

    pub fn set(account: &str, value: &str) -> bool {
        entry(account).is_some_and(|e| e.set_password(value).is_ok())
    }

    pub fn delete(account: &str) -> bool {
        entry(account)
            .is_some_and(|e| matches!(e.delete_credential(), Ok(()) | Err(keyring::Error::NoEntry)))
    }
}

/// The desktop's Secret Service, through `secret-tool` (libsecret). The key is
/// passed on stdin, never on the command line.
#[cfg(target_os = "linux")]
mod os {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    pub fn available() -> bool {
        let bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
            || std::env::var_os("XDG_RUNTIME_DIR")
                .is_some_and(|dir| std::path::Path::new(&dir).join("bus").exists());
        let tool = std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|d| d.join("secret-tool").is_file())
        });
        bus && tool
    }

    /// Run it, giving up if a locked keyring never answers.
    fn run(args: &[&str], input: Option<&str>, wait: Duration) -> Option<String> {
        let mut child = Command::new("secret-tool")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        if let Some(input) = input {
            stdin.write_all(input.as_bytes()).ok()?;
        }
        drop(stdin);
        let deadline = Instant::now() + wait;
        while child.try_wait().ok()?.is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn attributes(account: &str) -> [&str; 4] {
        ["service", "nirmaan", "account", account]
    }

    pub fn get(account: &str) -> Option<String> {
        let [a, b, c, d] = attributes(account);
        let value = run(&["lookup", a, b, c, d], None, Duration::from_secs(20))?;
        let value = value.trim_end_matches('\n');
        (!value.is_empty()).then(|| value.to_string())
    }

    pub fn set(account: &str, value: &str) -> bool {
        let label = format!("--label=Nirmaan {account}");
        let [a, b, c, d] = attributes(account);
        // Long enough to type a keyring password into a desktop prompt.
        run(
            &["store", &label, a, b, c, d],
            Some(value),
            Duration::from_secs(60),
        )
        .is_some()
    }

    pub fn delete(account: &str) -> bool {
        let [a, b, c, d] = attributes(account);
        run(&["clear", a, b, c, d], None, Duration::from_secs(20)).is_some()
    }
}

/// Android (Termux) and others have no credential store a terminal program can use.
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod os {
    pub fn available() -> bool {
        false
    }

    pub fn get(_: &str) -> Option<String> {
        None
    }

    pub fn set(_: &str, _: &str) -> bool {
        false
    }

    pub fn delete(_: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (Secrets, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("nirmaan-secrets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Secrets::in_file(dir.join("secrets.toml")), dir)
    }

    #[test]
    fn saves_privately_and_reads_back() {
        let (secrets, dir) = store("save");
        let account = account("web", "tavily", "https://api.tavily.com/search");
        assert_eq!(account, "web:tavily@api.tavily.com");
        assert_eq!(secrets.key(None, &account), None);
        assert_eq!(
            secrets.save(&account, "  tvly-0123456789 \n").unwrap(),
            Source::File
        );
        let again = Secrets::in_file(dir.join("secrets.toml"));
        assert_eq!(
            again.key(None, &account),
            Some(("tvly-0123456789".into(), Source::File))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("secrets.toml"))
                .unwrap()
                .permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
        again.remove(&account).unwrap();
        assert_eq!(again.source(None, &account), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn environment_wins_and_keys_are_redacted() {
        let (secrets, dir) = store("env");
        secrets.save("web:x@h", "from-the-file-123").unwrap();
        std::env::set_var("NIRMAAN_SECRETS_TEST_KEY", "from-the-env-456");
        assert_eq!(
            secrets.key(Some("NIRMAAN_SECRETS_TEST_KEY"), "web:x@h"),
            Some(("from-the-env-456".into(), Source::Env))
        );
        assert_eq!(
            secrets.redact("a from-the-env-456 b from-the-file-123".into()),
            "a [redacted] b [redacted]"
        );
        assert!(secrets.found_in("https://x/?k=from-the-file-123"));
        assert!(!secrets.found_in("https://x/?k=other"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preload_redacts_keys_not_yet_used() {
        let (secrets, dir) = store("preload");
        secrets.save("web:x@h", "never-used-yet-789").unwrap();
        let fresh = Secrets::in_file(dir.join("secrets.toml"));
        assert_eq!(
            fresh.redact("never-used-yet-789".into()),
            "never-used-yet-789"
        );
        fresh.preload();
        assert_eq!(fresh.redact("never-used-yet-789".into()), "[redacted]");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_key_belongs_to_one_host() {
        assert_ne!(
            account("provider", "local", "https://one.example/v1"),
            account("provider", "local", "https://two.example/v1")
        );
        assert_eq!(
            account("provider", "local", "https://user@One.Example:8/v1"),
            "provider:local@one.example:8"
        );
    }

    #[test]
    fn refuses_bad_values_and_keeps_damaged_files() {
        let (secrets, dir) = store("bad");
        assert!(secrets.save("a", " ").is_err());
        assert!(secrets.save("a", "two words").is_err());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("secrets.toml"), "keys = \"sk-secret-value\"\n").unwrap();
        let error = secrets.save("a", "new-key-123456").unwrap_err().to_string();
        assert!(!error.contains("sk-secret-value"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("secrets.toml")).unwrap(),
            "keys = \"sk-secret-value\"\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
