---
type: Operator Guide
title: "Onboarding troubleshooting"
description: "Troubleshooting guide for first-time setup: coach panel not appearing, steps not completing, agent not connecting, builder not activating, and common configuration mistakes."
tags:
  - crystal-forge
  - onboarding
  - troubleshooting
  - agent
  - builder
implementation_status: partial
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-04T21:00:00-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/onboarding-guide.md at commit 3b23d36f"
    title: "Crystal Forge Onboarding Guide"
---

# Troubleshooting

## Coach Panel Not Appearing

**Symptom**: After signing in, the coach panel does not show.

**Possible causes:**
- The coach was previously dismissed in this browser
- You are not authenticated
- Browser localStorage is disabled

**Solutions:**
1. Verify you are signed in.
2. Use **Guide** in the top bar to reopen the coach. The Guide is available to
   every authenticated role.
3. To reset this browser's coach presentation state, clear
   `localStorage.removeItem('cf.coach.ui.v2')` in the browser developer console.
4. Refresh the page

## Steps Not Marking Complete

**Symptom**: You created an environment/flake/builder/cache/system, but the coach step is still showing as incomplete.

**Possible causes:**
- The backend hasn't refreshed progress yet (the coach polls every 8 seconds)
- The entity was created but doesn't meet completion criteria (e.g., cache not assigned to any environment)

**Solutions:**
1. Wait 10 seconds and check again (the coach auto-refreshes)
2. Click the **Refresh** button in the coach panel footer
3. Verify the entity was created successfully (check the relevant page: Environments, Flakes, etc.)
4. For the cache step: ensure at least one cache destination exists (even global/unassigned counts)

## Agent Not Connecting

First check `management_mode` and registry activity. Only active managed
registrations authenticate as agents. External/reference registrations are
keyless; missing direct heartbeat is expected and must not be diagnosed as a
guest outage. Parent reports are a separate pull-based observation path. See
[management modes and upgrade troubleshooting](../concepts/management-modes-and-configuration-assurance.md).

**Symptom**: You enabled the agent on a target system, but it's not showing as connected in the web UI.

**Possible causes:**
- Agent service isn't running
- Network connectivity issue (firewall, wrong server host/port)
- Private key mismatch (public key in Crystal Forge doesn't match private key on system)
- Ed25519 signature verification failed

**Solutions:**

1. **Verify the agent service is running:**
   ```bash
   sudo systemctl status crystal-forge-agent
   ```
   If not running, check logs:
   ```bash
   sudo journalctl -u crystal-forge-agent -n 50
   ```

2. **Check network connectivity:**
   ```bash
   curl http://crystal-forge.example.com:3000/status
   ```
   If this fails, check firewall rules and DNS.

3. **Verify key pair match:**
   - Public key in Crystal Forge web UI (Systems page)
   - The key the agent uses. With `client.private_key` unset this is the self-generated
     `/var/lib/crystal-forge-agent/agent.key`; otherwise it is the configured path.
   - Compare the registered key with the one the agent logs at every start:
     `sudo journalctl -u crystal-forge-agent | grep 'Agent public key'`.
     If they differ, register the logged key with **Update Key**.

4. **Check server logs for signature verification errors:**
   ```bash
   sudo journalctl -u crystal-forge-server -f
   ```
   Look for Ed25519 signature failures.

## Builder Not Activating

For an agentless external/reference build, builders claim the job only when
its saved artifact-admission result passed and an active external/reference
registration still matches the exact flake and configuration. A queued
agentless job without that evidence stays queued by design. Do not enable an
agent or fabricate credentials to force a build.

**Symptom**: You created a builder in the web UI and configured the NixOS module, but builds aren't running.

**Possible causes:**
- Builder service isn't running
- Private key mismatch
- Resource limits too restrictive (builder can't claim any work)

**Solutions:**

1. **Verify builder service:**
   ```bash
   sudo systemctl status crystal-forge-builder
   ```

2. **Check builder logs:**
   ```bash
   sudo journalctl -u crystal-forge-builder -f
   ```

3. **Verify resource configuration matches:**
   - Web UI: max_concurrent_derivations, max CPU, max memory
   - NixOS config: should match or be compatible

4. **Check for work in the build queue:**
   - Go to **Builds** in the web UI
   - If the queue is empty, trigger an evaluation from **Flakes**

## Common Configuration Mistakes

**Private key file permissions:**

If the agent or builder can't read the private key:

```bash
sudo chown crystal-forge:crystal-forge /var/lib/crystal-forge/*.key
sudo chmod 600 /var/lib/crystal-forge/*.key
```

**Wrong server host/port in agent config:**

Verify the agent can reach the server:

```bash
curl http://<server_host>:<server_port>/status
```

**Flake repository not accessible:**

Verify the Crystal Forge server has SSH/HTTPS access to the Git repository:

```bash
# On the Crystal Forge server
sudo -u crystal-forge git clone <repo_url>
```

If this fails, check SSH keys (for SSH URLs) or network access (for HTTPS).

**A deployment target is not delivered (policy gate):**

If an environment has **gate policies** or **required compliance bundles**, the server evaluates them before it delivers a deployment target to an agent. An **enforced** assignment that fails blocks the target. A **report-only** assignment never blocks. A policy that is merely assigned does not block anything. Check:

- The environment's gate policies and bundle assignments (Environments page)
- The assignment mode (`enforce` or `report_only`) and the recorded assessment for the system
- The system's flake configuration (does it satisfy the policy, for example by enabling the required STIG modules?)

See [Compliance assignments, overlays, and report-only enforcement](../compliance/assignments-and-report-only-enforcement.md) and [Composite policy enforcement](../deployment/composite-policy-enforcement.md).

## Related concepts

- [Onboarding guide: first-time server setup prerequisites](onboarding-first-time-setup-prerequisites.md)
- [Guided setup coach, POA&M dashboard notes, and security workflows track](../ui/guided-setup-coach.md)
- [Step 6: Deploy Agent](onboarding-step-6-agent-deployment.md)
