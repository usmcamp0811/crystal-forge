---
type: Operator Guide
title: "Step 3: Register Builder"
description: "Walks through registering a builder: form fields, resource allocation recommendations, the activation reminder, NixOS builder module configuration, and private key placement."
tags:
  - crystal-forge
  - onboarding
  - builders
  - nixos-module
  - ed25519
implementation_status: partial
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-03T22:54:29-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/onboarding-guide.md at commit 3b23d36f"
    title: "Crystal Forge Onboarding Guide"
---

# Step 3: Register Builder

**Builders** are worker nodes that evaluate NixOS flakes, build derivations, scan for CVEs, and push artifacts to binary caches. Builders can run on the same server as Crystal Forge or on dedicated build machines.

## Why Builders Matter

- **Evaluation and build work**: The server evaluates registered flakes and creates build jobs. Builders build server-evaluated derivations and perform the build-side work Crystal Forge assigns.
- **Build Execution**: Builders build assigned derivations in systemd scopes with resource limits
- **CVE Scanning**: Crystal Forge scans according to the configured scan policy
- **Cache Population**: Successful builds are pushed to your binary cache destinations

## Guided Tour: Builders Page

Click the "Register builder" step in the coach panel.

![Builders Page with Coach Callout](../../screenshots/06d-onboarding-builders-callout.png)

Click **Add Builder** to open the registration modal.

## Guided Tour: Add Builder Form

The form shows progressive guidance: **Name → Public Key → Resource Limits → Environment Assignment**.

![Builder Form with Callouts](../../screenshots/06d2-onboarding-builders-form-callouts.png)

**Fill in:**

- **Name**: Identifier for this builder (e.g., `builder-1`, `build-prod`)
- **Public Key**: The bare base64 Ed25519 public key that the builder generates on first start.
  On the builder host, run `sudo cat /var/lib/crystal-forge/builder-api.pub` and paste the output
  unchanged. This is not an OpenSSH key: do not add an `ssh-ed25519` prefix or a comment. If you set
  `api_key_file`, use the public key that belongs to that private key
- **Max CPU Cores**: How many CPU cores this builder can use concurrently
- **Max Memory**: Memory limit for build processes (e.g., `8G`, `16G`)
- **Max Concurrent Derivations**: How many derivations to build in parallel
- **Environment Assignment**: Which environment(s) this builder serves

### Resource Allocation Recommendations

**For a first-time setup on a single server:**

```yaml
Max CPU Cores: 4
Max Memory: 8G
Max Concurrent Derivations: 2
```

**Why conservative defaults?**
- Nix builds can be memory-intensive (especially large packages)
- Concurrent derivations multiply resource usage
- Leaving headroom prevents server overload

**For a dedicated build server:**

```yaml
Max CPU Cores: 16
Max Memory: 32G
Max Concurrent Derivations: 4
```

### Resource Guidance Callout

The form includes an explicit warning callout about resource allocation:

> **Resource Configuration Guidance**
>
> Set conservative limits for first-time setup. Each concurrent derivation can consume significant CPU and memory. Start with `Max Concurrent Derivations: 2` and `Max Memory: 8G` and adjust based on observed build performance.

![Builder Created](../../screenshots/06d3-onboarding-builders-create.png)

## Builder Activation Reminder

After creating your first builder, a modal appears with important next steps:

**"Builder Registered — Next Steps"**

To activate this builder, you need to:

1. **Enable the Crystal Forge builder module** in your NixOS configuration
2. **Apply the configuration** (`nixos-rebuild switch`)
3. **Verify the builder service is running** (`systemctl status crystal-forge-builder`)

The modal provides the exact NixOS configuration snippet you need.

## Enabling the Builder in NixOS Config

Add this to your server's NixOS configuration (or the dedicated builder server):

```nix
{
  services.crystal-forge = {
    enable = true;

    build = {
      enable = true;
      
      # Resource limits (match what you configured in the web UI)
      max_concurrent_derivations = 2;
      max_jobs = 4;
      cores_per_job = 4;
      systemd_memory_max = "8G";
      
      # Connect to the Crystal Forge server.
      server_url = "https://crystal-forge.example.com";

      # api_key_file is optional. The module creates
      # /var/lib/crystal-forge/builder-api.key when it is unset.
    };
  };
}
```

Apply the configuration:

```bash
sudo nixos-rebuild switch
```

Verify the builder is running and connected:

```bash
sudo systemctl status crystal-forge-builder
```

After the builder service connects, the coach marks **Step 3** complete.

## Related concepts

- [Onboarding guide: first-time server setup prerequisites](onboarding-first-time-setup-prerequisites.md)
- [Guided setup coach, POA&M dashboard notes, and security workflows track](../ui/guided-setup-coach.md)
- [Onboarding troubleshooting](onboarding-troubleshooting.md)
- [Step 2: Add Flake](onboarding-step-2-flake.md)
- [Step 4: Configure Cache](onboarding-step-4-cache-destinations.md)
