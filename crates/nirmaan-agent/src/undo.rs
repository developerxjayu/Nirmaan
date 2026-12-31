//! Undo points: how they are set up, and telling the model when one is used.

use std::time::{SystemTime, UNIX_EPOCH};

use nirmaan_checkpoint::{Checkpoint, Checkpoints, Direction, Kind, Plan, Report, Settings};
use nirmaan_core::config::{checkpoints_path, home_dir, Config};
use nirmaan_core::Message;
use nirmaan_store::Store;

use crate::context::HARNESS;

/// Undo as the configuration asks for it, or `None` when it is turned off.
pub fn checkpoints(config: &Config) -> Option<Checkpoints> {
    let settings = &config.checkpoints;
    settings.enabled.then(|| Checkpoints {
        base: checkpoints_path(),
        home: home_dir(),
        settings: Settings {
            max_file_bytes: settings.max_file_mb.saturating_mul(1024 * 1024),
            keep: settings.keep,
            ..Settings::default()
        },
    })
}

/// Whether undo works here, for `/doctor`.
pub fn undo_status(config: &Config) -> String {
    if !config.checkpoints.enabled {
        return "off in settings".into();
    }
    let git = std::process::Command::new("git").arg("--version").output();
    match git {
        Ok(out) if out.status.success() => {
            format!("on ({})", String::from_utf8_lossy(&out.stdout).trim())
        }
        _ => "off: git is not installed".into(),
    }
}

/// Tell the conversation that changes were taken back or put back, so the
/// model does not go on believing what it remembers.
pub fn note_undo(
    store: &Store,
    session: &str,
    direction: Direction,
    files: &[String],
) -> anyhow::Result<()> {
    let files = files.join(", ");
    let what = match direction {
        Direction::Undo => format!(
            "The user undid an earlier task's changes. These files are back to how they were \
             before it: {files}."
        ),
        Direction::Redo => {
            format!("The user restored changes they had undone, in these files: {files}.")
        }
    };
    let text = format!("{HARNESS} {what} Read a file again before relying on what you saw in it.");
    store.append_message(session, &Message::user(text))?;
    Ok(())
}

/// Files named before the rest are only counted.
const LISTED: usize = 12;

fn ago(then: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match now.saturating_sub(then) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn section(text: &mut String, heading: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    text.push('\n');
    if !heading.is_empty() {
        text.push('\n');
        text.push_str(heading);
    }
    for line in lines.iter().take(LISTED) {
        text.push_str("\n  ");
        text.push_str(line);
    }
    if lines.len() > LISTED {
        text.push_str(&format!("\n  … and {} more", lines.len() - LISTED));
    }
}

/// Why each file that is being left alone is left alone.
fn left_alone(kept: &[String], mixed: &[String]) -> Vec<String> {
    let since = kept.iter().map(|f| format!("{f}: changed since the task"));
    let during = mixed
        .iter()
        .map(|f| format!("{f}: also edited by someone else during the task"));
    since.chain(during).collect()
}

/// What an undo or redo would do, for the user to decide on. The first line is
/// the question.
pub fn describe_plan(direction: Direction, checkpoint: &Checkpoint, plan: &Plan) -> String {
    let what = match direction {
        Direction::Undo => "Undo",
        Direction::Redo => "Redo",
    };
    let mut text = format!("{what} “{}” ({})?", checkpoint.prompt, ago(checkpoint.time));
    let changes: Vec<String> = plan
        .changes
        .iter()
        .map(|change| {
            let verb = match (direction, change.kind) {
                (_, Kind::Deleted) => "remove",
                (Direction::Undo, Kind::Added) => "recreate",
                (Direction::Undo, Kind::Modified) => "restore",
                (Direction::Redo, Kind::Added) => "create",
                (Direction::Redo, Kind::Modified) => "change",
            };
            format!("{verb:<9}{}", change.path)
        })
        .collect();
    if changes.is_empty() {
        text.push_str("\n\nThere is nothing it can change now.");
    }
    section(&mut text, "", &changes);
    section(
        &mut text,
        "Left as they are:",
        &left_alone(&plan.kept, &plan.mixed),
    );
    section(&mut text, "Not covered:", &checkpoint.uncovered);
    text
}

/// What an undo or redo did.
pub fn describe_report(direction: Direction, checkpoint: &Checkpoint, report: &Report) -> String {
    let (done, verb) = match direction {
        Direction::Undo => ("Undid", "restored"),
        Direction::Redo => ("Redid", "changed"),
    };
    let count = match report.done.len() {
        1 => "1 file".into(),
        n => format!("{n} files"),
    };
    let mut text = format!("{done} “{}”: {count} {verb}.", checkpoint.prompt);
    section(
        &mut text,
        "Left as they are:",
        &left_alone(&report.kept, &report.mixed),
    );
    section(&mut text, "Could not be changed:", &report.failed);
    text
}
