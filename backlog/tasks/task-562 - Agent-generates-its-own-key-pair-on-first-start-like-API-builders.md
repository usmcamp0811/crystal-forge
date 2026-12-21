---
id: TASK-562
title: Agent generates its own key pair on first start, like API builders
status: In Progress
assignee: []
created_date: '2026-12-21T21:43:29Z'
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
- [ ] #1 With client.private_key unset, the first agent start creates agent.key (mode 0600) and agent.pub and prints the public key in the journal
- [ ] #2 A restart does not replace an existing key
- [ ] #3 The agent logs its base64 public key at each start
- [ ] #4 Setting client.private_key keeps the current behavior
- [ ] #5 Onboarding docs describe registering the self-generated key
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
LOCK: OpenCode (claude-opus-5-5) on vm-agent in /home/mcamp/code/crystal-forge/TASK-558-entra-email-verified
User authorized (2026-12-21) delivering this on MR !362 (branch TASK-558-entra-email-verified); agent logs its public key every start; FMF module unchanged for now.
<!-- SECTION:NOTES:END -->
