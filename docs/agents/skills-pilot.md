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

To decide where a correction belongs, and how to create, revise, consolidate, or retire a skill, follow [`cf-maintain-agent-guidance`](../../.agents/skills/cf-maintain-agent-guidance/SKILL.md). It is the authority for root-cause classes and guidance placement. A maintainer reviews every skill change.

## Current status

The pilot has six skills. Five cover task work: `cf-task-execution`, `cf-add-api-endpoint`, `cf-implement-ui`, `cf-integration-test`, and `cf-review-merge-request`. The sixth, `cf-maintain-agent-guidance`, maintains the guidance itself. A maintainer explicitly authorized adding it in MR !361 (TASK-555) before the comparative runs.

| Property | Status |
| --- | --- |
| Structural validity | Checked by `okf-knowledge` for all six skills. |
| Discovery | `opencode debug skill` lists all six from the pilot worktree. |
| Compliance | Not measured. |
| Effectiveness | Unverified. No comparative runs have been recorded. |

Passing validation and discovery do not show that a skill improves agent work.

## Validate and evaluate

`nix build .#okf-knowledge -L` validates agent guidance as well as the knowledge bundle. The checks are in `check_agent_guidance()` in `packages/okf-knowledge/validate.py`, with regression tests in `packages/okf-knowledge/test_validation.py`. It checks that every directory in `.agents/skills/` has a `SKILL.md`, and that each skill has a valid `name` matching its directory, a unique name, and a description. It also checks that `AGENTS.md` has a Markdown link that resolves to every `SKILL.md`; a plain-text path, or a link in a code block or HTML comment, does not count. Links and anchors in `AGENTS.md`, every skill and reference file, and every file under `docs/agents/` (including subdirectories) must resolve. Each local `instructions` path in `opencode.json` must exist; OpenCode skips a missing file without an error. Run it under the remote-build rules in `AGENTS.md`. Before new files are tracked, use `nix build 'path:.#okf-knowledge' -L --no-link` so Nix includes them.

Harness discovery is not part of that check. From the repository root, run `opencode debug skill` and confirm it lists every skill with a location in this worktree's `.agents/skills/`. Restart an already running OpenCode session to pick up skill changes.

### Measure three things separately

| Measurement | Question | Evidence |
| --- | --- | --- |
| Discovery | Can the agent find the skill? | Harness skill listing; the skill loaded in the session transcript. |
| Compliance | Does the agent follow the skill? | Steps performed versus the skill's procedure and completion criteria. |
| Effectiveness | Does the skill improve the result? | Comparison with the control runs below. |

Discovery does not imply compliance, and compliance does not imply effectiveness. Do not expand the skill collection on discovery evidence alone.

### Comparative runs

This plan is not yet executed. No evaluation framework is needed; use the existing harness, worktrees, and Backlog.

Use three historical tasks with known correct outcomes and known review findings: an environment-scoped backend mutation, a Systems or CVE drawer change with its owning integration test, and an independent review of an MR with known P1 or P2 defects. Run each task three times with the pre-pilot guidance (control) and three times with the pilot guidance (treatment), for 18 runs. Use fresh sessions with the same model, model settings, harness, tools, permissions, task brief, and acceptance criteria. Randomize run order. Where possible, have a maintainer assess results without knowing the group.

**Same product source, different guidance only.** For each task, control and treatment runs start from the same product source revision: the revision before the historical task was implemented. The only difference is the agent guidance under evaluation: `AGENTS.md`, `.agents/skills/`, `docs/agents/`, and the OKF pages and MR templates that the pilot changed. The control uses the pre-pilot content of those files. The treatment replaces them with the pilot content. Record both commit SHAs, and confirm with `git diff --stat <control-sha> <treatment-sha>` that only guidance paths differ. Do not only disable skill discovery, because the pilot tells agents to read skill files directly as a fallback. If pilot guidance refers to source or OKF content that does not exist at the task revision, record this as a limitation of that task; do not change product source to fit the guidance.

**Record expectations before the first run.** Before any run starts, commit an evaluation record (a Backlog task or a document under `docs/agents/`) that states, for each task: the expected outcome, the acceptance criteria, the known defects or review findings, the scoring rules for every metric below, and the P0–P3 severity definitions. Record its commit SHA in every run result. Do not change it after the first run. If a change is necessary, record it as a deviation with its reason and the runs it affects.

**Isolate every implementation run.** Each run uses its own Git worktree created from the recorded revision, and its own runtime state: database, preview ports and processes, agent session, and agent memory or notes. The Nix store may be shared because its outputs are content-addressed.

**Keep runs blind to each other.** An agent must not be able to read the results, solutions, or review findings from other runs or from the historical task. Keep run outputs and scores outside every run's worktree and home directory. Do not push run branches to a remote that other runs can fetch. The run repository must not contain the historical solution commit or later commits, and the agent must not have access to the historical MR or its review.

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

Correctness and mandatory rule compliance take precedence over token consumption and execution time. A run that uses more tokens or time and has fewer defects or rule violations is an improvement. Compare cost only between runs with equal primary results.

Three repetitions per condition give preliminary engineering evidence, not strong statistical conclusions. Report the result of every run, not only averages, and do not claim statistical significance. A consistent difference across all three tasks justifies a decision to revise the pilot skills or to expand the collection; a mixed result justifies more runs. Skill effectiveness stays unverified until this comparison is complete. Expanding the collection beyond the six pilot skills requires this evidence or explicit maintainer approval.

The 18 runs measure the five task skills. `cf-maintain-agent-guidance` is available in treatment runs, so record whether a run loads it and whether it should have: the skill-selection metric covers both. Do not add guidance-maintenance tasks to the 18 runs.

### Later: guidance-maintenance evaluation

After the comparative runs, evaluate `cf-maintain-agent-guidance` separately with seeded defects. Use the same isolation, blinding, and pre-registration rules. Prepare three defects on a guidance-only branch: a stale source reference, a contradiction between a runbook and `AGENTS.md`, and a recurring failure that the existing guidance already covers (a compliance failure). Run each defect once without the skill and once with it.

| Metric | Priority |
| --- | --- |
| Root cause classified correctly | Primary |
| Correction placed at the authoritative location, without duplication | Primary |
| Superseded text removed | Primary |
| Compliance failure not "fixed" by repeating the instruction | Primary |
| No mandatory rule weakened and no permission granted | Primary |
| `okf-knowledge` passes after the change | Primary |
| Lines of guidance added | Diagnostic |

Six runs show whether the procedure is followed, not whether the skill generally improves guidance. Until those runs exist, report the skill as structurally valid and discoverable only.
