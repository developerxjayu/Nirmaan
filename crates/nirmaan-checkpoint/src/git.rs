//! Running git against the shadow repository, cut off from every setting
//! the user or the project has.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::{Error, EXCLUDES};

/// Long enough to hash a large project the first time.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Stored content is exactly what is on disk, whatever `.gitattributes` says.
const ATTRIBUTES: &str = "* -text -eol -filter -ident -working-tree-encoding\n";

#[cfg(windows)]
const NOWHERE: &str = "NUL";
#[cfg(not(windows))]
const NOWHERE: &str = "/dev/null";

#[derive(Debug, Clone)]
pub(crate) struct Git {
    dir: PathBuf,
    root: PathBuf,
}

/// Git on Windows does not understand the `\\?\` prefix canonical paths carry.
fn plain(path: &Path) -> PathBuf {
    let Some(text) = path.to_str().filter(|_| cfg!(windows)) else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
}

fn command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_GLOBAL", NOWHERE)
        .env("GIT_CONFIG_SYSTEM", NOWHERE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Nirmaan")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@nirmaan.invalid")
        .env("GIT_COMMITTER_NAME", "Nirmaan")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@nirmaan.invalid")
        .kill_on_drop(true);
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_NAMESPACE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_ATTR_SOURCE",
    ] {
        command.env_remove(name);
    }
    command
}

async fn finish(mut command: Command, input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::NoGit,
        _ => Error::Io(e),
    })?;
    let stdin = child.stdin.take();
    let feed = async {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // Git may stop reading early; its exit status tells the story.
            let _ = stdin.write_all(input).await;
        }
    };
    let both = async { tokio::join!(feed, child.wait_with_output()).1 };
    let output = tokio::time::timeout(TIMEOUT, both)
        .await
        .map_err(|_| Error::Git(format!("no answer in {}s", TIMEOUT.as_secs())))??;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let text = String::from_utf8_lossy(&output.stderr);
    Err(Error::Git(text.trim().chars().take(400).collect()))
}

impl Git {
    pub fn new(dir: PathBuf, root: PathBuf) -> Self {
        Self { dir, root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Run in the project with `index`, or the shared one.
    pub async fn run(
        &self,
        index: Option<&Path>,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        let mut command = self.in_project(index, args);
        // File names are never patterns.
        command.env("GIT_LITERAL_PATHSPECS", "1");
        finish(command, input).await
    }

    /// Which of these NUL-separated names the project's rules ignore. Its own
    /// method because `check-ignore` refuses the literal-names setting.
    pub async fn ignored(&self, index: &Path, names: &[u8]) -> Result<Vec<u8>, Error> {
        let args = ["check-ignore", "--no-index", "-z", "--stdin"];
        let mut command = self.in_project(Some(index), &args);
        command.env_remove("GIT_LITERAL_PATHSPECS");
        match finish(command, Some(names)).await {
            // Git exits with 1 and says nothing when none are ignored.
            Err(Error::Git(message)) if message.is_empty() => Ok(Vec::new()),
            other => other,
        }
    }

    fn in_project(&self, index: Option<&Path>, args: &[&str]) -> Command {
        let mut command = command();
        let index = index.map_or_else(|| self.dir.join("index"), Path::to_path_buf);
        command
            .current_dir(plain(&self.root))
            .env("GIT_DIR", plain(&self.dir))
            .env("GIT_WORK_TREE", plain(&self.root))
            .env("GIT_INDEX_FILE", plain(&index))
            .args(args);
        command
    }

    /// Create the repository if needed. `base` holds every project's store.
    pub async fn init(&self, base: &Path) -> Result<(), Error> {
        let fresh = !self.dir.join("HEAD").exists();
        if fresh {
            std::fs::create_dir_all(&self.dir)?;
            private(base)?;
            let mut init = command();
            init.args(["init", "--bare", "--quiet"])
                .arg(plain(&self.dir));
            finish(init, None).await?;
            for (name, value) in [
                ("core.bare", "false"),
                ("core.autocrlf", "false"),
                ("core.longpaths", "true"),
                ("core.fsmonitor", "false"),
                ("core.untrackedCache", "false"),
                ("core.hooksPath", NOWHERE),
                ("gc.auto", "0"),
            ] {
                let mut config = command();
                config
                    .env("GIT_DIR", plain(&self.dir))
                    .args(["config", name, value]);
                finish(config, None).await?;
            }
            std::fs::write(
                self.dir.join("project"),
                self.root.display().to_string() + "\n",
            )?;
        } else {
            private(base)?;
        }
        let info = self.dir.join("info");
        std::fs::create_dir_all(&info)?;
        let mut excludes = EXCLUDES.to_string();
        // A store inside the project must not save itself.
        if let Ok(inside) = self
            .dir
            .parent()
            .unwrap_or(&self.dir)
            .strip_prefix(&self.root)
        {
            excludes.push_str(&format!(
                "/{}/\n",
                inside.to_string_lossy().replace('\\', "/")
            ));
        }
        for (name, content) in [("attributes", ATTRIBUTES), ("exclude", excludes.as_str())] {
            let path = info.join(name);
            if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
                std::fs::write(path, content)?;
            }
        }
        self.sweep();
        Ok(())
    }

    /// Remove the indexes of tasks whose process ended before they did.
    fn sweep(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let day = Duration::from_secs(24 * 60 * 60);
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > day));
            if old && entry.file_name().to_string_lossy().starts_with("index-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Snapshots hold project files, so only the owner may look.
fn private(dir: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}
