---
type: Operator Guide
title: "Local development workflow, patterns, and common tasks"
description: "Describes running Crystal Forge locally, key directories, database notes, request flow, error handling, testing, common tasks, and a key files table; open it when starting development on the backend or web UI."
tags:
  - crystal-forge
  - operations
  - development
  - workflow
implementation_status: partial
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-04T21:00:00-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/specs/00-system-overview.md at commit 3b23d36f"
    title: "Crystal Forge - System Overview"
---

# Local Development Workflow, Patterns, and Common Tasks

## Development Workflow

### Running Locally

Enter the repository's Nix development shell, then use the supported local
stack commands:

```bash
nix develop
run-ui-dev
```

`run-ui-dev` starts the local PostgreSQL service, seeds its configured fixture
data, starts the API server, and runs the Dioxus hot-reload frontend. To run
only the frontend against an already-running development server, use
`run-ui-frontend`. See [Fixture seeding](../testing/fixture-seeding.md) for the
fixture and port details.

### Key Directories

| Path | Purpose |
|------|---------|
| `packages/default/crates/cf-server/src/` | Server code |
| `packages/default/crates/cf-server/src/handlers/api/` | API handlers |
| `packages/default/crates/cf-server/src/queries/` | Server database queries |
| `packages/default/crates/cf-server/src/models/` | Server domain and persistence models |
| `packages/default/crates/cf-builder/src/` | API-only builder process |
| `packages/default/crates/cf-agent/src/` | Agent process |
| `packages/web-ui/src/` | Frontend code |
| `packages/web-ui/src/views/` | Page components |
| `packages/web-ui/src/components/` | Reusable UI components |
| `packages/default/crates/cf-server/migrations/` | Database migrations |

### Database

- **PostgreSQL** is the single source of truth
- All data flows through the API (no direct DB access from UI)
- Migrations live in `packages/default/crates/cf-server/migrations/`.
- Database reset and migration commands must target the local development
  database started by this repository. See [Database safety](../../agents/database-safety.md).

## Important Patterns

### Request Flow

```mermaid
%% diagram-id: core-local-development-request-path
flowchart TD
    Request["HTTP Request"] --> Layers["Router layers (CORS, body limits)"]
    Layers --> Handler["Handler (session and role check, route logic)"]
    Handler --> Query["Query (database access)"]
    Query --> Response["Response (JSON)"]
```

### Error Handling

- API errors return flat JSON: `{"error": "<lowercase_code>", "message": "...", "details": ...}`. `details` is optional. See [API overview](../api/api-overview-errors-and-streaming.md).
- Use `anyhow::Result` for fallible operations
- `?` operator for error propagation
- No `unwrap()` in production code

### Testing

- Unit tests live in `#[cfg(test)]` modules. The farm build of each component derivation runs them in its check phase, for example `nix build .#default.cf-server-core-drv -L`.
- Database-backed tests live in `packages/default/crates/cf-server/tests/` and in selected `#[ignore]` library tests. The GitLab `database-tests` and `database-launcher-tests` jobs run different selections of them; see the [database-test selections](../../agents/verification.md#database-test-selections).
- Agents compile only on the remote build farm. See the [verification runbook](../../agents/verification.md).

## Common Tasks

### Adding a New API Endpoint

See the [backend source map and implementation skill](adding-a-backend-api-endpoint.md).

### Adding a New UI View

See the [Web UI source map and implementation skill](../ui/frontend-navigation-and-shared-patterns.md#adding-a-new-view).

### Database Migration

1. Create a new migration in `packages/default/crates/cf-server/migrations/`.
2. Follow the repository's SQLx metadata and database safety requirements.
   See [Database safety](../../agents/database-safety.md).

## Key Files Reference

| File | Purpose |
|------|---------|
| `packages/default/crates/cf-server/src/bin/server.rs` | HTTP route registration |
| `packages/default/crates/cf-server/src/handlers/api/` | Server API handlers |
| `packages/default/crates/cf-server/src/queries/` | Database query modules |
| `packages/default/crates/cf-server/src/models/` | Server models |
| `packages/default/crates/cf-config/src/` | Shared configuration types |
| `packages/default/crates/cf-builder/src/` | API-only builder implementation |
| `packages/default/crates/cf-agent/src/deployment/agent.rs` | Agent-side deployment implementation |

## Related concepts

- [Backend Cargo workspace](../architecture/backend-cargo-workspace.md) - current crate layout and targeted checks
- [Server configuration reference](server-configuration-reference.md) - configuration used when running locally
- [System overview](../overview/system-overview.md) - product orientation
