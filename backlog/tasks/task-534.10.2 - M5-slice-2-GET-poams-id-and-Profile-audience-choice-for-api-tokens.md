---
id: TASK-534.10.2
title: 'M5 slice 2: GET /poams/:id and Profile audience choice for api tokens'
status: In Progress
assignee: []
created_date: '2026-12-22T16:14:56Z'
updated_date: '2026-12-24T00:35:44Z'
field_updated_at:
  status: '2026-12-23T05:07:11.779Z'
  content: '2026-12-24T00:35:44.001Z'
labels:
  - security
  - agent-access
  - api
  - ui
dependencies:
  - TASK-534.10.1
parent_task_id: TASK-534.10
priority: high
type: feature
ordinal: 594000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Scope

Slice 2 of TASK-534.10. Read the parent for decisions and constraints. Branch from and target the slice 1 branch until slice 1 merges.

Deliver:
- Add `/poams/:id` (GET, `poams:read`, served by the restricted POA&M detail) to the allow-list table. `/poams` and `/poams/export` stay outside the allow-list; TASK-534.10.3 owns their restricted projection.
- Profile → Access Tokens create dialog: a "Used by" choice, AI agent (MCP) or Integration (REST API). The scope list follows the policy endpoint per audience. The reveal screen shows the MCP URL for mcp tokens and a curl example for api tokens. Token list and detail show the audience.
- Extend the OpenAPI file and the OKF REST token page with `GET /poams/:id`.
- Follow the live-preview runbook and the cf-implement-ui skill; MR images required.

## Verification plan

Database tests for POA&M session vs bearer parity, including the full-or-not-found POA&M visibility rule. Access integration scenario (access.lifecycle, access-tokens fragments): create, rotate and revoke an api token in the Profile UI, the reveal shows a curl example for the grant, read an existing authorized POA&M (200) and get 404 for an out-of-scope or absent one. Exact-head CI results.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The Profile create dialog offers AI agent (MCP) and Integration (REST API); the scope list follows the selected audience
- [ ] #2 The reveal screen shows a curl example for api tokens and the MCP URL for mcp tokens; the secret is shown only once
- [ ] #3 Token list and detail show the audience
- [ ] #4 Token detail subtitle, list and rotation reveal are audience-aware: an api token never shows MCP labels or MCP connection instructions
- [ ] #5 Release gate: slice 1 and slice 2 ship together
- [ ] #6 An api token with poams:read reads GET /poams/:id through the restricted detail (full or not found: any current or recorded subject outside the token's effective environments gives the hidden-plan 404); Admin-owned tokens never use the Admin bypass
- [ ] #7 GET /poams and GET /poams/export stay outside the allow-list (401 for api tokens); TASK-534.10.3 owns their restricted projection
- [ ] #8 OpenAPI file and OKF REST token page include GET /poams/:id and state that history paging parameters are not applied for api tokens
- [ ] #9 Access integration scenario covers creating an api token in the Profile UI and reading /poams/:id with it
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: opencode-claude-opus-5-5 on vm-agent in /home/mcamp/code/crystal-forge/TASK-534.10.2-api-token-poam-reads-profile (branch TASK-534.10.2-api-token-poam-reads-profile, stacked on TASK-534.10.1-api-token-rest-reads at bcb36493; MR targets that branch until !363 merges)

Owner decision 2026-12-23: split. Slice 2 ships GET /poams/:id (existing restricted_detail) and the audience-aware Profile UI. /poams list and /poams/export move to TASK-534.10.3 (restricted register projection).

Approved design source (owner, 2026-12-23): Claude export saved at /home/mcamp/code/crystal-forge/crystal-forge.html, sha256 399d8c0629919adee4fab0908936bd4f1d707fe5ca7d449e786cfd1cf13a9212, components/AccessTokens.jsx (audience labels CFAT_AUD, REST defaults cves:read/poams:read/systems:read, REST reveal: 'REST API base URL', CFAT_REST_CURL, 'Send only the Authorization header — no cookies.', integration's/agent's wording, type chip 'REST API', detail 'REST API (api)'). The repository importer rejects this export (named __bundler/ext_resources); tracked separately, so docs/design/CrystalForge/crystal-forge.html is not updated in this slice.

Design: canonical docs/design/CrystalForge/crystal-forge.html imported from the owner's 2026-12-23 export on this branch (importer extended, TASK-567). Backend: /poams/:id committed; farm cf-server-core-drv at the backend change exit 0 (1654 passed, 0 failed). Preview: owner runs run-ui-dev on sledge from this worktree (shared ~/code); verification details pending.

2026-12-23 implementation: 5ebd4e30 (Profile UI, Access scenario phase rest, OKF) on top of d16c2698 and 898365bf; pushed; Draft MR !364 targets TASK-534.10.1-api-token-rest-reads (retarget to dev after !363). Farm -j0: web-ui exit 0 (981 passed, 0 failed, 1 ignored; access_tokens audience tests listed in the log); okf-knowledge exit 0; integration-access evaluates; cf-server-core-drv at d16c2698 exit 0 (1654 passed). Preview on sledge verified from the task worktree (dx 22419, server 24583, postgres 24555 with data/db in the worktree). Pending: exact-head CI, design comparison, user review on the preview. LOCK unchanged.

2026-12-23 manual REST check on the user-run sledge preview (backend from this worktree, fixture data; token values not recorded). Profile UI: REST select preselects cves:read, poams:read, systems:read; details show 'REST API (api)' and subtitle '... · REST API'. Token with all three scopes: /systems 200 (35 systems, cache-control no-store), /systems/:id, /cves, /cve-inventory, /cve-inventory-page 200; /poams/<unknown uuid> 404; /poams, POST /cves/export, /user/access-tokens, cookie+bearer 401 with the crystal-forge-api challenge. A token without poams:read got 403 on /poams/:id and per-system CVE routes, as specified. Gap: fixtures have no CVE findings or POA&Ms, so a 200 from /poams/:id was not observed here; covered by the api_token_rest database target in MR CI. Guidance commit ca59e684 (live-preview user-run section). Open question to the user: REST label for cves:read ('Read CVEs and systems' vs design 'Read CVEs').

2026-12-23 sledge preview after fresh database at 44fad816 (fixture CVE evidence + 3 POA&Ms; token values not recorded). All-environments REST token: /cves/stats 48 CVEs on 35 systems; inventory/pairs total 48; /poams/:id of the staging redis plan 200. Staging-only REST token (all three REST scopes): /systems total 5; cve-inventory of stg-atlas-01 and stg-web-01 200 (only on the staging redis plan); stg-web-02 detail 200 and cve-inventory 404 (linked openssl plan includes atlas-01 in production); /poams/:id redis plan (staging only) 200, openssl plan (staging+production) 404, kernel plan (production only) 404. Full-or-not-found confirmed on the deployed preview. REST label 'Read CVEs' (0d15cdc0) shown in the create dialog: not yet confirmed by the user.
<!-- SECTION:NOTES:END -->
