//! The one place that decides what the agent may do.
//!
//! This is a policy layer, not an OS sandbox: a command the user approves runs
//! with the user's full privileges.

mod workspace;

use std::path::{Path, PathBuf};

use nirmaan_core::{Mode, Profile, Reach};
pub use workspace::{Resolved, Workspace};

#[derive(Debug, Clone)]
pub enum Action {
    Read {
        path: PathBuf,
        inside: bool,
    },
    Write {
        path: PathBuf,
        inside: bool,
    },
    Delete {
        path: PathBuf,
        inside: bool,
    },
    /// A file renamed, with no file replaced by it.
    Move {
        from: PathBuf,
        to: PathBuf,
        inside: bool,
    },
    /// A change to the project's git repository.
    Git {
        what: String,
    },
    /// Uncommitted changes thrown away.
    Discard {
        what: String,
    },
    /// Something sent where others can see it: a push, a pull request, a
    /// comment.
    Publish {
        what: String,
    },
    /// Reading from the user's GitHub account.
    GitHub {
        what: String,
    },
    /// `background` keeps it running after the task.
    Command {
        command: String,
        background: bool,
    },
    Memory {
        note: String,
    },
    /// A query sent to a search service.
    Search {
        query: String,
        service: String,
    },
    /// A page read from the web. `site` is its host, with any unusual port.
    Fetch {
        url: String,
        site: String,
        reach: Reach,
    },
}

impl Action {
    pub fn describe(&self) -> String {
        let at = |inside: &bool| {
            if *inside {
                ""
            } else {
                " (outside the workspace)"
            }
        };
        match self {
            Self::Read { path, inside } => format!("Read {}{}", path.display(), at(inside)),
            Self::Write { path, inside } => format!("Write {}{}", path.display(), at(inside)),
            Self::Delete { path, inside } => format!("Delete {}{}", path.display(), at(inside)),
            Self::Move { from, to, inside } => {
                format!("Move {} to {}{}", from.display(), to.display(), at(inside))
            }
            Self::Git { what }
            | Self::Discard { what }
            | Self::Publish { what }
            | Self::GitHub { what } => what.clone(),
            Self::Command {
                command,
                background: false,
            } => format!("Run: {command}"),
            Self::Command {
                command,
                background: true,
            } => format!("Run in the background: {command}"),
            Self::Memory { note } => format!("Save project note: {note}"),
            Self::Search { query, service } => format!("Search the web with {service}: {query}"),
            Self::Fetch { url, site, reach } => {
                let kind = match reach {
                    Reach::Public => "",
                    Reach::Local => " (a server on this machine)",
                    Reach::Private => " (a device on your private network)",
                };
                format!("Fetch {url}{kind}\nFor this session would cover every page on {site}.")
            }
        }
    }

    /// What "allow for this session" covers.
    /// Whether a yes may cover later requests like this one. What others will
    /// see, and what throws work away, is asked about every time: two pushes
    /// can read the same and send different things.
    pub fn rememberable(&self) -> bool {
        !matches!(self, Self::Publish { .. } | Self::Discard { .. })
    }

