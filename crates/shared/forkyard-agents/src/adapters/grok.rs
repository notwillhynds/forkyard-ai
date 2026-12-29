//! Grok Build's interactive CLI. A private plugin forwards native hooks, while
//! the saved ACP updates supply visible messages, including on reconnect.
use crate::{AgentAdapter, AgentEventKind, LaunchContext, LaunchPlan, MessageRole, ModelCatalog};
use anyhow::Result;
use forkyard_core::Provider;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

pub struct GrokAdapter;

impl AgentAdapter for GrokAdapter {
    fn provider(&self) -> Provider {
        Provider::Grok
    }

    fn executable_name(&self) -> &'static str {
        "grok"
    }

    fn npm_packages(&self) -> &'static [&'static str] {
        &[]
    }

    fn update_command(&self) -> &'static str {
        "grok update"
    }

    fn hides_update_prompt(&self) -> bool {
        true
    }

    fn takes_model_options(&self) -> bool {
        true
    }

    fn list_models(&self, plan: &LaunchPlan) -> Result<ModelCatalog> {
        super::cli_models::grok(plan)
    }

    fn prompt_args(&self, prompt: &str) -> Vec<OsString> {
        if prompt.is_empty() {
            vec![]
        } else {
            vec!["--".into(), prompt.into()]
        }
    }

    fn configure_launch(&self, context: &LaunchContext<'_>, plan: &mut LaunchPlan) -> Result<()> {
        // A shared leader ignores a process's plugin directory and can have
        // another session's environment. Never share control tokens or inboxes.
        let plugin = context.session_directory.join("forkyard");
        write_plugin(&plugin, context)?;
        plan.args.extend([
            "--no-leader".into(),
            "--no-auto-update".into(),
            "--plugin-dir".into(),
            plugin.into_os_string(),
            "--rules".into(),
            context.instructions.into(),
        ]);
        if let Some(id) = context.resume_id {
            // Grok remembers the original folders and rejects --add-dir here.
            plan.args.extend(["--resume".into(), id.into()]);
        } else {
            plan.args
                .extend(["--session-id".into(), context.session_id.to_string().into()]);
            for folder in context.folders.iter().skip(1) {
                plan.args.extend(["--add-dir".into(), folder.into()]);
            }
        }
        if let Some(options) = context.model {
            if let Some(model) = &options.model {
                plan.args.extend(["--model".into(), model.into()]);
            }
            if let Some(effort) = &options.reasoning_effort {
                plan.args
                    .extend(["--reasoning-effort".into(), effort.into()]);
            }
        }
        plan.args.extend(self.prompt_args(context.prompt));
        Ok(())
    }

    fn decode_hook(&self, raw: &Value) -> Vec<AgentEventKind> {
        use AgentEventKind::*;
        if child(raw) {
            return vec![];
        }
        // Grok sends Claude's snake_case fields along with its own camelCase
        // ones. Tool payloads use the same contract, stop events do not.
        match raw["hook_event_name"].as_str().unwrap_or_default() {
            "SessionStart" if raw["session_id"].as_str().is_some_and(|s| !s.is_empty()) => {
                super::claude::decode_hook(raw)
            }
            // Grok can announce the first prompt before it creates the
            // transcript. Its updates still contain that prompt once written.
            "UserPromptSubmit" => vec![TurnStarted],
            "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => super::claude::decode_hook(raw),
            "Notification" if raw["notification_type"] == "permission_prompt" => vec![NeedsInput {
                reason: "Grok Build needs permission. Respond in Agent → Terminal.".into(),
            }],
            // Another Stop is sent when the process shuts down.
            "Stop" if raw["reason"] == "end_turn" => vec![TurnFinished {
                summary: raw["last_assistant_message"].as_str().map(str::to_owned),
            }],
            "StopCancelled" => vec![TurnFinished { summary: None }],
            "StopFailure" => vec![Error {
                message: raw["error_details"]
                    .as_str()
                    .or_else(|| raw["error"].as_str())
                    .unwrap_or("Grok Build could not complete the turn")
                    .into(),
            }],
            _ => vec![],
        }
    }

    fn transcript_path(&self, raw: &Value) -> Option<PathBuf> {
        if child(raw) {
            return None;
        }
        raw["transcript_path"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_owned)
    }

    fn decode_transcript(&self, raw: &Value, source_id: &str) -> Vec<AgentEventKind> {
        let params = &raw["params"];
        let update = &params["update"];
        if raw["method"] != "session/update" || update["content"]["type"] != "text" {
            return vec![];
        }
        let role = match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => MessageRole::User,
            Some("agent_message_chunk") => MessageRole::Assistant,
            _ => return vec![],
        };
        let Some(text) = update["content"]["text"].as_str().filter(|s| !s.is_empty()) else {
            return vec![];
        };
        let meta = &params["_meta"];
        let prompt = meta["promptId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .filter(|_| role == MessageRole::Assistant);
        vec![AgentEventKind::Message {
            id: prompt
                .or_else(|| meta["eventId"].as_str())
                .unwrap_or(source_id)
                .into(),
            role,
            text: text.into(),
            append: prompt.is_some(),
        }]
    }
}

fn child(raw: &Value) -> bool {
    raw["agent_type"].is_string() || raw["subagentType"].is_string()
}

fn write_plugin(plugin: &Path, context: &LaunchContext<'_>) -> Result<()> {
    fs::create_dir_all(plugin.join("hooks"))?;
    let helper = context.helper.to_string_lossy();
    let command = if cfg!(windows) {
        format!("\"{helper}\" --hook")
    } else {
        format!("{} --hook", crate::shell_quote(&helper))
    };
    let mut hooks = json!({});
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "Notification",
        "Stop",
        "StopFailure",
        "StopCancelled",
    ] {
        hooks[event] = json!([{"hooks":[{"type":"command","command":command,"timeout":5}]}]);
    }
    fs::write(
        plugin.join("hooks/hooks.json"),
        serde_json::to_vec(&json!({"hooks":hooks}))?,
    )?;
    if context.mcp {
        fs::write(
            plugin.join(".mcp.json"),
            serde_json::to_vec(&json!({"mcpServers":{
                "forkyard":{"command":context.helper,"args":["--mcp"]}
            }}))?,
        )?;
    }
    Ok(())
}
