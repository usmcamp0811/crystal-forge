---
id: TASK-562
title: Agent generates its own key pair on first start, like API builders
status: In Progress
assignee: []
created_date: '2026-12-21T21:43:29Z'
updated_date: '2026-12-21T22:10:48Z'
labels: []
dependencies: []
priority: high
type: enhancement
ordinal: 594000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem
A managed system needs a private key that an operator generates in the Register system form and copies to the host. API builders instead generate their own key on first start and print the public key for registration, which needs no secret transfer.

## Goal
When services.crystal-forge.client.private_key is unset, the agent setup generates /var/lib/crystal-forge-agent/agent.key (and agent.pub) with cf-keygen on first start and prints the public key in the journal. The agent logs its public key at every start. The operator registers that public key in Crystal Forge; the agent is recognized on its next report.

## Non-goals
- No Web UI or server change (Register system already accepts a pasted public key).
- No change for hosts that set client.private_key.
- No change to the FMF (dotfiles) module; it still provides a Vault key (follow-up).

## Architectural constraints
Reuse cf-keygen and the builder key setup pattern in modules/nixos/crystal-forge/default.nix. The private key never leaves the host and is created with umask 077.

## Impact areas
NixOS module (client options, agent preStart), cf-agent startup logging, onboarding steps 5 and 6.

## Risk
Low to medium: changes agent startup on hosts that omit private_key (previously an evaluation error).

## Dependencies
None.

## Verification plan
Farm build of cf-agent and its unit tests; module evaluation; integration-delivery (existing explicit-key agent path).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 With client.private_key unset, the first agent start creates agent.key (mode 0600) and agent.pub and prints the public key in the journal
- [x] #2 A restart does not replace an existing key
- [x] #3 The agent logs its base64 public key at each start
- [x] #4 Setting client.private_key keeps the current behavior
- [x] #5 Onboarding docs describe registering the self-generated key
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User authorized (2026-12-21) delivering this on MR !362; agent logs its public key every start.

Implemented in d79a44ea (module preStart + cf-agent startup log), docs follow-up commit (module configuration example, troubleshooting).
Verification:
- Module evaluation (scratch eval of nixosModules.crystal-forge): private_key unset -> preStart runs cf-keygen for /var/lib/crystal-forge-agent/agent.key, no assertion fails; private_key set -> no keygen step.
- Key snippet run locally with the real cf-keygen: agent.key 0600, agent.pub 0644, second run keeps the key.
- Live: user deployed ata-hq-nuc-1 and ata-hq-strix (private_key = null via fmf 2358d7b3e); agents generated keys, logged them, were registered and checked in (user report 2026-12-21).
- rustfmt --check agent.rs PASS (store rustfmt 1.99.1).
- NOT confirmed at handoff: farm build of .#agent with the new unit test (was still running); no integration scenario covers the generated-key path (existing ones set private_key). MR CI pending.
Follow-ups: FMF default still uses a provided private.key; hosts opt in with client.private_key = null.
<!-- SECTION:NOTES:END -->
