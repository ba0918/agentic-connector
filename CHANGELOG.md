# Changelog

## [Unreleased]

## [0.6.1] - 2027-01-02

### Added

- `agentic-connector messaging restart` switches the local relay to the running CLI version without closing agent windows. It asks for confirmation because active message threads end and in-flight delivery may be unknown. Use `--yes` to skip the prompt.

## [0.6.0] - 2027-01-02

### Added

- Open conversations on different machines can exchange messages through a trusted TLS Hub. Joining is optional. All members can see the titles and absolute paths of eligible conversations, and the Hub can read relayed messages. Each endpoint keeps its own archive. Local messaging still works offline.
- `peers` now identifies the calling product and its machine (when known) in `self`, keeping `items` exclusively for other conversations.
- Delegation results keep the full `answer` and include `last_message_start` when the final nonblank message starts partway through the answer and ACP message IDs establish its boundary. The offset counts UTF-8 bytes.

### Changed

- Default source builds require `pkg-config` and OpenSSL development files. The Linux release binary includes OpenSSL.

## [0.5.2] - 2026-12-28

### Fixed

- Follow-ups no longer fail with `model_mismatch` when the agent reopens a session on a different model but still offers the registered one, as Claude Code's adapter does by returning to its default. The connector now requests the registered model once and sends the follow-up only after confirming the switch. Earlier versions did this only for new sessions.

## [0.5.1] - 2026-12-27

### Fixed

- `messaging enable` and `messaging disable` now report the affected path and the reason for a conflict on stderr without printing settings.
- `register --file` now reports the `agents.toml` path and the TOML error location or the invalid registration's scope and name on stderr.
- Reading `agents.toml` now reports an error when it is a FIFO, a device or another non-regular file, or a symbolic link to one, instead of reading it. Earlier versions waited indefinitely on a FIFO.
- `setup opencode --update` preserves comments inside the connector entry in `opencode.json` and `opencode.jsonc`.
- `setup` now reports the affected path and the reason for a conflict on stderr without printing settings. It still prints `conflict` on stdout and exits with code 1.
- `setup claude`, `setup gemini` and `setup opencode` now treat a settings file they cannot parse as JSON as a conflict: they print `conflict` on stdout and report the path on stderr, with the line and column of a syntax error. The message no longer quotes invalid Unicode escapes from the file. The same applies when the file is not valid UTF-8, including for `setup dsh`, or when the connector cannot be added because the top level of the file or a key that should contain the entry is not an object. Earlier versions exited with code 1 without printing `conflict` or the path in these cases.
- Preserve comments and the formatting and order of other registrations in `agents.toml`.
- `register` now refuses to write to an `agents.toml` that is a symbolic link and reports `registry_symlink`, leaving the link and its target intact. Earlier versions replaced the link with a regular file. Identical registrations still return `unchanged` and conflicting ones `conflict`.
- `register` can now report `unsafe_registry_edit` when it cannot edit `agents.toml` without changing other content. It leaves the file unchanged.
- Preserve large integers, key order and formatting in Claude Code, agy and OpenCode settings when enabling or disabling messaging.
- `messaging disable` now removes the objects and arrays that `messaging enable` created in Claude Code, agy and OpenCode settings instead of leaving them empty. Containers created by 0.5.0 or earlier are still left empty.

## [0.5.0] - 2026-12-25

### Added

- Interactive Codex CLI sessions can exchange proposals with other open conversations through `agentic-connector messaging enable codex`. Trust the added hooks once in Codex's `/hooks`; a new session joins at its first prompt, and a resumed one when Codex reports its start. `codex exec`, delegated Codex and the VS Code extension do not join. After updating from an earlier release, close every open conversation that uses messaging before reopening any: until the previous message relay has ended, Codex cannot join and its message tools return `relay_outdated`.

## [0.4.0] - 2026-12-24

### Added

- `setup codex user` and `setup codex project --project DIR` add the connector to Codex's `config.toml`, keeping existing comments and settings. Codex loads project settings only for trusted projects.
- Delegate to Codex through the `codex-acp` adapter. Model IDs that carry the thinking level in brackets, such as `gpt-6.3-astra[high]`, are now verified and selected instead of failing with `model_mismatch`. See `examples/codex/seats.json`.

## [0.3.0] - 2026-12-14

### Changed

- **BREAKING:** `setup` now exits with code 1 on conflicts. It still prints `conflict` on stdout. Scripts should handle this exit code before continuing.

### Fixed

