//! Tools that talk to the person rather than the machine.

use async_trait::async_trait;
use nirmaan_core::{PlanStep, Question, ToolSpec};
use nirmaan_permissions::Action;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{parse, Tool, ToolContext, ToolError, ToolOutput};

pub struct AskUser;

#[async_trait]
impl Tool for AskUser {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user".into(),
            description: "Ask the user a question when you cannot reasonably decide yourself. \
                          Give options when you can."
                .into(),
            schema: json!({"type": "object", "properties": {
                "question": {"type": "string"},
                "options": {"type": "array", "items": {"type": "string"}},
                "multiple": {"type": "boolean"}
            }, "required": ["question"]}),
        }
    }
    fn needs_workspace(&self) -> bool {
        false
    }
    fn title(&self, input: &Value) -> String {
        let q = input.get("question").and_then(Value::as_str).unwrap_or("");
        format!("Ask: {q}")
    }
    fn actions(&self, _: &Value, _: &ToolContext) -> Result<Vec<Action>, ToolError> {
        Ok(Vec::new())
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            question: String,
            #[serde(default)]
            options: Vec<String>,
            #[serde(default)]
            multiple: bool,
        }
        let i: Input = parse(&input)?;
        let question = Question {
            text: i.question,
            options: i.options,
            multiple: i.multiple,
        };
        let answer = tokio::select! {
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            answer = ctx.interactor.ask(question) => answer,
        };
        Ok(ToolOutput::text(match answer {
            Some(a) => format!("The user answered: {}", a.join(", ")),
            None => {
                "No answer is available. Use your best judgement and say what you assumed.".into()
            }
        }))
    }
}

pub struct UpdatePlan;

#[async_trait]
impl Tool for UpdatePlan {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "update_plan".into(),
            description: "Record the plan for a multi-step task and keep step statuses current. \
                          Skip it for simple requests."
                .into(),
            schema: json!({"type": "object", "properties": {"steps": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "title": {"type": "string"},
                    "status": {"type": "string", "enum": ["pending", "in_progress", "done"]}
                },
                "required": ["title", "status"]
            }}}, "required": ["steps"]}),
        }
    }
    fn needs_workspace(&self) -> bool {
        false
    }
    fn title(&self, _: &Value) -> String {
        "Update plan".into()
    }
    fn actions(&self, _: &Value, _: &ToolContext) -> Result<Vec<Action>, ToolError> {
        Ok(Vec::new())
    }
    async fn run(&self, input: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            steps: Vec<PlanStep>,
        }
        let i: Input = parse(&input)?;
        Ok(ToolOutput {
            content: format!("plan recorded ({} steps)", i.steps.len()),
            plan: Some(i.steps),
            ..Default::default()
        })
    }
}
