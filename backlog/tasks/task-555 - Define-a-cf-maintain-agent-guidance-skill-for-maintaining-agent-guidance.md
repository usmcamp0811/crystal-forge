---
id: TASK-555
title: Define a cf-maintain-agent-guidance skill for maintaining agent guidance
status: In Progress
assignee: []
created_date: '2026-12-10T01:52:54Z'
updated_date: '2026-12-10T22:05:23Z'
labels:
  - agents
  - documentation
dependencies: []
priority: medium
ordinal: 587000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
The Agent Skills pilot (MR !361) has five skills and no defined procedure for maintaining them. When an agent fails repeatedly, there is no standard way to decide whether the guidance is missing, wrong, stale, duplicated, or in the wrong layer, or whether the agent simply did not comply with an existing instruction. Without a procedure, maintainers add guidance reactively. This causes duplicated or contradictory rules across `AGENTS.md`, skills, OKF, and runbooks, and lets workarounds become standing procedure.

## Goal
Define a sixth skill, `cf-maintain-agent-guidance`, that guides an agent or maintainer through maintaining agent guidance. It must cover:

1. Root-cause analysis of recurring agent failures, using transcripts, review findings, and CI evidence.
2. Distinguishing a missing instruction from an agent's failure to comply with an existing instruction. A compliance failure is not fixed by adding the same instruction again; consider placement, discoverability, wording, or an automated test instead.
3. Identifying stale skills and stale source references, such as source symbols, paths, commands, and OKF links that no longer exist or no longer match behavior.
4. Selecting the correct location for guidance: governance (`AGENTS.md`), procedural skills (`.agents/skills/`), OKF system knowledge (`docs/knowledge/`), runbooks (`docs/agents/`), or automated tests and validation.
5. Creating, revising, consolidating, and removing skills.
6. Preventing duplicated or contradictory guidance across those layers.
7. Structural validation (`nix build -j0 .#okf-knowledge -L` and `opencode debug skill`) and effectiveness evaluation under the comparative plan in `docs/agents/skills-pilot.md`.
8. Maintainer authorization and review requirements.

## Authorization boundary
Agents may identify guidance defects automatically and propose changes. Agents must not modify governance (`AGENTS.md`), weaken or remove verification requirements, or change skills without explicit maintainer authorization and review.

## Non-goals
- Do not implement this skill in MR !361. The pilot stays limited to its five skills.
- Do not build an evaluation framework or automated guidance rewriting.

## Dependencies and readiness
Start only after the comparative evaluation in `docs/agents/skills-pilot.md` supports expanding the skill collection, or the maintainer explicitly approves the expansion. This task is not sprint-ready: it needs acceptance criteria, a verification plan, and a risk assessment before promotion to To Do.

## Related
MR !361 (agent-skills-pilot); `docs/agents/skills-pilot.md` (validation, evaluation plan, and the existing rule for placing guidance after a repeated mistake).
<!-- SECTION:DESCRIPTION:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: opencode/claude-opus-5-5 on vm-agent in /home/mcamp/code/crystal-forge/agent-skills-pilot

Scope change: the maintainer explicitly authorized implementing cf-maintain-agent-guidance as the sixth skill in MR !361 (branch agent-skills-pilot) on 2026-12-10. This supersedes the non-goal "Do not implement this skill in MR !361" and the readiness gate in the description. The authorization also covers the mandatory activation rule in AGENTS.md. Verification: nix build .#okf-knowledge on the farm, opencode debug skill from the pilot worktree, and exact-head MR !361 CI.
<!-- SECTION:NOTES:END -->
