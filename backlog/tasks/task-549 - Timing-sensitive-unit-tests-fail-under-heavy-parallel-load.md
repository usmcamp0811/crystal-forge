---
id: TASK-549
title: Timing-sensitive unit tests fail under heavy parallel load
status: Backlog
assignee: []
created_date: '2026-11-29T05:34:44Z'
labels:
  - testing
dependencies: []
priority: low
type: bug
ordinal: 583000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
Found during TASK-543 stress runs (two concurrent copies of each library test binary, 25 rounds, on the build farm). Neither test involves ETXTBSY; both fail before and after TASK-543:
- cf-server handlers::api::builders::tests::niks3_probe_timeout_and_cancellation_reap_before_cleanup: 4/50 runs before, 6/50 after. The probe gets a 200 ms deadline and the test then reads files the fake script writes in its first lines; under load the script likely does not reach them within 200 ms (inferred from the code; failure output not retained).
- cf-builder builder::api_client::tests::completion_attempt_and_outer_deadlines_cover_stalled_response_bodies: 5/50 before, 2/50 after; deadline-based.
Neither has failed in a recorded CI run.

## Desired outcome
Make the assertions independent of wall-clock scheduling under load (for example, wait for the fixture's side effect before starting the timed step), without weakening what they prove.
<!-- SECTION:DESCRIPTION:END -->
