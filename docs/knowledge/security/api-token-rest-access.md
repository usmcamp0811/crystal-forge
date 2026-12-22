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

TASK-534.10.1 (slice 1 of TASK-534.10, CF-AGENT-ACCESS-001 milestone M5)
implements the `api` audience, the `systems:read` scope, bearer admission and
the CVE and system routes below. Slice 2 (TASK-534.10.2) adds the POA&M
routes and the "Used by" choice in Profile > Access Tokens. Until slice 2
merges, the Profile UI creates only `mcp` tokens; use the
[interim procedure](#create-an-api-token-before-the-profile-ui-supports-it).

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
| Token caller as a scoped Viewer | `AuthenticatedUser::token_environment_ids` in `src/auth/extractors.rs`; `authenticated_reader` and `reader_environment_ids` in `src/handlers/api/rbac.rs` |
| Audience and scope catalog | `SCOPES` and `validate_shape` in `src/services/access_tokens.rs`; constants in `src/auth/authorization.rs` |
| Database allowlist | `migrations/0349_api_access_token_audience.sql` |
| Published contract | `packages/default/crates/cf-server/openapi/api-token-rest.json` (OpenAPI 3.1) |
| HTTP tests | `packages/default/crates/cf-server/tests/api_token_rest.rs` (database-test selection) |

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
  C -- yes --> D{One well-formed Bearer token and validate_presented_token admits it?}
  D -- no --> U
  D -- yes --> E{Audience is api?}
  E -- no --> U
  E -- yes --> F{Token grants the route scope?}
  F -- no --> G[403 forbidden]
  F -- yes --> H{Fewer than 4 requests of this token in flight?}
  H -- no --> R[429 rate_limited]
  H -- yes --> I[Handler runs as a Viewer limited to the token environments]
```

The effective environments are the token grant intersected with the owner's
current memberships (an Admin owner skips only the membership side) and with
active environments. The handler then sees a caller whose only role is Viewer
and whose environment set is fixed to those environments. Handlers keep their
existing role and environment checks, so the response is the same as for a
non-Admin browser session that holds exactly those environments.

Every response that the middleware admits or builds carries
`Cache-Control: no-store`. `last_used_at` is updated at most once every
5 minutes, as for MCP. The token is accepted only in the `Authorization`
header, never in a query parameter, and it never appears in a response or a
log line.

## Allow-list

All routes are `GET` under `/api/v1`. A route that is not in this table never
accepts a token. The authoritative list is `API_TOKEN_ROUTES`.

| Route | Scope |
| --- | --- |
| `/systems`, `/systems/:id` | `systems:read` |
| `/systems/:id/cves`, `/systems/:id/cve-inventory`, `/systems/:id/cve-inventory-page` | `cves:read` |
| `/cves`, `/cves/grouped`, `/cves/stats`, `/cves/packages` | `cves:read` |
| `/cves/inventory/pairs`, `/cves/inventory/groups`, `/cves/inventory/members` | `cves:read` |
| `/cves/export` | `cves:read` |
| `/cves/:cve_id`, `/cves/:cve_id/systems`, `/cves/:cve_id/fleet` | `cves:read` |

Response bodies and query parameters are those of the browser routes; see
[Systems API](../api/systems-api.md) and
[Fleet CVE Triage](../api/fleet-cve-triage-api.md). For bulk reads, use
`/cves/inventory/pairs` (paged with `offset` and `limit` up to 200, with an
exact `total`) or `/cves/export` (at most 1,000 rows, else 422).

Not accepted, by design: every `POST`, `PUT`, `PATCH` and `DELETE` route
(including the read-only `POST /cves/export`), token management, Admin, auth
and preference routes, and the Admin-only CVE dashboard routes
(`/cves/summary`, `/cves/vulnerabilities`, `/cves/top-systems`,
`/cves/scan-freshness`).

## Scopes

An `api` token may hold only these scopes. All are read scopes, available to
Viewer, Operator and Admin owners, and preselected in the policy.

| Scope | Grants |
| --- | --- |
| `cves:read` | The CVE routes and the per-system CVE routes. |
| `systems:read` | `/systems` and `/systems/:id`. `api` tokens only; MCP tools keep using `cves:read`. |
| `poams:read` | No REST route yet; slice 2 adds the POA&M routes. |

The policy endpoint `GET /api/v1/user/access-token-policy` returns the `mcp`
catalog in `scopes` (unchanged for deployed Web UI builds) and the `api`
catalog in `api_scopes`.

## Errors

| HTTP | `error` | Cause | Fix |
| --- | --- | --- | --- |
| 401 | `unauthorized` | Missing, malformed, unknown, expired or revoked token; an `mcp` token; a session cookie in the same request; a route or method outside the allow-list; owner deactivated; `accessTokens.enable = false`; stale OIDC entitlements of the owner. The response does not say which. | Check the route against the allow-list, send no cookie, and check the token status in Profile > Access Tokens. An OIDC owner signs in again to refresh entitlements. |
| 403 | `forbidden` | The token does not hold the route's scope. | Create a token with the scope; grants never change. |
| 404 | `not_found` (JSON) or text, as for the browser route | The resource does not exist or is outside the token's environments. | Check the token's environments and the owner's memberships. |
| 422 | text | `/cves/export` selected more than 1,000 rows. | Narrow the filters or use `/cves/inventory/pairs`. |
| 429 | `rate_limited` | Four requests of this token are already in flight. | Run requests of one token sequentially or with at most 4 in parallel. |

401 responses carry `WWW-Authenticate: Bearer realm="crystal-forge-api"`.

## Create an api token before the Profile UI supports it

Prerequisites: a signed-in browser session on the Crystal Forge Web UI, a
Viewer, Operator or Admin role, and at least one assigned active environment.
Tokens must be enabled (`services.crystal-forge.server.accessTokens.enable`,
default `true`). MCP does not need to be enabled.

Run these steps in the browser developer console of a Crystal Forge page:

1. Read the selectable environments and copy the `id` of each environment
   that the integration needs:

   ```js
   const policy = await (await fetch("/api/v1/user/access-token-policy")).json();
   console.table(policy.environments.map(({ id, name }) => ({ id, name })));
   ```

2. Create the token. Replace `<ENVIRONMENT_ID>` and the name. Keep only the
   scopes that the integration needs. `expires_in_days` must not exceed the
   server maximum (default 90):

   ```js
   const csrf = document.cookie.split("; ")
     .find((c) => c.startsWith("__Host-cf-csrf="))?.split("=")[1];
   const created = await (await fetch("/api/v1/user/access-tokens", {
     method: "POST",
     headers: { "content-type": "application/json", "x-csrf-token": csrf },
     body: JSON.stringify({
       name: "<INTEGRATION_NAME>",
       audience: "api",
       expires_in_days: 90,
       environment_ids: ["<ENVIRONMENT_ID>"],
       scopes: ["cves:read", "systems:read"],
     }),
   })).json();
   created.token;
   ```

3. Copy the value of `created.token`. It is shown only once. Store it in the
   integration's secret store. Do not paste it into tickets, chat or source
   files.

Expected result: the token appears in Profile > Access Tokens. A 400 response
lists field problems in `details.fields`; a 409 response reports the 20-token
limit, a duplicate name or an OIDC eligibility block.

Revoke and rotate in Profile > Access Tokens as for any token. Rotation keeps
the audience and issues a new secret.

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
        each if Record.HasFields(_, "next_offset") then Page(_[next_offset]) else null
    ),
    Rows = List.Combine(List.Transform(Pages, each _[items]))
in
    Table.FromRecords(Rows)
```

## Security rules

- A token never acts as Admin, even for an Admin owner. It never sees
  unassigned systems or Admin-only data.
- A token never reaches a state-changing route.
- A token never widens: the owner's current role, memberships, active flag and
  OIDC freshness bound every request.
- An `mcp` token gets 401 on every REST route, and an `api` token gets 401 on
  `/mcp`.
- The `accessTokens.enable` kill switch stops both audiences.

## Add a route to the allow-list

1. Confirm the route is a GET that a Viewer session may call and that its
   response reveals nothing beyond the caller's environments.
2. Add `(route pattern, scope)` to `API_TOKEN_ROUTES` in
   `src/auth/api_token.rs`. The pattern is the exact string in
   `bin/server.rs`.
3. Make the handler resolve its caller through `AuthenticatedUser`: either the
   `RequireAuth` extractor with a scope resolver that honors
   `token_environment_ids` (as `CveReadScope::for_user` does), or
   `rbac::authenticated_reader` with `Option<Extension<ApiTokenActor>>` and
   `rbac::reader_environment_ids`. A handler that reads memberships by
   `user_id` in SQL must take the token environment set instead.
4. Add the path to `openapi/api-token-rest.json` with `x-cf-scope`.
5. Add an HTTP case to `tests/api_token_rest.rs` and update the allow-list
   table in this document.

The unit tests `allow_list_matches_server_routes` and
`openapi_matches_allow_list` fail when the list, the router and the OpenAPI
file disagree. A handler that was not converted fails closed (it sees no
session and answers 403 or 401).

## Verify a change

- Unit tests (farm): `nix build .#packages.x86_64-linux.default.cf-server-core-drv --no-link`
  runs the `cf-server` library tests in its check phase, including the
  allow-list and OpenAPI checks.
- OpenAPI structure (run from the repository root; downloads the validator
  from the binary cache):

  ```sh
  nix shell nixpkgs#python3Packages.openapi-spec-validator -c \
    openapi-spec-validator packages/default/crates/cf-server/openapi/api-token-rest.json
  ```

  Expected output ends with `: OK`. The unit test checks route and scope
  agreement, not OpenAPI structure.
- Database tests: the `api_token_rest`, `access_tokens` and
  `agent_access_migration_order` targets run in the `database-tests` MR job;
  see [verification](../../agents/verification.md#database-test-selections).

## Troubleshooting

| Symptom | Check |
| --- | --- |
| 401 on every route | Does the token start with `cfat_v1_`? Is it an `api` token (`GET /api/v1/user/access-tokens/<TOKEN_ID>` from the owner's browser session returns `audience`)? Is a cookie sent too (browsers and some HTTP clients add one)? Is `accessTokens.enable` true? |
| 401 on one route only | The route or method is not in the allow-list. |
| 403 | The token lacks the scope in the allow-list table. |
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
