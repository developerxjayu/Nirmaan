use std::path::{Path, PathBuf};

use super::*;

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("work").canonicalize().unwrap()
    }

    fn base(&self) -> PathBuf {
        self.dir.path().join("checkpoints")
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root().join(path)).ok()
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.root().join(path)).unwrap();
    }

    fn recorder(&self, prompt: &str) -> Recorder {
        Recorder::new(
            self.base(),
            self.root(),
            None,
            Settings::default(),
            "session",
            prompt,
        )
    }

    async fn shadow(&self) -> Shadow {
        Shadow::open(&self.base(), &self.root(), None, Settings::default())
            .await
            .unwrap()
    }

    /// One task whose changes are made by `work`, as a command would.
    async fn task(&self, prompt: &str, work: impl FnOnce(&Self)) -> Option<Checkpoint> {
        let recorder = self.recorder(prompt);
        recorder.before(&[]).await;
        assert_eq!(recorder.take_notice().await, None);
        work(self);
        recorder.finish().await.unwrap()
    }

    async fn run(&self, direction: Direction) -> Report {
        let shadow = self.shadow().await;
        let checkpoint = shadow.next(direction).await.unwrap().expect("a checkpoint");
        shadow.apply(&checkpoint, direction).await.unwrap()
    }
}

fn paths(changes: &[FileChange]) -> Vec<(&str, Kind)> {
    changes.iter().map(|c| (c.path.as_str(), c.kind)).collect()
}

#[tokio::test]
async fn undo_and_redo_cover_edits_new_files_and_deletions() {
    let p = Project::new();
    p.write("keep.txt", "one\n");
    p.write("gone.txt", "bye\n");
    p.write("same.txt", "still\n");
    let made = p
        .task("change things", |p| {
            p.write("keep.txt", "two\n");
            p.write("src/new/mod.rs", "fn main() {}\n");
            p.remove("gone.txt");
        })
        .await
        .unwrap();
    assert_eq!(
        paths(&made.files),
        [
            ("gone.txt", Kind::Deleted),
            ("keep.txt", Kind::Modified),
            ("src/new/mod.rs", Kind::Added),
        ]
    );
    assert_eq!(made.prompt, "change things");
    let diff = p.shadow().await.diff(&made).await.unwrap();
    assert!(diff.contains("-one") && diff.contains("+two"), "{diff}");

    let report = p.run(Direction::Undo).await;
    assert_eq!(report.done.len(), 3, "{report:?}");
    assert_eq!(p.read("keep.txt").as_deref(), Some("one\n"));
    assert_eq!(p.read("gone.txt").as_deref(), Some("bye\n"));
    assert_eq!(p.read("src/new/mod.rs"), None);
    assert!(!p.root().join("src").exists(), "emptied folders go too");

    let report = p.run(Direction::Redo).await;
    assert_eq!(report.done.len(), 3, "{report:?}");
    assert_eq!(p.read("keep.txt").as_deref(), Some("two\n"));
    assert_eq!(p.read("gone.txt"), None);
    assert_eq!(p.read("src/new/mod.rs").as_deref(), Some("fn main() {}\n"));
    assert_eq!(p.read("same.txt").as_deref(), Some("still\n"));
}

#[tokio::test]
async fn what_the_user_changed_afterwards_is_kept() {
    let p = Project::new();
    p.write("a.txt", "a\n");
    p.write("b.txt", "b\n");
    p.task("edit both", |p| {
        p.write("a.txt", "agent a\n");
        p.write("b.txt", "agent b\n");
        p.write("c.txt", "agent c\n");
    })
    .await
    .unwrap();
    p.write("b.txt", "mine\n");
    p.write("c.txt", "mine too\n");

    let shadow = p.shadow().await;
    let checkpoint = shadow.next(Direction::Undo).await.unwrap().unwrap();
    let plan = shadow.plan(&checkpoint, Direction::Undo).await.unwrap();
    assert_eq!(paths(&plan.changes), [("a.txt", Kind::Modified)]);
    assert_eq!(plan.kept, ["b.txt", "c.txt"]);
    assert_eq!(p.read("a.txt").as_deref(), Some("agent a\n"), "only a plan");

    let report = shadow.apply(&checkpoint, Direction::Undo).await.unwrap();
    assert_eq!(report.kept, ["b.txt", "c.txt"]);
    assert_eq!(p.read("a.txt").as_deref(), Some("a\n"));
    assert_eq!(p.read("b.txt").as_deref(), Some("mine\n"));
    assert_eq!(p.read("c.txt").as_deref(), Some("mine too\n"));
    // Redo does not overwrite an edit made after the undo either.
    p.write("a.txt", "mine as well\n");
    let report = p.run(Direction::Redo).await;
    assert!(report.done.is_empty(), "{report:?}");
    assert_eq!(p.read("a.txt").as_deref(), Some("mine as well\n"));
}

