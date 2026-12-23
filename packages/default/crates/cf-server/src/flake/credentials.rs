//! Credential injection for flake access.
//!
//! This module resolves per-flake credentials from the database and materializes them
//! into environment variables or temporary files so that `git` and `nix` commands can
//! access private repositories transparently.
//!
//! # Supported auth types
//!
//! | `auth_type`        | Mechanism                                                     |
//! |--------------------|---------------------------------------------------------------|
//! | `pat`              | netrc entry (`machine <host> login <username> password <tok>`) |
//! | `username_password`| same netrc entry                                              |
//! | `ssh_key`          | temp private-key file + `GIT_SSH_COMMAND`                     |
//!
//! # Security
//!
//! * Temp files are created with mode 0o600 and removed when the guard is dropped.
//! * The secret is never logged at any level.
//! * netrc files are written to a per-invocation tmpdir so concurrent evaluations
//!   cannot step on each other.

use anyhow::Result;
use sqlx::PgPool;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tracing::{debug, info};
use url::Url;

use crate::models::flake_credentials::{FlakeCredential, FlakeCredentialAuthType};
use crate::queries::flake_credentials::get_flake_credential;
use crate::queries::flakes::get_flake_by_id;

/// An active credential environment for a flake command.
///
/// Holds any temp files that are needed. These are deleted when the guard is dropped.
/// Pass a reference to [`apply_to_git_command`] / [`apply_to_nix_command`] to wire
/// the credentials into a [`tokio::process::Command`].
pub struct FlakeCredentialEnv {
    /// If set, the path of the temp netrc file.
    netrc_path: Option<PathBuf>,
    /// If set, the path of the temp SSH private-key file.
    ssh_key_path: Option<PathBuf>,
    /// If set, the path of the temp known_hosts file.
    ssh_known_hosts_path: Option<PathBuf>,
    /// The SSH username to use (default "git").
    ssh_username: String,
    /// Keeps the TempDir alive so files are cleaned up on drop.
    _tmpdir: Option<TempDir>,
}

impl FlakeCredentialEnv {
    /// Returns the protected temporary netrc path for explicit Nix configuration.
    ///
    /// The caller must keep this credential environment alive until the command
    /// and its input fetches finish. Only the path may be passed in arguments;
    /// credential contents must never be copied into arguments or diagnostics.
    pub(crate) fn netrc_path(&self) -> Option<&Path> {
        self.netrc_path.as_deref()
    }

    /// Load credentials from the DB for the given `flake_id`.
    ///
    /// Returns `None` if the flake has no credentials stored (public repo).
    pub async fn load(pool: &PgPool, flake_id: i32) -> Result<Option<Self>> {
        let credential = get_flake_credential(pool, flake_id).await?;
        match credential {
            Some(c) => {
                let flake = get_flake_by_id(pool, flake_id).await?;
                Ok(Some(Self::materialise(c, &flake.repo_url)?))
            }
            None => Ok(None),
        }
    }

    /// Returns `true` when this env has actual credentials to inject.
    pub fn has_credentials(&self) -> bool {
        self.netrc_path.is_some() || self.ssh_key_path.is_some()
    }

    /// Returns true when this credential set uses SSH-key auth.
    pub fn uses_ssh_key(&self) -> bool {
        self.ssh_key_path.is_some()
    }

