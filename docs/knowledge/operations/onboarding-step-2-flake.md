---
type: Operator Guide
title: "Step 2: Add Flake"
description: "Walks through adding the first flake: repository URL formats, branch tracking, build scope, private-repository authentication modes, and how credentials are stored."
tags:
  - crystal-forge
  - onboarding
  - flakes
  - git
  - credentials
implementation_status: implemented
generated:
  by: opencode/claude-sonnet-5-5
  at: 2026-10-03T22:54:29-05:00
sources:
  - id: origin
    resource: "Crystal Forge repository file docs/onboarding-guide.md at commit 3b23d36f"
    title: "Crystal Forge Onboarding Guide"
---

# Step 2: Add Flake

**Flakes** in Crystal Forge represent Git repositories containing NixOS configurations. Crystal Forge monitors these repositories, evaluates commits on the server, builds eligible derivations, and tracks what's deployed to your systems.

## Why Flakes Matter

- **Source of Truth**: Your NixOS configurations as code
- **Evaluation**: The server evaluates commits to determine which derivations need to be built
- **CVE Scanning**: Scanning follows scan policy; registering a flake does not mean every commit is scanned
- **Deployment Tracking**: Know which commit is deployed on which system

## Guided Tour: Flakes Page

Click the "Add flake" step in the coach panel to navigate to the Flakes page.

![Flakes Page with Coach Callout](../../screenshots/06c-onboarding-flakes-callout.png)

Click **Add Flake** to open the registration modal.

## Guided Tour: Add Flake Form

The form shows progressive field callouts guiding you through **Name → Repository → Branch**, plus **Build Scope** and **Credentials** for private repositories.

![Flake Form with Callouts](../../screenshots/06c2-onboarding-flakes-form-callouts.png)

**Fill in:**

- **Name**: A friendly identifier for this flake (e.g., `infrastructure`, `web-servers`)
- **Repository URL**: Git URL in the format Crystal Forge expects
- **Branch**: Which branch to track (e.g., `main`, `production`)
- **Build Scope**: Choose whether to evaluate all `nixosConfigurations` or only Crystal Forge-managed systems
- **Credentials** (optional for public repos, required for private repos): Select auth type and provide secret material

### Repository URL Formats

Crystal Forge supports:

- **SSH**: `git+ssh://git@gitlab.com/yourorg/nixos-configs` or `git@github.com:yourorg/nixos-configs.git` (use with an SSH key credential)
- **HTTPS**: `https://github.com/yourorg/nixos-configs` (use with a PAT or username/password credential, or no credential for a public repository)
- **Local paths** (for testing): `git+file:///path/to/repo`

**Important**: The Crystal Forge server must have SSH key access (if using SSH) or network access (if using HTTPS) to clone the repository.

### Branch Tracking Behavior

- **Auto-polling**: Crystal Forge periodically checks for new commits on the tracked branch
- **Evaluation**: New commits are evaluated automatically to determine derivations
- **Build Queue**: Derivations are queued for building based on your builder capacity

For private repositories, setting the branch explicitly (for example `main`) is recommended so onboarding is deterministic.

### Private Repository Authentication

The credential type and the repository URL must use the same transport. Git
ignores an SSH key for an HTTPS URL, and a token or password for an SSH URL.

| Credential type | Required URL form | Example |
| --- | --- | --- |
| SSH private key (`ssh_key`) | SSH | `git@github.com:<owner>/<repo>.git` or `git+ssh://git@github.com/<owner>/<repo>` |
| PAT (`pat`), username/password | HTTPS | `https://github.com/<owner>/<repo>` |

Crystal Forge rejects a mismatched pair when you save the flake, save its
credentials or test the connection. The error includes a suggested URL in the
correct form. Crystal Forge does not change the URL for you: edit the
**Repository** field, or choose the other credential type. A `github:` or
`gitlab:` shorthand URL counts as HTTPS.

If a flake was saved with a mismatched pair before this check existed, every
commit evaluation fails with `authorized Git commit fetch cannot use the flake
credential: SSH key credentials work only with an SSH repository URL ...`
instead of git's `could not read Username`. Fix it the same way.

Crystal Forge supports three repository authentication modes:

- **PAT (personal access token)**
  - Use for HTTPS-based private repos on GitHub/GitLab.
  - GitHub recommended values:
    - Auth type: `pat`
    - Username: `x-access-token`
    - Secret: your classic/fine-grained PAT with repo read access
  - GitLab common values:
    - Auth type: `pat`
    - Username: `oauth2` (or your service user)
    - Secret: PAT with read access to the target project

- **SSH private key**
  - Use only with an SSH repository URL (`git@<host>:<owner>/<repo>.git` or `git+ssh://`).
  - Provide the private key in the Credentials section and optional SSH username (`git` in most hosted providers).
  - The key must not have a passphrase. Crystal Forge runs `ssh` in batch mode.
  - GitHub deploy key: generate a key pair with `ssh-keygen -t ed25519 -N "" -f cf-deploy-key`.
    Add `cf-deploy-key.pub` in the repository under **Settings → Deploy keys** (read-only is
    enough). Paste the contents of `cf-deploy-key` into Crystal Forge.
  - A deploy key opens only the one repository it is added to. If the flake has other private
    inputs, Crystal Forge cannot fetch them with this key. Use a PAT or a machine user with access
    to every private repository instead.

- **Username/password**
  - Use only when PAT/SSH is unavailable.
  - Provide repository username and password (or app password/token-style secret if your provider requires it).

Security notes:

- Secrets are stored encrypted at rest.
- Plaintext secrets are not returned in API responses.
- You can leave the secret field blank during edits to keep the existing stored secret unchanged.

![Flake Created](../../screenshots/06c3-onboarding-flakes-create.png)

**Example flake configuration:**

```yaml
Name: infrastructure
Repository: git+ssh://git@gitlab.com/company/nixos-infrastructure
Branch: main
```

After adding your first flake, the coach marks **Step 2** complete.

## Related concepts

- [Onboarding guide: first-time server setup prerequisites](onboarding-first-time-setup-prerequisites.md)
- [Guided setup coach, POA&M dashboard notes, and security workflows track](../ui/guided-setup-coach.md)
- [Onboarding troubleshooting](onboarding-troubleshooting.md)
- [Step 1: Create Environment](onboarding-step-1-environment.md)
- [Step 3: Register Builder](onboarding-step-3-builder.md)