#[tokio::test]
async fn several_tasks_are_undone_newest_first_and_new_work_ends_redo() {
    let p = Project::new();
    p.write("n.txt", "0\n");
    for i in 1..=3 {
        p.task(&format!("task {i}"), |p| {
            p.write("n.txt", &format!("{i}\n"))
        })
        .await
        .unwrap();
    }
    p.run(Direction::Undo).await;
    assert_eq!(p.read("n.txt").as_deref(), Some("2\n"));
    p.run(Direction::Undo).await;
    assert_eq!(p.read("n.txt").as_deref(), Some("1\n"));
    p.run(Direction::Redo).await;
    assert_eq!(p.read("n.txt").as_deref(), Some("2\n"));

    p.task("something else", |p| p.write("n.txt", "new\n"))
        .await
        .unwrap();
    let shadow = p.shadow().await;
    assert!(shadow.next(Direction::Redo).await.unwrap().is_none());
    let prompts: Vec<String> = shadow
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.prompt)
        .collect();
    assert_eq!(prompts, ["something else", "task 2", "task 1"]);
}

#[tokio::test]
async fn a_task_that_changes_nothing_leaves_no_checkpoint() {
    let p = Project::new();
    p.write("a.txt", "a\n");
    assert!(p.task("look", |_| {}).await.is_none());
    assert!(p.task("touch", |p| p.write("a.txt", "a\n")).await.is_none());
    let idle = p.recorder("nothing");
    assert!(idle.finish().await.unwrap().is_none());
    assert!(p
        .shadow()
        .await
        .next(Direction::Undo)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn ignored_files_are_covered_when_a_tool_names_them() {
    let p = Project::new();
    p.write(".gitignore", "local.cfg\nbuild.log\n");
    p.write("local.cfg", "mine\n");
    p.write("build.log", "old\n");
    p.write("a.txt", "a\n");
    let recorder = p.recorder("edit ignored");
    // The first change is to another file; the ignored one comes later.
    recorder.before(&[p.root().join("a.txt")]).await;
    p.write("a.txt", "b\n");
    recorder.before(&[p.root().join("local.cfg")]).await;
    p.write("local.cfg", "agent\n");
    // Changed by a command, so nobody named it.
    p.write("build.log", "new\n");
    let made = recorder.finish().await.unwrap().unwrap();
    assert_eq!(
        paths(&made.files),
        [("a.txt", Kind::Modified), ("local.cfg", Kind::Modified)]
    );
    p.run(Direction::Undo).await;
    assert_eq!(p.read("local.cfg").as_deref(), Some("mine\n"));
    assert_eq!(p.read("build.log").as_deref(), Some("new\n"));
}

#[tokio::test]
async fn an_ignored_file_a_tool_creates_is_removed_by_undo() {
    let p = Project::new();
    p.write(".gitignore", "*.local\n");
    let recorder = p.recorder("make one");
    recorder.before(&[p.root().join("settings.local")]).await;
    p.write("settings.local", "x\n");
    let made = recorder.finish().await.unwrap().unwrap();
    assert_eq!(paths(&made.files), [("settings.local", Kind::Added)]);
    p.run(Direction::Undo).await;
    assert_eq!(p.read("settings.local"), None);
}

/// Every object the store holds, as text.
fn stored(base: &Path) -> String {
    let store = std::fs::read_dir(base)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let out = std::process::Command::new("git")
        .env("GIT_DIR", store)
        .args(["cat-file", "--batch", "--batch-all-objects"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn secrets_are_never_copied() {
    let p = Project::new();
    p.write(".env", "TOKEN=hunter2-before\n");
    p.write("key.pem", "PRIVATE-hunter2\n");
    let recorder = p.recorder("touch secrets");
    recorder.before(&[p.root().join(".env")]).await;
    p.write(".env", "TOKEN=hunter2-after\n");
    p.write("a.txt", "a\n");
    let made = recorder.finish().await.unwrap().unwrap();
    assert_eq!(paths(&made.files), [("a.txt", Kind::Added)]);
    assert!(
        made.uncovered.iter().any(|u| u.starts_with(".env ")),
        "{:?}",
        made.uncovered
    );
    assert!(!stored(&p.base()).contains("hunter2"));
    p.run(Direction::Undo).await;
    assert_eq!(p.read(".env").as_deref(), Some("TOKEN=hunter2-after\n"));
}

#[tokio::test]
async fn large_files_are_left_out_and_said_so() {
    let p = Project::new();
    let small = Settings {
        max_file_bytes: 100,
        ..Settings::default()
    };
    let big = "x".repeat(200);
    p.write("grows.txt", "small\n");
    let recorder = Recorder::new(p.base(), p.root(), None, small, "s", "make big files");
    recorder.before(&[]).await;
    p.write("big.bin", &big);
    p.write("grows.txt", &big);
    p.write("ok.txt", "ok\n");
    let made = recorder.finish().await.unwrap().unwrap();
    assert_eq!(paths(&made.files), [("ok.txt", Kind::Added)]);
    assert_eq!(
        made.uncovered,
        [
            "big.bin is too large to save",
            "grows.txt grew too large to save"
        ]
    );
    p.run(Direction::Undo).await;
    assert_eq!(p.read("grows.txt"), Some(big.clone()));
    assert_eq!(p.read("big.bin"), Some(big));
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn the_projects_own_repository_is_not_touched() {
    let p = Project::new();
    git(&p.root(), &["init", "-q"]);
    p.write("a.txt", "a\n");
    git(&p.root(), &["add", "a.txt"]);
    git(&p.root(), &["commit", "-qm", "first"]);
    p.write("staged.txt", "s\n");
    git(&p.root(), &["add", "staged.txt"]);
    let state = |p: &Project| {
        git(&p.root(), &["status", "--porcelain"])
            + &git(&p.root(), &["rev-parse", "HEAD"])
            + &git(&p.root(), &["for-each-ref"])
    };
    let before = state(&p);
    p.task("edit", |p| p.write("a.txt", "b\n")).await.unwrap();
    p.run(Direction::Undo).await;
    assert_eq!(state(&p), before);
    assert_eq!(p.read("a.txt").as_deref(), Some("a\n"));
}

#[tokio::test]
async fn content_is_restored_byte_for_byte_despite_gitattributes() {
    let p = Project::new();
    p.write(".gitattributes", "* text=auto eol=lf\n");
    p.write("dos.txt", "one\r\ntwo\r\n");
    p.task("unix endings", |p| p.write("dos.txt", "one\ntwo\n"))
        .await
        .unwrap();
    p.run(Direction::Undo).await;
    assert_eq!(p.read("dos.txt").as_deref(), Some("one\r\ntwo\r\n"));
}

#[cfg(unix)]
#[tokio::test]
async fn undo_does_not_write_through_a_link() {
    let p = Project::new();
    let elsewhere = p.dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    p.write("sub/a.txt", "a\n");
    p.task("edit", |p| p.write("sub/a.txt", "b\n"))
        .await
        .unwrap();
    std::fs::remove_dir_all(p.root().join("sub")).unwrap();
    std::fs::write(elsewhere.join("a.txt"), "b\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, p.root().join("sub")).unwrap();
    let report = p.run(Direction::Undo).await;
    assert_eq!(report.kept, ["sub/a.txt"]);
    assert_eq!(
        std::fs::read_to_string(elsewhere.join("a.txt")).unwrap(),
        "b\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn permissions_and_links_come_back() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new();
    p.write("run.sh", "#!/bin/sh\n");
    p.write("private.txt", "p\n");
    let mode = |p: &Project, f: &str| {
        std::fs::metadata(p.root().join(f))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    let set = |p: &Project, f: &str, m: u32| {
        std::fs::set_permissions(p.root().join(f), std::fs::Permissions::from_mode(m)).unwrap()
    };
    set(&p, "run.sh", 0o755);
    set(&p, "private.txt", 0o600);
    std::os::unix::fs::symlink("run.sh", p.root().join("link")).unwrap();
    p.task("rewrite", |p| {
        p.remove("run.sh");
        p.write("private.txt", "q\n");
        p.remove("link");
    })
    .await
    .unwrap();
    p.run(Direction::Undo).await;
    assert_eq!(mode(&p, "run.sh") & 0o111, 0o111);
    assert_eq!(mode(&p, "private.txt"), 0o600);
    assert_eq!(
        std::fs::read_link(p.root().join("link")).unwrap(),
        Path::new("run.sh")
    );
}

#[tokio::test]
async fn only_the_latest_are_kept() {
    let p = Project::new();
    let two = Settings {
        keep: 2,
        ..Settings::default()
    };
    for i in 1..=4 {
        let recorder = Recorder::new(p.base(), p.root(), None, two, "s", &format!("t{i}"));
        recorder.before(&[]).await;
        p.write("n.txt", &format!("{i}\n"));
        recorder.finish().await.unwrap().unwrap();
    }
    let kept: Vec<String> = p
        .shadow()
        .await
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.prompt)
        .collect();
    assert_eq!(kept, ["t4", "t3"]);
}

#[tokio::test]
async fn the_home_folder_is_refused() {
    let p = Project::new();
    let root = p.root();
    let refused = Shadow::open(&p.base(), &root, Some(&root), Settings::default()).await;
    assert!(matches!(refused, Err(Error::Unsupported(_))));
    let recorder = Recorder::new(
        p.base(),
        root.clone(),
        Some(root),
        Settings::default(),
        "s",
        "p",
    );
    recorder.before(&[]).await;
    assert!(recorder.take_notice().await.unwrap().contains("home"));
    assert!(recorder.finish().await.unwrap().is_none());
}

#[tokio::test]
async fn names_with_spaces_and_unicode_work() {
    let p = Project::new();
    p.write("my file [1].txt", "a\n");
    p.write("नमस्ते.txt", "a\n");
    p.task("odd names", |p| {
        p.write("my file [1].txt", "b\n");
        p.write("नमस्ते.txt", "b\n");
    })
    .await
    .unwrap();
    let report = p.run(Direction::Undo).await;
    assert_eq!(report.done.len(), 2, "{report:?}");
    assert_eq!(p.read("my file [1].txt").as_deref(), Some("a\n"));
    assert_eq!(p.read("नमस्ते.txt").as_deref(), Some("a\n"));
}
