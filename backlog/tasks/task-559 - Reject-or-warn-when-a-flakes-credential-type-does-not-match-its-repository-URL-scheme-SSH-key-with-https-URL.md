---
id: TASK-559
title: >-
  Reject or warn when a flake's credential type does not match its repository
  URL scheme (SSH key with https URL)
status: In Progress
assignee: []
created_date: '2026-12-17T17:59:48Z'
updated_date: '2026-12-17T18:14:01Z'
field_updated_at:
  status: '2026-12-17T18:07:35.494Z'
  content: '2026-12-17T18:14:01.055Z'
labels: []
dependencies: []
priority: high
type: bug
ordinal: 591000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
An operator added a private GitHub flake with an https:// (or github:) repository URL and an SSH deploy key credential. Every commit evaluation then failed with:

  Source materialization failed ... authorized Git commit fetch failed: fatal: could not read Username for [repository URL redacted] terminal prompts disabled

The SSH key is applied only through GIT_SSH_COMMAND (packages/default/crates/cf-server/src/flake/credentials.rs), so it is ignored for HTTPS URLs. The reverse mismatch (pat/username_password netrc credential with an SSH URL) fails in the same silent way. Nothing in the UI, API or docs stops or explains this, and the error message does not point at the cause. Every commit of the flake fails evaluation.

## Desired outcome
- Adding or editing a flake with an ssh_key credential and an HTTPS-family URL (https://, git+https://, github:, gitlab:, sourcehut: shorthands) is rejected with an actionable message that shows the expected SSH form (git@<host>:<owner>/<repo>.git or git+ssh://...). The same applies to pat/username_password with an SSH URL.
- Alternatively, if a conversion is safe and explicit, the UI offers the SSH form. No silent rewriting.
- Existing flakes in the mismatched state are reported (for example on the flake detail view or as an attention item), not silently broken.
- When the authorized Git fetch fails, the evaluation error names the likely cause (credential type vs URL scheme) without exposing the URL or credentials.
- Docs: the flake/credentials guide explains which URL form each credential type needs, GitHub deploy key setup (private key in Crystal Forge, public key in GitHub, no passphrase), and that a deploy key covers only one repository (private flake inputs need their own access).

## Open questions for grooming
- Validate in the server API only, or also in the Web UI form? (Server must be authoritative.)
- Should github:/gitlab: shorthand with ssh_key be rejected or converted?
- Migration/backfill behavior for existing mismatched flakes.

## Related
- Reported while bringing up a new server with the ATA flake (2026-12-17).
- TASK-440 (flake exploration UI).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Saving credentials (PUT/PATCH) whose type cannot use the flake URL returns 400 with the reason and a suggested URL; nothing is saved
- [ ] #2 Creating or updating a flake with a credential_auth_type (or stored credential) that cannot use the URL returns 400; URL and type can be changed together from the Web UI
- [ ] #3 Connection test rejects the mismatch with the same message
- [ ] #4 Evaluation of an already-mismatched flake fails before fetch with the reason, without the URL
- [ ] #5 Operator docs describe the URL form per credential type, deploy key setup and deploy key scope
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User authorized (2026-12-17) delivering this on MR !362 (branch TASK-558-entra-email-verified) with TASK-558, instead of a separate branch.
Decisions (user): reject credential/URL-scheme mismatches on save; include a suggested URL in the error; the user changes the URL manually (no automatic rewriting). Applies to credential PUT/PATCH, flake URL update and connection test; evaluation of already-mismatched flakes fails early with the same actionable message. No data migration.

Implemented in commit 'TASK-559, TASK-560: reject flake credential/URL transport mismatches' on MR !362. Unit tests: credentials.rs credential_url_tests (4), flakes.rs payloads_reject_a_credential_type_that_cannot_use_the_repo_url. No DB/HTTP-level test of the PUT/PATCH handlers added (handler logic is a thin call to the tested pure check). rustfmt --check PASS (store rustfmt). NOT RUN: cf-server-core-drv, web-ui build, any CI. Known gap: create_flake that revives a soft-deleted flake with a stored credential is checked only when the client sends credential_auth_type (the Web UI always does).
<!-- SECTION:NOTES:END -->
