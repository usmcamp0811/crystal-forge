---
type: Security Model
title: REST API access with api access tokens
description: Explains how an integration reads CVE and system data from the REST API with an `api` audience access token - the allow-list, scopes, admission order, errors, limits, creating and using a token, adding a route, and troubleshooting.
tags:
  - crystal-forge
  - security
  - access-tokens
  - api
implementation_status: partial
generated:
  by: opencode/claude-opus-5-5
  at: 2026-12-22T12:00:00-06:00
sources:
  - id: admission
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/auth/api_token.rs at commit 4af1396a"
    title: REST bearer admission and allow-list (TASK-534.10.1 branch)
  - id: contract
    resource: "Crystal Forge repository file packages/default/crates/cf-server/openapi/api-token-rest.json at commit 4af1396a"
    title: OpenAPI contract of the allow-listed routes (TASK-534.10.1 branch)
  - id: migration
    resource: "Crystal Forge repository file packages/default/crates/cf-server/migrations/0349_api_access_token_audience.sql at commit 4af1396a"
    title: api audience and systems:read scope (TASK-534.10.1 branch)
---

# REST API access with api access tokens

## Status

TASK-534.10.1 (slice 1 of TASK-534.10) implements the `api` audience, the
`systems:read` scope, bearer admission and the CVE and system routes below.
The audience is an approved amendment to milestone M5 of
[CF-AGENT-ACCESS-001](agent-access-tokens-mcp-remediation-context.md#m5-rest-amendment-api-audience).
TASK-534.10.2 (slice 2) adds `GET /poams/:id` and the audience-aware Profile >
Access Tokens UI: the "Use with" select, the REST scope list, the REST reveal,
and REST labels in the list and the token details. The POA&M register and its
export (`/poams`, `/poams/export`) are TASK-534.10.3.

**Release gate:** release slice 1 only together with slice 2, because a slice
1 Web UI shows `api` tokens with MCP labels and MCP connection instructions.

This concept describes implemented code. Build and database-test results for
the exact head are recorded in the task, not here. The commit in the front
matter is the task base.

## Purpose

External tools (BI dashboards such as Power BI, GRC, SIEM and CMDB tools) need
plain HTTP reads of Crystal Forge CVE and system data. A browser session
cannot serve them: OIDC login cannot be scripted, and a session cookie is not
an integration credential. An `api` token is an owner access token
([access token service](access-token-service.md)) that authenticates only a
fixed list of GET routes. The [MCP server](mcp-server.md) uses the other
audience, `mcp`. A token has exactly one audience and never works on the
other endpoint.

## Where the code is

| Part | Location |
| --- | --- |
| Allow-list, admission middleware, unit tests | `packages/default/crates/cf-server/src/auth/api_token.rs` |
| Middleware registration | `packages/default/crates/cf-server/src/bin/server.rs` (`route_layer`, before the UI fallback) |
| Token caller and its restricted credential | `AuthenticatedUser::api_token` and `AuthenticatedUser::credential` in `src/auth/extractors.rs`; `authenticated_reader` and `reader_environment_ids` in `src/handlers/api/rbac.rs` |
| Grant rechecks inside transactions | `lock_receiver_read_scope` in `src/handlers/api/compliance.rs` (system detail); `fetch_authorized_system_cve_inventory_tx` in `src/queries/cves.rs` (system inventory); `restricted_read_audience` and `current_reading_actor_for_scopes_tx` in `src/services/poam.rs` (POA&M relationships) |
| Audience and scope catalog | `SCOPES` and `validate_shape` in `src/services/access_tokens.rs`; constants in `src/auth/authorization.rs` |
| Database allowlist | `migrations/0349_api_access_token_audience.sql` |
| Published contract | `packages/default/crates/cf-server/openapi/api-token-rest.json` (OpenAPI 3.1) |
| Profile UI (audience select, REST reveal, labels) | `TokenAudience` and `audience_scopes` in `packages/web-ui/src/components/access_tokens/logic.rs`; `CreateTokenDialog` and `RevealView` in `create.rs`; the details drawer in `manage.rs` |
| HTTP tests | `packages/default/crates/cf-server/tests/api_token_rest.rs`; library test `queries::cves::tests::authorized_system_inventory_rechecks_the_token_grant` (database-test selections) |

## Admission

`auth::api_token::admission` runs for every matched route. It does nothing
unless the request carries a `cfat_` credential in an `Authorization` header
on a path under `/api/`. Then the check order is fixed:

```mermaid
flowchart TD
  A[Request with cfat_ credential on /api/] --> B{Session cookie also present?}
  B -- yes --> U[401]
  B -- no --> C{GET on an allow-listed route?}
  C -- no --> U
  C -- yes --> D{One well-formed Bearer token with a parseable id?}
  D -- no --> U
  D -- yes --> P{Fewer than 32 validations pending in the process?}
  P -- no --> R[429 rate_limited]
  P -- yes --> V{validate_presented_token admits it and audience is api?}
  V -- no --> U
  V -- yes --> F{Token grants every scope of the route?}
  F -- no --> G[403 forbidden]
  F -- yes --> H{Fewer than 4 requests of this token in flight?}
  H -- no --> R
  H -- yes --> I[Handler runs with the restricted credential]
```

No database work happens before a process-wide admission permit
(`MAX_PENDING_ADMISSIONS`, 32). It bounds the database work that
unauthenticated requests can cause and allocates nothing per credential.
Per-token concurrency state (four requests) is created only for a token that
passed validation and is removed when the token's last in-flight request
ends; rejected credentials never add to it, and expired, rotated or revoked
tokens leave nothing behind. Validation, the scope check, the per-token
permit and the handler run under one 30-second deadline
(`REQUEST_TIMEOUT`, the same as MCP); on expiry the request is cancelled,
open transactions roll back, and the response is 503 `timeout`. A normal
admitted request runs about seven admission statements (token, OIDC identity,
owner roles and memberships, scopes, environments, active environments,
throttled `last_used_at`) before the handler.

### Restricted credential

The handler sees a caller whose only role is Viewer and whose credential is
`CredentialIdentity::Restricted` with the token's immutable grant. It is never
a browser session. Every read that refreshes authority intersects the grant
with the owner's current state inside its own transaction:

- active owner, and the owner's current Admin role (which skips only the
  membership side) or current memberships;
