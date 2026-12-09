---
name: cf-add-api-endpoint
description: Add or change Crystal Forge Axum API endpoints, DTOs, SQLx queries, or route registration. Use when implementing a backend HTTP contract or changing its authorization, environment scope, or CSRF handling.
---

# Implement a backend API endpoint

## Before editing

Follow [AGENTS.md](../../../AGENTS.md). Confirm the task authorizes the contract change. Identify the callers, route group, authentication modes, and compatibility requirements. Read the matching [API contract](../../../docs/knowledge/api/index.md), [authorization rules](../../../docs/knowledge/security/api-authentication-and-authorization.md), and [server source map](../../../docs/knowledge/operations/adding-a-backend-api-endpoint.md). Inspect a current endpoint with the same trust boundary; a browser session, a signed agent request, and a builder request are not interchangeable.

## Procedure

1. Define the DTOs, status codes, and error responses. Match the existing serialization and `ApiError` contract.
2. Identify who may call the route and which resources they may see or change. Enforce authentication and role checks before revealing resource details. Apply environment scope in the lookup or write, preserve the missing-versus-hidden response, and check CSRF on browser-session mutations. Do not assume an extractor also checks CSRF.
3. Reuse an existing query or add one in the owning query module. If the schema changes, add a new numbered migration under the rules in `AGENTS.md`. For schema or checked-query changes, use the [workspace SQLx reference](../../../docs/knowledge/architecture/backend-cargo-workspace.md) and [database safety guide](../../../docs/agents/database-safety.md) to update offline metadata only against a verified isolated database.
4. Implement the handler in its domain module and register the method and path in `cf-server/src/bin/server.rs`. Check that the route is available in the intended authentication modes. Keep domain policy outside transport code.
5. Update affected callers, including Web UI client types if applicable, and the matching OKF contract.

## Verification

Exercise success, invalid input, missing resources, and applicable unauthenticated, wrong-role, out-of-scope, and CSRF rejection paths. For mutations, verify persistence on success and no state change on rejection. Use the [verification matrix](../../../docs/agents/verification.md) under the remote-build rules in `AGENTS.md`. Load [`cf-integration-test`](../cf-integration-test/SKILL.md) when the change affects an integration contract. Report contract changes, executed checks, and gaps.
