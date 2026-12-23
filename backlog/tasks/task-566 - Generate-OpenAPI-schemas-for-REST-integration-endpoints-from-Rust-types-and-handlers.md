---
id: TASK-566
title: >-
  Generate OpenAPI schemas for REST integration endpoints from Rust types and
  handlers
status: Backlog
assignee: []
created_date: '2026-12-23T03:30:55Z'
labels:
  - api
  - docs
dependencies:
  - TASK-565
priority: low
type: enhancement
ordinal: 597000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

The REST integration contract (packages/default/crates/cf-server/openapi/api-token-rest.json) is hand-written. Response schemas are generic objects, and every route or DTO change needs a manual edit; the unit test openapi_matches_allow_list only checks routes and scopes.

## Desired outcome

OpenAPI paths, parameters and response schemas for the allow-listed routes are generated from the Rust DTOs and handlers, with a check that fails when the committed or served document drifts from the code. Evaluate the dependency cost (for example utoipa) against the maintenance saved before choosing a tool.
<!-- SECTION:DESCRIPTION:END -->
