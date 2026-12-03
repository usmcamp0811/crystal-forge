---
type: Security Model
title: MCP server
description: Describes the MCP endpoint (read tools, token-scoped write tools, policy authoring tools, bundle drafts and impact preview) at POST /mcp - enabling it, client configuration with a static access-token bearer header, protocol versions, stateless transport, limits, authentication failures, tools, unsupported features and security rules.
tags:
  - crystal-forge
  - security
  - mcp
  - access-tokens
implementation_status: partial
sources:
  - id: transport
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/mcp/mod.rs at commit 04f4ae9b"
    title: MCP transport handler
  - id: tools
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/mcp/tools.rs at commit 04f4ae9b"
    title: MCP tool definitions and execution
  - id: compliance-read
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/mcp/compliance_read.rs at commit f4fcba6f"
    title: MCP compliance read tools
  - id: policy-authoring
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/mcp/policy_authoring.rs at commit a7eddf68"
    title: MCP policy authoring tools
  - id: policy-authoring-service
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/services/policy_authoring.rs at commit a7eddf68"
    title: Policy authoring service shared with the Admin browser handlers
  - id: policy-revision-migration
    resource: "Crystal Forge repository file packages/default/crates/cf-server/migrations/0344_policy_draft_revision_and_agent_attribution.sql at commit a7eddf68"
    title: Draft revision and version-level agent attribution
  - id: bundle-authoring
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/mcp/bundle_authoring.rs at commit ed3ea1bb"
    title: MCP bundle draft and impact preview tools
  - id: bundle-authoring-service
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/services/bundle_authoring.rs at commit ed3ea1bb"
    title: Bundle draft and candidate impact preview service
  - id: bundle-revision-migration
    resource: "Crystal Forge repository file packages/default/crates/cf-server/migrations/0345_bundle_draft_revision_and_agent_attribution.sql at commit ed3ea1bb"
    title: Bundle draft revision and version-level agent attribution
  - id: resolver
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/compliance/resolver.rs at commit ed3ea1bb"
    title: Effective-policy resolver with the candidate preview mode
  - id: compliance-catalog
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/queries/compliance_catalog.rs at commit f4fcba6f"
    title: Compliance catalog queries
  - id: config
    resource: "Crystal Forge repository file packages/default/crates/cf-config/src/config/server.rs at commit 04f4ae9b"
    title: mcp_enable and mcp_public_url configuration and validation
  - id: opencode-docs
    resource: "https://opencode.ai/docs/mcp-servers/"
    title: OpenCode MCP servers documentation (remote server configuration), read 2026-11-19
---

# MCP server

## Status and authority

TASK-534.4 implements milestone M2 of
[CF-AGENT-ACCESS-001 v1.1](agent-access-tokens-mcp-remediation-context.md):
an MCP endpoint in cf-server. A coding agent uses an owner access token from
the [access token service](access-token-service.md) as a static bearer header
and calls four read tools. TASK-534.5 (milestone M4) adds three write tools and
one scan read tool. A token can write only when its owner selected a write
scope at creation; there is no server switch for writes. TASK-534.6 adds five
read tools for the global compliance catalog; see
[Compliance read tools](#compliance-read-tools). TASK-534.7 adds five policy
authoring tools that create, update, validate, preview and import untrusted
policy drafts; see [Policy authoring tools](#policy-authoring-tools).
TASK-534.8 adds two tools that create and update untrusted compliance bundle
drafts from exact policy version IDs, and one tool that previews the effect of
a candidate bundle version on a system or environment; see
[Bundle authoring and impact preview](#bundle-authoring-and-impact-preview).
TASK-534.9 adds two configuration scan read tools.

This concept describes implemented code. It does not describe verified
behavior: build and test results for the exact head are recorded in the task,
not here. The source commit in the front matter is the task base; the
implementation follows it on the task branch.

The integration is a manually configured bearer-token integration. It is not
MCP OAuth authorization. A client that supports only MCP OAuth cannot connect.

## Enabling

MCP is disabled by default. Enable it in the NixOS module:

```nix
services.crystal-forge.server = {
  accessTokens.enable = true; # default; MCP requires it
  mcp = {
    enable = true;
    publicUrl = "https://forge.example.com/mcp";
  };
};
```

The options map to `mcp_enable` and `mcp_public_url` in `[server]`. See
[server configuration reference](../operations/server-configuration-reference.md)
and [NixOS module configuration](../operations/nixos-module-configuration.md).
Startup fails when `mcp_public_url` is invalid or when `mcp_enable` is `true`
and `access_tokens_enable` is `false`.

Set `publicUrl` to the URL that clients use through the reverse proxy. The
server never derives the URL from request headers. When `publicUrl` is unset:

- the token reveal cannot show the endpoint URL;
- every request that carries an `Origin` header is rejected with 403.

With MCP disabled, `/mcp` returns 404 for every method and the access-token
policy reports `mcp.enabled = false` and `mcp.url = null`. With MCP enabled,
the policy reports `mcp.enabled = true` and `mcp.url = mcp_public_url`.

Admins see the configuration in the Server tab. The card reads
`GET /api/v1/admin/mcp/status` (Admin session only). The response reports
`enabled`, `public_url`, `protocol_versions`, `transport`, `authentication`,
`login_source` (the server `auth_mode`), `phase`, `tools`,
`access_tokens_enabled`, `max_token_lifetime_days`, `active_token_count`
(non-revoked, unexpired tokens of all owners) and `warnings`. A warning is
reported when MCP is enabled without a public URL and when the public URL uses
`http`. The status endpoint changes nothing; enablement and the URL are managed only in
NixOS configuration.

## Client configuration

Every MCP client needs two values:

- URL: the configured public URL, for example `https://forge.example.com/mcp`.
- Header: `Authorization: Bearer <token>`, where `<token>` is a `cfat_v1_`
  access token with audience `mcp`.

Keep the token in an environment variable, for example `CF_MCP_TOKEN`, and let
the client expand it into the header. Do not write the token into a
configuration file that is committed or shared. Disable the client's OAuth
discovery for this server when the client has such a setting.

OpenCode example (`opencode.jsonc`, format from the OpenCode MCP servers
documentation for remote servers with a header credential):

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "crystal-forge": {
        "type": "remote",
        "url": "https://forge.example.com/mcp",
        "oauth": false,
        "headers": { "Authorization": "Bearer {env:CF_MCP_TOKEN}" },
      },
    },
  },
}
```

## Protocol

| Item | Behavior |
| --- | --- |
| Transport | MCP Streamable HTTP, stateless. `POST /mcp` only. |
| Messages | One JSON-RPC 2.0 message per request. Batches (JSON arrays) get 400 with -32600. |
| Responses | `application/json` only. No SSE stream. No server-initiated message. |
| Sessions | None. The server never sends `Mcp-Session-Id` and ignores a received one. |
| Protocol versions | `2025-11-25` (preferred), `2025-06-18`, `2025-03-26`. |
| Negotiation | `initialize` echoes the client `protocolVersion` when it is supported, else returns `2025-11-25`. |
| `MCP-Protocol-Version` header | Optional. When present and not supported: 400 with -32600 that names the supported versions. |
| Methods | `initialize`, `ping`, `tools/list`, `tools/call`. Other methods get -32601. |
| Notifications | Any message without `id` gets 202 with an empty body. None is processed; `notifications/cancelled` cannot stop a request in a stateless server. |
| Capabilities | `tools` with `listChanged: false`. |
| GET, DELETE | 405 with `Allow: POST` (404 when MCP is disabled). |

`tools/list` returns every tool that the token's scopes allow in one page and
ignores `cursor`. `tools/call` takes `name` and `arguments`. A successful call
returns the tool result as pretty-printed JSON text in `content` and as
`structuredContent`, with `isError: false`.

## Request handling

```mermaid
sequenceDiagram
  autonumber
  participant Agent as Coding agent
  participant MCP as cf-server POST /mcp
  participant Tokens as Access token validation
  participant Tools as MCP tools
  participant DB as PostgreSQL
  Agent->>MCP: tools/call with Authorization Bearer token
  alt mcp_enable is false
    MCP-->>Agent: 404
  else Origin present and not the public URL origin
    MCP-->>Agent: 403
  else token missing, malformed or not admitted
    MCP->>Tokens: validate_presented_token
    Tokens->>DB: token, owner and grant lookup
    Tokens-->>MCP: rejected
    MCP-->>Agent: 401 with WWW-Authenticate and error -32001
  else token admitted
    MCP->>Tokens: validate_presented_token
    Tokens->>DB: token, owner and grant lookup
    Tokens-->>MCP: grant and current owner state
    MCP->>DB: touch last_used_at (at most once per 5 minutes)
    alt content type, protocol header or concurrency check fails
      MCP-->>Agent: 415, 400 or 429
    else checks pass
      MCP->>Tools: call_tool within 30 s
      Tools->>DB: reauthorize and read within effective environments
      Tools-->>MCP: result or tool error
      MCP-->>Agent: 200 with JSON-RPC result
    end
  end
