---
id: TASK-534.10.3
title: Restricted POA&M register projection for api tokens (/poams list and export)
status: Backlog
assignee: []
created_date: '2026-12-23T13:57:29Z'
labels:
  - security
  - agent-access
  - api
dependencies:
  - TASK-534.10.2
parent_task_id: TASK-534.10
priority: medium
type: feature
ordinal: 598000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

GET /api/v1/poams and GET /api/v1/poams/export refuse restricted credentials by design (services::poam::list_tx calls require_browser_session; services::register_poam_tabular::snapshot_actor returns Forbidden and would otherwise reload the owner's full roles). api tokens therefore cannot list or export POA&Ms. Owner decision 2026-12-23: split this out of TASK-534.10.2, which ships only GET /poams/:id.

## Desired outcome

A designed restricted register projection that an api token with poams:read can read:

- Per-plan full-or-not-found predicate (current and recorded subjects, the same rule as require_restricted_poam_visibility_tx) applied in SQL before paging, totals and candidate expansion (policy, bundle and requirement filters).
- Review of every enrichment field of the register page and the CSV/XLSX export (hostnames, scopes, first requirement or CVE, assignees) for disclosure outside the effective environments.
- A restricted export snapshot actor that intersects the immutable grant with owner state and active environments in the export transaction, never reloading the owner's Admin bypass.
- Allow-list, OpenAPI and OKF updates; Admin-owned token regression tests with cross-environment plans.

## Non-goals

OSCAL register export; acceptances; mutations.
<!-- SECTION:DESCRIPTION:END -->
