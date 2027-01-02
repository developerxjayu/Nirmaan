//! `nirmaan init`: a starter `AGENTS.md` from what the project's manifests say.
//! It needs no model and never replaces a file.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use anyhow::{bail, Context, Result};
use nirmaan_agent::INSTRUCTION_FILES;

const FILE: &str = "AGENTS.md";

pub fn init(root: &Path) -> Result<()> {
    if let Some(name) = INSTRUCTION_FILES
        .iter()
        .find(|name| root.join(name).symlink_metadata().is_ok())
    {
        bail!(
            "{} already exists, and `init` never replaces it. Edit it, or run /init inside \
             Nirmaan to have the agent improve it.",
            root.join(name).display()
        );
    }
    let path = root.join(FILE);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| file.write_all(starter(root).as_bytes()))
        .with_context(|| format!("cannot write {}", path.display()))?;
    println!("Wrote {}", path.display());
    println!(
        "It holds the commands found in your project. Check them, then run `nirmaan` here and \
         type /init to have the agent add what only the code can tell."
    );
    Ok(())
}

fn starter(root: &Path) -> String {
    let name = root
        .file_name()
        .map_or("Project".into(), |n| n.to_string_lossy().into_owned());
    let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    let mut commands = Vec::new();
    rust(root, &mut commands);
    node(root, &mut commands);
    go(root, &mut commands);
    python(root, &mut commands);
    make(root, &mut commands);
    let mut out = format!("# {name}\n\nInstructions for coding agents working in this project.\n");
    if commands.is_empty() {
        out.push_str(
            "\nAdd the commands that build and test it, and any rule an agent could not work out \
             from the code.\n",
        );
    } else {
        out.push_str("\n## Commands\n\n");
        for command in commands {
            out.push_str(&format!("- {command}\n"));
        }
    }
    if root.join(".github/workflows").is_dir() {
        out.push_str("\nCI is in `.github/workflows/`; a change should pass what it runs.\n");
    }
    out
}

/// The start of a manifest, or nothing.
fn read(root: &Path, name: &str) -> Option<String> {
    let path = root.join(name);
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes[..bytes.len().min(256 * 1024)]).into_owned())
}

/// A script or target name that is safe to write inside a command.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c))
}

fn rust(root: &Path, out: &mut Vec<String>) {
    let Some(manifest) = read(root, "Cargo.toml") else {
        return;
    };
    let all = match manifest.lines().any(|l| l.trim() == "[workspace]") {
        true => " --workspace",
        false => "",
    };
    out.push(format!("Build: `cargo build{all}`"));
    out.push(format!(
        "Test: `cargo test{all}` (one test: `cargo test NAME`)"
    ));
    out.push(format!("Lint: `cargo clippy{all} --all-targets`"));
    out.push("Format: `cargo fmt`".into());
}

fn node(root: &Path, out: &mut Vec<String>) {
    let Some(manifest) = read(root, "package.json") else {
        return;
    };
    let tool = [
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lock", "bun"),
        ("bun.lockb", "bun"),
    ]
    .into_iter()
    .find(|(lock, _)| root.join(lock).is_file())
    .map_or("npm", |(_, tool)| tool);
    out.push(format!("Install: `{tool} install`"));
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&manifest) else {
        return;
    };
    for script in [
        "build",
        "test",
        "lint",
        "typecheck",
        "check",
        "format",
        "dev",
        "start",
    ] {
        if manifest["scripts"][script].is_string() {
            out.push(format!("{script}: `{tool} run {script}`"));
        }
    }
}

fn go(root: &Path, out: &mut Vec<String>) {
    if root.join("go.mod").is_file() {
        out.push("Build: `go build ./...`".into());
        out.push("Test: `go test ./...` (one test: `go test ./path -run NAME`)".into());
        out.push("Vet: `go vet ./...`".into());
    }
}

fn python(root: &Path, out: &mut Vec<String>) {
    let text: String = [
        "pyproject.toml",
        "requirements.txt",
        "requirements-dev.txt",
        "setup.py",
        "setup.cfg",
        "tox.ini",
    ]
    .into_iter()
    .filter_map(|name| read(root, name))
    .collect();
    // Only name a tool the project shows it uses.
    if text.contains("pytest") {
        out.push("Test: `python -m pytest`".into());
    }
    if text.contains("ruff") {
        out.push("Lint: `ruff check .`".into());
    }
}

fn make(root: &Path, out: &mut Vec<String>) {
    let Some(makefile) = read(root, "Makefile") else {
        return;
    };
    let targets: Vec<String> = makefile
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            // `name := value` sets a variable.
            (plain(name) && !name.starts_with('.') && !rest.starts_with('='))
                .then(|| format!("`make {name}`"))
        })
        .take(10)
        .collect();
    if !targets.is_empty() {
        out.push(format!("Make targets: {}", targets.join(", ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starter_holds_what_the_manifests_say() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts": {"build": "x", "test": "y", "evil`\n": "z"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(root.join("Makefile"), "X := 1\n.PHONY: all\nall:\n\techo\n").unwrap();
        init(root).unwrap();
        let text = std::fs::read_to_string(root.join(FILE)).unwrap();
        for line in [
            "Test: `cargo test --workspace`",
            "build: `pnpm run build`",
            "test: `pnpm run test`",
            "Make targets: `make all`",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
        assert!(!text.contains("evil") && !text.contains("make X"), "{text}");
    }

    #[test]
    fn a_file_that_is_there_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "mine").unwrap();
        let error = init(dir.path()).unwrap_err().to_string();
        assert!(error.contains("never replaces"), "{error}");
        assert!(!dir.path().join(FILE).exists());
    }

    #[test]
    fn an_unknown_project_still_gets_a_file() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(text.contains("Add the commands"), "{text}");
    }
}
