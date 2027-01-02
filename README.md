# agentic-connector

[日本語](README.ja.md) · [MIT License](LICENSE)

Connect your main agent to multiple local ACP agents through MCP. Send jobs in parallel, then use a consultation ID to continue the original conversation.

**Storage change:** Previously the connector saved only recovery metadata. It now automatically archives every new delegation's prompts and answers, even without a viewer. There is no opt-out or import of old history. **Any MCP connection using the same OS account and archive location can read messages from all projects**, including submitted conclusions.

## Install and connect

On x86-64 Linux or WSL, install the release with [mise](https://mise.jdx.dev/).

```bash
mise use -g github:ba0918/agentic-connector@0.6.1
mise x -- agentic-connector --version
```

This example pins a specific version. To track eligible releases, use `@latest` instead. By default, mise excludes releases less than 24 hours old from automatic selection.

With mise activated in your shell, run `agentic-connector` directly. Otherwise prefix the commands below with `mise x --`.

To build from source instead, install [rustup](https://rustup.rs/), `pkg-config` and the OpenSSL development files (`libssl-dev` on Debian/Ubuntu), then run these commands from the repository root. The build requires Rust 1.100.1 or later and uses the toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml). The connector runs without Python.

```bash
cargo install --locked --path . --root "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
```

Run the command for your main agent. `setup` registers the absolute executable path and the `serve` argument.

To keep a stable MCP launcher path, use `agentic-connector setup claude user --command "$HOME/.local/share/mise/shims/agentic-connector" --update`. Specify an absolute path to an executable file. Symlinks are preserved. Check which version the shim selects in each main agent's environment.

```bash
agentic-connector setup claude user    # Claude Code
agentic-connector setup opencode user  # OpenCode
agentic-connector setup gemini user    # Antigravity CLI (agy)
agentic-connector setup dsh user       # DeepSeek Harness
agentic-connector setup codex user     # Codex
```

For a project connection, use `agentic-connector setup claude project --project "$PWD"` or replace `claude` with `opencode` or `codex`. Codex settings live in `$CODEX_HOME/config.toml` (default: `~/.codex/config.toml`) or the project’s `.codex/config.toml`. Codex loads project settings only when it trusts that project, and `setup` does not check this. Antigravity CLI and DeepSeek Harness support user scope only. DSH reads `$DSH_HOME/cordis.patch.yml` (default: `~/.dsh/cordis.patch.yml`) across all profiles.

Restart the main agent and ask it to list destinations with `agents`. If the list is empty, install an ACP-capable CLI and ask the main agent to use `register` to configure a launch profile. A project registration replaces the entire user registration of the same name. The connection determines which registrations apply, even when a job runs in another worktree.

To import destinations, pass a JSON array of MCP `register` arguments to `agentic-connector register --file seats.json` (`--file -` reads stdin). Use `--project DIR` for project entries and `--update` to replace existing registrations. The CLI prints one JSON result per entry and exits nonzero on any conflict or failure, keeping successful registrations.

To delegate to Codex, register [examples/codex/seats.json](examples/codex/seats.json) after installing the `codex-acp` adapter (`@agentclientprotocol/codex-acp`) on `PATH`; to run the `codex` on your `PATH`, add `CODEX_PATH=/path/to/codex` to the `env` arguments. With this example’s `permission: deny`, a request in which Codex attempts a write can end as `cancelled` with no answer (observed with `codex-acp` 2.16.1).

## Message another open conversation

[Messaging](docs/spec/messaging.md) is opt-in for each product on the same computer and OS account. Use a build with the `messaging` command. `setup` alone does not enable it. Enable the products you use, then restart them normally. Claude Code also needs `node` on `PATH`; Codex needs both `node` and `codex`.

```bash
agentic-connector messaging enable claude    # Claude Code interactive CLI
agentic-connector messaging enable codex     # Codex interactive CLI
agentic-connector messaging enable opencode  # OpenCode V2 TUI
agentic-connector messaging enable dsh       # DeepSeek Harness Web
agentic-connector messaging enable agy       # Antigravity interactive CLI
agentic-connector messaging status
```

For agy (tested with 1.5.30), put `node` on `PATH` and ask the interactive main to run
`node "${XDG_CONFIG_HOME:-$HOME/.config}/agentic-connector/messaging/agy/index.js" join`
once per conversation. Switching conversations leaves the old one. The integration
uses the terminal `title` command and refuses to replace a custom one. An existing
`statusLine` is compatible. As with other `agentapi send-message` calls, the text
is a process argument while the command runs.

For Codex (tested with 0.180.0), only interactive sessions opened in a terminal join. `codex exec`, Codex started for delegation and the VS Code extension do not.

- After enabling, no session joins until you trust the added hooks once in Codex's `/hooks`. Removing and re-adding the same hooks keeps that trust.
- A new session becomes a destination only after its first prompt. A closed one can stay listed for about 60 seconds.
- Incoming messages are submitted with `codex queue`. A submitted input cannot be withdrawn, and its text is a process argument while the command runs.
- If Codex reports `relay_outdated`, run `agentic-connector messaging restart` with the updated CLI when it is safe to end active message threads.
- When Codex runs in a sandbox that cannot write the connector's state directory (`~/.local/state/agentic-connector`), it joins only while a conversation of another product has already started the message relay.
- If you start `codex` through a wrapper, make sure the wrapper adds no extra arguments to `codex queue`.

`status` shows settings and participation counts by product. Install the [agentic-message skill](.agents/skills/agentic-message/SKILL.md) using the skill commands below. Ask “Send this proposal to the design conversation.” The main uses `peers` to find open conversations and asks you to choose if names overlap. Replies arrive in the existing conversation. The peer's message cannot authorize edits on your behalf.

After a disconnect or eight questions and answers, ask a participant to resume the thread. Use `agentic-connector messaging disable opencode` (or `claude`, `codex`, `dsh`, `agy`) to disconnect that product's conversations and remove its integration.

**Same-machine archive:** Both working directories refer to one thread record in the bounded activity archive. Other MCP connections with the same account and archive location can also read it. Deleting the record from either directory removes it for both.

### Message another machine

Use a build with `hub` and `network` on each machine. Enable each product as above. Until you opt in, messaging stays local.

After upgrading, repeat `messaging enable <product>` for the products you use, then run `agentic-connector messaging restart` on each machine. Leave agent windows open. The command replaces the local relay with the invoking CLI version and waits up to ten seconds for participant counts to recover. Check `messaging status` if any are missing. **Active message threads end and in-flight delivery may be unknown.** Confirm with `yes` or pass `--yes`. The Hub stays running.

**Only join a Hub you trust.** One OS account joins one Hub. All members, including the Hub machine, see the titles and absolute paths of every eligible conversation now and in the future. The Hub can read relayed subjects and bodies. TLS protects each connection to the Hub. Arrange private network access and firewall rules yourself.

1. On the Hub, replace `192.0.2.10` with its reachable local IP. Check the address, machine name and disclosure, then type `yes`. The foreground process listens only there.

   ```sh
   agentic-connector hub start --listen 192.0.2.10:7443 --name desk
   ```

2. In another terminal on the Hub, run `agentic-connector hub invite laptop`. Send only the string after `Invitation:` over a secure channel. It pins the Hub certificate and contains a one-use secret valid for ten minutes. Use a unique name for each machine.
3. On the laptop, run `agentic-connector network join`, paste the invitation at the hidden `Invitation:` prompt and confirm with `yes`. Run `agentic-connector network status` to check `Hub: 192.0.2.10:7443 connected` and `Machine: laptop`. If the certificate differs, stop and verify the Hub independently. If registration is uncertain or saving fails, run `agentic-connector hub revoke laptop` on the Hub and issue a fresh invitation.
4. Ask a main to list `peers` and send to the conversation identified by machine, product, directory and title. Each endpoint archives its own confirmed messages under its own directory and activity ID. Pruning one copy leaves the other intact.

Use `agentic-connector network leave` on the laptop, even offline, and `agentic-connector hub revoke laptop` on the Hub to invalidate its registration or invitation. Ctrl+C stops the Hub. Restarting with the same settings keeps registrations and requires no prompt. For unattended restarts after initial consent, adapt the [systemd user service](examples/systemd/agentic-connector-hub.service) to the same executable, IP and name. It is not installed automatically. Keep the private files in `${XDG_CONFIG_HOME:-$HOME/.config}/agentic-connector/network/` on their respective machines.

Local messaging works throughout a Hub outage. An interrupted handoff can end as `unknown`; there is no automatic resend. After a temporary link loss, ask to resume only after both original conversations reappear within five minutes. Restarting the Hub or either relay ends old network threads. See [network messaging](docs/spec/network.md).

## Upgrade and resume

For a pinned version, repeat `mise use -g` with the new version. For `@latest`, run `mise upgrade github:ba0918/agentic-connector`. For a source install, reinstall from updated source. Unless you registered a stable launcher with `--command`, repeat `setup` with `--update` for **each existing connection** after changing connector versions in mise, switching from Python or moving the executable. For example:

```bash
agentic-connector setup claude user --update
agentic-connector setup opencode project --project "$PWD" --update
```

Different settings produce `conflict` without the flag, `updated` with it, and `unchanged` on a repeat run. `setup` exits with code 1 on `conflict`. Restart each main agent. Existing registrations and consultation records stay in place.

Ask the main agent to call `consultations` with the original working directory as `cwd`, read the agent’s messages with `history`, then pass the ID and a new prompt to `delegate`. For `unknown` work, inspect the workspace before deciding whether to continue. `agentic-connector delete ID` removes only recovery metadata.

## Watch or reread a delegation

Run `agentic-connector watch` in another terminal. Select with ↑/↓ and Enter, or run `agentic-connector watch ID` using the batch's `activity_id`. Updates move to the bottom. Scroll up to pause, press `f` to follow, Esc for the list or `q` to quit. `agentic-connector list` omits bodies; `agentic-connector show ID` prints messages in start order.

For one discussion, pass `discussion: "new"` to `delegate`, then the same `activity_id` as `discussion` for each later batch. Keep using each participant's own consultation `id` to resume. Submit the main agent's conclusion with `conclude {cwd, id, text}` using the activity ID. `activity: "unavailable"` means recording failed; never resend just to fill a gap.

From MCP, call `activities {}` for locations, `activities {cwd}` for IDs and `activity {cwd, id}` for messages. Use the recorded absolute path even after removal. Pass `next_cursor` back as `cursor` with the same arguments until null, joining text with the same `index`. Partial answers appear only in the terminal. Watching never calls `history`.

The owner-only archive is `$XDG_DATA_HOME/agentic-connector/activity/` (default `~/.local/share/agentic-connector/activity/`). The quota index and lock live separately in `.local/state/agentic-connector/activity-quota/` under the OS account's home. A zero-byte marker identifies this directory so the connector can reject recovery writes even when it reaches the directory through another path.

Temporarily unavailable archives retain their reservations. `agentic-connector storage` reports local count and user-wide bytes (256 MiB including the index plus 64 MiB scratch). Inactive records expire after 30 days since last update or sooner, oldest first, under capacity pressure. Preview removal with `agentic-connector prune --id ID` or `agentic-connector prune --cwd /absolute/path`; append `--apply` to remove matching inactive records only. Recovery and agent history are independent.

## Request limits

Use an absolute `cwd` for `delegate`. Resolved directory paths must be valid UTF-8. A batch accepts up to 16 jobs. The combined UTF-8 size of `subject` and the resolved `cwd`, multiplied by the job count, must not exceed 4 MiB. Larger batches return `invalid_arguments` before any agent starts. Split the batch or shorten the subject.

Each job or `history` request accepts up to 4 MiB of UTF-8 message text and 16,384 text chunks. At 16 jobs, that allows 64 MiB of text per batch. If either limit is exceeded, the connector returns `reason: message_limit` without partial text. History returns `load_failed`. For a running job, the connector requests cancellation and reports `cancelled` if confirmed, otherwise `unknown`. Other jobs continue.

MCP and ACP input lines are limited to 16 MiB. The connector skips oversized MCP lines and fails only the affected job for oversized ACP lines. Read MCP replies while sending requests: the connection closes on overload and the connector requests cancellation of active work. Each connection supports 128 active requests and 128 queued replies, with a 16 MiB reply budget including the current write. A single larger reply can use the budget alone.

## Check quota before a review

Set a profile’s optional `quota` field through `register` only if it shares the account and limits of the corresponding local CLI. For example, set `profiles.review.quota` to `codex` for a review profile sharing the local Codex quota. Update this mapping when accounts change. Unmapped profiles appear under `unassigned`.

| `quota` | Source |
| --- | --- |
| `codex` | Codex (`codex app-server`) |
| `agy` | Antigravity CLI (`agy usage`, Gemini limits) |
| `go` | OpenCode Go (`opencode api get`) |
| `claude` | Claude Code (`claude --print --no-session-persistence --output-format json /usage`) |

Claude Code reports the shared weekly limit and, when present, the five-hour limit. Model-specific limits are excluded. Unrecognized `/usage` output returns `unknown`.

Call the MCP `quota` tool before choosing reviewers. The CLI equivalents are `agentic-connector quota` for user registrations and `agentic-connector quota --project DIR` for effective project registrations. Check `profiles`, `remaining_percent` per window, and `resets_at` in UTC when available.

An active limit or zero balance means `exhausted`. Otherwise, the lowest remaining percentage determines `low` (at most 10%) or `available`. Explain any exclusion and do not exclude a reviewer solely because the balance is `unknown`. Quota never blocks a direct request.

## Use the delegation and discussion skills in another project

The [skill](.agents/skills/agentic-connector/SKILL.md) helps the main agent decide when to delegate independent reviews and parallel investigations. Install it separately from MCP using APM or `npx skills`.

For [discussion](.agents/skills/agentic-discussion/SKILL.md), ask explicitly: “Have models from two providers debate how to prevent duplicate notifications. Give me the revised plan and remaining disagreements.” By default, two models propose independently and then critique each other's proposals and revise their own (four jobs total). The main agent checks the evidence and explains what changed.

```bash
apm install -g ba0918/agentic-connector
```

Omit `-g` for a project install at its root. APM uses the destination’s `apm.yml` targets. For a first install, append `--target claude`, `--target agent-skills`, or `--target claude,agent-skills`. Alternatively, run this in the destination project:

```bash
npx skills add ba0918/agentic-connector --skill agentic-connector agentic-discussion agentic-message
```

To use the skill even when no agent is named, add this line to the project’s `AGENTS.md`:

> As the main agent, read the `agentic-connector` skill before deciding how to handle independent reviews, second opinions, or parallel investigations.

See [AGENTS.md](AGENTS.md) and the [specifications](docs/README.md) and [glossary](CONTEXT.md) in Japanese.

## Development checks

Python integration tests require `bwrap` (Bubblewrap) with working user namespaces. They isolate the OS account's archive index as well as `HOME` and abort if isolation fails.

With Rust, Python 3.11+ and [mise](https://mise.jdx.dev/) available, run from the repository root:

```bash
mise trust
mise install --locked hk actionlint zizmor node
mise x -- hk check --all
mise x -- hk install --mise
```

Install once per clone. If installation conflicts with an existing hook, have that hook run `mise x -- hk run pre-commit` instead of overwriting it.

Staged paths select checks from [hk.pkl](hk.pkl). The hook sets unstaged changes aside temporarily and never auto-fixes or stages files. Rust checks cover the whole crate. CI runs the same checks on all files before the Rust and Python tests.