- active environments (also inside the POA&M read refresh);
- the scopes that the representation needs.

The token therefore never gains the owner's Admin bypass, unassigned systems,
or environments outside the grant, even when the system moves or the owner's
memberships change between admission and the read. Single-statement list
reads (`/systems`, `/cves...`) use the effective environments computed at
admission for that request.

POA&M data follows the full-or-not-found rule of the
[MCP server](mcp-server.md): when any POA&M linked to a system's CVE rows,
active or historical (completed plans and retired links included), has a
current or recorded subject outside the token's effective environments, the
per-system CVE routes return 404 for that system, the same response as for a
hidden system. The check runs on every related plan before visibility
filtering and history paging. No partial projection exists.

This is the one intended difference from session parity: a browser session
with the same environments receives the system with that POA&M omitted from
its summaries, while the token receives 404. Every other response equals
the session response for a non-Admin user that holds exactly the token's
effective environments.

Every response that the middleware admits or builds carries
`Cache-Control: no-store`. `last_used_at` is updated at most once every
5 minutes, as for MCP. The token is accepted only in the `Authorization`
header, never in a query parameter, and it never appears in a response or a
log line.

## Allow-list

All routes are `GET` under `/api/v1`. A route that is not in this table never
accepts a token. The token must hold every listed scope. The authoritative
list is `API_TOKEN_ROUTES`.

| Route | Scopes |
| --- | --- |
| `/systems`, `/systems/:id` | `systems:read` |
| `/systems/:id/cves`, `/systems/:id/cve-inventory`, `/systems/:id/cve-inventory-page` | `cves:read` and `poams:read` (the rows carry active and historical POA&M summaries) |
| `/cves`, `/cves/grouped`, `/cves/stats`, `/cves/packages` | `cves:read` |
| `/cves/inventory/pairs`, `/cves/inventory/groups`, `/cves/inventory/members` | `cves:read` |
| `/cves/export` | `cves:read` |
| `/cves/:cve_id`, `/cves/:cve_id/systems` | `cves:read` |
| `/poams/:id` | `poams:read` (restricted POA&M detail, TASK-534.10.2) |

`/poams/:id` is served by the restricted POA&M detail: the plan is returned
only when every current and recorded subject is inside the token's effective
environments, otherwise the hidden-plan 404. The browser route's history
paging parameters are not applied; the token receives the default history
pages.

