---
id: TASK-564
title: Dev shell lacks cargo fmt although verification.md requires it
status: Backlog
assignee: []
created_date: '2026-12-22T16:44:31Z'
labels:
  - agent-guidance
  - tooling
dependencies: []
priority: low
type: bug
ordinal: 595000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

docs/agents/verification.md (Rust formatting row and the example block) tells agents to run `nix develop -c cargo fmt --manifest-path packages/default/Cargo.toml -- --check`. On 2026-12-22 the default dev shell answered `error: no such command: fmt`; rustfmt is not in the shell. The documented formatting gate therefore cannot run.

Workaround used in TASK-534.10.1: `nix shell --inputs-from . nixpkgs#rustfmt -c rustfmt --edition 2024 <changed files>`, then reverting hunks in unrelated code, because rustfmt 1.9.0 from nixpkgs reformats some existing code differently.

## Desired outcome

The dev shell provides the rustfmt that CI uses, or verification.md documents the supported formatting command.
<!-- SECTION:DESCRIPTION:END -->