    /// Returns why these credentials cannot authenticate to `repo_url`.
    ///
    /// See [`credential_url_mismatch`]. The reason never contains the URL, so
    /// it is safe for evaluation logs, which redact repository URLs.
    pub fn url_mismatch_reason(&self, repo_url: &str) -> Option<&'static str> {
        let auth_type = if self.ssh_key_path.is_some() {
            "ssh_key"
        } else if self.netrc_path.is_some() {
            "pat"
        } else {
            return None;
        };
        credential_url_mismatch(auth_type, repo_url).map(|mismatch| mismatch.reason)
    }

    /// Apply credential environment variables to a `git` command.
    ///
    /// Sets:
    /// - `GIT_CONFIG_NOSYSTEM=1` — prevents accidental system-level config leaks
    /// - `GIT_TERMINAL_PROMPT=0` — disables interactive credential prompts
    /// - `NETRC` / `GIT_SSH_COMMAND` — credentials-specific vars
    pub fn apply_to_git_command(&self, cmd: &mut tokio::process::Command) {
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");

        if let Some(netrc) = &self.netrc_path {
            debug!("Injecting netrc for git command: {:?}", netrc);
            cmd.env("GIT_CONFIG_COUNT", "1");
            cmd.env("GIT_CONFIG_KEY_0", "credential.helper");
            cmd.env(
                "GIT_CONFIG_VALUE_0",
                format!("store --file {}", netrc.to_string_lossy()),
            );
            cmd.env("NETRC", netrc);
        }

        if let Some(ssh_key) = &self.ssh_key_path {
            debug!("Injecting SSH key for git command");
            let ssh_cmd = build_ssh_command(
                ssh_key,
                self.ssh_known_hosts_path.as_deref(),
                &self.ssh_username,
            );
            cmd.env("GIT_SSH_COMMAND", ssh_cmd);
        }
    }

    /// Apply credential environment variables to a Nix/nix-eval-jobs command.
    ///
    /// For HTTPS PAT, Nix reads `$NETRC` (or `netrc-file` in nix.conf) to authenticate
    /// against fetchers. For SSH, it reads `$GIT_SSH_COMMAND`.
    pub fn apply_to_nix_command(&self, cmd: &mut tokio::process::Command) {
        cmd.env("GIT_TERMINAL_PROMPT", "0");

        if let Some(netrc) = &self.netrc_path {
            debug!("Injecting netrc for nix command: {:?}", netrc);
            cmd.env("NETRC", netrc);
        }

        if let Some(ssh_key) = &self.ssh_key_path {
            debug!("Injecting SSH key for nix command");
            let ssh_cmd = build_ssh_command(
                ssh_key,
                self.ssh_known_hosts_path.as_deref(),
                &self.ssh_username,
            );
            cmd.env("GIT_SSH_COMMAND", ssh_cmd);
        }
    }

    pub fn from_inline(
        flake_id: i32,
        repo_url: &str,
        auth_type: String,
        username: Option<String>,
        secret: Option<String>,
        ssh_username: Option<String>,
    ) -> Result<Option<Self>> {
        if auth_type.trim().eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        let credential = FlakeCredential {
            id: 0,
            flake_id,
            auth_type,
            username,
            secret_encrypted: secret,
            ssh_username,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        Ok(Some(Self::materialise(credential, repo_url)?))
    }

    fn materialise(credential: FlakeCredential, repo_url: &str) -> Result<Self> {
        let auth_type = credential
            .auth_type
            .parse::<FlakeCredentialAuthType>()
            .unwrap_or(FlakeCredentialAuthType::Pat);

        let tmpdir = tempfile::tempdir()?;
        let mut netrc_path: Option<PathBuf> = None;
        let mut ssh_key_path: Option<PathBuf> = None;
        let mut ssh_known_hosts_path: Option<PathBuf> = None;
        let ssh_username = credential
            .ssh_username
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("git")
            .to_string();

        match auth_type {
            FlakeCredentialAuthType::Pat | FlakeCredentialAuthType::UsernamePassword => {
                if let Some(ref secret) = credential.secret_encrypted {
                    let secret = secret.trim();
                    if !secret.is_empty() {
                        let username = credential
                            .username
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(if matches!(auth_type, FlakeCredentialAuthType::Pat) {
                                "oauth2"
                            } else {
                                "user"
                            });

                        let repo_host = extract_repo_host(repo_url).ok_or_else(|| {
                            anyhow::anyhow!(
                                "failed to determine repository host for flake {} from repo_url '{}'",
                                credential.flake_id,
                                repo_url
                            )
                        })?;

                        let netrc_file = tmpdir.path().join("netrc");
                        let netrc_content =
                            format!("machine {repo_host} login {username} password {secret}\n");
                        write_secret_file(&netrc_file, &netrc_content)?;
                        info!(
                            "Prepared netrc credential for flake {}",
                            credential.flake_id
                        );
                        netrc_path = Some(netrc_file);
                    }
                }
            }
            FlakeCredentialAuthType::SshKey => {
                if let Some(ref secret) = credential.secret_encrypted {
                    let secret = secret.trim();
                    if !secret.is_empty() {
                        let key_file = tmpdir.path().join("id_ed25519");
                        let key_content = if secret.ends_with('\n') {
                            secret.to_string()
                        } else {
                            format!("{secret}\n")
                        };
                        write_secret_file(&key_file, &key_content)?;

                        let known_hosts_file = tmpdir.path().join("known_hosts");
                        write_secret_file(&known_hosts_file, "")?;

                        info!("Prepared SSH key for flake {}", credential.flake_id);
                        ssh_key_path = Some(key_file);
                        ssh_known_hosts_path = Some(known_hosts_file);
                    }
                }
            }
        }

        Ok(Self {
            netrc_path,
            ssh_key_path,
            ssh_known_hosts_path,
            ssh_username,
            _tmpdir: Some(tmpdir),
        })
    }
}