The visibility decision and the whole response come from one consistent
state. `restricted_detail` (`src/services/poam.rs`) takes the restricted
write lock order before it decides: the grant environments, every current
and recorded subject system, the owner state, then the POA&M row `FOR SHARE`.
A system move, an environment deactivation and a finding-link change each
need one of those rows exclusively, so none can commit between the decision
and the last statement of the response. When a finding inside the token's
environments is linked while the read waits for its locks, the read returns
409 `concurrent_finding_change`; retry it. The HTTP tests
`poam_detail_read_blocks_scope_changes_until_it_commits`,
`poam_detail_observes_a_system_move_committed_during_the_lock_wait` and
`poam_detail_and_a_concurrent_out_of_scope_link_never_mix`
(`tests/api_token_rest.rs`) fix each interleaving with a lock holder.

Response bodies and query parameters are those of the browser routes; see
[Systems API](../api/systems-api.md) and
[Fleet CVE Triage](../api/fleet-cve-triage-api.md). For bulk reads, use
`/cves/inventory/pairs` (paged with `offset` and `limit` up to 200, with an
exact `total`; `next_offset` is `null` on the last page) or `/cves/export`
(at most 1,000 rows, else 422).

Not accepted, by design: every `POST`, `PUT`, `PATCH` and `DELETE` route
(including the read-only `POST /cves/export`), token management, Admin, auth
and preference routes, the Admin-only CVE dashboard routes (`/cves/summary`,
`/cves/vulnerabilities`, `/cves/top-systems`, `/cves/scan-freshness`), and
`/cves/:cve_id/fleet`, `/poams` and `/poams/export`. Their services accept only
browser sessions and have no restricted projection yet (fleet dispositions and
assignees; the POA&M register and its export, owned by TASK-534.10.3).

## Scopes

An `api` token may hold only these scopes. All are read scopes, available to
Viewer, Operator and Admin owners, and preselected in the policy.

| Scope | Grants |
| --- | --- |
| `cves:read` | The CVE routes; with `poams:read`, the per-system CVE routes. |
| `poams:read` | `/poams/:id`; with `cves:read`, the per-system CVE routes. |
| `systems:read` | `/systems` and `/systems/:id`. `api` tokens only; MCP tools keep using `cves:read`. |

The policy endpoint `GET /api/v1/user/access-token-policy` returns the `mcp`
catalog in `scopes` (unchanged for deployed Web UI builds) and the `api`
catalog in `api_scopes`.

## Errors

| HTTP | `error` | Cause | Fix |
| --- | --- | --- | --- |
| 401 | `unauthorized` | Missing, malformed, unknown, expired or revoked token; an `mcp` token; a session cookie in the same request; a route or method outside the allow-list; owner deactivated; `accessTokens.enable = false`; stale OIDC entitlements of the owner. The response does not say which. | Check the route against the allow-list, send no cookie, and check the token status. An OIDC owner signs in again to refresh entitlements. |
| 403 | `forbidden` | The token does not hold every scope of the route. | Create a token with the scopes; grants never change. |
| 404 | `not_found` (JSON) or text, as for the browser route | The resource does not exist or is outside the token's environments, or (per-system CVE routes) a linked POA&M has a subject outside them. | Check the token's environments and the owner's memberships. |
| 409 | `concurrent_finding_change` | `/poams/:id` only: a finding inside the token's environments was linked to the POA&M while the read waited for its locks. | Retry the request. |
| 422 | text | `/cves/export` selected more than 1,000 rows. | Narrow the filters or use `/cves/inventory/pairs`. |
| 429 | `rate_limited` | Four requests of this token are already in flight. | Run requests of one token sequentially or with at most 4 in parallel. |
| 503 | `timeout` | The request took longer than 30 seconds. | Narrow the request (filters, smaller pages) and retry. |

401 responses carry `WWW-Authenticate: Bearer realm="crystal-forge-api"`.

## Create an api token

Prerequisites: a signed-in browser session on the Crystal Forge Web UI, a
Viewer, Operator or Admin role, and at least one assigned active environment.
Tokens must be enabled (`services.crystal-forge.server.accessTokens.enable`,
default `true`). MCP does not need to be enabled.

1. Open Profile > Access Tokens and select **Create access token**.
2. Type a token name that identifies the integration.
3. In **Use with**, select **Integration (REST API)**. The capability list
   changes to the three REST scopes, all selected. Clear the scopes that the
   integration does not need.
4. Select an expiration and the environments that the integration reads.
5. Select **Create token**.
6. In the reveal dialog, copy the token and store it in the integration's
   secret store. It is shown only once. Do not paste it into tickets, chat or
   source files. The dialog also shows the **REST API base URL** of this
   server and a `curl` example.
