---
name: cf-implement-ui
description: Implement Crystal Forge Dioxus/WASM views, drawers, routes, and reusable components. Use for browser-visible changes that require a live preview, approved design comparison, and owning integration evidence.
---

# Implement a Web UI change

1. Follow [AGENTS.md](../../../AGENTS.md). Read the approved design revision, including imported components and styles, the affected [UI concepts](../../../docs/knowledge/ui/index.md), and the data contract. Identify the controls, states, permissions, and viewports in scope. Read the integration contract and load [`cf-integration-test`](../cf-integration-test/SKILL.md) to find the owning scenario.
2. Before browser-visible edits, follow the [live-preview runbook](../../../docs/agents/live-preview.md). Verify the worktree, preview process, and task-owned database. Send the verified URL when usable. If blocked, report the exact blocker instead of implementing the entire UI without a preview.
3. Implement against existing [navigation and shared patterns](../../../docs/knowledge/ui/frontend-navigation-and-shared-patterns.md) and [coding standards](../../../docs/knowledge/ui/web-ui-coding-standards.md). For a new view, register its module, route, and page title; update desktop and mobile navigation only where the approved design calls for an entry. Use the API client for server calls and keep client DTOs aligned with the server contract. Keep nontrivial state transitions or data mapping outside view markup and test state transitions independently when practical.
4. Reuse existing components and theme tokens. When adding or extracting a reusable component, pass data through props, add deterministic fixtures in `showcase/fixtures.rs`, and demonstrate applicable states in `views/style_guide.rs`. Add a responsive demo when layout changes by viewport. Follow the [component isolation and review requirements](../../../docs/knowledge/ui/component-contribution-and-review-workflow.md).
5. Compare the affected region with the approved design using equivalent data, permissions, theme, and viewport. Exercise loading, empty, error, unauthorized, stale data, and long-content states when applicable. Check keyboard operation and visible focus. Refresh the preview after coherent edits, restart its backend after backend changes, and confirm the browser is showing the new build.

## Handoff

Obtain owning integration evidence and the required MR images. A working preview does not prove that the owning check passed. Report the preview URL, review path, session, data mode, backend freshness, and exact visual or verification gaps. Leave the task-owned preview available under [AGENTS.md](../../../AGENTS.md).