fn build_ssh_command(ssh_key: &Path, known_hosts: Option<&Path>, username: &str) -> String {
    let mut command = format!(
        "ssh -i {} -o BatchMode=yes -o StrictHostKeyChecking=accept-new",
        ssh_key.to_string_lossy()
    );

    if let Some(path) = known_hosts {
        command.push_str(&format!(
            " -o UserKnownHostsFile={}",
            path.to_string_lossy()
        ));
    }

    if !username.trim().is_empty() {
        command.push_str(&format!(" -l {}", username.trim()));
    }

    command
}

fn extract_repo_host(repo_url: &str) -> Option<String> {
    let trimmed = repo_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let normalized = trimmed.strip_prefix("git+").unwrap_or(trimmed);

    if let Ok(parsed) = Url::parse(normalized) {
        if let Some(host) = parsed.host_str() {
            return Some(host.to_string());
        }
    }

    if !normalized.contains("://") {
        let host_part = normalized
            .rsplit_once('@')
            .map_or(normalized, |(_, rhs)| rhs);
        if let Some((host, _)) = host_part.split_once(':') {
            if !host.trim().is_empty() {
                return Some(host.trim().to_string());
            }
        }
    }

    None
}

/// How `git` reaches a repository URL. This decides which credential it uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoTransport {
    /// `ssh://`, `git+ssh://` or scp-like `user@host:path`. Only SSH keys apply.
    Ssh,
    /// `http(s)://`, `git+http(s)://` or a `github:`/`gitlab:`/`sourcehut:`
    /// shorthand. Only netrc (token or password) credentials apply.
    Https,
    /// Any other form, such as `path:` or `file://`. Not checked.
    Other,
}

const HTTPS_FAMILY_PREFIXES: [&str; 7] = [
    "https://",
    "http://",
    "git+https://",
    "git+http://",
    "github:",
    "gitlab:",
    "sourcehut:",
];

fn repo_transport(repo_url: &str) -> RepoTransport {
    let url = repo_url.trim();
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("ssh://") || lower.starts_with("git+ssh://") {
        return RepoTransport::Ssh;
    }
    if HTTPS_FAMILY_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return RepoTransport::Https;
    }
    // scp-like syntax: `user@host:path` with no scheme.
    if !url.contains("://")
        && let Some((user_host, path)) = url.split_once(':')
        && user_host.contains('@')
        && !path.is_empty()
    {
        return RepoTransport::Ssh;
    }
    RepoTransport::Other
}

/// A flake credential that `git` cannot use with the flake's repository URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialUrlMismatch {
    /// Fixed explanation. It never contains the URL or a credential.
    pub reason: &'static str,
    /// A repository URL that matches the credential, when one can be derived.
    /// The operator must apply it; Crystal Forge never rewrites the URL.
    pub suggested_repo_url: Option<String>,
}

impl CredentialUrlMismatch {
    /// Returns the reason followed by the suggested URL, for API responses.
    pub fn message(&self) -> String {
        match &self.suggested_repo_url {
            Some(url) => format!("{} Suggested repository URL: {url}", self.reason),
            None => self.reason.to_string(),
        }
    }
}

const SSH_KEY_NEEDS_SSH_URL: &str = "SSH key credentials work only with an SSH repository URL \
(git@<host>:<owner>/<repo>.git or git+ssh://git@<host>/<owner>/<repo>). Git ignores the key \
for HTTPS and github:/gitlab: URLs, and fetches fail with \"could not read Username\". \
Change the repository URL to the SSH form, or use a token (pat) credential.";

const NETRC_NEEDS_HTTPS_URL: &str = "Token and username/password credentials work only with an \
HTTPS repository URL (https://<host>/<owner>/<repo>). Git ignores them for SSH URLs. Change \
the repository URL to the HTTPS form, or use an SSH key credential.";

