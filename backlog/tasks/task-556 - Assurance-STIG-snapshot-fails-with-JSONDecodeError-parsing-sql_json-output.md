---
id: TASK-556
title: Assurance STIG snapshot fails with JSONDecodeError parsing sql_json output
status: Backlog
assignee: []
created_date: '2026-12-10T01:54:48Z'
labels:
  - ci
  - integration-tests
dependencies: []
priority: medium
ordinal: 588000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
`integration-assurance/evidence-remediation-lifecycle` failed in case `stig-v1r2-browser-import-preserves-all-v1r1-version-records` with `json.decoder.JSONDecodeError: Expecting ',' delimiter: line 593 column 138 (char 430079)`. The error was raised by `json.loads` in `sql_json` (`lib/integration-test/driver.py`), called from `_stig_snapshot` (`checks/integration-assurance/scenarios/fragments/stig-import.py`) while it took the "before" snapshot. No product assertion ran in that case. The psql command itself succeeded (`must succeed ... psql ... -At -f -`, 0.08 s). The roughly 430 KB of stdout that the test driver returned was not valid JSON.

## Evidence
- MR !361 pipeline 3177426656, child pipeline 3177438298, job 18821515276 (runner "Reckless Runner"), commit 0a864edc. Earlier cases in the same scenario passed, including `stig-v1r1-browser-import-persists-exact-input-identities-and-provenance` (6.6 s).
- MR !361 changes only documentation, agent skills, and `packages/okf-knowledge`; it does not change the integration harness, the scenario, or product code.
- The job artifacts (`integration-evidence/.../evidence-remediation-lifecycle/`) do not keep the raw psql output, so the corrupt bytes cannot be inspected.

## Unknown cause
The available evidence cannot tell whether the output was corrupted in transport through the NixOS test driver's command channel (harness or execution environment) or whether something else produced invalid JSON. PostgreSQL `json_agg(to_jsonb(...))` output is valid JSON by construction, so a product defect is unlikely but not excluded.

## Desired outcome
- Determine the cause and fix it at the correct layer, without weakening the snapshot assertion.
- When `sql_json` cannot parse output, its error must keep enough diagnostic context (output size and the text around the failing offset, without secrets) to classify the failure from the job log or artifacts.

## Related
TASK-546 (driver `OSError: Bad file descriptor`), TASK-551 (retries can reuse a cached failed VM run).
<!-- SECTION:DESCRIPTION:END -->
