---
name: cf-task-execution
description: Prepare, resume, recover, or hand off a Crystal Forge backlog implementation task. Use for sprint readiness, task locks, dedicated Git worktrees, stale bases, interrupted work, MR review findings, and lifecycle transitions.
---

# Execute an implementation task

## Preflight

1. Classify the request under [AGENTS.md](../../../AGENTS.md). Do not create a worktree, branch, or lock for read-only review or diagnosis. Use the [Backlog guide](../../../docs/agents/backlog-workflow.md) to find the explicit task or single clear match. Select the highest priority only when asked to take the next task.
2. Read the acceptance criteria, non-goals, dependencies, risks, and verification plan. For new work, confirm sprint readiness, `To Do`, satisfied dependencies, and no active lock. For resumed work, confirm `In Progress` and that the existing lock belongs to the task owner and matches the worktree. Report a conflicting lock or missing authorization before writing.
3. For new work, follow the [worktree guide](../../../docs/agents/worktrees.md): discover the integration worktrees and verify that each is clean. Fetch the designated base (`dev`, or the predecessor for a stack), then create the dedicated task worktree from it. For new or resumed work, verify the root, branch, base, and status.
4. Move new work to `In Progress` and add the lock before editing. Report the task, worktree, branch and base, intended scope, and verification plan.
5. Load the skills the work needs: [`cf-add-api-endpoint`](../cf-add-api-endpoint/SKILL.md) for server contracts, [`cf-implement-ui`](../cf-implement-ui/SKILL.md) for browser-visible changes (before UI edits), and [`cf-integration-test`](../cf-integration-test/SKILL.md) for acceptance coverage. Reuse a verified task preview when resuming.

## Resume interrupted work

Read the task notes, lock, and worktree status before changing anything. Treat uncommitted changes as task work only if they match the task notes; otherwise report them. Check which verification already ran and at which commit; evidence from an older commit does not cover new changes. Verify that any recorded preview session is still running and current, or report that it is unavailable. Do not reset, stash, or discard work to get a clean start.

## Detect a stale base

Fetch the base and compare `git merge-base HEAD origin/<base>` with `origin/<base>`. If the base moved, check for conflicts, new migrations with colliding numbers, and changes to the contracts this task touches. Rebase only in the task worktree, never in an integration worktree, following the [worktree guide](../../../docs/agents/worktrees.md). Push a rewritten branch only with authorization and a pinned `--force-with-lease`. Rerun affected verification afterward. Stop and ask about a migration collision.

## Respond to review findings

If the task is in `Review`, first follow [changes requested during review](../../../docs/agents/backlog-workflow.md#changes-requested-during-review): verify or restore the lock, move the task to `In Progress`, and mark the MR Draft. Evidence from the reviewed head no longer counts for the changed scope; return through the Draft MR, CI verification, and Review steps below. Address each finding or record why it does not apply; do not silently skip one. Fix a schema problem with a new migration, never by editing a committed one. Rerun every check whose evidence the change invalidates. In a stack, fix the lowest affected slice, then rebase each dependent slice in order under the [stacked MR rules](../../../docs/agents/worktrees.md#stacked-merge-requests). Record findings outside the slice as Backlog tasks.

## Handoff

1. **Farm verification.** While the task is `In Progress`, pass the affected farm builds and focused integration gates. Record exact commands and outcomes.
2. **Draft MR.** Push the branch and open a Draft MR to run exact-head CI: integration owners, the applicable [database-test selections](../../../docs/agents/verification.md#database-test-selections), and component jobs. Record the link in the task. The task stays `In Progress`; a Draft MR is not a readiness claim.
3. **CI verification.** Fix failures on the task branch and recheck at each new head. Evidence from an earlier head does not count.
4. **Review.** When every required result passes at the head, mark the MR ready, update the lock, and move the task to `Review` under the [Backlog guide](../../../docs/agents/backlog-workflow.md#review).

Do not merge without explicit user authorization. After merge, stop the task-owned preview, remove the worktree, and move the task to `Done`. Never report a push or an open MR as completion.
