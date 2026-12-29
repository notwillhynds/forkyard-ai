//! Cursor and Grok Build both have a read-only `models` command. Their lists
//! are printed for a terminal, in the order each CLI recommends.
use crate::{AgentModel, EffortLevel, LaunchPlan, ModelCatalog, process};
use anyhow::{Context, Result, ensure};
use std::time::Duration;

fn listing(plan: &LaunchPlan, command: &str, args: &[&str]) -> Result<String> {
    let mut plan = plan.clone();
    plan.args.extend(args.iter().map(std::ffi::OsString::from));
    plan.env.insert("NO_COLOR".into(), "1".into());
    let bytes = process::query(&plan, command, Duration::from_secs(15))?;
    let text = std::str::from_utf8(&bytes).context("Read the model list")?;
    // Cursor redraws its loading message with CSI sequences even through a pipe.
    let mut plain = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.next_if_eq(&'[').is_some() {
            chars.find(|c| ('@'..='~').contains(c));
        } else {
            plain.push(c);
        }
    }
    Ok(plain)
}

pub(super) fn cursor(plan: &LaunchPlan) -> Result<ModelCatalog> {
    let list = listing(
        plan,
        "`cursor-agent models`",
        &["--disable-auto-update", "models"],
    )?;
    let mut catalog = ModelCatalog::default();
    for line in list
        .lines()
        .map(str::trim)
        .skip_while(|line| !line.starts_with("Available models"))
        .skip(1)
        .take_while(|line| !line.starts_with("Tip:"))
    {
        let line = [" (current, default)", " (current)", " (default)"]
            .into_iter()
            .find_map(|suffix| line.strip_suffix(suffix))
            .unwrap_or(line)
            .trim_end();
        let (id, name) = line.split_once(" - ").unwrap_or((line, line));
        let id = id.trim();
        if id.is_empty() || id.starts_with('-') || id.contains(char::is_whitespace) {
            continue;
        }
        catalog.models.push(AgentModel {
            id: id.into(),
            name: name.trim().into(),
            ..Default::default()
        });
    }
    ensure!(
        !catalog.models.is_empty(),
        "Cursor did not return any models for this account."
    );
    Ok(catalog)
}

pub(super) fn grok(plan: &LaunchPlan) -> Result<ModelCatalog> {
    let list = listing(plan, "`grok models`", &["--no-auto-update", "models"])?;
    let mut catalog = ModelCatalog::default();
    for line in list
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "Available models:")
    {
        let Some(entry) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) else {
            continue;
        };
        let Some(id) = entry.split_whitespace().next() else {
            continue;
        };
        // `grok models` lists IDs only. Offer known effort levels without
        // assuming an unfamiliar model supports a reasoning control.
        let levels: &[&str] = match id.strip_suffix("-build-fast").unwrap_or(id) {
            "grok-4.7" | "grok-4.6" => &["low", "medium", "high", "xhigh"],
            "grok-4.5" => &["low", "medium", "high"],
            "grok-4.3" => &["none", "low", "medium"],
            _ => &[],
        };
        let efforts: Vec<_> = levels
            .iter()
            .map(|id| EffortLevel {
                id: (*id).into(),
                ..Default::default()
            })
            .collect();
        if line.starts_with("* ") {
            catalog.default_efforts = efforts.clone();
        }
        catalog.models.push(AgentModel {
            id: id.into(),
            name: id.into(),
            efforts,
            ..Default::default()
        });
    }
    ensure!(
        !catalog.models.is_empty(),
        "Grok Build did not return any models for this account."
    );
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refuse to run anything but the expected metadata command.
    fn fixture(folder: &std::path::Path, args: &[&str], output: &str) -> LaunchPlan {
        let mut plan = crate::shell_plan(folder);
        plan.executable = if cfg!(windows) { "python" } else { "python3" }.into();
        let script = format!(
            "import sys\nassert sys.argv[1:] == {args:?}\nprint({})",
            serde_json::json!(output)
        );
        plan.args = vec!["-c".into(), script.into()];
        plan.env.insert("PYTHONIOENCODING".into(), "utf-8".into());
        plan
    }

    #[test]
    fn cursor_shows_names_without_status_or_loading_text() {
        let dir = tempfile::tempdir().unwrap();
        let output = "\x1b[2K\x1b[GLoading models…\n\x1b[2K\x1b[1A\x1b[2K\x1b[GAvailable models\n\n\
            auto - Auto  (current, default)\n\x1b[36msonnet-4-thinking\x1b[0m - Sonnet 4 (Thinking)\n\
            custom-id\n\nTip: use --model <id> to switch.";
        let args = ["--disable-auto-update", "models"];
        let catalog = cursor(&fixture(dir.path(), &args, output)).unwrap();
        assert_eq!(catalog.models.len(), 3);
        assert_eq!(catalog.models[0].name, "Auto");
        assert_eq!(catalog.models[1].id, "sonnet-4-thinking");
        assert_eq!(catalog.models[1].name, "Sonnet 4 (Thinking)");
        assert_eq!(catalog.models[2].id, "custom-id");
        assert!(catalog.models.iter().all(|model| model.efforts.is_empty()));
        assert!(
            cursor(&fixture(
                dir.path(),
                &args,
                "No models available for this account."
            ))
            .is_err()
        );
    }

    #[test]
    fn grok_uses_the_default_models_effort_levels_and_keeps_unfamiliar_ids() {
        let dir = tempfile::tempdir().unwrap();
        let output = "You are logged in with grok.com.\n\nDefault model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n  - grok-4.7-build-fast\n  - grok-4.5\n  - another";
        let catalog = grok(&fixture(
            dir.path(),
            &["--no-auto-update", "models"],
            output,
        ))
        .unwrap();
        assert_eq!(catalog.models.len(), 4);
        assert_eq!(catalog.models[0].id, "grok-4.7");
        assert_eq!(catalog.default_efforts, catalog.models[0].efforts);
        assert_eq!(catalog.default_efforts.last().unwrap().id, "xhigh");
        assert_eq!(catalog.models[1].id, "grok-4.7-build-fast");
        assert_eq!(catalog.models[2].efforts.last().unwrap().id, "high");
        assert_eq!(catalog.models[3].id, "another");
        assert!(catalog.models[3].efforts.is_empty());
    }
}
