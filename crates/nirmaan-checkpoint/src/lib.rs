//! Undo for what a task changes.
//!
//! A shadow git repository, kept in Nirmaan's own data directory, records the
//! project before the first change a task makes and again when the task ends,
//! so changes made by commands are covered as well as edits. It shares nothing
//! with the project's own repository: not its index, refs, settings or hooks.
//!
//! One rule keeps undo safe: it only ever replaces content the checkpoint
//! holds. Whatever it overwrites can be brought back, and a file someone
//! changed after the task is left alone.

mod git;
mod record;
mod restore;
mod secret;

use std::path::{Path, PathBuf};

pub use record::{Recorder, Step};
pub use restore::{Checkpoint, Direction, Plan, Report};
pub use secret::is_secret;
use serde::{Deserialize, Serialize};

/// Left out of every snapshot: generated trees that are large and rebuilt.
/// The project's own `.gitignore` files apply as well.
const EXCLUDES: &str = "\
node_modules/
target/
__pycache__/
*.pyc
.venv/
venv/
.cache/
.gradle/
.next/
.nuxt/
.pytest_cache/
.mypy_cache/
.ruff_cache/
.DS_Store
Thumbs.db
";

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Larger files are not saved.
    pub max_file_bytes: u64,
    /// Projects with more files than this get no checkpoints.
    pub max_files: usize,
    /// Checkpoints kept for each project.
    pub keep: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_file_bytes: 10 * 1024 * 1024,
            max_files: 50_000,
            keep: 100,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("git is not installed")]
    NoGit,
    #[error("{0}")]
    Unsupported(String),
    #[error("git failed: {0}")]
    Git(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// Relative to the project, with `/` between folders.
    pub path: String,
    pub kind: Kind,
}

/// Where checkpoints are kept and how. One per installation.
#[derive(Debug, Clone)]
pub struct Checkpoints {
    /// The folder holding every project's store.
    pub base: PathBuf,
    /// The user's home, which is never saved as a whole.
    pub home: Option<PathBuf>,
    pub settings: Settings,
}

impl Checkpoints {
    pub async fn open(&self, workspace: &Path) -> Result<Shadow, Error> {
        Shadow::open(&self.base, workspace, self.home.as_deref(), self.settings).await
    }

    /// Whether anything was ever saved for `workspace`, without creating a store.
    pub fn exists(&self, workspace: &Path) -> bool {
        Shadow::exists(&self.base, workspace)
    }

    /// For one task. Nothing happens until [`Recorder::before`].
    pub fn recorder(&self, workspace: &Path, session: &str, prompt: &str) -> Recorder {
        Recorder::new(self.clone(), workspace.to_path_buf(), session, prompt)
    }
}

/// A file's saved content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Blob {
    pub mode: String,
    pub id: String,
}

/// The checkpoints of one project.
#[derive(Debug, Clone)]
pub struct Shadow {
    pub(crate) git: git::Git,
    pub(crate) settings: Settings,
}

/// Stable across runs and Rust versions, unlike the standard hasher.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl Shadow {
    /// The store for `workspace`, kept under `base`. Creates it on first use.
    pub async fn open(
        base: &Path,
        workspace: &Path,
        home: Option<&Path>,
        settings: Settings,
    ) -> Result<Self, Error> {
        let root = workspace.canonicalize()?;
        if let Some(home) = home.and_then(|h| h.canonicalize().ok()) {
            if home.starts_with(&root) {
                return Err(Error::Unsupported(
                    "the workspace is your home folder or above it, which is too much to save"
                        .into(),
                ));
            }
        }
        let name: String = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(32)
            .collect();
        let hash = fnv1a(root.as_os_str().as_encoded_bytes());
        std::fs::create_dir_all(base)?;
        let dir: PathBuf = base.canonicalize()?.join(format!("{name}-{hash:016x}.git"));
        let git = git::Git::new(dir, root);
        git.init(base).await?;
        Ok(Self { git, settings })
    }

    /// Whether anything was ever saved for `workspace`, without creating a store.
    pub fn exists(base: &Path, workspace: &Path) -> bool {
        let Ok(root) = workspace.canonicalize() else {
            return false;
        };
        let suffix = format!("-{:016x}.git", fnv1a(root.as_os_str().as_encoded_bytes()));
        std::fs::read_dir(base).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        })
    }

    pub fn root(&self) -> &Path {
        self.git.root()
    }
}

#[cfg(test)]
mod tests;
