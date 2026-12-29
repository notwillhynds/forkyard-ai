//! Cursor Agent reads hooks from the project or the user's .cursor directory.
//! Register guarded commands once, with the helper and instructions supplied
//! in the environment of each Forkyard launch.
use crate::{
    AgentAdapter, AgentEventKind, LaunchContext, LaunchPlan, MessageRole, ModelCatalog, UserSetup,
    events::content_text,
};
use anyhow::{Context, Result, ensure};
use forkyard_core::Provider;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

pub struct CursorAdapter;

impl AgentAdapter for CursorAdapter {
    fn provider(&self) -> Provider {
        Provider::Cursor
    }

    fn executable_name(&self) -> &'static str {
        // The short alias "agent" can also be Grok Build.
        "cursor-agent"
    }

    fn npm_packages(&self) -> &'static [&'static str] {
        &[]
    }

    fn update_command(&self) -> &'static str {
        "cursor-agent update"
    }

    fn hides_update_prompt(&self) -> bool {
        true
    }

    fn takes_model_options(&self) -> bool {
        true
    }

    fn takes_reasoning_effort(&self) -> bool {
        false
    }

    fn list_models(&self, plan: &LaunchPlan) -> Result<ModelCatalog> {
        super::cli_models::cursor(plan)
    }

    fn session_start_requires_prompt(&self) -> bool {
        // Cursor omits sessionStart on resume.
        true
    }

    fn prepare(&self, _setup: &UserSetup<'_>) -> Result<()> {
        if !Path::new(&crate::resolve_executable(self.executable_name())).is_file() {
            return Ok(());
        }
        let home = std::env::home_dir()
            .context("No home folder")?
            .join(".cursor");
        fs::create_dir_all(&home)?;
        install_hooks(&home.join("hooks.json"))
            .context("Set up Cursor hooks in ~/.cursor/hooks.json")
    }

    fn prompt_args(&self, prompt: &str) -> Vec<OsString> {
        if prompt.is_empty() {
            vec![]
        } else {
            vec!["--".into(), prompt.into()]
        }
    }

    fn configure_launch(&self, context: &LaunchContext<'_>, plan: &mut LaunchPlan) -> Result<()> {
        // Only sessions predating Forkyard's shell commands need an MCP
        // server. Cursor has no per-launch MCP flag.
        ensure!(!context.mcp, "Cursor requires Forkyard's shell commands");
        let reply = context.session_directory.join("cursor-context.json");
        fs::write(
            &reply,
            serde_json::to_vec(&json!({"additional_context": context.instructions}))?,
        )?;
        plan.env
            .insert("FORKYARD_CURSOR_HELPER".into(), context.helper.into());
        plan.env
            .insert("FORKYARD_CURSOR_CONTEXT".into(), reply.into_os_string());
        plan.args.push("--disable-auto-update".into());
        if let Some(id) = context.resume_id {
            plan.args.extend(["--resume".into(), id.into()]);
        }
        if let Some(model) = context.model.and_then(|options| options.model.as_ref()) {
            plan.args.extend(["--model".into(), model.into()]);
        }
        // Select the subcommand explicitly so tasks named "update", "logout",
        // etc. are always positional data.
        plan.args.push("agent".into());
        plan.args.extend(self.prompt_args(context.prompt));
        Ok(())
    }

    fn decode_hook(&self, raw: &Value) -> Vec<AgentEventKind> {
        use AgentEventKind::*;
        let event = raw["hook_event_name"].as_str().unwrap_or_default();
        match event {
            "sessionStart" | "beforeSubmitPrompt" => {
                let mut events = vec![];
                if let Some(id) = raw["conversation_id"].as_str().filter(|s| !s.is_empty()) {
                    events.push(SessionStarted {
                        provider_session_id: id.into(),
                        transcript: self.transcript_path(raw).map(|p| p.display().to_string()),
                    });
                }
                if event == "beforeSubmitPrompt" {
                    events.push(TurnStarted);
                }
                events
            }
            "preToolUse" | "postToolUse" | "postToolUseFailure" => {
                let Some(id) = raw["tool_use_id"].as_str().filter(|s| !s.is_empty()) else {
                    return vec![];
                };
                if event != "preToolUse" {
                    let success = event == "postToolUse";
                    let output = if success {
                        &raw["tool_output"]
                    } else {
                        &raw["error_message"]
                    };
                    return vec![ToolFinished {
                        id: id.into(),
                        success,
                        output: output.clone(),
                    }];
                }
                let Some(name) = raw["tool_name"].as_str() else {
                    return vec![];
                };
                let mut events = vec![ToolStarted {
                    id: id.into(),
                    name: name.into(),
                    input: raw["tool_input"].clone(),
                }];
                if matches!(name, "AskQuestion" | "AskUserQuestion") {
                    events.push(NeedsInput {
                        reason: "Cursor is waiting for your input. Respond in Agent → Terminal."
                            .into(),
                    });
                }
                events
            }
            "stop" if raw["status"] == "error" => vec![Error {
                message: raw["error_message"]
                    .as_str()
                    .unwrap_or("Cursor could not complete the turn. See Agent → Terminal.")
                    .into(),
            }],
            "stop" if matches!(raw["status"].as_str(), Some("completed" | "aborted")) => {
                vec![TurnFinished { summary: None }]
            }
            _ => vec![],
        }
    }

    fn transcript_path(&self, raw: &Value) -> Option<PathBuf> {
        raw["transcript_path"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_owned)
    }

    fn decode_transcript(&self, raw: &Value, source_id: &str) -> Vec<AgentEventKind> {
        let role = match raw["role"].as_str() {
            Some("user") => MessageRole::User,
            Some("assistant") => MessageRole::Assistant,
            _ => return vec![],
        };
        let content = content_text(&raw["message"]["content"]);
        let text = if role == MessageRole::User {
            content
                .trim()
                .strip_prefix("<user_query>")
                .and_then(|text| text.strip_suffix("</user_query>"))
                .map(str::trim)
                .unwrap_or(&content)
        } else {
            &content
        };
        if text.trim().is_empty() {
            return vec![];
        }
        vec![AgentEventKind::Message {
            id: source_id.into(),
            role,
            text: text.into(),
            append: false,
        }]
    }
}

