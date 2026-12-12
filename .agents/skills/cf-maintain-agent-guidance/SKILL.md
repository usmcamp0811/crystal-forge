---
name: cf-maintain-agent-guidance
description: Diagnose and correct Crystal Forge agent guidance in AGENTS.md, .agents/skills/, docs/agents/ runbooks, and opencode.json. Use when a change makes guidance inaccurate, a review finds a guidance defect, instructions contradict or duplicate each other, a recurring agent failure suggests a guidance gap, or a maintainer asks to create, revise, consolidate, or remove a skill.
---

# Maintain agent guidance

## Before editing

Follow [AGENTS.md](../../../AGENTS.md). Confirm that the active task authorizes the guidance change. Without that authorization, record the defect and a proposed correction in Backlog and stop. Read the guidance involved, the [pilot evaluation plan](../../../docs/agents/skills-pilot.md), and the source, tests, and approved requirements that the guidance describes. An agent's explanation of its own failure is a claim to check, not evidence.

You may identify defects and recommend corrections without further authorization. You must not grant yourself or any agent new permissions, weaken mandatory governance, remove a verification requirement, change merge authorization, relax database or remote-build safety, or expand the assigned task scope. A guidance change that would do any of these needs explicit maintainer authorization in the task. Every guidance change requires maintainer review.

## Diagnose the root cause

State the incorrect behavior, the required behavior, and the evidence: transcript, review finding, CI log, or diff. Then classify the cause. Classify before you choose a fix; the classes need different fixes.

| Cause | Test that identifies it | Correction |
| --- | --- | --- |
| Missing system knowledge | The fact the agent needed is not in OKF, or OKF states it incorrectly. | Correct or add the OKF concept. |
| Missing procedural guidance | No skill or runbook covers the task step, and a competent agent could not infer it. | Add the step to the owning skill or runbook. |
| Incorrect or obsolete guidance | Guidance names a symbol, path, command, job, or behavior that no longer matches source or CI. | Correct the guidance at its authoritative location. |
| Discovery or selection failure | The guidance exists, but the agent did not load the skill, or loaded the wrong one. | Fix the skill `description` triggers or the `AGENTS.md` skill table. Do not copy the content elsewhere. |
| Compliance failure | The agent loaded the guidance and did not follow it. | Do not add the same instruction again. Check wording, placement, length, and conflicts; prefer automated enforcement. |
| Missing automated enforcement | The requirement is mechanically checkable, and nothing checks it. | Add a test or extend existing validation. |
| Isolated implementation mistake | Correct guidance existed, was followed in spirit, and the error was a one-time defect. | Fix the defect only. Add no permanent guidance. |

Ask whether the proposed guidance would have prevented this failure. If not, it is the wrong fix.

## Choose the location

| Location | Holds |
| --- | --- |
| `AGENTS.md` | Mandatory governance, authorization, and constraints that apply even when no skill loads. |
| `.agents/skills/` | Procedures, decision criteria, reusable patterns, anti-patterns, and failure diagnosis. |
| OKF (`docs/knowledge/`) | System knowledge, architecture, contracts, and verified facts. |
| Runbooks (`docs/agents/`) | Exact operational commands and environment procedures. |
| `opencode.json` `instructions` | Files that every OpenCode session loads. Keep the list short, and keep each path valid. |
| Tests and CI | Requirements that a machine can check. |
| Backlog | Unresolved problems, out-of-scope defects, and proposed improvements. |

Correct the authoritative location and link to it from the others. Do not duplicate content across layers. A rule moves into `AGENTS.md` only when skipping a skill could otherwise let an agent violate safety, scope, or review requirements.

## Procedure

