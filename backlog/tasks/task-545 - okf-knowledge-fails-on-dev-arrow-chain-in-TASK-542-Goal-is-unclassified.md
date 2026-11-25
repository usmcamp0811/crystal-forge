---
id: TASK-545
title: 'okf-knowledge fails on dev: arrow chain in TASK-542 Goal is unclassified'
status: Backlog
assignee: []
created_date: '2026-11-25T00:29:00Z'
labels:
  - docs
  - ci
dependencies: []
priority: medium
type: bug
ordinal: 584000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
nix build .#okf-knowledge fails at dev (verified at 2eee949d, and on the TASK-544.1 branch) with one finding: UNCLASSIFIED backlog/tasks/task-542 - MCP-human-supervised-CVE-remediation-workflow-gaps.md:34-34 [Goal] 'find system -> latest usable scan -> group and rank -> attribute -> fix ->'. The validator treats the arrow chain in the Goal text as an undeclared ASCII diagram. All 58 validator tests pass and STALE=0; only this line fails. The file entered dev in b4907fd6 (Create task TASK-542).

## Goal
okf-knowledge passes on dev again.

## Non-goals
No change to the validator's rules.

## Notes
Smallest fix: reword the TASK-542 Goal sentence without an arrow chain, or classify it per the validator's ledger if that is the intended route. The task owner decides. Blocks the documentation gate of every slice that changes docs/knowledge, including TASK-544.1.
<!-- SECTION:DESCRIPTION:END -->
