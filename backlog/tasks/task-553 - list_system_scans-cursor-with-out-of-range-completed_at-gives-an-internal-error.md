---
id: TASK-553
title: list_system_scans cursor with out-of-range completed_at gives an internal error
status: Backlog
assignee: []
created_date: '2026-12-03T05:00:38Z'
labels:
  - mcp
dependencies: []
references:
  - backlog/tasks/task-542.2 - MCP-list_systems-discovery-tool.md
priority: low
type: bug
ordinal: 587000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
Found during the MR !358 (TASK-542.2) keyset cursor review. Not reproduced.

The `list_system_scans` cursor (`ScanCursor` in cf-server `mcp/scan_inventory.rs`, from TASK-542.1) carries `completed_at` as an unrestricted `chrono::DateTime<Utc>`. chrono accepts years from about -262143 to 262143. sqlx-postgres 0.8.6 encodes any such value whose microsecond offset from 2000-01-01 fits in `i64`. PostgreSQL `timestamptz` starts at 4713 BC, so a forged cursor with an earlier `completed_at` is expected to fail in PostgreSQL. The tool then returns an internal error, not `invalid_arguments`.

TASK-542.2 fixed the equivalent case for catalog keyset cursors (NUL in `after_name`) in `compliance_read::keyset`. That task did not change `list_system_scans`, to keep MR !358 within its tool.

## Desired outcome
A `list_system_scans` cursor whose `completed_at` is outside the PostgreSQL `timestamptz` range gives `invalid_arguments`.

## Verification plan
First reproduce with a database-backed test that forges the cursor (for example year -5000). Then add the range check in `decode_scan_cursor` and run that test.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 A database-backed test shows the current result for a forged out-of-range completed_at cursor
- [ ] #2 Such a cursor gives invalid_arguments before any query binds it
<!-- AC:END -->
