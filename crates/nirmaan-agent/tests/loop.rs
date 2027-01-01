//! Whole agent runs with a scripted model and real tools.

mod common;

use std::sync::Mutex;
use std::time::Duration;

use common::*;
use nirmaan_core::{Block, Event, Mode, Outcome};
use nirmaan_providers::ProviderError;
use serde_json::json;

#[tokio::test]
async fn writes_files_and_reports_them_as_unverified() {
    let setup = Setup::new();
    let run = setup
        .run(
            "make a page",
            script(vec![Ok(call(
                "1",
                "write_file",
                json!({"path": "index.html", "content": "<h1>Hi</h1>"}),
            ))]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    assert!(setup.root().join("index.html").exists());
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::FileChanged { .. })));
    assert!(run.summary().contains("unverified"), "{}", run.summary());
}

#[tokio::test]
async fn a_command_after_the_change_counts_as_the_check() {
    let setup = Setup::new();
    let run = setup
        .run(
            "make and check",
            script(vec![
                Ok(call(
                    "1",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call("2", "run_command", json!({"command": SUCCEEDS}))),
            ]),
        )
        .await;
    assert!(
        run.summary().contains(&format!("`{SUCCEEDS}` exited 0")),
        "{}",
        run.summary()
    );
}

#[tokio::test]
async fn looking_at_files_does_not_count_as_checking_them() {
    let setup = Setup::new();
    let run = setup
        .run(
            "make and look",
            script(vec![
                Ok(call(
                    "1",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call("2", "run_command", json!({"command": "echo ok"}))),
            ]),
        )
        .await;
    assert!(run.summary().contains("unverified"), "{}", run.summary());
}

#[tokio::test]
async fn chat_mode_refuses_writes() {
    let mut setup = Setup::new();
    setup.mode = Mode::Chat;
    let run = setup
        .run(
            "change it",
            script(vec![Ok(call(
                "1",
                "write_file",
                json!({"path": "a", "content": "x"}),
            ))]),
        )
        .await;
    assert!(!setup.root().join("a").exists());
    assert!(run.events.iter().any(
        |e| matches!(e, Event::ToolFinished { ok: false, output, .. } if output.contains("read-only"))
    ));
}

#[tokio::test]
async fn errors_are_fed_back_so_the_model_can_recover() {
    let setup = Setup::new();
    let run = setup
        .run(
            "fix",
            script(vec![
                Ok(call("1", "read_file", json!({"path": "missing"}))),
                Ok(call(
                    "2",
                    "write_file",
                    json!({"path": "missing", "content": "now"}),
                )),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    let seen = run.script.seen.lock().unwrap();
    assert!(matches!(
        seen[1].1.last().unwrap().blocks[0],
        Block::ToolResult { is_error: true, .. }
    ));
}

#[tokio::test]
async fn repeating_the_same_failure_stops_as_stalled() {
    let setup = Setup::new();
    let endless = Script {
        then: Some(call("1", "read_file", json!({"path": "missing"}))),
        ..Default::default()
    };
    let run = setup.run("loop", endless).await;
    assert_eq!(run.outcome, Outcome::Stalled);
    assert_eq!(run.script.seen.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn transient_errors_retry_and_auth_errors_do_not() {
    let setup = Setup::new();
    let run = setup
        .run(
            "hi",
            script(vec![Err(ProviderError::Server("busy".into()))]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Retry { attempt: 1, .. })));

    let run = setup
        .run("hi", script(vec![Err(ProviderError::Auth("no".into()))]))
        .await;
    assert_eq!(run.outcome, Outcome::Failed);
    assert_eq!(run.script.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelling_stops_the_command_and_keeps_history_valid() {
    let setup = Setup::new();
    let mut both = call("1", "run_command", json!({"command": SLEEPS}));
    both.extend(call(
        "2",
        "write_file",
        json!({"path": "never", "content": ""}),
    ));
    let cancel = setup.cancel.clone();
    let queue = setup.follow_ups.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        queue.lock().unwrap().push_back("then deploy".into());
        cancel.cancel();
    });
    let run = setup.run("wait", script(vec![Ok(both)])).await;
    assert_eq!(run.outcome, Outcome::Cancelled);
    // A message queued during an interrupted run is not silently used up.
    assert_eq!(setup.follow_ups.lock().unwrap().len(), 1);
    assert!(!setup.root().join("never").exists());
    let saved = setup.store.messages(&setup.session).unwrap();
    assert_eq!(saved.last().unwrap().blocks.len(), 2);
}

#[tokio::test]
async fn follow_ups_join_the_running_task() {
    let setup = Setup::new();
    setup
        .follow_ups
        .lock()
        .unwrap()
        .push_back("use a dark theme".into());
    let run = setup.run("site", script(vec![])).await;
    let seen = run.script.seen.lock().unwrap();
    assert_eq!(
        seen.last().unwrap().1.last().unwrap().text(),
        "use a dark theme"
    );
}

#[tokio::test]
async fn step_limit_applies() {
    let mut setup = Setup::new();
    setup.limits.max_steps = 2;
    let endless = Script {
        then: Some(call("1", "list_dir", json!({}))),
        ..Default::default()
    };
    assert_eq!(
        setup.run("go", endless).await.outcome,
        Outcome::LimitReached
    );
}

#[tokio::test]
async fn goal_mode_reviews_before_finishing() {
    let mut setup = Setup::new();
    setup.mode = Mode::Goal;
    let run = setup.run("goal", script(vec![])).await;
    let seen = run.script.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[1]
        .1
        .last()
        .unwrap()
        .text()
        .contains("success criterion"));
}

#[tokio::test]
async fn a_new_session_gets_the_project_notes() {
    let mut setup = Setup::new();
    setup
        .run(
            "learn",
            script(vec![Ok(call(
                "1",
                "remember",
                json!({"note": "Uses plain CSS"}),
            ))]),
        )
        .await;
    setup.session = setup.store.create_session(None).unwrap();
    let run = setup.run("what next?", script(vec![])).await;
    assert!(run.script.seen.lock().unwrap()[0]
        .0
        .contains("Uses plain CSS"));
}

/// A setup small enough that reading `big` a few times overflows it.
fn crowded() -> Setup {
    let mut setup = Setup::new();
    setup.limits.context_tokens = 8_000;
    std::fs::write(setup.root().join("big"), "line of text\n".repeat(400)).unwrap();
    setup
}

fn read_big(n: u32) -> Step {
    Ok(call(
        &n.to_string(),
        "read_file",
        json!({"path": "big", "limit": 300 + n}),
    ))
}

#[tokio::test]
async fn long_conversations_are_compacted_without_orphaning_results() {
    let setup = crowded();
    let run = setup
        .run("read a lot", script((1..=8).map(read_big).collect()))
        .await;
    assert_eq!(run.outcome, Outcome::Completed);
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Compacted { after_tokens, before_tokens } if after_tokens < before_tokens)));
    assert_paired(&run.script);
    // Old output became stubs; the full history is still stored.
    let seen = run.script.seen.lock().unwrap();
    assert!(sent(&seen.last().unwrap().1).contains("[pruned] read_file big"));
    let stored = sent(&setup.store.messages(&setup.session).unwrap());
    assert!(!stored.contains("[pruned]"));
}

#[tokio::test]
async fn the_next_task_starts_from_the_saved_context() {
    let setup = crowded();
    // The user's text is long enough that stubs alone cannot make room.
    let first = format!("Audit the project. {}", "Be thorough. ".repeat(1_200));
    let run = setup
        .run(&first, script((1..=6).map(read_big).collect()))
        .await;
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Compacted { .. })));
    let again = setup.run("And now?", script(vec![])).await;
    let seen = again.script.seen.lock().unwrap();
    let (_, messages) = &seen[0];
    let request = sent(messages);
    assert!(
        request.contains("Earlier turns were compacted"),
        "{request}"
    );
    assert!(request.contains("SUMMARY OF EARLIER WORK"));
    assert!(request.contains("Audit the project."));
    assert!(request.contains("And now?"));
    // Summarised once, not again for the second task.
    assert_eq!(seen.len(), 1);
}

