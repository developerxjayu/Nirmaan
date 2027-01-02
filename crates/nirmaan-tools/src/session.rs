//! State that lasts as long as a session does.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct SessionState {
    /// "Allow for this session" grants.
    pub approvals: Arc<Mutex<HashSet<String>>>,
    /// Held while something is in front of the user, so only one ever is.
    pub(crate) asking: Arc<tokio::sync::Mutex<()>>,
    pub files: Files,
    /// What the user was last asked to throw away, so that exactly that goes.
    pub(crate) discard: Mutex<Option<u64>>,
}

impl SessionState {
    /// The same grants and the same one-question-at-a-time rule, but its own
    /// record of what it has read: another agent's reading is not its own.
    pub fn for_subagent(&self) -> Self {
        Self {
            approvals: self.approvals.clone(),
            asking: self.asking.clone(),
            files: Files::default(),
            discard: Mutex::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct Seen {
    digest: u64,
    /// The agent has the whole content, not just part of it.
    whole: bool,
}

/// What the agent last saw of each file, so it cannot overwrite changes it does
/// not know about.
#[derive(Default)]
pub struct Files(Mutex<HashMap<PathBuf, Seen>>);

fn digest(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

impl Files {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Seen>> {
        self.0.lock().expect("files")
    }

    pub(crate) fn saw(&self, path: &Path, content: &str, whole: bool) {
        let digest = digest(content);
        let mut map = self.map();
        // Reading one part again does not undo having seen the whole.
        let whole = whole || map.get(path).is_some_and(|s| s.whole && s.digest == digest);
        map.insert(path.to_path_buf(), Seen { digest, whole });
    }

    /// The agent changed `path` from text it may only have seen part of.
    pub(crate) fn edited(&self, path: &Path, after: &str) {
        let mut map = self.map();
        let whole = map.get(path).is_some_and(|s| s.whole);
        map.insert(
            path.to_path_buf(),
            Seen {
                digest: digest(after),
                whole,
            },
        );
    }

    /// The agent renamed a file, possibly changing it on the way. What it knew
    /// about the old name now describes the new one.
    pub(crate) fn moved(&self, from: &Path, to: &Path, content: Option<&str>) {
        let mut map = self.map();
        let seen = map.remove(from);
        map.remove(to);
        if let (Some(seen), Some(content)) = (seen, content) {
            let whole = seen.whole;
            map.insert(
                to.to_path_buf(),
                Seen {
                    digest: digest(content),
                    whole,
                },
            );
        }
    }

    pub(crate) fn forget(&self, path: &Path) {
        self.map().remove(path);
    }

    /// The content has left the model's context, so it must be read again
    /// before a whole-file replacement.
    pub fn forget_contents(&self) {
        for seen in self.map().values_mut() {
            seen.whole = false;
        }
    }

    /// Whether an existing file with content `current` may be changed.
    /// `replace` means its whole content is about to be overwritten.
    pub(crate) fn check(&self, path: &Path, current: &str, replace: bool) -> Result<(), String> {
        match self.map().get(path) {
            Some(seen) if seen.digest != digest(current) => Err(
                "the file changed on disk since you last read it (the user, a subagent or \
                 another process edited it). Read it again, then redo your change so nothing \
                 is lost."
                    .into(),
            ),
            Some(seen) if replace && !seen.whole => Err(
                "you have only part of this file in view, so replacing it could lose the rest. \
                 Read the whole file, or change it with edit_file."
                    .into(),
            ),
            None if replace => Err(
                "the file already exists and you have not read it. Read it first, or change it \
                 with edit_file."
                    .into(),
            ),
            _ => Ok(()),
        }
    }
}