/// Checks that a credential type can authenticate to a repository URL.
///
/// `ssh_key` needs an SSH URL; `pat` and `username_password` need an HTTPS
/// URL. `none`, unknown types and other URL forms return `None`. The server
/// calls this before saving credentials or a changed URL, and before fetching.
pub fn credential_url_mismatch(auth_type: &str, repo_url: &str) -> Option<CredentialUrlMismatch> {
    let auth_type = auth_type.trim().parse::<FlakeCredentialAuthType>().ok()?;
    match (auth_type, repo_transport(repo_url)) {
        (FlakeCredentialAuthType::SshKey, RepoTransport::Https) => Some(CredentialUrlMismatch {
            reason: SSH_KEY_NEEDS_SSH_URL,
            suggested_repo_url: suggested_ssh_url(repo_url),
        }),
        (
            FlakeCredentialAuthType::Pat | FlakeCredentialAuthType::UsernamePassword,
            RepoTransport::Ssh,
        ) => Some(CredentialUrlMismatch {
            reason: NETRC_NEEDS_HTTPS_URL,
            suggested_repo_url: suggested_https_url(repo_url),
        }),
        _ => None,
    }
}

/// Derives `git@<host>:<path>` from an HTTPS-family URL, or `None` if unsure.
fn suggested_ssh_url(repo_url: &str) -> Option<String> {
    let url = repo_url.trim();
    for (prefix, host) in [
        ("github:", "github.com"),
        ("gitlab:", "gitlab.com"),
        ("sourcehut:", "git.sr.ht"),
    ] {
        if let Some(rest) = url.strip_prefix(prefix) {
            // Shorthand is owner/repo[/ref][?params]; the ref is not part of the URL.
            let path = rest.split(['?', '#']).next()?;
            let mut parts = path.split('/').filter(|part| !part.is_empty());
            let (owner, repo) = (parts.next()?, parts.next()?);
            let suffix = if host == "git.sr.ht" { "" } else { ".git" };
            return Some(format!("git@{host}:{owner}/{repo}{suffix}"));
        }
    }
    let parsed = Url::parse(url.strip_prefix("git+").unwrap_or(url)).ok()?;
    if parsed.port().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    let path = parsed.path().trim_matches('/');
    (!path.is_empty()).then(|| format!("git@{host}:{path}"))
}

/// Derives `https://<host>/<path>` from an SSH URL, or `None` if unsure.
fn suggested_https_url(repo_url: &str) -> Option<String> {
    let url = repo_url.trim();
    let (host, path) = if url.contains("://") {
        let parsed = Url::parse(url.strip_prefix("git+").unwrap_or(url)).ok()?;
        (
            parsed.host_str()?.to_string(),
            parsed.path().trim_matches('/').to_string(),
        )
    } else {
        let (user_host, path) = url.split_once(':')?;
        let host = user_host
            .rsplit_once('@')
            .map_or(user_host, |(_, host)| host);
        (host.to_string(), path.trim_matches('/').to_string())
    };
    (!host.is_empty() && !path.is_empty()).then(|| format!("https://{host}/{path}"))
}

#[cfg(test)]
mod credential_url_tests {
    use super::*;

    #[test]
    fn ssh_key_with_https_family_url_is_rejected_with_an_ssh_suggestion() {
        for (url, suggestion) in [
            (
                "https://github.com/ata/nix-config.git",
                Some("git@github.com:ata/nix-config.git"),
            ),
            (
                "git+https://gitlab.com/group/sub/repo",
                Some("git@gitlab.com:group/sub/repo"),
            ),
            (
                "github:ata/nix-config/main",
                Some("git@github.com:ata/nix-config.git"),
            ),
            (
                "gitlab:usmcamp0811/dotfiles?ref=nixos",
                Some("git@gitlab.com:usmcamp0811/dotfiles.git"),
            ),
            ("https://git.example.com:8443/team/repo", None),
        ] {
            let mismatch = credential_url_mismatch("ssh_key", url).expect(url);
            assert_eq!(mismatch.reason, SSH_KEY_NEEDS_SSH_URL, "{url}");
            assert_eq!(mismatch.suggested_repo_url.as_deref(), suggestion, "{url}");
        }
    }

