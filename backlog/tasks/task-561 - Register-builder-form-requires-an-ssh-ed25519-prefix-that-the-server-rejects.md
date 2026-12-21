---
id: TASK-561
title: Register builder form requires an ssh-ed25519 prefix that the server rejects
status: In Progress
assignee: []
created_date: '2026-12-21T20:57:47Z'
updated_date: '2026-12-21T22:10:51Z'
labels: []
dependencies: []
priority: high
type: bug
ordinal: 593000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
The Register builder form (packages/web-ui/src/components/builders/add_builder_modal.rs) enables submit only when the public key starts with "ssh-". cf-keygen writes, and the server accepts (PublicKey::from_base64), only the bare base64 of the 32-byte Ed25519 key. No input satisfies both, so a builder cannot be registered from the UI: the generated key is refused by the form, and a prefixed key returns HTTP 400. The form also names builder-api.key.pub, but cf-keygen writes builder-api.pub.

## Goal
The form accepts the key exactly as the builder generates it and rejects what the server would reject.

## Non-goals
- No server, API or key format change; no OpenSSH key support.
- No change to the Edit builder form.

## Architectural constraints
Reuse validate_public_key_input (components/system/key_rotation.rs). The server stays authoritative.

## Impact areas
Web UI Register builder form, onboarding step 3 docs, Access integration scenario.

## Risk
Low. The ssh-ed25519 placeholder and error text come from the design mock; this deviates from the mock because the mock contradicts the API contract.

## Dependencies
None.

## Verification plan
Farm build of .#web-ui, Access integration scenario.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Pasting the contents of builder-api.pub enables Register builder
- [ ] #2 A key with an ssh-ed25519 prefix or any other key the server would reject shows the reason and keeps Register builder disabled
- [x] #3 Placeholder, help text and onboarding docs describe the bare base64 key and the path /var/lib/crystal-forge/builder-api.pub
- [ ] #4 Integration coverage asserts the accepted and rejected key formats
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User authorized (2026-12-21) delivering this on MR !362 (branch TASK-558-entra-email-verified) and approved implementation without a live preview.
<!-- SECTION:NOTES:END -->
