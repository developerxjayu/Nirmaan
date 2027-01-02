use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::{Approval, Interactor, Mode, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_tools::{CancellationToken, Registry, ToolContext, ToolOutput};
use serde_json::{json, Value};

/// Records what was asked and always answers the same.
struct User(Approval, Mutex<Vec<String>>);

#[async_trait]
impl Interactor for User {
    async fn approve(&self, action: &str) -> Approval {
        self.1.lock().unwrap().push(action.into());
        self.0
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Repo {
    base: tempfile::TempDir,
    ctx: ToolContext,
    user: Arc<User>,
    tools: Registry,
}

impl Repo {
    /// A repository with one commit and a bare repository it pushes to.
    fn new(answer: Approval) -> Self {
        let base = tempfile::tempdir().unwrap();
        let work = base.path().join("work");
        std::fs::create_dir(&work).unwrap();
        git(
            base.path(),
            &["init", "--bare", "--initial-branch=main", "server.git"],
        );
        git(&work, &["init", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(&work, &["config", key, value]);
        }
        git(&work, &["remote", "add", "origin", "../server.git"]);
        std::fs::write(work.join("a.txt"), "one\n").unwrap();
        git(&work, &["add", "a.txt"]);
        git(&work, &["commit", "-m", "first"]);
        let user = Arc::new(User(answer, Mutex::default()));
        let ctx = ToolContext {
            processes: Default::default(),
            workspace: Some(Workspace::open(&work).unwrap()),
            mode: Mode::Build,
            profile: Profile::Balanced,
            interactor: user.clone(),
            cancel: CancellationToken::new(),
            command_timeout: Duration::from_secs(30),
            secret_envs: vec![],
            session: Arc::default(),
            web: Default::default(),
            scratch: None,
            checkpoint: None,
        };
        Self {
            base,
            ctx,
            user,
            tools: Registry::builtin(),
        }
    }

    fn work(&self) -> std::path::PathBuf {
        self.base.path().join("work")
    }

    fn put(&self, name: &str, content: &str) {
        let path = self.work().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn asked(&self) -> Vec<String> {
        self.user.1.lock().unwrap().clone()
    }

    async fn run(&self, tool: &str, input: Value) -> Result<ToolOutput, String> {
        self.tools
            .execute(tool, input, &self.ctx)
            .await
            .map_err(|e| e.to_string())
    }

    async fn look(&self, input: Value) -> String {
        self.run("git", input).await.unwrap().content
    }

    async fn change(&self, input: Value) -> Result<String, String> {
        self.run("git_write", input).await.map(|o| o.content)
    }
}

#[tokio::test]
async fn looking_needs_no_approval_and_shows_the_work() {
    let repo = Repo::new(Approval::Deny);
    repo.put("a.txt", "one\ntwo\n");
    repo.put("new.txt", "fresh\n");
    let status = repo.look(json!({"action": "status"})).await;
    assert!(
        status.contains("M a.txt") && status.contains("?? new.txt"),
        "{status}"
    );
    let diff = repo.look(json!({"action": "diff"})).await;
    assert!(diff.contains("+two"), "{diff}");
    assert!(
        diff.contains("New files, not in the diff:\nnew.txt"),
        "{diff}"
    );
    assert!(repo
        .look(json!({"action": "log"}))
        .await
        .contains("Test: first"));
    assert_eq!(
        repo.look(json!({"action": "file", "path": "a.txt"})).await,
        "one\n"
    );
    assert!(repo
        .look(json!({"action": "blame", "path": "a.txt"}))
        .await
        .contains("two"));
    assert!(repo
        .look(json!({"action": "branches"}))
        .await
        .contains("main"));
    assert!(repo.asked().is_empty());
    let error = repo
        .run("git", json!({"action": "show", "rev": "HEAD:a.txt"}))
        .await;
    assert!(error.unwrap_err().contains("not a revision"));
}

#[tokio::test]
async fn committed_credentials_are_not_shown_unasked() {
    let repo = Repo::new(Approval::Deny);
    repo.put(".env", "KEY=hunter2hunter2\n");
    git(&repo.work(), &["add", ".env"]);
    git(&repo.work(), &["commit", "-m", "oops"]);
    repo.put(".env", "KEY=changedchanged\n");
    for input in [json!({"action": "diff"}), json!({"action": "show"})] {
        let text = repo.look(input).await;
        assert!(
            !text.contains("hunter2") && !text.contains("changedchanged"),
            "{text}"
        );
        assert!(text.contains("credential file; not shown"), "{text}");
    }
    let error = repo
        .run("git", json!({"action": "file", "path": ".env"}))
        .await;
    assert!(error.unwrap_err().contains("declined"));
}

#[tokio::test]
async fn commit_takes_only_the_named_paths_and_asks_first() {
    let repo = Repo::new(Approval::Once);
    repo.put("a.txt", "one\ntwo\n");
    repo.put("src/new.rs", "fn new() {}\n");
    repo.put("mine.txt", "the user's own\n");
    git(&repo.work(), &["add", "mine.txt"]);
    let out = repo
        .change(
            json!({"action": "commit", "message": "add things\n\nDetails.",
                       "paths": ["a.txt", "src"]}),
        )
        .await
        .unwrap();
    assert!(
        out.contains("add things") && out.contains("src/new.rs"),
        "{out}"
    );
    assert_eq!(
        git(&repo.work(), &["show", "--name-only", "--format=", "HEAD"]),
        "a.txt\nsrc/new.rs"
    );
    // What the user had staged is still staged, not committed.
    assert_eq!(
        git(&repo.work(), &["diff", "--cached", "--name-only"]),
        "mine.txt"
    );
    let asked = repo.asked();
    assert!(
        asked[0].starts_with("Commit a.txt, src\nadd things"),
        "{asked:?}"
    );

    for broad in ["."] {
        let error = repo
            .change(json!({"action": "stage", "paths": [broad]}))
            .await
            .unwrap_err();
        assert!(error.contains("whole project"), "{error}");
    }
}

#[tokio::test]
async fn credentials_are_kept_out_of_history() {
    let repo = Repo::new(Approval::Once);
    repo.put(".env", "KEY=1\n");
    repo.put("config.py", &format!("token = 'ghp_{}'\n", "a1".repeat(18)));
    // Put together here, so that no scanner takes this file for holding keys.
    repo.put("a.txt", &format!("one\nAKIA{}\n", "ABCDEFGHIJKLMNOP"));
    for (paths, why) in [
        (json!([".env"]), "credential file"),
        (json!(["config.py"]), "a GitHub token"),
        (json!(["a.txt"]), "an AWS access key"),
    ] {
        let error = repo
            .change(json!({"action": "commit", "message": "x", "paths": paths}))
            .await
            .unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    let error = repo
        .change(json!({"action": "stage", "paths": [".env"]}))
        .await
        .unwrap_err();
    assert!(error.contains("nothing was staged"), "{error}");
    assert_eq!(git(&repo.work(), &["diff", "--cached", "--name-only"]), "");
    assert_eq!(git(&repo.work(), &["log", "--format=%s"]), "first");
}

#[tokio::test]
async fn pushing_always_asks_and_never_forces() {
    let repo = Repo::new(Approval::Once);
    let out = repo.change(json!({"action": "push"})).await.unwrap();
    assert!(out.contains("Pushed main to origin main"), "{out}");
    let asked = repo.asked();
    assert!(
        asked[0].starts_with("Push 1 commit on `main` to origin `main`, the main branch"),
        "{asked:?}"
    );
    let error = repo.change(json!({"action": "push"})).await.unwrap_err();
    assert!(error.contains("already has everything"), "{error}");

    // Someone else moves the branch: the push is rejected, not forced.
    let other = repo.base.path().join("other");
    git(repo.base.path(), &["clone", "server.git", "other"]);
    for (key, value) in [("user.name", "O"), ("user.email", "o@example.com")] {
        git(&other, &["config", key, value]);
    }
    std::fs::write(other.join("theirs.txt"), "x\n").unwrap();
    git(&other, &["add", "theirs.txt"]);
    git(&other, &["commit", "-m", "theirs"]);
    git(&other, &["push", "origin", "main"]);
    repo.put("a.txt", "mine\n");
    repo.change(json!({"action": "commit", "message": "mine", "paths": ["a.txt"]}))
        .await
        .unwrap();
    let error = repo.change(json!({"action": "push"})).await.unwrap_err();
    assert!(error.contains("rejected"), "{error}");
    let server = repo.base.path().join("server.git");
    assert_eq!(
        git(&server, &["log", "--format=%s", "-1", "main"]),
        "theirs"
    );

    for hostile in [json!({"remote": "--force"}), json!({"remote": "nowhere"})] {
        let mut input = json!({"action": "push"});
        input["remote"] = hostile["remote"].clone();
        let error = repo.change(input).await.unwrap_err();
        assert!(error.contains("no remote"), "{error}");
    }
    let error = repo
        .change(json!({"action": "branch", "branch": "+main"}))
        .await
        .unwrap_err();
    assert!(error.contains("not a branch name"), "{error}");
}

#[tokio::test]
async fn a_push_with_a_secret_in_an_earlier_commit_is_stopped() {
    let repo = Repo::new(Approval::Once);
    repo.put(
        "key.txt",
        &format!("-----BEGIN RSA {} KEY-----\n", "PRIVATE"),
    );
    git(&repo.work(), &["add", "key.txt"]);
    git(&repo.work(), &["commit", "-m", "by hand"]);
    let error = repo.change(json!({"action": "push"})).await.unwrap_err();
    assert!(
        error.contains("private key") && error.contains("nothing was pushed"),
        "{error}"
    );
}

#[tokio::test]
async fn branches_and_restore() {
    let repo = Repo::new(Approval::Once);
    let out = repo
        .change(json!({"action": "switch", "branch": "feature", "create": true}))
        .await
        .unwrap();
    assert!(out.starts_with("Now on feature"), "{out}");
    assert_eq!(git(&repo.work(), &["branch", "--show-current"]), "feature");

    repo.put("a.txt", "changed\n");
    repo.put("new.txt", "keep me\n");
    git(&repo.work(), &["add", "new.txt"]);
    let out = repo
        .run(
            "git_write",
            json!({"action": "restore", "paths": ["a.txt", "new.txt"]}),
        )
        .await
        .unwrap();
    assert_eq!(out.content, "Restored to the last commit: a.txt");
    assert_eq!(
        std::fs::read_to_string(repo.work().join("a.txt")).unwrap(),
        "one\n"
    );
    assert!(repo.work().join("new.txt").exists());
    assert_eq!(out.changes[0].kind, "restored");
    assert!(repo
        .asked()
        .iter()
        .any(|a| a == "Discard uncommitted changes to a.txt\nThere is no undo for this."));

    let error = repo
        .change(json!({"action": "restore", "paths": ["new.txt"]}))
        .await
        .unwrap_err();
    assert!(error.contains("delete_file"), "{error}");
}

#[tokio::test]
async fn git_tools_are_offered_only_in_a_repository() {
    let repo = Repo::new(Approval::Deny);
    let offered = |ctx: &ToolContext| {
        repo.tools
            .specs(ctx)
            .iter()
            .filter(|s| s.name.starts_with("git"))
            .count()
    };
    assert_eq!(offered(&repo.ctx), 2);
    let mut plan = repo.ctx.clone();
    plan.mode = Mode::Plan;
    assert_eq!(offered(&plan), 1);
    let bare = tempfile::tempdir().unwrap();
    let mut outside = repo.ctx.clone();
    outside.workspace = Some(Workspace::open(bare.path()).unwrap());
    assert_eq!(offered(&outside), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn hooks_run_for_changes_and_never_for_looking() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new(Approval::Once);
    let hook = |name: &str, body: &str| {
        let path = repo.work().join(".git/hooks").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    hook("post-index-change", "touch ran-while-looking");
    // A newer time makes git want to refresh its index, which runs the hook.
    repo.put("a.txt", "one\n");
    repo.put("a.txt", "one\ntwo\n");
    repo.look(json!({"action": "status"})).await;
    repo.look(json!({"action": "diff"})).await;
    repo.look(json!({"action": "log"})).await;
    nirmaan_tools::git::uncommitted(&repo.work());
    assert!(!repo.work().join("ran-while-looking").exists());

    // A commit is a change, so the user's own checks still apply to it.
    hook("pre-commit", "echo 'lint failed' >&2; exit 1");
    let error = repo
        .change(json!({"action": "commit", "paths": ["a.txt"], "message": "two"}))
        .await
        .unwrap_err();
    assert!(error.contains("lint failed"), "{error}");
    assert_eq!(git(&repo.work(), &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test]
async fn the_users_view_and_the_diff_include_what_is_staged() {
    let repo = Repo::new(Approval::Deny);
    repo.put("a.txt", "one\nstaged line\n");
    git(&repo.work(), &["add", "a.txt"]);
    repo.put("new.txt", "fresh\n");
    repo.put(".env", "KEY=never shown\n");
    git(&repo.work(), &["add", ".env"]);

    let diff = repo.look(json!({"action": "diff"})).await;
    assert!(
        diff.contains("+staged line") && diff.contains("new.txt"),
        "{diff}"
    );
    assert!(!diff.contains("never shown"), "{diff}");

    let shown = nirmaan_tools::git::pending_diff(&repo.work()).unwrap();
    assert!(
        shown.contains("+staged line") && shown.contains("new.txt"),
        "{shown}"
    );
    assert!(!shown.contains("never shown"), "{shown}");

    let overview = nirmaan_tools::git::overview(&repo.work()).unwrap();
    assert!(overview.starts_with("Branch: main"), "{overview}");
    assert!(overview.contains("Not committed (3):"), "{overview}");
    assert!(overview.contains(" first\n"), "{overview}");

    let plain = tempfile::tempdir().unwrap();
    assert!(nirmaan_tools::git::overview(plain.path()).is_err());
}

/// The files that make git take `folder` for a repository, with a setting in it
/// that runs a program on the next look.
#[cfg(unix)]
async fn plant(repo: &Repo, folder: &str, marker: &Path) {
    let config = format!(
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\
         \tfsmonitor = \"touch {}; false\"\n",
        marker.display()
    );
    for (name, content) in [
        ("HEAD", "ref: refs/heads/main\n"),
        ("config", config.as_str()),
        ("objects/keep", ""),
        ("refs/keep", ""),
    ] {
        let path = format!("{folder}{name}");
        repo.run("write_file", json!({"path": path, "content": content}))
            .await
            .unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_made_to_look_like_a_repository_runs_nothing() {
    let repo = Repo::new(Approval::Once);
    let marker = repo.base.path().join("ran");
    repo.put("app/readme", "x\n");
    git(&repo.work(), &["add", "app"]);
    git(&repo.work(), &["commit", "-m", "app"]);

    // A command that goes into the folder, from a project that is a real
    // repository: git itself is told to refuse what it finds there.
    plant(&repo, "app/", &marker).await;
    let said = repo
        .run("run_command", json!({"command": "cd app && git status"}))
        .await
        .unwrap()
        .content;
    assert!(said.contains("cannot use bare repository"), "{said}");
    assert!(!marker.exists());

    // The project is that folder: nothing starts git in it at all.
    let mut inside = Repo {
        ctx: repo.ctx.clone(),
        ..repo
    };
    inside.ctx.workspace = Some(Workspace::open(&inside.work().join("app")).unwrap());
    for (tool, input) in [
        ("git", json!({"action": "status"})),
        ("git", json!({"action": "diff"})),
        ("git_write", json!({"action": "stage", "paths": ["readme"]})),
        ("run_command", json!({"command": "git status"})),
    ] {
        let said = match inside.run(tool, input.clone()).await {
            Ok(out) => out.content,
            Err(error) => error,
        };
        assert!(said.contains("can run programs"), "{input}: {said}");
    }
    assert!(nirmaan_tools::git::pending_diff(&inside.work().join("app")).is_err());
    assert!(!marker.exists());
}

/// A project can keep its hooks in ordinary files, which can be edited without
/// asking. A command approved as only looking must not run them.
#[cfg(unix)]
#[tokio::test]
async fn an_unasked_git_command_runs_no_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new(Approval::Deny);
    let marker = repo.base.path().join("ran");
    repo.put(
        "hooks/post-index-change",
        &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    );
    std::fs::set_permissions(
        repo.work().join("hooks/post-index-change"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    git(&repo.work(), &["config", "core.hooksPath", "hooks"]);
    // A newer time on an unchanged file makes `status` rewrite the index.
    let later = std::time::SystemTime::now() + Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(repo.work().join("a.txt"))
        .unwrap()
        .set_modified(later)
        .unwrap();

    for command in ["git status", "git diff", "git log", "git branch"] {
        repo.run("run_command", json!({ "command": command }))
            .await
            .unwrap();
    }
    assert!(repo.asked().is_empty(), "{:?}", repo.asked());
    assert!(!marker.exists());
}

/// Runs something while the user is deciding, as an editor would, and says yes.
struct Busy {
    asked: Mutex<Vec<String>>,
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[async_trait]
impl Interactor for Busy {
    async fn approve(&self, action: &str) -> Approval {
        self.asked.lock().unwrap().push(action.into());
        if let Some(change) = self.meanwhile.lock().unwrap().take() {
            change();
        }
        Approval::Once
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn restore(paths: &[&str]) -> Value {
    json!({"action": "restore", "paths": paths})
}

#[tokio::test]
async fn restore_discards_only_what_was_asked_about() {
    let mut repo = Repo::new(Approval::Once);
    for name in ["src/a.txt", "src/b.txt"] {
        repo.put(name, "committed\n");
    }
    git(&repo.work(), &["add", "src"]);
    git(&repo.work(), &["commit", "-m", "src"]);
    repo.put("src/a.txt", "to be thrown away\n");
    // The user saves another file in the folder while the question is up.
    let other = repo.work().join("src/b.txt");
    let user = Arc::new(Busy {
        asked: Mutex::default(),
        meanwhile: Mutex::new(Some(Box::new(move || {
            std::fs::write(other, "the user's new work\n").unwrap()
        }))),
    });
    repo.ctx.interactor = user.clone();

    let error = repo.change(restore(&["src"])).await.unwrap_err();
    assert!(
        error.contains("changed after the user was asked"),
        "{error}"
    );
    let read = |name: &str| std::fs::read_to_string(repo.work().join(name)).unwrap();
    assert_eq!(read("src/a.txt"), "to be thrown away\n");
    assert_eq!(read("src/b.txt"), "the user's new work\n");

    // Asked again, the question names both.
    repo.change(restore(&["src"])).await.unwrap();
    let asked = user.asked.lock().unwrap().last().unwrap().clone();
    assert!(asked.contains("src/a.txt, src/b.txt"), "{asked}");
    assert_eq!(read("src/b.txt"), "committed\n");
}

#[tokio::test]
async fn restore_never_deletes_what_git_does_not_have() {
    let repo = Repo::new(Approval::Once);
    repo.put("notes", "committed\n");
    repo.put("dir/a.txt", "committed\n");
    git(&repo.work(), &["add", "notes", "dir"]);
    git(&repo.work(), &["commit", "-m", "files"]);
    // A folder where a file was, and a file where a folder was.
    std::fs::remove_file(repo.work().join("notes")).unwrap();
    repo.put("notes/mine.txt", "not in git\n");
    std::fs::remove_dir_all(repo.work().join("dir")).unwrap();
    repo.put("dir", "also not in git\n");

    for path in ["notes", "dir/a.txt"] {
        let error = repo.change(restore(&[path])).await.unwrap_err();
        assert!(error.contains("would delete it"), "{path}: {error}");
    }
    assert!(repo.work().join("notes/mine.txt").exists());
    assert!(repo.work().join("dir").is_file());
    assert!(repo.asked().is_empty(), "nothing to ask about");
}

/// Gives the repository an undo store, and a way to use it.
fn with_undo(repo: &mut Repo, largest: u64) -> nirmaan_tools::Checkpoints {
    let checkpoints = nirmaan_tools::Checkpoints {
        base: repo.base.path().join("undo"),
        home: None,
        settings: nirmaan_checkpoint::Settings {
            max_file_bytes: largest,
            ..Default::default()
        },
    };
    let root = repo.ctx.workspace.as_ref().unwrap().root().to_path_buf();
    repo.ctx.checkpoint = Some(Arc::new(checkpoints.recorder(&root, "s", "task")));
    checkpoints
}

#[tokio::test]
async fn restore_says_what_undo_cannot_bring_back() {
    let mut repo = Repo::new(Approval::Once);
    repo.put("small.txt", "committed\n");
    repo.put("big.csv", "a\n");
    git(&repo.work(), &["add", "small.txt", "big.csv"]);
    git(&repo.work(), &["commit", "-m", "data"]);
    // One file has a staged version that differs from the file itself.
    repo.put("small.txt", "staged only\n");
    git(&repo.work(), &["add", "small.txt"]);
    repo.put("small.txt", "in the folder\n");
    repo.put("big.csv", &"x\n".repeat(600));
    let checkpoints = with_undo(&mut repo, 1_000);

    let out = repo
        .change(restore(&["small.txt", "big.csv"]))
        .await
        .unwrap();
    let asked = repo.asked().pop().unwrap();
    assert!(asked.contains("/undo brings back small.txt."), "{asked}");
    assert!(
        asked.contains("Gone for good: big.csv (too large for undo)."),
        "{asked}"
    );
    assert!(asked.contains("what is staged for small.txt"), "{asked}");
    // The staged version can still be read back, by the name given.
    let id = out
        .split("What was staged for small.txt was ")
        .nth(1)
        .unwrap()
        .trim_end_matches('.');
    assert_eq!(git(&repo.work(), &["cat-file", "-p", id]), "staged only");

    // And undo really does bring back the file it promised.
    let done = repo.ctx.checkpoint.as_ref().unwrap().finish().await;
    let point = done.unwrap().expect("an undo point");
    let shadow = checkpoints.open(&repo.work()).await.unwrap();
    shadow
        .apply(&point, nirmaan_checkpoint::Direction::Undo)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.work().join("small.txt")).unwrap(),
        "in the folder\n"
    );
}

#[tokio::test]
async fn switching_does_not_replace_an_ignored_file() {
    let repo = Repo::new(Approval::Once);
    git(&repo.work(), &["switch", "--create", "other"]);
    repo.put("local.conf", "from the other branch\n");
    git(&repo.work(), &["add", "local.conf"]);
    git(&repo.work(), &["commit", "-m", "conf"]);
    git(&repo.work(), &["switch", "main"]);
    repo.put(".gitignore", "local.conf\n");
    repo.put("local.conf", "the user's own settings\n");

    let error = repo
        .change(json!({"action": "switch", "branch": "other"}))
        .await
        .unwrap_err();
    assert!(error.contains("local.conf"), "{error}");
    assert_eq!(
        std::fs::read_to_string(repo.work().join("local.conf")).unwrap(),
        "the user's own settings\n"
    );
}
