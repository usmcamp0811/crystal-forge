---
id: TASK-552
title: Server silently uses default configuration when its config file cannot be read
status: Backlog
assignee: []
created_date: '2026-12-02T02:39:48Z'
labels:
  - server
dependencies: []
priority: high
type: bug
ordinal: 586000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
cf-config CrystalForgeConfig::load() reads CRYSTAL_FORGE_CONFIG with config::File::with_name(..).required(false). A missing, unreadable or empty file therefore yields default settings instead of an error. The server reloads the config before each commit evaluation (server/mod.rs post-claim path).

Observed in MR !359 pipeline 3135838484, integration-delivery/delivery-lifecycle job 18514169452 (runner reckless): the controller VM booted slowly (51 s vs 21 s), server/hardening/config-inspector failed their first starts, and at the first commit evaluation the server failed with 'evaluator capacity is below reserve', which is only reachable when eval_max_memory_mb is None, although the scenario configures eval_max_memory_mb = 1024. Passing runs of the same build log evaluator_resource_plan mode="fixed". The exact reason the file was not read at that moment is not established. Note also that three units (server, hardening, config-inspector) rewrite /var/lib/crystal-forge/config.toml non-atomically with cp in preStart.

## Desired outcome
A configured server never silently falls back to defaults: fail with a clear error when the configured file is missing or unreadable, and write the generated config atomically (temp file + rename) or from one unit only.
<!-- SECTION:DESCRIPTION:END -->