    #[test]
    fn netrc_credentials_with_ssh_url_are_rejected_with_an_https_suggestion() {
        for auth_type in ["pat", "username_password"] {
            for (url, suggestion) in [
                (
                    "git@github.com:ata/nix-config.git",
                    "https://github.com/ata/nix-config.git",
                ),
                (
                    "git+ssh://git@gitlab.com/group/repo",
                    "https://gitlab.com/group/repo",
                ),
                (
                    "ssh://git@host.example/repo.git",
                    "https://host.example/repo.git",
                ),
            ] {
                let mismatch = credential_url_mismatch(auth_type, url).expect(url);
                assert_eq!(mismatch.reason, NETRC_NEEDS_HTTPS_URL, "{url}");
                assert_eq!(mismatch.suggested_repo_url.as_deref(), Some(suggestion));
            }
        }
    }

    #[test]
    fn matching_unknown_or_unchecked_combinations_are_accepted() {
        for (auth_type, url) in [
            ("ssh_key", "git@github.com:ata/nix-config.git"),
            ("ssh_key", "git+ssh://git@github.com/ata/nix-config"),
            ("pat", "https://github.com/ata/nix-config.git"),
            ("pat", "github:ata/nix-config"),
            ("none", "git@github.com:ata/nix-config.git"),
            ("unknown", "https://github.com/ata/nix-config.git"),
            ("ssh_key", "path:/srv/flake"),
        ] {
            assert_eq!(
                credential_url_mismatch(auth_type, url),
                None,
                "{auth_type} {url}"
            );
        }
    }

    #[test]
    fn message_appends_the_suggestion_and_the_reason_never_contains_the_url() {
        let mismatch =
            credential_url_mismatch("ssh_key", "https://github.com/ata/private.git").unwrap();
        assert!(!mismatch.reason.contains("ata/private"));
        assert!(
            mismatch
                .message()
                .ends_with("Suggested repository URL: git@github.com:ata/private.git")
        );
    }
}

#[cfg(test)]
mod credential_env_tests {
    use super::*;
    use crate::models::flake_credentials::FlakeCredential;
    use chrono::Utc;

    fn sample_pat_credential() -> FlakeCredential {
        FlakeCredential {
            id: 1,
            flake_id: 42,
            auth_type: "pat".to_string(),
            username: Some("x-access-token".to_string()),
            secret_encrypted: Some("ghp_test_token".to_string()),
            ssh_username: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn apply_to_nix_command_exposes_netrc_for_pat() {
        let env = FlakeCredentialEnv::materialise(
            sample_pat_credential(),
            "https://github.com/example/private-repo.git",
        )
        .expect("credential materialization should succeed");

        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "test -n \"$NETRC\" && test -f \"$NETRC\""]);
        env.apply_to_nix_command(&mut cmd);

        let output = cmd.output().await.expect("command should execute");
        assert!(
            output.status.success(),
            "expected NETRC to be set and existing for nix command"
        );
    }
}

fn write_secret_file(path: &PathBuf, content: &str) -> Result<()> {
    let mut file = fs::File::create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{build_ssh_command, extract_repo_host};
    use std::path::Path;

    #[test]
    fn extracts_host_from_https_repo_url() {
        assert_eq!(
            extract_repo_host("https://github.com/org/repo.git"),
            Some("github.com".to_string())
        );
    }

    #[test]
    fn extracts_host_from_scp_repo_url() {
        assert_eq!(
            extract_repo_host("git@github.com:org/repo.git"),
            Some("github.com".to_string())
        );
    }

    #[test]
    fn extracts_host_from_git_prefixed_repo_url() {
        assert_eq!(
            extract_repo_host("git+ssh://git@gitlab.com/org/repo"),
            Some("gitlab.com".to_string())
        );
    }

    #[test]
    fn ssh_command_enables_known_hosts_and_username() {
        let cmd = build_ssh_command(
            Path::new("/tmp/id_ed25519"),
            Some(Path::new("/tmp/known_hosts")),
            "deploy",
        );

        assert!(cmd.contains("StrictHostKeyChecking=accept-new"));
        assert!(cmd.contains("UserKnownHostsFile=/tmp/known_hosts"));
        assert!(cmd.contains(" -l deploy"));
        assert!(!cmd.contains("StrictHostKeyChecking=no"));
    }

    #[test]
    fn ssh_command_omits_login_when_username_is_blank() {
        let cmd = build_ssh_command(Path::new("/tmp/id_ed25519"), None, "   ");
        assert!(!cmd.contains(" -l "));
    }

    #[test]
    fn returns_none_for_non_parseable_repo_host() {
        assert_eq!(extract_repo_host("not-a-repo"), None);
    }
}
