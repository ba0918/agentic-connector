---
name: agentic-connector
description: "Choosing and using external agents through agentic-connector MCP for independent reviews, second opinions, parallel investigations, and follow-ups. 別の視点でレビュー、他のモデルにも聞いて、並列調査、前の相談の続き。"
---

## Scope

Use this guidance as the main agent when deciding whether to delegate to
registered agents. Respect the user's constraints and existing project rules
for delegation, data sharing, and verification. A delegated agent must not
delegate again. Setup and registration are separate tasks.

## When to delegate

When permitted, proactively use an external agent if an independent judgment
could change a decision or if separate investigations can proceed in parallel.
Prefer a different model family for a second opinion. For example, ask a
reviewer to find a counterexample to a proposed recovery policy without
showing it your conclusion.

Handle quick lookups, mechanical edits, and tightly coupled steps locally.
Prefer a native subagent when the necessary context cannot be shared externally.
If the user requested a specific agent and it is unavailable, say so rather
than silently substituting another.

## How to delegate

Before requesting a review, call `quota`. Match each name and profile to its
source and consider all periods together, including shared weekly limits.
`exhausted` means a limit applies or a period has zero remaining; `low` means
at most 10% remains in some period. Choose participants and explain any
absence, for example "weekly quota exhausted". Never exclude someone solely
because quota is `unknown` (including `unassigned`). Quota is advisory:
the connector accepts direct requests even at zero.

1. Use `agents` to discover effective names and profiles. Choose the least
   privilege needed. Do not change registrations to make a job fit.
2. Give each agent a self-contained question, scope, constraints, and expected
   evidence. Send only context suitable for that agent. Use a neutral working
   directory for questions that need no project access: agents may load local
   instructions automatically. A permission policy is not a filesystem sandbox.
3. Call `delegate` once per independent batch with an existing absolute `cwd`,
   a short `subject`, and `jobs`. Each new job needs `name`, `profile`, and
   `prompt`. Request no edits for reviews. Never assign overlapping writes.
4. Check each result's `status` and `model_check`. Verify claims against source
   material, tests, or the actual diff. Resolve disagreement using evidence,
   not votes. Report which agents answered, any failures, and what you conclude.

## Continuing work

Use `consultations` with the original `cwd` to find a consultation and
`history` to inspect it without sending a prompt. For a follow-up, use the
same `cwd` and a job with the consultation `id` and new `prompt`. Explicitly
accept profile or model changes only when authorized.

Do not resend a `busy` or `unknown` job automatically. Check the workspace and
last progress first. Use `continue_unknown` only when continuing despite
uncertain completion is justified and authorized.
