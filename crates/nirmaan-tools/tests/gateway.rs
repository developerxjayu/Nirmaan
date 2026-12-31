use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::{Approval, Interactor, Mode, Profile, Question};
use nirmaan_permissions::Workspace;
use nirmaan_tools::{CancellationToken, Registry, ToolContext, ToolError};
use serde_json::json;

struct Answers(Approval, AtomicUsize);

#[async_trait]
impl Interactor for Answers {
    async fn approve(&self, _: &str) -> Approval {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0
    }
    async fn ask(&self, _: Question) -> Option<Vec<String>> {
        None
    }
}

fn context(dir: &std::path::Path, mode: Mode, answer: Approval) -> (ToolContext, Arc<Answers>) {
    let user = Arc::new(Answers(answer, AtomicUsize::new(0)));
    let ctx = ToolContext {
        processes: Default::default(),
        workspace: Some(Workspace::open(dir).unwrap()),
        mode,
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
    (ctx, user)
}

#[tokio::test]
async fn chat_mode_cannot_write_and_build_mode_can() {
    let dir = tempfile::tempdir().unwrap();
    let tools = Registry::builtin();
    let input = json!({"path": "a.txt", "content": "hi\n"});

    let (chat, _) = context(dir.path(), Mode::Chat, Approval::Once);
    let denied = tools.execute("write_file", input.clone(), &chat).await;
    assert!(matches!(denied, Err(ToolError::Denied(_))));
    assert!(!dir.path().join("a.txt").exists());

    let (build, _) = context(dir.path(), Mode::Build, Approval::Deny);
    let out = tools.execute("write_file", input, &build).await.unwrap();
    assert_eq!(out.change.unwrap().kind, "created");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "hi\n"
    );
}

#[tokio::test]
async fn edit_requires_a_unique_match() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "x\nx\n").unwrap();
    let (ctx, _) = context(dir.path(), Mode::Build, Approval::Once);
    let tools = Registry::builtin();
    let ambiguous = json!({"path": "a", "old": "x", "new": "y"});
    assert!(tools.execute("edit_file", ambiguous, &ctx).await.is_err());
    let all = json!({"path": "a", "old": "x", "new": "y", "replace_all": true});
    tools.execute("edit_file", all, &ctx).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a")).unwrap(),
        "y\ny\n"
    );
}

#[tokio::test]
async fn declined_commands_do_not_run_and_session_grants_stick() {
    let dir = tempfile::tempdir().unwrap();
    let tools = Registry::builtin();
    let input = json!({"command": "echo made > made.txt"});

    let (no, _) = context(dir.path(), Mode::Build, Approval::Deny);
    assert!(tools
        .execute("run_command", input.clone(), &no)
        .await
        .is_err());
    assert!(!dir.path().join("made.txt").exists());

    let (yes, user) = context(dir.path(), Mode::Build, Approval::Session);
    for _ in 0..2 {
        let out = tools
            .execute("run_command", input.clone(), &yes)
            .await
            .unwrap();
        assert!(out.content.starts_with("exit code: 0"), "{}", out.content);
    }
    assert_eq!(user.1.load(Ordering::SeqCst), 1);
    assert!(dir.path().join("made.txt").exists());
}

#[tokio::test]
async fn commands_time_out_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let tools = Registry::builtin();
    let sleep = if cfg!(windows) {
        "Start-Sleep 30"
    } else {
        "sleep 30"
    };

    let (ctx, _) = context(dir.path(), Mode::Build, Approval::Once);
    let out = tools
        .execute(
            "run_command",
            json!({"command": sleep, "timeout_secs": 1}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.failed && out.content.starts_with("timed out"),
        "{}",
        out.content
    );

    let cancel = ctx.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    });
    let started = std::time::Instant::now();
    let result = tools
        .execute("run_command", json!({"command": sleep}), &ctx)
        .await;
    assert!(matches!(result, Err(ToolError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn search_skips_credential_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".env"), "TOKEN=needle").unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle").unwrap();
    let (ctx, _) = context(dir.path(), Mode::Chat, Approval::Deny);
    let out = Registry::builtin()
        .execute("search_files", json!({"pattern": "needle"}), &ctx)
        .await
        .unwrap();
    assert!(out.content.contains("a.txt") && !out.content.contains(".env"));
}

