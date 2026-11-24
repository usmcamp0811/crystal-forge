---
id: TASK-542.2
title: MCP list_systems discovery tool
status: In Progress
assignee: []
created_date: '2026-11-24T19:12:00Z'
updated_date: '2026-11-24T19:12:00Z'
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
TASK-542.1 (stacked on MR !356).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 list_systems(environment_id?, flake_id?, name_contains?, cursor?, limit?) requires cves:read and lists only systems in the token's effective environments, with the find_systems system object
- [ ] #2 environment_id outside the effective environments gives invalid_arguments; flake_id and name_contains narrow the result; name_contains matches hostname or configuration name case-insensitively and treats % and _ literally
- [ ] #3 Results are ordered by case-folded hostname then system ID, with an opaque keyset cursor that is rejected when reused with other filters
- [ ] #4 Docs and tool description updated; database-backed tests cover scoping, filters, wildcard escaping and paging
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-542.2-mcp-list-systems
<!-- SECTION:NOTES:END -->
