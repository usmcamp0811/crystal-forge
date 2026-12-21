use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cf_agent::deployment::agent::{
    AgentDeploymentManager, DeploymentResult, readlink_path, report_activation_result,
};
use cf_agent::system_state::gather_system_state;
use cf_config::config::CrystalForgeConfig;
use cf_protocol::Uuid;
use cf_protocol::agent::{LogResponse, SystemState};
use ed25519_dalek::{Signer, SigningKey};
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use serde_json::Value;
use std::{ffi::OsStr, fs, path::PathBuf, process::Command, sync::Arc};
use tokio::sync::{Mutex, watch};
use tokio::time::{Duration, sleep};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[path = "agent/guest_observations.rs"]
mod guest_observations;

/// Default heartbeat interval used when the server provides no override.
const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 600;

/// Maximum number of retry attempts for a failed heartbeat POST.
const HEARTBEAT_MAX_RETRIES: u32 = 3;

/// Base delay (ms) for the first retry; doubles each attempt.
const HEARTBEAT_RETRY_BASE_MS: u64 = 2_000;

/// Maximum jitter added to the sleep interval to avoid thundering herd (seconds).
const HEARTBEAT_JITTER_MAX_SECS: u64 = 30;

/// Recent-boot hint threshold (seconds). INFORMATIONAL ONLY: used to phrase the
/// startup log message. Authoritative reboot classification happens server-side
/// by comparing the persisted boot_id sent in every heartbeat payload.
const REBOOT_UPTIME_THRESHOLD_SECS: u64 = 300; // 5 minutes

/// Returns `true` when `uptime_secs` suggests the host booted recently.
/// This is a log-phrasing hint, never a definitive reboot classification.
fn is_reboot_by_uptime(uptime_secs: u64) -> bool {
    uptime_secs < REBOOT_UPTIME_THRESHOLD_SECS
}

/// Result of a heartbeat POST attempt (with retries).
#[derive(Debug)]
enum HeartbeatResult {
    /// Heartbeat was successfully delivered and acknowledged by the server.
    Sent {
        /// Server-provided heartbeat interval override (if any).
        heartbeat_interval_secs: Option<u64>,
    },
    /// All retry attempts were exhausted without successful delivery.
    Failed,
}

// Agent state that holds the deployment manager
struct AgentState {
    /// Replaced after each successful pull; never discovers unassociated guests.
    guest_observation_targets: Vec<cf_protocol::agent::GuestObservationTarget>,
    deployment_manager: AgentDeploymentManager,
    /// Store path from the last successfully sent heartbeat, used to deduplicate
    /// inotify events that fire for the same derivation.
    last_reported_store_path: Option<String>,
    /// Host uptime recorded at agent startup (seconds). Informational log hint
    /// only; authoritative reboot classification is server-side via boot_id.
    startup_uptime_secs: u64,
}

