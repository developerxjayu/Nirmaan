//! Noting what one task changes, call by call.
//!
//! Only what the task's own tools and commands did is recorded. An edit the
//! user makes while a task runs is not part of its undo point, and a file that
//! both of them changed is left for the user to sort out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{is_secret, Blob, Checkpoint, Checkpoints, Error, FileChange, Kind, Shadow};

/// What a checkpoint says about itself, stored as its commit message.
#[derive(Serialize, Deserialize)]
pub(crate) struct Meta {
    pub session: String,
    pub prompt: String,
    /// Seconds since 1970.
    pub time: u64,
    pub files: Vec<FileChange>,
    /// Files someone else also changed while the task ran.
    #[serde(default)]
    pub mixed: Vec<String>,
    /// What undo will not bring back, and why.
    #[serde(default)]
    pub uncovered: Vec<String>,
}

/// A call that may change files, between its [`Recorder::before`] and
/// [`Recorder::after`].
pub struct Step {
    /// Files a tool is about to write or delete.
    files: Vec<String>,
    /// The project as it was, when a command is about to run.
    project: Option<String>,
}

/// A file's content at one moment. `None` means there was no file.
type Content = Option<Blob>;

#[derive(Default)]
struct State {
    /// Checkpoints cannot work here.
    off: bool,
    /// This task's own index, made when the first command runs.
    index: Option<PathBuf>,
    /// Each file as it was before the task first changed it.
    before: BTreeMap<String, Content>,
    /// Each file as the task last left it.
    after: BTreeMap<String, Content>,
    mixed: BTreeSet<String>,
    uncovered: BTreeSet<String>,
    left_out: BTreeSet<(String, &'static str)>,
    notice: Option<String>,
}

impl State {
    /// The task is changing `path`, which held `found` just now.
    fn from(&mut self, path: &str, found: Content) {
        if self.after.get(path).is_some_and(|left| *left != found) {
            self.mixed.insert(path.into());
        }
        self.before.entry(path.into()).or_insert(found);
    }
}

/// Records one task.
pub struct Recorder {
    checkpoints: Checkpoints,
    workspace: PathBuf,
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

fn joined(paths: &BTreeSet<String>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

/// One side of a change as `diff-tree` prints it: all zeros means no file.
fn side(mode: &str, id: &str) -> Content {
    (!id.bytes().all(|b| b == b'0')).then(|| Blob {
        mode: mode.into(),
        id: id.into(),
    })
}

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Sorts by when it was made.
fn new_id() -> String {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed) % 10_000;
    format!("{:013}-{serial:04}-{:07}", millis(), std::process::id())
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

/// The path inside the project, with `/` between folders.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let inside = path.strip_prefix(root).ok()?;
    Some(inside.to_string_lossy().replace('\\', "/"))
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

    /// Copy one file's content into the store and say what it is.
    async fn keep(&self, path: &str) -> Result<Content, Error> {
        let full = self.root().join(path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            return Ok(None);
        };
        if meta.is_dir() {
            return Ok(None);
        }
        let (mode, id) = if meta.is_symlink() {
            let target = std::fs::read_link(&full)?;
            let args = ["hash-object", "-w", "--stdin"];
            let target = target.as_os_str().as_encoded_bytes();
            ("120000", self.git.run(None, &args, Some(target)).await?)
        } else {
            #[cfg(unix)]
            let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
            #[cfg(not(unix))]
            let runs = false;
            let args = ["hash-object", "-w", "--no-filters", "--", path];
            let mode = if runs { "100755" } else { "100644" };
            (mode, self.git.run(None, &args, None).await?)
        };
        Ok(Some(Blob {
            mode: mode.into(),
            id: String::from_utf8_lossy(&id).trim().into(),
        }))
    }

    /// Bring `index` up to date with the project and write it as a tree.
    /// Returns the tree, and each path that had to be left out with why.
    async fn snapshot(
        &self,
        index: &Path,
        also: impl Iterator<Item = &String>,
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
        // Files a tool wrote are followed even if git ignores them.
        for path in also {
            if self.size(path).is_some() && !self.too_large(path) {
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

    /// A tree holding exactly `files`.
    async fn tree_of(&self, files: &BTreeMap<String, Content>) -> Result<String, Error> {
        let index = self.git.dir().join(format!("index-{}", new_id()));
        let build = async {
            let mut entries = Vec::new();
            for (path, content) in files {
                if let Some(blob) = content {
                    entries.extend_from_slice(
                        format!("{} {}\t{path}\0", blob.mode, blob.id).as_bytes(),
                    );
                }
            }
            let index = Some(index.as_path());
            self.git.run(index, &["read-tree", "--empty"], None).await?;
            if !entries.is_empty() {
                let args = ["update-index", "-z", "--index-info"];
                self.git.run(index, &args, Some(&entries)).await?;
            }
            let tree = self.git.run(index, &["write-tree"], None).await?;
            Ok(String::from_utf8_lossy(&tree).trim().to_string())
        };
        let tree = build.await;
        let _ = std::fs::remove_file(&index);
        tree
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

    /// Store a finished task and drop what is too old.
    async fn save(&self, before: &str, after: &str, meta: &Meta) -> Result<String, Error> {
        let id = new_id();
        let before = self.commit(before, None, "before").await?;
        let text = serde_json::to_string(meta).map_err(std::io::Error::from)?;
        let after = self.commit(after, Some(&before), &text).await?;
        let name = format!("refs/nirmaan/done/{id}");
        self.git
            .run(None, &["update-ref", &name, &after], None)
            .await?;
        let mut all = self.refs().await?;
        // Undone work can no longer be redone once something new is built.
        let mut drop: Vec<String> = all
            .iter()
            .filter(|r| r.name.starts_with("refs/nirmaan/undone/"))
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
                self.git
                    .run(None, &["update-ref", "-d", name], None)
                    .await?;
            }
            // Frees what only those held, sparing anything recent because a
            // task still running has not named its files yet. Failing to tidy
            // is not an error.
            let _ = self
                .git
                .run(None, &["gc", "--quiet", "--prune=2.weeks.ago"], None)
                .await;
        }
        Ok(id)
    }
}

impl Recorder {
    pub(crate) fn new(
        checkpoints: Checkpoints,
        workspace: PathBuf,
        session: &str,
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
            checkpoints,
            workspace,
            session: session.into(),
            prompt: first,
            started: SystemTime::now(),
            state: Mutex::default(),
        }
    }

    async fn shadow(&self) -> Result<Shadow, Error> {
        self.checkpoints.open(&self.workspace).await
    }

    /// The largest file that is saved, in bytes.
    pub fn largest(&self) -> u64 {
        self.checkpoints.settings.max_file_bytes
    }

    /// Whether this task's undo point has every one of `files`, and undo would
    /// put each back rather than leave it for the user. Ask this before
    /// promising that something thrown away can be brought back.
    pub async fn holds(&self, files: &[&str]) -> bool {
        let state = self.state.lock().await;
        !state.off
            && files
                .iter()
                .all(|f| state.before.contains_key(*f) && !state.mixed.contains(*f))
    }

    /// Something worth telling the user, once.
    pub async fn take_notice(&self) -> Option<String> {
        self.state.lock().await.notice.take()
    }

    fn give_up(state: &mut State, error: Error) {
        state.off = true;
        state.notice = Some(format!("Undo is not available for this task: {error}."));
    }

    /// Call before anything that may change files: `files` are those a tool is
    /// about to write or delete, and `command` says a command is about to run.
    pub async fn before(&self, files: &[PathBuf], command: bool) -> Option<Step> {
        let mut state = self.state.lock().await;
        if state.off {
            return None;
        }
        match self.begin(&mut state, files, command).await {
            Ok(step) => Some(step),
            Err(error) => {
                Self::give_up(&mut state, error);
                None
            }
        }
    }

    async fn begin(
        &self,
        state: &mut State,
        files: &[PathBuf],
        command: bool,
    ) -> Result<Step, Error> {
        let shadow = self.shadow().await?;
        let mut step = Step {
            files: Vec::new(),
            project: None,
        };
        for path in files {
            let Some(name) = relative(shadow.root(), path) else {
                state
                    .uncovered
                    .insert(format!("{} is outside the project", path.display()));
                continue;
            };
            if is_secret(&name) {
                state
                    .uncovered
                    .insert(format!("{name} may hold secrets, so it is not saved"));
            } else if shadow.too_large(&name) {
                state
                    .uncovered
                    .insert(format!("{name} is too large to save"));
            } else if !name.is_empty() && !path.is_dir() {
                let found = shadow.keep(&name).await?;
                state.from(&name, found);
                step.files.push(name);
            }
        }
        if command {
            let index = match &state.index {
                Some(index) => index.clone(),
                None => {
                    let common = shadow.git.dir().join("index");
                    let index = shadow.git.dir().join(format!("index-{}", new_id()));
                    if common.exists() {
                        copy_index(&common, &index)?;
                    }
                    state.index = Some(index.clone());
                    index
                }
            };
            let (tree, left_out) = shadow.snapshot(&index, state.before.keys()).await?;
            state.left_out.extend(left_out);
            step.project = Some(tree);
        }
        Ok(step)
    }

    /// Call when that call has ended, however it ended.
    pub async fn after(&self, step: Step) {
        let mut state = self.state.lock().await;
        if state.off {
            return;
        }
        if let Err(error) = self.end(&mut state, step).await {
            Self::give_up(&mut state, error);
        }
    }

    async fn end(&self, state: &mut State, step: Step) -> Result<(), Error> {
        let shadow = self.shadow().await?;
        if let (Some(was), Some(index)) = (&step.project, state.index.clone()) {
            let (now, left_out) = shadow.snapshot(&index, state.before.keys()).await?;
            state.left_out.extend(left_out);
            let args = ["diff-tree", "-r", "-z", "--no-renames", was, &now];
            let changes = names(&shadow.git.run(None, &args, None).await?);
            // Pairs of ":oldmode newmode oldid newid status" and the path.
            for pair in changes.chunks(2) {
                let [about, path] = pair else { continue };
                let words: Vec<&str> = about.trim_start_matches(':').split(' ').collect();
                let [old_mode, new_mode, old, new, _] = words[..] else {
                    continue;
                };
                if old_mode == "160000" || new_mode == "160000" {
                    continue;
                }
                state.from(path, side(old_mode, old));
                state.after.insert(path.clone(), side(new_mode, new));
            }
        }
        for name in step.files {
            if shadow.too_large(&name) {
                state
                    .uncovered
                    .insert(format!("{name} grew too large to save"));
                state.before.remove(&name);
                state.after.remove(&name);
                continue;
            }
            let left = shadow.keep(&name).await?;
            state.after.insert(name, left);
        }
        Ok(())
    }

    /// Call when the task ends, however it ends. Returns the checkpoint, if
    /// anything changed.
    pub async fn finish(&self) -> Result<Option<Checkpoint>, Error> {
        let mut state = self.state.lock().await;
        let index = state.index.take();
        let result = self.close(&mut state).await;
        // The next task starts from this index, which saves rehashing.
        if let Some(index) = index {
            if let Some(dir) = index.parent() {
                if std::fs::rename(&index, dir.join("index")).is_err() {
                    let _ = std::fs::remove_file(&index);
                }
            }
        }
        result
    }

    async fn close(&self, state: &mut State) -> Result<Option<Checkpoint>, Error> {
        let before = std::mem::take(&mut state.before);
        let mut after = std::mem::take(&mut state.after);
        if before.is_empty() {
            return Ok(None);
        }
        let shadow = self.shadow().await?;
        let mut files = Vec::new();
        for (path, was) in &before {
            // A call that never reported back: take the file as it is.
            if !after.contains_key(path) {
                let found = shadow.keep(path).await?;
                after.insert(path.clone(), found);
            }
            let kind = match (was, &after[path]) {
                (None, None) => continue,
                (None, Some(_)) => Kind::Added,
                (Some(_), None) => Kind::Deleted,
                (Some(old), Some(new)) if old == new => continue,
                _ => Kind::Modified,
            };
            files.push(FileChange {
                path: path.clone(),
                kind,
            });
        }
        if files.is_empty() {
            return Ok(None);
        }
        let mixed = files
            .iter()
            .filter(|f| state.mixed.contains(&f.path))
            .map(|f| f.path.clone())
            .collect();
        let mut uncovered = std::mem::take(&mut state.uncovered);
        // Only mention what this task could have made or changed.
        let since = self.started - Duration::from_secs(2);
        for (path, why) in std::mem::take(&mut state.left_out) {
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
            time: millis() / 1000,
            files,
            mixed,
            uncovered: uncovered.into_iter().collect(),
        };
        let was = shadow.tree_of(&before).await?;
        let now = shadow.tree_of(&after).await?;
        let id = shadow.save(&was, &now, &meta).await?;
        Ok(shadow.list().await?.into_iter().find(|c| c.id == id))
    }
}
