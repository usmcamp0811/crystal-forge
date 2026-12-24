---
id: TASK-534.10
title: 'M5: read-only api audience access tokens for allow-listed REST GET routes'
status: In Progress
assignee: []
created_date: '2026-12-22T16:13:55Z'
updated_date: '2026-12-24T00:35:29Z'
field_updated_at:
  status: '2026-12-22T16:16:21.284Z'
  content: '2026-12-24T00:35:29.735Z'
labels:
  - security
  - agent-access
  - api
dependencies:
  - TASK-534.3
  - TASK-534.4
references:
  - docs/knowledge/security/agent-access-tokens-mcp-remediation-context.md
  - docs/knowledge/security/access-token-service.md
  - docs/knowledge/security/mcp-server.md
  - docs/knowledge/security/api-authentication-and-authorization.md
parent_task_id: TASK-534
priority: high
type: feature
ordinal: 592000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

External tools cannot read Crystal Forge data through the REST API. Every
`/api/v1` route authenticates only with the browser session cookie
(`__Host-cf-session`) and CSRF header. OIDC login cannot be scripted, and a
session cookie is not a credential that an integration should hold.

Owner access tokens (`cfat_v1_`, TASK-534.3) exist, but they admit only the
`mcp` audience (`api_access_tokens.audience` CHECK in migration 0336,
`services/access_tokens.rs` create validation, `auth/authorization.rs`), and
only `POST /mcp` accepts them. Enterprise tools (BI dashboards such as Power BI,
GRC, SIEM, CMDB) that overlap with CF monitoring need plain HTTP GET access to
CVE, system and POA&M data. Most of that data and its routes already exist; the
missing piece is a scoped, non-session credential for them.

CF-AGENT-ACCESS-001 v1.1 reserves this as milestone M5: a dedicated audience
with separately approved scopes, never a silent widening of existing `mcp`
tokens.

## Goal

A token owner creates a read-only access token with audience `api` and uses it
as `Authorization: Bearer <token>` on an explicit allow-list of `GET` routes
under `/api/v1`. Responses are the same as the session responses for the same
effective scope.

## Decisions (approved by the maintainer, 2026-12-22)

| Topic | Decision |
| --- | --- |
| Token owner | Existing personal owner tokens. An org that wants a non-human owner creates a dedicated user account. Service principals stay in later M5 work. |
| Audience | New audience `api`. `cli` stays reserved for the future CLI. One audience per token; grants stay immutable. |
| Scopes | Reuse `cves:read` and `poams:read`. Add `systems:read`. `systems:read` is selectable only for `api` tokens. MCP tools and existing `mcp` tokens do not change. A route requires every scope its representation needs; a representation with POA&M data requires `poams:read` (review of !363, 2026-12-22). |
| Admin owners and credential | A token never acts as Admin. It reaches domain services only as `CredentialIdentity::Restricted` with its immutable grant, never as a browser session. Every read that refreshes authority intersects the grant with the owner's current active state, role or memberships, and active environments inside its transaction. No unassigned systems, no Admin-only routes. POA&M data is full or not found. This matches the MCP rule (review of !363, 2026-12-22). |
| Lifetime | Existing policy (default 30, max 90 days, `accessTokens.maxLifetimeDays`). |
| Limits | A process-wide bound of 32 pending token validations before authentication; 4 concurrent requests per validated token with 429, as for MCP; a 30-second request deadline (503). Existing per-route limits (page sizes, 1,000-row exports) do not change. |
| UI and release | Slice 2 adds a "Used by" choice (AI agent (MCP) / Integration (REST API)) to the existing Profile → Access Tokens create dialog. The scope list and the reveal screen follow the choice. |
| Contract | Hand-written OpenAPI 3.1 file for the allow-listed routes only, in the docs tree. No code-generation dependency. |
| Delivery | Stacked slices, one child task and Draft MR each. |

## Allow-list

All routes are `GET` under `/api/v1`. A route not in this table never accepts
a bearer token.

| Route | Scope | Slice |
| --- | --- | --- |
| `/systems`, `/systems/:id` | `systems:read` | 1 |
| `/systems/:id/cves`, `/systems/:id/cve-inventory`, `/systems/:id/cve-inventory-page` | `cves:read` and `poams:read` | 1 |
| `/cves`, `/cves/grouped`, `/cves/stats`, `/cves/packages` | `cves:read` | 1 |
| `/cves/inventory/pairs`, `/cves/inventory/groups`, `/cves/inventory/members` | `cves:read` | 1 |
| `/cves/export` | `cves:read` | 1 |
| `/cves/:cve_id`, `/cves/:cve_id/systems` | `cves:read` | 1 |
| `/poams/:id` | `poams:read` | 2 |
| `/poams`, `/poams/export` | `poams:read` | 3 (TASK-534.10.3, restricted register projection) |

