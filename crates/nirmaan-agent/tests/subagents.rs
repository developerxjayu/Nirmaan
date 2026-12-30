//! Delegating to subagents: isolation, limits and what comes back.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use nirmaan_agent::RoleModel;
use nirmaan_core::{Block, Event, Mode, Outcome, ToolSpec};
use serde_json::{json, Value};

fn delegate(id: &str, role: &str, task: &str) -> Vec<Block> {
    call(id, "delegate", json!({"role": role, "task": task}))
}

fn names(tools: &[ToolSpec]) -> Vec<&str> {
    tools.iter().map(|t| t.name.as_str()).collect()
}

/// What the main agent was told by the call `id`.
fn result_of<'a>(events: &'a [Event], wanted: &str) -> &'a str {
    events
        .iter()
        .find_map(|e| match e {
            Event::ToolFinished { id, output, .. } if id == wanted => Some(output.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {wanted}: {events:?}"))
}

#[tokio::test]
async fn a_subagent_works_in_its_own_context_and_reports_back() {
    let setup = Setup::new();
    std::fs::write(setup.root().join("notes.txt"), "PRIVATE-TO-THE-SUBAGENT").unwrap();
    let run = setup
        .run(
            "THE-USERS-REQUEST",
            script(vec![
                Ok(delegate("d", "explore", "Find the notes")),
                Ok(call("r", "read_file", json!({"path": "notes.txt"}))),
                Ok(say("REPORT: the notes are in notes.txt line 1")),
                Ok(say("The notes are in notes.txt.")),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    let seen = run.script.seen.lock().unwrap();
    let offered = run.script.offered.lock().unwrap();
    assert_eq!(seen.len(), 4);

    // It starts from its brief alone, told what it is.
    let (system, messages) = &seen[1];
    assert!(system.contains("You are a subagent"));
    assert!(system.contains("Your role: explore"));
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text(), "Find the notes");
    assert!(!sent(messages).contains("THE-USERS-REQUEST"));
    // It cannot delegate, ask, plan, remember or change anything.
    let tools = names(&offered[1]);
    assert!(tools.contains(&"read_file"), "{tools:?}");
    for forbidden in [
        "delegate",
        "ask_user",
        "update_plan",
        "remember",
        "write_file",
        "run_command",
    ] {
        assert!(!tools.contains(&forbidden), "{forbidden} was offered");
    }

    // The main agent gets the report, not what was read to write it.
    let back = sent(&seen[3].1);
    assert!(
        back.contains("REPORT: the notes are in notes.txt"),
        "{back}"
    );
    assert!(back.contains("explore subagent completed. 2 steps"));
    assert!(!back.contains("PRIVATE-TO-THE-SUBAGENT"));
    let stored = sent(&setup.store.messages(&setup.session).unwrap());
    assert!(!stored.contains("PRIVATE-TO-THE-SUBAGENT"));

    // The user sees what it did, under the call that asked for it.
    let started = run
        .events
        .iter()
        .filter(|e| matches!(e, Event::ToolStarted { .. }))
        .count();
    assert_eq!(started, 1);
    assert!(run.events.iter().any(
        |e| matches!(e, Event::AgentStarted { id, role, .. } if id == "d" && role == "explore")
    ));
    assert!(run.events.iter().any(
        |e| matches!(e, Event::AgentActivity { id, text } if id == "d" && text.contains("notes.txt"))
    ));
    // And it is still there when the session is reopened.
    assert!(setup
        .store
        .events(&setup.session)
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::AgentActivity { .. })));
}

#[tokio::test]
async fn a_read_only_subagent_is_held_to_it() {
    let setup = Setup::new();
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(delegate("d", "review", "Review it")),
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(delegate("n", "worker", "Do it for me")),
                Ok(call("m", "remember", json!({"note": "n"}))),
                Ok(say("Nothing to report.")),
            ]),
        )
        .await;
    assert!(!setup.root().join("a").exists());
    let seen = run.script.seen.lock().unwrap();
    // Each attempt came back to the subagent as a refusal it could read.
    let history = sent(&seen[4].1);
    assert!(
        history.contains("the review subagent is read-only"),
        "{history}"
    );
    assert!(history.contains("`delegate` is not available to a subagent"));
    assert!(history.contains("`remember` is not available to a subagent"));
    let back = sent(&seen[5].1);
    assert!(back.contains("Nothing to report."));
    assert!(setup.store.notes(setup.root()).unwrap().is_empty());
}

