---
id: TASK-542.2
title: MCP list_systems discovery tool
status: Review
assignee: []
created_date: '2026-11-24T19:12:00Z'
updated_date: '2026-12-03T05:00:38Z'
labels: []
dependencies:
  - TASK-542.1
parent_task_id: TASK-542
priority: high
type: feature
ordinal: 580000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
TASK-542 finding 4. find_systems matches only exact names, so an agent must guess hostnames from the repository before it can do anything.

## Goal
An agent can page the systems that its token can read, filtered by environment, flake, or a name fragment.

## Non-goals
- No flake repository URL or branch (finding 7 decides whether and how to expose it).
- No CVE counts or scan state per system (findings 1 and 5 cover those).
- No change to find_systems.

## Architectural constraints
- New read tool in cf-server/src/mcp/scan_inventory.rs, scope cves:read, using scoped_read and SCOPED_SYSTEMS in one REPEATABLE READ snapshot. Returns the same system object as find_systems.
- environment_id outside the token's effective environments gives invalid_arguments, as in list_remediation_work; the filter never widens the scope.
- name_contains is a case-insensitive substring on hostname or effective configuration name; LIKE wildcards in the input are escaped.
- Keyset pagination on (lower(hostname) COLLATE "C", system_id), opaque cursor bound to the filters.

## Verification plan
Full farm runs of the PostgreSQL-backed MCP targets (mcp_scan_findings, mcp_tools, mcp_transport, mcp_write_transport, mcp_compliance_read, mcp_policy_authoring); cf-server-core-drv library tests; rustfmt; nix build .#okf-knowledge.

## Impact areas
cf-server mcp/scan_inventory.rs, mcp/tools.rs, mcp/mod.rs, MCP tests, docs/knowledge/security/mcp-server.md.

## Risk
Low. Additive read tool.

## Dependencies
TASK-542.1 (merged in MR !356).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 list_systems(environment_id?, flake_id?, name_contains?, cursor?, limit?) requires cves:read and lists only systems in the token's effective environments, with the find_systems system object
- [x] #2 environment_id outside the effective environments gives invalid_arguments; flake_id and name_contains narrow the result; name_contains matches hostname or configuration name case-insensitively and treats % and _ literally
- [x] #3 Results are ordered by case-folded hostname then system ID, with an opaque keyset cursor that is rejected when reused with other filters
- [x] #4 Docs and tool description updated; database-backed tests cover scoping, filters, wildcard escaping and paging
- [x] #5 A structurally invalid keyset cursor position (NUL in after_name, or keyset and offset together) gives invalid_arguments before any value is bound to PostgreSQL
- [x] #6 Database-backed list_systems test shows that authorization changes between pages (membership removal, system moved to an unreadable environment, token revocation, cursor from a wider token) take effect, so a cursor cannot keep or widen access
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-542.2-mcp-list-systems
Awaiting review (2026-12-03). MR: https://gitlab.com/crystal-forge/crystal-forge/-/merge_requests/358

## Verification at 783c29a1 (2026-11-29)
Review fixes (MR !358 review): tests/mcp_scan_findings.rs only. issue_scopes takes several environments.
- list_systems_is_scoped_filtered_and_paged: token reads environments A and B, not a third; environment_id narrows A and B independently (union equals the unfiltered list, hidden system absent, hidden environment_id rejected); literal underscore in hostname (web_ vs webx1) and configuration name (EDGE_X vs edgeyx) and lan_ vs lan-alpha controls; literal %; inactive system is_active=false, others true; equal case-folded hostnames (node-tie / NODE-TIE; hostname UNIQUE is case-sensitive) ordered by system ID with the page boundary between them, pages equal the full list; cursor rejected after changing or dropping each of environment_id, flake_id, name_contains, accepted with identical filters.
- http_discovery_and_findings_enforce_scope_and_current_environment: list_systems through POST /mcp returns only the readable environment's systems; its first system_id is accepted by list_system_scans; an unreadable environment_id is a tool error.
Pipeline 3127701436 at 783c29a1:
- database-tests (job 18458119285): mcp_scan_findings exit 0 incl. both tests; every mcp_* target exit 0; 54 selections, 569 passed, 0 failed before GitLab aborted the job (system failure 'aborted: terminated'; the linker received SIGTERM while compiling the unrelated resolver_enforcement target). The remaining state-machine selections did not run.
- component-tests (job 18458119284): 1636 passed, 1 failed: niks3_probe_failure_never_polls_success_transition (TASK-543 fake-executable spawn race). This commit changes no code that build compiles.
- complexity-check, docs-site-check, database-launcher-tests, integration-pipeline: success. Integration child pipeline: not checked at report time.
Status stays In Progress until the two jobs pass.

