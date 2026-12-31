//! Taking the snapshots around one task.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{is_secret, Checkpoint, Error, FileChange, Kind, Shadow};

/// What a checkpoint says about itself, stored as its commit message.
#[derive(Serialize, Deserialize)]
pub(crate) struct Meta {
    pub session: String,
    pub prompt: String,
    /// Seconds since 1970.
    pub time: u64,
    pub files: Vec<FileChange>,
    /// What undo will not bring back, and why.
    #[serde(default)]
    pub uncovered: Vec<String>,
}

enum Phase {
    /// Nothing has been about to change yet.
    Idle,
    Open {
        index: PathBuf,
        /// Names the "before" snapshot while the task runs, so another
        /// Nirmaan tidying the store cannot throw it away.
        id: String,
        tree: String,
        commit: String,
    },
    /// Checkpoints cannot work here.
    Off,
}

struct State {
    phase: Phase,
    /// Files the agent's own tools touched, saved even if git ignores them.
    touched: BTreeSet<String>,
    uncovered: BTreeSet<String>,
    notice: Option<String>,
}

/// Records one task.
pub struct Recorder {
    base: PathBuf,
    workspace: PathBuf,
    home: Option<PathBuf>,
    settings: crate::Settings,
    session: String,
    prompt: String,
    started: SystemTime,
    state: Mutex<State>,
}

/// NUL-separated names, as git prints them with `-z`.
pub(crate) fn names(output: &[u8]) -> Vec<String> {
    output
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

fn joined<'a>(paths: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Sorts by when it was made.
fn new_id() -> String {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed) % 10_000;
    format!("{:013}-{serial:04}-{:07}", millis(), std::process::id())
}

fn open_ref(id: &str) -> String {
    format!("refs/nirmaan/open/{id}")
}

/// A copy that keeps the time git uses to spot files changed within the same
/// instant it last wrote the index.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let modified = std::fs::metadata(from)?.modified()?;
    std::fs::copy(from, to)?;
    std::fs::File::options()
        .write(true)
        .open(to)?
        .set_modified(modified)
}

impl Shadow {
    fn size(&self, path: &str) -> Option<u64> {
        let meta = std::fs::symlink_metadata(self.root().join(path)).ok()?;
        meta.is_file().then_some(meta.len())
    }

    fn too_large(&self, path: &str) -> bool {
        self.size(path)
            .is_some_and(|bytes| bytes > self.settings.max_file_bytes)
    }