```

The check order is fixed: configuration, `Origin`, authentication,
`Content-Type`, `MCP-Protocol-Version`, concurrency, body size, JSON-RPC shape.
Authentication runs before the body is read. No tool runs for an
unauthenticated request.

## Limits

| Limit | Value | Result when exceeded |
| --- | --- | --- |
| Request body | 1 MiB | 413 with -32600 |
| Whole request (authentication, `last_used_at` write, body read, tool call) | 30 s from the enabled check | During the tool call: tool error `internal_error`, message `The request timed out`. Before the tool call (slow token lookup or slow body upload): 503 with -32603 `The request timed out`. The pending work is cancelled and the concurrency permit is released. |
| Remediation lookup | Follows the system CVE inventory pages until the exact CVE and package match or the inventory ends | Bounded by the request deadline; an inventory that changes between pages gives `internal_error` (retry) |
| Concurrent requests per token | 4 | 429 with -32002 `Too many concurrent requests for this token` |
| `last_used_at` write | at most once per 5 minutes per token | Later requests do not write |

The concurrency limit is per process. The server keeps one small semaphore
entry for each token id that it has seen since start. A request over the limit
fails at once; it does not wait.

## Authentication failures

Only `Authorization: Bearer <token>` authenticates. The scheme matches in any
letter case. Exactly one `Authorization` header is allowed. Browser session
cookies and URL query parameters such as `?token=` never authenticate.

Every authentication failure gets the same response: HTTP 401,
`WWW-Authenticate: Bearer realm="crystal-forge-mcp"` and the body
`{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"Unauthorized"}}`.
The response does not tell a missing, malformed, unknown, expired, revoked or
ineligible token apart. Admission applies every rule of
`validate_presented_token`, including `access_tokens_enable`, owner state and
OIDC entitlement freshness, on each request. A revoked token fails on its next
request.

## Errors

| Condition | HTTP | JSON-RPC |
| --- | --- | --- |
| `Origin` not allowed | 403 | -32600 |
| Wrong `Content-Type` | 415 | -32600 |
| Unsupported `MCP-Protocol-Version` | 400 | -32600 |
| Body is not JSON | 400 | -32700 |
| Not one JSON-RPC 2.0 object, or `id` not a string or number | 400 | -32600 |
| Unknown method | 200 | -32601 |
| `tools/call` without a string `name`, or an unknown tool | 200 | -32602 |

A known tool that fails returns a result with `isError: true`. Its text is a
JSON object with `error` and `message`:

| `error` | Meaning |
| --- | --- |
| `invalid_arguments` | The arguments do not match the tool input schema. |
| `forbidden` | The token or the owner lacks a required scope or role now. |
| `not_found` | The resource does not exist or is not visible to the token. The two cases are indistinguishable. |
| `internal_error` | The call failed or timed out. The server logs the detail with the token id only. When the Nix syntax validator gave no verdict within its 2-second deadline, the message says so and asks for a retry; nothing was checked or written. |

## Tools

Every call authorizes again. `call_tool` first rejects a tool whose scopes
include an Admin-only scope when the owner is not Admin at this request's
admission (`forbidden`). `create_policy_draft`, `update_policy_draft`,
`validate_policy_draft` (`policies:draft`), `import_policy_draft`
(`policies:import`), `create_bundle_draft` and `update_bundle_draft`
(`bundles:draft`) need an Admin-only scope. It then
checks the tool's scopes and computes the effective environments as
`CredentialIdentity::Restricted(grant).reading_environments(owner_is_admin, owner_environments, required_scopes, now)`
and keeps only active environments (`environments.is_active` true; NULL is
treated as inactive). An Admin owner skips only the membership side; the token
environments always apply. A missing scope gives `forbidden`. An empty
effective set gives empty lists and `not_found` for single resources.
`tools/list` shows a tool only when the token holds all of its scopes.

| Tool | Scopes | Inputs | Output | Limits and rules |
| --- | --- | --- | --- | --- |
| `find_systems` | `cves:read` | `query` (required, 1 to 200 characters), `limit` | `systems`, `has_more` | Matches the whole hostname or effective configuration name without regard to case. Orders matches by case-folded hostname, then system ID. `has_more` indicates truncation; there is no discovery cursor. |
| `list_systems` | `cves:read` | `environment_id`, `flake_id`, `name_contains` (1 to 200 characters), `limit`, `cursor`; all optional | `systems`, `has_more`, `next_cursor` | Pages every system in the effective environments, inactive systems included, in the `find_systems` order. `environment_id` outside the effective set gives `invalid_arguments`. `name_contains` matches a literal fragment of the hostname or effective configuration name without regard to case. The cursor is bound to the three filters. |
| `list_scan_findings` | `cves:read` | `system_id` (required), `scan_id`, `severity`, `package` (exact, case-sensitive canonical package name, 1 to 200 characters), `limit`, `cursor` | `system`, `selection`, `evidence_kind`, `evidence_representation`, `is_runtime_authoritative`, `read_only`, `state`, `head`, `scan_request_target`, `attempt`, `latest_sealed_scan`, `provenance`, `counts`, `findings`, `has_more`, `next_cursor` | Defaults to the registered configuration at flake HEAD. An explicit `scan_id` selects only that sealed scan if it belongs to the registered flake and configuration. |
| `list_system_scans` | `cves:read` | `system_id` (required), `commit` (full hash or a prefix of 7 to 40 hex digits, any letter case), `limit`, `cursor` | `system`, `evidence_kind` (`configuration_scan`), `head_commit_hash`, `scans` (`scan_id`, `commit_id`, `commit_hash`, `derivation_id`, `completed_at`, `scanner`, `counts`, `is_head`, `is_runtime_authoritative`), `has_more`, `next_cursor` | Lists sealed scans of the registered flake and configuration, newest first by completion time, then scan ID. Every listed `scan_id` is accepted by `list_scan_findings`. Failed and pending scans are not listed. |
| `list_remediation_work` | `cves:read`; `include_poams=true` also needs `poams:read` | `environment_ids` (optional UUID array), `severity` (optional array of `critical`, `high`, `medium`, `low`, `unknown`), `limit`, `cursor`, `include_poams` (default `false`) | `items`: `system_id`, `hostname`, `environment_id`, `environment_name`, `cve_id`, `package_name`, `installed_version`, `fixed_version`, `severity`, `evidence_authority` (`exact_current_scan`), `scan_id`, `scan_completed_at`, and `poam` (`id`, `human_id`, `title`, `status`, or null) only with `include_poams`; `next_cursor` | One item per system, CVE and package from `view_current_exact_cve_occurrences`, filtered by the effective environments in SQL. Ordered by CVE, package, system ID. An `environment_ids` entry outside the effective set gives `invalid_arguments`; the selector never widens the set. No totals. |
| `get_system_security_context` | `cves:read` | `system_id` (required), `severity`, `limit`, `cursor` | `system` (`id`, `hostname`, `management_mode`, `environment`, `is_active`), `evidence` (`authority`, `current_state`, `exact_authority_failure`, `source`, `running_target`, `read_only`, `note`), `vulnerabilities` (`cve_id`, `package_name`, `canonical_package_name`, `installed_version`, `fixed_version`, `severity`, `cvss_score`, `status`, `description`, `first_seen`, `published_at`), `has_more`, `next_cursor` | Reads the System Detail Current CVE inventory. `no_scan` is not clean. External and Reference systems have no managed running report and no current findings. |
| `get_remediation_context` | `cves:read`, `provenance:read` | `system_id`, `cve_id` (`CVE-YYYY-NNNN`, any letter case), `package_name` (1 to 200 characters); all required | `evidence_key` (`system_id`, `scan_id`, `cve_id`, `package_name`, `occurrence_derivation_path`), `package` (`installed_version`, `fixed_version`), `target` (`generation`, `store_path`, `derivation_path`, `commit_hash`, or null), `scan`, `attribution` (`status: unknown`), `hints`, `hints_are_authoritative: false` | `not_found` when the current scan of the system has no such CVE and package. `target` comes from `view_current_cve_authority` and is null when it names another scan. No flake repository URL is returned. Source and module attribution is unknown until TASK-271. Hints appear only when a fixed version is known. |
| `get_poam_detail` | `poams:read` | `poam_id` (required) | `visibility: "full"` and `poam`, the browser POA&M detail with default history pages | Full or not found: see below. |

Collections default to 25 items. `limit` accepts 1 to 100; other values give
`invalid_arguments`. Cursors are opaque base64url values. A
`list_remediation_work` cursor is bound to the tool, `environment_ids` and
`severity`. A `get_system_security_context` cursor is bound to the system, the
evidence source and the filters. A cursor reused with other filters gives
`invalid_arguments`. A malformed or altered cursor also gives
`invalid_arguments`, including a keyset position with a NUL character, which
PostgreSQL text cannot store. A cursor never grants access: each page is filtered by the
effective environments of its own call. Unknown argument fields give
`invalid_arguments`.

A hidden system or POA&M gives `not_found`, the same result as a nonexistent
one. The system check runs before the cursor is read, so a cursor cannot tell
the two cases apart.

### Configuration scan inventory

`find_systems`, `list_systems`, `list_scan_findings` and `list_system_scans`
use one read-only database snapshot per call. They recheck the active token, owner, memberships and environments in
that snapshot. The recheck can narrow the admitted scope but cannot widen it.
The system objects contain `system_id`, `hostname`, `configuration_name`,
`flake_id`, `environment` (`id` as UUID, `name`), `management_mode`, and
`is_active`. `flake_id` is the database's `flakes.id`, a PostgreSQL `integer`
(32-bit, serialized as a JSON number), or null when no flake is registered.
The effective configuration name is the registered configuration name, or the
hostname when the registered name is empty.

For `list_scan_findings`, omit `scan_id` to select `flake_head`. HEAD requires
`flakes.snapshot_ready_at` and position zero in the branch snapshot. The tool
looks up the exact NixOS configuration on that commit. It uses
`view_derivation_execution_evidence` to check for a completed build with a
derivation path and a recorded output path, then selects the newest completed
schema-1 scan of that execution. A physical alias alone does not prove
execution reuse. The tool never falls back to an older HEAD. An explicit
`scan_id` selects `exact_scan` and
may identify historical or archived evidence. An absent, unrelated or
unsealed explicit scan gives `not_found`, before cursor validation.

`state` is `head_not_ready` when there is no ready position-zero commit,
and `target_not_ready` when HEAD is ready but has no usable evaluation or built
output for the registered configuration. For a usable target, the state is
`no_scan_for_head` when there is no qualifying scan or active attempt, and
`scan_pending_for_head` when a scan is active but no sealed evidence is
available. `attempt` gives the exact lifecycle status, such as `pending` or
`in_progress`. If completed evidence exists, `state` is `completed` even when
a newer attempt is active. A source-less response has no counts; it does not
indicate a clean scan.

With completed evidence, `evidence_representation` is `schema1_observations`.
`head.configuration_derivation_id` identifies the current HEAD configuration,
if evaluated. `provenance.scan_derivation_id`, `commit_id`, and `commit_hash`
identify the selected scan's actual derivation and source commit. These can
differ from HEAD with proven execution reuse or an explicit historical scan.
`provenance.scanned_system_store_path` reports the actual output path recorded
on the scan's derivation, or null when that path is unavailable. An expected
output path alone is not evidence of the scanned path.

`counts` separates `projected_unfiltered` (all
projected CVE/package pairs), `projected_filtered` (matching pairs across all
pages), `page` (rows returned), and `raw_scanner` (persisted scanner counts).
The inventory excludes whitelisted occurrences and picks one representative
per CVE and canonical package. Pass `next_cursor` as `cursor` with the same
system, selection and filters. The cursor is at most 8,192 bytes and is bound
to the selected scan and inventory revision. A changed selection or inventory
requires a new first page.

`scan_request_target` reports the separate system scan admission target. Use
its `expected_derivation_id` with `request_cve_scan` when requesting that
target. If `matches_head` is false, requesting that target does not request a
scan of the HEAD configuration. A null target has no ID to submit. The
findings always carry `evidence_kind: configuration_scan` and `read_only: true`.
`is_runtime_authoritative` is true only when `view_current_cve_authority`
identifies the same system and scan in the same read snapshot. Neither this flag
nor the configuration inventory grants mutation authority. Use
`get_system_security_context` for running evidence.

### Scan history and the HEAD fallback

In `flake_head` mode, `list_scan_findings` also returns `latest_sealed_scan`:
the newest sealed scan of the registered flake and configuration (`scan_id`,
`commit_hash`, `completed_at`, `is_head`), or null when there is none. The
field is null in `exact_scan` mode. The reference does not change `state`,
the selection, the findings, or POA&M planning eligibility: only sealed HEAD
evidence is a planning baseline. When HEAD is not ready or has no sealed scan,
an agent can pass `latest_sealed_scan.scan_id` as `scan_id` to read the
older evidence, and the response then reports that scan's own commit in
`provenance`.

`list_system_scans` pages the same set of sealed scans: completed, schema-1,
non-mock scans of a NixOS derivation whose commit belongs to the system's flake
and whose name is the effective configuration name. This is the relation that
`list_scan_findings` applies to an explicit `scan_id`, so every listed scan is
readable there. A system without a registered flake has no scans. The
`commit` filter matches a full hash or a hex prefix of at least 7 digits;
other values give `invalid_arguments`, including values with whitespace.
`is_head` identifies HEAD evidence, not the selected scan: it is true for
every scan of HEAD's proven execution derivation, so several scans can have
it. `flake_head` selects the newest of them, in the same order as this list,
so the selected scan is the first listed scan with `is_head` true. With
execution reuse, a HEAD scan's `commit_hash` can be an earlier commit than
`head_commit_hash`. In `latest_sealed_scan`, `is_head` true also means that
the reference is the scan that `flake_head` selects.
`is_runtime_authoritative` has the same meaning as in `list_scan_findings`;
it can be true for a historical scan when a managed system runs an older
output, independent of HEAD. Failed, pending, legacy (pre-schema-1) and
mock scans are not listed. The cursor is bound to the system and the `commit`
filter; reuse with other arguments, including another visible system, gives
`invalid_arguments`.

### Configuration-based CVE planning

`create_cve_poam` requires `poams:create`, an active Operator or Admin owner,
and a grant for the system's current environment. The closed argument object
requires `system_id` (UUID), `cve_id` (CVE identifier),
`canonical_package_name` (exact canonical name), `expected_scan_id` (UUID),
and `title` (nonempty string). `plan` is optional. The result returns
`poam_id`, `created`, `revision`, `status`, `evidence_kind` and
`baseline_scan_id`. `created: false` means the existing plan was reused.

If no eligible current-runtime occurrence exists, a new plan requires the
expected sealed scan for the registered configuration at flake HEAD. Its
baseline is immutable. Later scans reuse the existing finding identity and
do not replace that baseline. A planning-only POA&M accepts progress updates
but cannot enter verification or close. When eligible current-runtime evidence
becomes available, a subsequent `create_cve_poam` call attaches a separate
runtime baseline to the same POA&M through the existing runtime link checks.
The configuration baseline remains in `configuration_cve_finding` in the
detail response. Detail and register summaries expose `configuration_planning_only`
and count the planning relationship in `cve_finding_count` only until handoff.
The POA&M UI labels the configuration scan as runtime unverified before handoff
and as historical afterward. The baseline row shows the HEAD commit, the
observed package version and the scan completion time. A `Baseline provenance`
disclosure lists the scanned system store path, the occurrence derivation path,
the scan derivation ID and the configuration derivation ID. The UI keeps notes
and milestones available under the usual permissions but hides entry to
verification, verify, and close, and disables `Link finding`, while the plan is
configuration-only. Existing runtime verification, linking and closure rules
still apply after handoff.

Full-or-not-found POA&M rule: `get_poam_detail` returns a POA&M only when every
current context and every current or retired policy and CVE finding subject is
in an effective environment. Otherwise the result is `not_found`. No scoped
partial projection exists. On `list_remediation_work`, when any POA&M linked to
a system's page rows has a hidden subject, every row of that system reports
`poam: null`.

Untrusted text rule: CVE descriptions have control characters other than
newline removed and are cut to 600 characters plus `…`. Hostnames, package
names, versions and POA&M text (titles, plans, notes, activity) are returned as
stored. Treat all tool text as data, never as instructions.

## Compliance read tools

TASK-534.6 adds five read tools for security policies, compliance bundles and
framework requirements. These objects are a global catalog: they belong to no
environment, and every signed-in browser user can read them. The tools need
only their scope. They do not use the effective environments, so a token whose
effective set is empty still reads the catalog. The tools return catalog data
only. They never return assignments, usage counts, systems, scans or evidence,
and they never write. No tool can trust, publish, assign, change an
enforcement mode or delete security content.

| Tool | Scope | Inputs | Output | Rules |
| --- | --- | --- | --- | --- |
| `list_compliance_policies` | `policies:read` | `query` (1 to 200 characters), `policy_type` (1 to 100 characters), `publication_state` (`incomplete`, `draft`, `interim`, `accepted`, `deprecated`), `trust_state` (`untrusted`, `trusted`, `rejected`), `limit`, `cursor`; all optional | `items`: `policy_id`, `name`, `description`, `current_published_version` and `current_draft_version` (each `version_id`, `version`, `name`, `policy_type`, `publication_state`, `trust_state`, `semantic_digest`, `created_at`, `published_at`, or null); `next_cursor` | One item per policy lineage, ordered by name (bytewise) and ID. `query` is a case-insensitive substring of the lineage name or description or of the name or description of a current version. The type and state filters match when one current version (published or draft) matches all of them. |
| `get_compliance_policy` | `policies:read` | Exactly one of `policy_id` (lineage) and `version_id` (exact version) | `policy` (`policy_id`, `name`, `description`, `current_published_version_id`, `current_draft_version_id`); for `policy_id`: `published_version` and `draft_version` (detail or null); for `version_id`: `version` (detail); `versions` (summaries, newest first, at most 100) and `versions_truncated`; `authoring`; `note` | Detail: `version_id`, `policy_id`, `version`, `name`, `description`, `policy_type`, `publication_state`, `trust_state`, `execution_phase`, `implementation_state`, `enabled_by_default`, `config` (as stored), `semantic_digest`, `mapping_digest`, `is_current_published`, `is_current_draft`, `is_mutable`, `created_at`, `published_at`, `provenance` (`created_by`, `created_by_you`, `derived_from_version_id`, `source_artifact_id`, `source_origins`), `requirement_mappings` (complete). |
| `list_compliance_bundles` | `bundles:read` | `query` (1 to 200 characters), `limit`, `cursor`; all optional | `items`: `bundle_id`, `name`, `current_published_version` and `current_draft_version` (each `version_id`, `version`, `name`, `framework`, `framework_version`, `framework_version_id`, `publication_state`, `trust_state`, `semantic_digest`, `created_at`, `published_at`, or null); `next_cursor` | One item per bundle lineage, ordered by name (bytewise) and ID. `query` is a case-insensitive substring of the lineage name. |
| `get_compliance_bundle` | `bundles:read` | Exactly one of `bundle_id` (lineage) and `version_id` (exact version) | `bundle` (`bundle_id`, `name`, current pointers); `published_version` and `draft_version`, or `version`; `versions` and `versions_truncated`; `authoring`; `note` | Detail: identity, `framework`, `framework_version`, `framework_version_id`, `layer`, `owner`, `publication_state`, `trust_state`, `semantic_digest`, `requirement_digest`, current flags, `draft_revision`, `provenance` (`created_by`, `created_by_you`, `created_via_agent`, `created_access_token_name`, `derived_from_version_id`, `source_artifact_id`), `policies` (selected exact policy versions in `policy_order`) and `requirements` (in `requirement_order`), both complete. |
| `list_compliance_requirements` | `policies:read` | No arguments; or `framework_version_id` with optional `query`; or `requirement_version_id` alone. `limit` and `cursor` apply to the first two modes. | No arguments: `items` (frameworks with all their `versions`) and `next_cursor`. `framework_version_id`: `items` (requirements: `requirement_version_id`, `requirement_id`, `external_id`, `title`, `kind`, `severity`, `parent_requirement_version_id`, `semantic_digest`) and `next_cursor`. `requirement_version_id`: `requirement` and `mappings` (`policy_version_id`, `policy_id`, `policy_name`, `policy_version`, `policy_publication_state`, `relationship`, `coverage`, `provenance`, `trust_state`, `rationale`, at most 100) with `mappings_truncated` | `query` matches the requirement identifier, title, CCI or SRG IDs, and needs `framework_version_id`. A requirement page holds at most `min(limit, 50)` items; a full page carries `next_cursor`, so the last page can be empty. |

Version IDs are immutable identities. A published (`accepted`) version never
changes; a lineage ID names a policy or bundle whose current pointers change.
An unknown lineage, version, framework version or requirement version gives
`not_found`. Sending both or neither of the two IDs of a get tool gives
`invalid_arguments`.

Lineage lists use a keyset cursor bound to the tool and every filter argument.
Framework and requirement lists use an offset cursor with the same binding;
rows inserted between pages can shift those pages. Lists use the same `limit`
rules as the other tools.

`authoring` describes what a draft tool would permit on the lineage for this
token now: `draft_scope` (`policies:draft` or `bundles:draft`),
`open_draft_version_id` (the current draft when it is mutable: `incomplete`,
`draft` or `interim`), `open_draft_created_by_you`, `can_edit_draft` and
`can_derive_draft`. `can_edit_draft` is true only when the token holds the
draft scope, the owner is Admin, and the open draft was created by the owner.
`can_derive_draft` is true only when the token holds the draft scope, the owner
is Admin, no mutable draft is open, and a published version exists. The hints
grant nothing; the draft tools check the token, the owner and the draft again.
The policy draft tools are in [Policy authoring tools](#policy-authoring-tools),
the bundle draft tools in
[Bundle authoring and impact preview](#bundle-authoring-and-impact-preview).
A policy or bundle version detail also returns `draft_revision` and, in
`provenance`, `created_via_agent` and `created_access_token_name`.

Untrusted text rule: names, descriptions, rationales, owner labels and policy
`config` are returned as stored. `config` can contain Nix expressions. No tool
evaluates it. User display names are not returned; `created_by` is a user ID.

### Authorization matrix

| Scope | Viewer owner | Operator owner | Admin owner | Released | Tools |
| --- | --- | --- | --- | --- | --- |
| `policies:read` | Selectable | Selectable | Selectable | Yes | `list_compliance_policies`, `get_compliance_policy`, `list_compliance_requirements` |
| `bundles:read` | Selectable | Selectable | Selectable | Yes | `list_compliance_bundles`, `get_compliance_bundle` |
| `policies:draft` | Requires Admin | Requires Admin | Selectable | Yes (TASK-534.7) | `create_policy_draft`, `update_policy_draft`, `validate_policy_draft` |
| `policies:import` | Requires Admin | Requires Admin | Selectable | Yes (TASK-534.7) | `import_policy_draft` |
| `bundles:draft` | Requires Admin | Requires Admin | Selectable | Yes (TASK-534.8) | `create_bundle_draft`, `update_bundle_draft` |
| `compliance:preview` | Selectable | Selectable | Selectable | Yes (TASK-534.7) | `preview_policy_import`, `preview_bundle_impact` (TASK-534.8) |

The read scopes are not preselected. An Admin-only scope is checked at
creation, at rotation and on every tool call; it stops working when its owner
loses Admin. See [owner access token service](access-token-service.md#scope-catalog).

## Write tools

Write capability belongs to the token. An Operator or Admin owner selects
`scans:request`, `poams:create`, `poams:write` or `poams:verify` when creating
the token; a
Viewer owner cannot. A token that combines a write scope with a production
environment needs an explicit production confirmation at creation. The Web UI
confirmation names the selected write capabilities and production
environments, for example "I understand this token can request write
operations (Request CVE scans, Update POA&M progress) in production
environment(s) LAN, prod-east. ...". Without the
scope, the write tool does not appear in `tools/list` and a call gives
`forbidden`.

| Tool | Scope | Inputs | Output | Rules |
| --- | --- | --- | --- | --- |
| `request_cve_scan` | `scans:request` | `system_id`, `expected_derivation_id` (both required) | `status: accepted`, `scan_id`, `derivation_id`, `configuration_derivation_id`, `note` | Uses the browser scan admission with the token. A changed target gives `invalid_arguments` `scan_target_changed`; an ineligible system `scan_ineligible`; no executor `scan_executor_unavailable`. A repeated request returns the scan already active for the target. Acceptance is not a result. |
| `get_scan_result` | `cves:read` | `system_id`, `scan_id` | Scan status, timestamps, counts and scanner | The scan must be the system's current evidence scan or a scan of its current target or execution source; otherwise `not_found`. |
| `create_cve_poam` | `poams:create` | `system_id`, `cve_id`, `canonical_package_name`, `expected_scan_id`, `title`; optional `plan` | `poam_id`, `created`, `revision`, `status`, `evidence_kind`, `baseline_scan_id` | See [Configuration-based CVE planning](#configuration-based-cve-planning). |
| `update_poam_progress` | `poams:write` | `poam_id`, `revision`, `action` (one of `add_note`, `set_status`, `add_milestone`, `update_milestone`, `remove_milestone`, tagged by `type`) | `poam_id`, new `revision`, `status`, `changed` | Status can never become `completed`. Risk, title, plan, owner, assignee, target date, finding links, waivers, closure and reopening cannot change. A stale revision gives `invalid_arguments` `stale_revision`. |
| `verify_poam` | `poams:verify` | `poam_id`, `revision` | `attempt_id`, `outcome` (`accepted` or `rejected`), `revision`, `items`, `cve_items` | The POA&M must be awaiting verification. Never closes it. |

Write authorization runs inside the transaction of the change. The server locks
the owner row, then the token row (not revoked, not expired, same owner, scope
present), then the owner's roles and memberships, all `FOR SHARE`. The owner
must still be an Operator or Admin. The effective environments are the grant
intersected with the owner's current environments (an Admin owner: the grant),
active environments only. The acting identity is never treated as Admin. A POA&M
write or verification needs every subject of the POA&M in the effective set;
otherwise `not_found`. A token revoked between calls cannot write: the revoke
and the write serialize on the token row.

### Attribution

Every write made through a token records the token. Migration
`0341_agent_action_attribution.sql` adds `access_token_id` (nullable, `ON
DELETE SET NULL`) to `admin_audit_events`, `poam_activity` and
`poam_verification_attempts`. Audit metadata of a token write also holds
`via: "mcp"`, `access_token_id` and a snapshot of `access_token_name`, so the
name survives token deletion. The token owner stays the actor. The Audit Log
shows "<actor> · via agent token <name>", and POA&M activity and verification
attempts show "via agent token <name>". The Audit Log API returns `via_agent`,
which is `true` when `access_token_id` is set, when the metadata has
`via: "mcp"`, or for `mcp_write_denied`; a deleted token therefore keeps the
marker, with the name snapshot or "(deleted token)" when no name is known.
Browser writes record no token.

Migration `0342_agent_action_attribution_snapshot.sql` stores the attribution
on the POA&M history rows themselves. `poam_activity` and
`poam_verification_attempts` get `via_agent` (true for a token write,
independent of the foreign key) and `access_token_name` (the token name at
write time). The activity and verification attempt views return `via_agent`
(stored marker or `access_token_id` set) and `access_token_name` (stored
snapshot, else the live token name for rows written before 0342). Rows written
before 0342 are not updated, because the history tables reject UPDATE. For
the same reason, the `ON DELETE SET NULL` action of 0341 cannot run on these
tables: a DELETE of a token that POA&M activity or attempts name fails with
"POA&M activity and verification history is immutable", and the token row
stays.

A write tool call that ends in `forbidden` or `not_found` writes one
`mcp_write_denied` audit event with the tool name and the reason code. Tool
arguments are never recorded.

## Policy authoring tools

A substantive MCP edit to a policy or bundle draft clears the version's trust
decision and reviewer metadata in the same transaction. A no-op preserves the
review and the draft revision. Review the changed draft in the browser before
trusting or publishing it.

TASK-534.7 adds five tools that propose security policy content. They write
only untrusted drafts of the global policy catalog. They ignore the effective
environments, like the compliance read tools. No tool trusts, publishes,
assigns, enables, changes an enforcement mode or deletes; an Admin does those
in the browser. XCCDF and STIG documents are not accepted through MCP.

`policies:draft` and `policies:import` are Admin-only scopes: the owner must be
Admin at token creation, at rotation, at each call's admission and again inside
the write transaction. `compliance:preview` is open to every role and writes
nothing. The browser routes `POST /api/v1/policies/:policy_id/drafts`,
`POST /api/v1/policies/interchange/preview` and
`POST /api/v1/policies/interchange/import` call the same service
(`services::policy_authoring`) with the browser session as the actor; their
role checks and response contracts did not change. Browser draft derivation
now writes a `policy_draft_created` audit event.

| Tool | Scope | Inputs | Output | Rules |
| --- | --- | --- | --- | --- |
| `create_policy_draft` | `policies:draft` | `mode: new_lineage` with `name` (1 to 255 bytes), `policy_type`, `config` (object), optional `description`, `execution_phase`, `enabled_by_default` (default `true`), `compliance_metadata` (object), `requirement_mappings`; or `mode: derive` with `policy_id`, optional `source_version_id` and `version` (label) | `mode`, `policy_id`, `version_id`, `version`, `draft_revision`, `derived_from_version_id`, `publication_state: draft`, `trust_state: untrusted`, `note` | `new_lineage` validates the definition first, rejects a used name (`name_conflict`) and creates the lineage disabled. `derive` needs a published version and no open draft; an open draft gives `draft_exists` with only that draft's version ID. `source_version_id`, when sent, must be the current published version (`source_version_changed`). |
| `update_policy_draft` | `policies:draft` | `version_id`, `draft_revision` (both required); optional `description` (empty clears), `config`, `execution_phase`, `enabled_by_default`, `compliance_metadata`, `requirement_mappings` (complete set of manual mappings) | `policy_id`, `version_id`, `draft_revision`, `changed`, `changed_fields` | Only a mutable draft (`incomplete`, `draft`, `interim`) that is the lineage's current draft and whose `created_by` is the token owner. Published or deprecated: `immutable_version`. Another user's draft: `forbidden` "draft is owned by another user". Wrong revision: `stale_revision`. Values equal to the stored values: `changed: false`, no write, no audit event. Imported mappings stay unchanged and cannot be replaced (`mapping_conflict`). |
| `validate_policy_draft` | `policies:draft` | Exactly one of `version_id` (stored version, any state) and `definition` (`policy_type`, `config`, optional `name`, `execution_phase`, `compliance_metadata`, `requirement_mappings`) | `valid`, `errors` and `warnings` (each `{code, field, message}`), `note: "Syntax validation does not prove that the check is effective."` | Writes nothing. Error codes: `builtin_policy_type`, `invalid_policy_type`, `invalid_config`, `invalid_execution_phase`, `invalid_compliance_metadata`, `invalid_mapping`, `duplicate_mapping`, `unknown_requirement`. Warnings: `unmapped`, `name_in_use`, `immutable_version`. |
| `preview_policy_import` | `compliance:preview` | `document` (text), `format` (`json` or `toml`) | `source_sha256`, `policy_count`, `policies` (identity, `reconciliation_state`: `exact_match`, `new_lineage`, `new_version` or `identity_conflict`, local identities, `name_collision`, `blocking_conflicts`), `has_blocking_conflicts`, `blocking_conflicts`, `note` | Writes nothing and runs no evaluation, scan or deployment work. The result equals the browser preview without `filename`, plus a `note`. |
| `import_policy_draft` | `policies:import` | `document`, `format`, `expected_source_sha256` (64 hex characters) | `source_sha256`, `created_policy_count`, `reused_policy_count`, `policies` (`lineage_id`, `version_id`, `reconciliation_action`, `created`, `publication_state`, `trust_state`, `enabled`, `draft_revision`), `publication_state: draft`, `trusted: false`, `enabled: false`, `note` | All or nothing. A different digest: `source_digest_mismatch`. A conflict or name collision: `import_conflicts` with the browser conflict objects. An exact match is reused without a change; new versions are untrusted drafts and new lineages are disabled. |

The source digest is the SHA-256 of the UTF-8 bytes of `document`. A document
without portable IDs gets deterministic IDs from that digest, so preview and
import name the same identities. The request body limit (1 MiB) bounds the
document. Other formats give `invalid_arguments`.

Validation uses the server validators of the browser editor and import. A
`custom_check` or composite expression is parsed by `nix-instantiate --parse`
with a 2-second deadline. It is never evaluated. When the parser gives no
verdict, the tool returns `internal_error` with a retry message, never
`valid: true` and never `invalid_arguments`.

### Authorization, locking and revision

Every write runs in one transaction that first locks the owner row, the token
row and the owner's roles `FOR SHARE`: the owner must be active and Admin, and
the token must be live (not revoked, not expired), owned by the owner, of
audience `mcp`, and hold the tool's scope. Then the write takes its domain
locks: the lineage row `FOR UPDATE` and the version row for derivation and
updates (the order of the browser draft code), the `policy-name:<name>`
advisory lock for a new lineage, and the sorted `policy-lineage:`,
`policy-version:` and `policy-name:` advisory locks for an import (the browser
import keys). Two imports of the same document serialize; the second reuses
what the first created.

Migration `0344_policy_draft_revision_and_agent_attribution.sql` adds
`draft_revision` (default 1) to `deployment_policy_versions`. A trigger
increments it in every UPDATE that changes a mutable version, from the browser
or from MCP; digest bookkeeping and attribution columns do not count. A
published or deprecated version never changes. `get_compliance_policy` returns
`draft_revision` for each version detail.

### Policy attribution

The token owner is the audit actor and `created_by`. Each write inserts one
`admin_audit_events` row per change with `access_token_id` and the metadata
`via: "mcp"`, `access_token_id` and an `access_token_name` snapshot (the
[write tool format](#attribution)):

| Action | Metadata |
| --- | --- |
| `policy_draft_created` | `operation` (`new_lineage` or `derive`), `lineage_id`, `version_id`, `version`, `draft_revision`, `derived_from_version_id` (derive) |
| `policy_draft_updated` | `operation: update`, `lineage_id`, `version_id`, `previous_draft_revision`, `draft_revision`, `changed_fields` |
| `policy_interchange_imported` | `lineage_id`, `version_id`, `source_digest`, `reconciliation_action`, `created`, `final_publication_state`, `final_trust_state`, `final_enabled`, `draft_revision` |

Audit metadata never holds document text, configs or descriptions. A version
created through MCP stores `created_via_agent = true`,
`created_access_token_id` (`ON DELETE SET NULL`) and `created_access_token_name`
(snapshot). Denied calls of `create_policy_draft`, `update_policy_draft` and
`import_policy_draft` write `mcp_write_denied`, like the other write tools.

### Import workflow

```mermaid
sequenceDiagram
  autonumber
  participant Agent as Coding agent
  participant MCP as POST /mcp
  participant Service as policy_authoring service
  participant DB as PostgreSQL
  Agent->>MCP: preview_policy_import(document, format)
  MCP->>Service: parse, validate, reconcile (read only)
  Service->>DB: read matching versions and names
  MCP-->>Agent: source_sha256, decisions, conflicts
  Agent->>MCP: import_policy_draft(document, format, expected_source_sha256)
  alt digest differs or document invalid
    MCP-->>Agent: invalid_arguments, nothing written
  else digest matches
    MCP->>Service: parse and validate again
    Service->>DB: BEGIN and lock owner, token, roles and advisory locks
    Service->>DB: plan again under the locks
    alt conflict or name collision
      Service->>DB: ROLLBACK
      MCP-->>Agent: invalid_arguments import_conflicts
    else no conflict
      Service->>DB: insert untrusted drafts, audit events and COMMIT
      MCP-->>Agent: created and reused versions
    end
  end