impl AgentState {
    fn new() -> Result<Self> {
        let cfg = CrystalForgeConfig::load()?;
        let deployment_manager = AgentDeploymentManager::new(cfg.deployment.clone());
        let startup_uptime_secs = sysinfo::System::uptime();

        Ok(Self {
            guest_observation_targets: Vec::new(),
            deployment_manager,
            last_reported_store_path: None,
            startup_uptime_secs,
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // ExecStopPost must survive the original agent service restarting. Dispatch
    // before logging, configuration probes, state collection or heartbeat setup.
    if let Some((target, deployment_id)) = activation_report_target(std::env::args_os().skip(1))? {
        return report_activation_result(&target, deployment_id).await;
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();
    log_agent_public_key();
    // Initialize agent state with deployment manager
    let agent_state = Arc::new(Mutex::new(AgentState::new()?));
    watch_system(agent_state).await
}

/// Logs the agent's public key so an operator can register it from the journal.
///
/// The NixOS module can generate the key on first start; logging it at every
/// start keeps it findable after that message has rotated out. A key that
/// cannot be read is reported here and again by each failing report.
fn log_agent_public_key() {
    let public_key = CrystalForgeConfig::load()
        .and_then(|cfg| agent_public_key(&fs::read_to_string(&cfg.client.private_key)?));
    match public_key {
        Ok(key) => info!("Agent public key (register it for this system in Crystal Forge): {key}"),
        Err(e) => warn!("Cannot derive the agent public key: {e:#}"),
    }
}

/// Derives the base64 Ed25519 public key from a base64 private key file body.
fn agent_public_key(private_key_b64: &str) -> Result<String> {
    let key_bytes = STANDARD
        .decode(private_key_b64.trim())
        .context("failed to decode base64 private key")?;
    let signing_key = SigningKey::from_bytes(
        key_bytes
            .as_slice()
            .try_into()
            .context("expected a 32-byte Ed25519 private key")?,
    );
    Ok(STANDARD.encode(signing_key.verifying_key().to_bytes()))
}

fn activation_report_target(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Option<(String, Option<Uuid>)>> {
    let arguments: Vec<_> = arguments.into_iter().collect();
    if arguments
        .first()
        .is_none_or(|argument| argument != "--report-activation-result")
    {
        return Ok(None);
    }
    anyhow::ensure!(
        matches!(arguments.len(), 3 | 5) && arguments[1] == "--target",
        "Invalid activation report arguments"
    );
    let target = arguments[2]
        .to_str()
        .context("Invalid activation report target encoding")?;
    // The reporting helper validates the path too. Never interpolate CLI text
    // or systemd outcome strings into diagnostic messages.
    let deployment_id = if arguments.len() == 5 {
        anyhow::ensure!(
            arguments[3] == "--deployment-id",
            "Invalid activation report arguments"
        );
        let value = arguments[4]
            .to_str()
            .context("Invalid deployment ID encoding")?;
        Some(Uuid::parse_str(value).map_err(|_| anyhow::anyhow!("Invalid deployment ID"))?)
    } else {
        None
    };
    Ok(Some((target.to_owned(), deployment_id)))
}

fn deriver_drv(path: &OsStr) -> Result<String> {
    // 1) Try nix-store (fast path)
    let out = Command::new("nix-store")
        .args(["--query", "--deriver"])
        .arg(path)
        .output()
        .context("nix-store --query --deriver failed to start")?;

    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() && s.ends_with(".drv") {
            return Ok(s);
        }
    }

    // 2) Fallback to nix path-info --json (some caches omit Deriver in narinfo)
    let out = Command::new("nix")
        .args(["path-info", "--json"])
        .arg(path)
        .output()
        .context("nix path-info --json failed to start")?;

    if out.status.success() {
        let v: Value =
            serde_json::from_slice(&out.stdout).context("decoding nix path-info JSON")?;
        if let Some(deriver) = v
            .as_array()
            .and_then(|a| a.get(0))
            .and_then(|o| o.get("deriver"))
            .and_then(|d| d.as_str())
        {
            if !deriver.is_empty() && deriver.ends_with(".drv") {
                return Ok(deriver.to_string());
            }
        }
    }

    bail!(
        "deriver unknown for {} (cache may have omitted Deriver metadata)",
        PathBuf::from(path).display(),
    );
}

fn deriver_drv_with_test_fallback(path: &OsStr) -> Result<String> {
    match deriver_drv(path) {
        Ok(drv_path) => Ok(drv_path),
        Err(_) => {
            // In test environments, try to construct a reasonable .drv path
            let path_str = path.to_string_lossy();
            if path_str.contains("nixos-system-") {
                // Try to find a matching .drv in the nix store
                let output = std::process::Command::new("find")
                    .args(["/nix/store", "-name", "*nixos-system*.drv", "-type", "f"])
                    .output()?;

                if output.status.success() {
                    let stderr_str = String::from_utf8_lossy(&output.stdout);
                    if let Some(first_drv) = stderr_str.lines().next() {
                        return Ok(first_drv.to_string());
                    }
                }
            }
            // Last resort: construct a fake .drv path for testing
            Ok(format!("{}.drv", path_str))
        }
    }
}

/// Creates and signs host state and optional, separately collected guest evidence.
async fn create_signed_payload(
    current_system: &OsStr,
    context: &str,
    observations: Vec<cf_protocol::agent::GuestObservation>,
) -> Result<(SystemState, String, String)> {
    let cfg = CrystalForgeConfig::load()?;
    let client_cfg = &cfg.client;
    let hostname = hostname::get()?.to_string_lossy().into_owned();

    let current_system_str = current_system.to_string_lossy();
    let payload = gather_system_state(&hostname, context, current_system_str.as_ref())?;
    let key_bytes = STANDARD
        .decode(fs::read_to_string(&client_cfg.private_key)?.trim())
        .context("failed to decode base64 private key")?;
    let signing_key = SigningKey::from_bytes(
        key_bytes
            .as_slice()
            .try_into()
            .context("expected a 32-byte Ed25519 private key")?,
    );

    let capabilities = runtime_capabilities(OsStr::new("nix")).await;
    let (payload_json, signature_b64) =
        sign_current_system_payload(&payload, &signing_key, capabilities, observations)?;

    Ok((payload, payload_json, signature_b64))
}

// SECURITY: Both state and heartbeat POSTs send these exact signed bytes.
// Capabilities and guest reports must remain inside the signature.
fn sign_current_system_payload(
    payload: &SystemState,
    signing_key: &SigningKey,
    capabilities: cf_protocol::agent::AgentCapabilities,
    guest_observations: Vec<cf_protocol::agent::GuestObservation>,
) -> Result<(String, String)> {
    let payload_json = serde_json::to_string(&cf_protocol::agent::CurrentSystemRequest {
        state: payload,
        capabilities,
        guest_observations,
    })?;
    let signature_b64 = STANDARD.encode(signing_key.sign(payload_json.as_bytes()).to_bytes());
    Ok((payload_json, signature_b64))
}

// SECURITY: Package/version labels cannot establish native Basic protection.
// Probe errors withhold only Basic support; no runtime settings are logged.
async fn runtime_capabilities(program: &OsStr) -> cf_protocol::agent::AgentCapabilities {
    let supports_niks3_basic_read = cf_agent::deployment::agent::probe_nix_read_features(program)
        .await
        .is_ok_and(|features| features.supports_netrc_authority());
    cf_protocol::agent::AgentCapabilities {
        supports_niks3: true,
        supports_niks3_basic_read,
    }
}

/// Posts a signed system state change without retry.
///
/// Probes the read runtime before signing its capabilities.
///
/// # Errors
/// Returns an error if configuration, state collection, signing or the POST
/// fails. Runtime probe failure advertises absent Basic support.
pub async fn post_system_state_change(current_system: &OsStr, context: &str) -> Result<()> {
    let cfg = CrystalForgeConfig::load()?;
    let client_cfg = &cfg.client;

    let (_, payload_json, signature_b64) =
        create_signed_payload(current_system, context, Vec::new()).await?;
    let hostname = hostname::get()?.to_string_lossy().into_owned();

    let client = reqwest::Client::new();
    let (scheme, port_suffix) = match client_cfg.server_port {
        443 => ("https", "".to_string()),
        80 => ("http", "".to_string()),
        port => ("http", format!(":{}", port)),
    };

    let url = format!(
        "{}://{}{}/agent/state",
        scheme, client_cfg.server_host, port_suffix
    );

    info!("Posting state change ({context}) to: {url}");
    let res = client
        .post(url)
        .header("X-Signature", signature_b64)
        .header("X-Key-ID", hostname)
        .body(payload_json)
        .send()
        .await
        .context("failed to send state change POST")?;

    if !res.status().is_success() {
        anyhow::bail!("server responded with {}", res.status());
    }

    Ok(())
}

/// Posts heartbeat to the server with retry (exponential backoff) and returns the
/// `LogResponse` including `heartbeat_interval_secs` when present.
async fn post_heartbeat_with_retry(
    current_system: &OsStr,
    context: &str,
    targets: &[cf_protocol::agent::GuestObservationTarget],
) -> Result<LogResponse> {
    let cfg = CrystalForgeConfig::load()?;
    let client_cfg = &cfg.client;

    let observations = guest_observations::collect(targets).await;
    let (_, payload_json, signature_b64) =
        create_signed_payload(current_system, context, observations).await?;
    let hostname = hostname::get()?.to_string_lossy().into_owned();

    let client = reqwest::Client::new();
    let (scheme, port_suffix) = match client_cfg.server_port {
        443 => ("https", "".to_string()),
        80 => ("http", "".to_string()),
        port => ("http", format!(":{}", port)),
    };

    let url = format!(
        "{}://{}{}/agent/heartbeat",
        scheme, client_cfg.server_host, port_suffix
    );

    let mut last_err: anyhow::Error = anyhow::anyhow!("no attempts made");
    for attempt in 0..=HEARTBEAT_MAX_RETRIES {
        if attempt > 0 {
            let backoff_ms = HEARTBEAT_RETRY_BASE_MS * (1 << (attempt - 1));
            warn!(
                "Heartbeat attempt {attempt}/{HEARTBEAT_MAX_RETRIES} failed, retrying in {backoff_ms}ms"
            );
            sleep(Duration::from_millis(backoff_ms)).await;
        }

        let result = client
            .post(&url)
            .header("X-Signature", &signature_b64)
            .header("X-Key-ID", &hostname)
            .body(payload_json.clone())
            .send()
            .await;

        match result {
            Err(e) => {
                warn!("Heartbeat POST network error (attempt {attempt}): {e}");
                last_err = e.into();
            }
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    warn!(
                        "Heartbeat POST rejected by server (attempt {attempt}): HTTP {status} — {body}"
                    );
                    last_err = anyhow::anyhow!("server responded with {status}: {body}");
                    continue;
                }

                // P2-4: Catch deserialization errors inside the retry loop so they can be retried
                match resp.json::<LogResponse>().await {
                    Ok(log_response) => return Ok(log_response),
                    Err(e) => {
                        warn!("Heartbeat response deserialization failed (attempt {attempt}): {e}");
                        last_err = anyhow::anyhow!("failed to parse LogResponse: {e}");
                        continue;
                    }
                }
            }
        }
    }
    Err(last_err)
}

/// Posts heartbeat and handles deployment responses.
/// Returns HeartbeatResult::Sent on success (with optional interval override) or
/// HeartbeatResult::Failed if all retry attempts were exhausted.
///
/// P1-2: If an interval_tx sender is provided, updates it with the server's interval.
/// Consumes the previous successful pull's guest targets and signs their read-only
/// evidence. A failed pull discards that list so revocation cannot pin reporting
/// to obsolete associations. No synchronous guest refresh is performed.
pub async fn post_system_heartbeat_with_deployment(
    current_system: &OsStr,
    context: &str,
    agent_state: Arc<Mutex<AgentState>>,
    interval_tx: Option<&watch::Sender<u64>>,
) -> Result<HeartbeatResult> {
    info!("Posting heartbeat ({context})");
    // Consume each pull's targets once. If an association was revoked while we
    // collected, a rejected report must not pin all future parent heartbeats to
    // that obsolete list. The next normal pull re-establishes current targets.
    let targets = std::mem::take(&mut agent_state.lock().await.guest_observation_targets);
    let log_response = match post_heartbeat_with_retry(current_system, context, &targets).await {
        Ok(resp) => resp,
        Err(e) => {
            error!("❌ Heartbeat failed after all retries: {e:#}");
            return Ok(HeartbeatResult::Failed);
        }
    };

    let heartbeat_interval_secs = log_response.heartbeat_interval_secs;

    // P1-2: Update shared interval state if server provided override and we have a sender.
    // update_interval only notifies receivers when the value actually changes, so a
    // periodic heartbeat returning the current interval never wakes its own select!.
    if let (Some(interval), Some(tx)) = (heartbeat_interval_secs, interval_tx) {
        update_interval(tx, interval);
    }

    // Process deployment with our deployment manager
    let mut state = agent_state.lock().await;
    state.guest_observation_targets = log_response.guest_observation_targets.clone();
    let (deployment_result, _) = state
        .deployment_manager
        .process_heartbeat_response(log_response)
        .await?;

    match deployment_result {
        DeploymentResult::SuccessFromCache { ref cache_url } => {
            info!(
                "✅ Deployment completed successfully from cache: {}",
                cache_url
            );
            drop(state);
            post_system_state_change(current_system, "cf_deployment").await?;
        }
        DeploymentResult::SuccessLocalBuild => {
            info!("✅ Deployment completed successfully with local build");
            drop(state);
            post_system_state_change(current_system, "cf_deployment").await?;
        }
        DeploymentResult::Started { ref unit_name } => {
            info!("🚀 Deployment started in systemd unit: {}", unit_name);
            info!("   Agent will restart automatically after deployment completes");
        }
        DeploymentResult::Failed {
            ref error,
            ref desired_target,
        } => {
            error!("❌ Deployment failed for {}: {}", desired_target, error);
        }
        DeploymentResult::NoDeploymentNeeded => {
            info!("ℹ️ No deployment needed");
        }
        DeploymentResult::AlreadyOnTarget => {
            info!("ℹ️ Already on target configuration");
        }
    }

    Ok(HeartbeatResult::Sent {
        heartbeat_interval_secs,
    })
}

/// Handles an inotify event for `/run`. Filters to the "current-system" name only,
/// resolves the symlink, and suppresses the heartbeat if the resolved store path
/// has not changed since the last confirmed report (deduplication guard).
///
/// P1-1: Only updates the deduplication state when the server confirms receipt.
/// P1-2: Updates shared interval state via watch channel when provided.
async fn handle_current_system_event(
    name: &OsStr,
    context: &str,
    agent_state: Arc<Mutex<AgentState>>,
    interval_tx: Option<&watch::Sender<u64>>,
) -> Result<Option<u64>> {
    if name != OsStr::new("current-system") {
        return Ok(None);
    }

    let current_system = readlink_path("/run/current-system")?;
    let current_system_str = current_system.to_string_lossy().into_owned();

    info!("[{context}] Current System: {current_system_str}");

    // Deduplication: skip if the store path hasn't changed.
    {
        let state = agent_state.lock().await;
        if state.last_reported_store_path.as_deref() == Some(&current_system_str) {
            info!(
                "[{context}] Store path unchanged ({current_system_str}), suppressing duplicate heartbeat"
            );
            return Ok(None);
        }
    }

    let result = post_system_heartbeat_with_deployment(
        current_system.as_os_str(),
        context,
        agent_state.clone(),
        interval_tx,
    )
    .await?;

    // P1-1: Only update dedup state after confirmed success.
    // If all retries failed, the next inotify event for this path will retry.
    match result {
        HeartbeatResult::Sent {
            heartbeat_interval_secs,
        } => {
            let mut state = agent_state.lock().await;
            state.last_reported_store_path = Some(current_system_str);
            Ok(heartbeat_interval_secs)
        }
        HeartbeatResult::Failed => {
            warn!(
                "[{context}] Heartbeat failed after all retries; dedup state NOT updated. \
                 Next event for this path will retry."
            );
            Ok(None)
        }
    }
}

/// The periodic heartbeat loop. Sleeps for the current interval from the watch
/// channel (with a small random jitter), then posts a heartbeat.
///
/// P1-2 (corrected structure):
/// - **Sleep first, post second.** The startup heartbeat in `watch_system`
///   already covered the initial POST, so the loop never needs an extra
///   leading heartbeat.
/// - `borrow_and_update()` marks the current value as seen so a value sent
///   before the loop's `changed()` await (e.g. by the startup heartbeat)
///   cannot cause a spurious immediate wake-up.
/// - An interval change during the sleep interrupts it and *reschedules* the
///   next heartbeat with the new interval via `continue` — it does NOT post
///   immediately. Combined with `update_interval` (send_if_modified), this
///   prevents the loop from being woken by its own unchanged-interval sends
///   and collapsing into back-to-back heartbeat requests.
async fn run_periodic_heartbeat_loop(
    agent_state: Arc<Mutex<AgentState>>,
    mut interval_rx: watch::Receiver<u64>,
    interval_tx: watch::Sender<u64>,
) -> Result<()> {
    info!(
        "💓 Starting heartbeat loop (interval: {}s)...",
        *interval_rx.borrow()
    );

    loop {
        // borrow_and_update marks the value as seen so changed() below only
        // fires for values sent AFTER this point.
        let current_interval = *interval_rx.borrow_and_update();
        let sleep_secs = jittered_interval(current_interval);
        info!("💓 Next heartbeat in {sleep_secs}s");

        tokio::select! {
            _ = sleep(Duration::from_secs(sleep_secs)) => {
                // Normal expiration: fall through and post the heartbeat.
            }
            changed = interval_rx.changed() => {
                if changed.is_err() {
                    // All senders dropped; shut the loop down cleanly.
                    return Ok(());
                }
                let new_interval = *interval_rx.borrow();
                info!(
                    "💓 Heartbeat interval changed during sleep: {current_interval}s → {new_interval}s (rescheduling)"
                );
                // Reschedule with the new interval; do NOT post immediately.
                continue;
            }
        }

        let current_system = match readlink_path("/run/current-system") {
            Ok(p) => p,
            Err(e) => {
                error!("❌ Failed to read /run/current-system for heartbeat: {e}");
                continue;
            }
        };

        match post_system_heartbeat_with_deployment(
            current_system.as_os_str(),
            "heartbeat",
            agent_state.clone(),
            Some(&interval_tx),
        )
        .await
        {
            Ok(HeartbeatResult::Sent { .. }) => {
                // Any interval override was already applied to the channel via
                // update_interval (which only notifies on real changes).
            }
            Ok(HeartbeatResult::Failed) => {
                // Heartbeat failed after all retries (already logged); retain current interval.
            }
            Err(e) => {
                error!("❌ Heartbeat loop error: {e}");
            }
        }
    }
}

/// Updates the shared interval watch channel, notifying receivers ONLY when the
/// value actually changes. `watch::Sender::send` notifies unconditionally, which
/// would cause the periodic loop's `select!` on `changed()` to wake immediately
/// after every successful heartbeat (a heartbeat storm). `send_if_modified`
/// avoids that by comparing before writing.
fn update_interval(tx: &watch::Sender<u64>, new_interval: u64) {
    tx.send_if_modified(|current| {
        if *current == new_interval {
            false
        } else {
            *current = new_interval;
            true
        }
    });
}

/// Returns `interval_secs` plus a uniform random jitter in `[0, HEARTBEAT_JITTER_MAX_SECS)`.
fn jittered_interval(interval_secs: u64) -> u64 {
    let jitter = rand_jitter();
    interval_secs.saturating_add(jitter)
}

/// Returns a pseudo-random value in `[0, HEARTBEAT_JITTER_MAX_SECS)` using the
/// low bits of the current system time — no external crate required.
fn rand_jitter() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (nanos as u64) % HEARTBEAT_JITTER_MAX_SECS
}

/// Runs the inotify watch loop: watches `/run` for `current-system` changes.
///
/// The startup heartbeat is performed by `watch_system` BEFORE the periodic
/// loop is spawned (so the loop adopts the server-provided interval); this
/// function only handles subsequent inotify events.
///
/// P1-2: Passes the interval sender to event handlers so deployment-triggered
/// heartbeats can update the shared interval state immediately.
async fn watch_for_system_changes(
    inotify: &mut Inotify,
    agent_state: Arc<Mutex<AgentState>>,
    interval_tx: &watch::Sender<u64>,
) -> Result<()> {
    info!("Watching /run for changes to current-system...");

    loop {
        for event in inotify.read_events()? {
            if let Some(name) = event.name {
                // Only log and act when it is actually current-system.
                if name == OsStr::new("current-system") {
                    info!("Detected change to /run/current-system");
                    if let Err(e) = handle_current_system_event(
                        &name,
                        "config_change",
                        agent_state.clone(),
                        Some(interval_tx),
                    )
                    .await
                    {
                        error!("❌ Failed to handle current-system change: {e}");
                    }
                }
            }
        }
    }
}

/// Initializes an inotify watcher on `/run` for "current-system" and records updates
/// to the system state in the database.
///
/// P1-2: Creates a watch channel for the heartbeat interval. The startup heartbeat
/// determines the initial value, which the periodic loop adopts immediately. Both
/// deployment-triggered and periodic heartbeats can update the channel.
pub async fn watch_system(agent_state: Arc<Mutex<AgentState>>) -> Result<()> {
    let mut inotify = Inotify::init(InitFlags::empty())?;
    inotify.add_watch(
        "/run",
        AddWatchFlags::IN_CREATE | AddWatchFlags::IN_MOVED_TO,
    )?;

    // P1-2: Create watch channel with default interval.
    // The startup heartbeat (below) will update it if the server provides an override.
    let (interval_tx, interval_rx) = watch::channel(DEFAULT_HEARTBEAT_INTERVAL_SECS);

    // Informational only: reboot vs agent-restart is classified authoritatively
    // by the SERVER via the persisted boot_id sent in every heartbeat payload.
    // The uptime hint here is a log aid, never a definitive classification.
    {
        let state = agent_state.lock().await;
        if is_reboot_by_uptime(state.startup_uptime_secs) {
            info!(
                "🔄 Agent started shortly after boot (host uptime {}s); server classifies via boot_id",
                state.startup_uptime_secs
            );
        } else {
            info!(
                "🔄 Agent started (host uptime {}s); server classifies restart type via boot_id",
                state.startup_uptime_secs
            );
        }
    }

    // Perform the startup heartbeat BEFORE spawning the periodic loop so the loop
    // adopts the server-provided interval from its very first sleep.
    // handle_current_system_event resolves /run/current-system itself (P2-7: no
    // redundant outer read_link) and logs any failure.
    if let Err(e) = handle_current_system_event(
        OsStr::new("current-system"),
        "startup",
        agent_state.clone(),
        Some(&interval_tx),
    )
    .await
    {
        error!("❌ Startup heartbeat failed: {e}");
    }

    info!(
        "💓 Heartbeat interval after startup: {}s",
        *interval_rx.borrow()
    );

    // Spawn the periodic heartbeat loop with the watch channel. The loop reads
    // the interval from the channel (marked seen via borrow_and_update), so the
    // startup override is adopted for the first sleep with no spurious wake-up.
    tokio::spawn(run_periodic_heartbeat_loop(
        agent_state.clone(),
        interval_rx,
        interval_tx.clone(),
    ));

    // Watch for inotify current-system change events.
    watch_for_system_changes(&mut inotify, agent_state, &interval_tx).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_public_key_matches_rfc8032_test_vector() {
        // RFC 8032 section 7.1, test 1.
        let private_key = "nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=\n";
        assert_eq!(
            agent_public_key(private_key).unwrap(),
            "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
        );
        assert!(agent_public_key("not base64!").is_err());
        assert!(agent_public_key(&STANDARD.encode([1_u8; 16])).is_err());
    }

    /// Writes an executable test fixture without a writable descriptor in this
    /// process; see `cf_agent`'s `test_fixtures` module for the `ETXTBSY` race
    /// this avoids. Binary test modules cannot use library test-only items.
    fn write_executable(path: &std::path::Path, contents: &str) {
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"")
            .arg("write-executable-fixture")
            .arg(contents)
            .arg(path)
            .status()
            .expect("fixture writer child should run");
        assert!(status.success(), "fixture writer child should succeed");
    }

