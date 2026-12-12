---
name: cf-add-api-endpoint
description: Add or change Crystal Forge Axum API endpoints, DTOs, SQLx queries, or route registration. Use when implementing a backend HTTP contract or changing its authorization, environment scope, CSRF, transactions, concurrency, pagination, or audit behavior.
---

# Implement a backend API endpoint

## Before editing

Follow [AGENTS.md](../../../AGENTS.md). Confirm that the task authorizes the contract change. Identify the callers, route group, authentication modes, and the deployed agents, builders, and UI versions that must keep working. Read the matching [API contract](../../../docs/knowledge/api/index.md), [authorization rules](../../../docs/knowledge/security/api-authentication-and-authorization.md), and [server source map](../../../docs/knowledge/operations/adding-a-backend-api-endpoint.md). Read [backend patterns](references/backend-patterns.md), then read the current example for each pattern you need. A browser session, a signed agent request, and a builder request are different trust boundaries; copy an endpoint with the same boundary.

## Procedure

1. **Contract.** Define request and response DTOs, status codes, and `ApiError` codes. Decide whether the change is compatible with deployed clients.
2. **Authorization.** Identify who may call the route and which resources they may see or change. Authenticate and check the role before revealing anything. Scope by environment inside the query or write. Missing and hidden resources must return the same response. Check CSRF on every browser-session mutation; role extractors do not.
3. **Persistence.** Reuse a query in the owning module or add one there. Apply the transaction, lock, and recheck criteria in the reference. Batch related rows, bound lists, and order them deterministically. If the schema changes, add a new migration under [database safety](../../../docs/agents/database-safety.md) and plan for existing data.
4. **Handler and route.** Keep the handler to parsing, authorization, calling the query or service, and mapping results. Register the method and path in `cf-server/src/bin/server.rs` in the intended authentication modes.
5. **Consumers and documentation.** Update affected callers, Web UI client DTOs, rustdoc contracts, and the matching OKF API concept in the same change.
6. **Tests.** Add handler tests for rejection paths that fail before database access. Add a `#[sqlx::test]` HTTP test for persistence, scope, and races, and register it in the database-test selection lists.

## Completion

Prove each applicable case: authorized success with the persisted result; invalid input; missing and hidden resources returning the same response; unauthenticated, wrong-role, and out-of-scope callers; missing CSRF; no state change after any rejection; and concurrent requests when the change makes a check-then-write decision. Build the affected component derivations on the farm. Database-backed tests require exact-head results for every applicable [database-test selection](../../../docs/agents/verification.md#database-test-selections) (`database-tests` and `database-launcher-tests` run different selections), obtained through a Draft MR, or must be reported unverified. Load [`cf-integration-test`](../cf-integration-test/SKILL.md) when an integration contract changes. Report changed contracts, compatibility impact, executed checks, and gaps.
