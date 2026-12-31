use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::{Approval, Interactor, Mode, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_tools::{CancellationToken, Registry, ToolContext, ToolOutput};
use serde_json::{json, Value};

/// Records what was asked and always answers the same.
struct User(Approval, AtomicUsize, Mutex<Vec<String>>);

#[async_trait]
impl Interactor for User {
    async fn approve(&self, action: &str) -> Approval {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.2.lock().unwrap().push(action.into());
        self.0
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

struct Project {
    dir: tempfile::TempDir,
    ctx: ToolContext,
    user: Arc<User>,
    tools: Registry,
}

impl Project {
    fn new(files: &[(&str, &str)], answer: Approval) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let user = Arc::new(User(answer, AtomicUsize::new(0), Mutex::default()));
        let ctx = ToolContext {
            processes: Default::default(),
            workspace: Some(Workspace::open(dir.path()).unwrap()),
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
            dir,
            ctx,
            user,
            tools: Registry::builtin(),
        }
    }

    async fn run(&self, tool: &str, input: Value) -> Result<ToolOutput, String> {
        self.tools
            .execute(tool, input, &self.ctx)
            .await
            .map_err(|e| e.to_string())
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(name)).ok()
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[tokio::test]
async fn several_edits_apply_together_or_not_at_all() {
    let p = Project::new(&[("a.py", "x = 1\ny = 2\nz = 3\n")], Approval::Deny);
    let bad = json!({"path": "a.py", "edits": [
        {"old": "x = 1", "new": "x = 10"},
        {"old": "q = 9", "new": "q = 0"},
    ]});
    let error = p.run("edit_file", bad).await.unwrap_err();
    assert!(error.contains("change 2 of 2"), "{error}");
    assert!(error.contains("Nothing in a.py was changed"), "{error}");
    assert_eq!(p.read("a.py").unwrap(), "x = 1\ny = 2\nz = 3\n");

    // The second edit sees the result of the first.
    let good = json!({"path": "a.py", "edits": [
        {"old": "x = 1", "new": "x = 10"},
        {"old": "x = 10\ny = 2", "new": "x = 10\ny = 20"},
    ]});
    let out = p.run("edit_file", good).await.unwrap();
    assert_eq!(out.content, "edited a.py (2 replacement(s))");
    assert_eq!(out.changes.len(), 1);
    assert_eq!(p.read("a.py").unwrap(), "x = 10\ny = 20\nz = 3\n");
}

#[tokio::test]
async fn edit_failures_say_what_to_send_next() {
    let p = Project::new(&[("a.go", "func f() {\n\treturn 1\n}\n")], Approval::Deny);
    let fail = |input| async { p.run("edit_file", input).await.unwrap_err() };

    let near = fail(json!({"path": "a.go", "old": "func f() {\n\treturn 2", "new": "x"})).await;
    assert!(
        near.contains("starts at line 1") && near.contains("tabs"),
        "{near}"
    );

    let done =
        fail(json!({"path": "a.go", "old": "return 0 // zero", "new": "\treturn 1\n}"})).await;
    assert!(done.contains("already contains `new`"), "{done}");

    let neither = fail(json!({"path": "a.go", "old": "x"})).await;
    assert!(neither.contains("either"), "{neither}");
}

#[tokio::test]
async fn a_loose_match_is_reported_with_the_result() {
    let p = Project::new(&[("a.py", "def f():\n    a()\n    b()\n")], Approval::Deny);
    let out = p
        .run(
            "edit_file",
            json!({"path": "a.py", "old_string": "a()\nb()", "new_string": "a()\nc()"}),
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("indentation differed"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("    a()\n    c()\n"),
        "{}",
        out.content
    );
    assert_eq!(p.read("a.py").unwrap(), "def f():\n    a()\n    c()\n");
}

const PATCH: &str = "*** Begin Patch
*** Update File: src/a.rs
*** Move to: src/b.rs
-fn old() {}
+fn new() {}
*** Add File: notes/n.txt
+hello
*** Delete File: gone.txt
*** Update File: keep.txt
-one
+two
*** End Patch";

fn fixture() -> [(&'static str, &'static str); 3] {
    [
        ("src/a.rs", "fn old() {}\n"),
        ("gone.txt", "bye\n"),
        ("keep.txt", "one\n"),
    ]
}

#[tokio::test]
async fn a_patch_changes_creates_renames_and_deletes() {
    let p = Project::new(&fixture(), Approval::Once);
    let out = p.run("apply_patch", json!({"patch": PATCH})).await.unwrap();
    assert_eq!(p.read("src/b.rs").unwrap(), "fn new() {}\n");
    assert_eq!(p.read("src/a.rs"), None);
    assert_eq!(p.read("notes/n.txt").unwrap(), "hello\n");
    assert_eq!(p.read("gone.txt"), None);
    assert_eq!(p.read("keep.txt").unwrap(), "two\n");
    let kinds: Vec<_> = out
        .changes
        .iter()
        .map(|c| (c.path.as_str(), c.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("src/b.rs", "renamed"),
            ("notes/n.txt", "created"),
            ("gone.txt", "deleted"),
            ("keep.txt", "modified"),
        ]
    );
    assert_eq!(out.changes[0].from.as_deref(), Some("src/a.rs"));
    assert!(
        out.content.contains("renamed src/a.rs to src/b.rs"),
        "{}",
        out.content
    );
    // Only the deletion needed the user.
    let asked = p.user.2.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].starts_with("Delete "), "{asked:?}");
}

#[tokio::test]
async fn a_patch_that_fails_anywhere_changes_nothing() {
    let p = Project::new(&fixture(), Approval::Once);
    let broken = PATCH.replace("-one", "-three");
    let error = p
        .run("apply_patch", json!({"patch": broken}))
        .await
        .unwrap_err();
    assert!(error.contains("keep.txt"), "{error}");
    for (name, content) in fixture() {
        assert_eq!(p.read(name).as_deref(), Some(content), "{name}");
    }
    assert!(!p.path().join("notes").exists());

    let over = "*** Begin Patch\n*** Add File: keep.txt\n+x\n*** End Patch";
    let error = p
        .run("apply_patch", json!({"patch": over}))
        .await
        .unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    let onto = "*** Begin Patch\n*** Update File: gone.txt\n*** Move to: keep.txt\n*** End Patch";
    let error = p
        .run("apply_patch", json!({"patch": onto}))
        .await
        .unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(p.read("keep.txt").unwrap(), "one\n");
}

#[tokio::test]
async fn a_patch_respects_what_changed_on_disk_and_what_was_declined() {
    let p = Project::new(&fixture(), Approval::Deny);
    p.run("read_file", json!({"path": "keep.txt"}))
        .await
        .unwrap();
    std::fs::write(p.path().join("keep.txt"), "one\nby the user\n").unwrap();
    let edit = "*** Begin Patch\n*** Update File: keep.txt\n-one\n+two\n*** End Patch";
    let error = p
        .run("apply_patch", json!({"patch": edit}))
        .await
        .unwrap_err();
    assert!(error.contains("changed on disk"), "{error}");
    // Declining the deletion stops the whole patch.
    let error = p
        .run("apply_patch", json!({"patch": PATCH}))
        .await
        .unwrap_err();
    assert!(error.contains("declined"), "{error}");
    assert_eq!(p.read("src/a.rs").unwrap(), "fn old() {}\n");
}

#[cfg(unix)]
#[tokio::test]
async fn renaming_keeps_permissions_and_links_are_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new(&[("run.sh", "#!/bin/sh\n")], Approval::Once);
    let script = p.path().join("run.sh");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let rename = "*** Begin Patch\n*** Update File: run.sh\n*** Move to: go.sh\n*** End Patch";
    p.run("apply_patch", json!({"patch": rename}))
        .await
        .unwrap();
    let mode = std::fs::metadata(p.path().join("go.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);

    std::os::unix::fs::symlink("go.sh", p.path().join("link")).unwrap();
    for (tool, input) in [
        ("delete_file", json!({"path": "link"})),
        (
            "apply_patch",
            json!({"patch": "*** Begin Patch\n*** Delete File: link\n*** End Patch"}),
        ),
    ] {
        let error = p.run(tool, input).await.unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
    }
    assert!(p.path().join("go.sh").exists());
}

#[tokio::test]
async fn files_are_found_by_name_and_described() {
    let p = Project::new(
        &[
            ("src/main.rs", "fn main() {}\n"),
            ("src/util/text.rs", "fn main_helper() {}\n"),
            ("README.md", "main\n"),
            (".gitignore", "target/\n"),
            ("target/x.rs", "main\n"),
            (".env", "KEY=main\n"),
        ],
        Approval::Deny,
    );
    let found = |input| async { p.run("search_files", input).await.unwrap().content };
    let slashes = |text: String| text.replace('\\', "/");

    assert_eq!(
        slashes(found(json!({"name": "*.rs"})).await),
        "src/main.rs\nsrc/util/text.rs"
    );
    assert_eq!(
        slashes(found(json!({"name": "src/*.rs"})).await),
        "src/main.rs"
    );
    let both = slashes(found(json!({"pattern": "main", "name": "**/*.rs"})).await);
    assert_eq!(both.lines().count(), 2, "{both}");
    assert!(p.run("search_files", json!({})).await.is_err());

    let about = p
        .run("list_dir", json!({"path": "src/main.rs"}))
        .await
        .unwrap();
    assert!(
        about.content.contains("13 bytes, 1 lines, changed "),
        "{}",
        about.content
    );
}