1. **Evidence.** Record the problem and its evidence.
2. **Inspect.** Read every piece of guidance that covers the behavior, and the authoritative source code. Search for every mention: `rg -n '<term>' AGENTS.md .agents docs/agents docs/knowledge opencode.json .gitlab`.
3. **Root cause.** Classify it with the table above.
4. **Location.** Choose the location with the location table.
5. **Overlap.** Find overlapping or contradictory guidance. Decide which statement is authoritative.
6. **Change.** Make the smallest effective change at that location, and link to it from the others.
7. **Remove.** Delete superseded or duplicated instructions in the same change. Do not leave a note saying old text is wrong; correct the text.
8. **Validate.** Check references, source symbols, links, anchors, and metadata (see Completion).
9. **Discover.** For a skill change, confirm discovery from the intended worktree.
10. **Limits.** Record remaining verification limitations and any deferred defects as Backlog tasks.

### Create, revise, consolidate, or retire a skill

- **Create** only for a distinct unit of work that no skill covers and that recurs. Prefer extending an existing skill. Name it `cf-<verb>-<object>`. The directory, `name`, and the `AGENTS.md` table row must agree. The `description` states what the skill does and when to load it.
- **Revise** with the content standard in the [pilot plan](../../../docs/agents/skills-pilot.md#what-a-skill-contains): procedure, decision criteria, current source examples cited by symbol, anti-patterns with examples not to copy, failure diagnosis, and completion criteria. Put material in `references/` only when the task does not always need it or several skills share it.
- **Consolidate** when two skills cover the same unit of work. Merge into one, delete the other directory, update the `AGENTS.md` table, and fix every link to the removed skill.
- **Retire** a skill whose work no longer exists or that comparative evidence shows to be ineffective. Delete its directory and table row, and search for remaining references.

## Source examples

These defects were corrected in this repository. The current files show the corrected state.

| Defect | Cause | Correction |
| --- | --- | --- |
| `AGENTS.md` and `opencode.json` named `docs/agent/` while the runbooks are in `docs/agents/`. | Obsolete guidance | Corrected the paths. The `okf-knowledge` validator now checks links and `opencode.json` instruction paths. |
| A runbook told agents to run database-test launchers that compile locally, contradicting the remote-build rule. | Contradiction | Marked those commands as CI and maintainer procedures in [verification](../../../docs/agents/verification.md#database-test-selections), with `AGENTS.md` as the authority. |
| Guidance named only the `database-tests` job, but `database-launcher-tests` runs other selections. | Incomplete guidance | One selection table in the verification runbook. Other files link to it. |
| A runbook said to build `.run` after a failed scenario, while the CI script forbids it. | Contradiction | Corrected the runbook to evaluate `.run.outPath` and inspect only existing evidence. |
| Skill files and their `AGENTS.md` links had no regression check. | Missing enforcement | `check_agent_guidance()` in `packages/okf-knowledge/validate.py`, with tests. |
| Skills cited `create_user` in `queries/admin.rs`; it is a handler in `handlers/api/admin.rs`. | Stale source reference | A fact check against source before commit. |

## Anti-patterns

- Adding a rule to `AGENTS.md` for every agent mistake. This rebuilds the long guide that the skills replaced.
- Repeating an existing instruction to fix a compliance failure.
- Copying OKF facts or runbook commands into a skill instead of linking to them.
- Citing source by line number. Cite the file and symbol.
- Treating existing code as an approved pattern without checking it. Name known bad examples under "Do not copy".
- Leaving superseded text in place beside the correction.
- Changing guidance so that a failing check, a safety rule, or a verification requirement no longer applies.
- Turning an unverified workaround into standing procedure.

## Completion

- `nix build .#okf-knowledge -L` passes on the farm. It validates skill metadata, unique names matching directories, `AGENTS.md` skill links, `opencode.json` instruction paths, and links and anchors in all agent guidance. Before new files are tracked, use `nix build 'path:.#okf-knowledge' -L --no-link`.
- Every cited source symbol exists in the named file: `rg -n '<symbol>' <file>`.
- `opencode debug skill`, run from the task worktree, lists every skill with a location in that worktree. Restart a running session to load changes.
- The change contradicts no mandatory rule and grants no new permission.

Report the failure, the verified root cause, the guidance changed, the validation results, and the limitations. Report structural validity, discovery, compliance, and effectiveness separately. Passing validation and discovery do not show that a skill improves agent work; only the comparative evaluation in the pilot plan can.
