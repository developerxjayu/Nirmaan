//! Whole runs that save an undo point.

mod common;

use common::*;
use nirmaan_agent::{note_undo, Checkpoints, Direction, Kind};
use nirmaan_core::Event;
use serde_json::json;

/// A project with a file in it, and undo points kept outside it.
fn setup() -> (Setup, tempfile::TempDir) {
    let mut setup = Setup::new();
    let base = tempfile::tempdir().unwrap();
    setup.checkpoints = Some(Checkpoints {
        base: base.path().join("checkpoints"),
        home: None,
        settings: Default::default(),
    });
    std::fs::write(setup.root().join("notes.txt"), "old\n").unwrap();
    // The test's own database lives in the project; keep it out.
    std::fs::write(setup.root().join(".gitignore"), "state/\n").unwrap();
    (setup, base)
}

fn read(setup: &Setup, path: &str) -> Option<String> {
    std::fs::read_to_string(setup.root().join(path)).ok()
}

fn saved(events: &[Event]) -> Option<usize> {
    events.iter().find_map(|e| match e {
        Event::Checkpoint { files } => Some(*files),
        _ => None,
    })
}

/// Writes `generated.txt` from a shell, in either system's words.
const GENERATE: &str = "echo made > generated.txt";

async fn undo(setup: &Setup) -> Vec<String> {
    let store = setup.checkpoints.as_ref().unwrap();
    let shadow = store.open(setup.root()).await.unwrap();
    let checkpoint = shadow.next(Direction::Undo).await.unwrap().unwrap();
    let report = shadow.apply(&checkpoint, Direction::Undo).await.unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    report.done.into_iter().map(|c| c.path).collect()
}

#[tokio::test]
async fn edits_and_command_output_are_undone_together() {
    let (setup, _base) = setup();
    let run = setup
        .run(
            "change the notes and generate a file",
            script(vec![
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "new.md", "content": "hello\n"}),
                )),
                Ok(call("c", "run_command", json!({"command": GENERATE}))),
                Ok(say("Done.")),
            ]),
        )
        .await;
    assert_eq!(saved(&run.events), Some(2), "{:?}", run.events);
    // A command's changes are reported even though no tool announced them.
    assert!(
        run.summary()
            .contains("Commands also changed: generated.txt."),
        "{}",
        run.summary()
    );

    let mut done = undo(&setup).await;
    done.sort();
    assert_eq!(done, ["generated.txt", "new.md"]);
    assert_eq!(read(&setup, "new.md"), None);
    assert_eq!(read(&setup, "generated.txt"), None);
    assert_eq!(read(&setup, "notes.txt").as_deref(), Some("old\n"));
}

#[tokio::test]
async fn a_task_changing_files_only_by_command_says_so() {
    let (setup, _base) = setup();
    let run = setup
        .run(
            "generate",
            script(vec![
                Ok(call("c", "run_command", json!({"command": GENERATE}))),
                Ok(say("Done.")),
            ]),
        )
        .await;
    assert!(
        run.summary()
            .contains("Files changed by commands: generated.txt."),
        "{}",
        run.summary()
    );
}

#[tokio::test]
async fn a_workers_changes_are_part_of_the_undo_point() {
    let (setup, _base) = setup();
    let run = setup
        .run(
            "delegate it",
            script(vec![
                Ok(call(
                    "d",
                    "delegate",
                    json!({"role": "worker", "task": "Rewrite the notes"}),
                )),
                Ok(call("r", "read_file", json!({"path": "notes.txt"}))),
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "notes.txt", "content": "new\n"}),
                )),
                Ok(say("Rewrote them.")),
                Ok(say("Done.")),
            ]),
        )
        .await;
    assert_eq!(saved(&run.events), Some(1), "{:?}", run.events);
    assert!(!run.summary().contains("Commands"), "{}", run.summary());
    assert_eq!(undo(&setup).await, ["notes.txt"]);
    assert_eq!(read(&setup, "notes.txt").as_deref(), Some("old\n"));
}

#[tokio::test]
async fn a_task_that_only_reads_saves_nothing() {
    let (setup, base) = setup();
    let run = setup
        .run(
            "look",
            script(vec![
                Ok(call("r", "read_file", json!({"path": "notes.txt"}))),
                Ok(say("It says old.")),
            ]),
        )
        .await;
    assert_eq!(saved(&run.events), None);
    assert!(!base.path().join("checkpoints").exists());
}

#[tokio::test]
async fn the_model_is_told_about_an_undo() {
    let (setup, _base) = setup();
    setup
        .run(
            "write",
            script(vec![
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "new.md", "content": "x\n"}),
                )),
                Ok(say("Done.")),
            ]),
        )
        .await;
    let store = setup.checkpoints.as_ref().unwrap();
    let shadow = store.open(setup.root()).await.unwrap();
    let checkpoint = shadow.next(Direction::Undo).await.unwrap().unwrap();
    assert_eq!(checkpoint.files[0].kind, Kind::Added);
    assert_eq!(checkpoint.session, setup.session);
    let files = undo(&setup).await;
    note_undo(&setup.store, &setup.session, Direction::Undo, &files).unwrap();

    let next = setup
        .run("what now?", script(vec![Ok(say("Noted."))]))
        .await;
    let sent = format!("{:?}", next.script.seen.lock().unwrap()[0].1);
    assert!(sent.contains("The user undid an earlier task"), "{sent}");
    assert!(sent.contains("new.md"), "{sent}");
    assert_paired(&next.script);
}

#[tokio::test]
async fn a_patch_that_renames_and_adds_files_is_undone_whole() {
    let (setup, _base) = setup();
    let patch = "*** Begin Patch\n*** Update File: notes.txt\n*** Move to: docs/notes.md\n\
                 -old\n+new\n*** Add File: extra.txt\n+more\n*** End Patch";
    let run = setup
        .run(
            "move the notes",
            script(vec![
                Ok(call("p", "apply_patch", json!({"patch": patch}))),
                Ok(say("Moved.")),
            ]),
        )
        .await;
    assert_eq!(read(&setup, "docs/notes.md").as_deref(), Some("new\n"));
    assert_eq!(read(&setup, "notes.txt"), None);
    let shown: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::FileChanged { path, kind, .. } => Some(format!("{kind} {path}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        shown,
        ["renamed notes.txt → docs/notes.md", "created extra.txt"]
    );
    // The old name is the tool's doing, not a command's.
    assert!(!run.summary().contains("Commands"), "{}", run.summary());

    let mut done = undo(&setup).await;
    done.sort();
    assert_eq!(done, ["docs/notes.md", "extra.txt", "notes.txt"]);
    assert_eq!(read(&setup, "notes.txt").as_deref(), Some("old\n"));
    assert_eq!(read(&setup, "docs/notes.md"), None);
    assert_eq!(read(&setup, "extra.txt"), None);
}
