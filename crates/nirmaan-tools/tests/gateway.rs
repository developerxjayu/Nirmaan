use std::collections::HashSet;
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
        workspace: Some(Workspace::open(dir).unwrap()),
        mode,
        profile: Profile::Balanced,
        interactor: user.clone(),
        cancel: CancellationToken::new(),
        command_timeout: Duration::from_secs(30),
        secret_envs: vec![],
        approvals: Arc::new(std::sync::Mutex::new(HashSet::new())),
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
