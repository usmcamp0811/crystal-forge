# Crystal Forge Agent Guide

Follow higher-priority platform and safety instructions first. If this guide, the active task, and the user request disagree on scope or behavior, stop and ask before making changes.

## Choose the applicable skills

This guide sets mandatory rules. Skills describe how to do the work. [OKF](docs/knowledge/index.md) describes the system and its contracts; link to durable system facts rather than copying them into skills. Load only the matching skills; if discovery is unavailable, read the linked `SKILL.md` directly. Skills do not grant permissions or override this guide. Skill changes require maintainer review; do not turn an unverified workaround into standing procedure.

| Work | Skill |
| --- | --- |
| Start or resume implementation | [`cf-task-execution`](.agents/skills/cf-task-execution/SKILL.md) |
| Change a backend API endpoint | [`cf-add-api-endpoint`](.agents/skills/cf-add-api-endpoint/SKILL.md) |
| Change browser-visible behavior or a Web UI component | [`cf-implement-ui`](.agents/skills/cf-implement-ui/SKILL.md) |
| Change an integration contract, fixture, assertion, or visual baseline | [`cf-integration-test`](.agents/skills/cf-integration-test/SKILL.md) |
| Independently review an MR or branch | [`cf-review-merge-request`](.agents/skills/cf-review-merge-request/SKILL.md) |

## Scope and task ownership

