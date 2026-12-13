# Changing the connector

Before changing behavior, read the relevant [specification](docs/README.md).
Keep these constraints in mind across modules:

- Resolve registrations from the connection scope. Use the job's working
  directory for execution and recovery. Two worktrees are distinct even
  when they share a Git repository.
- A timeout or disconnect does not prove the agent stopped. Preserve
  unresolved work. Never retry automatically or silently start a new
  session when resume fails.
- Never persist prompts or answers in the connector or echo their text
  in progress updates or errors. Fetch history from the original agent.
- Preserve compatibility with existing registrations and recovery records.
  When changing serialization or fingerprints, verify that an old session
  still resumes without rewriting its fixtures.

Run integration tests with isolated settings and local peers. Do not use
the developer's registrations, credentials or live quota.

# Skill routing

As the main agent, read the `agentic-connector` skill before choosing how to
handle an independent review, a second opinion, or work that can be investigated
in parallel. Apply it even when the user does not name a tool or agent.

If the skill is not in the catalog, read
[its instructions](.agents/skills/agentic-connector/SKILL.md) directly.
