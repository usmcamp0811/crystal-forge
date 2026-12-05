---
id: TASK-526.1
title: Preserve agent-access specification and additive design export
status: In Progress
assignee: []
created_date: '2026-11-16'
labels: [security, specification, design, okf]
parent_task_id: TASK-526
dependencies: []
references:
  - TASK-526
  - docs/knowledge/security/agent-access-tokens-mcp-remediation-context.md
  - /home/mcamp/code/crystal-forge/crystal-forge.html
priority: high
---

## Description
<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

CF-AGENT-ACCESS-001 v1.1 needs a canonical OKF record. The supplied standalone HTML export contains design material that must be integrated into the existing `docs/design/CrystalForge` example without deleting or replacing legacy design functionality.

## Goal

Preserve the complete v1.1 specification at `docs/knowledge/security/agent-access-tokens-mcp-remediation-context.md`, with truthful OKF metadata, source provenance, security index links, and requirement/test traceability. Integrate the supplied local export additively and document which design surfaces it contributes. The specification controls security behavior when a mockup differs.

## Non-goals

Implementing production token APIs, MCP, OIDC, migrations, or Web UI; replacing the existing design tree or bundling over legacy screens; claiming the design proves implemented authorization.

## Architectural constraints

Follow existing OKF schema/index patterns and Mermaid rules. Preserve source wording and all normative requirements, exact four MCP tool contracts, numerical bounds, and M0-M5 criteria. Identify proposed versus current behavior. Use `/home/mcamp/code/crystal-forge/crystal-forge.html` as the supplied export source and retain its provenance. Inventory existing JSX, components, screens, fixtures, navigation, and interactions before integration. Add relevant exported surfaces to the working example rather than replacing the design tree with the standalone bundle. Keep legacy routes and behavior reachable.

## Verification plan

1. Compare the complete v1.1 source with the OKF concept section by section; record source location and any deliberate formatting-only transformations.
2. Run `nix build .#okf-knowledge -L` and inspect the generated concept/index links.
3. Record a before/after legacy design interaction inventory. Exercise new owner, admin oversight, and inspector flows and every impacted legacy flow in the task-owned live preview; record design comparisons and browser errors.
4. Map each v1.1 requirement to acceptance tests or an explicitly tracked later milestone; do not check implementation tests as passed for design-only work.

## Impact, risk, and dependencies

- Impact: the canonical security concept, security indexes/cross-links, and `docs/design/CrystalForge` example assets and interactions.
- Risk: medium; lost specification detail, misleading implementation status, or regression from replacing a bundled design.
- Dependencies: parent TASK-526 provides the delivery scope; local export is available and has been inspected as an HTML bundle. No dependency on M0 implementation.
- Source: user-provided CF-AGENT-ACCESS-001 v1.1 message dated 2026-11-16, available in the main agent's conversation. The earlier missing-source claim resulted from incomplete delegation context and is incorrect. Use that complete message for preservation and comparison; do not reconstruct the specification from this backlog summary. There is no missing-source blocker.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 The complete user-provided v1.1 source message dated 2026-11-16 is preserved at the authoritative path with its identifier/version/provenance, exact tool contracts and bounds, M0-M5 requirements, truthful OKF metadata, and navigable index links.
- [ ] #2 A requirement comparison demonstrates that no normative source requirement was omitted or weakened; security authority is explicitly the spec path, while the local export is identified as a design reference.
- [ ] #3 Supplied export functionality is integrated additively under docs/design/CrystalForge; the recorded legacy screen/navigation/interaction inventory still works, with no deletion or replacement of legacy functionality.
- [ ] #4 Owner self-service for Operator/Viewer/Admin, separate admin oversight, and authorization inspector design flows reflect v1.1 and are covered by recorded browser/design comparisons.
- [ ] #5 OKF validation passes, affected design interactions are exercised, and requirement-to-milestone/acceptance-test traceability is recorded. Failed verification prevents completion.
<!-- AC:END -->

## Implementation Notes
<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode on vm-agent in /home/mcamp/code/crystal-forge/TASK-526.1-agent-access-design

Activated on 2026-11-16 by explicit user direction. Dedicated worktree verified clean before backlog mirroring; branch `TASK-526.1-agent-access-design`, base `dev` at `bd8d068dc287d222baeea9c7336363a03da55371`. Scope: preserve the supplied specification in OKF and integrate the supplied design export additively. Verification: source comparison, `nix build .#okf-knowledge -L`, and affected design/legacy interaction checks described above. Browser-visible implementation requires the task-owned live preview before UI edits. This activation changes backlog records only; implementation and acceptance verification have not run.
<!-- SECTION:NOTES:END -->
