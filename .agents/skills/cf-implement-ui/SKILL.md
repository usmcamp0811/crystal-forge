---
name: cf-implement-ui
description: Implement Crystal Forge Dioxus/WASM views, drawers, routes, and reusable components. Use for browser-visible changes that need a live preview, a design completeness inventory, async state handling, and owning integration evidence.
---

# Implement a Web UI change

## Before editing

Follow [AGENTS.md](../../../AGENTS.md). Read the approved design revision, the affected [UI concepts](../../../docs/knowledge/ui/index.md), and the data contract. Read [UI patterns](references/ui-patterns.md) and build its design completeness inventory for every affected region. Load [`cf-integration-test`](../cf-integration-test/SKILL.md) to find the owning scenario. Then follow the [live-preview runbook](../../../docs/agents/live-preview.md): verify the worktree, preview process, and task-owned database, and send the verified URL before UI edits. If you cannot run the preview yourself, use the runbook's [user-run preview procedure](../../../docs/agents/live-preview.md#preview-run-by-the-user-on-another-host) and verify ownership from the user's output. If startup is blocked, report the exact blocker.

## Procedure

1. **Structure.** Follow existing [navigation and shared patterns](../../../docs/knowledge/ui/frontend-navigation-and-shared-patterns.md) and [coding standards](../../../docs/knowledge/ui/web-ui-coding-standards.md). For a new view, register its module, route, and page title, and add desktop and mobile navigation only where the design shows an entry. Implement inventory entries in design order.
2. **Data.** Call the API through the client and the domain adapter. Keep client DTOs aligned with the server. Put mapping and nontrivial state transitions in pure functions with unit tests.
3. **Async state.** Guard every request whose result can arrive after the selection, filter, or route changes. Key drawers and detail panels on their selection. After a mutation, refresh every region that displays the changed data. Keep selection and filters in the URL when the design makes them navigable.
4. **States.** Render loading, empty, error, unauthorized, stale, partial, and long-content states when they apply. An unavailable or failed state must not look empty or clean.
5. **Components.** Reuse components and theme tokens. For a new or extracted reusable component, use props, deterministic fixtures in `showcase/fixtures.rs`, state demos in `views/style_guide.rs`, and a responsive demo when layout changes by viewport. Follow the [component review requirements](../../../docs/knowledge/ui/component-contribution-and-review-workflow.md).
6. **Iterate in the preview.** After each coherent change, check the affected route with representative data, equivalent permissions, theme, and viewport. Check keyboard operation and visible focus. Restart the task backend after backend changes, and confirm the browser received the new build.

## Completion

Recheck the inventory against the running preview: no entry may be unmarked. Exercise each complete user workflow: navigate in, select, mutate, observe the refreshed list and drawer, reload, use back and forward, and recover from an error. Build `.#web-ui` on the farm. Obtain owning integration evidence and the required MR images; a working preview is not a passing check. Report the preview URL, review path, session, data mode, backend freshness, missing or different inventory entries, and verification gaps. Leave the preview available under `AGENTS.md`.