Slices: 1 (TASK-534.10.1) audience, scope, admission, CVE and system routes; 2 (TASK-534.10.2) `GET /poams/:id` and the audience-aware Profile UI; 3 (TASK-534.10.3) the restricted POA&M register and its export. Interactive API documentation (Swagger UI) is TASK-565; generating the OpenAPI file from Rust is TASK-566.

`/cves/:cve_id/fleet` is excluded: its service accepts only browser sessions and has no restricted projection of POA&M dispositions and assignees.

## Session parity and its exception

Every allow-listed response equals the session response of a non-Admin user that holds exactly the token's effective environments, with one exception: when a POA&M linked to a system's CVE rows (active or historical) has a subject outside the token's effective environments, the per-system CVE routes return 404 for the token, while such a session receives the system with that POA&M omitted.

## Non-goals

- No bearer access to a state-changing route (`POST`, `PUT`, `PATCH`,
  `DELETE`), including the read-only `POST /cves/export`.
- No bearer access to token management, Admin, auth, user-preference, or
  Admin-only dashboard routes (`/cves/summary`, `/cves/vulnerabilities`,
  `/cves/top-systems`, `/cves/scan-freshness`).
- No change to `mcp` tokens or MCP tools. An `mcp` token never gains REST
  access.
- No service principals, OAuth, `cf` CLI, or longer token lifetimes.
- No acceptances or register exports in this task.
- No change to response shapes of the allow-listed routes.

## Architectural constraints

- Reuse `validate_presented_token` and `CredentialIdentity::Restricted`. Do not
  add a second token validator or token table.
- Implement bearer admission once, in the session-resolution path that
  `RequireAuth` and `authenticated_user_roles` share, or as one layer on the
  allow-listed routes. Do not add token checks to individual handlers.
- Encode the allow-list and scope map as one table in code. Tests compare it to
  the router so that a new route is never accepted by accident.
- The restricted actor carries the effective environment set and no Admin
  role. Handlers keep their existing role and environment checks.
- Server owns authorization. The Web UI uses only the existing token
  management API.
- Follow `cf-add-api-endpoint` and `cf-implement-ui` skills. Add migrations
  only after the collision check in `docs/agents/database-safety.md`, and
  update SQLx offline metadata.

## Verification plan

- Unit tests: audience admission (`mcp` vs `api`), scope checks, allow-list
  table vs router.
- Database tests: session vs bearer parity for each allow-listed route with a
  Viewer, an Operator and an Admin owner; revocation and expiry; cookie plus
  bearer rejection.
- Access integration scenario (extend `access.lifecycle`): create an `api`
  token in Profile, call `/cves/export` and `/systems` with it, confirm 401 on
  `/mcp` and on a write route.
- Validate the OpenAPI file with a schema validator in a Nix check.
- Exact-head GitLab results of `database-tests` and `database-launcher-tests`.

## Impact areas

cf-server auth (`auth/authorization.rs`, `auth/extractors.rs`,
`handlers/api/rbac.rs`), access token service and migrations, CVE/system/POA&M
handlers on the allow-list (routing only), Profile Access Tokens UI, security
and API docs, Access integration scenario.

## Risk

High. This adds a new authentication path to the REST API. Mitigations: GET-only
allow-list, scoped non-Admin actor, existing validator, fail-closed tests.

## Dependencies

TASK-534.3 (owner access token service), TASK-534.4 (MCP server, reference for
bearer admission and limits).

## Context

A customer wants to feed CF CVE data into a Power BI dashboard. Until this
ships, the interim path is `POST /mcp` with `list_remediation_work`.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Slice 1 (CVE and system routes, audience, scope, bearer admission, OpenAPI, docs) is merged
- [ ] #2 Slice 2 (POA&M routes and Profile audience choice) is merged
- [ ] #3 Every allow-listed route in the description accepts an api token with its scope; every other route rejects it with 401
- [ ] #4 OKF docs and the OpenAPI file describe exactly the allow-list and are linked from the API and security indexes
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Owner decisions after review of !363 (2026-12-22): (1) /api/v1/cves/:cve_id/fleet removed from the allow-list (service is browser-session only, no restricted projection of dispositions/assignees). (2) /systems/:id/cves, /cve-inventory, /cve-inventory-page require cves:read AND poams:read (rows carry POA&M summaries). (3) An api token is always CredentialIdentity::Restricted with its immutable grant, never BrowserSession; reads that refresh authority intersect the grant with owner state in their transaction; POA&M data is full or not found. (4) Admission takes the per-token concurrency permit before database work and runs under a 30 s deadline. (5) Profile UI audience labels and reveal instructions are deferred to slice 2; slice 1 must not be released to users without slice 2. (6) The REST api audience is recorded as an M5 amendment in docs/knowledge/security/agent-access-tokens-mcp-remediation-context.md.
<!-- SECTION:NOTES:END -->
