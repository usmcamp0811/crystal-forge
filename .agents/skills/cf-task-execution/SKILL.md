---
name: cf-task-execution
description: Prepare, resume, or hand off a Crystal Forge backlog implementation task. Use for sprint readiness, task locks, dedicated Git worktrees, branch bases, and lifecycle transitions.
---

# Execute an implementation task

## Preflight

1. Classify the request under [AGENTS.md](../../../AGENTS.md). Do not create a worktree, branch, or lock for read-only review or diagnosis. Use the [Backlog guide](../../../docs/agents/backlog-workflow.md) to find the explicit task or single clear match. Select highest priority only when asked to take the next task.
2. Read the acceptance criteria, non-goals, dependencies, risks, and verification plan. For new work, confirm sprint readiness, `To Do`, satisfied dependencies, and no active lock. For resumed work, confirm `In Progress` and verify the existing lock belongs to the task owner and matches the worktree. Report a conflicting lock or missing authorization before writing.
3. For new work, follow the [worktree guide](../../../docs/agents/worktrees.md) to discover the integration worktrees and verify that each is clean. Preserve existing changes. Verify the designated base (`dev` by default, or the predecessor for a stack), then create the dedicated task worktree. For either new or resumed work, verify its root, branch, base, and status.
4. Move new work to `In Progress` and add the lock before editing. Report the task, worktree, branch/base, intended scope, and verification plan. For browser-visible changes, load [`cf-implement-ui`](../cf-implement-ui/SKILL.md) before UI edits. Reuse the verified task preview when resuming rather than starting a second stack.

## Handoff

Record exact verification outcomes and scope limits. Once the required verification passes and an MR is open, link it in the task, update the lock, and move the task to `Review` under the Backlog guide. Do not merge without explicit user authorization. After merge, clean up the task-owned preview and worktree before moving to `Done`. Never report a push or open MR as completion.
