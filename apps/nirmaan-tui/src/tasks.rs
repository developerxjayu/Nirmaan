//! Commands that start a task with their own instructions: `/init`, `/review`
//! and `/plan`.

use nirmaan_core::Mode;

use crate::app::App;

const INIT: &str = "The user ran /init: create or improve AGENTS.md at the workspace root, the \
instructions an agent reads before working here.
First find out how this project really works: read its README, manifests (such as Cargo.toml, \
package.json, pyproject.toml, go.mod, Makefile), CI workflows and any instruction files already \
there (AGENTS.md, NIRMAAN.md, CLAUDE.md, .cursorrules, .github/copilot-instructions.md), and look \
at a few source and test files. Write down no command you did not find in the project or its CI.
Include only what an agent could not quickly work out for itself: the exact commands to build, \
test (including one test), lint and format, and what CI requires; the layout where it is not \
obvious; conventions that differ from the usual; traps, generated files and things not to touch. \
No general advice, no file listings, no secrets. Aim for under 60 lines.
If AGENTS.md exists, improve it in place: keep what is still true and the user's own rules, fix \
what is wrong, and say what you changed. If there is another instruction file instead, build on it \
rather than copying it whole. Where a part of the project follows different rules, a short \
AGENTS.md in that folder is welcome. Change nothing else.";

const REVIEW: &str = "The user ran /review. This is a read-only review: change nothing, and give \
findings, not a plan.
Before judging a change, read the code around it in full, and what calls it or that it calls. For \
a large change you may give review subagents a part each, then confirm their findings yourself.
Report what the change breaks or leaves broken in code it touches, that the author would fix if \
told: bugs, lost data, security holes, missed cases, missing tests for risky logic. Not style or \
taste. Report only what you confirmed in the code; if a finding rests on an assumption, say which.
Give each finding a priority: P0 (breaks things or exposes data), P1 (fix before merging), P2 \
(fix soon), P3 (minor). List them by priority, each with file:line, what goes wrong and when, and \
a fix in a sentence or two. If there are none, say so and name what you checked. End with one line: \
whether it is safe to merge.";

const PLAN: &str =
    "The user ran /plan: plan this task and change nothing. Investigate first. Then \
give a concrete plan: the files to change and how, in what order, how each step will be checked, \
and the risks and open questions. Ask only what you cannot find out.";

/// What `/review` should look at.
fn target(asked: &str) -> String {
    let number = asked
        .strip_prefix('#')
        .or_else(|| asked.strip_prefix("pr "))
        .or_else(|| asked.strip_prefix("PR "))
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    match (number, asked) {
        (Some(n), _) => {
            format!("pull request #{n}; read it and its diff with the github tool")
        }
        (None, "") => "the changes that are not committed (git status and git diff; read the \
                       new files, which the diff does not include)"
            .into(),
        (None, one) if !one.contains(char::is_whitespace) => format!(
            "`{one}`. If it names a branch, review what the current branch adds to it (git diff \
             {one}...HEAD); if it is a commit, review that commit (git show); if it is a file or \
             folder, review its uncommitted changes, or the code itself if it has none"
        ),
        (None, words) => format!(
            "what the user describes: \"{words}\". Unless that says otherwise, it means the \
             changes that are not committed"
        ),
    }
}

impl App {
    /// Run `/init`, `/review` or `/plan`. `typed` is the whole command line.
    pub(crate) fn command_task(&mut self, typed: &str) {
        let (name, rest) = typed
            .split_once(char::is_whitespace)
            .map_or((typed, ""), |(name, rest)| (name, rest.trim()));
        if name == "/plan" && rest.is_empty() {
            self.config.mode = Mode::Plan;
            self.save_config();
            return self.notice(
                "Plan mode: Nirmaan investigates and proposes, and changes nothing. /mode to \
                 switch back.",
            );
        }
        if self.running.is_some() || self.restoring {
            self.set_input(typed);
            return self.notice("Wait for the current work to finish, or press Esc to stop it.");
        }
        if self.workspace.is_none() && name != "/plan" {
            return self.notice("There is no workspace; choose one with /workspace.");
        }
        let (mode, guidance) = match name {
            "/init" => {
                if !matches!(self.config.mode, Mode::Build | Mode::Goal) {
                    return self
                        .notice("/init writes AGENTS.md, so switch to build mode first (/mode).");
                }
                let mut guidance = INIT.to_string();
                if !rest.is_empty() {
                    guidance.push_str(&format!("\nThe user adds: {rest}"));
                }
                (self.config.mode, guidance)
            }
            "/review" => (
                Mode::Plan,
                format!("{REVIEW}\nWhat to review: {}.", target(rest)),
            ),
            _ => (Mode::Plan, PLAN.to_string()),
        };
        self.start_command(typed.to_string(), mode, guidance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_review_target_follows_what_was_typed() {
        assert!(target("").contains("not committed"));
        assert!(target("#12").starts_with("pull request #12"));
        assert!(target("pr 7").starts_with("pull request #7"));
        assert!(target("main").contains("git diff main...HEAD"));
        assert!(target("the login flow").contains("\"the login flow\""));
        assert!(!target("#abc").contains("pull request"));
    }
}
