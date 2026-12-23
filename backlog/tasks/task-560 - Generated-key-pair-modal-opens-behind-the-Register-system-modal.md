---
id: TASK-560
title: Generated key pair modal opens behind the Register system modal
status: In Progress
assignee: []
created_date: '2026-12-17T18:07:45Z'
updated_date: '2026-12-17T18:14:29Z'
field_updated_at:
  content: '2026-12-17T18:14:29.269Z'
labels: []
dependencies: []
priority: high
type: bug
ordinal: 592000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
Systems -> Add system -> Generate keypair opens KeyPairModal behind the Register system modal, so the generated private key cannot be read or copied and 'Use public key' cannot be clicked. KeyPairModal uses cf-modal-overlay (z-index 60) while the register form uses .modal-backdrop (z-index 190) (packages/web-ui/src/components/modals/key_pair_modal.rs, packages/web-ui/src/components/forms/add_system_form.rs).

## Goal
The key pair dialog opens above the Register system dialog and is fully interactive.

## Non-goals
No redesign of either modal; no change to key generation.

## Constraints
Reuse the existing nested-modal pattern (modal-backdrop modal-backdrop-above-drawer, assets/app.css). Browser-visible change.

## Verification plan
Owning integration scenario asserts the key pair dialog is on top and its buttons are clickable while the register dialog is open. Live preview unavailable in the agent VM (Nix broken); user approved unpreviewed implementation 2026-12-17.

## Risk
Low. ## Dependencies
None.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 With the Register system dialog open, Generate keypair shows the key pair dialog on top and it receives clicks
- [ ] #2 Use public key fills the register form's public key and closes only the key pair dialog
- [ ] #3 Integration coverage asserts the stacking and interaction
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User authorized (2026-12-17) delivering this on MR !362 (branch TASK-558-entra-email-verified).

Implemented in the same commit. key_pair_modal.rs outer class -> 'modal-backdrop modal-backdrop-above-drawer'; panel role=dialog, aria-modal, aria-label 'Generated system key pair'. Integration: checks/integration-assurance/scenarios/fragments/configuration-assurance.cjs Managed iteration clicks Generate keypair, then Use Public Key inside the dialog, asserts it closes and the public key field is filled; screenshot configuration-generated-keypair-over-register. Coverage map updated. NOT RUN: no live preview (VM Nix broken; user approved unpreviewed), no web-ui build, integration-assurance not run, node unavailable for a JS syntax check.
<!-- SECTION:NOTES:END -->
