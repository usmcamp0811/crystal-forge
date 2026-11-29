---
id: TASK-543
title: >-
  Fake-executable test fixtures intermittently fail with ETXTBSY in cf-server
  unit tests
status: In Progress
assignee: []
created_date: '2026-11-24T18:10:00Z'
updated_date: '2026-11-29T03:21:09Z'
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
The cf-server-core-drv check phase does not fail because of the fixture exec race, for example: write each fake executable to a temporary name and rename it after the descriptor is closed, or retry exec on ETXTBSY only in the test helper.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Root cause is established with reproducible evidence before the fix
- [ ] #2 Every test that writes an executable fixture in-process and executes it (cf-server, cf-builder, cf-agent) creates it without a writable descriptor in the test process
- [ ] #3 Production executable invocation and error handling are unchanged; no test is disabled, serialized or retried, and no CI retry logic is added
- [ ] #4 The affected test suites pass under their normal parallel execution, verified repeatedly under representative load, with before/after evidence
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
2026-11-24 TASK-542.1 second cf-server-core-drv run: builder::cve_worker::tests::scan_inputs_restore_independently_across_cache_sources failed with 'Failed to spawn nix copy from file:///derivation-cache' (cve_worker.rs:2930). First run: derivations::cache::publication_signing_tests::selected_publication_key_signs_resolved_root_and_propagates_failure (NotFound at cache.rs:638). A different fake-executable test failed in each run; 1634 of 1635 lib tests passed both times.

2026-11-24 TASK-542.1 Run D at 4436e869: three fake-executable tests failed together (derivations::cache::publication_signing_tests::selected_publication_key_signs_resolved_root_and_propagates_failure, builder::cve_worker::tests::scan_inputs_restore_independently_across_cache_sources, handlers::api::builders::tests::niks3_probe_failure_never_polls_success_transition), with 'Text file busy (os error 26)', NotFound and 'Failed to spawn nix copy'. The same run had 16 Nix-parser-deadline failures (TASK-526).

LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-543-etxtbsy-test-fixtures
Selected by the owner on 2026-11-29 (blocks MR !358 component-tests).
<!-- SECTION:NOTES:END -->
