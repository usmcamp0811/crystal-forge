---
id: TASK-565
title: Serve Swagger UI for the published REST OpenAPI contract
status: Backlog
assignee: []
created_date: '2026-12-23T03:15:40Z'
labels:
  - api
  - docs
dependencies:
  - TASK-534.10.2
priority: medium
type: feature
ordinal: 596000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

The REST contract for api access tokens exists as OpenAPI 3.1 (packages/default/crates/cf-server/openapi/api-token-rest.json, TASK-534.10.1). Integrators have no browsable, interactive view of it.

## Desired outcome

Crystal Forge serves Swagger UI (or an equivalent viewer) for the published OpenAPI file, so an integrator can read the allow-listed routes, scopes, parameters and errors.

## Design questions to resolve before To Do

- Same-origin try-it-out: a browser on the Crystal Forge origin attaches the __Host-cf-session cookie automatically. REST admission rejects any request that carries both a session cookie and a cfat_ bearer token (401, by design). Options: read-only viewer without try-it-out; serve the viewer on a separate origin; or let try-it-out use the browser session instead of a token.
- Delivery: embed the Swagger UI assets in the server (new pinned dependency, Content-Security-Policy) or publish them with the documentation site.
- Scope: the OpenAPI file covers only the api-token allow-list (15 routes in slice 1, POA&M routes in slice 2), not the full browser API.
- Authentication for the viewer page itself (public, or session required).
<!-- SECTION:DESCRIPTION:END -->