#[tokio::test]
async fn a_request_refused_as_too_long_is_shrunk_and_sent_again() {
    let mut setup = Setup::new();
    std::fs::write(setup.root().join("big"), "line of text\n".repeat(400)).unwrap();
    setup.limits.max_retries = 0;
    let run = setup
        .run(
            "look",
            script(vec![
                read_big(1),
                read_big(2),
                read_big(3),
                Err(ProviderError::ContextTooLong("too long".into())),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Compacted { .. })));
    assert_paired(&run.script);
}

#[tokio::test]
async fn a_summary_that_cannot_be_written_still_keeps_the_facts() {
    let setup = crowded();
    let mut steps = vec![Ok(call(
        "w",
        "write_file",
        json!({"path": "notes.txt", "content": "n"}),
    ))];
    steps.extend((1..=8).map(read_big));
    let first = format!("Keep notes. {}", "Carefully. ".repeat(1_200));
    let run = setup
        .run(
            &first,
            Script {
                no_summary: true,
                ..script(steps)
            },
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    let seen = run.script.seen.lock().unwrap();
    let last = sent(&seen.last().unwrap().1);
    assert!(last.contains("could not be generated"), "{last}");
    assert!(last.contains("notes.txt"));
    assert!(last.contains("Keep notes."));
}

#[tokio::test]
async fn usage_is_reported_after_each_reply() {
    let setup = Setup::new();
    let run = setup.run("hi", script(vec![])).await;
    assert!(run.events.iter().any(
        |e| matches!(e, Event::Usage { context_tokens, window: 120_000, .. } if *context_tokens > 100)
    ));
}

#[tokio::test]
async fn reads_asked_for_together_run_together_and_answer_in_order() {
    let setup = Setup::new();
    for name in ["a", "b", "c"] {
        std::fs::write(setup.root().join(name), format!("content {name}")).unwrap();
    }
    let mut together = Vec::new();
    for name in ["a", "b", "c"] {
        together.extend(call(name, "read_file", json!({"path": name})));
    }
    let run = setup.run("read", script(vec![Ok(together)])).await;
    // All three start before any of them finishes.
    let kinds: Vec<bool> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::ToolStarted { .. } => Some(true),
            Event::ToolFinished { .. } => Some(false),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, [true, true, true, false, false, false]);
    let seen = run.script.seen.lock().unwrap();
    let results: Vec<&str> = seen[1]
        .1
        .last()
        .unwrap()
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(results, ["content a", "content b", "content c"]);
}

