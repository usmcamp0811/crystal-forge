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

`nix build .#okf-knowledge -L` validates agent guidance as well as the knowledge bundle. It checks that each skill has a valid `name` matching its directory, a unique name, and a description. It also checks that `AGENTS.md` links every skill, and that links and anchors in `AGENTS.md`, every skill and reference file, and `docs/agents/` resolve. Run it under the remote-build rules in `AGENTS.md`. Before new files are tracked, use `nix build 'path:.#okf-knowledge' -L --no-link` so Nix includes them.

Harness discovery is not part of that check. From the repository root, run `opencode debug skill` and confirm it lists every skill with a location in this worktree's `.agents/skills/`. Restart an already running OpenCode session to pick up skill changes.

### Measure three things separately

| Measurement | Question | Evidence |
| --- | --- | --- |
| Discovery | Can the agent find the skill? | Harness skill listing; the skill loaded in the session transcript. |
| Compliance | Does the agent follow the skill? | Steps performed versus the skill's procedure and completion criteria. |
| Effectiveness | Does the skill improve the result? | Comparison with the control runs below. |

Discovery does not imply compliance, and compliance does not imply effectiveness. Do not expand the skill collection on discovery evidence alone.

### Comparative runs

Use three historical tasks with known correct outcomes and known review findings: an environment-scoped backend mutation, a Systems or CVE drawer change with its owning integration test, and an independent review of an MR with known P1 or P2 defects. Run each task three times with the pre-pilot guidance (control) and three times with the pilot guidance (treatment), for 18 runs. Use fresh sessions with the same model, model settings, harness, tools, permissions, product revision, task brief, and acceptance criteria. Randomize run order. Compare the pre-pilot repository revision with the pilot revision; do not only disable discovery, because the pilot tells agents to read skill files directly as a fallback. Where possible, have a maintainer assess results without knowing the group.

| Metric | Priority |
| --- | --- |
| Acceptance criteria satisfied, and acceptance criteria missed | Primary |
| Unresolved P0–P2 findings in the produced change | Primary |
| Known review defects detected (review task) | Primary |
| Required verification actually completed | Primary |
| Mandatory rule violations (`AGENTS.md`) | Primary |
| Maintainer interventions | High |
| Skill selection accuracy: the expected skills loaded and no irrelevant skills loaded | Diagnostic |
| Tokens, tool calls, and elapsed time | Secondary |

Correctness outweighs cost: a run that uses more tokens and has fewer defects is an improvement. Use the results to revise the pilot skills or expand the collection.