    #[test]
    fn activation_reporting_cli_dispatches_only_the_narrow_helper_mode() {
        fn parse(arguments: &[&str]) -> Result<Option<(String, Option<Uuid>)>> {
            activation_report_target(
                arguments
                    .iter()
                    .map(|argument| std::ffi::OsString::from(*argument)),
            )
        }
        assert_eq!(parse(&[]).unwrap(), None);
        assert_eq!(parse(&["normal-existing-argument"]).unwrap(), None);
        // An older server returns no request ID, so the argument is absent.
        assert_eq!(
            parse(&[
                "--report-activation-result",
                "--target",
                "/nix/store/system"
            ])
            .unwrap(),
            Some(("/nix/store/system".into(), None))
        );
        let id = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        assert_eq!(
            parse(&[
                "--report-activation-result",
                "--target",
                "/nix/store/system",
                "--deployment-id",
                "11111111-2222-4333-8444-555555555555",
            ])
            .unwrap(),
            Some(("/nix/store/system".into(), Some(id)))
        );
        for arguments in [
            vec!["--report-activation-result"],
            vec!["--report-activation-result", "--other", "/nix/store/system"],
            vec![
                "--report-activation-result",
                "--target",
                "/nix/store/system",
                "extra",
            ],
            // A malformed ID or a wrong flag name must not degrade to "no ID".
            vec![
                "--report-activation-result",
                "--target",
                "/nix/store/system",
                "--deployment-id",
                "not-a-uuid",
            ],
            vec![
                "--report-activation-result",
                "--target",
                "/nix/store/system",
                "--request-id",
                "11111111-2222-4333-8444-555555555555",
            ],
        ] {
            assert!(parse(&arguments).is_err());
        }
        use std::os::unix::ffi::OsStringExt;
        assert!(
            activation_report_target([
                "--report-activation-result".into(),
                "--target".into(),
                std::ffi::OsString::from_vec(vec![0xff]),
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn niks3_basic_capability_requires_actual_runtime_setting() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("cf-agent-capability-{}", rand::random::<u64>()));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let program = directory.join("nix");
        for (settings, expected) in [
            (r#"{"require-sigs":{"value":true}}"#, false),
            (r#"{"cf-netrc-authority":{"value":""}}"#, true),
            (r#"{"cf-netrc-authority":{"value":false}}"#, false),
            ("invalid-json-private-diagnostic", false),
        ] {
            write_executable(&program, &format!("#!/bin/sh\nprintf '%s' '{settings}'\n"));
            let capabilities = runtime_capabilities(program.as_os_str()).await;
            assert!(capabilities.supports_niks3);
            assert_eq!(capabilities.supports_niks3_basic_read, expected);
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn niks3_exact_agent_request_body_advertises_capability_inside_signature() {
        use ed25519_dalek::{Signature, Verifier};
        let payload: SystemState = serde_json::from_value(serde_json::json!({
            "hostname": "signed-agent", "change_reason": "startup",
            "store_path": "/nix/store/current", "network_interfaces": "[]"
        }))
        .unwrap();
        let key = SigningKey::from_bytes(&[7; 32]);
        let (body, signature) = sign_current_system_payload(
            &payload,
            &key,
            cf_protocol::agent::AgentCapabilities {
                supports_niks3: true,
                supports_niks3_basic_read: true,
            },
            vec![
                serde_json::from_value(serde_json::json!({
                "guest_id":"00000000-0000-0000-0000-000000000001",
                "guest_identity":"guest", "unit":"microvm@guest.service",
                "unit_active_state":"active", "runner_store_path":null,
                "observed_at":"2026-10-31T12:00:00Z"
                }))
                .unwrap(),
            ],
        )
        .unwrap();
        let decoded = STANDARD.decode(signature).unwrap();
        let signature = Signature::from_slice(&decoded).unwrap();
        key.verifying_key()
            .verify(body.as_bytes(), &signature)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            value["capabilities"],
            serde_json::json!({"supports_niks3": true, "supports_niks3_basic_read": true})
        );
        assert_eq!(value["hostname"], "signed-agent");
        assert_eq!(
            value["guest_observations"][0]["unit_active_state"],
            "active"
        );
        let mut tampered = value.clone();
        tampered["guest_observations"][0]["unit_active_state"] = serde_json::json!("failed");
        assert!(
            key.verifying_key()
                .verify(&serde_json::to_vec(&tampered).unwrap(), &signature)
                .is_err()
        );
        assert!(value.get("state").is_none());
        let old_server: SystemState = serde_json::from_str(&body).unwrap();
        assert_eq!(
            serde_json::to_value(old_server).unwrap(),
            serde_json::to_value(payload).unwrap()
        );
        value["capabilities"]["supports_niks3_basic_read"] = serde_json::json!(false);
        assert!(
            key.verifying_key()
                .verify(&serde_json::to_vec(&value).unwrap(), &signature)
                .is_err()
        );
    }

    #[tokio::test]
    async fn niks3_withheld_target_cannot_trigger_explicit_static_agent_fallback() {
        for cache_type in [
            cf_config::config::CacheType::Nix,
            cf_config::config::CacheType::Niks3,
        ] {
            let mut config = cf_config::config::deployment::DeploymentConfig::default();
            config.cache_type = cache_type;
            config.cache_url = Some("https://static-fallback.example".into());
            config.post_agent_start_deployment_delay = Duration::ZERO;
            let mut manager = AgentDeploymentManager::new(config);
            let (result, interval) = manager
                .process_heartbeat_response(LogResponse {
                    guest_observation_targets: Vec::new(),
                    desired_target: None,
                    runtime_caches: Vec::new(),
                    heartbeat_interval_secs: Some(30),
                })
                .await
                .unwrap();
            assert!(matches!(result, DeploymentResult::NoDeploymentNeeded));
            assert_eq!(interval, Some(30));
        }
    }

    #[test]
    fn jittered_interval_is_at_least_base() {
        let base = 600_u64;
        let result = jittered_interval(base);
        assert!(result >= base, "jitter must not reduce interval below base");
        assert!(
            result < base + HEARTBEAT_JITTER_MAX_SECS,
            "jitter must not exceed max"
        );
    }

    #[test]
    fn rand_jitter_within_bounds() {
        for _ in 0..20 {
            let j = rand_jitter();
            assert!(j < HEARTBEAT_JITTER_MAX_SECS, "jitter {j} exceeds max");
        }
    }

    #[test]
    fn uptime_hint_thresholds() {
        // INFORMATIONAL log hint only: authoritative classification is
        // server-side via boot_id. This just pins the phrasing threshold.
        assert!(is_reboot_by_uptime(60));
        assert!(is_reboot_by_uptime(299));
        assert!(!is_reboot_by_uptime(300));
        assert!(!is_reboot_by_uptime(86400));
    }

    // ─────────────────────────────────────────────────────────────────────
    // Watch channel behavior (P1-2 / heartbeat storm prevention)
    // ─────────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn unchanged_interval_does_not_wake_receiver() {
        let (tx, mut rx) = watch::channel(600u64);
        // Mark the initial value as seen, like the loop's borrow_and_update.
        let _ = *rx.borrow_and_update();

        // Sending the SAME value must not notify: otherwise every successful
        // periodic heartbeat would wake its own select! and cause a storm.
        update_interval(&tx, 600);

        let woke = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        assert!(
            woke.is_err(),
            "unchanged interval must not wake the receiver (heartbeat storm)"
        );
    }

    #[tokio::test]
    async fn changed_interval_wakes_receiver_with_new_value() {
        let (tx, mut rx) = watch::channel(600u64);
        let _ = *rx.borrow_and_update();

        update_interval(&tx, 30);

        let woke = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        assert!(
            woke.is_ok(),
            "a genuinely changed interval must wake the receiver"
        );
        assert_eq!(*rx.borrow_and_update(), 30);
    }

    #[tokio::test]
    async fn value_sent_before_borrow_and_update_is_marked_seen() {
        // Models the startup flow: the startup heartbeat sends the interval
        // BEFORE the periodic loop first reads the channel. borrow_and_update
        // must mark it seen so the loop's first select! does not wake instantly.
        let (tx, mut rx) = watch::channel(600u64);
        update_interval(&tx, 120);

        // Loop adopts the startup value...
        assert_eq!(*rx.borrow_and_update(), 120);

        // ...and does NOT get a spurious wake-up for it.
        let woke = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        assert!(
            woke.is_err(),
            "startup value must be marked seen; no spurious wake-up"
        );
    }

    #[tokio::test]
    async fn interval_change_interrupts_sleep_and_reschedules_without_posting() {
        // Models the loop body: sleep vs changed(). A change during the sleep
        // must take the `changed` branch (reschedule) instead of falling
        // through to the post branch.
        let (tx, mut rx) = watch::channel(600u64);
        let current_interval = *rx.borrow_and_update();
        assert_eq!(current_interval, 600);

        let interrupted = tokio::spawn(async move {
            tokio::select! {
                _ = sleep(Duration::from_secs(current_interval)) => false,
                changed = rx.changed() => {
                    assert!(changed.is_ok());
                    // Reschedule path: the loop would `continue` here, not post.
                    true
                }
            }
        });

        // Change the interval shortly after the sleep starts.
        tokio::time::sleep(Duration::from_millis(20)).await;
        update_interval(&tx, 30);

        let took_reschedule_branch = tokio::time::timeout(Duration::from_secs(2), interrupted)
            .await
            .expect("select must resolve well before the 600s sleep")
            .expect("task must not panic");
        assert!(
            took_reschedule_branch,
            "interval change must interrupt the sleep via the changed() branch"
        );
    }

    #[tokio::test]
    async fn dropped_sender_ends_changed_wait_with_error() {
        // The loop treats a closed channel as shutdown.
        let (tx, mut rx) = watch::channel(600u64);
        let _ = *rx.borrow_and_update();
        drop(tx);
        assert!(
            rx.changed().await.is_err(),
            "changed() must error once all senders are dropped"
        );
    }
}