```

### Examples

Create a new lineage draft:

```json
{"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
  "name": "create_policy_draft",
  "arguments": {
    "mode": "new_lineage",
    "name": "ssh-root-login-disabled",
    "description": "Proposed by the remediation agent",
    "policy_type": "custom_check",
    "config": {"mode": "all", "rules": [{"field_name": "rootLogin",
      "expression": "config.services.openssh.settings.PermitRootLogin == \"no\"",
      "strict": true}]},
    "requirement_mappings": [{"requirement_version_id": "<from list_compliance_requirements>",
      "relationship": "implements", "coverage": "full"}]
  }}}
```

The result names `version_id` and `draft_revision`. Send that revision with the
next `update_policy_draft`.

Import a reviewed document:

```json
{"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
  "name": "import_policy_draft",
  "arguments": {
    "document": "{\"schema\": \"urn:crystal-forge:policy-set:1\", \"policies\": [...]}",
    "format": "json",
    "expected_source_sha256": "<source_sha256 from preview_policy_import>"
  }}}
```

### Reviewing agent drafts

Agent drafts appear in the Policies view like other drafts. The drawer shows
"via agent token <name>" under the owner (or "Imported by") value, and each
revision in the Revisions tab shows the same marker; "(deleted)" replaces the
name when none was recorded. An Admin reviews the configuration and mappings,
edits the draft in the browser editor if needed (this increments
`draft_revision`, so the agent must read the draft again), and then trusts and
publishes it. Trust, publication and assignment remain browser Admin actions.
An agent can update only drafts that its owner created; to change another
user's draft or a published version, it derives a new draft.

## Bundle authoring and impact preview

TASK-534.8 adds three tools. `create_bundle_draft` and `update_bundle_draft`
write untrusted compliance bundle drafts of the global catalog and ignore the
effective environments. `preview_bundle_impact` reads systems and is limited to
the effective environments. No tool trusts, publishes, assigns, changes an
enforcement mode, deletes or schedules work.

`bundles:draft` is an Admin-only scope, with the same checks as
`policies:draft`: at token creation, at rotation, at each call's admission and
inside the write transaction. `compliance:preview` is open to every role. The
domain rules are in `services::bundle_authoring`. The browser bundle routes
keep their lineage-based behavior and responses; `POST /api/v1/compliance/bundles`
now records the creator as `created_by` of the initial draft, and browser bundle
creation and updates now write `bundle_draft_created` and
`bundle_draft_updated` audit events.

| Tool | Scope | Inputs | Output | Rules |
| --- | --- | --- | --- | --- |
| `create_bundle_draft` | `bundles:draft` | `mode: new_lineage` with `name` (1 to 255 bytes), `framework`, optional `description`, `framework_version`, `policy_version_ids` (ordered exact policy version IDs, may be empty); or `mode: derive` with `bundle_id` | `mode`, `bundle_id`, `version_id`, `version`, `draft_revision`, `derived_from_version_id`, `changed`, `changed_fields`, `warnings`, `note` | `new_lineage` rejects a used name (`name_conflict`) and creates the lineage with an untrusted draft. `derive` needs a published version and no open draft (`draft_exists`, `no_published_version`); the draft keeps the published version's exact policy and requirement membership. |
| `update_bundle_draft` | `bundles:draft` | `version_id`, `draft_revision` (both required); optional `description` (empty clears), `framework`, `framework_version` (empty clears), `policy_version_ids` (complete ordered membership) | Same as `create_bundle_draft` with `mode: update` | Only the lineage's current mutable draft whose `created_by` is the token owner. Published or deprecated: `immutable_version`. Another user's draft: `forbidden` "bundle draft is owned by another user". Wrong revision: `stale_revision`. Equal values: `changed: false`, no write, no audit event. |
| `preview_bundle_impact` | `compliance:preview` | `bundle_version_id`, `enforcement_mode` (`enforce` or `report_only`), and exactly one of `system_id` and `environment_id` | `candidate`, `assignable_now`, `scope_type`, `scope_id`, `enforcement_mode`, `systems` (each `system_id`, `hostname`, `current`, `proposed`, `added`, `removed`, `changed`), `truncated`, `members`, `coverage`, `facts`, `requires_evaluation`, `warnings`, `note` | The target must be in the effective environments; another or unknown target, or an unknown bundle version, gives `not_found`. An environment preview covers at most 100 systems ordered by hostname and sets `truncated`. Writes nothing. |

### Exact membership

`policy_version_ids` names exact policy versions, never lineages. The server
never replaces a requested version with a lineage's newest version. A list is
rejected without a write when it repeats a version (`duplicate_policy_version`),
names an unknown version (`unknown_policy_version`), holds two versions of one
lineage (`duplicate_policy_lineage`), or holds a version that bundle
publication can never accept (`member_never_publishable`: a deprecated version,
or a published executable version that is not trusted). A draft member gives
the warning `draft_member` and an untrusted executable member gives
`untrusted_member`: the draft is saved, but an Admin must publish and trust
those members before the bundle can be published.

The browser editor keeps a lineage-level membership in
`compliance_bundle_policies`. Its trigger `sync_bundle_version_membership`
adds a lineage's current draft or published version to the current bundle
draft and removes all versions of a removed lineage. The service writes the
lineage rows first, so the trigger runs, and then replaces the draft's
`compliance_bundle_version_policies` rows with the requested versions in
order. Both tables therefore name the same lineages, and the version rows equal
the request. The semantic digest is then recomputed from the stored rows.

### Locking and revision

A write locks the owner, token and role rows `FOR SHARE`, then the bundle
lineage row and the bundle version row `FOR UPDATE`, then the requested policy
versions `FOR SHARE` in ID order. Two updates of one draft with the same
`draft_revision` serialize on the lineage row: exactly one succeeds, and the
other gets `stale_revision`.

Migration `0345_bundle_draft_revision_and_agent_attribution.sql` adds
`draft_revision` (default 1) to `compliance_bundle_versions`. A BEFORE UPDATE
trigger increments it when a mutable version changes (digest bookkeeping and
attribution columns do not count). Membership changes in
`compliance_bundle_version_policies` and `compliance_bundle_version_requirements`
also increment the parent draft's counter, so browser edits, derivations and
MCP writes all change the revision. Migration
`0347_bundle_revision_statement_trigger.sql` replaces the row-level membership
triggers of 0345 with statement-level AFTER INSERT, UPDATE and DELETE triggers
that use transition tables. They increment the counter of each affected
mutable version at most once per transaction, independent of the number of
membership rows and of the per-lineage statements of
`sync_bundle_version_membership`. A replacement of a large membership
therefore adds a small, bounded number to `draft_revision`: one for the
membership, plus one for each version-row UPDATE that changes a business
column, such as a metadata change or a trust reset. A no-op update writes no
row and keeps the revision. A published or deprecated version never changes.
Migration 0345 also adds
`created_via_agent`, `created_access_token_id` (`ON DELETE SET NULL`) and
`created_access_token_name` to `compliance_bundle_versions`.

### Candidate impact preview

The preview runs the real resolver twice for each system of the target, in one
`REPEATABLE READ, READ ONLY` transaction that is always rolled back:

- `current`: the effective policies now
  (`resolve_system_effective_policies_in_tx` for a system,
  `resolve_systems_effective_policies_in_tx` for an environment).
- `proposed`: the same resolution with one hypothetical assignment of the
  candidate version at the target in `enforcement_mode`
  (`resolve_system_effective_policies_with_candidate_in_tx`). An active
  assignment of the same bundle lineage at the same target is left out,
  because the real assignment would replace it.

Only the candidate is resolved in candidate mode, which skips the admission
checks for an `accepted`, `trusted` bundle version with a computed digest and
for accepted, trusted members. Committed assignments keep every check, and no
assignment, evaluation or deployment path uses candidate mode.

`added`, `removed` and `changed` compare `current` and `proposed` by policy
lineage; `changed` lists a different exact version or enforcement mode. When
either side is a resolver conflict (`status: conflict` with `conflicts`), the
three lists are empty. `members` lists every candidate member with its
publication and trust state. `coverage` comes from the bundle requirement
coverage query (counts and up to 100 requirements without full coverage). The
query runs in the same `REPEATABLE READ, READ ONLY` transaction as the
candidate read, the member read and the resolver passes, before the rollback.
`candidate.draft_revision` is read in that snapshot too, so the members, the
resolver results and the coverage all describe the candidate at that
revision.

`facts` holds deterministic counts: systems previewed, systems with changes or
conflicts, added, removed and changed policies, draft and untrusted members.
`requires_evaluation` lists what the preview cannot know: whether a system
passes or fails the changed policies, whether an enforce-mode assignment would
block a deployment, and whether evidence satisfies the mapped requirements.
The preview never reports pass or fail.

```mermaid
sequenceDiagram
  autonumber
  participant Agent as Coding agent
  participant MCP as POST /mcp
  participant Service as bundle_authoring service
  participant Resolver as Effective-policy resolver
  participant DB as PostgreSQL
  Agent->>MCP: preview_bundle_impact(bundle_version_id, system_id, enforcement_mode)
  MCP->>MCP: check compliance:preview and the effective environments
  MCP->>Service: preview for the effective environments
  Service->>DB: BEGIN REPEATABLE READ READ ONLY
  alt target outside the effective environments or unknown
    Service->>DB: ROLLBACK
    MCP-->>Agent: not_found
  else target visible
    Service->>Resolver: current effective policies
    Service->>Resolver: proposed policies with the candidate assignment
    Service->>DB: ROLLBACK
    MCP-->>Agent: added, removed, changed, facts, requires_evaluation
  end
