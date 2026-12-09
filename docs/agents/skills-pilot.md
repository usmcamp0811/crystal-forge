# Agent Skills pilot

Use [AGENTS.md](../../AGENTS.md#choose-the-applicable-skills) to choose a skill. The pilot moves repeatable agent procedures out of governance and OKF without changing product behavior or the OKF format.

| Source reviewed | Treatment |
| --- | --- |
| `AGENTS.md` | Keep enforceable rules and gates. Move worktree and integration mechanics to skills or link existing runbooks. |
| API and UI source maps | Keep source responsibilities, contracts, diagrams, and provenance in OKF. Link to skills for endpoint and view implementation. |
| Integration test contract and coverage map | Keep approval rules, coverage obligations, and current gaps in OKF. The skill guides agents through selecting, extending, and running a scenario. |
| Backlog, worktree, preview, and verification guides | Reuse the existing runbooks for exact commands. |
| MR template | Keep evidence and review requirements; use the review skill for independent inspection and reporting. |

This is a review of pilot sources, not a classification of the entire OKF bundle. Product workflows such as evaluation, build, and deployment remain in OKF because they describe system behavior, not agent development procedure.

## What a skill contains

A skill encodes working knowledge, not only steps. Where applicable, it includes the procedure, decision criteria, established patterns with current source examples, anti-patterns, failure diagnosis, and completion criteria. Cite source symbols rather than line numbers, and name examples that must not be copied. Link to OKF for system facts and to `docs/agents/` runbooks for exact commands.

Put material in a `references/` file only when one skill's task does not always need it, or when several skills share it. For example, the review skill reuses the backend and UI pattern references from the implementation skills.

When an agent repeats a mistake, find the cause before adding guidance: missing system knowledge belongs in OKF, a missing procedure in a skill, a missing mandatory rule in `AGENTS.md`, a wrong command in a runbook, and a missing automated protection in a test. Fix a one-time defect without adding permanent guidance. A maintainer reviews every skill change.

## Current status

Skill effectiveness is unverified. Discovery of all five skills has been checked. No comparative runs have been recorded.

## Validate and evaluate

From the repository root, run `opencode debug skill` and confirm it discovers all five names and that their locations are in this worktree's `.agents/skills/`. Restart an already running OpenCode session to pick up skill changes. Run `nix build .#okf-knowledge -L` under the remote-build rules in `AGENTS.md` to validate knowledge changes. Before the skill files are tracked, use `nix build 'path:.#okf-knowledge' -L --no-link` so Nix includes the new link targets.

To measure the pilot, compare an endpoint change, a browser-visible change with an owning integration test, and an independent MR review. Use fresh sessions with the same model, harness, permissions, product revision, and task brief. Compare the pre-pilot repository guidance with the pilot guidance on that same product revision; do not just disable discovery, because the pilot tells agents to read skill files directly as a fallback. Have a maintainer use the same acceptance criteria for both runs. Record completion time, tokens, tool calls, required checks actually run, maintainer interventions, and review findings. Separate discovery success from task performance. Use the results to decide whether to revise or expand the pilot.
