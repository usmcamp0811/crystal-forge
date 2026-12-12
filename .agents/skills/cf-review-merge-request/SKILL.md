---
name: cf-review-merge-request
description: Independently review a Crystal Forge merge request or branch against its approved task, design, and exact base in nine separate passes covering acceptance, architecture, backend correctness, performance, UI parity, workflows, regression tests, documentation, and merge readiness. Use to find defects without editing or merging.
---

# Review a merge request

## Set up

Follow [AGENTS.md](../../../AGENTS.md). Review is read-only unless the user also asks for changes. Record the exact head commit and the intended base; for stacked work, the base is the predecessor branch. Read the task's acceptance criteria and non-goals, the approved design revision, the MR description, and the full scoped diff. Treat the author's summary and evidence as claims to check, not proof. Read the surrounding source for every boundary the diff touches, not only the changed lines.

## Passes

Run every pass that applies, and record each pass as checked, not applicable (with a reason), or blocked. Do not merge the passes into one general read.

1. **Acceptance completeness.** Map each acceptance criterion to the implementing code and to the evidence that proves it. Mark each criterion implemented and proven, implemented but unproven, partial, or missing. Check that nothing in the diff violates a non-goal or expands scope.
2. **Architecture and complexity.** Check the boundaries in `AGENTS.md`: server-owned authorization and policy, no builder database access, UI through APIs only, and compatibility with deployed agents, builders, and clients. Flag new abstractions, dependencies, configuration, retries, or fallbacks without a concrete requirement, and any simpler complete alternative.
3. **Backend correctness.** Use [backend patterns](../cf-add-api-endpoint/references/backend-patterns.md). Check authentication, role, environment scope, and CSRF on every new or changed route. Check that hidden and missing resources look the same. Check transaction boundaries, check-then-write races, lock order, rechecks inside the transaction, partial writes, duplicate requests, audit atomicity, error mapping, and reachable `unwrap` or `expect`. For migrations, check numbering, immutability of committed migrations, existing-data handling, constraints, and SQLx metadata in `packages/default/.sqlx`.
4. **Performance.** Count queries per request and look for N+1 loops. Check that lists are bounded, paginated, and deterministically ordered. Check that new filters and joins have supporting indexes for expected cardinality. Look for whole-table loads, in-memory paging, blocking work in async paths, unbounded polling or retries, and UI effects that refetch or re-render in a loop.
5. **UI and design parity.** Use [UI patterns](../cf-implement-ui/references/ui-patterns.md). Build the design completeness inventory yourself from the approved design rather than reading the author's. For each region, report missing sections, reordered sections, merged concepts, missing metadata, changed interactions, and visual hierarchy differences. Check loading, empty, error, unauthorized, stale, and long-content states, keyboard access, and visible focus.
6. **User workflows.** Trace each affected journey end to end: entry navigation, selection, mutation, refresh of every region showing the changed data, reload, back and forward, and recovery after an error. Check stale-response guards and state reset when the selection changes.
7. **Regression verification.** For each test the change adds or modifies, ask whether it would fail if the behavior were wrong. Check for discriminating fixtures, denial plus no-side-effect assertions, persistence after reload, and concurrency tests for check-then-write logic. Check that new database-backed targets are registered in the database-test selection lists. Flag removed or weakened assertions that have no approved requirement reason.
8. **Documentation.** Check rustdoc contracts for new or changed public items, `SAFETY`, `SECURITY`, `CONCURRENCY`, `INVARIANT`, and `COMPATIBILITY` comments where required, and that OKF concepts, API contracts, and diagrams match the code. Follow the [source documentation standard](../../../docs/agents/source-documentation.md). Stale documentation is a defect.
9. **Merge readiness.** Confirm the evidence is for the exact head: farm builds, owning integration gates, every applicable [database-test selection](../../../docs/agents/verification.md#database-test-selections) (`database-tests` and `database-launcher-tests` cover different selections), and MR images for UI changes. A preview, a `.run` artifact, or an older pipeline is not a passing gate. List unresolved obligations. Run targeted checks only if authorized and feasible under the remote-build rules, and state what you did not verify.

## Severity

- **P0:** Security exposure, data loss or corruption, or a broken deployment or upgrade path.
- **P1:** Incorrect behavior for a required contract, authorization or scope error, race that can violate an invariant, or a missing acceptance criterion.
- **P2:** Incomplete workflow or design section, missing or non-discriminating coverage, significant performance risk, stale contract documentation, or unjustified complexity.
- **P3:** Minor clarity, naming, or consistency issues that do not affect behavior.

## Report

List findings first, in severity order. For each finding, give the file and line, the affected behavior or requirement, why it is wrong, and a concrete correction or acceptance criterion. Then give the pass checklist and the evidence gaps. Do not recommend merging while any P0, P1, or P2 finding is unresolved. Do not post comments, approve, or merge without explicit instruction.
