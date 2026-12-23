---
id: TASK-568
title: 'cf-maintain-agent-guidance: replace ''opencode debug skill'' discovery check'
status: Backlog
assignee: []
created_date: '2026-12-23T17:48:50Z'
labels: []
dependencies: []
ordinal: 600000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
The Completion section of .agents/skills/cf-maintain-agent-guidance/SKILL.md requires 'opencode debug skill' from the task worktree. The installed OpenCode CLI (2026-12-23) has no such subcommand: 'opencode debug' offers only agents, config, heap-dump and paths, and 'opencode debug skill' exits 1 with 'Unknown subcommand'. Found while validating the TASK-534.10.2 live-preview guidance change. Proposed fix: name a discovery check that exists in the current CLI (for example 'opencode debug config' or 'opencode debug agents', after confirming which one lists skills) or remove the step if none does.
<!-- SECTION:DESCRIPTION:END -->
