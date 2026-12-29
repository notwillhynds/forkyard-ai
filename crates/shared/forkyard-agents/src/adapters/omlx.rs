//! oMLX owns inference, authentication and model limits; Claude Code supplies
//! the coding tools and the same hooks/transcripts as our Claude adapter.
use super::claude::ClaudeAdapter;
use crate::{
    AgentAdapter, AgentEventKind, AgentModel, LaunchContext, LaunchPlan, ModelCatalog, UserSetup,
};
use anyhow::{Context, Result, bail, ensure};
use forkyard_core::Provider;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct OmlxAdapter;

impl AgentAdapter for OmlxAdapter {
    fn provider(&self) -> Provider {
        Provider::Omlx
    }
    fn executable_name(&self) -> &'static str {
        "omlx"
    }
    fn npm_packages(&self) -> &'static [&'static str] {
        &[]
    }
    fn update_command(&self) -> &'static str {
        "brew update && brew upgrade jundot/omlx/omlx"
    }
    fn prompt_args(&self, prompt: &str) -> Vec<OsString> {
        let mut args = vec!["launch".into(), "claude".into(), "--".into()];
        args.extend(ClaudeAdapter.prompt_args(prompt));
        args
    }
    fn configure_launch(&self, context: &LaunchContext<'_>, plan: &mut LaunchPlan) -> Result<()> {
        ClaudeAdapter.configure_launch(context, plan)?;
        let mut prefix = vec!["launch".into(), "claude".into()];
        if let Some(model) = context.model.and_then(|options| options.model.as_ref()) {
            prefix.extend(["--model".into(), model.into()]);
        }
        // oMLX 0.6.3+ consumes this separator and forwards everything after it
        // verbatim, including Claude's own separator before a literal prompt.
        prefix.push("--".into());
        plan.args.splice(0..0, prefix);
        Ok(())
    }
    fn takes_model_options(&self) -> bool {
        true
    }
    fn prepare(&self, setup: &UserSetup<'_>) -> Result<()> {
        ClaudeAdapter.prepare(setup)
    }
    fn reclaim(&self, plan: &LaunchPlan, conversation: &str) -> Result<()> {
        // `claude agents/stop` are metadata commands, not model launches.
        let claude = LaunchPlan {
            executable: crate::resolve_executable(ClaudeAdapter.executable_name()),
            ..plan.clone()
        };
        ClaudeAdapter.reclaim(&claude, conversation)
    }
    fn scope_mcp_servers(
        &self,
        plan: &mut LaunchPlan,
        servers: &BTreeMap<&str, bool>,
    ) -> Result<()> {
        ClaudeAdapter.scope_mcp_servers(plan, servers)
    }
    fn list_models(&self, plan: &LaunchPlan) -> Result<ModelCatalog> {
        let home = std::env::home_dir().context("No home folder for oMLX settings")?;
        Connection::load(plan, &home)?.models()
    }
    fn decode_hook(&self, raw: &Value) -> Vec<AgentEventKind> {
        ClaudeAdapter.decode_hook(raw)
    }
    fn transcript_path(&self, raw: &Value) -> Option<PathBuf> {
        ClaudeAdapter.transcript_path(raw)
    }
    fn decode_transcript(&self, raw: &Value, source_id: &str) -> Vec<AgentEventKind> {
        ClaudeAdapter.decode_transcript(raw, source_id)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Settings {
    server: Server,
    auth: Auth,
    tls: Tls,
}

#[derive(Deserialize)]
#[serde(default)]
struct Server {
    host: String,
    port: u16,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8000,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Auth {
    api_key: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tls {
    enabled: bool,
}

struct Connection {
    url: url::Url,
    api_key: Option<String>,
}

fn variable(plan: &LaunchPlan, key: &str) -> Option<OsString> {
    plan.env
        .get(OsStr::new(key))
        .cloned()
        .or_else(|| std::env::var_os(key))
        .filter(|value| !value.is_empty())
}

fn expand_home(path: PathBuf, home: &Path) -> PathBuf {
    path.strip_prefix("~")
        .map_or_else(|_| path.clone(), |rest| home.join(rest))
}

impl Connection {
    fn load(plan: &LaunchPlan, home: &Path) -> Result<Self> {
        // Match oMLX's own settings discovery, including a moved app data root.
        let base = variable(plan, "OMLX_BASE_PATH")
            .map(PathBuf::from)
            .or_else(|| {
                std::fs::read_to_string(home.join("Library/Application Support/oMLX/base-path"))
                    .ok()
                    .filter(|path| !path.trim().is_empty())
                    .map(|path| PathBuf::from(path.trim()))
            })
            .unwrap_or_else(|| home.join(".omlx"));
        let path = expand_home(base, home).join("settings.json");
        let settings: Settings = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("Read oMLX settings at {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(error) => return Err(error).context("Read oMLX settings"),
        };
        let host = variable(plan, "OMLX_HOST")
            .map(|host| host.to_string_lossy().into_owned())
            .unwrap_or(settings.server.host);
        let port = match variable(plan, "OMLX_PORT") {
            Some(port) => port
                .to_str()
                .context("Invalid OMLX_PORT")?
                .parse::<u16>()
                .context("OMLX_PORT must be a port number")?,
            None => settings.server.port,
        };
        ensure!(port != 0, "oMLX needs a nonzero server port");
        let host = host
            .split(',')
            .map(str::trim)
            .find(|host| !host.is_empty())
            .unwrap_or("");
        // oMLX retains a local HTTP listener when TLS is enabled.
        let host = if settings.tls.enabled || matches!(host, "" | "0.0.0.0" | "::" | "[::]") {
            "127.0.0.1"
        } else {
            host
        };
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let mut url = url::Url::parse("http://127.0.0.1")?;
        url.set_host(Some(&host))
            .context("Invalid oMLX server host")?;
        url.set_port(Some(port))
            .map_err(|_| anyhow::anyhow!("Invalid oMLX server port"))?;
        let api_key = variable(plan, "OMLX_API_KEY")
            .map(|key| key.to_string_lossy().into_owned())
            .or(settings.auth.api_key)
            .filter(|key| !key.is_empty());
        Ok(Self { url, api_key })
    }

    fn models(&self) -> Result<ModelCatalog> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        let mut request = client.get(self.url.join("v1/models")?);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().with_context(|| {
            format!(
                "Cannot reach oMLX at {}. Start oMLX, then refresh models",
                self.url
            )
        })?;
        let status = response.status();
        if matches!(status.as_u16(), 401 | 403) {
            bail!(
                "oMLX refused authentication. Check its API key in settings.json or OMLX_API_KEY"
            );
        }
        ensure!(
            status.is_success(),
            "oMLX model list returned HTTP {status}"
        );
        const MAX_CATALOG: u64 = 1024 * 1024;
        let mut bytes = Vec::new();
        response
            .take(MAX_CATALOG + 1)
            .read_to_end(&mut bytes)
            .context("Read oMLX models")?;
        ensure!(
            bytes.len() as u64 <= MAX_CATALOG,
            "oMLX model list is too large"
        );
        catalog(&bytes)
    }
}

fn catalog(bytes: &[u8]) -> Result<ModelCatalog> {
    #[derive(Deserialize)]
    struct Inventory {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
        model_type: Option<String>,
        max_model_len: Option<u64>,
    }
    let inventory: Inventory = serde_json::from_slice(bytes).context("Read oMLX model list")?;
    let models = inventory
        .data
        .into_iter()
        .filter(|model| {
            !model.id.trim().is_empty()
            && matches!(model.model_type.as_deref(), None | Some("llm" | "vlm"))
            // The official Claude launcher requires at least 48K when known.
            && model.max_model_len.is_none_or(|size| size >= 48 * 1024)
        })
        .map(|model| AgentModel {
            name: model.id.clone(),
            id: model.id,
            description: model.max_model_len.map_or_else(
                || "Local model served by oMLX".into(),
                |size| format!("Local model · {size} token context"),
            ),
            efforts: vec![],
        })
        .collect::<Vec<_>>();
    ensure!(
        !models.is_empty(),
        "oMLX has no compatible coding models. Add an LLM or VLM with at least 48K context in oMLX"
    );
    Ok(ModelCatalog {
        models,
        default_efforts: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn inventory_preserves_aliases_and_excludes_non_coding_models() {
        let models = catalog(
            br#"{"data":[
            {"id":"local/coder","model_type":"llm","max_model_len":65536},
            {"id":"vision-alias","model_type":"vlm"},
            {"id":"older-server-model"},
            {"id":"embedding","model_type":"embedding"},
            {"id":"tiny","model_type":"llm","max_model_len":8192},
            {"id":" ","model_type":"llm"}
        ]}"#,
        )
        .unwrap();
        assert_eq!(
            models
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["local/coder", "vision-alias", "older-server-model"]
        );
        assert!(models.models.iter().all(|m| m.efforts.is_empty()));
        assert!(
            catalog(br#"{"data":[]}"#)
                .unwrap_err()
                .to_string()
                .contains("48K")
        );
        assert!(catalog(br#"{"unexpected":[]}"#).is_err());
    }

    fn plan(root: &Path) -> LaunchPlan {
        let mut plan = OmlxAdapter.query_plan(root);
        for (key, value) in [
            ("OMLX_BASE_PATH", root.as_os_str().to_owned()),
            ("OMLX_HOST", "".into()),
            ("OMLX_PORT", "".into()),
            ("OMLX_API_KEY", "".into()),
        ] {
            plan.env.insert(key.into(), value);
        }
        plan
    }

    #[test]
    fn settings_match_omlx_with_environment_overrides_and_no_secret_in_arguments() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("settings.json");
        std::fs::write(
            &path,
            json!({"server":{"host":"0.0.0.0,::","port":8123},
            "auth":{"api_key":"stored-secret"}})
            .to_string(),
        )
        .unwrap();
        let mut plan = plan(root.path());
        let connection = Connection::load(&plan, root.path()).unwrap();
        assert_eq!(connection.url.as_str(), "http://127.0.0.1:8123/");
        assert_eq!(connection.api_key.as_deref(), Some("stored-secret"));
        plan.env.insert("OMLX_HOST".into(), "::1".into());
        plan.env.insert("OMLX_PORT".into(), "8999".into());
        plan.env
            .insert("OMLX_API_KEY".into(), "override-secret".into());
        let connection = Connection::load(&plan, root.path()).unwrap();
        assert_eq!(connection.url.as_str(), "http://[::1]:8999/");
        assert_eq!(connection.api_key.as_deref(), Some("override-secret"));
        assert!(!format!("{:?}", plan.args).contains("secret"));
        std::fs::write(&path, "broken JSON").unwrap();
        assert!(Connection::load(&plan, root.path()).is_err());
    }

    #[test]
    fn settings_follow_the_apps_moved_data_root_and_tls_local_listener() {
        let home = tempfile::tempdir().unwrap();
        let mut plan = plan(home.path());
        plan.env.insert("OMLX_BASE_PATH".into(), "".into());
        let connection = Connection::load(&plan, home.path()).unwrap();
        assert_eq!(connection.url.as_str(), "http://127.0.0.1:8000/");
        assert!(connection.api_key.is_none());
        let app = home.path().join("Library/Application Support/oMLX");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("base-path"), "~/moved\n").unwrap();
        let moved = home.path().join("moved");
        std::fs::create_dir(&moved).unwrap();
        std::fs::write(moved.join("settings.json"), r#"{"server":{"host":"192.0.2.1","port":8124},"tls":{"enabled":true},"auth":{"api_key":"moved-key"}}"#).unwrap();
        let connection = Connection::load(&plan, home.path()).unwrap();
        assert_eq!(connection.url.as_str(), "http://127.0.0.1:8124/");
        assert_eq!(connection.api_key.as_deref(), Some("moved-key"));
        plan.env.insert("OMLX_PORT".into(), "invalid".into());
        assert!(Connection::load(&plan, home.path()).is_err());
    }

    #[test]
    fn listing_authenticates_without_starting_a_model_or_following_redirects() {
        for (status, body, expected) in [
            ("200 OK", r#"{"data":[{"id":"fixture-coder"}]}"#, None),
            (
                "401 Unauthorized",
                "private server details",
                Some("authentication"),
            ),
            ("302 Found", "", Some("HTTP 302")),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    request.push_str(&line);
                }
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nLocation: http://127.0.0.1:1/\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                request
            });
            let connection = Connection {
                url: url.parse().unwrap(),
                api_key: Some("test-key".into()),
            };
            let result = connection.models();
            let request = server.join().unwrap();
            assert!(request.starts_with("GET /v1/models HTTP/1.1\r\n"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-key\r\n")
            );
            if let Some(expected) = expected {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(expected), "{error}");
                assert!(!error.contains("private server details"));
            } else {
                assert_eq!(result.unwrap().models[0].id, "fixture-coder");
            }
        }
    }
}
