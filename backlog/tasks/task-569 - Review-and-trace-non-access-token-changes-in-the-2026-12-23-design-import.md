---
id: TASK-569
title: Review and trace non-access-token changes in the 2026-12-23 design import
status: Backlog
assignee: []
created_date: '2026-12-24T00:35:54Z'
labels: []
dependencies: []
ordinal: 601000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Commit 898365bf (TASK-534.10.2, MR !364) imported the owner's 2026-12-23 Claude design export into docs/design/CrystalForge/crystal-forge.html. Besides the Access Tokens REST audience that TASK-534.10.2 implements, the export changes scanning pages and dialogs that no task covers (maintainer review of !364, finding P2.3).

Deliver:
- A diff review of the non-access-token regions of crystal-forge.html between the previous canonical file and 898365bf, listing each changed component.
- For each change: the approved requirement or design decision it reflects, or a Backlog task that implements it, or a record that it is a design-only change with no implementation impact.
- No Web UI implementation in this task.

Source export sha256 is recorded on TASK-534.10.2.
<!-- SECTION:DESCRIPTION:END -->
