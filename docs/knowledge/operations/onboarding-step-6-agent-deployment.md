---
type: Operator Guide
title: "Step 6: Deploy Agent"
description: "Walks through deploying the Crystal Forge agent on a managed NixOS system: module configuration, key placement, verification commands, expected behavior after connection, and the administrator acknowledgement that completes the step."
tags:
  - crystal-forge
  - onboarding
  - agent
  - nixos-module
  - heartbeat
implementation_status: implemented
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-04T21:00:00-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/onboarding-guide.md at commit 3b23d36f"
    title: "Crystal Forge Onboarding Guide"
---

# Step 6: Deploy Agent

The **Crystal Forge Agent** runs on each managed NixOS system as `root`. It
reports system state, receives deployment targets, and activates them. Without
the agent, Crystal Forge cannot directly observe managed runtime state or deploy
to that machine. External/reference configuration assurance needs no agent;
skip this enrollment step for those modes. An external guest can have separate
parent-reported unit evidence, which is not guest health or attestation. See
[management modes](../concepts/management-modes-and-configuration-assurance.md).

## Before you start

You need a registered system, or you register it after the agent starts. The agent
authenticates with an Ed25519 key pair. By default the agent makes its own key pair
on first start, the same way an API builder does, so no private key leaves the host.

1. **Enable the Crystal Forge agent module** in the system's NixOS configuration.
2. **Apply the configuration** on the target system (`nixos-rebuild switch`).
3. **Copy the agent's public key** from the target system and register it in Crystal Forge.

## Enabling the Agent in NixOS Config

On the **target system** (the NixOS host you want to manage), add this to its configuration:

```nix
{
  services.crystal-forge.client = {
    enable = true;

    # Crystal Forge server connection
    server_host = "crystal-forge.example.com";
    server_port = 3000;

    # private_key is optional. When it is unset, the agent setup creates
    # /var/lib/crystal-forge-agent/agent.key and agent.pub on first start.
  };
}
```

To use a key that you generated elsewhere (for example with **Generate Key Pair** in
the Register system form, or from a secrets manager), set `private_key` to a string
path outside the Nix store. The agent runs as `root`, so `root` must own the file:

```bash
# On the target system (for example, web-server-1)
sudo install -d -m 0700 -o root -g root /var/lib/crystal-forge
# The shell below runs as root with umask 077, so the file is never group- or world-readable.
sudo sh -c 'umask 077 && cat > /var/lib/crystal-forge/host.key'
# Paste the private key, press Enter, then press Ctrl-D.
sudo chown root:root /var/lib/crystal-forge/host.key
```

Do not put the key on a command line with `echo`. The shell would keep the key in its history.

## Register the Agent's Public Key

After the first start, get the public key on the target system:

```bash
sudo cat /var/lib/crystal-forge-agent/agent.pub
# The agent also logs it at every start:
sudo journalctl -u crystal-forge-agent | grep 'Agent public key'
```

In the web UI, register the system (Step 5) with this public key, or use **Update Key**
on an existing system. Paste the base64 key unchanged. The agent is recognized on its
next report; you do not need to redeploy. The setup never replaces an existing
`agent.key`. If you delete it, the next start makes a new key pair that you must register again.

## Apply and Rebuild the Target System

On the target system:

```bash
sudo nixos-rebuild switch
```

This will:
- Install the Crystal Forge agent service
- Start the agent
- Connect to the Crystal Forge server
- Begin sending telemetry (system fingerprints, heartbeats)

## Verify the Agent is Running

On the target system:

```bash
sudo systemctl status crystal-forge-agent
```

You should see:

```
● crystal-forge-agent.service - Crystal Forge Agent
   Active: active (running)
```

Check the logs for successful connection:

```bash
sudo journalctl -u crystal-forge-agent -f
```

The agent signs each report with its private key. If the server rejects a report, the log shows an HTTP error status. Check these causes first:

- The private key does not match the public key registered for the system.
- The `server_host` or `server_port` value is wrong, or the host cannot reach the server.

## What to Expect After Agent Connects

Once the agent connects, Crystal Forge will:

1. **Record System Fingerprint**: Hardware, OS version, network interfaces, security status
2. **Track Heartbeats**: Liveness signals every 600 seconds (10 minutes) by default. The server setting `heartbeat_interval_secs` accepts 15 to 900 seconds, and a per-system value overrides it. The server returns the interval in each heartbeat response.
3. **Monitor State Changes**: Configuration drift, software updates, deployments
4. **Enable Deployments**: The system is now eligible to receive deployment instructions

In the Crystal Forge web UI:

- The **Dashboard** shows the system in the fleet health summary.
- The **Systems** page shows connection status, deployed configuration, and health.
- The **Builds** page shows the build queue and recent build attempts.

## Onboarding Complete!

After the agent sends its first signed report, an Administrator can select **Acknowledge agent setup** in the Setup track. A heartbeat alone does not complete the step. The acknowledgement is saved through the existing setup-progress API.

When all nine setup steps are complete, the Coach shows the setup-complete card and offers **Explore security workflows**. The top-bar **Guide** remains available. Administrators can relaunch Setup from Server Management.

## Related concepts

- [Onboarding guide: first-time server setup prerequisites](onboarding-first-time-setup-prerequisites.md)
- [Guided setup coach, POA&M dashboard notes, and security workflows track](../ui/guided-setup-coach.md)
- [Onboarding troubleshooting](onboarding-troubleshooting.md)
- [Step 5: Register System](onboarding-step-5-system.md)
