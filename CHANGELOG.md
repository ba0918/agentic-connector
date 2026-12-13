# Changelog

## [Unreleased]

### Added

- Connect Claude Code, OpenCode, or Antigravity CLI to local ACP agents on Linux or WSL. The connector runs as a single executable without a Python runtime.
- Register launch profiles for a user or project. Check the agent's reported model before sending a prompt and set a one-time permission policy for each profile.
- Delegate up to 16 jobs in parallel. Each job has its own idle and total time limits, and a failed job does not discard other agents' answers.
- Find consultations by working directory and resume the original session when the agent supports it. The connector keeps recovery metadata without storing prompts or answers. Unconfirmed stops remain `unknown` until you decide how to proceed.
- Check shared usage limits for Codex, Antigravity CLI, OpenCode Go, and Claude Code from MCP or the command line.

[Unreleased]: https://github.com/ba0918/agentic-connector/commits/main
