---
id: TASK-551
title: Integration scenario retries reuse a cached failed VM run instead of rerunning
status: In Progress
assignee: []
created_date: '2026-12-02T02:39:30Z'
updated_date: '2026-12-02T02:44:27Z'
labels:
  - ci
dependencies: []
priority: high
type: bug
ordinal: 585000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
A scenario's VM run derivation succeeds even when the scenario fails (it records status=failed for evidence), so its output is a valid store path. The building runner keeps it, and the runner hosts' niks3-auto-upload publishes it to Niks3. Every retry with the same inputs substitutes or reuses it and fails in seconds without running the VM. MR !359 pipeline 3135838484: delivery-lifecycle failed on reckless (job 18514169452, 3800 s); the retry on sledge (job 18552573870) substituted /nix/store/rh753jvzblj3k30q1rhvvwlkjcgzdsjg-vm-test-run-cf-it-delivery-delivery-lifecycle-run from Niks3 and failed in 33 s. Per-scenario retry (a TASK-542.1 CI requirement) therefore cannot work for a flaky failure.

## Desired outcome
A retry reruns the scenario: mark the run derivation allowSubstitutes = false (its hash already changes per commit through meta.sourceRevision, so passes are not lost), and have packages/ci/integration-owner-build.sh remove a locally cached run whose result.json status is not passed before building the gate. The original attempt's evidence stays in its job artifacts.
<!-- SECTION:DESCRIPTION:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-551-scenario-retry-reruns. Selected by the owner 2026-12-02.
<!-- SECTION:NOTES:END -->