#[tokio::test]
async fn files_cannot_be_overwritten_without_having_seen_them() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "written by the user\n").unwrap();
    let tools = Registry::builtin();
    let (ctx, _) = context(dir.path(), Mode::Build, Approval::Once);
    let replace = json!({"path": "notes.txt", "content": "mine\n"});

    let refused = tools.execute("write_file", replace.clone(), &ctx).await;
    assert!(refused.unwrap_err().to_string().contains("not read it"));

    tools
        .execute("read_file", json!({"path": "notes.txt"}), &ctx)
        .await
        .unwrap();
    // The user edits it after the agent read it.
    std::fs::write(&file, "the user's newer text\n").unwrap();
    for (tool, input) in [
        ("write_file", replace.clone()),
        (
            "edit_file",
            json!({"path": "notes.txt", "old": "text", "new": "x"}),
        ),
        ("delete_file", json!({"path": "notes.txt"})),
    ] {
        let error = tools.execute(tool, input, &ctx).await.unwrap_err();
        assert!(
            error.to_string().contains("changed on disk"),
            "{tool}: {error}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "the user's newer text\n"
    );

    tools
        .execute("read_file", json!({"path": "notes.txt"}), &ctx)
        .await
        .unwrap();
    tools.execute("write_file", replace, &ctx).await.unwrap();
    // Its own write counts as having seen the file.
    tools
        .execute(
            "write_file",
            json!({"path": "notes.txt", "content": "again\n"}),
            &ctx,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn long_files_are_paged_and_a_page_is_not_enough_to_replace_them() {
    let dir = tempfile::tempdir().unwrap();
    let text: String = (1..=5_000).map(|n| format!("line {n}\n")).collect();
    std::fs::write(dir.path().join("long"), &text).unwrap();
    let tools = Registry::builtin();
    let (ctx, _) = context(dir.path(), Mode::Build, Approval::Once);

    let first = tools
        .execute("read_file", json!({"path": "long"}), &ctx)
        .await
        .unwrap()
        .content;
    assert!(
        first.starts_with("[Lines 1-2000 of 5000. Use offset=2001"),
        "{}",
        &first[..80]
    );
    let later = tools
        .execute("read_file", json!({"path": "long", "offset": 4_999}), &ctx)
        .await
        .unwrap()
        .content;
    assert_eq!(later, "[Lines 4999-5000 of 5000.]\nline 4999\nline 5000\n");

    let replace = json!({"path": "long", "content": "short"});
    let error = tools
        .execute("write_file", replace, &ctx)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("only part"), "{error}");
    let edit = json!({"path": "long", "old": "line 42\n", "new": "line forty-two\n"});
    tools.execute("edit_file", edit, &ctx).await.unwrap();
}

#[tokio::test]
async fn a_long_output_is_saved_and_can_be_read_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tools = Registry::builtin();
    let (mut ctx, user) = context(dir.path(), Mode::Build, Approval::Session);
    ctx.scratch = Some(state.path().join("outputs"));
    let print = if cfg!(windows) {
        "1..9000 | ForEach-Object { \"row $_\" }"
    } else {
        "i=1; while [ $i -le 9000 ]; do echo row $i; i=$((i+1)); done"
    };

    let out = tools
        .execute("run_command", json!({"command": print}), &ctx)
        .await
        .unwrap()
        .content;
    assert!(out.len() < 32_000 && out.contains("characters omitted"));
    let path = out
        .split("Full output saved to ")
        .nth(1)
        .and_then(|rest| rest.split(". Use search_files").next())
        .expect("a saved path");

    let found = tools
        .execute(
            "search_files",
            json!({"pattern": "^row 4500$", "path": path}),
            &ctx,
        )
        .await
        .unwrap()
        .content;
    assert!(found.contains("row 4500"), "{found}");
    // Only the command needed approval.
    assert_eq!(user.1.load(Ordering::SeqCst), 1);
}