    /// Bring `index` up to date with the project and write it as a tree.
    /// Returns the tree, and each path that had to be left out with why.
    async fn snapshot(
        &self,
        index: &Path,
        touched: &BTreeSet<String>,
    ) -> Result<(String, Vec<(String, &'static str)>), Error> {
        let index = Some(index);
        let git = &self.git;
        let others = git
            .run(
                index,
                &["ls-files", "-z", "--others", "--exclude-standard"],
                None,
            )
            .await?;
        let others = names(&others);
        let tracked = names(&git.run(index, &["ls-files", "-z"], None).await?);
        let most = self.settings.max_files;
        if others.len() + tracked.len() > most {
            return Err(Error::Unsupported(format!(
                "this folder has more than {most} files, too many to save"
            )));
        }
        let changed = git
            .run(
                index,
                &["diff-files", "-z", "--name-only", "--no-renames"],
                None,
            )
            .await?;
        let mut left_out = Vec::new();
        let mut update = BTreeSet::new();
        for path in others {
            // A folder here is another repository, whose files git will not list.
            if path.ends_with('/') {
                left_out.push((path, "is a separate repository"));
            } else if is_secret(&path) {
                continue;
            } else if self.too_large(&path) {
                left_out.push((path, "is too large to save"));
            } else {
                update.insert(path);
            }
        }
        for path in names(&changed) {
            if self.too_large(&path) {
                // Its earlier content stays recorded.
                left_out.push((path, "grew too large to save"));
            } else {
                update.insert(path);
            }
        }
        for path in touched {
            if !is_secret(path) && self.size(path).is_some() && !self.too_large(path) {
                update.insert(path.clone());
            }
        }
        if !update.is_empty() {
            git.run(
                index,
                &[
                    "update-index",
                    "--add",
                    "--remove",
                    "--replace",
                    "-z",
                    "--stdin",
                ],
                Some(&joined(&update)),
            )
            .await?;
        }
        let tree = git.run(index, &["write-tree"], None).await?;
        Ok((String::from_utf8_lossy(&tree).trim().into(), left_out))
    }

    /// Save files git ignores into the "before" snapshot, the first time a
    /// tool is about to change them. Returns the new tree, if one was needed.
    async fn add_ignored(&self, index: &Path, paths: &[String]) -> Result<Option<String>, Error> {
        let listed = [&["ls-files", "-z", "--"][..], &as_args(paths)].concat();
        let known: HashSet<String> = names(&self.git.run(Some(index), &listed, None).await?)
            .into_iter()
            .collect();
        let unknown: Vec<String> = paths
            .iter()
            .filter(|p| !known.contains(*p) && self.size(p).is_some())
            .cloned()
            .collect();
        if unknown.is_empty() {
            return Ok(None);
        }
        // Anything not ignored is absent because it did not exist back then.
        let ignored = names(&self.git.ignored(index, &joined(&unknown)).await?);
        if ignored.is_empty() {
            return Ok(None);
        }
        let index = Some(index);
        self.git
            .run(
                index,
                &["update-index", "--add", "-z", "--stdin"],
                Some(&joined(&ignored)),
            )
            .await?;
        let tree = self.git.run(index, &["write-tree"], None).await?;
        Ok(Some(String::from_utf8_lossy(&tree).trim().into()))
    }

    async fn commit(&self, tree: &str, parent: Option<&str>, text: &str) -> Result<String, Error> {
        let mut args = vec!["commit-tree", tree];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        args.extend(["-F", "-"]);
        let out = self.git.run(None, &args, Some(text.as_bytes())).await?;
        Ok(String::from_utf8_lossy(&out).trim().into())
    }

    async fn set_ref(&self, name: &str, commit: Option<&str>) -> Result<(), Error> {
        let args = match commit {
            Some(commit) => ["update-ref", name, commit],
            None => ["update-ref", "-d", name],
        };
        self.git.run(None, &args, None).await.map(drop)
    }

    /// Commit the "before" tree and keep it under the task's name.
    async fn hold(&self, id: &str, tree: &str) -> Result<String, Error> {
        let commit = self.commit(tree, None, "before").await?;
        self.set_ref(&open_ref(id), Some(&commit)).await?;
        Ok(commit)
    }

    /// Store a finished task and drop what is too old.
    async fn save(&self, id: &str, before: &str, after: &str, meta: &Meta) -> Result<(), Error> {
        let text = serde_json::to_string(meta).map_err(std::io::Error::from)?;
        let after = self.commit(after, Some(before), &text).await?;
        let name = format!("refs/nirmaan/done/{id}");
        self.set_ref(&name, Some(&after)).await?;
        let mut all = self.refs().await?;
        // Undone work can no longer be redone once something new is built.
        // A task that never finished is forgotten after a week.
        let week_ago = millis().saturating_sub(7 * 24 * 60 * 60 * 1000);
        let mut drop: Vec<String> = all
            .iter()
            .filter(|r| {
                let stale = r.name.starts_with("refs/nirmaan/open/")
                    && r.id().get(..13).and_then(|t| t.parse().ok()) < Some(week_ago);
                stale || r.name.starts_with("refs/nirmaan/undone/")
            })
            .map(|r| r.name.clone())
            .collect();
        all.retain(|r| r.name.starts_with("refs/nirmaan/done/"));
        all.sort_by(|a, b| b.id().cmp(a.id()));
        drop.extend(
            all.into_iter()
                .skip(self.settings.keep.max(1))
                .map(|r| r.name),
        );
        if !drop.is_empty() {
            for name in &drop {
                self.set_ref(name, None).await?;
            }
            // Frees what only those held, sparing anything written recently in
            // case another Nirmaan is busy. Failing to tidy is not an error.
            let _ = self
                .git
                .run(None, &["gc", "--quiet", "--prune=1.hour.ago"], None)
                .await;
        }
        Ok(())
    }
}

fn as_args(paths: &[String]) -> Vec<&str> {
    paths.iter().map(String::as_str).collect()
}

impl Recorder {
    /// For one task in `workspace`. Nothing happens until [`Self::before`].
    pub fn new(
        base: PathBuf,
        workspace: PathBuf,
        home: Option<PathBuf>,
        settings: crate::Settings,
        session: impl Into<String>,
        prompt: &str,
    ) -> Self {
        let first: String = prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(120)
            .collect();
        Self {
            base,
            workspace,
            home,
            settings,
            session: session.into(),
            prompt: first,
            started: SystemTime::now(),
            state: Mutex::new(State {
                phase: Phase::Idle,
                touched: BTreeSet::new(),
                uncovered: BTreeSet::new(),
                notice: None,
            }),
        }
    }

    async fn shadow(&self) -> Result<Shadow, Error> {
        Shadow::open(
            &self.base,
            &self.workspace,
            self.home.as_deref(),
            self.settings,
        )
        .await
    }

    /// Something worth telling the user, once.
    pub async fn take_notice(&self) -> Option<String> {
        self.state.lock().await.notice.take()
    }