- Reject new permission requests during cancellation and isolate duplicate in-flight MCP request IDs. Shut down ACP wrappers and their process group together.
- Keep idle tracking responsive during streamed answers by limiting repeated recovery writes. Bound the memory used to recognize replayed progress events.
- Preserve existing settings permissions, refuse to replace symlinks and avoid leaving setup lock files in project directories.
- Keep activity listings usable during pruning, reduce idle watch scans and preserve indentation in terminal output.
- Fall back to legacy model switching on resume when the ACP model option ID is empty.
- `serve` gives pending registrations and queued responses a bounded interval to finish after stdin closes, while still cancelling delegated work immediately.

### Added

- `register --file PATH` imports a JSON array of MCP registrations, reporting one JSON result per line. Pass `--update` to replace conflicting entries.
- `setup --command PATH` stores a stable absolute MCP launcher path, including a mise shim or symlink.
- Use `agentic-connector messaging enable <claude|opencode|dsh>` and the `agentic-message` skill to discuss proposals between open Claude Code CLI, OpenCode V2 TUI and DSH Web conversations on the same OS account. Use `messaging status` to see whether messaging is enabled for each product and how many conversations are participating. Use `messaging disable <product>` to leave.
- Antigravity CLI (`messaging enable agy`) can join from an interactive conversation with a per-conversation join command. OpenCode messaging supports separate `opencode.json` and `opencode.jsonc` settings.
- Each thread has one shared activity record, readable from either working directory. Message bodies count toward the existing archive limit. Deleting the record from either side removes it for both.

## [0.2.1] - 2026-12-14

### Fixed

- Fixed `model_mismatch` when a new ACP session starts on a different default but offers the registered model. The connector now selects and verifies the registered model before sending the prompt, including when agents report the model and thinking level separately, as with Gemini 4 Carbon Medium.

## [0.2.0] - 2026-12-14

### Changed

- **BREAKING — Privacy:** Previously only recovery metadata was saved. All new delegations now automatically archive prompt and answer bodies. Other MCP clients sharing your OS account and archive location can read them across projects. Inactive records expire after 30 days or earlier under the shared storage limit.

### Added

- Follow live replies with `watch`, print them with `list` and `show`, and manage the archive with `storage` and `prune`. MCP adds `activities`, `activity` and `conclude`.
- Install the `agentic-discussion` skill alongside `agentic-connector` to have models critique each other's proposals and return a revised recommendation with unresolved disagreements.

### Fixed

- Keep a consultation unresolved when a cancellation response contains both an error and a stop reason. Resuming it requires explicit confirmation.

## [0.1.1] - 2026-12-13

### Added

- Connect DeepSeek Harness across all profiles with `agentic-connector setup dsh user`.

## [0.1.0] - 2026-12-13

### Added

- Install the prebuilt Linux x86-64 executable on Linux or WSL with `mise use -g github:ba0918/agentic-connector@0.1.0`. No Rust toolchain is required.
- Connect Claude Code, OpenCode, or Antigravity CLI to local ACP agents on Linux or WSL. The connector runs as a single executable without a Python runtime.
- Register launch profiles for a user or project. Check the agent's reported model before sending a prompt and set a one-time permission policy for each profile.
- Delegate up to 16 jobs in parallel. Each job has its own idle and total time limits, and a failed job does not discard other agents' answers.
- Find consultations by working directory and resume the original session when the agent supports it. The connector keeps recovery metadata without storing prompts or answers. Unconfirmed stops remain `unknown` until you decide how to proceed.
- Check shared usage limits for Codex, Antigravity CLI, OpenCode Go, and Claude Code from MCP or the command line.

[Unreleased]: https://github.com/ba0918/agentic-connector/compare/v0.6.1...HEAD
[0.6.1]: https://github.com/ba0918/agentic-connector/releases/tag/v0.6.1
[0.6.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.6.0
[0.5.2]: https://github.com/ba0918/agentic-connector/releases/tag/v0.5.2
[0.5.1]: https://github.com/ba0918/agentic-connector/releases/tag/v0.5.1
[0.5.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.5.0
[0.4.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.4.0
[0.3.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.3.0
[0.2.1]: https://github.com/ba0918/agentic-connector/releases/tag/v0.2.1
[0.2.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.2.0
[0.1.1]: https://github.com/ba0918/agentic-connector/releases/tag/v0.1.1
[0.1.0]: https://github.com/ba0918/agentic-connector/releases/tag/v0.1.0
