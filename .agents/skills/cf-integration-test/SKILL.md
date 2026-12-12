---
name: cf-integration-test
description: Select, extend, diagnose, and verify a Crystal Forge NixOS/Playwright integration scenario. Use for acceptance assertions, discriminating fixtures, denial and no-side-effect proofs, visual evidence, or a failed scenario owned by Access, Delivery, Assurance, or Upgrade.
---

# Maintain an integration scenario

## Select the owner

Follow [AGENTS.md](../../../AGENTS.md). Read the [integration contract](../../../docs/knowledge/testing/integration-test-contract.md#4-required-change-procedure), then use the [coverage map](../../../docs/knowledge/testing/integration-coverage-map.md) to find the smallest owning scenario and any deferred behavior IDs. Before changing an expectation, record the approved revision, consumers, owner and scenario, and a disposition for each assertion: retain, update, extend, add, or remove. If existing coverage already proves the behavior, cite the assertion and change nothing. Never derive an expected result from the implementation under test.

## Extend the scenario

1. **Registration.** Each scenario file calls `harness.mkScenario` (`lib/integration-test/harness.nix`), and the owner's `checks/integration-<owner>/default.nix` registers it in `scenarios`. A scenario concatenates Python fragments into one namespace in a deliberate state order; see `checks/integration-access/scenarios/lifecycle-local-bootstrap.nix`. Add a case to an existing fragment or a fragment to an existing scenario. Add a scenario only for a distinct unproved obligation.
2. **Cases and receipts.** Each `with case("name"):` block records one result (`lib/integration-test/driver.py`). Pass real records between cases with write-once `receipt(key, value)` in Python and `ctx.emit` in browser specs. Never share runtime state across scenario derivations.
3. **Discriminating data.** Follow [Step 4](../../../docs/knowledge/testing/integration-test-contract.md#step-4-prepare-deterministic-discriminating-data). Add only the variation that separates correct behavior from a plausible wrong implementation. Use two systems in different environments to prove scoping, an older and a newer record to prove ordering, or a value that the wrong code path cannot produce.
4. **Negative proof.** A denial is proven only by the status and error code plus no side effect. Follow `authz_probe` in `checks/integration-access/scenarios/fragments/authorization.py`: snapshot state, send the request with valid session and CSRF, assert the rejection, then assert the state is unchanged. Hidden resources must return the same 404 as missing ones. In the browser, also assert that the control is absent and remains absent after reload.
5. **Persistence and workflow.** Assert the outcome, not the request: reload and re-read through the API or SQL, follow navigation to its destination, and check every region that should refresh. An HTTP 200 or a toast is not proof.
6. **Concurrency.** When the change makes a check-then-write decision, prove the race in a database-backed Rust test with real transactions, as in `packages/default/crates/cf-server/tests/admin_source_grants.rs`. Use the scenario for the externally visible outcome.
7. **Regression discrimination.** For a regression fix, show that the assertion distinguishes the previous wrong result from the required one when practical. Use the previous implementation or one small controlled wrong-state probe. Do not build a mutation-testing system.

## Diagnose a failure

The gate prints each case's status and duration. On failure it also prints the scenario error and an `Artifacts:` path. A passing gate links the same run output as `evidence`. After a failure, read the printed path, or evaluate `nix eval --raw <scenario-attribute>.run.outPath` and inspect it only if it already exists. Never build `.run` to recover evidence: that can rerun the VM and replace the failed attempt. Read `result.json`, then `browser/<spec>/` (`console.log`, `failure.png`, `trace.zip`) and `journals/<node>/`. A package build failure produces no evidence. Classify the failure as product defect, fixture error, assertion error, environment or timeout, or farm transport error before changing anything. Never weaken an assertion to make it pass.

## Completion

Run the focused scenario gate on the farm during iteration, for example `nix build .#checks.x86_64-linux.integration-access.scenarios.lifecycle-local-bootstrap -L`, then the affected owners at the review revision. A `.run` artifact is evidence, not a gate. If registration changed, run the inventory predicate in the [verification runbook](../../../docs/agents/verification.md#final-inventory-verification). Report exact commands, outcomes, artifacts, and any blocked, skipped, or unverified obligations.
