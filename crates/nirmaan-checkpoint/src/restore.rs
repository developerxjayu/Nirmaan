//! Looking at checkpoints and putting one back.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::record::{names, Meta};
use crate::{Blob, Error, FileChange, Kind, Shadow};

/// What one task changed.
#[derive(Debug, Clone)]
pub struct Checkpoint {
    pub id: String,
    pub undone: bool,
    pub session: String,
    pub prompt: String,
    /// Seconds since 1970.
    pub time: u64,
    pub files: Vec<FileChange>,
    /// Files someone else also changed while the task ran. Undo keeps them.
    pub mixed: Vec<String>,
    /// What undo will not bring back, and why.
    pub uncovered: Vec<String>,
    before: String,
    after: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Back to how things were before the task.
    Undo,
    /// Forward again to what the task left.
    Redo,
}

/// What an undo or redo would do right now.
#[derive(Debug, Default)]
pub struct Plan {
    /// Each file that would change, and what would happen to it.
    pub changes: Vec<FileChange>,
    /// Files left alone because they were changed after the task.
    pub kept: Vec<String>,
    /// Files left alone because someone else changed them during the task.
    pub mixed: Vec<String>,
}

/// What an undo or redo did.
#[derive(Debug, Default)]
pub struct Report {
    pub done: Vec<FileChange>,
    pub kept: Vec<String>,
    pub mixed: Vec<String>,
    pub failed: Vec<String>,
}

pub(crate) struct Ref {
    pub name: String,
    pub commit: String,
}

impl Ref {
    pub fn id(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or_default()
    }
}

struct Step {
    path: String,
    /// `None` removes the file.
    target: Option<Blob>,
    kind: Kind,
}

fn folder(undone: bool) -> &'static str {
    if undone {
        "refs/nirmaan/undone"
    } else {
        "refs/nirmaan/done"
    }
}

/// Where `relative` is in the project, unless reaching it would go through a
/// link or a file, which could lead anywhere.
fn within(root: &Path, relative: &str) -> Option<PathBuf> {
    let parts: Vec<Component> = Path::new(relative).components().collect();
    let plain = |part: &Component| matches!(part, Component::Normal(name) if *name != ".git");
    if parts.is_empty() || !parts.iter().all(plain) {
        return None;
    }
    let mut path = root.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        if i + 1 == parts.len() {
            break;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    Some(path)
}

/// Removes the file, and any folders that leaves empty.
fn remove(root: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path)?;
    let mut parent = path.parent();
    while let Some(dir) = parent.filter(|d| *d != root && d.starts_with(root)) {
        // Fails, and so stops, at the first folder that still has something.
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

/// Replace the file in one step, keeping who may read it.
fn write(path: &Path, mode: &str, content: &[u8]) -> std::io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    if mode == "120000" {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let _ = std::fs::remove_file(path);
            return std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(content), path);
        }
        #[cfg(not(unix))]
        return Err(std::io::Error::other("links cannot be restored here"));
    }
    let temporary = parent.join(format!(
        ".nirmaan-restore-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let replace = || {
        std::fs::write(&temporary, content)?;
        let current = std::fs::symlink_metadata(path).ok().filter(|m| m.is_file());
        if let Some(meta) = &current {
            std::fs::set_permissions(&temporary, meta.permissions())?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut bits = std::fs::metadata(&temporary)?.permissions().mode();
            bits = if mode == "100755" {
                bits | ((bits & 0o444) >> 2)
            } else {
                bits & !0o111
            };
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(bits))?;
        }
        std::fs::rename(&temporary, path)
    };
    let result = replace();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Parse `git cat-file --batch`: a header line, the bytes, then a newline.
fn batch(mut output: &[u8]) -> HashMap<String, Vec<u8>> {
    let mut found = HashMap::new();
    while let Some(end) = output.iter().position(|b| *b == b'\n') {
        let header = String::from_utf8_lossy(&output[..end]).into_owned();
        output = &output[end + 1..];
        let mut words = header.split(' ');
        let id = words.next().unwrap_or_default().to_string();
        let Some(size) = words.nth(1).and_then(|n| n.parse::<usize>().ok()) else {
            continue;
        };
        if size > output.len() {
            break;
        }
        found.insert(id, output[..size].to_vec());
        output = output.get(size + 1..).unwrap_or_default();
    }
    found
}