#[tokio::test]
async fn a_workers_changes_and_checks_count_for_the_main_agent() {
    let setup = Setup::new();
    let run = setup
        .run(
            "build it",
            script(vec![
                Ok(delegate("d", "worker", "Create a")),
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call("c", "run_command", json!({"command": SUCCEEDS}))),
                Ok(say("Created a.")),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    assert!(setup.root().join("a").exists());
    let checked = format!("`{SUCCEEDS}` exited 0");
    assert!(
        run.summary().contains("Files changed: a."),
        "{}",
        run.summary()
    );
    assert!(run.summary().contains(&checked), "{}", run.summary());
    // The facts are stated to the main agent whether or not the worker said so.
    let told = result_of(&run.events, "d");
    assert!(
        told.contains("Files changed: a.") && told.contains(&checked),
        "{told}"
    );
    let changes = run
        .events
        .iter()
        .filter(|e| matches!(e, Event::FileChanged { .. }))
        .count();
    assert_eq!(changes, 1);
}

#[tokio::test]
async fn an_unchecked_change_by_a_worker_is_not_called_verified() {
    let setup = Setup::new();
    let run = setup
        .run(
            "build it",
            script(vec![
                Ok(delegate("d", "worker", "Create a")),
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(say("Created a. All tests pass.")),
            ]),
        )
        .await;
    assert!(run.summary().contains("unverified"), "{}", run.summary());
}

#[tokio::test]
async fn read_only_modes_offer_no_worker() {
    let mut setup = Setup::new();
    setup.mode = Mode::Plan;
    let run = setup
        .run(
            "plan it",
            script(vec![Ok(delegate("d", "worker", "Change things"))]),
        )
        .await;
    let offered = run.script.offered.lock().unwrap();
    let spec = offered[0].iter().find(|t| t.name == "delegate").unwrap();
    assert_eq!(
        spec.schema["properties"]["role"]["enum"],
        json!(["explore", "review"])
    );
    assert!(result_of(&run.events, "d").contains("read-only"));
    assert!(!run
        .events
        .iter()
        .any(|e| matches!(e, Event::AgentStarted { .. })));
}

/// `true` for each subagent that started, `false` for each that finished.
fn order(events: &[Event]) -> Vec<bool> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::AgentStarted { .. } => Some(true),
            Event::ToolFinished { .. } => Some(false),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn subagents_asked_for_together_run_together_up_to_the_limit() {
    let both = || {
        let mut calls = delegate("1", "explore", "one");
        calls.extend(delegate("2", "review", "two"));
        script(vec![Ok(calls)])
    };
    let setup = Setup::new();
    let run = setup.run("look", both()).await;
    assert_eq!(order(&run.events), [true, true, false, false]);
    assert_paired(&run.script);

    let mut one_at_a_time = Setup::new();
    one_at_a_time.limits.max_subagents = 1;
    let run = one_at_a_time.run("look", both()).await;
    assert_eq!(order(&run.events), [true, false, true, false]);
}

#[tokio::test]
async fn workers_never_run_side_by_side() {
    let setup = Setup::new();
    let mut calls = delegate("1", "worker", "one");
    calls.extend(delegate("2", "worker", "two"));
    let run = setup.run("build", script(vec![Ok(calls)])).await;
    assert_eq!(order(&run.events), [true, false, true, false]);
}

#[tokio::test]
async fn interrupting_stops_the_subagent_and_keeps_what_it_changed() {
    let setup = Setup::new();
    let cancel = setup.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
    });
    let run = setup
        .run(
            "build",
            script(vec![
                Ok(delegate("d", "worker", "Create a, then wait")),
                Ok(call(
                    "w",
                    "write_file",
                    json!({"path": "a", "content": "x"}),
                )),
                Ok(call("s", "run_command", json!({"command": SLEEPS}))),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Cancelled);
    assert!(
        run.summary().contains("Files changed: a."),
        "{}",
        run.summary()
    );
    assert!(result_of(&run.events, "d").contains("interrupted by the user"));
    // The session can be continued: the call has its result.
    let saved = setup.store.messages(&setup.session).unwrap();
    assert!(matches!(
        saved.last().unwrap().blocks[0],
        Block::ToolResult { .. }
    ));
}

#[tokio::test]
async fn a_subagent_that_runs_out_of_steps_says_so() {
    let mut setup = Setup::new();
    setup.limits.subagent_max_steps = 2;
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(delegate("d", "explore", "Look forever")),
                Ok(call("1", "list_dir", json!({}))),
                Ok(call("2", "list_dir", json!({"path": "."}))),
                Ok(say("PARTIAL: looked at the top level only.")),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    let told = result_of(&run.events, "d");
    assert!(
        told.contains("did not finish: Stopped at the 2-step limit."),
        "{told}"
    );
    assert!(told.contains("PARTIAL:"));
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::ToolFinished { id, ok: false, .. } if id == "d")));
}

