---
id: TASK-563
title: Remove builder confirmation opens behind the Edit builder modal
status: In Progress
assignee: []
created_date: '2026-12-21T22:15:08Z'
labels: []
dependencies: []
priority: high
type: bug
ordinal: 595000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
Edit builder -> Remove builder opens ConfirmDialog, whose overlay is cf-modal-overlay (z-index 60), under the Edit builder .modal-backdrop (190). The confirmation cannot be clicked, so a builder cannot be removed from the UI.

## Goal
ConfirmDialog opens on the nested-modal layer (modal-backdrop-above-drawer, 200), the same fix as TASK-560, with dialog semantics.

## Non-goals
No change to the two-step delete flow or the API.

## Impact areas
web-ui ConfirmDialog (only used by EditBuilderModal); Access shell-routes browser check.

## Risk
Low.

## Dependencies
None.

## Verification plan
Farm build of .#web-ui; Access integration (register, edit, remove through both confirmations).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Remove builder shows the confirmation above Edit builder and it receives clicks
- [ ] #2 Both confirmations complete and the builder is deleted
- [ ] #3 Integration coverage registers, edits and removes a builder through the dialogs
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User reported 2026-12-21; delivered on MR !362 like TASK-560/561/562. No live preview (VM).
<!-- SECTION:NOTES:END -->
