# Coding-agent adapters

Every supported agent implements `AgentAdapter` in its own module under
`crates/shared/forkyard-agents/src/adapters/`. `mod.rs` defines the contract, shared launch
setup, and registry. Each adapter owns its CLI arguments,
configuration, hooks or extensions, native event decoding, transcript discovery,
and transcript parsing. Provider-specific settings encoding also belongs there.

oMLX reuses Claude Code's adapter through oMLX's official local-model launcher.

The registry drives the desktop picker, manager `create_session` schema, launch
selection, event decoding, and Windows npm launcher resolution. These consumers
must not grow their own provider lists or parse provider payloads.

The rest of Forkyard asks an adapter instead of checking which agent it has. The
adapter answers how to update its CLI (`update_command`), whether Forkyard turns
off its own update prompt (`hides_update_prompt`), what to set up in the user's
own configuration before a launch (`prepare`), whether its pane is drawn smaller
(`terminal_size_offset`), whether a pasted image path attaches the image
(`attaches_pasted_images`), what a hook must be answered with (`hook_reply`),
and how to switch its MCP servers on or off for one launch (`scope_mcp_servers`).
Add a question to the trait before adding a check for one agent anywhere else.

## Adding an agent

1. Add a persisted `Provider` variant and label in `crates/shared/forkyard-core/src/session.rs`.
   Preserve existing serialized names and aliases.
2. Create `adapters/<agent>.rs`, implement `AgentAdapter`, and register it in
   `adapters/mod.rs`. Keep generated hook/plugin/extension source in that module.
   An agent with more than one file gets a folder, as Codex and Claude have.
3. Add native event/transcript fixtures and include the provider in the contract
   tests. The shared launch test automatically exercises every registered adapter.
4. Document its supported CLI version and any actual provider limitations. Test
   its generated integration against the real CLI, using a local fixture model
   when available.

The required methods cover executable discovery, Windows npm packages, literal
prompt arguments, session-local launch setup, hook decoding, transcript discovery,
and transcript decoding. `launch` supplies the working folder, hook inbox, session
identity, and revocable Forkyard control credentials before calling
`configure_launch`. Keep credentials out of argv. Change the user's own
configuration of an agent only in `prepare`, and only for what a launch cannot
give one session.
An empty prompt opens the interactive CLI without inventing a user turn. Resume
must use the captured provider conversation identifier without replaying the
original task. Additional folder access or instructions belong in the adapter's
launch configuration.

## Behavior contract

| Behavior | Adapter responsibility | Shared responsibility |
| --- | --- | --- |
| Start / resume | CLI configuration, instructions, saved conversation identifier | Project/worktree selection, launch intent |
| Model and effort | Return `takes_model_options` and pass `LaunchContext::model` to the CLI on every launch, resumes included. Return the CLI's catalog in `list_models`, started from `query_plan`; oMLX reads its server's inventory | New-session pickers, validation, persistence |
| Import | Return where it saves conversations from `conversations`, and ask the CLI for them in `list_conversations` | Import dialog, project matching, resume |
| Session identity | Emit `SessionStarted` with the resume identifier | Persist identifier and reconnect |
| Working / done | Emit `TurnStarted` and `TurnFinished` at the outer run boundary | Lifecycle state, attention badges |
| Messages | Normalize user/assistant text with stable IDs; exclude reasoning and tool results | Durable journal, replay, Chat view |
| Tool activity | Normalize call IDs, arguments, results, failure and output updates | Tool display and journal |
| Waiting for input | Emit `NeedsInput` and resume events | Attention state; terminal UI for native PTY dialogs |
| Failures | Emit `Error` for unrecovered failures | Error display and reconnect policy |
| Coordination | Pass the session's control address and token to the agent's shell | The `forkyard` commands, authorization, manager operations, durable questions and answers |
| Input / stop / resize | Use the appropriate transport | PTY paste, keystrokes, process supervision, terminal rendering |

The shared observer uses `transcript_path` on every hook, including late events
when a startup hook was missed. It knows no provider field names. Native event
names are never interpreted in desktop or observer code. Transcript offsets and
stable message IDs prevent duplicate chat rows when reconnecting.

PTY providers reuse the complete existing process/input/observation path without
changes to the supervisor. A provider with a distinct RPC protocol also needs its
own transport module, as Codex has in `crates/forkyard-session-host/src/codex/`.
Codex's app-server currently supports inline native approvals/questions and input
receipts. PTY providers answer native dialogs in Agent → Terminal and use
`forkyard ask-user` for durable replies; the contract does not pretend those protocols
have identical features.