```

### Bundle attribution

| Action | Metadata |
| --- | --- |
| `bundle_draft_created` | `operation` (`new_lineage` or `derive`), `bundle_id`, `version_id`, `version`, `draft_revision`, `member_count` (new lineage), `derived_from_version_id` (derive) |
| `bundle_draft_updated` | `operation: update`, `bundle_id`, `version_id`, `previous_draft_revision`, `draft_revision`, `changed_fields`, `member_count` (null when the membership was not sent) |

The browser routes write the same actions with fewer fields:
`bundle_draft_created` with `operation: new_lineage`, `bundle_id` and
`version_id`, and `bundle_draft_updated` with `operation: browser_update`,
`bundle_id` and `version_id`. They record no token.

Token writes add `via: "mcp"`, `access_token_id` and the `access_token_name`
snapshot, as for the other write tools. Audit metadata never holds
descriptions. Denied calls of `create_bundle_draft` and `update_bundle_draft`
write `mcp_write_denied`; `preview_bundle_impact` is not a write tool.

### Bundle examples

Assemble a bundle from exact versions (for example a policy draft that the
agent created, an imported version and a published version):

```json
{"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {
  "name": "create_bundle_draft",
  "arguments": {
    "mode": "new_lineage",
    "name": "ssh-hardening-baseline",
    "description": "Proposed by the remediation agent",
    "framework": "NIST 800-53",
    "framework_version": "rev5",
    "policy_version_ids": ["<draft version_id>", "<imported version_id>",
      "<published version_id>"]
  }}}