7. Tick the acknowledgement and select **Done**.

Expected result: the token is listed with the type **REST API**, and its
details show the audience `REST API (api)`. A field message in the dialog
reports a problem with the name, environments or scopes; a message at the top
of the dialog reports the 20-token limit, a duplicate name or an OIDC
eligibility block.

The **Use with** select is disabled and offers only MCP when the server
returns no `api_scopes` in its policy, which means that the server predates
TASK-534.10.1. Upgrade the server.

Rotate and revoke an `api` token in Profile > Access Tokens as for any token.
Rotation keeps the name, audience, scopes and environments, revokes the old
token, and shows the REST reveal for the replacement.

## Use the token

Run on any host that can reach the server. Replace `<CF_HOST>`; keep the token
in an environment variable so it stays out of shell history:

```sh
read -rs CF_API_TOKEN && export CF_API_TOKEN
curl --fail-with-body -H "Authorization: Bearer $CF_API_TOKEN" \
  "https://<CF_HOST>/api/v1/systems?per_page=100"
curl --fail-with-body -H "Authorization: Bearer $CF_API_TOKEN" \
  "https://<CF_HOST>/api/v1/cves/inventory/pairs?limit=200&offset=0"
curl --fail-with-body -H "Authorization: Bearer $CF_API_TOKEN" \
  -o cves.csv "https://<CF_HOST>/api/v1/cves/export?format=csv"
```

Expected result: HTTP 200 with JSON (or the CSV file). Do not send a cookie
with these requests.

Power BI (Power Query M) reads a page the same way. Put the token in a Power
BI parameter named `CfToken`, not in the query text, and keep `RelativePath`
so that scheduled refresh accepts the source. This example has not been run
against Power BI by the Crystal Forge tests; confirm a refresh in Power BI
Desktop and, for scheduled refresh, in the Power BI service (data source
credential: Anonymous, because the token travels in a header):

```m
let
    Page = (offset as number) => Json.Document(Web.Contents("https://<CF_HOST>", [
        RelativePath = "api/v1/cves/inventory/pairs",
        Query = [limit = "200", offset = Number.ToText(offset)],
        Headers = [Authorization = "Bearer " & CfToken]
    ])),
    Pages = List.Generate(
        () => Page(0),
        each _ <> null,
        each if _[next_offset] <> null then Page(_[next_offset]) else null
    ),
    Rows = List.Combine(List.Transform(Pages, each _[items]))
in
    Table.FromRecords(Rows)
```

## Security rules

- A token is always `CredentialIdentity::Restricted` with its immutable
  grant, never a browser session. Handlers pass `AuthenticatedUser::credential`
  to domain services.
- A token never acts as Admin, even for an Admin owner. It never sees
  unassigned systems or Admin-only data.
- Reads that refresh authority recheck the grant inside their transaction.
- POA&M data is full or not found.
- A token never reaches a state-changing route.
- A token never widens: the owner's current role, memberships, active flag and
  OIDC freshness bound every request.
- An `mcp` token gets 401 on every REST route, and an `api` token gets 401 on
  `/mcp`.
- The `accessTokens.enable` kill switch stops both audiences.

## Add a route to the allow-list

1. Confirm the route is a GET that a Viewer session may call and that its
   response reveals nothing beyond the caller's environments.
2. Add `(route pattern, scopes)` to `API_TOKEN_ROUTES` in
   `src/auth/api_token.rs`. The pattern is the exact string in
   `bin/server.rs`. List every scope that the response needs; a response
   with POA&M data needs `poams:read`.
3. Make the handler resolve its caller through `AuthenticatedUser`: either the
   `RequireAuth` extractor, or `rbac::authenticated_reader` with
   `Option<Extension<ApiTokenActor>>`. Then follow every authorization path
   the handler takes:
   - Pass `AuthenticatedUser::credential()` to domain services. Never build
     a `CredentialIdentity::BrowserSession` for a token caller.
   - A query or lock that rechecks visibility by `user_id` must also take
     `AuthenticatedUser::token_grant_environment_ids()` and intersect it with
     the owner state in the same transaction (see
     `fetch_authorized_system_cve_inventory_tx`).
   - A single-statement scope resolver may use
     `AuthenticatedUser::token_environment_ids()` (as
     `CveReadScope::for_user` does).
   - A service that requires a browser session (`require_browser_session`)
     cannot serve the route; leave the route out.
