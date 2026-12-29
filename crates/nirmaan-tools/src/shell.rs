use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::Action;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::{parse, Tool, ToolContext, ToolError, ToolOutput};

/// Bytes kept from each end of a stream. The model sees less; the rest is in
/// the saved output.
const KEEP: usize = 256 * 1024;

#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let room = KEEP.saturating_sub(self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let excess = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..excess);
    }

    fn render(&self) -> String {
        let mut out = String::from_utf8_lossy(&self.head).into_owned();
        let omitted = self.total - self.head.len() - self.tail.len();
        if omitted > 0 {
            out.push_str(&format!("\n… [{omitted} bytes omitted] …\n"));
        }
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        out.push_str(&String::from_utf8_lossy(&tail));
        out
    }
}

fn drain(
    stream: Option<impl AsyncRead + Unpin + Send + 'static>,
    into: Arc<Mutex<Capture>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(mut stream) = stream else { return };
        let mut buffer = [0u8; 4096];
        while let Ok(n @ 1..) = stream.read(&mut buffer).await {
            into.lock().expect("capture").push(&buffer[..n]);
        }
    })
}

/// Kills the command and everything it started, however we leave.
struct ProcessTree(Option<u32>);

impl Drop for ProcessTree {
    fn drop(&mut self) {
        let Some(pid) = self.0 else { return };
        #[cfg(unix)]
        // SAFETY: killpg only sends a signal; the group id is our own child's.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c.process_group(0);
        c
    }
}

pub struct RunCommand;

#[async_trait]
impl Tool for RunCommand {
    fn spec(&self) -> ToolSpec {
        let kind = if cfg!(windows) {
            "PowerShell"
        } else {
            "POSIX sh"
        };
        ToolSpec {
            name: "run_command".into(),
            description: format!(
                "Run a {kind} command in the workspace and return its output and exit code. \
                 Non-interactive. Processes left running are killed when the command ends."
            ),
            schema: json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_secs": {"type": "integer"}
            }, "required": ["command"]}),
        }
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        let command = input.get("command").and_then(Value::as_str).unwrap_or("");
        format!("Run {command}")
    }
    fn actions(&self, input: &Value, _: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let command = input
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Invalid("missing command".into()))?;
        Ok(vec![Action::Command {
            command: command.into(),
        }])
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            command: String,
            timeout_secs: Option<u64>,
        }
        let i: Input = parse(&input)?;
        let mut command = shell(&i.command);
        command
            .current_dir(ctx.workspace()?.root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            if name.ends_with("_API_KEY") || ctx.secret_envs.contains(&name) {
                command.env_remove(name);
            }
        }
        // The configured limit is a ceiling; the model may only lower it.
        let limit = match (ctx.command_timeout.as_secs(), i.timeout_secs) {
            (0, asked) => asked.map(Duration::from_secs),
            (max, asked) => Some(Duration::from_secs(asked.unwrap_or(max).min(max))),
        };

        let mut child = command
            .spawn()
            .map_err(|e| ToolError::Failed(format!("could not start the shell: {e}")))?;
        let tree = ProcessTree(child.id());
        let stdout = Arc::new(Mutex::new(Capture::default()));
        let stderr = Arc::new(Mutex::new(Capture::default()));
        let mut readers = [
            drain(child.stdout.take(), stdout.clone()),
            drain(child.stderr.take(), stderr.clone()),
        ];

        let timer = async {
            match limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        let status = tokio::select! {
            status = child.wait() => Some(status.map_err(|e| ToolError::Failed(e.to_string()))?),
            _ = timer => None,
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        };
        // Background children may hold the pipes open, so end the tree first.
        drop(tree);
        for reader in &mut readers {
            let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
        }

        let mut content = match status {
            Some(s) => match s.code() {
                Some(code) => format!("exit code: {code}\n"),
                None => "terminated by a signal\n".into(),
            },
            None => format!("timed out after {}s\n", limit.unwrap_or_default().as_secs()),
        };
        for (label, stream) in [("stdout", stdout), ("stderr", stderr)] {
            let text = stream.lock().expect("capture").render();
            if !text.is_empty() {
                content.push_str(&format!("--- {label} ---\n{text}"));
                if !content.ends_with('\n') {
                    content.push('\n');
                }
            }
        }
        Ok(ToolOutput {
            content,
            failed: !status.is_some_and(|s| s.success()),
            ..Default::default()
        })
    }
}