    pub fn approval_key(&self) -> String {
        match self {
            // Ordinary workspace writes share one grant; anything riskier is per path.
            Self::Write { path, inside: true } if !is_protected(path) && !is_sensitive(path) => {
                "write:workspace".into()
            }
            Self::Move {
                from,
                to,
                inside: true,
            } if ![from, to]
                .iter()
                .any(|p| is_protected(p) || is_sensitive(p)) =>
            {
                "write:workspace".into()
            }
            Self::Memory { .. } => "memory".into(),
            Self::Git { .. } => "git".into(),
            Self::GitHub { .. } => "github:read".into(),
            Self::Search { .. } => "web:search".into(),
            Self::Fetch { site, .. } => format!("web:fetch:{site}"),
            other => other.describe(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny(String),
}

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub mode: Mode,
    pub profile: Profile,
    pub has_workspace: bool,
}

impl Policy {
    pub fn decide(&self, action: &Action) -> Decision {
        use Decision::*;
        // Looking things up needs no project and changes nothing in one.
        let web = matches!(
            action,
            Action::Search { .. } | Action::Fetch { .. } | Action::GitHub { .. }
        );
        if !self.has_workspace && !web {
            return Deny("there is no active workspace, so only chat is available".into());
        }
        let read_only = matches!(self.mode, Mode::Chat | Mode::Plan);
        if read_only && !web && !matches!(action, Action::Read { .. }) {
            return Deny(format!("{} mode is read-only", self.mode.label()));
        }
        if let Action::Command { command, .. } = action {
            if is_catastrophic(command) {
                return Deny("this command could destroy the system".into());
            }
        }

        let allow = match (self.profile, action) {
            (Profile::Unrestricted, Action::Read { path, inside })
            | (Profile::Unrestricted, Action::Write { path, inside })
            | (Profile::Unrestricted, Action::Delete { path, inside }) => {
                *inside || !is_sensitive(path)
            }
            (Profile::Unrestricted, Action::Move { from, to, inside }) => {
                *inside || !(is_sensitive(from) || is_sensitive(to))
            }
            // The user's own network is never reached without being asked.
            (
                _,
                Action::Fetch {
                    reach: Reach::Private,
                    ..
                },
            ) => false,
            // Others see it and it cannot be taken back, so a person decides.
            (_, Action::Publish { .. }) => false,
            (Profile::Unrestricted, _) => true,
            (_, Action::Read { path, inside }) => *inside && !is_sensitive(path),
            (Profile::Ask, _) => false,
            (Profile::Balanced, Action::Write { path, inside }) => {
                *inside && !is_sensitive(path) && !is_protected(path)
            }
            (
                Profile::Balanced,
                Action::Command {
                    command,
                    background,
                },
            ) => !background && is_read_only_command(command),
            // Renaming loses nothing, but must not make a secret or a hook
            // look like an ordinary file, or the other way round.
            (Profile::Balanced, Action::Move { from, to, inside }) => {
                *inside
                    && ![from, to]
                        .iter()
                        .any(|p| is_sensitive(p) || is_protected(p))
            }
            (Profile::Balanced, Action::Memory { .. }) => true,
            (Profile::Balanced, Action::Delete { .. }) => false,
            // A query goes to the service the user set up. An address goes to
            // whoever owns it, and could carry data there.
            (Profile::Balanced, Action::Search { .. }) => true,
            (Profile::Balanced, Action::Fetch { .. }) => false,
            // Reading what the user's own account can already see.
            (Profile::Balanced, Action::GitHub { .. }) => true,
            // A commit is made in the user's name; discarding loses work.
            (Profile::Balanced, Action::Git { .. } | Action::Discard { .. }) => false,
        };
        if allow {
            Allow
        } else {
            Ask
        }
    }
}

fn lower_names(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// Files that commonly hold credentials.
pub fn is_sensitive(path: &Path) -> bool {
    let names = lower_names(path);
    if names
        .iter()
        .any(|n| matches!(n.as_str(), ".ssh" | ".aws" | ".gnupg" | ".kube"))
    {
        return true;
    }
    let Some(file) = names.last().map(String::as_str) else {
        return false;
    };
    (file.starts_with(".env") && !file.ends_with(".example") && !file.ends_with(".sample"))
        || matches!(
            file,
            "credentials"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "secrets.toml"
        )
        || file.ends_with(".pem")
        || file.ends_with(".key")
}

/// Directories whose contents can change what later runs without asking
/// (git hooks and config, agent settings).
pub fn is_protected(path: &Path) -> bool {
    lower_names(path)
        .iter()
        .any(|n| n == ".git" || n == ".nirmaan")
}

/// A deliberately tiny allowlist matched word by word, so shell syntax of any
/// kind falls through to "ask". File reading has its own tools.
///
/// Only commands that a file in the project cannot redirect belong here.
/// `cargo --version` does not: `rust-toolchain.toml` picks the program that
/// answers, and version managers do the same for other tools.
pub fn is_read_only_command(command: &str) -> bool {
    const GIT_FLAGS: &[&str] = &[
        "--short",
        "-s",
        "--porcelain",
        "--stat",
        "--staged",
        "--cached",
        "--oneline",
        "--no-color",
        "--name-only",
        "-1",
        "-5",
        "-10",
        "-20",
        "--all",
        "-a",
    ];
    if command.chars().any(char::is_control) {
        return false;
    }
    let words: Vec<&str> = command.split(' ').filter(|w| !w.is_empty()).collect();
    match words.as_slice() {
        ["pwd"] => true,
        ["ls", flags @ ..] => flags
            .iter()
            .all(|f| matches!(*f, "-l" | "-a" | "-1" | "-la" | "-al" | "-lh" | "-lah")),
        ["git", "status" | "diff" | "log" | "branch", flags @ ..] => {
            flags.iter().all(|f| GIT_FLAGS.contains(f))
        }
        ["git", "--version"] => true,
        _ => false,
    }
}

/// A tripwire for obvious disasters. It is not a security boundary.
pub fn is_catastrophic(command: &str) -> bool {
    let lower = command.to_lowercase();
    if lower.replace(' ', "").contains(":(){:|:&};:") {
        return true;
    }
    lower.split([';', '&', '|', '\n']).any(|segment| {
        let mut words: Vec<&str> = segment
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']))
            .collect();
        if words.first() == Some(&"sudo") {
            words.remove(0);
        }
        let Some((&program, args)) = words.split_first() else {
            return false;
        };
        match program {
            "shutdown" | "reboot" | "poweroff" => true,
            "dd" => args
                .iter()
                .any(|a| a.starts_with("of=/dev/") && *a != "of=/dev/null"),
            "rm" => {
                args.iter().any(|a| a.starts_with('-') && a.contains('r'))
                    && args
                        .iter()
                        .any(|a| matches!(*a, "/" | "/*" | "~" | "~/" | "~/*" | "$home" | "$home/"))
            }
            p => p.starts_with("mkfs"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(mode: Mode, profile: Profile) -> Policy {
        Policy {
            mode,
            profile,
            has_workspace: true,
        }
    }

    fn write(path: &str) -> Action {
        Action::Write {
            path: path.into(),
            inside: true,
        }
    }

    fn command(c: &str) -> Action {
        Action::Command {
            command: c.into(),
            background: false,
        }
    }

    #[test]
    fn read_only_modes_deny_changes_even_when_unrestricted() {
        for mode in [Mode::Chat, Mode::Plan] {
            let p = policy(mode, Profile::Unrestricted);
            assert!(matches!(p.decide(&write("/w/a.rs")), Decision::Deny(_)));
            assert!(matches!(p.decide(&command("ls")), Decision::Deny(_)));
        }
    }

    #[test]
    fn no_workspace_denies_everything() {
        let p = Policy {
            has_workspace: false,
            ..policy(Mode::Build, Profile::Unrestricted)
        };
        assert!(matches!(p.decide(&command("ls")), Decision::Deny(_)));
    }

    fn fetch(reach: Reach) -> Action {
        Action::Fetch {
            url: "https://example.com/a?b=1".into(),
            site: "example.com".into(),
            reach,
        }
    }

    #[test]
    fn looking_things_up_works_without_a_project_and_in_read_only_modes() {
        let search = Action::Search {
            query: "q".into(),
            service: "Tavily".into(),
        };
        let chat_without_project = Policy {
            has_workspace: false,
            ..policy(Mode::Chat, Profile::Balanced)
        };
        assert_eq!(chat_without_project.decide(&search), Decision::Allow);
        assert_eq!(
            chat_without_project.decide(&fetch(Reach::Public)),
            Decision::Ask
        );
        let asking = policy(Mode::Plan, Profile::Ask);
        assert_eq!(asking.decide(&search), Decision::Ask);
    }

    #[test]
    fn addresses_are_asked_about_by_site_and_private_ones_always() {
        let balanced = policy(Mode::Build, Profile::Balanced);
        for reach in [Reach::Public, Reach::Local, Reach::Private] {
            assert_eq!(balanced.decide(&fetch(reach)), Decision::Ask, "{reach:?}");
        }
        let unrestricted = policy(Mode::Build, Profile::Unrestricted);
        assert_eq!(unrestricted.decide(&fetch(Reach::Public)), Decision::Allow);
        assert_eq!(unrestricted.decide(&fetch(Reach::Local)), Decision::Allow);
        assert_eq!(unrestricted.decide(&fetch(Reach::Private)), Decision::Ask);
        // One approval for a session covers the site, not only that page.
        assert_eq!(fetch(Reach::Public).approval_key(), "web:fetch:example.com");
    }

    #[test]
    fn balanced_asks_before_risky_actions() {
        let p = policy(Mode::Build, Profile::Balanced);
        assert_eq!(p.decide(&write("/w/src/a.rs")), Decision::Allow);
        assert_eq!(p.decide(&command("git status --short")), Decision::Allow);
        for risky in [
            write("/w/.git/hooks/pre-commit"),
            write("/w/.env"),
            command("git status; rm -r x"),
            command("ls\nrm x"),
            command("cargo test"),
            command("cargo --version"),
            command("node --version"),
            command("git log --output=x"),
        ] {
            assert_eq!(p.decide(&risky), Decision::Ask, "{risky:?}");
        }
    }

    #[test]
    fn renaming_is_free_only_between_ordinary_files() {
        let p = policy(Mode::Build, Profile::Balanced);
        let rename = |from: &str, to: &str| Action::Move {
            from: from.into(),
            to: to.into(),
            inside: true,
        };
        assert_eq!(p.decide(&rename("/w/a.rs", "/w/src/b.rs")), Decision::Allow);
        for risky in [
            rename("/w/.env", "/w/env.txt"),
            rename("/w/a.txt", "/w/.env"),
            rename("/w/x", "/w/.git/hooks/pre-commit"),
        ] {
            assert_eq!(p.decide(&risky), Decision::Ask, "{risky:?}");
        }
        let plan = policy(Mode::Plan, Profile::Unrestricted);
        assert!(matches!(
            plan.decide(&rename("/w/a", "/w/b")),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn publishing_always_asks_and_read_only_modes_refuse_changes() {
        let publish = Action::Publish {
            what: "Push".into(),
        };
        let commit = Action::Git {
            what: "Commit".into(),
        };
        let discard = Action::Discard {
            what: "Discard".into(),
        };
        let read = Action::GitHub {
            what: "Read".into(),
        };
        for profile in [Profile::Ask, Profile::Balanced, Profile::Unrestricted] {
            assert_eq!(policy(Mode::Build, profile).decide(&publish), Decision::Ask);
        }
        assert_eq!(
            policy(Mode::Build, Profile::Balanced).decide(&commit),
            Decision::Ask
        );
        assert_eq!(
            policy(Mode::Build, Profile::Unrestricted).decide(&discard),
            Decision::Allow
        );
        assert_eq!(
            policy(Mode::Plan, Profile::Balanced).decide(&read),
            Decision::Allow
        );
        for action in [&publish, &commit, &discard] {
            assert!(matches!(
                policy(Mode::Plan, Profile::Unrestricted).decide(action),
                Decision::Deny(_)
            ));
        }
    }

    #[test]
    fn catastrophic_commands_are_denied_without_false_alarms() {
        let p = policy(Mode::Build, Profile::Unrestricted);
        for bad in ["rm -rf /", "sudo rm -fr ~", "true && mkfs.ext4 /dev/sda"] {
            assert!(
                matches!(p.decide(&command(bad)), Decision::Deny(_)),
                "{bad}"
            );
        }
        for fine in [
            "rm -rf ./target",
            "grep shutdown src",
            "dd if=a of=/dev/null",
        ] {
            assert_eq!(p.decide(&command(fine)), Decision::Allow, "{fine}");
        }
    }
}