#[tokio::test]
async fn an_empty_reply_is_retried_once_and_never_reported_as_success() {
    let setup = Setup::new();
    let once = setup.run("hi", script(vec![Ok(vec![])])).await;
    assert_eq!(once.outcome, Outcome::Completed);
    assert_eq!(once.script.seen.lock().unwrap().len(), 2);

    let twice = setup.run("hi", script(vec![Ok(vec![]), Ok(vec![])])).await;
    assert_eq!(twice.outcome, Outcome::Failed);
    assert!(twice.summary().contains("empty reply"));
}

#[tokio::test]
async fn the_step_limit_ends_with_a_report() {
    let mut setup = Setup::new();
    setup.limits.max_steps = 2;
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(call("1", "list_dir", json!({}))),
                Ok(call("2", "list_dir", json!({"path": "."}))),
                Ok(say("Done so far: looked around.")),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::LimitReached);
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Message { text } if text.starts_with("Done so far"))));
    assert_paired(&run.script);
}

#[tokio::test]
async fn unchecked_code_changes_in_a_project_are_questioned_once() {
    let setup = Setup::new();
    std::fs::write(setup.root().join("Makefile"), "test:\n").unwrap();
    let write = Ok(call(
        "1",
        "write_file",
        json!({"path": "main.c", "content": "int x;"}),
    ));
    let run = setup.run("change it", script(vec![write])).await;
    assert_eq!(run.outcome, Outcome::Completed);
    let seen = run.script.seen.lock().unwrap();
    // The write, the first "Done.", and one reply to the question.
    assert_eq!(seen.len(), 3);
    assert!(sent(&seen[2].1).contains("ran nothing to check them"));
}

#[tokio::test]
async fn open_plan_steps_are_questioned_once() {
    let setup = Setup::new();
    let plan = Ok(call(
        "1",
        "update_plan",
        json!({"steps": [{"title": "Write the tests", "status": "pending"}]}),
    ));
    let run = setup.run("do it", script(vec![plan])).await;
    let seen = run.script.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(sent(&seen[2].1).contains("unfinished steps: Write the tests"));
}

#[tokio::test]
async fn editing_back_and_forth_is_stopped() {
    let setup = Setup::new();
    std::fs::write(setup.root().join("a"), "one").unwrap();
    let steps = (0..20)
        .map(|n| {
            let (old, new) = if n % 2 == 0 {
                ("one", "two")
            } else {
                ("two", "one")
            };
            Ok(call(
                &n.to_string(),
                "edit_file",
                json!({"path": "a", "old": old, "new": new}),
            ))
        })
        .collect();
    let run = setup.run("flip", script(steps)).await;
    assert_eq!(run.outcome, Outcome::Stalled);
    assert!(outputs(&run.events).len() < 12);
}

