//! `/git`: what the repository looks like. Asked in the background, as git can
//! take a moment in a large project.

use nirmaan_tools::{git, github};

use crate::app::{App, Request};

impl App {
    /// `/git`, or `/git diff` for everything not committed.
    pub(crate) fn show_git(&mut self, which: &str) {
        let diff = match which {
            "" => false,
            "diff" => true,
            _ => return self.notice("Use /git, or /git diff."),
        };
        let Some(root) = self.workspace.as_ref().map(|w| w.root().to_path_buf()) else {
            return self.notice("There is no workspace; choose one with /workspace.");
        };
        let requests = self.requests.clone();
        tokio::task::spawn_blocking(move || {
            let answer = if diff {
                git::pending_diff(&root).map(|text| match text.is_empty() {
                    true => Request::Notice("Everything is committed.".into()),
                    false => Request::Diff("Not committed yet".into(), text),
                })
            } else {
                git::overview(&root).map(|text| {
                    Request::Notice(format!(
                        "{text}GitHub: {}\n/git diff shows what is not committed.",
                        github::status(Some(&root))
                    ))
                })
            };
            let _ = requests.send(answer.unwrap_or_else(Request::Notice));
        });
    }
}
