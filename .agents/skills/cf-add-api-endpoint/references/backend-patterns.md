# Backend patterns and anti-patterns

Use this reference when you implement or review a `cf-server` endpoint. Paths are relative to `packages/default/crates/cf-server/`. Cite symbols rather than line numbers, and read the current symbol before you copy its pattern. Some handlers deliberately listed here are inconsistent; copy only the named pattern.

## Established patterns

| Need | Current example | What to copy |
| --- | --- | --- |
| Route registration | `src/bin/server.rs`: the main `Router::new()` chain, then the `auth_mode` branches | Add the route beside its domain. A route inside an `auth_mode` branch exists only in that mode; `dev` mode is refused in release builds. Axum is 0.7, so path parameters use `/:id`. |
| Role guard and CSRF as extractors | `src/handlers/api/deployment_policies.rs`: `delete_deployment_policy` | `RequireAdmin(_)` (or `RequireOperator`/`RequireAuth` from `src/auth/extractors.rs`) followed by `_csrf: RequireCsrf` (`src/handlers/api/auth_session.rs`). Extractors return 401 without a session and 403 for the wrong role. |
| CSRF as a call | `src/handlers/api/admin.rs`: `update_user` | Authenticate, then `if let Err(response) = require_csrf(&headers) { return response; }`, before validation or writes. Other mutations in the same file omit this call; see "Do not copy". |
| Environment scope without disclosure | `src/handlers/api/systems.rs`: `get_system_evaluated_options` with `Role::can_access_system_environment` (`src/auth/models.rs`) | Copy the response rule: a missing system and a hidden system both return the same `not_found()`. Fetching one row and then checking access in Rust is acceptable. Scope collections in SQL; never fetch a collection and then filter it. |
| Authorize and write atomically | `src/queries/admin.rs`: `patch_admin_user` with `lock_admin_grant_changes`, `lock_actor_and_target`, `actor_still_authorized`, `write_patch_audits` | One transaction: advisory lock, row locks in a stable order (`ORDER BY id FOR UPDATE`), recheck the actor's authority inside the transaction, validate invariants, write, audit, commit. Dropping an uncommitted `tx` rolls it back. |
| Owner recheck after lock | `src/services/access_tokens.rs`: `begin_owner_tx` | Re-read roles after taking the owner lock so a demotion that commits while the request waits is honored. |
| Duplicate request | `src/services/access_tokens.rs`: `insert_error`; `src/queries/user_notifications.rs`: `ON CONFLICT (idempotency_key) DO NOTHING` | Check inside the transaction, keep a unique index as the backstop, and map SQLSTATE `23505` to 409 only for the named constraint. No HTTP `Idempotency-Key` request handling exists. |
| Audit with the mutation | `write_patch_audits(&mut tx, ...)` before `tx.commit()` | An audit failure rolls back the mutation. |
| Bounded, deterministic list | `src/queries/user_notifications.rs`: `list_notifications`, and its handler in `src/handlers/api/user_notifications.rs` | Keyset cursor on `(created_at, id)`, `ORDER BY created_at DESC, id DESC`, clamped `LIMIT`, 400 for a malformed cursor, and `next_cursor` only when the page is full. |
| Batched related rows | `src/queries/admin.rs`: `list_admin_user_grant_sources` | Collect IDs, run one `= ANY($1::uuid[])` query, group in a `HashMap`. |
| Error responses | `ApiError` in `src/api/models.rs` | Many handler files define private helpers such as `forbidden()` and `not_found()`; others use their own error mappers. Signatures differ by file; follow the file you edit. Do not import the duplicate `ApiError` in `src/handlers/api/auth_dev.rs`. |
| Handler unit test | `src/handlers/api/admin.rs` tests: `lazy_pool`, `update_user_requires_admin_session` | Call the handler directly and assert the status. This covers only paths that fail before database access. |
| HTTP test with a database | `tests/admin_source_grants.rs`: `http_patch`, `queued_patch_rejects_actor_demoted_while_waiting` | `#[sqlx::test]` with a test `Router` around the real handler, session and CSRF cookies, including concurrent races. Route registration in `server.rs` is not exercised here. |

## Decision criteria

- **Transaction:** Required when a request performs more than one write, writes an audit record, or makes an authorization or invariant decision that a concurrent request can invalidate before the write. A single idempotent statement with no prior read does not need one.
- **Row or advisory lock:** Required when two requests can each pass a check and then both write, such as last-admin removal or quota and uniqueness rules that a constraint cannot express. Lock in one global order to avoid deadlocks. Prefer a database constraint when one can express the rule.
- **Recheck inside the transaction:** Required when the caller's authority or the target's state can change between request admission and commit.
- **Pagination:** Required for any list that grows with fleet size, history, or users. Use a deterministic total order with a unique tiebreaker. Offset paging over mutable data skips or repeats rows.
- **409 versus 400 versus 404:** 400 for malformed input, 404 for missing or hidden resources, 409 for a valid request that conflicts with current state, 403 for an authenticated caller who lacks the role. Do not distinguish hidden resources from missing ones.
- **Compatibility:** Agents, builders, and the Web UI may run older versions. Adding an optional response field is compatible. Removing or renaming a field, changing its type or meaning, or making a request field required needs an approved transition.

## Anti-patterns

- Fetching an unrestricted collection and filtering it in Rust for authorization or scope.
- Checking authorization in one statement and writing in another without a transaction when a concurrent change can invalidate the check.
- Issuing one query per item in a collection (N+1).
- Returning success before every required write has committed, or committing an audit record separately from its mutation.
- Revealing that an inaccessible resource exists through a different status, message, timing-sensitive branch, or count.
- Unbounded lists, or paging with an `ORDER BY` that has no unique tiebreaker.
- Mapping every `23505` to the same 409 without checking which constraint was violated.
- Duplicating a domain decision in a handler or in the Web UI instead of calling the owning model or service.
- Copying a mutation that omits CSRF.

### Do not copy

- `src/handlers/api/flakes.rs` `create_flake`, `src/handlers/api/environments.rs` `create_environment`, and `src/handlers/api/admin.rs` `upsert_oidc_mapping`, `delete_oidc_mapping`, `create_user`, and `delete_user`: mutations without CSRF.
- `src/handlers/api/admin.rs` `create_user` and `delete_user`, and their `record_admin_audit_event(&pool, ...)` calls: separate pool calls, so the write and its audit record are not atomic.
- `src/queries/admin.rs` `list_admin_users`: unbounded, with no ordering tiebreaker.
- `src/handlers/api/admin.rs` `list_audit_events`: loads every row and pages in memory.

## Failure diagnosis

- **Stale SQLx metadata:** A farm build fails at a `query!` or `query_as!` macro with a missing or mismatched offline record. Prepare metadata as described in [database safety](../../../../docs/agents/database-safety.md), and check that the change is in `packages/default/.sqlx` and staged.
- **Route returns 404 or 405:** Check method chaining and the `auth_mode` branch in `server.rs`, and check for `/:id` rather than `/{id}`.
- **Unexpected 403 on a valid mutation:** The CSRF cookie or header is missing or does not match. The caller has the wrong role. Or the session is missing or expired: handlers with a `forbidden()` helper return 403, not 401, for an unauthenticated caller.
- **Database-backed test never runs:** New `tests/` targets and `#[ignore]` tests run only after they are added to the selection lists in `packages/devScripts/tests/database-regressions.sh`.
