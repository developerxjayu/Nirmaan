use std::path::{Component, Path, PathBuf};

/// A canonical project directory.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
}

/// A path after symlinks and `..` have been applied as the OS would.
#[derive(Debug)]
pub struct Resolved {
    pub path: PathBuf,
    pub inside: bool,
}

impl Workspace {
    /// Explicit selection by the user. Only the filesystem root is refused.
    pub fn open(path: &Path) -> Result<Self, String> {
        let root = path
            .canonicalize()
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        if !root.is_dir() {
            return Err(format!("{} is not a directory", root.display()));
        }
        if root.parent().is_none() {
            return Err("the filesystem root cannot be a workspace".into());
        }
        Ok(Self { root })
    }

    /// Automatic selection from the launch directory. Home, its parents and
    /// system directories are refused.
    pub fn detect(cwd: &Path, home: Option<&Path>) -> Option<Self> {
        let workspace = Self::open(cwd).ok()?;
        if let Some(home) = home.and_then(|h| h.canonicalize().ok()) {
            if home.starts_with(&workspace.root) {
                return None;
            }
        }
        (!is_system_dir(&workspace.root)).then_some(workspace)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn resolve(&self, input: &str) -> Result<Resolved, String> {
        if input.is_empty() || input.contains('\0') {
            return Err("path is empty or invalid".into());
        }
        let input = Path::new(input);
        let mut path = if input.is_absolute() {
            PathBuf::new()
        } else {
            self.root.clone()
        };
        for part in input.components() {
            match part {
                Component::Prefix(_) | Component::RootDir => path.push(part.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    path.pop();
                }
                Component::Normal(name) => {
                    path.push(name);
                    if path.symlink_metadata().is_ok() {
                        // A dangling link fails here, so it cannot be written through.
                        path = path
                            .canonicalize()
                            .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
                    }
                }
            }
        }
        let inside = path.starts_with(&self.root);
        Ok(Resolved { path, inside })
    }
}

#[cfg(unix)]
fn is_system_dir(path: &Path) -> bool {
    const TREES: &[&str] = &[
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/System",
        "/private/etc",
        // Android, and the Termux installation itself.
        "/system",
        "/vendor",
        "/data/data/com.termux/files/usr",
    ];
    const EXACT: &[&str] = &[
        "/var",
        "/opt",
        "/tmp",
        "/home",
        "/Users",
        "/root",
        "/private",
        "/Library",
        "/data",
        "/storage",
        "/storage/emulated",
        "/storage/emulated/0",
    ];
    TREES.iter().any(|t| path.starts_with(t)) || EXACT.iter().any(|e| path == Path::new(e))
}

#[cfg(not(unix))]
fn is_system_dir(path: &Path) -> bool {
    path.components()
        .find_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .is_some_and(|first| {
            matches!(
                first.as_str(),
                "windows" | "program files" | "program files (x86)" | "programdata"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_is_reported_as_outside() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        assert!(ws.resolve("new/file.txt").unwrap().inside);
        assert!(!ws.resolve("../x").unwrap().inside);
        assert!(!ws.resolve("new/../../x").unwrap().inside);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("out")).unwrap();
        std::os::unix::fs::symlink(other.path().join("missing"), dir.path().join("dangling"))
            .unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        assert!(!ws.resolve("out/file").unwrap().inside);
        assert!(ws.resolve("dangling").is_err());
    }

    #[test]
    fn home_is_never_picked_automatically() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        assert!(Workspace::detect(home.path(), Some(home.path())).is_none());
        assert!(Workspace::detect(&project, Some(home.path())).is_some());
    }
}
