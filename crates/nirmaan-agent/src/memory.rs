use std::sync::Arc;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::Action;
use nirmaan_store::Store;
use nirmaan_tools::{Tool, ToolContext, ToolError, ToolOutput};
use serde_json::{json, Value};

/// Saves a fact about the project for later sessions.
pub struct Remember(pub Arc<Store>);

fn note(input: &Value) -> Result<&str, ToolError> {
    input["note"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.len() <= 500)
        .ok_or_else(|| ToolError::Invalid("`note` must be 1-500 bytes".into()))
}

#[async_trait]
impl Tool for Remember {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "remember".into(),
            description: "Save one durable, verified fact about this project (structure, \
                          convention, decision, known bug) for future sessions. Never secrets."
                .into(),
            schema: json!({"type": "object", "properties": {"note": {"type": "string"}}, "required": ["note"]}),
        }
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        format!("Remember: {}", input["note"].as_str().unwrap_or(""))
    }
    fn actions(&self, input: &Value, _: &ToolContext) -> Result<Vec<Action>, ToolError> {
        Ok(vec![Action::Memory {
            note: note(input)?.into(),
        }])
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let workspace = ctx
            .workspace
            .as_ref()
            .ok_or_else(|| ToolError::Denied("there is no active workspace".into()))?;
        let added = self
            .0
            .add_note(workspace.root(), note(&input)?)
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        Ok(ToolOutput::text(if added {
            "Saved."
        } else {
            "Already known."
        }))
    }
}