    /// Call before anything that may change files, naming those a tool is
    /// about to write or delete when they are known.
    pub async fn before(&self, paths: &[PathBuf]) {
        let mut state = self.state.lock().await;
        if matches!(state.phase, Phase::Off) {
            return;
        }
        if let Err(error) = self.open(&mut state, paths).await {
            state.phase = Phase::Off;
            state.notice = Some(format!("Undo is not available for this task: {error}."));
        }
    }

    async fn open(&self, state: &mut State, paths: &[PathBuf]) -> Result<(), Error> {
        let shadow = self.shadow().await?;
        let mut fresh = Vec::new();
        for path in paths {
            let Ok(inside) = path.strip_prefix(shadow.root()) else {
                state
                    .uncovered
                    .insert(format!("{} is outside the project", path.display()));
                continue;
            };
            let name = inside.to_string_lossy().replace('\\', "/");
            if is_secret(&name) {
                state
                    .uncovered
                    .insert(format!("{name} may hold secrets, so it is not saved"));
            } else if shadow.too_large(&name) {
                state
                    .uncovered
                    .insert(format!("{name} is too large to save"));
            } else if !name.is_empty() && !path.is_dir() && !state.touched.contains(&name) {
                fresh.push(name);
            }
        }
        match &mut state.phase {
            Phase::Idle => {
                let id = new_id();
                let common = shadow.git.dir().join("index");
                let index = shadow.git.dir().join(format!("index-{id}"));
                if common.exists() {
                    copy_index(&common, &index)?;
                }
                let touched = fresh.iter().cloned().collect();
                let (tree, _) = shadow.snapshot(&index, &touched).await?;
                let commit = shadow.hold(&id, &tree).await?;
                state.phase = Phase::Open {
                    index,
                    id,
                    tree,
                    commit,
                };
            }
            Phase::Open {
                index,
                id,
                tree,
                commit,
            } => {
                if !fresh.is_empty() {
                    if let Some(with_ignored) = shadow.add_ignored(index, &fresh).await? {
                        *commit = shadow.hold(id, &with_ignored).await?;
                        *tree = with_ignored;
                    }
                }
            }
            Phase::Off => {}
        }
        state.touched.extend(fresh);
        Ok(())
    }

    /// Call when the task ends, however it ends. Returns the checkpoint, if
    /// anything changed.
    pub async fn finish(&self) -> Result<Option<Checkpoint>, Error> {
        let mut state = self.state.lock().await;
        let Phase::Open {
            index,
            id,
            tree,
            commit,
        } = std::mem::replace(&mut state.phase, Phase::Idle)
        else {
            return Ok(None);
        };
        let result = self.close(&state, &index, &id, &tree, &commit).await;
        // The next task starts from this index, which saves rehashing.
        if let Some(dir) = index.parent() {
            if std::fs::rename(&index, dir.join("index")).is_err() {
                let _ = std::fs::remove_file(&index);
            }
        }
        result
    }

    async fn close(
        &self,
        state: &State,
        index: &Path,
        id: &str,
        before: &str,
        before_commit: &str,
    ) -> Result<Option<Checkpoint>, Error> {
        let shadow = self.shadow().await?;
        let (after, left_out) = shadow.snapshot(index, &state.touched).await?;
        if after == before {
            shadow.set_ref(&open_ref(id), None).await?;
            return Ok(None);
        }
        let changes = shadow
            .git
            .run(
                None,
                &[
                    "diff-tree",
                    "-r",
                    "-z",
                    "--no-renames",
                    "--name-status",
                    before,
                    &after,
                ],
                None,
            )
            .await?;
        let mut parts = names(&changes).into_iter();
        let mut files = Vec::new();
        while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
            let kind = match status.as_str() {
                "A" => Kind::Added,
                "D" => Kind::Deleted,
                _ => Kind::Modified,
            };
            files.push(FileChange { path, kind });
        }
        let mut uncovered = state.uncovered.clone();
        // Only mention what this task could have made or changed.
        let since = self.started - Duration::from_secs(2);
        for (path, why) in left_out {
            let recent = std::fs::symlink_metadata(shadow.root().join(&path))
                .and_then(|m| m.modified())
                .is_ok_and(|at| at >= since);
            if recent {
                uncovered.insert(format!("{path} {why}"));
            }
        }
        let meta = Meta {
            session: self.session.clone(),
            prompt: self.prompt.clone(),
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
            files,
            uncovered: uncovered.into_iter().collect(),
        };
        shadow.save(id, before_commit, &after, &meta).await?;
        shadow.set_ref(&open_ref(id), None).await?;
        Ok(shadow.list().await?.into_iter().find(|c| c.id == id))
    }
}
