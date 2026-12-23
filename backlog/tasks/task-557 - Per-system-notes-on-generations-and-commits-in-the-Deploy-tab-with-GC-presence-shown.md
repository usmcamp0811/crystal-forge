---
id: TASK-557
title: >-
  Per-system notes on generations and commits in the Deploy tab, with GC
  presence shown
status: Backlog
assignee: []
created_date: '2026-12-14T19:22:44Z'
labels: []
dependencies: []
type: feature
ordinal: 589000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
Operators often deploy a generation that is not in Git, for example while testing or iterating on a host. Later it is hard to tell which generation was which, why it was deployed, or which older generation was the last one that worked. There is no place in Crystal Forge to record that context.

The Deploy tab also does not make it clear which generations still exist on the system and which have been garbage-collected. An operator cannot see at a glance which generations are still available for rollback.

## Desired outcome
- From System view -> Deploy tab, an operator can add, edit, and delete free-text notes on a generation.
- The same notes can also be attached to a commit as it appears for that system.
- Notes are scoped to one system. A note on a commit for system A does not appear on system B.
- Notes are visible where generations and commits are listed, so an operator can quickly find, for example, "last known good" or "wonky after this change".
- Generations clearly show whether they are still present on the system or have been garbage-collected.

## Open questions for grooming
- Free-text notes only, or also short tags/labels (for example "known good") that can be filtered?
- Should notes record author and timestamp, and keep edit history (audit)?
- Which permission is required to write notes?
- Source of truth for GC presence: agent heartbeat report of current system profile generations, or another signal? How stale can it be?
- Should notes be exposed through the API/MCP read tools?

## Related work
- TASK-499: retained-generation rollback authority (retention and GC of generations).
- TASK-525 / TASK-525.1: Deploy tab design and flake-position lane.
- TASK-439: per-system CVE scan fails for garbage-collected store paths.
<!-- SECTION:DESCRIPTION:END -->
