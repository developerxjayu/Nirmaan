//! The one place that decides what the agent may do.
//!
//! This is a policy layer, not an OS sandbox: a command the user approves runs
//! with the user's full privileges.

mod workspace;

use std::path::{Path, PathBuf};

use nirmaan_core::{Mode, Profile};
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
    /// `background` keeps it running after the task.
    Command {
        command: String,
        background: bool,
    },
    Memory {
        note: String,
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
            Self::Command {
                command,
                background: false,
            } => format!("Run: {command}"),
            Self::Command {
                command,
                background: true,
            } => format!("Run in the background: {command}"),
            Self::Memory { note } => format!("Save project note: {note}"),
        }
    }

    /// What "allow for this session" covers.
    pub fn approval_key(&self) -> String {
        match self {
            // Ordinary workspace writes share one grant; anything riskier is per path.
            Self::Write { path, inside: true } if !is_protected(path) && !is_sensitive(path) => {
                "write:workspace".into()
            }
            Self::Memory { .. } => "memory".into(),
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
        if !self.has_workspace {
            return Deny("there is no active workspace, so only chat is available".into());
        }
        let read_only = matches!(self.mode, Mode::Chat | Mode::Plan);
        if read_only && !matches!(action, Action::Read { .. }) {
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
            (Profile::Balanced, Action::Memory { .. }) => true,
            (Profile::Balanced, Action::Delete { .. }) => false,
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
        [tool, "--version"] => matches!(
            *tool,
            "cargo" | "rustc" | "node" | "npm" | "python" | "python3" | "git" | "go"
        ),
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
            command("git log --output=x"),
        ] {
            assert_eq!(p.decide(&risky), Decision::Ask, "{risky:?}");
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
