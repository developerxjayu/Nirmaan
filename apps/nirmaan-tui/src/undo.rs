//! `/undo`, `/redo` and `/diff`. The work runs in the background, as reading a
//! large project takes a moment.

use std::path::PathBuf;

use nirmaan_agent::{
    describe_plan, describe_report, note_undo, Checkpoint, Checkpoints, Direction, Report,
};

use crate::app::{App, Request};
use crate::commands::{Act, Menu};

fn word(direction: Direction) -> &'static str {
    match direction {
        Direction::Undo => "undo",
        Direction::Redo => "redo",
    }
}

/// The question to put to the user, or why there is none.
async fn preview(
    store: Checkpoints,
    root: PathBuf,
    direction: Direction,
) -> anyhow::Result<Request> {
    let shadow = store.open(&root).await?;
    let Some(checkpoint) = shadow.next(direction).await? else {
        return Ok(Request::Notice(format!("Nothing to {}.", word(direction))));
    };
    let plan = shadow.plan(&checkpoint, direction).await?;
    let yes = match (direction, plan.changes.len()) {
        (_, 0) => "Skip this one".into(),
        (Direction::Undo, 1) => "Undo 1 file".into(),
        (Direction::Undo, n) => format!("Undo {n} files"),
        (Direction::Redo, 1) => "Redo 1 file".into(),
        (Direction::Redo, n) => format!("Redo {n} files"),
    };
    let title = describe_plan(direction, &checkpoint, &plan);
    let act = Act::Restore(direction, checkpoint.id);
    Ok(Request::Menu(Box::new(Menu::confirm(title, &yes, act))))
}

async fn restore(
    store: Checkpoints,
    root: PathBuf,
    direction: Direction,
    id: String,
) -> anyhow::Result<(Checkpoint, Report)> {
    let shadow = store.open(&root).await?;
    let checkpoint = shadow
        .list()
        .await?
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| anyhow::anyhow!("that undo point is no longer there"))?;
    let report = shadow.apply(&checkpoint, direction).await?;
    Ok((checkpoint, report))
}

/// The title and unified diff of the latest task, or of all this session's.
async fn changes(
    store: Checkpoints,
    root: PathBuf,
    session: Option<String>,
) -> anyhow::Result<Request> {
    let shadow = store.open(&root).await?;
    let applied: Vec<Checkpoint> = shadow
        .list()
        .await?
        .into_iter()
        .filter(|c| !c.undone)
        .filter(|c| session.as_ref().is_none_or(|s| c.session == *s))
        .collect();
    let Some(latest) = applied.first() else {
        return Ok(Request::Notice("There are no changes to show.".into()));
    };
    let (title, text) = match (&session, applied.last()) {
        (Some(_), Some(first)) => (
            "Changes since this session's first".to_string(),
            shadow.diff_span(first, latest).await?,
        ),
        _ => (
            format!("What “{}” changed", latest.prompt),
            shadow.diff(latest).await?,
        ),
    };
    Ok(Request::Diff(title, text))
}

impl App {
    /// The undo history of this workspace, or a notice saying why there is none.
    fn history_of_changes(&mut self) -> Option<(Checkpoints, PathBuf)> {
        if self.running.is_some() || self.restoring {
            self.notice("Interrupt the current task first (Esc).");
            return None;
        }
        let Some(root) = self.workspace.as_ref().map(|w| w.root().to_path_buf()) else {
            self.notice("There is no workspace, so there is nothing to undo.");
            return None;
        };
        let Some(store) = self.checkpoints() else {
            self.notice("Undo is turned off ([checkpoints] enabled = false in the settings).");
            return None;
        };
        if !store.exists(&root) {
            self.notice("No task has changed files here yet.");
            return None;
        }
        Some((store, root))
    }

    /// Run `work` and hand its answer back to the interface.
    fn in_background(
        &self,
        work: impl std::future::Future<Output = anyhow::Result<Request>> + Send + 'static,
    ) {
        let requests = self.requests.clone();
        tokio::spawn(async move {
            let request = work
                .await
                .unwrap_or_else(|e| Request::Notice(format!("Undo history: {e}")));
            let _ = requests.send(request);
        });
    }

    pub(crate) fn preview_undo(&mut self, direction: Direction) {
        if let Some((store, root)) = self.history_of_changes() {
            self.in_background(preview(store, root, direction));
        }
    }

    pub(crate) fn restore_files(&mut self, direction: Direction, id: String) {
        let Some((store, root)) = self.history_of_changes() else {
            return;
        };
        self.restoring = true;
        let requests = self.requests.clone();
        tokio::spawn(async move {
            let done = restore(store, root, direction, id)
                .await
                .map_err(|e| e.to_string());
            let _ = requests.send(Request::Restored(direction, done.map(Box::new)));
        });
    }

    pub(crate) fn restored(
        &mut self,
        direction: Direction,
        done: Result<Box<(Checkpoint, Report)>, String>,
    ) {
        self.restoring = false;
        let (checkpoint, report) = match done {
            Ok(done) => *done,
            Err(error) => return self.notice(format!("Could not {}: {error}", word(direction))),
        };
        self.notice(describe_report(direction, &checkpoint, &report));
        if report.done.is_empty() {
            return;
        }
        if direction == Direction::Undo {
            self.notice("/redo puts the changes back.");
        }
        // Whoever remembers these files must be told they moved.
        let files: Vec<String> = report.done.into_iter().map(|c| c.path).collect();
        let mut sessions = vec![checkpoint.session];
        sessions.extend(self.current_session().map(String::from));
        sessions.dedup();
        for session in sessions {
            // A session that was deleted has nothing left to tell.
            if self.store.session(&session).ok().flatten().is_some() {
                let told = note_undo(&self.store, &session, direction, &files);
                self.report(told);
            }
        }
    }

    /// `/diff`, or `/diff session` for everything since this session began.
    pub(crate) fn show_diff(&mut self, which: &str) {
        let session = match which {
            "" => None,
            "session" => match self.current_session() {
                Some(session) => Some(session.to_string()),
                None => return self.notice("This session has not changed anything yet."),
            },
            _ => return self.notice("Use /diff, or /diff session."),
        };
        if let Some((store, root)) = self.history_of_changes() {
            self.in_background(changes(store, root, session));
        }
    }
}