#[tokio::test]
async fn unusable_calls_say_how_to_fix_them() {
    let setup = Setup::new();
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(call("1", "make_coffee", json!({}))),
                Ok(call(
                    "2",
                    "write_file",
                    json!({"_invalid_arguments": "{\"path\": \"a\", \"cont"}),
                )),
            ]),
        )
        .await;
    let outputs = outputs(&run.events);
    assert!(outputs[0].contains("Available: ") && outputs[0].contains("read_file"));
    assert!(outputs[1].contains("not valid JSON"));
}

#[tokio::test]
async fn a_background_server_verifies_nothing_and_a_crash_reaches_the_agent() {
    let mut setup = Setup::new();
    setup.limits.verify_changes = false;
    // The second command waits for the first to reach its end, so a slow
    // shell start cannot change the order of events.
    let (crash, wait) = if cfg!(windows) {
        (
            "Start-Sleep 4; New-Item done | Out-Null; exit 3",
            "while (-not (Test-Path done)) { Start-Sleep -Milliseconds 200 }; Start-Sleep 3",
        )
    } else {
        (
            "sleep 4; touch done; exit 3",
            "while [ ! -f done ]; do sleep 0.2; done; sleep 1",
        )
    };
    let run = setup
        .run(
            "serve it",
            script(vec![
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call(
                    "s",
                    "run_command",
                    json!({"command": crash, "background": true}),
                )),
                Ok(call("c", "run_command", json!({"command": wait}))),
            ]),
        )
        .await;
    let history = sent(&run.script.seen.lock().unwrap().last().unwrap().1);
    assert!(
        history.contains("[Nirmaan] Background process 1") && history.contains("code 3"),
        "{history}"
    );
    // `sleep` ran after the change, but starting the server is not a check.
    assert!(
        !run.summary().contains("exit 3` exited"),
        "{}",
        run.summary()
    );
}

#[tokio::test]
async fn a_new_task_knows_what_is_still_running() {
    let setup = Setup::new();
    let forever = json!({"command": SLEEPS, "background": true});
    let first = setup
        .run(
            "start it",
            script(vec![Ok(call("s", "run_command", forever))]),
        )
        .await;
    assert_eq!(first.outcome, Outcome::Completed, "{}", first.summary());
    let second = setup.run("what is running?", script(vec![])).await;
    let system = second.script.seen.lock().unwrap()[0].0.clone();
    assert!(
        system.contains("Background process 1 is running"),
        "{system}"
    );
    setup.processes.kill_all();
}

#[tokio::test]
async fn the_agent_is_told_what_was_already_changed() {
    let setup = Setup::new();
    let root = setup.root();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    };
    git(&["init", "--initial-branch=main"]);
    std::fs::write(root.join(".gitignore"), "state/\n").unwrap();
    std::fs::write(root.join("done.txt"), "one\n").unwrap();
    git(&["add", ".gitignore", "done.txt"]);
    git(&["commit", "-m", "first"]);
    std::fs::write(root.join("done.txt"), "edited by the user\n").unwrap();
    std::fs::write(root.join("draft.txt"), "new\n").unwrap();

    let run = setup.run("Look around.", Script::default()).await;
    let system = run.script.seen.lock().unwrap()[0].0.clone();
    assert!(
        system.contains("when this task began: done.txt, draft.txt."),
        "{system}"
    );
    assert!(system.contains("only when the user asks"));
}

#[tokio::test]
async fn the_report_says_what_was_committed() {
    let setup = Setup::new();
    let root = setup.root();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    };
    git(&["init", "--initial-branch=main"]);
    for (key, value) in [
        ("user.name", "T"),
        ("user.email", "t@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(&["config", key, value]);
    }
    std::fs::write(root.join("a.txt"), "one\n").unwrap();

    let commit = json!({"action": "commit", "paths": ["a.txt"], "message": "Add a"});
    let script = Script {
        steps: Mutex::new([Ok(call("1", "git_write", commit))].into()),
        ..Default::default()
    };
    let run = setup.run("Commit a.txt.", script).await;
    assert_eq!(run.summary(), "Committed \"Add a\".");
    // Asked first: a commit is made in the user's name.
    assert_eq!(*setup.user.0.lock().unwrap(), ["Commit a.txt\nAdd a"]);
}