- Explanation, exploration, review, and diagnosis are read-only unless the user authorizes changes. Backlog grooming may change only backlog-related files. Do not change branches, task state, or MRs for a read-only request.
- Implement the user-requested task, not an unrelated higher-priority one. Select the highest-priority eligible task only when asked for the next task. Keep changes within acceptance criteria. Record unrelated discoveries in `Backlog`; only a human promotes them to `To Do` unless the user delegates that decision.
- Before implementation, follow the [task preflight](.agents/skills/cf-task-execution/SKILL.md#preflight), [Backlog guide](docs/agents/backlog-workflow.md), and [worktree guide](docs/agents/worktrees.md). New work requires a sprint-ready `To Do` task, satisfied dependencies, no active lock, and separately verified clean `main` and `dev` integration worktrees. Use one dedicated branch/worktree per task, never an integration worktree. Verify the branch, designated base, and status; set `In Progress` and lock the task before edits. On resume, verify the existing lock and worktree. Report the task, worktree, branch/base, scope, and verification plan.
- Preserve user changes. Never clean an unexpected dirty worktree with destructive Git commands. Never disclose credentials, authorization headers, signed URLs, or sensitive environment data in logs, tests, notes, commits, or MRs.
- Ask before materially changing scope, public behavior, compatibility, persistence, architecture, or security boundaries. Do not delete files, rename public modules, add dependencies, or change CI without task scope. Stop and ask if acceptance criteria conflict, a required dependency is unavailable, migration or compatibility strategy is ambiguous, a destructive operation cannot be proven local and isolated, or work would overwrite someone else's changes. Continue after an unrelated verification failure only if the active task remains safely verifiable.

## Implementation standards

- Use the least complex complete solution. Reuse existing patterns, tools, and native features. Do not add abstractions, dependencies, retries, fallback paths, or test infrastructure without a concrete requirement and a reason existing mechanisms cannot suffice. Do not refactor unrelated code or remove needed security, correctness, documentation, or regression coverage. Reviewers must flag unnecessary complexity.
- Preserve architecture and trust boundaries. The server owns persistence, authorization, authoritative evaluation, coordination, and domain policy. Agents talk to the server, not builders. API-only builders never access PostgreSQL directly; enforce builder sessions and server-issued job authorization at the API. The Web UI uses APIs, not PostgreSQL. Preserve supported component compatibility unless the task approves a breaking transition. Treat signing, session validation, cache verification, derivation transport, and secret redaction as security-sensitive. Approved task designs govern; source and tests do not silently override them.
- Use `Result` with useful error context. No reachable production `unwrap` or `expect`. Avoid unnecessary cloning and blocking work in async paths. Preserve the division between transport, API models, queries, and domain policy. Use browser-compatible APIs in WASM and keep nontrivial state transitions out of view markup.
- Follow the mandatory [source documentation standard](docs/agents/source-documentation.md) for code, prose, diagrams, and OKF changes. Document new or materially changed public Rust items and non-obvious invariants. Update affected source docs and OKF contracts in the same change. Missing required semantics or stale docs block review.

### Database and SQLx

- Add a migration for every schema change. Do not edit an applied migration unless repository policy explicitly permits it. Never rename, renumber, or edit a committed migration in an MR slice, even if unmerged. Follow [database safety](docs/agents/database-safety.md), including collision checks before numbering and stopping on a collision.
- Update SQLx offline metadata for migrations or checked-query shape changes, including column and bind changes. Only use a verified isolated local database started by this repository for SQLx preparation or destructive reset/refresh. Never use a shared, staging, production, default local, or long-running user database for those operations.

## Standing live-preview requirement

Before browser-visible edits, the task owner must follow the [live-preview runbook](docs/agents/live-preview.md) and start or reuse a verified persistent preview from the task worktree with a task-owned database. Never seed, migrate, or test against the user's persistent development instance. Subagents must use the owner's arrangement or a separate verified environment, not competing default-port stacks.

Give the user the verified URL as soon as usable. Keep the preview current and available for handoff unless the user asks to stop it or the task is retired. If blocked, report the exact blocker promptly; limit work to bounded startup repair or independent non-UI work unless the user explicitly approves unpreviewed implementation. Preview startup does not require a full owner check or `nix flake check`.

## Verification

- Use the repository's Nix environment and [verification runbook](docs/agents/verification.md). Use Nix-provided tools when not installed. Choose the smallest checks that prove acceptance criteria and protect affected interfaces. Run `nix flake check --keep-going` when the task requires it, when flakes, NixOS modules, development shells, packaging, or CI/release behavior change, or when targeted checks cannot prove affected cross-package compatibility.
- Build and compile tests only through Nix derivations on the configured remote farm. Verify `max-jobs = 0` and the configured builders, and do not override either setting. Only two local compilations are permitted, both from the task worktree: the task-owned [live preview](docs/agents/live-preview.md) (`run-ui-dev`, which runs `dx serve`), and `cargo sqlx prepare` against a verified isolated database under the [database safety guide](docs/agents/database-safety.md). No other local Cargo compilation is permitted, including `check`, `test`, `clippy`, and the local database-test launchers (`devScripts.state-machine-test`, `cve-test`, `dashboard-visibility-test`). For database-backed tests, use the exact-head GitLab results of every applicable [database-test selection](docs/agents/verification.md#database-test-selections) (`database-tests` and `database-launcher-tests` run different selections), or report them unverified. Non-compiling tooling such as `cargo fmt --check` or Backlog may run locally. Retry farm transport errors and report persistent transport failures separately from failed tests. Do not bypass the farm after a failure.
- Report exact commands, real exit status, and failed, blocked, skipped, or unverified cases. Output summarizers are reading aids, not evidence. Do not summarize output that must be retained verbatim or parsed mechanically. Never move to `Review` with required verification incomplete.

### Integration test maintenance

- Before changing browser-visible behavior, integration contracts, tests, fixtures, or visual baselines, read the [integration contract](docs/knowledge/testing/integration-test-contract.md). Before changing acceptance expectations, record the approved requirement or design revision, affected consumers, owner/scenario, and assertion disposition. Retain valid assertions. Replace or remove obsolete assertions only with an approved requirement reason. Never use application output to approve its own expected result.
- Extend the smallest existing owning scenario. Add a scenario only for a distinct unproved obligation. Keep the four top-level checks (`integration-access`, `integration-assurance`, `integration-delivery`, `integration-upgrade`) unless the owner explicitly approves a change. Do not recreate retired wrappers, add placeholders, or introduce custom discovery or aggregation. If registration or discovery changes, run the [exact inventory predicate](docs/agents/verification.md#final-inventory-verification) against the approved inventory. Keep scenario data isolated; never share runtime state across scenario derivations. Follow the [verification runbook](docs/agents/verification.md#integration-owners) for owner layout and evidence.
- Every user-visible change requires its owning integration result at the review revision, the approved design comparison, and MR images. Exact-head CI may provide this evidence when permitted. A preview or `.run` artifact is not a passing gate. Update affected contracts, fixtures, assertions, and visual targets together; record gaps in the [coverage map](docs/knowledge/testing/integration-coverage-map.md).

## Review and completion

- Use this lifecycle. While `In Progress`, implement and pass the farm verification. Then open a **Draft MR** to run exact-head CI; a Draft MR does not declare review readiness, and the task stays `In Progress`. Resolve CI failures and confirm every required result at the head. Then mark the MR ready, confirm acceptance criteria, scope, file tracking, documentation, SQLx metadata, and UI evidence, and set `Review` with the MR linked and the lock resolved per the [Backlog guide](docs/agents/backlog-workflow.md#review). Set `Done` only after a human-authorized merge and task-worktree removal. Never merge without explicit user authorization.
- [Stack large work](docs/agents/worktrees.md#stacked-merge-requests): one reviewable slice and backlog task per Draft MR. Branch and target each upper slice from its predecessor. Verify affected targets in full at each slice head. Merge bottom-up and reverify after retargeting. Ask before starting a stack deeper than three unmerged MRs. Never force-push without a lease pinned to the known previous remote head; a lease does not grant permission to push.
- Distinguish implementation, verification, push, review, and merge. For browser-visible work report `Preview: ready | rebuilding | blocked | stopped`, and at handoff include the URL, review path, session, backend freshness, data mode, and remaining gaps. State if the browser shows an older build. Stop only task-owned processes at cleanup. Never fabricate evidence or state transitions.