## MCP server scopes

Forkyard can keep an MCP server out of every project but the ones you list. It
reads the lists from its workspace's `settings.json` each time it starts or
reconnects an agent. On macOS the production file is
`~/Library/Application Support/Forkyard/settings.json`.

```json
{
  "scoped_mcp_servers": {
    "codex": {
      "design-tools": ["/Users/example/dev/website"],
      "figma": []
    },
    "claude": {
      "figma": ["/Users/example/dev/website"]
    }
  }
}
```

The first level names the agent: `codex` or `claude`. Under it, each server is
listed by the name that agent knows it by (`codex mcp list`, `claude mcp list`),
with the absolute primary source folder of each Forkyard project it belongs to.
The same rule applies to agents in the source folder and in its linked
worktrees. A server with an empty list is off in every Forkyard project.

Forkyard never edits an agent's own configuration for this. It tells the CLI as
it starts, so what it can do depends on the CLI:

| Agent | In a listed project | Everywhere else |
| --- | --- | --- |
| Codex | Switched on, even when Codex's config leaves it off | Switched off |
| Claude Code / oMLX | Left as Claude Code has it | Refused, so it never starts |

With Codex you can therefore set a server's `enabled` flag to `false` in
`config.toml` and have it only in its Forkyard projects. To use it in a
standalone session, run `codex -c mcp_servers.design-tools.enabled=true`.
A name that Codex's `config.toml` does not define is skipped, because Codex
refuses to start when told about one. Claude Code ignores a name it does not have.

For oMLX sessions, use `omlx` as the settings key. The server names come from
Claude Code.

OpenCode, Pi, Antigravity, Cursor and Grok Build cannot be told this as they start. Listing a server
for one of them makes its sessions fail to start, with a message that says so.
An adapter adds an agent here by answering `scope_mcp_servers`.

## oMLX