## Retry results (2026-11-29), pipeline 3127701436 at 783c29a1
- database-tests retry job 18458660754 (runner 40527293): success, 273 selections, 848 passed, 0 failed; list_systems_is_scoped_filtered_and_paged and http_discovery_and_findings_enforce_scope_and_current_environment ok; every mcp_* target exit 0.
- Integration child pipeline 3127711539: all 5 scenarios success.
- component-tests retry job 18458660792 (runner 59818834): failed again on niks3_probe_failure_never_polls_success_transition (TASK-543 fake-executable spawn race; Process instead of AuthenticationFailed). 1636 passed, 1 failed. Blocker; not fixed in this MR by maintainer instruction.
Status stays In Progress: component-tests has no passing run at this head.

## Final review preparation (2026-12-03), code head 7cc5d5b3
Rebased onto origin/dev c626093c (MR !359, TASK-543 merged). One conflict, in the TASK-543 task file only: kept dev's notes and updated_date, and kept the two MR !358 recurrence notes.

Changes in 7cc5d5b3:
- compliance_read::keyset rejects an after_name that contains NUL and a cursor that has both a keyset position and an offset. Both give invalid_arguments. Before, a NUL position reached PostgreSQL and failed as an internal error (text cannot store NUL); a mixed cursor was accepted. The function is shared by list_systems and the compliance lineage lists.
- Other cursor states reviewed, no change needed: missing after_name or after_id (already rejected); non-UUID after_id, lone UTF-16 surrogate, unknown field (serde rejects); over MAX_CURSOR_BYTES (rejected); any other after_name (a valid position; a forged position can only skip rows).
- Out of scope: list_system_scans cursor completed_at outside the PostgreSQL timestamptz range. Recorded as TASK-553 (not reproduced).
- Unit test keyset_rejects_structurally_invalid_positions.
- list_systems_is_scoped_filtered_and_paged (database-backed) also checks: forged NUL and mixed cursors give invalid_arguments; a cursor from a token that also reads the hidden environment does not show hidden-lan to the narrower token; after removing the owner's membership in B, an earlier cursor's pages show only A systems, and a cursor issued for environment_id B gives invalid_arguments; a system moved into the hidden environment leaves an earlier cursor's pages; after revocation, an earlier cursor and a new call give forbidden.
- docs/knowledge/security/mcp-server.md: a malformed or altered cursor gives invalid_arguments.

Verification:
- rustfmt 1.9.0 (nixpkgs) --edition 2024 --check on compliance_read.rs, scan_inventory.rs, tests/mcp_scan_findings.rs: exit 0.
- Pipeline 3146493556 at 7cc5d5b3:
  - component-tests (job 18595106708): success. cf-server lib 1638 passed, 0 failed; keyset_rejects_structurally_invalid_positions ok; niks3_probe_failure_never_polls_success_transition ok.
  - database-tests (job 18595106709): success. 273 selections, 848 passed, 0 failed, every exit 0. mcp_scan_findings 9 passed, including list_systems_is_scoped_filtered_and_paged and http_discovery_and_findings_enforce_scope_and_current_environment. mcp_bundle_authoring, mcp_compliance_read, mcp_policy_authoring, mcp_tools, mcp_transport, mcp_write_poam, mcp_write_scan, mcp_write_transport: 0 failed, exit 0.
  - docs-site-check, database-launcher-tests, integration-pipeline: success. Integration child 3146501076: all 5 scenarios success.
  - complexity-check (job 18595106711): failed after the script succeeded ("Complexity report generated!"). The artifact upload to gitlab.com failed with DNS i/o timeouts on the runner. Not retried. The pipeline at the commit that adds this note runs the job again.
Exact-head result for the commit that adds this note: see MR !358.
<!-- SECTION:NOTES:END -->