impl Shadow {
    pub(crate) async fn refs(&self) -> Result<Vec<Ref>, Error> {
        let format = "--format=%(refname) %(objectname)";
        let out = self
            .git
            .run(None, &["for-each-ref", format, "refs/nirmaan"], None)
            .await?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, commit)| Ref {
                name: name.into(),
                commit: commit.into(),
            })
            .collect())
    }

    /// Every checkpoint, newest first.
    pub async fn list(&self) -> Result<Vec<Checkpoint>, Error> {
        let mut refs = self.refs().await?;
        refs.retain(|r| r.name.starts_with(folder(false)) || r.name.starts_with(folder(true)));
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        refs.sort_by(|a, b| b.id().cmp(a.id()));
        let mut args = vec!["log", "--no-walk=unsorted", "--format=%H%x00%P%x00%B%x00"];
        args.extend(refs.iter().map(|r| r.commit.as_str()));
        let out = self.git.run(None, &args, None).await?;
        let out = String::from_utf8_lossy(&out);
        let fields: Vec<&str> = out.split('\0').collect();
        let commits: HashMap<&str, (&str, &str)> = fields
            .chunks(3)
            .filter(|c| c.len() == 3)
            .map(|c| (c[0].trim(), (c[1].trim(), c[2])))
            .collect();
        Ok(refs
            .iter()
            .filter_map(|r| {
                let (before, message) = commits.get(r.commit.as_str())?;
                let meta: Meta = serde_json::from_str(message.trim()).ok()?;
                Some(Checkpoint {
                    id: r.id().into(),
                    undone: r.name.starts_with(folder(true)),
                    session: meta.session,
                    prompt: meta.prompt,
                    time: meta.time,
                    files: meta.files,
                    mixed: meta.mixed,
                    uncovered: meta.uncovered,
                    before: (*before).into(),
                    after: r.commit.clone(),
                })
            })
            .collect())
    }

    /// The checkpoint an undo or redo would act on: the latest task still
    /// applied, or the one undone most recently.
    pub async fn next(&self, direction: Direction) -> Result<Option<Checkpoint>, Error> {
        let mut all = self.list().await?.into_iter();
        Ok(match direction {
            Direction::Undo => all.find(|c| !c.undone),
            Direction::Redo => all.rfind(|c| c.undone),
        })
    }

    /// Unified diff of what the task changed.
    pub async fn diff(&self, checkpoint: &Checkpoint) -> Result<String, Error> {
        self.diff_commits(&checkpoint.before, &checkpoint.after)
            .await
    }

    /// Unified diff from before `first` to the end of `last`.
    pub async fn diff_span(&self, first: &Checkpoint, last: &Checkpoint) -> Result<String, Error> {
        self.diff_commits(&first.before, &last.after).await
    }

    async fn diff_commits(&self, from: &str, to: &str) -> Result<String, Error> {
        let args = [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            from,
            to,
            "--",
        ];
        let out = self.git.run(None, &args, None).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    async fn blobs(&self, commit: &str) -> Result<HashMap<String, Blob>, Error> {
        let out = self
            .git
            .run(None, &["ls-tree", "-r", "-z", commit], None)
            .await?;
        Ok(names(&out)
            .into_iter()
            .filter_map(|record| {
                let (about, path) = record.split_once('\t')?;
                let mut words = about.split(' ');
                let mode = words.next()?.to_string();
                let kind = words.next()?;
                let id = words.next()?.to_string();
                (kind == "blob").then(|| (path.to_string(), Blob { mode, id }))
            })
            .collect())
    }

    /// The object id of what is at each path now. A folder gets a mark that
    /// matches nothing.
    async fn on_disk(&self, paths: &[&str]) -> Result<HashMap<String, String>, Error> {
        let mut found = HashMap::new();
        let mut files = Vec::new();
        for &path in paths {
            let full = self.root().join(path);
            let Ok(meta) = std::fs::symlink_metadata(&full) else {
                continue;
            };
            if meta.is_dir() {
                found.insert(path.to_string(), "folder".into());
            } else if meta.is_symlink() {
                let target = std::fs::read_link(&full)?;
                let target = target.as_os_str().as_encoded_bytes();
                let id = self
                    .git
                    .run(None, &["hash-object", "--stdin"], Some(target))
                    .await?;
                found.insert(path.to_string(), String::from_utf8_lossy(&id).trim().into());
            } else if path.contains('\n') || path.starts_with('"') {
                let args = ["hash-object", "--no-filters", "--", path];
                let id = self.git.run(None, &args, None).await?;
                found.insert(path.to_string(), String::from_utf8_lossy(&id).trim().into());
            } else {
                files.push(path);
            }
        }
        if !files.is_empty() {
            let input = files.join("\n") + "\n";
            let args = ["hash-object", "--no-filters", "--stdin-paths"];
            let ids = self.git.run(None, &args, Some(input.as_bytes())).await?;
            let ids = String::from_utf8_lossy(&ids);
            found.extend(
                files
                    .iter()
                    .zip(ids.lines())
                    .map(|(path, id)| (path.to_string(), id.to_string())),
            );
        }
        Ok(found)
    }

    async fn steps(
        &self,
        checkpoint: &Checkpoint,
        direction: Direction,
    ) -> Result<(Vec<Step>, Plan), Error> {
        let (from, to) = match direction {
            Direction::Undo => (&checkpoint.after, &checkpoint.before),
            Direction::Redo => (&checkpoint.before, &checkpoint.after),
        };
        let expected = self.blobs(from).await?;
        let target = self.blobs(to).await?;
        let paths: Vec<&str> = checkpoint.files.iter().map(|f| f.path.as_str()).collect();
        let current = self.on_disk(&paths).await?;
        let mut steps = Vec::new();
        let mut left = Plan::default();
        for path in paths {
            let now = current.get(path);
            let wanted = target.get(path);
            if now == wanted.map(|b| &b.id) {
                continue;
            }
            if checkpoint.mixed.iter().any(|m| m == path) {
                left.mixed.push(path.to_string());
                continue;
            }
            if now != expected.get(path).map(|b| &b.id) || within(self.root(), path).is_none() {
                left.kept.push(path.to_string());
                continue;
            }
            let kind = match (now, wanted) {
                (_, None) => Kind::Deleted,
                (None, Some(_)) => Kind::Added,
                _ => Kind::Modified,
            };
            steps.push(Step {
                path: path.to_string(),
                target: wanted.cloned(),
                kind,
            });
        }
        Ok((steps, left))
    }

    /// What [`Self::apply`] would do now, without doing it.
    pub async fn plan(&self, checkpoint: &Checkpoint, direction: Direction) -> Result<Plan, Error> {
        let (steps, mut plan) = self.steps(checkpoint, direction).await?;
        plan.changes = steps
            .into_iter()
            .map(|s| FileChange {
                path: s.path,
                kind: s.kind,
            })
            .collect();
        Ok(plan)
    }

    /// Put the files back. Files changed since the task are not touched.
    pub async fn apply(
        &self,
        checkpoint: &Checkpoint,
        direction: Direction,
    ) -> Result<Report, Error> {
        // Judged again now: things may have changed while the user decided.
        let (steps, left) = self.steps(checkpoint, direction).await?;
        let mut report = Report {
            kept: left.kept,
            mixed: left.mixed,
            ..Report::default()
        };
        let wanted: String = steps
            .iter()
            .filter_map(|s| s.target.as_ref())
            .map(|b| format!("{}\n", b.id))
            .collect();
        let contents = if wanted.is_empty() {
            HashMap::new()
        } else {
            let args = ["cat-file", "--batch"];
            batch(&self.git.run(None, &args, Some(wanted.as_bytes())).await?)
        };
        // Removals first, so a folder can take the place of a file.
        let (removals, writes): (Vec<Step>, Vec<Step>) =
            steps.into_iter().partition(|s| s.target.is_none());
        for step in removals.into_iter().chain(writes) {
            let result = match within(self.root(), &step.path) {
                None => Err("its folder is now a link or a file".to_string()),
                Some(path) => match &step.target {
                    None => remove(self.root(), &path).map_err(|e| e.to_string()),
                    Some(blob) => match contents.get(&blob.id) {
                        Some(content) => {
                            write(&path, &blob.mode, content).map_err(|e| e.to_string())
                        }
                        None => Err("its saved content is missing".into()),
                    },
                },
            };
            match result {
                Ok(()) => report.done.push(FileChange {
                    path: step.path,
                    kind: step.kind,
                }),
                Err(why) => report.failed.push(format!("{}: {why}", step.path)),
            }
        }
        // If nothing worked, leave it where it is so it can be tried again.
        if report.done.is_empty() && !report.failed.is_empty() {
            return Ok(report);
        }
        let undone = direction == Direction::Undo;
        let new = format!("{}/{}", folder(undone), checkpoint.id);
        let old = format!("{}/{}", folder(!undone), checkpoint.id);
        self.git
            .run(None, &["update-ref", &new, &checkpoint.after], None)
            .await?;
        self.git
            .run(None, &["update-ref", "-d", &old], None)
            .await?;
        Ok(report)
    }
}
