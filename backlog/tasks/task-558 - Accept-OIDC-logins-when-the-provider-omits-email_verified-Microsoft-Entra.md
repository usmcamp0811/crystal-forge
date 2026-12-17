---
id: TASK-558
title: Accept OIDC logins when the provider omits email_verified (Microsoft Entra)
status: In Progress
assignee: []
created_date: '2026-12-16T23:58:54Z'
updated_date: '2026-12-17T17:38:41Z'
field_updated_at:
  status: '2026-12-16T23:59:28.691Z'
  content: '2026-12-17T17:38:41.104Z'
labels: []
dependencies: []
priority: high
type: bug
ordinal: 590000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
The OIDC callback (packages/default/crates/cf-server/src/handlers/api/auth_oidc.rs) rejects every login unless the ID token has email_verified=true. Microsoft Entra ID does not emit the email_verified claim, so no Entra user can log in. Getting large organizations to add custom claims to work around this is not practical.

## Goal
Treat email_verified as tri-state: reject only when the provider explicitly says the email is unverified (false). Accept when the claim is absent or null.

## Why this is safe
Accounts are bound by (provider, sub, iss), never by email (docs/knowledge/security/oidc-entitlement-ownership.md). users.email is UNIQUE, and an email collision is a database error, not a link. An unverified email therefore cannot select or take over an existing account. Authorization comes from group/role claims, not email.

## Non-goals
- No new configuration option.
- No change to identity binding, entitlement reconciliation, or group mapping.
- No use of Entra-specific claims (xms_edov, verified_primary_email).
- No change to the MissingEmail requirement.

## Architectural constraints
- Server-only change in cf-server OIDC callback and claim extraction.
- No migration, no SQLx metadata change, no UI change.

## Impact areas
cf-server auth/oidc/claims.rs, handlers/api/auth_oidc.rs, tests/oidc_entitlements.rs, OKF security docs.

## Risk
Medium (authentication path). Residual: for providers that omit the claim, the stored email is not provider-verified; it is used only as profile data and notification delivery address.

## Dependencies
None.

## Verification plan
- Unit tests in claims.rs for absent/false/true.
- Callback regression in tests/oidc_entitlements.rs: absent claim logs in; explicit false returns 403 without creating a user. Runs in MR CI database-tests.
- Farm build of the cf-server package/unit checks.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 An OIDC ID token without email_verified (or with null) completes login when all other checks pass
- [ ] #2 An ID token with email_verified=false is still rejected with HTTP 403 and no user is created
- [ ] #3 email_verified=true behavior is unchanged
- [ ] #4 Unit and callback regression tests cover absent, false and true
- [ ] #5 OKF security docs describe the tri-state rule and why it is safe
- [ ] #6 An ID token with a non-boolean email_verified value is rejected, and an ID token without an email claim is still rejected (HTTP 400)
- [ ] #7 A new OIDC subject presenting an existing user's email with email_verified absent is not linked and creates no session or external identity, and changes no user, identity, membership or role state
- [ ] #8 oidc_callback rustdoc documents the tri-state email_verified rule
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
Decision (user, 2026-12-16): reject only explicit email_verified=false; accept absent/null. No config option.

Implementation commit 816e7956. Draft MR: https://gitlab.com/crystal-forge/crystal-forge/-/merge_requests/362 (exact-head CI pending).
Verification blocker: every nix command in vm-agent fails: /etc/nix/nix.conf plugin-files=/nix/store/v5ci9yi2z02ilj0206db9bv3f5k9cmba-nix-grpc-store-dispatcher/lib/nix/plugins does not exist. cargo fmt --check and the cf-server-core-drv farm build were NOT run locally. Relying on MR CI (component-tests, database-tests).

Review of !362 (maintainer findings 1-8) addressed in commit 'TASK-558: address review of !362 email_verified callback coverage':
1. Harness: flow_omitting() omits named claims; null in extra is sent. Global null removal deleted.
2. callback_rejects_only_explicitly_unverified_email: absent/null/true -> 302 + session + bound identity; false -> 403; string "true" -> 401 (JWT deserialization); missing email -> 400; denials leave user/identity/session counts unchanged.
3. callback_does_not_recover_other_constraints_or_database_errors: added occupied email with email_verified omitted under subject must-not-link; asserts 500, no cookie, no session, no must-not-link identity, and unchanged user row/identity rows/memberships/roles of the occupied account.
4. oidc_callback rustdoc updated (also IdTokenClaims.email_verified and extract_user_info docs).
5. Branch rebased onto origin/dev 4af1396a without the TASK-557 'Create task' commit (TASK-557 stays only in local dev 15656f34, unpushed). Force-push with lease pinned to 8903e3fd.
6. Stale-doc sweep: rg for email_verified/verified email outside backlog archive/completed and docs/design found no text that still requires true. Compatibility doc and entitlement-ownership table updated (non-boolean -> 401).
Verification at this commit:
- rustfmt --edition 2024 --check on the 4 changed Rust files: PASS (exit 0) using /nix/store/...-rustfmt-1.99.1 (rustfmt 1.10.0) found in the local store; may differ from the flake-pinned rustfmt. 'nix develop -c cargo fmt --check' NOT run.
- NOT RUN: cf-server-core-drv farm build/unit tests, component-tests, database-tests, database-launcher-tests, okf-knowledge. Blocker unchanged: every nix command fails (missing plugin-files path in /etc/nix/nix.conf).
- MR pipeline status cannot be read from vm-agent (no glab, API 403). No AC is checked.

CI database-tests at ab16f565 (runner nix_reckless, job log provided by user): oidc_entitlements 24 passed, 1 failed. callback_does_not_recover_other_constraints_or_database_errors (extended collision test) PASSED. callback_rejects_only_explicitly_unverified_email FAILED at the string-type case: expected 401, got 500. Cause: openidconnect 3.5 parses ID token claims (email_verified: Option<bool>) in the token response; a string fails there -> TokenExchangeFailed (500) before validate_id_token. Earlier claim of 401 in docs/rustdoc was wrong. Fixed the test expectation (500 + body, still asserts no cookie and no user/identity/session) and the docs. Production code unchanged. The other state-machine selections in that job all passed before oidc_entitlements ran.
Open question for maintainer: 500 for a malformed provider claim is arguably the wrong status class; changing it would be a production change outside this review.

Entra login investigation (ata-hq-nuc-1, 2026-12-17), commit 'TASK-558: diagnose Entra OIDC login failures':
Root cause (from code trace; confirm with new logs on the host): deployment sets rolesClaim="roles" and bootstrapAdminGroup=<group Object ID>. extract_authoritative_groups reads only the configured claim; Entra sends group Object IDs in 'groups' and sends 'roles' only for app role assignments. With no 'roles' claim the evidence is missing -> reconcile_pending bails -> 403 'OIDC entitlement reconciliation failed'. UUID handling, mapping match (lowercase string equality) and bootstrap mapping creation are correct. The callback discarded the error, hiding the reason.
Token exchange 'Server returned error response' is an Entra error response (RequestTokenError::ServerResponse); cause not determinable from existing logs. New logging prints error code + AADSTS description.
Required deployment change: rolesClaim = "groups" and Entra app Token configuration -> groups claim (Security groups or Groups assigned to the application, ID token, Group ID). Not a Crystal Forge authorization change.
Verification at this commit: rustfmt --check (store rustfmt 1.10.0) PASS. Not run: cf-server-core-drv unit tests, database-tests (new HTTP regression entra_group_object_id_bootstrap_mapping_requires_the_groups_claim), okf-knowledge. Local nix still broken (plugin-files).
<!-- SECTION:NOTES:END -->
