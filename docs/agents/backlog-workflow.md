# Backlog Workflow for Agents

## Tool selection

Use this order:

1. Read `backlog://workflow/overview` when MCP resources are supported.
2. Otherwise call the Backlog workflow-overview tool.
3. Otherwise enter the repository environment with `nix develop` and use the pinned `backlog` CLI.
4. If none is available, report the blocker rather than editing backlog files by hand without understanding their format.

Search before creating a task to prevent duplicates.

## Task quality

A lightweight task created for a newly discovered issue must contain at least:

- Problem
- Desired outcome
- Status: `Backlog`

A task is sprint-ready only when it contains:

- Clear problem statement
- Goal
- Explicit non-goals
- Objective acceptance criteria
- Architectural constraints
- Verification plan
- Impact areas
- Risk level
- Dependencies

Do not implement a task lacking sprint-ready information. Ask the user to clarify missing decisions that materially affect the implementation.

## Selecting work

Selection order is contextual:

1. Use the task explicitly named by the user.
2. If no identifier was named, use the single existing task that clearly matches the request.
3. If asked to take the next task, choose the highest-priority eligible and unlocked task in `To Do`.
4. If no task matches, create a `Backlog` task. Do not promote it unless a human explicitly selects it.

Never replace the user's requested task with an unrelated higher-priority item.

## Locks

Before implementation, add a note in this form:

```text
LOCK: <agent-name-or-id> on <hostname> in <absolute-worktree-path>
```

If a different active lock exists, do not modify the task or its implementation. Report the lock and ask how to proceed.

Stale locks should be removed only after verifying that the referenced worktree or agent is no longer active, or with explicit maintainer direction.

## Status transitions

### Starting

Requirements:

- Task is `To Do`.
- Task is sprint-ready.
- Dependencies are satisfied.
- No active lock exists.
- Dedicated worktree has been created.

Then move the task to `In Progress` and add the lock before editing application files.

### Draft MR for CI

Some required evidence, including the [database-test selections](verification.md#database-test-selections), runs only in merge-request CI. After implementation and farm verification, open a Draft MR to run exact-head CI. Record the Draft MR link in the task notes. The task stays `In Progress` and keeps its lock. A Draft MR does not declare review readiness. Fix CI failures on the task branch and recheck at the new head.

### Review

Move the task to `Review` only after:

- Implementation is complete.
- Required verification passed, including exact-head CI results.
- The MR is marked ready (no longer Draft).
- The MR link or identifier is in the task notes.
- During this phase a human will review the code and deploy it to a dev/test server. You must never edit existing migrations during review.

### Changes requested during review

When a maintainer requests changes on a task in `Review`:

1. Verify the existing lock and worktree before editing. If the lock was released or marked awaiting review, restore it to `LOCK: <agent-name-or-id> on <hostname> in <absolute-worktree-path>`. If another agent holds an active lock, stop and report it.
2. Move the task back to `In Progress` and mark the MR as Draft. Add a task note that names the review findings being addressed.
3. Treat all verification evidence from the reviewed head as invalid for the changed scope. Fix schema problems with a new migration; never edit a migration already on the branch.
4. Push the fixes and rerun the affected farm checks and exact-head CI at the new head.
5. When every required result passes at the new head, record how each finding was resolved or why it does not apply, mark the MR ready, update the lock, and move the task back to `Review`.

To resume a task already in `Review` without new findings, verify the lock, worktree, and MR head, and change nothing. Do not move the task out of `Review` only because an agent session restarted.

### Completion

Move the task to `Done` only after:

- The MR is merged into its designated integration branch.
- Required follow-up tasks have been created.
- The task worktree has been removed.

If cleanup fails, record the failure and do not claim the full lifecycle is complete.

## Backlog maintenance mode

For planning, grooming, splitting, deduplication, or task documentation, agents may modify backlog-related files without an implementation worktree.

Allowed scope is limited to the repository's backlog data, templates, and workflow documentation. Before committing, run:

```bash
git status --porcelain
```

Every changed path must be backlog-related. If application, Nix, CI, database, or UI files appear, stop and separate that work into the normal implementation workflow.