// Cursor pipes the native event to this command on stdin. Never run the
// helper, send context, or return a permission decision in other sessions.
const OBSERVE: &str = r#"if [ -n "$FORKYARD_CURSOR_HELPER" ]; then "$FORKYARD_CURSOR_HELPER" --hook; else printf '{}'; fi"#;
const START: &str = r#"if [ -n "$FORKYARD_CURSOR_HELPER" ]; then "$FORKYARD_CURSOR_HELPER" --hook >/dev/null && cat "$FORKYARD_CURSOR_CONTEXT"; else printf '{}'; fi"#;

fn install_hooks(config: &Path) -> Result<()> {
    let mut root: Value = match fs::read(config) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"version":1,"hooks":{}}),
        Err(e) => return Err(e.into()),
    };
    ensure!(root["version"] == 1, "Expected Cursor hooks version 1");
    let hooks = root["hooks"]
        .as_object_mut()
        .context("Expected a hooks object")?;
    let mut changed = false;
    for event in [
        "sessionStart",
        "beforeSubmitPrompt",
        "preToolUse",
        "postToolUse",
        "postToolUseFailure",
        "stop",
    ] {
        let command = if event == "sessionStart" {
            START
        } else {
            OBSERVE
        };
        let entries = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .with_context(|| format!("Expected a list for {event}"))?;
        if !entries.iter().any(|entry| entry["command"] == command) {
            entries.push(json!({"command":command}));
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    // Leave symlinks and unrecognized configurations untouched. Publish all
    // hooks at once so simultaneous launches never read a half-written file.
    ensure!(!config.is_symlink(), "Cursor hooks file is a symlink");
    let pending = config.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&pending)?;
    serde_json::to_writer_pretty(&file, &root)?;
    file.sync_all()?;
    drop(file);
    fs::rename(pending, config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn hooks_forward_stdin_and_return_context_only_for_the_launch_that_supplied_it() {
        use std::{os::unix::fs::PermissionsExt, process::Command};
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("Forkyard App");
        let reply = dir.path().join("context file");
        let event = dir.path().join("event");
        let context = r#"{"additional_context":"worker rules"}"#;
        fs::write(&reply, context).unwrap();
        fs::write(
            &helper,
            "#!/bin/sh\n[ \"$1\" = --hook ] || exit 1\ncat > event\nprintf '{}'\n",
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let run = |command: &str, in_forkyard: bool| {
            let mut shell = Command::new("/bin/sh");
            shell
                .current_dir(dir.path())
                .env_remove("FORKYARD_CURSOR_HELPER");
            if in_forkyard {
                shell
                    .env("FORKYARD_CURSOR_HELPER", &helper)
                    .env("FORKYARD_CURSOR_CONTEXT", &reply);
            }
            let result = shell
                .arg("-c")
                .arg(format!("{command} <<'EOF'\npayload\nEOF"))
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout).unwrap()
        };
        for command in [START, OBSERVE] {
            assert_eq!(run(command, false), "{}");
            assert!(!event.exists());
        }
        assert_eq!(run(START, true), context);
        assert_eq!(fs::read_to_string(&event).unwrap(), "payload\n");
        assert_eq!(run(OBSERVE, true), "{}");
    }

    #[test]
    fn cursor_keeps_other_hooks_and_only_installs_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hooks.json");
        fs::write(
            &path,
            r#"{"version":1,"hooks":{"stop":[{"command":"other"}]},"extra":123}"#,
        )
        .unwrap();
        install_hooks(&path).unwrap();
        let once = fs::read(&path).unwrap();
        let config: Value = serde_json::from_slice(&once).unwrap();
        assert_eq!(config["extra"], 123);
        assert_eq!(
            config["hooks"]["stop"],
            json!([{"command":"other"},{"command":OBSERVE}])
        );
        assert_eq!(config["hooks"]["sessionStart"], json!([{"command":START}]));
        install_hooks(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), once);
        for bad in [
            "broken",
            r#"{"version":2}"#,
            r#"{"version":1,"hooks":{"stop":false}}"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert!(install_hooks(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        }
    }
}