Install [oMLX](https://github.com/jundot/omlx) **0.6.3 or later** and Claude Code
on an Apple silicon Mac. Start oMLX and download a tool-capable LLM or VLM with
at least 48K context. In Forkyard's **New session**, choose **oMLX**, then choose
the local model. Refresh the model list after downloading models or starting
the server. A custom model ID can also be entered. Leaving the model at Default
opens oMLX's own model selection in **Agent → Terminal** when needed, including
on resume. Choose an explicit model to keep that choice across launches.

Forkyard starts `omlx launch claude --model MODEL -- ...`. oMLX configures
Claude Code's local API connection, credentials, context limits and timeouts;
Forkyard adds its usual hooks, instructions and scoped commands. The selected
model and conversation ID survive resume. oMLX's saved Opus/Sonnet/Haiku tier
mappings still apply to background tasks and subagents. Native permission
dialogs remain in the terminal. No cloud model subscription is required for
this inference path. One-shot workflow steps currently support only the
standalone Claude and Codex providers.

Model discovery reads `GET /v1/models` without loading a model or sending a
prompt. It excludes non-chat models and models whose reported context is below
48K. oMLX does not advertise effort levels, so the picker offers none.

The connection follows oMLX's configuration: `OMLX_BASE_PATH`, the app's
`~/Library/Application Support/oMLX/base-path`, then `~/.omlx`. Forkyard reads
`server.host`, `server.port` and `auth.api_key` from `settings.json`; `OMLX_HOST`,
`OMLX_PORT` and `OMLX_API_KEY` override those values when present in Forkyard's
environment. The default is `http://127.0.0.1:8000`. API keys never enter command
arguments. The app-installed `~/.omlx/bin/omlx` is discovered even when Forkyard
starts from Finder. Forkyard does not install models or start/stop the shared
oMLX server.

Update the oMLX app with its built-in updater. Homebrew server installations use
`brew update && brew upgrade jundot/omlx/omlx`. Version 0.6.3 is required because
earlier launchers do not reliably forward Claude's argument separator.
See the [official launcher](https://github.com/jundot/omlx/blob/main/omlx/integrations/claude.py)
and [CLI forwarding contract](https://github.com/jundot/omlx/blob/v0.6.3/omlx/cli.py).

## Pi

The Pi adapter targets **Pi 1.5.2 or later** from
[`@earendil-works/pi-coding-agent`](https://github.com/earendil-works/pi).
Install and authenticate Pi normally before selecting **Pi** in New session:

```sh
npm install -g @earendil-works/pi-coding-agent
pi
```

Forkyard loads a session-local JavaScript extension with `--extension`. It appends coordination instructions, and forwards native lifecycle,
tool, and UI-prompt events into the hook inbox. Completed message text comes from
Pi's durable session transcript. Native dialogs and streaming model text remain
available in Pi's embedded terminal. The saved absolute session-file path is used
with `--session` on reconnect, including sessions created by Pi's own new/resume/fork
commands. Pi keeps its normal model selection, credentials, tools, and permissions.

`agent_end` and `turn_end` are intermediate boundaries. Only `agent_settled` marks
completion; retries or queued follow-ups must not make Forkyard report idle early.
Model errors are reported after settlement, so a recovered retry does not fail the
session. Hook files are atomically published with restrictive permissions and a
sequence number; large tool payloads are bounded to the observer's size limit.
The extension only observes events and never approves or blocks tools.

The implementation follows Pi's [extension API](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md)
and [CLI contract](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/cli.md).

## Antigravity CLI

Install and sign in to `agy` before selecting **Antigravity** in New session.
Forkyard uses Antigravity CLI 1.5.4 or later for native hook event names and tool
call IDs. Forkyard loads the hook and rule configuration from a stable
directory for each session. Antigravity remembers that directory along with the
conversation ID, which Forkyard uses to reconnect.

Native hooks track model and tool activity. The `Stop` hook signals completion
after the CLI reports that background work has settled. Forkyard Chat reads user
and assistant messages from the conversation transcript. Respond to Antigravity
permission and setup prompts in **Agent → Terminal**. Forkyard questions go through
`forkyard ask-user` in the agent's shell.

See [Antigravity hooks](https://antigravity.google/docs/hooks) and the
[CLI reference](https://antigravity.google/docs/cli/reference/).

## Cursor

Choose **Cursor** to run the interactive `cursor-agent` CLI. Forkyard uses that
name because both Cursor and Grok Build can install an `agent` alias.
Check `cursor-agent --version` and `cursor-agent status` in a terminal. The adapter
targets the standalone Cursor Agent CLI with interactive chat and hooks
(2026.03.11-6dfa30c). A worker-only command cannot run these sessions.

Cursor loads hooks from its user or project settings. On the first launch,
Forkyard adds guarded entries to `~/.cursor/hooks.json`, keeping existing hooks
and leaving the checkout alone. Only a Forkyard launch supplies the helper
and context paths. The start hook provides session instructions and the other
hooks report turns, tools and the path of Cursor's JSONL transcript. To remove
the integration, remove the entries containing `FORKYARD_CURSOR_HELPER`.
Starting another Cursor session in Forkyard adds them again.

Cursor accepts a model ID, uses the first project folder as its workspace and
resumes with `--resume` and the saved chat ID. Cursor skips the start hook on
resume, so start a new chat to pick up changes to Forkyard's instructions.
Cursor uses Forkyard's shell commands.
The CLI has no per-session switch for the legacy Forkyard MCP server.

## Grok Build

Install [Grok Build](https://docs.grok.com/build/overview) and sign in with
`grok login` if needed. The adapter targets `grok` 1.0.121. It passes Forkyard
instructions with `--rules` and loads a private [hook plugin](https://docs.grok.com/build/features/hooks)
for each launch. A dedicated process keeps the session's hook inbox and
credentials separate from other sessions. Accept folder trust in the terminal
before expecting hooks to report activity.

Grok restores the original instructions and additional folders on resume.
Start a new session to pick up changes to either. Chat reads user and
assistant text from `updates.jsonl`. Only the
outer turn updates the dashboard. Grok's model list supplies IDs. The picker
offers [reasoning levels](https://docs.grok.com/developers/model-capabilities/text/reasoning)
for known models.

## Validation

```sh
cargo test --locked --workspace
# Executes the exact generated Pi extension against a Node fixture, for both roles:
cargo test --locked -p forkyard-agents pi_extension -- --ignored
```

Rust tests cover all providers' launch/resume behavior, prompt and credential
handling, persisted provider names, native event normalization, Pi transcript
replay, manager availability, and Windows npm argument forwarding. The opt-in
extension test requires Node.js but no model credentials or network service.
