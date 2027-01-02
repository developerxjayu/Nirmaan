//! Keeps git from running programs that a folder's own files name.
//!
//! Git treats any folder laid out like the inside of `.git` (a `HEAD` file
//! beside `objects` and `refs`) as a repository and obeys its `config`, which
//! can name programs to run. The file tools can make such a folder without
//! asking, so git must never be left to find one on its own.

use std::path::Path;

/// Git 2.38 and later then refuses such a folder.
pub(crate) const BARE: (&str, &str) = ("safe.bareRepository", "explicit");

/// For a command that only looks, and so runs without being asked about.
pub(crate) const LOOKING: &[(&str, &str)] = &[
    BARE,
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    // Checking signatures would run whatever program the configuration names.
    ("log.showSignature", "false"),
];

/// Environment variables that give `settings` to every git a program starts.
pub(crate) fn config_env(settings: &[(&str, &str)]) -> Vec<(String, String)> {
    let present = std::env::var("GIT_CONFIG_COUNT").ok();
    appended(present.and_then(|n| n.parse().ok()).unwrap_or(0), settings)
}

/// `settings` after the `first` that the environment already holds.
fn appended(first: usize, settings: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut env = vec![(
        "GIT_CONFIG_COUNT".to_string(),
        (first + settings.len()).to_string(),
    )];
    for (at, (key, value)) in (first..).zip(settings) {
        env.push((format!("GIT_CONFIG_KEY_{at}"), key.to_string()));
        env.push((format!("GIT_CONFIG_VALUE_{at}"), value.to_string()));
    }
    env
}

/// The folder git would take for a repository on its layout alone, going up
/// from `dir` as git does until there is a real `.git`.
fn planted_repository(dir: &Path) -> Option<&Path> {
    for folder in dir.ancestors() {
        let dot_git = folder.join(".git");
        if dot_git.is_file() || dot_git.join("HEAD").symlink_metadata().is_ok() {
            return None;
        }
        let head = folder.join("HEAD").symlink_metadata().is_ok();
        let holds = folder.join("commondir").is_file()
            || (folder.join("objects").is_dir() && folder.join("refs").is_dir());
        if head && holds && folder.file_name().is_none_or(|n| n != ".git") {
            return Some(folder);
        }
    }
    None
}

/// Refuse to start git where it would obey a folder's own say-so. This also
/// covers versions of git too old to refuse it themselves.
pub(crate) fn check(dir: &Path) -> Result<(), String> {
    match planted_repository(dir) {
        None => Ok(()),
        Some(folder) => Err(format!(
            "git was not run: {} holds a HEAD file with objects and refs, so git would treat it \
             as a repository and obey its `config`, which can run programs. Remove or rename \
             those files if they are not meant to be a repository.",
            folder.display()
        )),
    }
}

/// Whether a shell command names git, or `gh` which runs it.
pub(crate) fn runs_git(command: &str) -> bool {
    command
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
        .any(|word| {
            let word = word.to_ascii_lowercase();
            matches!(word.as_str(), "git" | "gh" | "git.exe" | "gh.exe")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_shaped_like_a_repository_is_refused_until_a_real_one_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let planted = top.join("app");
        std::fs::create_dir_all(planted.join("deep")).unwrap();
        std::fs::create_dir_all(top.join(".git")).unwrap();
        std::fs::write(top.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert!(check(&planted).is_ok());

        std::fs::write(planted.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir(planted.join("objects")).unwrap();
        // Not yet complete, so git would pass it by as well.
        assert!(check(&planted).is_ok());
        std::fs::create_dir(planted.join("refs")).unwrap();
        assert!(check(&planted).is_err());
        assert!(check(&planted.join("deep")).is_err());
        // Above it, and in the real repository, nothing changes.
        assert!(check(top).is_ok());

        // The other way git accepts: a file naming where the rest is.
        let other = top.join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(other.join("commondir"), "../app\n").unwrap();
        assert!(check(&other).is_err());
    }

    #[test]
    fn settings_are_added_after_those_already_there() {
        let env = appended(2, &[BARE]);
        assert_eq!(
            env,
            [
                ("GIT_CONFIG_COUNT", "3"),
                ("GIT_CONFIG_KEY_2", "safe.bareRepository"),
                ("GIT_CONFIG_VALUE_2", "explicit"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
    }

    #[test]
    fn commands_that_run_git_are_recognised() {
        for yes in [
            "git status",
            "cd a && git log",
            "/usr/bin/git diff",
            "gh pr view",
            "echo $(git rev-parse HEAD)",
        ] {
            assert!(runs_git(yes), "{yes}");
        }
        for no in ["cargo test git_tests", "ls .git", "echo digit", "npm test"] {
            assert!(!runs_git(no), "{no}");
        }
    }
}
