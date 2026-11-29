---
id: TASK-543
title: >-
  Fake-executable test fixtures intermittently fail with ETXTBSY in cf-server
  unit tests
status: Review
assignee: []
created_date: '2026-11-24T18:10:00Z'
updated_date: '2026-12-02T02:40:14Z'
labels:
  - testing
dependencies: []
references:
  - >-
    backlog/tasks/task-529 -
    Show-the-real-deployment-failure-reason-in-history-and-logs.md
  - >-
    backlog/tasks/task-491 -
    Server-package-build-intermittently-fails-existing-Niks3-probe-unit-tests.md
priority: high
type: bug
ordinal: 579000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
cf-server unit tests that write a fake executable and run it at once can fail when a concurrent test thread forks and the child inherits the fixture's write descriptor (exec gives ETXTBSY). TASK-529 notes record six such tests failing across runs in builders.rs, cve_worker.rs and derivations/cache.rs, including on unmodified origin/dev. TASK-542.1 saw it again on 2026-11-24: derivations::cache::publication_signing_tests::selected_publication_key_signs_resolved_root_and_propagates_failure failed with NotFound at cache.rs:638 (the script never ran, so its arguments file was not written). The same code passed in the previous farm run. TASK-491 fixed only the raw-fork regression in builders.rs.

## Desired outcome
Test suites do not fail because of the fixture exec race. Renaming a fixture after closing it does not help: an inherited descriptor refers to the inode, not the name. Retrying hides the race instead of removing it.

## Non-goals
- No change to production spawn, executable invocation or error mapping.
- No test disabled, serialized, retried or weakened; no CI retry logic.

## Architectural constraints
- Reuse the existing TASK-491 mechanism (`write_nix_version_fixture`): only a short-lived `/bin/sh` child opens the fixture for writing, and the test waits for it to exit.
- No new crate, dependency or generated wrapper executable.

## Verification plan
Reproduce before the fix; run the affected test binaries repeatedly with their normal parallelism on the build farm before and after; CI component-tests and database jobs.

## Impact areas
Test modules only: cf-server, cf-builder, cf-agent.

## Risk
Low (test-only).

## Dependencies
TASK-491 (merged mechanism).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Root cause is established with reproducible evidence before the fix
- [x] #2 Every test that writes an executable fixture in-process and executes it (cf-server, cf-builder, cf-agent) creates it without a writable descriptor in the test process
- [x] #3 Production executable invocation and error handling are unchanged; no test is disabled, serialized or retried, and no CI retry logic is added
- [x] #4 The affected test suites pass under their normal parallel execution, verified repeatedly under representative load, with before/after evidence
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-11-24 TASK-542.1 second cf-server-core-drv run: builder::cve_worker::tests::scan_inputs_restore_independently_across_cache_sources failed with 'Failed to spawn nix copy from file:///derivation-cache' (cve_worker.rs:2930). First run: derivations::cache::publication_signing_tests::selected_publication_key_signs_resolved_root_and_propagates_failure (NotFound at cache.rs:638). A different fake-executable test failed in each run; 1634 of 1635 lib tests passed both times.

2026-11-24 TASK-542.1 Run D at 4436e869: three fake-executable tests failed together (derivations::cache::publication_signing_tests::selected_publication_key_signs_resolved_root_and_propagates_failure, builder::cve_worker::tests::scan_inputs_restore_independently_across_cache_sources, handlers::api::builders::tests::niks3_probe_failure_never_polls_success_transition), with 'Text file busy (os error 26)', NotFound and 'Failed to spawn nix copy'. The same run had 16 Nix-parser-deadline failures (TASK-526).

2026-11-29 MR !358 pipeline 3127701436, job 18458119284: handlers::api::builders::tests::niks3_probe_failure_never_polls_success_transition failed with Process instead of Network (fake executable spawn failure).

2026-11-29 recurrence on retry: MR !358 pipeline 3127701436, retried component-tests job 18458660792 (runner 59818834, same runner as the first failure 18458119284): niks3_probe_failure_never_polls_success_transition failed again, left Process, right AuthenticationFailed (fake executable did not spawn); 1636 passed, 1 failed. The MR changes only an integration-test file not compiled by this build.

LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-543-etxtbsy-test-fixtures
Selected by the owner on 2026-11-29 (blocks MR !358 component-tests).

## Verification (2026-11-29), fix commit 4edf4c1c
Root cause: an exec of a fixture that another process holds open for writing fails with ETXTBSY; children spawned concurrently by other tests inherit a briefly open fixture writer (FD_CLOEXEC closes it only at that child's exec). Deterministic reproduction: existing test evaluator_fixture_reproduces_inherited_cloexec_writer (TASK-491) asserts ETXTBSY for an inherited CLOEXEC writer and success for a /bin/sh-written fixture in the same window; it passes in CI (pipeline 3128007992).

Fix: every in-process write-then-execute fixture now uses a /bin/sh child writer (test_utils::executable::write_executable in cf-server; test_fixtures::write_executable in cf-builder and cf-agent; private copy in cf-agent's binary tests). Call sites: cf-server 24, cf-builder 6, cf-agent 2. Production code unchanged; 2904 test attributes before and after; no retry, serialization or CI change.

Stress, build farm (one-off derivation, not committed): each library test binary run 25 rounds x 2 concurrent copies with normal thread counts; before = origin/dev 6e536fe7, after = 4edf4c1c:
- cf-server 31/50 -> 44/50 passed; cf-builder 26/50 -> 48/50; cf-agent 38/50 -> 50/50.
- Output lines reporting 'Text file busy'/'os error 26': 20 -> 0. Fixture tests in the before failures (e.g. selected_publication_key_signs_resolved_root_and_propagates_failure 9x, niks3/cve_worker/cve_scanner/agent niks3 tests): none after.
- Remaining after-failures are two timing tests, unrelated to ETXTBSY and also failing before: niks3_probe_timeout_and_cancellation_reap_before_cleanup (4 before, 6 after) and completion_attempt_and_outer_deadlines_cover_stalled_response_bodies (5 before, 2 after). Tracked as TASK-549; neither has failed in a recorded CI run.

CI pipeline 3128007992 at 4edf4c1c: success, all jobs and child 3128012487. component-tests: core library 1637 passed; cf-agent 45+14+1 and cf-builder 100+34+2 test results in integration-pipeline. database-tests, database-launcher-tests, complexity-check and all 5 scenarios passed.
MR: https://gitlab.com/crystal-forge/crystal-forge/-/merge_requests/359

## Final verification at e46bde9f (2026-12-01)
Pipeline 3135506480: success, all jobs and child 3135508192. The previous head's pipeline 3128206175 failed only in the discovery test timing assertion, fixed separately as TASK-550 (commit 4a8ffd3d). docs-site-check retry passed after the owner expanded reckless's Nix dataset (first attempt: Disk quota exceeded).

2026-12-02: pipeline 3135838484 at dd7e868e failed only integration-delivery/delivery-lifecycle (evaluator capacity error after a slow controller boot; not related to this MR). Its retry reused the failed run cached in Niks3 (TASK-551). Underlying failure tracked as TASK-552. New commit pushed so the scenario runs fresh.
<!-- SECTION:NOTES:END -->