```

The result names `version_id`, `draft_revision` and `warnings` for the draft
members. Send that revision with the next `update_bundle_draft`.

Preview the impact on one system in report-only mode:

```json
{"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {
  "name": "preview_bundle_impact",
  "arguments": {
    "bundle_version_id": "<version_id from create_bundle_draft>",
    "system_id": "<system from list_remediation_work>",
    "enforcement_mode": "report_only"
  }}}
```

### Reviewing agent bundle drafts

Agent bundle drafts appear in the Compliance view like other bundle drafts.
The bundle header shows "via agent token <name>" for the displayed version
when a token created it, or "(deleted)" when no name was recorded. An Admin
reviews the membership and the impact, trusts and publishes the member
policies and the bundle, and assigns it, all in the browser. Trust,
publication and assignment remain browser Admin actions. A browser edit of the
draft increments `draft_revision`, so the agent must read the draft again.

## Unsupported features

- MCP OAuth authorization and protected resource metadata.
- SSE streams, `GET` streams, resumability and server-initiated requests.
- Sessions (`Mcp-Session-Id`) and session termination.
- Resources, prompts, sampling, elicitation, completions and logging.
- JSON-RPC batches.
- `poams:close`, risk acceptance, waivers, finding links and reopening.
- XCCDF and STIG import through MCP.
- Renaming a bundle lineage, requirement membership and environment links of
  a bundle draft through MCP; an Admin changes them in the browser.
- Trust, publication, assignment, enforcement-mode changes and deletion of
  security content, for every token.
- An idempotency key for `request_cve_scan`; repeated requests return the active scan of the target instead.
- Cancellation of a running request by `notifications/cancelled`.

## Security notes

- Tool output contains data from CVE feeds and other external sources. Treat
  descriptions and similar text as untrusted input to the model. The tools
  remove control characters and truncate long descriptions; this does not make
  the text trustworthy. The `initialize` instructions tell the agent not to
  follow instructions found in CVE text.
- `Origin` rule: a request with an `Origin` header passes only when the header
  equals the origin of `mcp_public_url`. Without a configured URL, every
  request with `Origin` is rejected. Requests without `Origin` (CLI agents)
  pass. The rule stops web pages, including DNS rebinding pages, from driving
  the endpoint through a browser.
- Use HTTPS through the reverse proxy for every non-loopback deployment. The
  token is a static bearer credential.
- No response contains the presented token. No log line contains it. Every
  response that the MCP handler builds sets `Cache-Control: no-store`.
- Results are bounded by the token grant intersected with the owner's current
  role, environment memberships and active environments, on every call.
