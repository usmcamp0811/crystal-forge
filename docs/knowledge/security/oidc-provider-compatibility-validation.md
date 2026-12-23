---
type: Testing Guide
title: "TASK-65.7 Provider Compatibility and Security Validation"
description: "Lists the OIDC provider claim shapes covered by tests (Authentik, Keycloak, Entra, Okta, generic), the security regression coverage, and the residual risks of that validation."
tags:
  - crystal-forge
  - auth
  - oidc
  - testing
implementation_status: implemented
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/auth-provider-compatibility-validation.md at commit 3b23d36f"
    title: "TASK-65.7 Provider Compatibility and Security Validation"
---
# TASK-65.7 Provider Compatibility and Security Validation

The historical TASK-65.7 provider matrix and HS256 rejection tests exist in
`auth/integration_matrix.rs` and `auth/security_regression.rs`. Their claim-shape
coverage does not establish TASK-534.2 authoritative reconciliation or a passing
current-source farm result. The callback now uses the strict authoritative group
extractor and source-aware [OIDC entitlement reconciliation](oidc-entitlement-ownership.md).

## Validation Matrix

`rolesClaim` means "claim path interpreted as authorization roles" in Crystal Forge.
Some providers expose these as `groups` while others expose them as `roles`; both map
to the same internal role extraction path.

| Provider | Claim shape exercised | Test coverage |
| --- | --- | --- |
| Authentik | `groups` array | `auth::integration_matrix::provider_matrix_authentik_groups_claim` |
| Keycloak | `realm_access.roles` nested claim | `auth::integration_matrix::provider_matrix_keycloak_realm_access_roles_claim` |
| Microsoft Entra | `roles` array | `auth::integration_matrix::provider_matrix_entra_roles_claim` |
| Okta | `groups` array | `auth::integration_matrix::provider_matrix_okta_groups_claim` |
| Generic OIDC | comma-separated `roles` string | `auth::integration_matrix::provider_matrix_generic_oidc_comma_separated_roles` |

## Security Regression Coverage

- Token validation rejects non-RSA algorithms (`HS256`) in JWT validation path.
- The historical role-extraction path degrades unexpected shapes to empty roles.
  The managed callback now separately requires authoritative evidence: malformed
  or missing groups deny login, while valid empty groups produce managed Viewer
  without managed memberships. Unresolved legacy ownership preserves login
  without freshness, subject to identity, activity and generation checks.
- OIDC unverified email denial (`email_verified=false`) maps to HTTP 403. An
  absent or `null` claim, as with Microsoft Entra ID, is accepted. The callback
  test `callback_rejects_only_explicitly_unverified_email` in
  `cf-server/tests/oidc_entitlements.rs` sends signed ID tokens through the
  HTTP callback for: absent, `null` and `true` (login succeeds); `false` (403);
  a non-boolean value (500, the token exchange fails while the
  `openidconnect` client parses the ID token); and a missing email (400).
  Denials create no user, external identity or session.
  `callback_does_not_recover_other_constraints_or_database_errors` proves that
  a new subject that presents an existing user's email, with or without
  `email_verified`, is not linked and changes no account state. See the
  [email_verified rule](oidc-entitlement-ownership.md#ordered-callback-reconciliation).
- `entra_group_object_id_bootstrap_mapping_requires_the_groups_claim` in
  `cf-server/tests/oidc_entitlements.rs` sends Entra-shaped ID tokens (group
  Object IDs in `groups`, no `roles`, no `email_verified`) through the HTTP
  callback. With `rolesClaim = "roles"` login is denied with no role or session.
  With `rolesClaim = "groups"` a bootstrap Admin mapping keyed by the group
  Object ID grants Admin and fresh entitlements.
- Agent key-auth path remains stable:
  - accepts valid signed payloads;
  - rejects tampered payloads with `401 Unauthorized`.

## Residual Risks

- Provider matrix is claim-shape coverage, not a full live-provider end-to-end matrix for all providers in CI.
- OIDC callback/database/session flow still relies on broader integration tests for complete lifecycle validation.
- Current-source farm verification of strict claim evidence, source ownership,
  failure fencing and callback/database lifecycle remains pending. Historical
  provider-shape coverage does not prove these contracts or future PAT admission.

## Related concepts

- [OIDC role mapping](oidc-role-mapping.md): the role mapping that consumes the extracted claims.
- [Session cookies and CSRF](session-cookies-and-csrf.md): session security that follows a validated login.
