---
type: Operator Guide
title: "Adding a New API Endpoint"
description: "Maps backend API responsibilities to the cf-server source layout and links the endpoint implementation skill."
tags:
  - crystal-forge
  - api
  - developer-guide
  - rust
  - axum
implementation_status: implemented
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-04T21:00:00-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/specs/02-backend-api.md at commit 3b23d36f"
    title: "Backend API Specification"
  - id: code-1
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/bin/server.rs at commit 3b23d36f"
    title: Route registration
  - id: code-2
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/auth/extractors.rs at commit 3b23d36f"
    title: Role guard extractors
  - id: code-3
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/handlers/api/rbac.rs at commit 3b23d36f"
    title: Role helper functions
  - id: code-4
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/handlers/api/environments.rs at commit 3b23d36f"
    title: Helper-pattern handler example
  - id: code-5
    resource: "Crystal Forge repository file packages/default/crates/cf-server/src/handlers/api/flakes.rs at commit 3b23d36f"
    title: Extractor-pattern handler example
---

# Adding a New API Endpoint

The browser API is implemented in `packages/default/crates/cf-server/`. For the implementation and verification procedure, use the [`cf-add-api-endpoint` skill](../../../.agents/skills/cf-add-api-endpoint/SKILL.md).

## Where things live

```mermaid
%% diagram-id: core-backend-api-file-tree
flowchart TD
    crate["cf-server crate"]
    crate --> bin["src/bin/server.rs: route registration, auth mode, startup"]
    crate --> handlers["src/handlers/"]
    handlers --> api["api/: browser API handlers, one file per domain"]
    handlers --> agent["agent/: signed agent routes"]
    crate --> queries["src/queries/: SQL, one file per domain"]
    crate --> models["src/models/: domain models and policy logic"]
    crate --> apimodels["src/api/models.rs: request and response DTOs"]
    crate --> auth["src/auth/: models, extractors, sessions, OIDC"]
    crate --> migrations["migrations/: numbered SQL files"]
    crate --> sqlx[".sqlx/: SQLx offline query metadata"]
    crate --> tests["tests/: integration tests"]
```

## Routing and authorization boundaries

A route registered inside an `auth_mode` branch exists only in that mode. Handlers take dependencies through Axum extractors. `CFState` provides the connection pool and server configuration. Role guard extractors check the caller's role but do not check CSRF. Scoped resource access also needs an environment visibility check; a hidden resource has the same `not_found` response as a missing resource. The [authorization contract](../security/api-authentication-and-authorization.md) describes role guards, environment visibility, and CSRF.

The [API overview](../api/api-overview-errors-and-streaming.md) defines response and error shapes. Web UI client DTOs live in `packages/web-ui/src/api/models.rs`. The [workspace reference](../architecture/backend-cargo-workspace.md#sqlx-offline-metadata) identifies the SQLx metadata used by each build path.

## Related concepts

- [Backend API overview, error codes, and WebSocket streaming](../api/api-overview-errors-and-streaming.md)
- [API authentication, sessions, and role-based authorization](../security/api-authentication-and-authorization.md)
- [Backend Cargo workspace](../architecture/backend-cargo-workspace.md)
- [Flake checks](../testing/flake-checks.md)