#[tokio::test]
async fn the_main_agent_must_reread_what_a_worker_changed() {
    let setup = Setup::new();
    std::fs::write(setup.root().join("a"), "one").unwrap();
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(call("1", "read_file", json!({"path": "a"}))),
                Ok(delegate("d", "worker", "Change one to two in a")),
                Ok(call("2", "read_file", json!({"path": "a"}))),
                Ok(call(
                    "3",
                    "edit_file",
                    json!({"path": "a", "old": "one", "new": "two"}),
                )),
                Ok(say("Changed.")),
                // The main agent still holds the old content.
                Ok(call(
                    "4",
                    "write_file",
                    json!({"path": "a", "content": "three"}),
                )),
            ]),
        )
        .await;
    assert!(result_of(&run.events, "4").contains("changed on disk"));
    assert_eq!(
        std::fs::read_to_string(setup.root().join("a")).unwrap(),
        "two"
    );
}

#[tokio::test]
async fn approvals_from_a_subagent_say_who_is_asking() {
    let setup = Setup::new();
    let command = json!({"command": "mkdir made_by_worker"});
    setup
        .run(
            "go",
            script(vec![
                Ok(delegate("d", "worker", "Make the directory")),
                Ok(call("c", "run_command", command)),
            ]),
        )
        .await;
    let asked = setup.user.0.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].starts_with("[worker subagent] ") && asked[0].contains("mkdir"),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_role_can_use_its_own_model() {
    let mut setup = Setup::new();
    let other = Arc::new(script(vec![Ok(say("FROM THE SMALL MODEL"))]));
    setup.roles.insert(
        "explore".into(),
        RoleModel {
            provider: other.clone(),
            context_tokens: 32_000,
        },
    );
    let run = setup
        .run("go", script(vec![Ok(delegate("d", "explore", "Look"))]))
        .await;
    assert_eq!(other.seen.lock().unwrap().len(), 1);
    assert!(result_of(&run.events, "d").contains("FROM THE SMALL MODEL"));
    // The main agent stayed on the main model: the call and the answer.
    assert_eq!(run.script.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn delegation_can_be_turned_off() {
    let mut setup = Setup::new();
    setup.limits.delegation = false;
    let run = setup
        .run("go", script(vec![Ok(delegate("d", "explore", "Look"))]))
        .await;
    let offered = run.script.offered.lock().unwrap();
    assert!(!names(&offered[0]).contains(&"delegate"));
    assert!(result_of(&run.events, "d").contains("turned off"));
    assert!(!run.script.seen.lock().unwrap()[0]
        .0
        .contains("use delegate"));
}

#[tokio::test]
async fn a_bad_delegation_says_what_is_wrong() {
    let setup = Setup::new();
    let run = setup
        .run(
            "go",
            script(vec![
                Ok(delegate("r", "wizard", "Do magic")),
                Ok(call(
                    "t",
                    "delegate",
                    json!({"role": "explore", "task": Value::Null}),
                )),
            ]),
        )
        .await;
    assert!(result_of(&run.events, "r").contains("explore, review or worker"));
    assert!(result_of(&run.events, "t").contains("`task` is empty"));
}

/// Research is a natural thing to delegate: page text stays with the subagent.
#[tokio::test]
async fn an_explore_subagent_can_read_the_web() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/page", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut socket in listener.incoming().flatten() {
            let _ = socket.read(&mut [0; 4096]);
            let body = "PAGE-TEXT-ONLY-THE-SUBAGENT-NEEDS";
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let mut setup = Setup::new();
    let secrets = nirmaan_core::secrets::Secrets::in_file(setup.root().join("state/keys.toml"));
    let mut config = nirmaan_core::config::WebConfig::default();
    // A server of the user's own, so search is set up without any key.
    config.firecrawl.base_url = Some("http://127.0.0.1:1".into());
    setup.web = Arc::new(nirmaan_tools::Web::new(config, Arc::new(secrets)));
    let run = setup
        .run(
            "look it up",
            script(vec![
                Ok(delegate("d", "explore", "Read the page")),
                Ok(call("f", "web_fetch", json!({"url": url}))),
                Ok(say("REPORT: the page says hello")),
                Ok(say("Done.")),
            ]),
        )
        .await;
    assert_eq!(run.outcome, Outcome::Completed, "{}", run.summary());
    let seen = run.script.seen.lock().unwrap();
    let offered = run.script.offered.lock().unwrap();
    assert!(seen[1].0.contains("check with web_search and web_fetch"));
    let tools = names(&offered[1]);
    assert!(
        tools.contains(&"web_fetch") && tools.contains(&"web_search"),
        "{tools:?}"
    );
    assert!(sent(&seen[2].1).contains("PAGE-TEXT-ONLY-THE-SUBAGENT-NEEDS"));
    assert!(!sent(&seen[3].1).contains("PAGE-TEXT-ONLY-THE-SUBAGENT-NEEDS"));
    // The question says which agent is asking.
    let asked = setup.user.0.lock().unwrap();
    assert!(
        asked[0].starts_with("[explore subagent] Fetch http://127.0.0.1"),
        "{asked:?}"
    );
}