4. Add the path to `openapi/api-token-rest.json` with `x-cf-scopes`.
5. `tests/api_token_rest.rs` calls every allow-listed route; mount the new
   handler in its `router`, extend `concrete_path` if the route needs query
   parameters, and add a case with an Admin-owned token and data outside the
   grant. Update the allow-list table in this document.

The unit tests `allow_list_matches_server_routes` and
`openapi_matches_allow_list` fail when the list, the router and the OpenAPI
file disagree. A handler that was not converted fails closed (it sees no
session and answers 403 or 401).

## Verify a change

- Unit tests (farm): `nix build .#packages.x86_64-linux.default.cf-server-core-drv --no-link`
  runs the `cf-server` library tests in its check phase, including the
  allow-list and OpenAPI checks.
- OpenAPI structure: the `cf-server-core-drv` `postCheck` runs
  `openapi-spec-validator` on the contract, so the farm build above fails on
  an invalid file. To run it alone (from the repository root; downloads the
  validator from the binary cache):

  ```sh
  nix shell nixpkgs#python3Packages.openapi-spec-validator -c \
    openapi-spec-validator packages/default/crates/cf-server/openapi/api-token-rest.json
  ```

  Expected output ends with `: OK`. The unit test checks route and scope
  agreement, not OpenAPI structure.
- End to end: the Access integration scenario case
  `api-token-reads-rest-allow-list-on-the-deployed-server`
  (`checks/integration-access/scenarios/fragments/access-tokens.py`) creates
  an `api` token on the deployed server and reads REST routes with it.
  `api-token-reads-an-existing-poam-only-inside-its-environments` reads an
  existing POA&M (200) and gets 404 for one outside the token's environments
  and for an absent id.
  `api-token-browser-rest-lifecycle-create-read-rotate-revoke` creates,
  rotates and revokes a token in the Profile UI (browser phase `rest` in
  `access-tokens.cjs`) and checks which secret reads after each step.
- Profile UI rules (farm): `nix build .#packages.x86_64-linux.web-ui --no-link`
  runs the `web-ui` unit tests, including the audience tests in
  `components::access_tokens::logic::tests`.
- Database tests: the `api_token_rest`, `access_tokens` and
  `agent_access_migration_order` targets and the library test
  `queries::cves::tests::authorized_system_inventory_rechecks_the_token_grant`
  run in the `database-tests` MR job;
  see [verification](../../agents/verification.md#database-test-selections).

## Troubleshooting

| Symptom | Check |
| --- | --- |
| 401 on every route | Does the token start with `cfat_v1_`? Is it an `api` token (`GET /api/v1/user/access-tokens/<TOKEN_ID>` from the owner's browser session returns `audience`)? Is a cookie sent too (browsers and some HTTP clients add one)? Is `accessTokens.enable` true? |
| 401 on one route only | The route or method is not in the allow-list. |
| 403 | The token lacks a scope in the allow-list table. Per-system CVE routes need both `cves:read` and `poams:read`. |
| 404 on a per-system CVE route of a visible system | A POA&M linked to the system has a subject outside the token environments (full or not found). Grant the token those environments, or read `/cves/inventory/pairs` instead. |
| 503 `timeout` | The request exceeded 30 seconds; narrow it. |
| Empty lists | The token's environments are inactive or no longer assigned to the owner; token detail in Profile shows granted versus current effective access. |
| 429 | Reduce parallel requests per token to 4. |

Server logs record database failures during admission as
`api token: environment lookup failed` and `last_used_at` write failures as
`api token: last_used_at update failed`, with the token id only.

## Rollback

Revoke the tokens in Profile > Access Tokens, or set
`services.crystal-forge.server.accessTokens.enable = false` to stop all token
admission (MCP included) without deleting tokens. Migration 0349 only widens
two CHECK constraints and changes no rows; there is no down migration.

Revoke every `api` token before you deploy an older server. Older code has no
REST admission, so `api` tokens read no REST data there. Older `/mcp` code
does not compare the audience at admission: an `api` token can call
`initialize` and `tools/list`, but every tool refuses it because the grant
check requires audience `mcp`.

## Related concepts

- [Owner access token service](access-token-service.md)
- [MCP server](mcp-server.md)
- [API authentication, sessions, and role-based authorization](api-authentication-and-authorization.md)
- [Agent Access Tokens, MCP, and Remediation Context](agent-access-tokens-mcp-remediation-context.md)
