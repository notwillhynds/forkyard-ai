//! Opt-in contract check against the installed oMLX CLI. Both its server and
//! Claude executable are fixtures: no inference, user settings or credentials.
#![cfg(unix)]

use forkyard_agents::{LaunchContext, adapter, resolve_executable};
use forkyard_core::{ModelOptions, Provider};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires oMLX 0.6.3+ and Python 3; uses no model"]
fn installed_omlx_forwards_claude_launch_and_resume() {
    let root = tempfile::tempdir().unwrap();
    let server = r#"
import json
from http.server import BaseHTTPRequestHandler,HTTPServer
class Handler(BaseHTTPRequestHandler):
 def do_GET(self):
  if self.path!='/health' and self.headers.get('Authorization')!='Bearer fixture-key':
   self.send_error(401); return
  with open('requests.txt','a') as f:f.write(self.path+'\n')
  bodies={
   '/health':{'status':'ok','default_model':'local/coder'},
   '/v1/models':{'data':[{'id':'local/coder','model_type':'llm','max_model_len':131072}]},
   '/v1/models/status':{'models':[{'id':'local/coder','model_type':'llm','max_context_window':131072,'max_tokens':8192}]}}
  data=json.dumps(bodies[self.path]).encode()
  self.send_response(200);self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
 def log_message(self,*args):pass
server=HTTPServer(('127.0.0.1',0),Handler)
print(server.server_port,flush=True)
server.serve_forever()
"#;
    let mut server = Server(
        Command::new(resolve_executable("python3"))
            .args(["-u", "-c", server])
            .current_dir(root.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut port = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let port: u16 = port.trim().parse().unwrap();
    std::fs::write(
        root.path().join("settings.json"),
        json!({
            "server":{"host":"127.0.0.1","port":port},"auth":{"api_key":"fixture-key"}
        })
        .to_string(),
    )
    .unwrap();
    let fake = root.path().join("claude");
    std::fs::write(
        &fake,
        r#"#!/usr/bin/env python3
import json,os,sys
print(json.dumps({'args':sys.argv[1:], 'env':{key:os.environ.get(key) for key in [
 'ANTHROPIC_BASE_URL','ANTHROPIC_MODEL','ANTHROPIC_AUTH_TOKEN','ANTHROPIC_API_KEY',
 'FORKYARD_CONTROL_TOKEN','FORKYARD_ROLE']}}))
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut paths = vec![root.path().to_owned()];
    paths.extend(forkyard_agents::search_paths());
    let path = std::env::join_paths(paths).unwrap();
    let folders = vec![root.path().to_owned()];
    let options = ModelOptions {
        model: Some("local/coder".into()),
        reasoning_effort: None,
    };
    let commands = vec!["forkyard guide".into()];
    let prompt = "--model is literal data; $(printf unsafe)\nsecond line";
    for resume_id in [None, Some("00000000-0000-4000-8000-000000000001")] {
        let mut plan = adapter(Provider::Omlx)
            .launch(&LaunchContext {
                session_id: uuid::Uuid::new_v4(),
                folders: &folders,
                prompt: if resume_id.is_some() { "" } else { prompt },
                instructions: "Fixture instructions",
                resume_id,
                helper: &root.path().join("forkyard"),
                session_state_directory: root.path(),
                session_directory: root.path(),
                control_address: "127.0.0.1:1",
                control_token: "fixture-capability",
                manager: false,
                mcp: false,
                commands: &commands,
                model: Some(&options),
            })
            .unwrap();
        plan.env.extend([
            ("PATH".into(), path.clone()),
            ("OMLX_BASE_PATH".into(), root.path().into()),
            ("OMLX_HOST".into(), "127.0.0.1".into()),
            ("OMLX_PORT".into(), port.to_string().into()),
            ("OMLX_API_KEY".into(), "fixture-key".into()),
        ]);
        adapter(Provider::Omlx)
            .scope_mcp_servers(&mut plan, &[("figma", false)].into())
            .unwrap();
        let models = adapter(Provider::Omlx).list_models(&plan).unwrap();
        assert_eq!(models.models[0].id, "local/coder");
        let output = plan
            .command()
            .unwrap()
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let result: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        let args = result["args"].as_array().unwrap();
        assert_eq!(
            result["env"]["ANTHROPIC_BASE_URL"],
            format!("http://127.0.0.1:{port}")
        );
        assert_eq!(result["env"]["ANTHROPIC_MODEL"], "local/coder");
        assert_eq!(result["env"]["ANTHROPIC_AUTH_TOKEN"], "fixture-key");
        assert_eq!(result["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(
            result["env"]["FORKYARD_CONTROL_TOKEN"],
            "fixture-capability"
        );
        assert_eq!(result["env"]["FORKYARD_ROLE"], "worker");
        let settings = args.iter().position(|arg| arg == "--settings").unwrap();
        let settings: Value = serde_json::from_str(args[settings + 1].as_str().unwrap()).unwrap();
        assert!(settings["hooks"].is_object());
        assert_eq!(
            settings["deniedMcpServers"],
            json!([{"serverName":"figma"}])
        );
        let model = args.iter().position(|arg| arg == "--model").unwrap();
        assert_eq!(args[model + 1], "local/coder");
        if let Some(id) = resume_id {
            let resume = args.iter().position(|arg| arg == "--resume").unwrap();
            assert_eq!(args[resume + 1], id);
            assert!(!args.iter().any(|arg| arg == "--" || arg == prompt));
        } else {
            assert_eq!(&args[args.len() - 2..], &[json!("--"), json!(prompt)]);
        }
    }
    let requests = std::fs::read_to_string(root.path().join("requests.txt")).unwrap();
    assert!(
        requests
            .lines()
            .all(|path| matches!(path, "/health" | "/v1/models" | "/v1/models/status"))
    );
}
