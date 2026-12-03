---
id: TASK-550
title: Discovery runtime test asserts an undocumented 10-second warm-discovery bound
status: Review
assignee: []
created_date: '2026-12-01T01:53:40Z'
updated_date: '2026-12-01T04:19:08Z'
labels:
  - testing
dependencies: []
priority: high
type: bug
ordinal: 584000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
modules/nixos/crystal-forge/tests/discovery.py (TASK-484 fixture) asserted `warm < 10` seconds before its direct cache-reuse assertion (`requests == fetch_count`). MR !359 pipeline 3128206175, component-tests job 18460915941 on runner reckless: cold 74.229 s, warm 11.923 s, warm exit 0 with the correct names, then AssertionError on the timing line. The request-count assertion never ran. The same code at 4edf4c1c on reckless had warm 0.023 s.

Neither TASK-484 nor docs/knowledge/evaluation/bulk-evaluator-resource-planning.md specifies a warm-discovery time bound; the documented guarantee is that warm discovery succeeds without refetching. Found while verifying TASK-543 (MR !359).

## Evidence that cache reuse is correct
- The fixture endpoint sleeps 65 s before every authorized response and stalled-download-timeout is 120 s, so a refetch cannot complete in 11.9 s; the warm command succeeded with the correct names.
- Local reproduction with the CI package set and an instrumented copy that prints the counters (not committed): 2 idle runs, warm 0.071/0.072 s; 3 concurrent runs, warm 0.062-0.073 s; 3 concurrent runs under stress-ng CPU+VM+IO+HDD load, warm 0.331-0.891 s. In all 8 runs authorized/rejected/completed/unexpected were unchanged across warm discovery (2/2/2/0).

## Fix
Remove only the timing assertion. Retained: the warm result and exit assertions, the request-count assertion (now reached directly), the 300 s process deadline, elapsed-time reporting, and every other check (60 s historical timeout, cold success under 300 s with the 60 s lower bound, NAR-qualified identity, Basic-auth rejection, mismatched hash, lock integrity, policy evaluation without refetch, genuine evaluation error, incomplete lock, process-group cleanup, redaction).

## Related
TASK-484 (fixture origin), TASK-543 (MR !359, where it blocked).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 The undocumented warm-discovery wall-clock assertion is removed and no other assertion changes
- [x] #2 Cache reuse is shown correct with request counters under idle and loaded runs
- [x] #3 The MR !359 pipeline passes at its latest head
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Pipeline 3135506480 at e46bde9f: success (child 3135508192 success). component-tests discovery: historical 60.042 s timeout, cold 65.052 s, warm 0.022 s, request counters unchanged (asserted). Local runs of the committed discovery.sh: idle exit 0 (cold 65.112 s, warm 0.072 s); under stress-ng load exit 0 (cold 65.345 s, warm 1.023 s). docs-site-check first attempt (job 18511955847) failed with 'Disk quota exceeded' on runner reckless after the browser test passed; the owner expanded the Nix dataset and the retry (job 18512863572) passed.
<!-- SECTION:NOTES:END -->
