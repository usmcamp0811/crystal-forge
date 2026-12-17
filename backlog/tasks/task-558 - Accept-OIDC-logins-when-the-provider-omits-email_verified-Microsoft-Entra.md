---
id: TASK-558
title: Accept OIDC logins when the provider omits email_verified (Microsoft Entra)
status: In Progress
assignee: []
created_date: '2026-12-16T23:58:54Z'
updated_date: '2026-12-17T00:01:47Z'
field_updated_at:
  status: '2026-12-16T23:59:28.691Z'
  content: '2026-12-17T00:01:47.871Z'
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
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
Decision (user, 2026-12-16): reject only explicit email_verified=false; accept absent/null. No config option.

Implementation commit 816e7956. Draft MR: https://gitlab.com/crystal-forge/crystal-forge/-/merge_requests/362 (exact-head CI pending).
Verification blocker: every nix command in vm-agent fails: /etc/nix/nix.conf plugin-files=/nix/store/v5ci9yi2z02ilj0206db9bv3f5k9cmba-nix-grpc-store-dispatcher/lib/nix/plugins does not exist. cargo fmt --check and the cf-server-core-drv farm build were NOT run locally. Relying on MR CI (component-tests, database-tests).
<!-- SECTION:NOTES:END -->
