//! API data transfer objects for Crystal Forge REST endpoints.
//!
//! These DTOs define the JSON contract between server and clients (web UI, TUI, external).
//! They are intentionally decoupled from database models (`crate::models`) so the API
//! surface can evolve independently of schema migrations.
//!
//! # Naming Conventions
//! - `*Summary` — lightweight aggregate used in list views and dashboards
//! - `*Detail` — full representation used in detail views
//! - `*Count` — numeric breakdown by category

use crate::models::systems::ManagementMode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

#[path = "deployment_failure.rs"]
mod failure_projection;
pub use failure_projection::DeploymentFailureView;
pub(crate) use failure_projection::{
    failure_metadata, normalize_reported_failure, project_failure,
};

/// Tri-state value for PATCH-style update payloads.
///
/// JSON cannot, with a plain `Option<T>`, distinguish "field omitted" from
/// "field explicitly null". For update endpoints that means an older/partial
/// client omitting a field would be indistinguishable from a request asking to
/// clear it — silently wiping persisted data.
///
/// `FieldUpdate` makes the three cases explicit:
/// - field omitted        → [`FieldUpdate::Unset`]   (preserve existing value)
/// - field present as null → [`FieldUpdate::Clear`]   (set to NULL)
/// - field present + value → [`FieldUpdate::Set`]     (write the value)
///
/// `#[serde(default)]` on the containing field maps an omitted key to `Unset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldUpdate<T> {
    /// Field was not present in the payload; leave the stored value unchanged.
    Unset,
    /// Field was present and explicitly null; clear the stored value.
    Clear,
    /// Field was present with a value; write it.
    Set(T),
}

impl<T> Default for FieldUpdate<T> {
    fn default() -> Self {
        FieldUpdate::Unset
    }
}

impl<T> FieldUpdate<T> {
    /// Returns true when the payload omitted this field entirely.
    pub fn is_unset(&self) -> bool {
        matches!(self, FieldUpdate::Unset)
    }
}

impl<'de, T> Deserialize<'de> for FieldUpdate<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // A present key (even `null`) reaches this deserializer; an omitted key
        // is handled by `#[serde(default)]` on the field, which yields `Unset`.
        let value = Option::<T>::deserialize(deserializer)?;
        Ok(match value {
            Some(inner) => FieldUpdate::Set(inner),
            None => FieldUpdate::Clear,
        })
    }
}

impl<T> Serialize for FieldUpdate<T>
where
    T: Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Serialize transparently as `null` / value. `Unset` serializes as
        // `null`; callers that must omit the key should skip it explicitly.
        match self {
            FieldUpdate::Set(value) => serializer.serialize_some(value),
            FieldUpdate::Unset | FieldUpdate::Clear => serializer.serialize_none(),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Common Enums
// ─────────────────────────────────────────────────────────────────────────────

/// Reports operational health from the Systems views.
///
/// Managed machines use the view's heartbeat and operational classifications.
/// Nonmanaged registrations report [`Self::Unknown`], not an offline machine.
/// This status does not establish configuration or Current CVE evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// Reports a managed machine in the healthy operational category.
    Healthy,
    /// Reports a managed machine requiring operational review.
    Warning,
    /// Reports a managed machine in the critical operational category.
    Critical,
    /// Reports a managed machine with an absent or overdue heartbeat.
    Offline,
    /// Reports unavailable or inapplicable runtime health, not an outage.
    Unknown,
}

/// Deployment status relative to the latest available commit.
///
/// Derived from `view_system_deployment_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentStatus {
    UpToDate,
    Behind,
    Ahead,
    NeverDeployed,
    NoCommitsAvailable,
    Unknown,
}

/// CVE severity level derived from CVSS v3 score thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CveSeverity {
    Critical,
    High,
    Medium,
    Low,
    /// Reports that no normalized CVSS severity is available.
    Unknown,
}

/// Pipeline stage for a NixOS system's build/deploy lifecycle.
///
/// Derived from `view_nixos_pipeline_latest_with_deploy.inferred_stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStage {
    DryRun,
    ReadyForBuild,
    Building,
    BuildComplete,
    ReadyForDeploy,
    Unknown,
}

/// Build status for a commit/derivation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStatus {
    /// No build in progress or queued.
    Idle,
    /// Build is queued and waiting for a worker.
    Queued,
    /// Build is currently in progress.
    Building,
    /// Cancel requested; waiting for builder to stop the nix process.
    Cancelling,
    /// Build was cancelled (terminal).
    Cancelled,
    /// Build completed successfully.
    Complete,
    /// Build failed.
    Failed,
}

// ─────────────────────────────────────────────────────────────────────────────
// Dashboard DTOs — GET /api/v1/dashboard/summary
// ─────────────────────────────────────────────────────────────────────────────

/// Top-level dashboard response aggregating fleet-wide metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSummary {
    /// Partitions active managed machines by health status.
    pub fleet_health: FleetHealthSummary,

    /// Partitions active managed machines by deployment status.
    pub deployment_status: DeploymentStatusSummary,

    /// Sums distinct Current-authorized CVEs per active managed machine.
    pub cve_summary: CveSummary,

    /// Counts active managed machines; equals both operational partitions.
    pub total_systems: i64,

    /// Number of active builds (in-progress derivations).
    pub active_builds: i64,

    /// Summary of builds in progress and queued.
    pub build_queue: Option<BuildQueueSummary>,

    /// Health derived from configured destinations and persisted push jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_health: Option<CacheHealthSummary>,

    /// Recent deployment events (newest first, capped).
    pub recent_deployments: Vec<RecentDeployment>,

    /// Server timestamp for cache-freshness.
    pub timestamp: DateTime<Utc>,
}

/// Counts active managed machines grouped by health status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetHealthSummary {
    pub healthy: i64,
    pub warning: i64,
    pub critical: i64,
    pub offline: i64,
}

impl FleetHealthSummary {
    /// Total across all health categories.
    pub fn total(&self) -> i64 {
        self.healthy + self.warning + self.critical + self.offline
    }
}

/// Counts active managed machines grouped by deployment status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentStatusSummary {
    pub up_to_date: i64,
    pub behind: i64,
    pub never_deployed: i64,
    pub unknown: i64,
}

impl DeploymentStatusSummary {
    /// Total across all deployment categories.
    pub fn total(&self) -> i64 {
        self.up_to_date + self.behind + self.never_deployed + self.unknown
    }
}

/// Fleet-wide CVE vulnerability counts by severity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveSummary {
    pub critical: i64,
    pub high: i64,
    pub medium: i64,
    pub low: i64,
}

impl CveSummary {
    /// Total vulnerabilities across all severities.
    pub fn total(&self) -> i64 {
        self.critical + self.high + self.medium + self.low
    }
}

/// Admin-only CVE dashboard fleet summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveDashboardSummary {
    pub total_open: i64,
    pub severity: CveSummary,
    pub affected_systems: i64,
    pub new_cves_last_7_days: i64,
    pub oldest_cve_age_days: Option<i64>,
}

/// Top-affected system entry for the CVE dashboard visualization.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveDashboardTopSystem {
    pub system_id: Uuid,
    pub hostname: String,
    pub total_cves: i64,
    pub critical_cves: i64,
    pub high_cves: i64,
    pub medium_cves: i64,
    pub low_cves: i64,
    /// Days since the last CVE scan (None if never scanned).
    pub days_since_scan: Option<i64>,
    /// Timestamp of the last completed scan.
    pub last_cve_scan: Option<DateTime<Utc>>,
}

/// Scan freshness/coverage row per system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveScanFreshnessRow {
    pub system_id: Uuid,
    pub hostname: String,
    /// Days since last scan, or None if never scanned.
    pub days_since_scan: Option<i64>,
    pub last_cve_scan: Option<DateTime<Utc>>,
    /// Total CVEs found in the last scan.
    pub total_cves: i64,
}

/// Reports the persisted scan schedule, including post-build recovery policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanSchedulePolicyResponse {
    pub on_build: bool,
    pub deployed_interval: String,
    pub recent_interval: String,
    pub archived_interval: String,
    pub archived_enabled: bool,
    pub rebuild_to_scan: bool,
    /// Positive hours or days during which a completed build can be recovered.
    pub post_build_recovery_window: String,
    pub updated_at: DateTime<Utc>,
}

/// Changes scan cadence without resetting an omitted recovery-window setting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateScanSchedulePolicyRequest {
    pub on_build: bool,
    pub deployed_interval: String,
    pub recent_interval: String,
    pub archived_interval: String,
    pub archived_enabled: bool,
    pub rebuild_to_scan: bool,
    /// Omission keeps the persisted recovery window, including on older clients.
    pub post_build_recovery_window: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningStatsResponse {
    /// Counts execution-owned scans.
    pub scanning: i64,
    /// Counts runnable scans waiting for a worker claim.
    pub queued: i64,
    /// Counts scans waiting for an exact build output.
    pub awaiting_build: i64,
    /// Counts scans waiting for an exact cache closure.
    pub awaiting_closure: i64,
    /// Counts completed evidence older than the deployed freshness interval.
    pub stale: i64,
    /// Counts NixOS derivations without completed scan evidence.
    pub never_scanned: i64,
    /// Counts derivations whose latest lifecycle failed.
    pub failed: i64,
    /// Reports the percentage of NixOS derivations with completed evidence.
    pub coverage_percent: i64,
}

/// Returns an archive-aware page of exact scan lifecycle rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningScanRecordsResponse {
    /// Contains deterministically ordered scan lifecycle rows.
    pub items: Vec<ScanningScanRecordResponse>,
    /// Counts matching rows before archive filtering and response limiting.
    pub total: i64,
    /// Counts archived matching rows omitted from this response.
    pub hidden_archived: i64,
    /// Is true when another request-bound keyset page exists.
    pub has_more: bool,
    /// Continues after the last returned stable scan identity.
    pub next_cursor: Option<String>,
}

/// Describes one exact persisted scan lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningScanRecordResponse {
    /// Contains sorted distinct active registration modes for the exact
    /// flake/configuration. System-scoped history includes only that resource.
    /// An empty list means no active matching registration; it is not managed.
    #[serde(default)]
    pub management_modes: Vec<ManagementMode>,
    /// Identifies the immutable scan lifecycle.
    pub scan_id: Uuid,
    /// Identifies the exact derivation.
    pub derivation_id: i32,
    /// Contains the configuration name.
    pub hostname: String,
    /// Contains the flake name when available.
    pub flake_name: Option<String>,
    /// Contains the exact commit hash when available.
    pub commit_hash: Option<String>,
    /// Is true when the derivation is the exact current deployment of an
    /// active managed system with matching flake and configuration identity.
    pub is_current: bool,
    /// Is true when the derivation belongs to the position-0 commit in its
    /// flake's ready branch snapshot.
    pub is_latest_per_flake: bool,
    /// Contains the persisted lifecycle status.
    pub status: String,
    /// Contains canonical trigger presentation while preserving unknown values.
    pub source_trigger: Option<String>,
    /// Contains lifecycle creation time.
    pub created_at: DateTime<Utc>,
    /// Contains requested schedule time when available.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// Contains authoritative execution start time when execution began.
    pub started_at: Option<DateTime<Utc>>,
    /// Contains terminal time when available.
    pub completed_at: Option<DateTime<Utc>>,
    /// Contains the scanner implementation name.
    pub scanner_name: String,
    /// Contains scanner version when known.
    pub scanner_version: Option<String>,
    /// Contains bounded executor identity suitable for administration.
    pub executor: Option<String>,
    /// Contains a bounded redacted failure summary.
    pub failure: Option<String>,
    /// Explains why a waiting lifecycle is not runnable.
    pub wait_reason: Option<String>,
    /// Counts examined packages.
    pub total_packages: i32,
    /// Counts all vulnerability findings.
    pub total_vulnerabilities: i32,
    /// Counts critical findings.
    pub critical_count: i32,
    /// Counts high findings.
    pub high_count: i32,
    /// Counts medium findings.
    pub medium_count: i32,
    /// Counts low findings.
    pub low_count: i32,
    /// Contains scanner duration in milliseconds when recorded.
    pub scan_duration_ms: Option<i32>,
    /// Counts execution attempts.
    pub attempts: i32,
    /// Contains archive time when the row is archived.
    pub archived_at: Option<DateTime<Utc>>,
    /// Is false because current scan ownership has no safe cancellation API.
    pub cancellable: bool,
}

/// Requests one idempotent bounded archive-state operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateScanningArchiveRequest {
    /// Selects terminal scan rows. The server accepts at most 100 unique IDs.
    pub scan_ids: Vec<Uuid>,
    /// Archives rows when true and restores rows when false.
    pub archived: bool,
}

/// Reports the result of an archive-state operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateScanningArchiveResponse {
    /// Counts unique requested scan identities.
    pub requested: usize,
    /// Counts archive metadata rows inserted or removed.
    pub changed: u64,
    /// Contains the requested resulting archive state.
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningQueueItemResponse {
    /// Contains sorted distinct active registration modes for this exact
    /// flake/configuration, or only the selected resource for system history.
    /// An empty list means no active matching registration; it is not managed.
    #[serde(default)]
    pub management_modes: Vec<ManagementMode>,
    /// Identifies the exact derivation represented by the row.
    pub derivation_id: i32,
    /// Is `true` when the derivation has a built store path that can be scanned.
    pub rescan_eligible: bool,
    /// Is absent when the exact derivation has never been scanned.
    pub scan_id: Option<Uuid>,
    pub hostname: String,
    pub flake_name: Option<String>,
    pub commit_hash: Option<String>,
    pub status: String,
    pub completed_at: Option<DateTime<Utc>>,
    pub scheduled_at: Option<DateTime<Utc>>,
    pub critical_count: i32,
    pub high_count: i32,
    pub medium_count: i32,
    /// Contains the scan-age class, not runtime authority: `deployed`, `recent`,
    /// `archived`, or `never_scanned` for an unscanned deployed derivation.
    pub freshness: String,
    /// Is true only for an exact active managed runtime deployment.
    pub is_current: bool,
    /// True when this derivation's commit is position-0 in the ready branch
    /// snapshot for its flake.
    #[serde(default)]
    pub is_latest_per_flake: bool,
    /// Identifies the persisted source that created the latest scan lifecycle.
    pub source_trigger: Option<String>,
}

/// Paginated deployed configurations response (AC #37).
///
/// `has_more` is `true` when the returned list was capped by the server's limit
/// and more rows exist. Callers must not present a capped result as complete.
/// Use `next_cursor` with a subsequent request to load the next page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningDeployedResponse {
    pub items: Vec<ScanningQueueItemResponse>,
    /// Total deployed configurations known to the server.
    pub total: i64,
    /// True when `items.len() < total`.
    pub has_more: bool,
    /// Opaque cursor for the next page. Pass as `?after=<value>` in the next
    /// request. `None` when this is the last page.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningSystemsItemResponse {
    /// Contains this registered resource's mode. `system_id`, `hostname` and
    /// `environment` identify the registration, not an arbitrary artifact owner.
    #[serde(default)]
    pub management_mode: ManagementMode,
    pub system_id: Uuid,
    pub hostname: String,
    pub flake_name: Option<String>,
    pub environment: Option<String>,
    pub total_configs: i64,
    pub scanned: i64,
    pub stale: i64,
    pub needs_build: i64,
    pub unscanned: i64,
    pub current_crit: i64,
    pub current_high: i64,
    pub current_medium: i64,
    pub current_low: i64,
    /// Identifies exact schema-1 evidence for the current deployment.
    pub current_scan_id: Option<Uuid>,
    /// Is true when completed evidence exists only for non-current revisions.
    pub historical_evidence: bool,
    /// Identifies the derivation in the system's latest reported store path.
    pub current_derivation_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningActivityItemResponse {
    pub at: Option<DateTime<Utc>>,
    pub name: String,
    pub event: String,
    pub detail: String,
    pub status: String,
}

/// Returns bounded operational diagnostics for one exact CVE scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningScanDetailResponse {
    /// Exact scan identity requested by the administrator.
    pub scan_id: Uuid,
    /// Identifies the exact derivation scanned.
    pub derivation_id: i32,
    /// Contains the configuration identity.
    pub hostname: String,
    /// Contains the owning flake name when available.
    pub flake_name: Option<String>,
    /// Contains the exact commit hash when available.
    pub commit_hash: Option<String>,
    /// Current scan lifecycle status.
    pub status: String,
    /// Scanner implementation name recorded on the scan.
    pub scanner_name: String,
    /// Scanner version recorded for the execution, when available.
    pub scanner_version: Option<String>,
    /// Durable trigger provenance for the scan.
    pub source_trigger: Option<String>,
    /// Contains lifecycle creation time.
    pub created_at: DateTime<Utc>,
    /// Contains requested schedule time when available.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// Contains authoritative execution start time when execution began.
    pub started_at: Option<DateTime<Utc>>,
    /// Contains terminal time when available.
    pub completed_at: Option<DateTime<Utc>>,
    /// Contains scanner duration in milliseconds when recorded.
    pub scan_duration_ms: Option<i32>,
    /// Counts execution attempts.
    pub attempts: i32,
    /// Counts examined packages.
    pub total_packages: i32,
    /// Counts all vulnerability findings.
    pub total_vulnerabilities: i32,
    /// Counts critical findings.
    pub critical_count: i32,
    /// Counts high findings.
    pub high_count: i32,
    /// Counts medium findings.
    pub medium_count: i32,
    /// Counts low findings.
    pub low_count: i32,
    /// Contains a bounded redacted failure summary.
    pub failure: Option<String>,
    /// Explains why this lifecycle is waiting.
    pub wait_reason: Option<String>,
    /// Identifies the build attempt most directly associated with this scan.
    pub build_job_id: Option<Uuid>,
    /// Contains that build attempt's current lifecycle status.
    pub build_status: Option<String>,
    /// Contains bounded executor identity suitable for administration.
    pub executor: Option<String>,
    /// Contains archive time when hidden by an administrator.
    pub archived_at: Option<DateTime<Utc>>,
    /// Is false because current scan ownership has no safe cancellation API.
    pub cancellable: bool,
    /// Chronologically ordered diagnostic events, bounded by the API limit.
    pub events: Vec<ScanningScanDiagnosticEventResponse>,
    /// Is `true` when more persisted events exist than this fixed response.
    pub truncated: bool,
}

/// Describes one immutable execution-attempt diagnostic event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanningScanDiagnosticEventResponse {
    /// Immutable database identity used for stable client row identity.
    pub id: i64,
    /// Immutable execution token for the attempt that produced the event.
    pub execution_id: Uuid,
    /// One-based attempt number recorded when the event was persisted.
    pub attempt_number: i32,
    /// Time at which the worker observed the event.
    pub occurred_at: DateTime<Utc>,
    /// Normalized event severity.
    pub level: String,
    /// Normalized component that produced the event.
    pub source: String,
    /// Lifecycle or output event kind.
    pub event_type: String,
    /// Redacted bounded diagnostic text.
    pub message: String,
    /// Is `true` when output was omitted at a capture or persistence bound.
    pub truncated: bool,
}

/// A single CVE row for dashboard drill-down views.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveDashboardVulnerability {
    pub system_id: Uuid,
    pub hostname: String,
    pub cve_id: String,
    pub severity: CveSeverity,
    pub cvss_score: Option<f64>,
    pub package_name: String,
    pub installed_version: String,
    pub fixed_version: Option<String>,
    pub first_seen: Option<DateTime<Utc>>,
    pub status: String,
}

/// CVE entry for a specific system drill-down.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemVulnerability {
    pub cve_id: String,
    pub severity: CveSeverity,
    pub cvss_score: Option<f64>,
    pub description: String,
    pub package_name: String,
    pub installed_version: String,
    pub fixed_version: Option<String>,
    pub first_seen: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub status: String,
    #[serde(default)]
    pub justification_category: Option<String>,
    #[serde(default)]
    pub justification_reason: Option<String>,
    #[serde(default)]
    pub justification_updated_at: Option<DateTime<Utc>>,
    /// Provides bounded server-issued exact-evidence remediation context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<crate::models::poam::CvePoamRelationship>,
}

/// Identifies one stable system CVE inventory row.
///
/// Package version and observed derivation path are evidence context. They are
/// not part of this identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryRowIdentity {
    /// Gives the canonical CVE identifier.
    pub canonical_cve_id: String,
    /// Gives the canonical package name.
    pub canonical_package_name: String,
}

/// Contains one vulnerability from a bounded system inventory page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveInventoryVulnerability {
    /// Gives the stable row identity used by pagination and remediation lookup.
    pub stable_identity: SystemCveInventoryRowIdentity,
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package name independent of scanner display text.
    pub canonical_package_name: String,
    /// Gives the normalized CVSS severity.
    pub severity: CveSeverity,
    /// Gives the current CVSS v3 score when available.
    pub cvss_score: Option<f64>,
    /// Gives the current CVE description.
    pub description: String,
    /// Gives the package name emitted by the selected evidence source.
    pub package_name: String,
    /// Gives the installed version emitted by the selected evidence source.
    pub installed_version: String,
    /// Gives the known fixed version when available.
    pub fixed_version: Option<String>,
    /// Gives the selected scan completion time when available.
    pub first_seen: Option<DateTime<Utc>>,
    /// Gives the CVE publication time when available.
    pub published_at: Option<DateTime<Utc>>,
    /// Gives the truthful fix status, either `open` or `fix_available`.
    pub status: String,
    /// Gives the applicable justification category when present.
    pub justification_category: Option<String>,
    /// Gives the applicable justification reason when present.
    pub justification_reason: Option<String>,
    /// Gives the applicable justification update time when present.
    pub justification_updated_at: Option<DateTime<Utc>>,
    /// Provides exact remediation context only for an exact row on this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<crate::models::poam::CvePoamRelationship>,
    /// Gives the host-precedence effective triage state, `accepted` or
    /// `scheduled`, for an exact row of a mutable page. `None` means OPEN, or
    /// that the page is read-only and no triage state applies. A scheduled
    /// environment default counts only when it is coherent for current exact
    /// subjects (`cve_coherent_environment_disposition_state`). This is a
    /// selection aid; the per-row triage detail remains authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_state: Option<String>,
}

/// Identifies the evidence authority used for a system CVE inventory read.
///
/// # Invariants
///
/// A `current` selection produces `Exact`, `MappedRunning`, or `NoScan`. `Legacy` is
/// reachable only from a historical selection, is always read-only, and never
/// describes the running deployment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveInventoryAuthority {
    /// Uses immutable schema-1 observations for the exact selected derivation.
    #[default]
    Exact,
    /// Displays a running scan without actionable Current CVE authority.
    /// Compatibility clients must not treat this tier as mutation authority.
    MappedRunning,
    /// Uses a completed historical scan for an explicitly selected past target.
    Legacy,
    /// Reports that no completed scan is usable for inventory display.
    NoScan,
}

/// Reports the first prerequisite that prevented exact CVE authority.
///
/// Retained-generation and snapshot variants preserve responses from older
/// servers. Missing Config artifact proof alone does not prevent exact Current
/// CVE authority on this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactCveAuthorityFailureReason {
    /// The latest system state has no usable generation or store path.
    MissingCurrentGeneration,
    /// The agent did not verify that the generation owns the current store path.
    CurrentStoreMismatch,
    /// No retained snapshot binds the latest reported generation.
    RetainedGenerationUnavailable,
    /// The retained generation binds a different store path.
    RetainedStoreMismatch,
    /// The retained generation lineage is not verified.
    LineageUnverified,
    /// The retained evaluation snapshot is missing or unavailable.
    SnapshotUnavailable,
    /// The retained evaluation snapshot uses an unsupported integrity version.
    SnapshotUnsupported,
    /// The retained generation does not bind a matching NixOS derivation.
    ExactDerivationUnavailable,
    /// The exact derivation has no completed schema-1 CVE scan.
    NoSchema1CurrentScan,
}

/// Reports the explicit `current` selection state of one inventory read.
///
/// This state is present only when the request selected
/// [`SystemCveInventorySelection::Current`]. It is absent for every historical
/// selection because a historical selection never claims current authority.
///
/// # States
///
/// - [`Self::ExactCurrentScan`]: The server proved the exact authorized current
///   derivation and returned its newest completed schema-1 scan. The response is
///   mutable and can authorize triage.
/// - [`Self::MappedRunningReadOnlyScan`]: A compatibility read-only state.
///   Missing retained lineage alone does not require this state when exact
///   observed Current CVE authority is established.
/// - [`Self::NoCurrentScan`] and [`Self::MappedRunningNoScan`]: One scoped
///   derivation is known but no completed schema-1 scan exists.
/// - [`Self::NoRunningReport`], [`Self::InvalidRunningReport`],
///   [`Self::UnmappedRunning`], and [`Self::AmbiguousRunning`] distinguish
///   missing, contradictory, unmatched, and non-unique latest observations.
/// - [`Self::CurrentAuthorityUnavailable`]: A compatibility state used by
///   earlier servers; it never grants remediation authority.
///
/// # Invariants
///
/// A `current` response never contains findings from another derivation's scan.
/// Only [`Self::ExactCurrentScan`] may authorize remediation. Every no-scan
/// state has no source and no rows. Neither an evidence source nor matching
/// output alone grants mutation authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveCurrentAuthorityState {
    /// Returns the newest completed schema-1 scan for the exact current
    /// derivation.
    ExactCurrentScan,
    /// Shows a compatibility read-only running scan without Current authority.
    MappedRunningReadOnlyScan,
    /// The mapped running derivation has no eligible completed schema-1 scan.
    MappedRunningNoScan,
    /// No system state report exists for the registered hostname.
    NoRunningReport,
    /// The latest report has no usable store path or contradicts its identity.
    InvalidRunningReport,
    /// The latest reported output has no registered-flake/configuration target.
    UnmappedRunning,
    /// More than one scoped derivation matches the latest reported output.
    AmbiguousRunning,
    /// Reports that the exact current derivation has no completed schema-1 scan.
    NoCurrentScan,
    /// Reports that current identity or current authority could not be proven.
    CurrentAuthorityUnavailable,
}

/// Describes a uniquely identified reported running target without granting
/// retained deployment authority. CVE mutation still requires its completed
/// exact schema-1 scan and the actor's normal scope authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveRunningTarget {
    /// Contains `physical_artifact` for mapped artifact provenance, not runtime
    /// Git attribution. Older responses can omit this additive discriminator.
    #[serde(default)]
    pub source_kind: Option<String>,
    /// Identifies the mapped physical artifact's actual evidence source.
    pub derivation_id: i32,
    /// Gives a generation only when the latest report binds it to the output.
    pub generation: Option<i32>,
    /// Gives this artifact source's full registered commit hash. This is not a
    /// claim that an unknown runtime runs the latest evaluated Git revision.
    pub commit_hash: String,
    /// Gives the latest report's timestamp, not an inferred deployment time.
    pub reported_at: DateTime<Utc>,
}

/// Gives provenance for the scan selected by a system inventory read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventorySource {
    /// Identifies the selected scan.
    pub scan_id: Uuid,
    /// Gives the scanner implementation name recorded at completion.
    pub scanner_name: String,
    /// Gives the scanner implementation version when the scan recorded one.
    pub scanner_version: Option<String>,
    /// Gives the real scan completion time.
    pub completed_at: DateTime<Utc>,
}

/// Describes the newest CVE scan attempt for one validated exact derivation.
///
/// An attempt is independent of the completed [`SystemCveInventorySource`]. A
/// failed or active attempt does not replace completed evidence or grant write
/// authority. `created_at` may be absent on older persisted scan rows; ties and
/// absent timestamps are resolved by scan ID after timestamp ordering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryAttempt {
    /// Identifies the scan attempt, not necessarily the completed source.
    pub scan_id: Uuid,
    /// Binds this attempt to the server-validated selected derivation.
    pub derivation_id: i32,
    /// Gives the persisted scan lifecycle status without promoting it to evidence.
    pub status: String,
    /// Gives the creation time used to order attempts when present.
    pub created_at: Option<DateTime<Utc>>,
}

/// Selects one server-authorized system CVE inventory target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemCveInventorySelection {
    /// Resolves the latest reported running output. Read-only mapped evidence
    /// does not relax the separate exact-current mutation proof.
    #[default]
    Current,
    /// Resolves one retained generation by its server-issued row identity.
    RetainedGeneration {
        /// Identifies `evaluation_generation_snapshots.id` for this system.
        generation_snapshot_id: Uuid,
    },
    /// Resolves one derivation after validating system flake and configuration.
    ExactDerivation {
        /// Identifies a derivation authorized for this system.
        derivation_id: i32,
    },
}

impl SystemCveInventorySelection {
    /// Parses the shared system inventory target query syntax.
    ///
    /// # Errors
    ///
    /// Returns a static client-facing message when the target and target
    /// identity do not form a supported selection.
    pub(crate) fn from_target_params(
        target: Option<&str>,
        target_id: Option<&str>,
    ) -> Result<Self, &'static str> {
        match (target.unwrap_or("current"), target_id) {
            ("current", None) => Ok(Self::Current),
            ("retained_generation", Some(value)) => Uuid::parse_str(value)
                .map(|generation_snapshot_id| Self::RetainedGeneration {
                    generation_snapshot_id,
                })
                .map_err(|_| "target_id must be a retained generation UUID"),
            ("exact_derivation", Some(value)) => value
                .parse::<i32>()
                .ok()
                .filter(|value| *value > 0)
                .map(|derivation_id| Self::ExactDerivation { derivation_id })
                .ok_or("target_id must be a positive derivation integer"),
            ("current", Some(_)) => Err("current target must not include target_id"),
            ("retained_generation" | "exact_derivation", None) => {
                Err("historical target requires target_id")
            }
            _ => Err("target must be current, retained_generation, or exact_derivation"),
        }
    }
}

/// Identifies how the selected scan's finding membership is represented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveEvidenceRepresentation {
    /// Reads immutable schema-1 observation rows.
    Schema1Observations,
    /// Reads the schema-0 compatibility projection.
    Schema0Projection,
}

/// Describes one server-owned inventory target candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveInventoryCandidate {
    /// Gives the stable selector that the server will revalidate on read.
    pub selection: SystemCveInventorySelection,
    /// Gives a retained generation number when applicable.
    pub generation: Option<i32>,
    /// Gives the exact commit hash when known.
    pub commit_hash: Option<String>,
    /// Gives the authorized derivation identity when available.
    pub derivation_id: Option<i32>,
    /// Is true only for the current deployment candidate.
    pub is_current: bool,
    /// Is true when the candidate belongs to the ready branch-head commit.
    pub is_latest_per_flake: bool,
    /// Gives the latest completed scan when one exists.
    pub source: Option<SystemCveInventorySource>,
    /// Gives the selected scan representation when one exists.
    pub evidence_representation: Option<SystemCveEvidenceRepresentation>,
    /// Is true when a completed scan is available for this target.
    pub scan_available: bool,
    /// Is true for every non-current target.
    pub read_only: bool,
}

/// Returns server-owned generation and derivation candidates for future UI use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveInventoryCandidatesResponse {
    /// Contains deterministic factual candidates. Logical generation and
    /// derivation identities remain distinct when both describe one artifact.
    pub items: Vec<SystemCveInventoryCandidate>,
}

/// Counts severities over the same filtered scope as inventory totals.
///
/// The counts include the active severity filter. They are not an
/// own-filter-excluding facet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventorySeverityCounts {
    /// Counts critical findings.
    pub critical: i64,
    /// Counts high findings.
    pub high: i64,
    /// Counts medium findings.
    pub medium: i64,
    /// Counts low findings.
    pub low: i64,
    /// Counts findings without a CVSS severity.
    pub unknown: i64,
}

/// Contains authoritative totals for the complete filtered inventory source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryMetadata {
    /// Counts stable CVE and canonical-package identities.
    pub total_findings: i64,
    /// Counts distinct canonical CVE identifiers.
    pub total_cves: i64,
    /// Counts distinct canonical package names.
    pub total_packages: i64,
    /// Counts severities over the same active filter scope.
    pub severity: SystemCveInventorySeverityCounts,
    /// Counts distinct critical CVE IDs in the complete active filter scope.
    ///
    /// Absent when no completed source exists. Unlike `severity.critical`,
    /// this count does not count the same CVE once for each affected package.
    pub cve_critical: Option<i64>,
    /// Counts distinct high CVE IDs in the complete active filter scope.
    ///
    /// Absent when no completed source exists.
    pub cve_high: Option<i64>,
}

/// Defines bounded filters and keyset position for a system inventory read.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SystemCveInventoryParams {
    /// Limits the page to 1 through 500 rows. The default is 100 rows.
    pub limit: Option<u16>,
    /// Continues after an opaque server-issued cursor.
    pub after: Option<String>,
    /// Searches canonical CVE, canonical package, observed package, and version.
    /// The normalized search is limited to 200 Unicode scalar values.
    pub q: Option<String>,
    /// Selects comma-separated severities from critical, high, medium, low, and
    /// unknown.
    pub severity: Option<String>,
    /// Selects comma-separated truthful fix states from open and fix_available.
    pub status: Option<String>,
    /// Selects `current`, `retained_generation`, or `exact_derivation`.
    pub target: Option<String>,
    /// Gives the UUID or integer identity required by a historical target.
    pub target_id: Option<String>,
}

/// Returns one complete non-unioned CVE inventory source for a system.
///
/// This compatibility endpoint always reads the `current` selection.
/// `Exact` takes precedence even when `vulnerabilities` is empty. Inventory
/// authority does not redefine the ordinary system justification API. `NoScan`
/// has no source and no rows. The legacy endpoint returns at most 1,000 rows and
/// returns HTTP 400 when the complete inventory exceeds that bound. For client
/// compatibility, the legacy handler maps unknown source severities to `low`
/// before it constructs this DTO.
///
/// # Invariants
///
/// A `current` read never returns `Legacy` authority. `MappedRunning` contains
/// only the uniquely mapped running derivation's own schema-1 scan, without
/// remediation context; clients that do not understand this enum variant fail
/// to deserialize rather than treating it as fully authoritative `Exact`.
/// Unmapped and source-less states have no findings and never claim clean.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveInventoryResponse {
    /// Identifies the authority selected for this response.
    pub authority: SystemCveInventoryAuthority,
    /// Reports why exact authority was unavailable for a fallback response.
    pub exact_authority_failure: Option<ExactCveAuthorityFailureReason>,
    /// Gives the selected scan provenance, including for a clean scan.
    pub source: Option<SystemCveInventorySource>,
    /// Reports the explicit `current` state. Older clients may ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_state: Option<SystemCveCurrentAuthorityState>,
    /// Identifies the latest uniquely mapped running target, if one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_target: Option<SystemCveRunningTarget>,
    /// Contains all findings from only the selected source.
    pub vulnerabilities: Vec<SystemVulnerability>,
}

/// Returns one bounded page from a non-unioned system CVE inventory source.
///
/// The response metadata covers the complete filtered scope. Clients must
/// restart from the first page after an `inventory_changed` conflict.
///
/// # Selection contract
///
/// A `current` selection first maps the latest reported output within the
/// registered flake and effective configuration. It returns the selected
/// derivation's newest completed schema-1 scan. `Exact` requires strict
/// retained proof; `MappedRunning` is read-only and never hydrates remediation.
/// Neither path substitutes another derivation or uses the candidate menu cap.
///
/// A `retained_generation` or `exact_derivation` selection resolves the newest
/// completed scan for exactly that target. Every historical selection is
/// read-only, carries no `current_state`, and never authorizes remediation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveInventoryPageResponse {
    /// Identifies the authority selected for this response.
    pub authority: SystemCveInventoryAuthority,
    /// Reports why exact authority was unavailable for a fallback response.
    pub exact_authority_failure: Option<ExactCveAuthorityFailureReason>,
    /// Gives the selected scan provenance, including for a clean scan.
    pub source: Option<SystemCveInventorySource>,
    /// Gives the newest attempt for the selected exact derivation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<SystemCveInventoryAttempt>,
    /// Reports the explicit `current` state. Historical selections omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_state: Option<SystemCveCurrentAuthorityState>,
    /// Identifies the latest uniquely mapped running target, if one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_target: Option<SystemCveRunningTarget>,
    /// Binds this response to the system selected by its authorized request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_id: Option<Uuid>,
    /// Gives the normalized server-validated target identity.
    pub selection: SystemCveInventorySelection,
    /// Gives the selected scan representation when a scan exists.
    pub evidence_representation: Option<SystemCveEvidenceRepresentation>,
    /// Is true when this response cannot authorize current remediation.
    pub read_only: bool,
    /// Contains findings from only the selected source and current page.
    pub vulnerabilities: Vec<SystemCveInventoryVulnerability>,
    /// Gives complete filtered-scope totals independent of the current page.
    pub metadata: SystemCveInventoryMetadata,
    /// Identifies the selected inventory and mutable membership dimensions.
    ///
    /// This opaque revision detects changes to ordering, filters, or totals
    /// between page requests. Live remediation context does not invalidate the
    /// inventory revision. The revision is not an authorization credential.
    pub inventory_revision: String,
    /// Reports whether another keyset page exists.
    pub has_more: bool,
    /// Continues this exact system, source, and normalized filter selection.
    ///
    /// The cursor is opaque but not an authorization credential. The server
    /// first authorizes the requested system, then validates cursor version and
    /// binding. Malformed cursors return 400. A changed system, authority,
    /// source, or filter binding returns `inventory_changed` with status 409.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSystemCveJustificationRequest {
    pub category: Option<String>,
    pub reason: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Advanced CVE Dashboard DTOs (TASK-322)
// ─────────────────────────────────────────────────────────────────────────────

/// Splits a comma-separated filter value into its non-empty, trimmed values.
///
/// The CVE filter parameters `severity`, `fix_status`, `triage_status`, and
/// `environment_id` accept one value or a comma-separated list. Values in one
/// list are OR-combined. Returns `None` when the parameter is absent or holds
/// no non-empty value, so an empty list never means "match nothing".
pub fn comma_filter_values(value: Option<&str>) -> Option<Vec<String>> {
    let values: Vec<String> = value?
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();
    (!values.is_empty()).then_some(values)
}

/// Deserializes a comma-separated `environment_id` query value into UUIDs.
///
/// # Errors
///
/// Rejects the request when any listed value is not a UUID. A malformed ID
/// MUST NOT be ignored, because ignoring it would widen the requested scope.
fn deserialize_environment_ids<'de, D>(deserializer: D) -> Result<Option<Vec<Uuid>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    comma_filter_values(raw.as_deref())
        .map(|values| {
            values
                .iter()
                .map(|value| Uuid::parse_str(value).map_err(serde::de::Error::custom))
                .collect()
        })
        .transpose()
}

/// Filter parameters for CVE list and export queries.
///
/// `severity`, `fix_status`, and `triage_status` accept comma-separated
/// lists (see [`comma_filter_values`]). Different filters are AND-combined.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CveFilters {
    pub severity: Option<String>,      // "critical", "high", "medium", "low"
    pub fix_status: Option<String>,    // "available", "pending", "exploited"
    pub triage_status: Option<String>, // "outstanding", "scheduled", "accepted"
    pub package: Option<String>,       // Package name substring match
    pub search: Option<String>,        // Search across CVE ID, package, title
    pub sort: Option<String>,          // "severity", "cvss", "age", "affected"
    pub limit: Option<i64>,            // Max results (default 500, max 1000)
    /// Restricts rows to the union of these environments, intersected with
    /// the caller's read scope. Absence means every visible environment.
    #[serde(default, deserialize_with = "deserialize_environment_ids")]
    pub environment_id: Option<Vec<Uuid>>,
}

/// Selects a paged, read-only CVE inventory projection. Filters apply to
/// CVE/package identities before group counts and membership pagination.
/// `severity`, `fix_status`, `triage_status`, and `environment_id` accept
/// comma-separated lists (see [`comma_filter_values`]).
#[derive(Debug, Clone, Deserialize)]
pub struct CveInventoryProjectionParams {
    /// Groups by `environment` or `host`; not used by the pairs endpoint.
    #[serde(default)]
    pub group_by: String,
    /// Narrows the result to the union of these authorized environments;
    /// absence means all visible environments.
    #[serde(default, deserialize_with = "deserialize_environment_ids")]
    pub environment_id: Option<Vec<Uuid>>,
    /// Filters by one or more normalized severities.
    pub severity: Option<String>,
    /// Filters by one or more of available, pending, or exploited.
    pub fix_status: Option<String>,
    /// Filters by one or more scoped pair triage statuses.
    pub triage_status: Option<String>,
    /// Matches a package substring.
    pub package: Option<String>,
    /// Matches a CVE ID, package, or title substring.
    pub search: Option<String>,
    /// Orders pair pages by severity (default), cvss, age, or affected.
    pub sort: Option<String>,
    /// Zero-based offset into ordered groups or ordered membership rows.
    pub offset: Option<i64>,
    /// Number of groups or membership rows to return (default 100, maximum 200).
    pub limit: Option<i64>,
    /// Exact group ID for membership requests; omit for the unassigned environment.
    pub group_id: Option<Uuid>,
}

/// Reports one complete scoped group aggregate, independent of page size.
/// Finding counts do not establish scan coverage or that other hosts are clean.
/// No authoritative scoped scan-coverage summary is included in this response.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct CveInventoryGroup {
    /// Stable environment or system identity; `None` denotes unassigned hosts.
    pub group_id: Option<Uuid>,
    /// Human-readable environment name or hostname.
    pub name: String,
    /// Number of distinct CVE/package identities after filters.
    pub cve_package_count: i64,
    /// Number of distinct CVE identifiers after filters.
    pub cve_count: i64,
    /// Distinct filtered CVE/package pairs with CRITICAL severity.
    pub critical_pair_count: i64,
    /// Distinct filtered CVE/package pairs with HIGH severity.
    pub high_pair_count: i64,
    /// Distinct filtered CVE/package pairs with MEDIUM severity.
    pub medium_pair_count: i64,
    /// Distinct filtered CVE/package pairs with LOW severity.
    pub low_pair_count: i64,
    /// Distinct filtered CVE/package pairs with unknown severity.
    pub unknown_pair_count: i64,
    /// Distinct filtered CVE/package pairs whose advisory is marked exploited.
    pub exploited_pair_count: i64,
    /// Distinct filtered CVE/package pairs with a known fixed version.
    pub patchable_pair_count: i64,
    /// Number of distinct hosts with a finding in any inventory section.
    pub host_count: i64,
    /// All authorized active hosts assigned to this environment, including
    /// hosts without any finding. `None` for host groups. This is not scan
    /// coverage and must not be used to label hosts as clean or scanned.
    pub total_active_hosts: Option<i64>,
    /// Hosts with a current finding (not a count of clean or scanned hosts).
    pub current_host_count: i64,
    /// Hosts with an active scheduled-target finding.
    pub scheduled_host_count: i64,
    /// Hosts with a historical-only finding.
    pub historical_host_count: i64,
    /// Registered host flake name; only populated for host groups.
    pub flake_name: Option<String>,
    /// Existing deployment status; only populated for host groups.
    pub deployment_status: Option<String>,
}

/// Returns a bounded page of groups and the complete scoped group count.
#[derive(Debug, Serialize)]
pub struct CveInventoryGroupPage {
    /// Group rows ordered by name and exact ID.
    pub items: Vec<CveInventoryGroup>,
    /// Total groups matching the filters, before pagination.
    pub total: i64,
    /// Next offset, or `None` after the last group.
    pub next_offset: Option<i64>,
}

/// Reports one exact host/CVE/package/section membership, not a clean claim.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct CveInventoryMember {
    /// Canonical CVE ID.
    pub cve_id: String,
    /// Canonical package name, if the retained inventory identified one.
    pub package_name: Option<String>,
    /// Stable system identity.
    pub system_id: Uuid,
    /// Exact environment identity, if assigned.
    pub environment_id: Option<Uuid>,
    /// Current hostname.
    pub hostname: String,
    /// One of current, scheduled_deployment_target, or historical.
    pub inventory_section: String,
    /// Package version selected by the existing inventory read.
    pub installed_version: String,
    /// Existing deployment status for the host.
    pub deployment_status: Option<String>,
    /// Registered flake name for the host.
    pub flake_name: Option<String>,
}

/// Returns a bounded membership page and its complete scoped row count.
#[derive(Debug, Serialize)]
pub struct CveInventoryMemberPage {
    /// Exact memberships ordered by CVE, package, system and section.
    pub items: Vec<CveInventoryMember>,
    /// Total membership rows after filters, before pagination.
    pub total: i64,
    /// Next offset, or `None` after the last membership.
    pub next_offset: Option<i64>,
}

/// Returns scoped CVE/package pairs without truncating the filtered total.
#[derive(Debug, Serialize)]
pub struct CveInventoryPairPage {
    /// Pair rows with the same schema as the existing CVE list.
    pub items: Vec<CveListItem>,
    /// Distinct filtered CVE/package pairs before pagination.
    pub total: i64,
    /// Next offset, or `None` after the final pair.
    pub next_offset: Option<i64>,
    /// Package host unions from this page's snapshot. Populated only when the
    /// first page contains every filtered pair; empty on partial/offset pages.
    /// An empty array on an empty complete page also means no affected hosts.
    pub package_host_unions: Vec<CveInventoryPackageHostUnion>,
}

/// Counts distinct visible exact affected hosts across all filtered pairs in a package.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CveInventoryPackageHostUnion {
    /// Canonical package name, or `None` for a retained unnamed package.
    pub package_name: Option<String>,
    /// Distinct filtered CVE/package pairs for this package.
    pub pair_count: i64,
    /// Distinct hosts with Current or scheduled-target evidence for any pair.
    /// A host in both sections or in multiple pairs contributes only once;
    /// historical-only hosts do not contribute.
    pub affected_system_count: i64,
}

/// CVE list item for table views.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CveListItem {
    pub cve_id: String,
    pub cvss_v3_score: Option<f32>,
    pub severity: String,
    pub title: String,
    pub cvss_vector: Option<String>,
    pub published_date: Option<chrono::NaiveDate>,
    pub exploited: bool,
    pub package_name: Option<String>,
    pub installed_version: Option<String>,
    pub fixed_version: Option<String>,
    pub fix_status: String,
    pub affected_count: i64,
    /// Counts distinct systems in current or scheduled deployment inventory.
    pub exact_affected_count: i64,
    /// Counts systems in retained historical inventory.
    pub legacy_affected_count: i64,
    /// Counts systems affected in their exact current deployment.
    #[serde(default)]
    pub current_affected_count: i64,
    /// Counts systems affected in an exact active scheduled deployment target.
    #[serde(default)]
    pub scheduled_deployment_target_count: i64,
    /// Counts systems visible only in retained historical inventory.
    #[serde(default)]
    pub historical_inventory_count: i64,
    pub affected_environments: Option<Vec<String>>,
    pub first_seen: Option<DateTime<Utc>>,
    pub last_seen: Option<DateTime<Utc>>,
    pub age_days: i32,
    pub triage_status: String,
}

/// CVE package group with aggregated statistics.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CvePackageGroup {
    pub package_name: String,
    pub cve_count: i64,
    pub critical_count: i64,
    pub high_count: i64,
    pub medium_count: i64,
    pub low_count: i64,
    pub environments_count: i64,
    pub total_affected_systems: i64,
    /// Counts systems affected in their exact current deployment.
    #[serde(default)]
    pub current_affected_systems: i64,
    /// Counts systems affected in an exact active scheduled deployment target.
    #[serde(default)]
    pub scheduled_deployment_target_systems: i64,
    /// Counts systems visible only in retained historical inventory.
    #[serde(default)]
    pub historical_inventory_systems: i64,
    pub fixable_count: i64,
    pub outstanding_count: i64,
    pub exploited_count: i64,
    pub max_cvss: Option<f32>,
    pub severity_score: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[sqlx(skip)]
    pub cves: Option<Vec<CveListItem>>,
}

/// Detailed CVE information for the drawer view.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CveDetail {
    pub cve_id: String,
    pub cvss_v3_score: Option<f32>,
    pub severity: String,
    pub title: String,
    pub cvss_vector: Option<String>,
    pub cwe_id: Option<String>,
    pub published_date: Option<chrono::NaiveDate>,
    pub modified_date: Option<chrono::NaiveDate>,
    pub exploited: bool,
    pub package_name: Option<String>,
    pub installed_version: Option<String>,
    pub fixed_version: Option<String>,
    pub detection_method: Option<String>,
    pub fix_status: String,
}

/// Reports the fleet triage rollup for one exact CVE and package identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetCveTriageRollup {
    /// Every currently affected visible environment has no active disposition.
    Outstanding,
    /// Every currently affected visible environment has accepted risk.
    Accepted,
    /// Every currently affected visible environment has scheduled remediation.
    Scheduled,
    /// Affected environments have different states or include OPEN.
    Partial,
}

/// Identifies the authenticated actor retained with a disposition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveDispositionActor {
    /// Identifies the actor account.
    pub user_id: Uuid,
    /// Gives the current safe account display label.
    pub display: String,
}

/// Reports the active POA&M metadata required to preserve scheduled ownership.
///
/// The assignee retains its stable typed identity and display snapshot.
/// `available` indicates current catalog eligibility only. A false value or a
/// compatibility assignee does not remove the historical assignment and does
/// not grant authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledPoamMetadata {
    /// Identifies the POA&M by its stable UUID.
    pub id: Uuid,
    /// Gives the stable operator-facing POA&M identifier.
    pub human_id: String,
    /// Gives the exact persisted remediation title.
    pub title: String,
    /// Gives the exact persisted remediation plan.
    pub plan: String,
    /// Gives the exact persisted target completion date.
    pub target_date: chrono::NaiveDate,
    /// Gives the exact persisted remediation risk.
    pub risk: crate::models::poam::PoamRisk,
    /// Reports the typed or compatibility assignee without authorization data.
    pub assignee: crate::models::poam::PoamAssigneeView,
}

/// Reports the active disposition for one environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CveEnvironmentDisposition {
    /// Records accepted risk without claiming remediation or verification PASS.
    Accepted {
        /// Gives the required operator justification.
        justification: String,
        /// Gives the optional date for risk review.
        review_date: Option<chrono::NaiveDate>,
        /// Identifies the authenticated actor that accepted risk.
        actor: CveDispositionActor,
        /// Records when the actor accepted risk.
        accepted_at: DateTime<Utc>,
    },
    /// Records coherent remediation scheduling through one active POA&M.
    Scheduled {
        /// Identifies the POA&M that owns the exact subjects.
        poam_id: Uuid,
        /// Gives the complete active POA&M metadata for compatible reuse.
        ///
        /// The server uses `None` only while it validates a persisted scheduled
        /// disposition. An emitted scheduled disposition always contains
        /// `Some` metadata.
        poam: Option<ScheduledPoamMetadata>,
        /// Identifies the authenticated actor that scheduled remediation.
        actor: CveDispositionActor,
        /// Records when the actor scheduled remediation.
        scheduled_at: DateTime<Utc>,
    },
}

/// Reports one currently affected environment in the fleet CVE drawer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveAffectedEnvironment {
    /// Identifies the environment used by triage actions.
    pub environment_id: Uuid,
    /// Gives the visible environment name.
    pub environment_name: String,
    /// Counts all displayed affected systems in this environment.
    pub affected_system_count: i64,
    /// Counts systems backed by exact immutable subjects.
    pub exact_affected_system_count: i64,
    /// Counts systems visible only through legacy inventory.
    pub legacy_affected_system_count: i64,
    /// Counts systems affected in their exact current deployment.
    #[serde(default)]
    pub current_affected_system_count: i64,
    /// Counts exact active scheduled deployment targets.
    #[serde(default)]
    pub scheduled_deployment_target_count: i64,
    /// Counts systems shown only as retained historical inventory.
    #[serde(default)]
    pub historical_inventory_system_count: i64,
    /// Lists the bounded affected systems for drawer presentation.
    pub systems: Vec<CveAffectedSystemDetail>,
    /// Gives the current disposition. `None` means OPEN.
    pub disposition: Option<CveEnvironmentDisposition>,
}

/// Provides the bounded inventory drawer for one CVE/package identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCveDetail {
    /// Gives advisory metadata retained by the existing CVE detail contract.
    pub cve: CveDetail,
    /// Gives the canonical package identity selected by this drawer.
    pub canonical_package_name: String,
    /// Gives the disposition rollup for visible exact subjects only.
    pub rollup: FleetCveTriageRollup,
    /// Counts all visible affected systems.
    pub affected_system_count: i64,
    /// Counts visible systems backed by exact immutable subjects.
    pub exact_affected_system_count: i64,
    /// Counts exact systems assigned to environments and eligible for mutation.
    pub exact_mutation_target_count: i64,
    /// Counts visible systems backed only by legacy inventory.
    pub legacy_affected_system_count: i64,
    /// Counts systems affected in their exact current deployment.
    #[serde(default)]
    pub current_affected_system_count: i64,
    /// Counts exact active scheduled deployment targets.
    #[serde(default)]
    pub scheduled_deployment_target_count: i64,
    /// Counts systems shown only as retained historical inventory.
    #[serde(default)]
    pub historical_inventory_system_count: i64,
    /// Counts visible active systems without a usable completed scan.
    pub no_scan_system_count: i64,
    /// Counts affected systems that an Admin can see without an environment.
    pub unassigned_affected_system_count: i64,
    /// Lists bounded affected systems that have no environment.
    pub unassigned_systems: Vec<CveAffectedSystemDetail>,
    /// Lists visible affected environments in deterministic order.
    pub environments: Vec<CveAffectedEnvironment>,
}

/// Selects one atomic action for an affected environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CveEnvironmentTriageAction {
    /// Removes the active disposition and leaves the environment OPEN.
    LeaveOpen {
        /// Identifies the affected environment.
        environment_id: Uuid,
    },
    /// Accepts risk for the environment without creating remediation evidence.
    AcceptRisk {
        /// Identifies the affected environment.
        environment_id: Uuid,
        /// Gives the required acceptance justification.
        justification: String,
        /// Gives an optional risk review date.
        review_date: Option<chrono::NaiveDate>,
    },
    /// Schedules every current exact subject in the environment on one POA&M.
    SchedulePatch {
        /// Identifies the affected environment.
        environment_id: Uuid,
    },
}

impl CveEnvironmentTriageAction {
    /// Returns the stable environment identity selected by the action.
    pub fn environment_id(&self) -> Uuid {
        match self {
            Self::LeaveOpen { environment_id }
            | Self::AcceptRisk { environment_id, .. }
            | Self::SchedulePatch { environment_id } => *environment_id,
        }
    }
}

/// Supplies POA&M metadata when any environment schedules patching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCvePoamRequest {
    /// Gives the remediation title.
    pub title: String,
    /// Gives the remediation plan.
    pub plan: String,
    /// Selects one server-validated typed assignee.
    pub assignee: crate::models::poam::PoamAssigneeRequest,
    /// Gives the operator-selected target date.
    pub target_date: chrono::NaiveDate,
    /// Gives the operator-selected remediation risk.
    pub risk: crate::models::poam::PoamRisk,
    /// Requests the standard patch milestones for a newly created POA&M.
    #[serde(default = "default_true_value")]
    pub default_milestones: bool,
}

fn default_true_value() -> bool {
    true
}

/// Applies environment actions for one exact CVE/package identity atomically.
#[derive(Debug, Clone, Deserialize)]
pub struct FleetCveTriageRequest {
    /// Gives the canonical package identity. The browser does not send hosts.
    pub canonical_package_name: String,
    /// Gives one action for each selected environment.
    pub actions: Vec<CveEnvironmentTriageAction>,
    /// Supplies one POA&M payload when at least one action schedules patching.
    pub poam: Option<FleetCvePoamRequest>,
}

/// Identifies one bounded subject involved in a scheduling conflict.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveTriageConflictSubject {
    /// Identifies the affected system.
    pub system_id: Uuid,
    /// Gives the visible hostname.
    pub hostname: String,
    /// Identifies the system environment.
    pub environment_id: Uuid,
    /// Identifies the conflicting active POA&M when one exists.
    pub poam_id: Option<Uuid>,
}

/// Reports the result of one atomic fleet triage mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCveTriageResponse {
    /// Gives transaction-owned detail for exact mutation subjects only.
    ///
    /// Clients must refetch the fleet inventory endpoint to restore legacy and
    /// unassigned display rows after a successful mutation.
    pub detail: FleetCveDetail,
    /// Identifies the evidence scope represented by `detail`.
    pub detail_scope: FleetCveMutationDetailScope,
    /// Identifies the created or reused POA&M when patching was scheduled.
    pub poam_id: Option<Uuid>,
    /// Indicates that all scheduled subjects already used a compatible POA&M.
    pub poam_reused: bool,
}

/// Identifies one exact CVE/canonical-package identity for batch triage.
///
/// This mirrors the browser's `ExactCveSelection` identity. A batch request
/// carries only this stable identity pair; the server re-derives every
/// currently affected host and environment for it at submission time.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CveBatchPairIdentity {
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package identity.
    pub canonical_package_name: String,
}

/// Selects the shared disposition applied by a batch triage request.
///
/// Only the two approved bulk mutation intentions are supported. Leaving a
/// decision open is not a batch destructive operation and is not offered.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum CveBatchDisposition {
    /// Accepts risk for every applicable selected pair/environment.
    ///
    /// One justification is recorded, then applied separately to each
    /// resulting source decision; no combined "batch acceptance record"
    /// replaces the individually auditable per-environment decisions.
    AcceptRisk {
        /// Gives the shared acceptance rationale applied to every decision.
        justification: String,
        /// Gives an optional shared risk review date.
        review_date: Option<chrono::NaiveDate>,
    },
    /// Schedules remediation for every applicable selected pair/environment.
    ///
    /// Each group receives only its affected exact pair/system subjects.
    /// Grouping changes plan boundaries, not per-pair environment decisions.
    SchedulePatch {
        /// Chooses one plan, one per canonical package, or one per environment.
        #[serde(default)]
        grouping: CveBatchScheduleGrouping,
        /// Selects one server-validated typed assignee shared by every POA&M.
        assignee: crate::models::poam::PoamAssigneeRequest,
        /// Gives the shared operator-selected target completion date.
        target_date: chrono::NaiveDate,
        /// Gives the shared remediation plan. An empty plan is replaced with
        /// a generated plan per group, mirroring single-CVE fleet triage.
        #[serde(default)]
        plan: String,
        /// Requests standard patch milestones on every newly created POA&M.
        #[serde(default = "default_true_value")]
        default_milestones: bool,
    },
}

/// Chooses the boundary of newly created batch remediation plans.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CveBatchScheduleGrouping {
    /// Creates one POA&M containing all writable exact subjects in the batch.
    #[default]
    One,
    /// Creates one POA&M for each canonical package across selected environments.
    PerPackage,
    /// Creates one POA&M for each selected environment with writable subjects.
    PerEnvironment,
}

/// Applies one bounded, atomic disposition to many exact CVE/package
/// identities across a chosen set of environments in one transaction.
///
/// # Invariants
///
/// - Every named pair has visible current exact evidence when hydrated. A pair
///   absent from every picked environment is skipped, not written there.
///   Changed picked-environment evidence or authorization rejects the entire
///   transaction.
///   The browser cannot supply host identities or trusted mutation scope.
/// - Every requested pair and selected environment has one hydration token,
///   including combinations with no affected subject at hydration time.
///   The server checks these tokens against current evidence after locking.
/// - A `(pair, environment)` combination that is not currently affected is
///   never written.
/// - An already-`Scheduled` `(pair, environment)` combination is never
///   touched by this endpoint, independent of `skip_existing`; an operator
///   who needs to change an existing scheduled decision uses the single-CVE
///   triage endpoint instead. `skip_existing` controls only whether an
///   existing `Accepted` decision is left alone (`true`, the UI default) or
///   replaced (`false`).
/// - The complete mutation commits in one database transaction. A failure
///   anywhere leaves no partial acceptance, no half-created POA&M, and no
///   partially updated environment decision.
#[derive(Debug, Clone, Deserialize)]
pub struct FleetCveBatchTriageRequest {
    /// Gives the bounded set of exact CVE/package identities.
    pub pairs: Vec<CveBatchPairIdentity>,
    /// Gives the bounded set of environments the operator picked.
    pub environment_ids: Vec<Uuid>,
    /// Supplies the opaque hydration token for every pair/environment in the
    /// Cartesian product of `pairs` and `environment_ids`.
    pub expected_tokens: Vec<CveBatchEvidenceToken>,
    /// Leaves an existing `Accepted` decision unchanged when true (default).
    #[serde(default = "default_true_value")]
    pub skip_existing: bool,
    /// Selects the shared disposition applied to every applicable subject.
    pub disposition: CveBatchDisposition,
}

/// Requests one atomic host-override decision for many CVE/package pairs on
/// the path system (System Detail batch triage).
///
/// # Invariants
///
/// - The request cannot name a system, environment, or host list. The server
///   writes only host overrides (`cve_system_dispositions`) for the path system.
///   The system's environment default and its peer hosts are not changed.
/// - Every named pair must be a current exact occurrence on the path system;
///   otherwise the complete batch fails with a conflict.
/// - A pair with an active host `Scheduled` decision or an active POA&M
///   finding link on this host is skipped, independent of `skip_existing`.
///   Changing it requires single-CVE System Detail triage, which owns the
///   POA&M link retirement rules.
/// - The complete mutation commits in one database transaction.
#[derive(Debug, Clone, Deserialize)]
pub struct SystemCveBatchTriageRequest {
    /// Gives the bounded set of exact CVE/package identities (1 to 100).
    pub pairs: Vec<CveBatchPairIdentity>,
    /// Leaves an existing host `Accepted` decision unchanged when true (default).
    #[serde(default = "default_true_value")]
    pub skip_existing: bool,
    /// Selects the shared disposition. `PerEnvironment` schedule grouping is
    /// equivalent to `One` because one host has one environment.
    pub disposition: CveBatchDisposition,
}

/// Binds one exact pair and environment to its hydrated current subject set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveBatchEvidenceToken {
    /// Identifies the exact CVE and canonical package.
    pub pair: CveBatchPairIdentity,
    /// Identifies the environment whose evidence was hydrated.
    pub environment_id: Uuid,
    /// Contains an opaque digest of ordered exact evidence and the current
    /// disposition source ID (or its absence) for this pair/environment.
    pub evidence_token: String,
}

/// Reports one pair actually written by a batch triage mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveBatchAppliedPair {
    /// Identifies the exact pair that was written.
    pub pair: CveBatchPairIdentity,
    /// Lists the environments actually written for this pair.
    pub environment_ids: Vec<Uuid>,
}

/// Reports the committed result of one atomic batch triage mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCveBatchTriageResponse {
    /// Lists every pair with at least one environment actually written.
    pub applied: Vec<CveBatchAppliedPair>,
    /// Lists requested pairs where no environment was applicable or writable.
    pub skipped: Vec<CveBatchPairIdentity>,
    /// Lists every POA&M created by this mutation, in creation order.
    pub poam_ids: Vec<Uuid>,
}

/// Requests hydrated batch metadata for exact CVE/package identities.
///
/// The browser's selection may include identities from unloaded pages; this
/// endpoint hydrates authoritative metadata for exactly the identities named,
/// regardless of whether they are currently rendered in the visible table.
#[derive(Debug, Clone, Deserialize)]
pub struct FleetCveBatchDetailRequest {
    /// Gives the bounded set of exact CVE/package identities to hydrate.
    pub pairs: Vec<CveBatchPairIdentity>,
}

/// Identifies an existing active disposition state for one pair/environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CveBatchExistingState {
    /// Risk is already accepted for this environment.
    Accepted,
    /// Remediation is already scheduled for this environment.
    Scheduled,
}

/// Reports one environment's applicability for one hydrated batch pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveBatchEnvironmentSummary {
    /// Identifies the environment.
    pub environment_id: Uuid,
    /// Gives the visible environment name.
    pub environment_name: String,
    /// Counts exact current affected systems in this environment.
    pub exact_affected_system_count: i64,
    /// Gives the existing disposition state, when one is active.
    pub existing_state: Option<CveBatchExistingState>,
    /// Binds this pair/environment to the exact current subject set, without
    /// disclosing its host identities to the browser.
    pub evidence_token: String,
}

/// Indicates whether an exact selected pair can be triaged from Current evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CveBatchDetailState {
    /// At least one visible exact Current subject exists.
    Actionable,
    /// No visible exact Current subject exists; the pair cannot be submitted.
    Unavailable,
}

/// Explains why a selected pair has no actionable Current evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CveBatchUnavailableReason {
    /// Only visible scheduled-target or historical inventory exists for the pair.
    InventoryOnly,
    /// No visible inventory exists; absence and inaccessible evidence are indistinguishable.
    StaleOrInaccessible,
}

/// Reports hydrated metadata for one exact batch CVE/package identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCveBatchDetailItem {
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package identity.
    pub canonical_package_name: String,
    /// Reports whether exact Current evidence authorizes triage of this pair.
    pub state: CveBatchDetailState,
    /// Explains unavailability without revealing hidden host or environment data.
    pub unavailable_reason: Option<CveBatchUnavailableReason>,
    /// Gives the advisory severity label.
    pub severity: String,
    /// Gives the advisory CVSS v3 score when available.
    pub cvss_v3_score: Option<f32>,
    /// Lists visible actionable environments, including zero-subject entries
    /// needed to detect new membership; unavailable pairs have no environments.
    pub environments: Vec<CveBatchEnvironmentSummary>,
}

/// Reports hydrated batch detail for the requested exact identities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCveBatchDetailResponse {
    /// Lists one item for every requested pair, including unavailable identities.
    pub items: Vec<FleetCveBatchDetailItem>,
}

/// Selects one disposition for a server-derived System Detail scope.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum SystemCveTriageAction {
    /// Removes only the selected scope's active disposition.
    LeaveOpen,
    /// Accepts risk without creating remediation or verification evidence.
    AcceptRisk {
        /// Gives the required acceptance justification.
        justification: String,
        /// Gives an optional risk review date.
        review_date: Option<chrono::NaiveDate>,
    },
    /// Schedules the exact subjects in the selected server-derived scope.
    SchedulePatch,
}

/// Selects the server-derived scope changed by a System Detail triage request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveTriageScopeChoice {
    /// Changes only the selected system's direct override.
    Host,
    /// Changes the selected system's current environment default.
    Environment,
}

/// Requests triage from one System Detail CVE row.
///
/// The request cannot supply a system, environment, or host list. The server
/// derives all identities from the path system's current exact occurrence.
#[derive(Debug, Clone, Deserialize)]
pub struct SystemCveTriageRequest {
    /// Gives the canonical package identity selected by the System Detail row.
    pub canonical_package_name: String,
    /// Selects either the path host or its authoritative current environment.
    pub scope: SystemCveTriageScopeChoice,
    /// Selects the disposition for the server-derived scope.
    #[serde(flatten)]
    pub action: SystemCveTriageAction,
    /// Supplies POA&M metadata exactly when patching is scheduled.
    pub poam: Option<FleetCvePoamRequest>,
}

/// Identifies the server-owned scope of a System Detail triage operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveTriageScopeKind {
    /// Includes all current exact affected hosts in the derived environment.
    CurrentExactAffectedHostsInEnvironment,
}

/// Identifies which active disposition supplies the effective host state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveEffectiveDispositionSource {
    /// The selected system has a direct host override.
    Host,
    /// The selected system inherits its current environment default.
    Environment,
    /// Neither scope has an active disposition, so the finding is open.
    None,
}

/// Describes the explicit environment scope derived from the selected system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveTriageScope {
    /// Identifies the fixed server-owned scope rule.
    pub kind: SystemCveTriageScopeKind,
    /// Identifies the selected system whose current environment was derived.
    pub selected_system_id: Uuid,
    /// Gives the visible hostname for the selected system.
    pub selected_system_hostname: String,
    /// Identifies the derived current environment.
    pub environment_id: Uuid,
    /// Gives the visible derived environment name.
    pub environment_name: String,
    /// Counts all current exact affected hosts included in the scope.
    pub exact_affected_system_count: i64,
}

/// Reports System Detail triage state for one exact CVE/package occurrence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveTriageDetail {
    /// Gives the canonical CVE identity.
    pub canonical_cve_id: String,
    /// Gives the canonical package identity.
    pub canonical_package_name: String,
    /// Describes the environment-wide exact mutation scope.
    pub scope: SystemCveTriageScope,
    /// Lists every current exact affected host included in the scope.
    pub systems: Vec<CveAffectedSystemDetail>,
    /// Gives the selected system's direct host override.
    pub host_disposition: Option<CveEnvironmentDisposition>,
    /// Gives the selected system's current environment default.
    pub environment_disposition: Option<CveEnvironmentDisposition>,
    /// Gives the host-precedence effective disposition. `None` means OPEN.
    pub effective_disposition: Option<CveEnvironmentDisposition>,
    /// Identifies the scope that supplies `effective_disposition`.
    pub effective_source: SystemCveEffectiveDispositionSource,
    /// Gives the effective disposition for compatibility with existing clients.
    /// New clients should use `effective_disposition` and `effective_source`.
    pub disposition: Option<CveEnvironmentDisposition>,
}

/// Reports the result of one host- or environment-scoped System Detail mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCveTriageResponse {
    /// Gives transaction-owned host and environment state for the selected system.
    pub detail: SystemCveTriageDetail,
    /// Identifies the created or reused POA&M when patching was scheduled.
    pub poam_id: Option<Uuid>,
    /// Indicates that the selected exact subjects already used a compatible POA&M.
    pub poam_reused: bool,
}

/// Identifies the intentionally narrow detail returned by fleet CVE mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetCveMutationDetailScope {
    /// Contains only exact environment-assigned mutation subjects.
    ExactMutationSubjects,
}

/// System affected by a CVE (for drawer detail view).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveAffectedSystemDetail {
    /// Identifies the affected managed system.
    pub system_id: Uuid,
    /// Gives the system hostname.
    pub hostname: String,
    /// Identifies the visible environment when one is assigned.
    pub environment_id: Option<Uuid>,
    /// Gives the visible environment name when one is assigned.
    pub environment: Option<String>,
    /// Gives the latest reported primary IP address when available.
    pub primary_ip_address: Option<String>,
    /// Gives the managed flake name when one is assigned.
    pub flake_name: Option<String>,
    /// Identifies the managed flake when one is assigned.
    pub flake_id: Option<i32>,
    /// Gives the selected revision when the read resolves one.
    pub commit_hash: Option<String>,
    /// Gives the system deployment-policy identifier.
    pub deployment_policy: String,
    /// Gives the package version observed by the selected inventory source.
    pub current_package_version: Option<String>,
    /// Identifies whether the displayed finding is exact or display-only.
    pub inventory_authority: SystemCveInventoryAuthority,
    /// Identifies why the system appears in fleet inventory.
    #[serde(default)]
    pub inventory_section: FleetCveInventorySection,
}

/// Identifies one read-only fleet CVE inventory section.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetCveInventorySection {
    /// The finding affects the system's exact current deployment.
    #[default]
    Current,
    /// The finding affects an exact active scheduled deployment target.
    ScheduledDeploymentTarget,
    /// The finding is retained historical inventory and is display-only.
    Historical,
}

/// CVE justification (triage) record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CveJustification {
    pub system_id: Option<Uuid>,
    pub cve_id: String,
    pub category: String,
    pub reason: String,
    pub updated_by: Option<Uuid>,
    pub updated_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_by_username: Option<String>,
}

/// Input for creating/updating a CVE justification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveJustificationInput {
    pub system_id: Option<Uuid>, // None = fleet-wide justification
    pub cve_id: String,
    pub category: String, // "mitigated", "false_positive", "accepted_risk", "patch_scheduled"
    pub reason: String,   // 10-2000 characters
    pub updated_by: Uuid, // User ID from auth context
}

/// Fleet-wide CVE statistics.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct CveFleetStats {
    pub total_cves: i64,
    pub critical: i64,
    pub high: i64,
    pub medium: i64,
    pub low: i64,
    pub exploited: i64,
    pub fixable: i64,
    pub environments_affected: i64,
    pub systems_affected: i64,
    /// Counts distinct affected systems with at least one exact finding.
    pub exact_systems_affected: i64,
    /// Counts distinct affected systems with at least one legacy-only finding.
    pub legacy_systems_affected: i64,
    /// Counts distinct systems with an exact current finding.
    #[serde(default)]
    pub current_systems_affected: i64,
    /// Counts distinct systems with an exact active scheduled-target finding.
    #[serde(default)]
    pub scheduled_deployment_target_systems: i64,
    /// Counts distinct systems visible only through historical inventory.
    #[serde(default)]
    pub historical_inventory_systems: i64,
    /// Counts visible active systems without a usable completed scan.
    pub no_scan_systems: i64,
    pub outstanding: i64,
    pub accepted: i64,
    pub scheduled: i64,
}

/// A single recent deployment event for the dashboard timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentDeployment {
    pub hostname: String,
    pub commit_hash: String,
    #[serde(default)]
    pub commit_message: Option<String>,
    pub deployed_at: DateTime<Utc>,
    pub status: DeploymentStatus,
}

/// Viewer-safe cache telemetry. Capacity is absent until a cache reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheHealthSummary {
    pub status: CacheHealthStatus,
    pub destination_count: i64,
    pub enabled_destination_count: i64,
    pub successful_pushes_24h: i64,
    pub failed_pushes_24h: i64,
    pub last_activity_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity_bytes: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheHealthStatus {
    Healthy,
    Degraded,
    Unknown,
    Disabled,
}

/// A persisted dashboard pipeline event with stable drill-down identifiers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardActivity {
    /// Stable, domain-prefixed identifier suitable for client list keys.
    #[serde(default)]
    pub id: String,
    pub kind: DashboardActivityKind,
    pub status: DashboardActivityStatus,
    pub occurred_at: DateTime<Utc>,
    pub title: String,
    pub system_id: Option<Uuid>,
    pub flake_id: Option<i32>,
    pub commit_id: Option<i32>,
    pub commit_hash: Option<String>,
    pub build_job_id: Option<Uuid>,
    pub deployment_id: Option<Uuid>,
    #[serde(default)]
    pub evaluation_attempt_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardActivityKind {
    Deployment,
    Build,
    Evaluation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardActivityStatus {
    DeploymentStarted,
    DeploymentSucceeded,
    DeploymentFailed,
    BuildQueued,
    BuildBuilding,
    BuildCancelling,
    BuildSucceeded,
    BuildFailed,
    BuildCancelled,
    EvaluationPending,
    EvaluationInProgress,
    EvaluationCancelling,
    EvaluationSucceeded,
    EvaluationFailed,
    EvaluationCancelled,
}

/// Summary of the build queue for the dashboard widget.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildQueueSummary {
    /// Number of builds currently in progress.
    pub building_count: i64,
    /// Number of builds waiting in the queue.
    pub queued_count: i64,
    /// Permanently failed build attempts completed in the preceding 24 hours.
    #[serde(default)]
    pub failed_24h_count: i64,
    /// Visible builders that can currently accept work (enabled, registered, active).
    #[serde(default)]
    pub active_workers: i64,
    /// All visible builders, including those unable to accept work.
    #[serde(default)]
    pub total_workers: i64,
    /// Slots currently occupied on workers counted by `active_workers`.
    #[serde(default)]
    pub used_slots: i64,
    /// Slot capacity of workers counted by `active_workers`.
    ///
    /// Both slot values use the same worker eligibility set so utilization
    /// describes capacity that can actually run builds.
    #[serde(default)]
    pub total_slots: i64,
    /// List of active build items (building + queued, limited).
    pub items: Vec<BuildQueueItem>,
    /// Server timestamp for freshness.
    pub timestamp: DateTime<Utc>,
}

/// A single item in the build queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildQueueItem {
    /// Build job UUID (if sourced from build_jobs table).
    #[serde(default)]
    pub job_id: Option<uuid::Uuid>,

    /// System UUID for manual trigger actions.
    #[serde(default)]
    pub system_id: Option<uuid::Uuid>,

    /// Stable flake identity used for branch-snapshot latest matching.
    #[serde(default)]
    pub flake_id: Option<i32>,

    /// True when this build's commit is position-0 in the ready branch snapshot
    /// for its flake. Multiple build rows can be true for one commit.
    #[serde(default)]
    pub is_latest_per_flake: bool,

    /// The hostname/system being built.
    pub hostname: String,
    /// The flake name this build belongs to.
    pub flake_name: String,
    /// Short commit hash being built.
    pub commit_hash: String,
    /// Commit message (first line).
    pub commit_message: Option<String>,
    /// Current status (Queued or Building).
    pub status: BuildStatus,

    /// Assigned builder name (if currently building/assigned).
    #[serde(default)]
    pub builder_name: Option<String>,
    /// When the build was queued.
    pub queued_at: DateTime<Utc>,
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
    #[serde(default)]
    pub parent_job_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub root_job_id: Option<uuid::Uuid>,
    /// Database commit identity used for same-revision recovery actions.
    #[serde(default)]
    pub commit_id: Option<i32>,
    /// Server-owned terminal failure code, when an operator action depends on it.
    #[serde(default)]
    pub server_failure_code: Option<String>,
    #[serde(default)]
    pub available_at: Option<DateTime<Utc>>,
    /// When the build started (None if still queued).
    pub started_at: Option<DateTime<Utc>>,
    /// Elapsed time in seconds since started (for display).
    #[serde(default)]
    pub elapsed_secs: Option<i64>,
    /// Build logs (if available).
    #[serde(default)]
    pub logs: Option<String>,
    /// Environment name (if system has an environment).
    #[serde(default)]
    pub environment: Option<String>,
    /// Total derivations for this system config at this commit (for progress bar).
    #[serde(default)]
    pub total_derivs: i64,
    /// Derivations that have completed a build (build-complete or complete status).
    #[serde(default)]
    pub built_derivs: i64,
    /// Derivations that have been pushed to cache (cache-pushed status).
    #[serde(default)]
    pub cached_derivs: i64,
}

/// Identifies the bounded Builds collection that owns an exact attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildAttemptCollection {
    /// The attempt is queued, building, or stopping.
    Active,
    /// The attempt completed, failed, or was cancelled.
    Completed,
}

/// Returns one authorization-scoped build attempt and its owning collection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildAttemptLookupResponse {
    /// Collection that the Builds view must select for this attempt.
    pub collection: BuildAttemptCollection,
    /// Exact visible build attempt.
    pub attempt: BuildQueueItem,
}

fn default_attempt_number() -> i32 {
    1
}

/// Query parameters for the paginated build queue endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildQueueParams {
    /// Page number (1-indexed, default 1).
    #[serde(default = "default_page")]
    pub page: i64,
    /// Items per page (default 50).
    #[serde(default = "default_limit")]
    pub limit: i64,
    /// Filter by status: queued, building, success, failed (comma-separated or repeated).
    #[serde(default)]
    pub status: Option<String>,
    /// Filter by partial commit hash.
    #[serde(default)]
    pub commit_hash: Option<String>,
    /// Filter by flake/repo name (partial match).
    #[serde(default)]
    pub flake_name: Option<String>,
    /// Filter by system hostname or config name (partial match).
    #[serde(default)]
    pub config_name: Option<String>,
    /// Filter jobs queued at or after this ISO-8601 timestamp.
    #[serde(default)]
    pub queued_after: Option<DateTime<Utc>>,
    /// Filter jobs queued at or before this ISO-8601 timestamp.
    #[serde(default)]
    pub queued_before: Option<DateTime<Utc>>,
    /// Search system/config, flake, commit, builder, architecture, or status.
    #[serde(default)]
    pub search: Option<String>,
    /// Return only the authoritative latest item for each stable flake.
    #[serde(default)]
    pub latest_only: bool,
}

/// Hard upper bound for per-request limit parameters.
///
/// Prevents a viewer from requesting an unbounded result set (e.g.
/// `limit=9223372036854775807`) that would cause the server to query and
/// serialize the entire matching dataset, risking memory exhaustion and
/// long-running queries. All paginated and list endpoints that accept a
/// `limit` query parameter clamp to this value.
///
/// Set to 10 000, which is well beyond any realistic on-screen viewport
/// (infinite scroll loads 50–200 per page) while still providing headroom
/// for bulk export or script usage.
pub const LIMIT_MAX: i64 = 10_000;

fn default_page() -> i64 {
    1
}
fn default_limit() -> i64 {
    50
}

/// Paginated response for the build queue listing endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildQueuePageResponse {
    /// Total number of matching rows across all pages.
    pub total: i64,
    /// Total rows in the active/history domain before search and filters.
    #[serde(default)]
    pub domain_total: i64,
    /// Current page (1-indexed).
    pub page: i64,
    /// Items per page.
    pub limit: i64,
    /// Items on this page.
    pub items: Vec<BuildQueueItem>,
}

/// Summary of the evaluation queue for the evaluations view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalQueueSummary {
    pub active_count: i64,
    pub completed_count: i64,
    /// Evaluations whose terminal outcome is explicitly `complete`.
    #[serde(default)]
    pub successful_count: i64,
    pub failed_count: i64,
    /// Active evaluation rows before search and filters.
    #[serde(default)]
    pub domain_total: i64,
    /// Active evaluation rows after all search/filter/latest predicates.
    #[serde(default)]
    pub filtered_total: i64,
    pub execution_mode: String,
    pub items: Vec<EvalQueueItem>,
    pub timestamp: DateTime<Utc>,
}

/// A single commit item in the evaluation queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalQueueItem {
    /// Known unavailable configuration coverage, not pending execution.
    #[serde(default)]
    pub policy_unavailable_count: i64,
    /// Visible discovered configurations explicitly excluded from execution.
    #[serde(default)]
    pub unselected_count: i64,
    /// True when discovery inventory exists for this exact represented attempt.
    #[serde(default)]
    pub inventory_available: bool,
    /// Selected configurations without an authoritative outcome, plus planned
    /// configurations absent from discovery. Terminal attempts report unknown
    /// coverage here rather than implying a pass or silently dropping a name.
    #[serde(default)]
    pub policy_pending_count: i64,
    pub commit_id: i32,
    pub flake_id: i32,
    pub flake_name: String,
    pub branch: String,
    pub commit_hash: String,
    pub commit_message: Option<String>,
    pub author: Option<String>,
    pub committed_at: DateTime<Utc>,
    pub enqueued_at: DateTime<Utc>,
    #[serde(default)]
    pub is_latest_per_flake: bool,
    pub evaluation_status: String,
    pub queue_position: i64,
    /// Distinct visible planned/discovered identities once inventory is available.
    pub systems: Vec<String>,
    /// Primary attempt population size; unavailable until `inventory_available`.
    pub system_count: i64,
    /// Counts persisted derivation records for the represented attempt, not
    /// closure packages or outputs. `None` means discovery is unavailable or
    /// legacy records cannot be attributed. Isolated mock outcomes are not
    /// derivations.
    #[serde(default)]
    pub derivation_count: Option<i64>,
    /// True when policy counters have unambiguous represented-attempt
    /// attribution. False means unavailable, not passing. True permits partial
    /// known counts and does not assert complete coverage. Older payloads default
    /// to unavailable because they did not guarantee attempt attribution.
    #[serde(default)]
    pub policy_counts_available: bool,
    pub passed_count: i64,
    pub policy_failed_count: i64,
    pub eval_failed_count: i64,
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
    #[serde(default)]
    pub parent_attempt_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub root_attempt_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub available_at: Option<DateTime<Utc>>,
}

/// Request payload for persisting eval queue order from the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReorderEvalQueueRequest {
    pub ordered_commit_ids: Vec<i32>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Eval cancellation + history DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Outcome returned by the cancel-evaluation endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CancelEvalOutcome {
    /// Commit was `pending` and is now immediately `cancelled`.
    Cancelled,
    /// Commit was `in_progress`; transitioned to `cancelling`.
    /// The eval loop will kill the subprocess and finalise to `cancelled`.
    CancellingInProgress,
    /// No commit with that ID was found, or it was already terminal.
    NotFound,
    /// Commit was already in a terminal state (`complete`, `failed`, `cancelled`).
    AlreadyTerminal,
}

/// A single row in the eval history list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalHistoryItem {
    /// Unavailable configuration coverage, distinct from known gate failures.
    #[serde(default)]
    pub policy_unavailable_count: i64,
    /// Visible discovered configurations explicitly excluded from execution.
    #[serde(default)]
    pub unselected_count: i64,
    /// True when discovery inventory exists for this exact represented attempt.
    #[serde(default)]
    pub inventory_available: bool,
    /// Selected configurations without an authoritative outcome, plus planned
    /// configurations absent from discovery. This is unavailable coverage after
    /// completion, not a passing result.
    #[serde(default)]
    pub policy_pending_count: i64,
    pub commit_id: i32,
    pub flake_id: i32,
    pub flake_name: String,
    pub branch: String,
    pub commit_hash: String,
    pub commit_message: Option<String>,
    pub author: Option<String>,
    pub committed_at: DateTime<Utc>,
    pub enqueued_at: DateTime<Utc>,
    #[serde(default)]
    pub is_latest_per_flake: bool,
    pub evaluation_status: String,
    /// When the evaluation finished (complete, failed, or cancelled).
    pub evaluation_completed_at: Option<DateTime<Utc>>,
    /// Elapsed milliseconds from started_at to completed_at.
    pub evaluation_duration_ms: Option<i64>,
    pub evaluation_error_message: Option<String>,
    /// Distinct visible planned/discovered population; unavailable before discovery.
    pub system_count: i64,
    /// Counts persisted derivation records for the represented attempt, not
    /// closure packages or outputs. `None` means discovery is unavailable or
    /// legacy records cannot be attributed. Isolated mock outcomes are not
    /// derivations.
    #[serde(default)]
    pub derivation_count: Option<i64>,
    /// True when policy counters have unambiguous represented-attempt
    /// attribution. False means unavailable, not passing. True permits partial
    /// known counts and does not assert complete coverage. Older payloads default
    /// to unavailable because they did not guarantee attempt attribution.
    #[serde(default)]
    pub policy_counts_available: bool,
    pub passed_count: i64,
    pub policy_failed_count: i64,
    pub eval_failed_count: i64,
    /// Unique identifier for this evaluation occurrence, including both commit
    /// and completion timestamp. Used for alert acknowledgement to distinguish
    /// between separate evaluation attempts of the same commit (review finding).
    pub alert_occurrence_id: String,
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
    #[serde(default)]
    pub parent_attempt_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub root_attempt_id: Option<uuid::Uuid>,
}

/// Paginated response for GET /api/v1/commits/eval-history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalHistoryPage {
    pub total_count: i64,
    /// Total terminal evaluations before search and filters.
    #[serde(default)]
    pub domain_total: i64,
    pub page: i64,
    pub limit: i64,
    pub items: Vec<EvalHistoryItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvalQueueParams {
    #[serde(default = "default_eval_queue_limit")]
    pub limit: i64,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub flake: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub latest_only: bool,
}

fn default_eval_queue_limit() -> i64 {
    200
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvalHistoryParams {
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_limit")]
    pub limit: i64,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub flake: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub latest_only: bool,
}

/// Per-system policy matrix for a single commit evaluation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalPolicyMatrixResponse {
    /// Identifies the evaluated commit.
    pub commit_id: i32,
    /// Legacy display labels, retained for existing clients.
    pub policies: Vec<String>,
    /// Legacy derivation-result projection, retained for existing clients.
    pub systems: Vec<EvalPolicySystemRow>,
    /// Attempt-scoped provenance and outcomes; absent in older server responses.
    #[serde(default)]
    pub matrix: Option<super::eval_policy_matrix::EvalPolicyMatrixSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalPolicySystemRow {
    pub system_name: String,
    /// One entry per policy in `EvalPolicyMatrixResponse.policies`.
    pub results: Vec<String>,
    /// Parallel to `results` — per-policy detail/evidence. Empty vec or `None`
    /// entries mean no detail is available for that result.
    #[serde(default)]
    pub details: Vec<Option<String>>,
}

/// Dependency/derivation breakdown for a single commit evaluation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalDependencyGraphResponse {
    pub commit_id: i32,
    pub total_packages: i64,
    pub packages: Vec<EvalDependencyPackageRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalDependencyPackageRow {
    pub package_name: String,
    /// True when ready/pending counts represent real closure package counts.
    /// False means counts are only a temporary system-status fallback.
    pub closure_counted: bool,
    /// Systems with a completed build (store_path present / BuildComplete).
    pub ready_count: i64,
    /// Systems evaluated but not yet built (DryRunComplete / pending build).
    pub pending_count: i64,
    /// Systems whose eval or build failed.
    pub failed_count: i64,
}

// ─────────────────────────────────────────────────────────────────────────────
// System DTOs — GET /api/v1/systems, GET /api/v1/systems/:id
// ─────────────────────────────────────────────────────────────────────────────

/// Lightweight system representation for list views.
///
/// Contains just enough data to render a table row or card.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSummary {
    /// Stores operator labels independently of management mode and agent state.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Stores optional operator context; never included in metadata audit payloads.
    #[serde(default)]
    pub description: Option<String>,
    /// Identifies deployment authority independently of runtime health.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Associates an external resource with its authorized managed host.
    pub parent_host_id: Option<Uuid>,
    pub id: Uuid,
    pub hostname: String,
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    pub flake_id: Option<i32>,
    pub health_status: HealthStatus,
    pub deployment_status: DeploymentStatus,
    pub pipeline_stage: Option<PipelineStage>,
    pub cve_counts: CveSummary,
    pub nixos_version: Option<String>,
    pub last_seen: Option<DateTime<Utc>>,
    pub deployment_policy: String,
    #[serde(default)]
    pub fqdn: Option<String>,
    /// Per-system heartbeat interval in seconds. None means the agent uses the server default (600s).
    #[serde(default)]
    pub heartbeat_interval_secs: Option<i32>,
    /// Effective heartbeat interval in seconds: per-system override if set,
    /// otherwise the server-config default. Always present; use this for spinners.
    #[serde(default = "default_effective_heartbeat_interval_secs")]
    pub effective_heartbeat_interval_secs: i32,
    /// Linux kernel boot UUID from /proc/sys/kernel/random/boot_id.
    /// Used to distinguish system reboots from agent restarts.
    #[serde(default)]
    pub boot_id: Option<String>,
}

/// Full system representation for the detail view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemDetail {
    /// Stores operator labels retained across configuration sync and conversion.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Stores optional operator context, separate from runtime observations.
    #[serde(default)]
    pub description: Option<String>,
    /// Reports a mode change made by this edit only; ordinary reads omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_transition: Option<SystemManagementTransition>,
    /// Identifies deployment authority independently of configuration evidence.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Associates an external resource with its authorized managed host.
    pub parent_host_id: Option<Uuid>,
    /// Core identity.
    pub id: Uuid,
    pub hostname: String,
    #[serde(default)]
    pub fqdn: Option<String>,
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    pub is_active: bool,
    /// Stored concrete policy; an environment default was copied when saved.
    pub deployment_policy: String,
    /// Declared pin (full SHA) for a managed `pinned` system, if recorded.
    /// This is not a deployment target or an observation of running state.
    #[serde(default)]
    pub pinned_commit: Option<String>,

    /// Status indicators.
    pub health_status: HealthStatus,
    pub deployment_status: DeploymentStatus,
    pub pipeline_stage: Option<PipelineStage>,

    /// Software versions.
    pub nixos_version: Option<String>,
    pub kernel: Option<String>,
    pub agent_version: Option<String>,
    pub current_store_path: Option<String>,
    #[serde(default)]
    pub generation: Option<i32>,
    #[serde(default)]
    pub generation_matches_current_store_path: Option<bool>,

    /// Hardware information.
    pub hardware: SystemHardwareInfo,

    /// Network information.
    pub network: SystemNetworkInfo,

    /// Security posture.
    pub security: SystemSecurityInfo,

    /// CVE vulnerability counts.
    pub cve_counts: CveSummary,

    /// Flake and commit context.
    pub flake: Option<FlakeSummary>,

    /// Timestamps.
    pub last_seen: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Per-system heartbeat interval in seconds. None means the agent uses the server default (600s).
    #[serde(default)]
    pub heartbeat_interval_secs: Option<i32>,
    /// Effective heartbeat interval in seconds: per-system override if set,
    /// otherwise the server-config default. Always present; use this for spinners.
    #[serde(default = "default_effective_heartbeat_interval_secs")]
    pub effective_heartbeat_interval_secs: i32,
    /// Linux kernel boot UUID from /proc/sys/kernel/random/boot_id.
    /// Used to distinguish system reboots from agent restarts.
    #[serde(default)]
    pub boot_id: Option<String>,
    /// Authoritative restart classification written by the server on each startup heartbeat.
    /// Values: "system_reboot", "agent_restart", "unknown". None = no startup event processed yet.
    #[serde(default)]
    pub restart_type: Option<String>,
    /// Timestamp of the heartbeat that triggered the last restart classification.
    #[serde(default)]
    pub last_restart_at: Option<DateTime<Utc>>,
    /// Stable SHA256 fingerprint of the system's registered agent public key.
    /// Read-only display value derived from `systems.public_key` via
    /// `PublicKey::fingerprint()`. `None` only if the stored key fails to parse.
    #[serde(default)]
    pub public_key_fingerprint: Option<String>,
}

/// Reports an atomic mode change without implying deployment or runtime proof.
///
/// Mode changes never enqueue deployment work. Conversion into managed returns
/// `manual` policy; automatic or pinned policy requires a subsequent edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemManagementTransition {
    /// Identifies the prior authority re-read under the system lock.
    pub previous_mode: ManagementMode,
    /// Identifies the authority committed by this edit.
    pub management_mode: ManagementMode,
    /// Reports the committed policy, including manual initial enrollment.
    pub deployment_policy: String,
}

/// Hardware information subset for system detail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHardwareInfo {
    pub cpu_brand: Option<String>,
    pub cpu_cores: Option<i32>,
    pub memory_gb: Option<f64>,
    pub uptime_secs: Option<i64>,
    pub board_serial: Option<String>,
    pub bios_version: Option<String>,
}

/// Network information subset for system detail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemNetworkInfo {
    pub primary_ip: Option<String>,
    pub primary_mac: Option<String>,
    pub gateway_ip: Option<String>,
    #[serde(default = "default_system_reachability")]
    pub reachability: String,
}

fn default_system_reachability() -> String {
    "direct".to_string()
}

fn default_effective_heartbeat_interval_secs() -> i32 {
    600
}

/// Security posture subset for system detail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSecurityInfo {
    pub tpm_present: Option<bool>,
    pub secure_boot_enabled: Option<bool>,
    pub fips_mode: Option<bool>,
    pub selinux_status: Option<String>,
}

/// Flake context for a system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlakeSummary {
    pub id: i32,
    pub name: String,
    pub repo_url: String,
    pub latest_commit: Option<String>,
}

/// Flake registry item for flakes management view.
///
/// Enriched with latest commit summary and environment names so the initial
/// Flakes view can render from a single registry response without fetching
/// timelines or the full systems list (TASK-397).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlakeRegistryItem {
    pub id: i32,
    pub name: String,
    pub repo_url: String,
    pub branch: String,
    pub build_scope: String,
    pub system_count: i64,
    /// Current sync state: "unknown" | "synced" | "syncing" | "error"
    pub sync_status: String,
    /// Timestamp of the most recent sync attempt (success or failure).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<DateTime<Utc>>,
    /// The error text from the most recent failed sync, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync_error: Option<String>,

    // ----- Enriched fields (TASK-397) -----
    /// Hash of the latest commit visible on the tracked branch (from snapshot
    /// or commit table). `None` if the flake has no commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_hash: Option<String>,
    /// Commit message of the latest visible commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_message: Option<String>,
    /// Author of the latest visible commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_author: Option<String>,
    /// Timestamp of the latest visible commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_commit_timestamp: Option<DateTime<Utc>>,
    /// Aggregate build status of the latest visible commit.
    /// One of: "building", "queued", "failed", "complete", or `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_status: Option<String>,
    /// Evaluation status of the latest visible commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation_status: Option<String>,
    /// Sorted, deduplicated environment names associated with this flake's
    /// active systems. Empty array if no systems exist.
    #[serde(default)]
    pub environments: Vec<String>,
    /// Total number of commits currently visible on the tracked branch.
    /// When a branch snapshot exists, this is the snapshot row count.
    /// Otherwise it is the count of commits in the commits table.
    pub total_commit_count: i64,
}

/// Navigation badge aggregate — counts of items needing attention per view,
/// computed relative to the requesting user's last acknowledgment of each
/// category (see `queries::navigation`), not raw totals. Returned by
/// GET /api/v1/navigation/badges; polled by the sidebar every 30s.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NavigationBadges {
    /// Server-side timestamp captured with `NOW()` at the moment this response
    /// was computed. Clients MUST echo this value back as `observed_at` in the
    /// POST /navigation/acknowledge body so the acknowledgment baseline is
    /// anchored to exactly what the client was shown, not to the (later) time
    /// the POST was received. This prevents a failure that arrives after the
    /// badge response but before the user clicks acknowledge from being silently
    /// consumed.
    #[serde(default)]
    pub observed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Systems whose health is "critical" or "offline" — current total shown
    /// only if the count or alerting-ID set changed since last acknowledgment.
    pub systems_attention: i64,
    pub systems_total: i64,
    /// MD5 of the sorted set of alerting system IDs at query time. Clients
    /// must echo this in the acknowledge body so replacement failures (same
    /// count, different alerting IDs) resurface after acknowledgment.
    #[serde(default)]
    pub systems_fingerprint: Option<String>,
    /// Flakes whose sync_status is "error" and last_sync_at is newer than the
    /// user's last acknowledgment of the flakes category.
    pub flakes_errored: i64,
    pub flakes_total: i64,
    /// Environments containing ≥1 attention system — current total shown only
    /// if the count or alerting-ID set changed since last acknowledgment.
    pub environments_attention: i64,
    pub environments_total: i64,
    /// MD5 of the sorted set of alerting environment IDs at query time.
    #[serde(default)]
    pub environments_fingerprint: Option<String>,
    /// Build jobs that failed and completed after the user's last
    /// acknowledgment of the builds category.
    pub builds_failed_new: i64,
    /// Commit evaluations that failed and completed after the user's last
    /// acknowledgment of the evals category.
    pub evals_failed_new: i64,
    /// Critical CVEs first detected after the user's last acknowledgment of
    /// the cves category.
    pub cves_critical_new: i64,
    /// Server canonical occurrence IDs that the current user can dismiss for
    /// each category. Empty when no eligible occurrences are present.
    #[serde(default)]
    pub builds_occurrence_ids: Vec<String>,
    #[serde(default)]
    pub evals_occurrence_ids: Vec<String>,
    #[serde(default)]
    pub flakes_occurrence_ids: Vec<String>,
    #[serde(default)]
    pub systems_occurrence_ids: Vec<String>,
    #[serde(default)]
    pub environments_occurrence_ids: Vec<String>,
    #[serde(default)]
    pub cves_occurrence_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlakeCredentialSummary {
    pub flake_id: i32,
    pub auth_type: String,
    pub username: Option<String>,
    pub ssh_username: Option<String>,
    pub has_secret: bool,
}

/// Per-environment system health + risk rollup.
///
/// Derives operational counts from active managed machines assigned to the
/// environment. Health categories sum to `active_system_count`. Flake names
/// describe active registrations in all management modes.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EnvironmentRollup {
    /// Counts active managed machines included in this health rollup.
    pub active_system_count: i64,
    /// Systems in the `healthy` state.
    pub healthy: i64,
    /// Systems in the `warning` state.
    pub warning: i64,
    /// Systems in the `critical` state.
    pub critical: i64,
    /// Systems in the `offline` state.
    pub offline: i64,
    /// Sums distinct Current-authorized CRITICAL+HIGH CVEs per managed machine.
    pub cve_critical_high: i64,
    /// Names flakes assigned to active registrations in all management modes.
    pub flakes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentCacheSummary {
    pub name: String,
    pub url: String,
    pub cache_type: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentComplianceSummary {
    pub id: uuid::Uuid,
    pub name: String,
    pub framework: String,
}

/// Environment summary for API responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentSummary {
    pub id: uuid::Uuid,
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    pub is_active: bool,
    /// Counts all registrations, including inactive resources and all modes.
    pub system_count: i64,
    /// Per-environment health breakdown, CVE totals, and flakes.
    #[serde(default)]
    pub rollup: EnvironmentRollup,
    #[serde(default)]
    pub default_policy: Option<String>,
    #[serde(default)]
    pub auto_sync: Option<bool>,
    #[serde(default)]
    pub requires_approval: Option<bool>,
    #[serde(default)]
    pub is_production: Option<bool>,
    #[serde(default)]
    pub role_assignment_count: Option<i64>,
    #[serde(default)]
    pub cache: Option<EnvironmentCacheSummary>,
    #[serde(default)]
    pub compliance_bundle: Option<EnvironmentComplianceSummary>,
    /// Active versioned bundle assignments, loaded with the environment list.
    #[serde(default)]
    pub compliance_assignments: Vec<AssignmentResponse>,
}

/// Request payload for creating an environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateEnvironmentRequest {
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    pub is_active: bool,
    #[serde(default)]
    pub default_policy: Option<String>,
    #[serde(default)]
    pub auto_sync: Option<bool>,
    #[serde(default)]
    pub requires_approval: Option<bool>,
    #[serde(default)]
    pub is_production: Option<bool>,
}

/// Request payload for updating an environment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEnvironmentRequest {
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    #[serde(default)]
    pub default_policy: Option<String>,
    #[serde(default)]
    pub auto_sync: Option<bool>,
    #[serde(default)]
    pub requires_approval: Option<bool>,
    #[serde(default)]
    pub is_production: Option<bool>,
}

/// Request payload for updating environment required policies only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEnvironmentPoliciesRequest {
    pub required_policy_ids: Vec<uuid::Uuid>,
}

/// A deployment policy available in the system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentPolicySummary {
    pub id: uuid::Uuid,
    pub version_id: Option<uuid::Uuid>,
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub config: serde_json::Value,
    pub enabled: bool,
    /// Policy category from current version's compliance_metadata
    #[serde(default)]
    pub category: Option<String>,
    /// Framework from current version's compliance_metadata
    #[serde(default)]
    pub framework: Option<String>,
    /// Severity from current version's compliance_metadata
    #[serde(default)]
    pub severity: Option<String>,
    /// NIST 800-53 control family
    #[serde(default)]
    pub control_family: Option<String>,
    /// CMMC 2.0 level
    #[serde(default)]
    pub cmmc_level: Option<i32>,
    /// CIS Benchmark section
    #[serde(default)]
    pub cis_section: Option<String>,
    /// Human-readable rationale
    #[serde(default)]
    pub rationale: Option<String>,
    /// Number of trusted/eligible policy_requirement_mappings for this policy version
    #[serde(default)]
    pub mapped_requirement_count: i64,
    /// Number of distinct bundle lineages using this policy version
    #[serde(default)]
    pub bundle_usage_count: i64,
    /// Evidence collection specifications for this policy (for ATO audit trails)
    #[serde(default)]
    pub evidence_specs: Vec<EvidenceSpec>,
}

/// A retained record that prevents permanent deletion. These are returned by
/// deletion preflight endpoints; DELETE reruns the same checks transactionally
/// before it removes anything.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletionBlocker {
    /// Stable server-side classification used by preflight and DELETE conflicts.
    pub kind: String,
    pub code: String,
    pub message: String,
    /// True when DELETE will remove this draft-only dependent record in its
    /// transaction. False means retained history or a protected record blocks it.
    pub removable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_ids: Vec<Uuid>,
}

/// Whether a policy or bundle lineage can be permanently deleted without
/// removing audit, source, publication, or assignment history.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletionEligibility {
    /// True when all listed dependent records are removable in this delete transaction.
    pub eligible: bool,
    #[serde(default)]
    pub blockers: Vec<DeletionBlocker>,
}

/// Requests eligibility checks and deletion for multiple policy lineages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkDeletePoliciesRequest {
    /// Identifies each policy lineage to process exactly once.
    pub policy_ids: Vec<Uuid>,
}

/// One policy that a bulk-delete request could not remove, with the same
/// authoritative eligibility payload the single-policy delete endpoint
/// returns on conflict.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BulkDeleteSkippedPolicy {
    /// Identifies the policy lineage that was not deleted.
    pub policy_id: Uuid,
    /// Stable machine-readable reason: "not_found" or "deletion_blocked".
    pub reason: String,
    /// Provides blockers when `reason` is `deletion_blocked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligibility: Option<DeletionEligibility>,
}

/// Response for a bulk-delete request. Every requested id resolves into
/// exactly one of `deleted` or `skipped`. Expected immutable-history blockers
/// do not block other eligible policies, while an unexpected database error
/// rolls back the complete bulk transaction rather than hiding committed
/// partial results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkDeletePoliciesResponse {
    /// Identifies policy lineages deleted by the transaction.
    pub deleted: Vec<Uuid>,
    /// Reports every requested lineage that was not deleted.
    pub skipped: Vec<BulkDeleteSkippedPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentPolicyVersionSummary {
    pub id: Uuid,
    pub policy_id: Uuid,
    pub version: String,
    pub publication_state: String,
    #[serde(default)]
    pub trust_state: String,
    pub semantic_digest: String,
    pub created_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
    pub derived_from_version_id: Option<Uuid>,
    #[serde(default)]
    pub is_current_published: bool,
    #[serde(default)]
    pub is_current_draft: bool,
    /// Version payload used by policy management to inspect historical revisions.
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub config: serde_json::Value,
    pub enabled: bool,
    /// Normalised SRG IDs for this exact version (derived from compliance_metadata).
    #[serde(default)]
    pub srg_ids: Vec<String>,
    /// Normalised CCI IDs for this exact version (derived from compliance_metadata).
    #[serde(default)]
    pub cci_ids: Vec<String>,
    /// Policy category: "deployment", "pipeline", "rollout", "security"
    #[serde(default)]
    pub category: Option<String>,
    /// Framework string, e.g. "DISA STIG", "NIST 800-53", "CMMC 2.0", "CIS Benchmark", or custom
    #[serde(default)]
    pub framework: Option<String>,
    /// Severity: "high", "medium", "low" — None means unrated
    #[serde(default)]
    pub severity: Option<String>,
    /// NIST 800-53 control family, e.g. "AC", "AU", "CM", "IA", "SC", "SI", "MP"
    #[serde(default)]
    pub control_family: Option<String>,
    /// CMMC 2.0 maturity level: 1, 2, or 3
    #[serde(default)]
    pub cmmc_level: Option<i32>,
    /// CIS Benchmark section, e.g. "5.2.3"
    #[serde(default)]
    pub cis_section: Option<String>,
    /// Human-readable rationale for this control
    #[serde(default)]
    pub rationale: Option<String>,
    /// User UUID who created this version (if available)
    #[serde(default)]
    pub created_by: Option<Uuid>,
    /// Human-readable display name of the user who created this version (username or email)
    #[serde(default)]
    pub created_by_display: Option<String>,
    /// Reports that an owner access token created this version through MCP
    /// (migration 0344). `created_by` is then the token owner.
    #[serde(default)]
    pub created_via_agent: bool,
    /// Gives the token name recorded when the version was created through MCP.
    /// The name is a snapshot and stays after the token is deleted; it is
    /// `None` for browser-created versions.
    #[serde(default)]
    pub created_access_token_name: Option<String>,
    /// Evidence collection specifications for ATO audits
    #[serde(default)]
    pub evidence_specs: Vec<EvidenceSpec>,
    /// Authoritative imported-origin provenance for this exact version.
    ///
    /// Empty for policies authored in Crystal Forge. Populated from
    /// `compliance_source_artifacts`, `compliance_source_object_mappings`, and
    /// `deployment_policy_versions.source_artifact_id`, including origins
    /// inherited through `derived_from_version_id` ancestry so a refined draft
    /// keeps the imported origin of the version it was derived from.
    #[serde(default)]
    pub provenance: Vec<PolicyOriginProvenance>,
}

/// One authoritative imported-origin record for a policy version.
///
/// Read-only by construction: provenance is recorded at import time and is
/// never accepted on create/update requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PolicyOriginProvenance {
    /// Immutable source artifact the policy originated from.
    pub source_artifact_id: Uuid,
    /// Gives the imported artifact's original filename.
    pub filename: String,
    /// Gives the media type used to select the artifact parser.
    pub media_type: String,
    /// Gives the lowercase SHA-256 digest of the imported artifact bytes.
    pub sha256: String,
    /// Gives the parser version that produced the source mapping.
    pub parser_version: String,
    /// Gives the XCCDF version detected by the parser, if present.
    #[serde(default)]
    pub detected_xccdf_version: Option<String>,
    /// Source-object mapping identity, when the artifact recorded which source
    /// object (normally an XCCDF rule) produced this policy version.
    #[serde(default)]
    pub object_kind: Option<String>,
    /// Identifies the source object within the artifact, if recorded.
    #[serde(default)]
    pub source_identity: Option<String>,
    /// Describes how faithfully the policy represents the source object.
    #[serde(default)]
    pub fidelity: Option<String>,
    /// Identifies the user who imported the artifact, if retained.
    #[serde(default)]
    pub imported_by: Option<Uuid>,
    /// Gives the current display name for the importing user, if available.
    #[serde(default)]
    pub imported_by_display: Option<String>,
    /// Records when Crystal Forge imported the artifact.
    pub imported_at: DateTime<Utc>,
    /// Version that carries the authoritative origin record. Equal to the
    /// requested version for a direct import.
    pub origin_policy_version_id: Uuid,
    /// Derivation distance from the requested version to the origin version.
    pub lineage_depth: i32,
    /// True when the origin was inherited from an ancestor version rather than
    /// recorded directly on this version.
    pub inherited: bool,
}

/// Evidence collection specification for a control or policy.
/// Describes the authoritative evidence needed to satisfy an ATO requirement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "details")]
pub enum EvidenceKind {
    /// Command execution proof: cmd output must match expect pattern
    Command { cmd: String, expect: String },
    /// System journal or event log: unit/source with match_text filter
    Log {
        source: String,
        unit: String,
        match_text: String,
    },
    /// File presence/state: path with optional annotation
    File { path: String, note: Option<String> },
    /// systemd/systemctl unit state: requires exact state value
    UnitState { unit: String, state: String },
    /// NixOS eval attribute: attr path to be evaluated
    EvalAttr { attr: String },
    /// Human attestation: reviewer assertion with optional note
    Attestation { note: String },
}

/// Single versioned evidence spec within a policy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EvidenceSpec {
    /// Spec type and parameters
    #[serde(flatten)]
    pub kind: EvidenceKind,
    /// Optional required-fields map (validation dictionary)
    #[serde(default)]
    pub required_fields: std::collections::HashMap<String, String>,
}

/// An exact policy-version member of a selected bundle version.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BundleVersionPolicyMembership {
    pub policy_version_id: Uuid,
    pub policy_lineage_id: Uuid,
    pub policy_order: i32,
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub enabled: bool,
}

/// Bundle membership and resolved active-system usage for one exact policy version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyVersionUsageResponse {
    pub policy_version_id: Uuid,
    pub bundle_versions: Vec<PolicyVersionBundleUsage>,
    pub systems: Vec<PolicyVersionSystemUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct PolicyVersionBundleUsage {
    pub bundle_id: Uuid,
    pub bundle_name: String,
    pub bundle_version_id: Uuid,
    pub bundle_version: String,
    pub publication_state: String,
    pub policy_order: i32,
    pub is_current_published: bool,
    pub is_current_draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyVersionSystemUsage {
    pub system_id: Uuid,
    pub hostname: String,
    pub environment: Option<String>,
    pub bundle_id: Uuid,
    pub bundle_name: String,
    pub bundle_version_id: Uuid,
    pub bundle_version: String,
    pub source: String,
    pub enforcement_mode: String,
}

/// An exact requirement-version member of a selected bundle version.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BundleVersionRequirementMembership {
    pub requirement_version_id: Uuid,
    pub requirement_id: Uuid,
    pub framework_id: Uuid,
    pub framework_version_id: Uuid,
    pub framework_name: String,
    pub framework_version: String,
    pub external_id: String,
    pub title: Option<String>,
    pub kind: String,
    pub selected: bool,
    pub requirement_order: i32,
}

/// Environment with its required policies (the baseline).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentWithPolicies {
    pub id: uuid::Uuid,
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    pub is_active: bool,
    pub system_count: i64,
    /// The required policy IDs that form the baseline for this environment.
    pub required_policy_ids: Vec<uuid::Uuid>,
}

/// Bulk mapping of environment IDs to required policies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentPolicyMapEntry {
    pub environment_id: uuid::Uuid,
    pub required_policy_ids: Vec<uuid::Uuid>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Compliance DTOs — /api/v1/compliance/*
// ─────────────────────────────────────────────────────────────────────────────

/// A custom, server-managed group of compliance policies. Policy references are
/// intentionally not resolved so a scheme can retain stale policy lineages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComplianceGroupingSchemeGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub query: String,
    #[serde(default)]
    pub pinned_policy_ids: Vec<Uuid>,
    #[serde(default)]
    pub excluded_policy_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComplianceGroupingScheme {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub groups: Vec<ComplianceGroupingSchemeGroup>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceGroupingSchemeRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub groups: Vec<ComplianceGroupingSchemeGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceBundleSummary {
    pub id: uuid::Uuid,
    pub name: String,
    pub framework: String,
    pub version: String,
    pub description: Option<String>,
    pub layer: String,
    pub owner: String,
    pub last_review: Option<DateTime<Utc>>,
    pub policy_ids: Vec<uuid::Uuid>,
    pub required_envs: Vec<ComplianceEnvironmentRef>,
    pub policy_count: i64,
    pub requirement_count: i64,
    /// Deprecated compatibility alias for the legacy policy count.
    pub control_count: i64,
    pub environment_count: i64,
    /// Active versioned bundle assignments across environment and system scopes.
    #[serde(default)]
    pub active_assignment_count: i64,
    /// Exact draft bundle-version ID, or `None` if no mutable draft exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_draft_version_id: Option<uuid::Uuid>,
    /// Exact published (accepted) bundle-version ID, or `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_published_version_id: Option<uuid::Uuid>,
    /// Human-readable version string for the current draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_draft_version: Option<String>,
    /// Human-readable version string for the current published version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_published_version: Option<String>,
    /// Immutable revisions belonging to this bundle lineage, ordered newest first.
    #[serde(default)]
    pub versions: Vec<ComplianceBundleVersionSummary>,
    #[serde(default)]
    pub applicable_system_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_score: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceBundleVersionSummary {
    pub id: uuid::Uuid,
    pub bundle_id: uuid::Uuid,
    pub version: String,
    pub publication_state: String,
    pub trust_state: String,
    pub semantic_digest: String,
    pub created_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
    pub derived_from_version_id: Option<uuid::Uuid>,
    pub policy_count: i64,
    pub requirement_count: i64,
    /// Deprecated compatibility alias for the legacy policy count.
    pub control_count: i64,
    #[serde(default)]
    pub is_current_published: bool,
    #[serde(default)]
    pub is_current_draft: bool,
    /// Reports that an owner access token created this version through MCP
    /// (migration 0345). `created_by` is then the token owner.
    #[serde(default)]
    pub created_via_agent: bool,
    /// Gives the token name recorded when the version was created through MCP.
    /// The name is a snapshot and stays after the token is deleted; it is
    /// `None` for browser-created versions.
    #[serde(default)]
    pub created_access_token_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceEnvironmentRef {
    pub id: uuid::Uuid,
    pub name: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceBundleSystemsResponse {
    pub bundle_id: uuid::Uuid,
    #[serde(default)]
    pub bundle_version_id: Option<uuid::Uuid>,
    pub systems: Vec<ComplianceSystemRollup>,
    pub totals: ComplianceRollupTotals,
}

/// Response for GET /api/v1/systems/:system_id/compliance
/// Returns bundles applicable to the system with their rollups.
///
/// This endpoint is all-or-nothing: infrastructure failures (database errors,
/// missing policies) fail the entire request. Individual bundle computation
/// uses deterministic logic with no fallible operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemComplianceBundlesResponse {
    pub system_id: uuid::Uuid,
    pub bundles: Vec<SystemComplianceBundle>,
    /// Effective direct environment/system policies, excluding bundle members.
    pub direct_rollup: ComplianceSystemRollup,
    /// The authoritative deduplicated effective policy set for this system.
    pub overall_rollup: ComplianceSystemRollup,
}

/// Gives one bundle lineage and its system-specific effective assignment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemComplianceBundle {
    /// Contains catalog metadata; its global pointers are not assignment authority.
    pub bundle: ComplianceBundleSummary,
    /// Contains the effective policy results for this system and bundle.
    pub rollup: ComplianceSystemRollup,
    /// Identifies the active system/environment assignment's immutable bundle version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_bundle_version_id: Option<uuid::Uuid>,
    /// Gives the selected assignment snapshot's `enforce` or `report_only` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ComplianceRollupTotals {
    pub system_count: i64,
    pub fully_compliant_count: i64,
    pub pass: i64,
    pub warn: i64,
    pub fail: i64,
    pub waiver: i64,
    /// Total policy slots across all systems (includes disabled/unsupported).
    pub total_controls: i64,
    /// Controls that were actually evaluated (excludes disabled/unsupported).
    /// Used as the denominator for overall_score.
    #[serde(default)]
    pub evaluated_controls: i64,
    pub overall_score: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceSystemRollup {
    pub system_id: uuid::Uuid,
    pub hostname: String,
    pub environment: Option<String>,
    pub applies: bool,
    /// Total policy slots in the bundle (includes disabled/unsupported).
    pub total: i64,
    /// Controls that were actually evaluated for this system.
    /// Use this as the score denominator; total includes non-evaluated policies.
    #[serde(default)]
    pub evaluated_total: i64,
    pub pass: i64,
    pub warn: i64,
    pub fail: i64,
    pub waiver: i64,
    /// Selected controls with no applicable evidence.
    #[serde(default)]
    pub not_checked: i64,
    /// Selected controls that do not apply to the target.
    #[serde(default)]
    pub not_applicable: i64,
    /// Controls for which evaluation failed.
    #[serde(default)]
    pub error: i64,
    /// Report-only controls in the effective set.
    #[serde(default)]
    pub report_only: i64,
    pub score: i64,
    /// Resolution state for assignment-aware rollups. A conflict or unavailable
    /// exact revision must not be presented as a baseline compliance score.
    #[serde(default)]
    pub resolution_state: Option<String>,
    /// Assignment status: "current" = assigned to latest bundle version, "pinned" = assigned to specific older version,
    /// or null if no assignment exists or system doesn't apply.
    #[serde(default)]
    pub assignment_status: Option<String>,
    /// Reason for the assignment (e.g. "migration in progress", "vendor testing").
    #[serde(default)]
    pub assignment_reason: Option<String>,
    /// User who approved the assignment.
    #[serde(default)]
    pub assignment_approved_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceControlStatus {
    Pass,
    Warn,
    Fail,
    Waiver,
    /// Control is selected but no applicable evidence was found.
    NotChecked,
    /// Control does not apply to this target.
    NotApplicable,
    /// Evaluator encountered an error attempting to assess the control.
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceEvidenceResponse {
    pub bundle_id: uuid::Uuid,
    #[serde(default)]
    pub bundle_version_id: Option<uuid::Uuid>,
    /// Framework from the exact bundle version used to produce this evidence.
    #[serde(default)]
    pub framework: Option<String>,
    pub system_id: uuid::Uuid,
    pub hostname: String,
    pub controls: Vec<ComplianceControlEvidence>,
    #[serde(default)]
    pub resolution_state: Option<String>,
}

/// Identifies one authoritative requirement release mapped to evidence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceRequirementIdentity {
    /// Identifies the immutable requirement version.
    pub requirement_version_id: uuid::Uuid,
    /// Contains the framework-published requirement or control identifier.
    pub external_id: String,
    /// Contains the optional human-readable requirement title.
    pub title: Option<String>,
    /// Identifies the authoritative framework lineage.
    pub framework_id: uuid::Uuid,
    /// Contains the human-readable framework name.
    pub framework_name: String,
    /// Identifies the immutable framework release.
    pub framework_version_id: uuid::Uuid,
    /// Contains the human-readable framework release version.
    pub framework_version: String,
    /// Contains the optional human-readable framework release title.
    pub framework_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceControlEvidence {
    pub policy_id: uuid::Uuid,
    pub policy_name: String,
    pub status: ComplianceControlStatus,
    pub severity: String,
    pub summary: String,
    pub evidence_items: Vec<ComplianceEvidenceItem>,
    pub framework_mapping: String,
    /// Provides normalized identities in addition to the legacy mapping string.
    #[serde(default)]
    pub requirements: Vec<ComplianceRequirementIdentity>,
    /// Reports constituent outcomes when this control uses a composite policy.
    #[serde(default)]
    pub composite_result: Option<CompositeAssessmentResult>,
    /// Stable remediation identity for this system and policy lineage.
    #[serde(default)]
    pub finding_id: Option<uuid::Uuid>,
    /// Authoritative non-composite observation used for POA&M mutations.
    #[serde(default)]
    pub finding_observation: Option<crate::models::poam::FindingObservationReference>,
    /// True when this control is composite even if no exact assessment exists yet.
    #[serde(default)]
    pub composite_expected: bool,
    /// Grouping metadata from the exact policy version used for this control.
    #[serde(default)]
    pub control_family: Option<String>,
    #[serde(default)]
    pub cmmc_level: Option<i32>,
    #[serde(default)]
    pub cis_section: Option<String>,
}

/// Reports the persisted composite assessment used for compliance evidence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAssessmentResult {
    /// Identifies the exact assessment when one has been persisted.
    #[serde(default)]
    pub assessment_id: Option<uuid::Uuid>,
    /// Identifies the evaluation attempt that supplied evaluation-phase evidence.
    #[serde(default)]
    pub evaluation_attempt_id: Option<uuid::Uuid>,
    /// Identifies the immutable policy version assessed.
    pub policy_version_id: uuid::Uuid,
    /// Identifies the assessed deployment target when available.
    #[serde(default)]
    pub target_store_path: Option<String>,
    /// Binds the assessment to the effective policy-version set.
    #[serde(default)]
    pub effective_set_digest: Option<String>,
    /// Binds the assessment to the effective composite configuration.
    #[serde(default)]
    pub effective_config_digest: Option<String>,
    /// Gives the aggregate status without promoting errors or unchecked rules.
    pub overall_status: String,
    /// Reports each constituent rule outcome in policy order.
    pub rule_results: Vec<CompositeAssessmentRuleResult>,
}

/// Reports one phase-specific rule result within a composite assessment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositeAssessmentRuleResult {
    /// Identifies the immutable rule within its policy version.
    pub rule_id: uuid::Uuid,
    /// Gives the serialized composite rule kind.
    pub kind: String,
    /// Gives the enforcement phase that produced the result.
    pub phase: String,
    /// Gives the normalized pass, fail, error, or not-checked status.
    pub status: String,
    /// Explains the result for operators and audit records.
    pub detail: String,
    /// Preserves source-specific evidence without changing the common result shape.
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceEvidenceItem {
    pub kind: String,
    pub label: String,
    pub body: String,
    pub artifact: Option<ComplianceEvidenceArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceEvidenceArtifact {
    pub artifact_type: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateComplianceBundleRequest {
    pub name: String,
    pub framework: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub layer: Option<String>,
    pub required_envs: Vec<uuid::Uuid>,
    pub policy_ids: Vec<uuid::Uuid>,
    #[serde(default)]
    pub requirement_version_ids: Vec<uuid::Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateComplianceBundleRequest {
    pub name: String,
    pub framework: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub required_envs: Vec<uuid::Uuid>,
    pub policy_ids: Vec<uuid::Uuid>,
    #[serde(default)]
    pub requirement_version_ids: Vec<uuid::Uuid>,
}

/// Request payload for creating a flake registry entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateFlakeRequest {
    pub name: String,
    pub repo_url: String,
    pub branch: Option<String>,
    pub build_scope: Option<String>,
    /// Credential type the client will save next (`none`, `pat`,
    /// `username_password` or `ssh_key`). When present, `repo_url` must suit
    /// it, so a client can change the URL and credential type together.
    #[serde(default)]
    pub credential_auth_type: Option<String>,
}

/// Request payload for updating a flake registry entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateFlakeRequest {
    pub name: String,
    pub repo_url: String,
    pub branch: Option<String>,
    pub build_scope: Option<String>,
    /// Credential type the client will save next. When absent, the update is
    /// checked against the flake's stored credential instead.
    #[serde(default)]
    pub credential_auth_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateFlakeCredentialRequest {
    pub auth_type: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateFlakeCredentialRequest {
    pub auth_type: Option<String>,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestFlakeCredentialRequest {
    pub repo_url: Option<String>,
    pub branch: Option<String>,
    pub auth_type: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
    pub use_stored_secret_if_empty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestFlakeCredentialResponse {
    pub ok: bool,
    pub message: String,
    pub branch: String,
}

/// A flake with its commit timeline for the dashboard widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeTimeline {
    pub flake_id: i32,
    pub flake_name: String,
    pub repo_url: String,
    pub commits: Vec<FlakeCommit>,
}

/// A commit in a flake timeline with deployment status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeCommit {
    pub id: i32,
    pub hash: String,
    pub message: String,
    pub author: String,
    pub committed_at: DateTime<Utc>,
    pub system_count: i64,
    pub commits_behind: i64,
    /// nixosConfigurations discovered at this commit.
    ///
    /// Entries may include the suffix " [CF system]" when the configuration
    /// name matches a Crystal Forge system deployed at this commit.
    pub systems: Vec<String>,
    /// Per-configuration path details shown in commit details.
    #[serde(default)]
    pub system_paths: Vec<FlakeCommitSystemPath>,
    pub build_status: Option<BuildStatus>,
    #[serde(default)]
    pub evaluation_status: Option<String>,
    /// Error message if evaluation failed.
    #[serde(default)]
    pub evaluation_error_message: Option<String>,
    /// Cached evaluation metadata (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<CommitMetadata>,
}

/// Path details for a single nixosConfiguration at a commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeCommitSystemPath {
    /// Configuration name under nixosConfigurations.
    pub config_name: String,
    /// True when this config maps to an active Crystal Forge system.
    #[serde(default)]
    pub is_cf_system: bool,
    /// Hostname of the mapped Crystal Forge system, when available.
    #[serde(default)]
    pub cf_hostname: Option<String>,
    /// Number of active Crystal Forge systems mapped to this config.
    #[serde(default)]
    pub mapped_host_count: i64,
    /// Store path associated with this config for the commit, when available.
    #[serde(default)]
    pub expected_store_path: Option<String>,
    /// Latest agent-reported current store path for mapped system, when available.
    #[serde(default)]
    pub current_store_path: Option<String>,
    /// Whether this config can trigger an immediate CVE scan.
    #[serde(default)]
    pub cve_scan_eligible: bool,
    /// Why immediate CVE scan is blocked (when ineligible).
    #[serde(default)]
    pub cve_scan_blocked_reason: Option<String>,
}

/// Cached evaluation metadata for fast UI rendering
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitMetadata {
    pub total_systems: i32,
    pub systems_passed_policy: i32,
    pub systems_failed_policy_strict: i32,
    pub systems_failed_policy_non_strict: i32,
    pub has_nix_eval_error: bool,
    pub has_policy_failures: bool,
    pub all_systems_passed: bool,
}

/// Response containing the git diff for a specific commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitDiffResponse {
    pub commit_hash: String,
    pub diff: String,
}

/// Request payload for creating a new system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSystemRequest {
    /// Supplies labels in every mode; whitespace and duplicates are normalized.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Supplies optional operator notes; blank text becomes absent.
    pub description: Option<String>,
    /// Records a managed host address without creating a transport channel.
    pub fqdn: Option<String>,
    /// Records existing direct/pull reachability; omission retains legacy direct.
    #[serde(default = "default_system_reachability")]
    pub reachability: String,
    /// Defaults legacy registration requests to managed enrollment.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Associates external resources only; the server validates host scope.
    pub parent_host_id: Option<Uuid>,
    pub hostname: String,
    pub system_configuration_name: Option<String>,
    /// Requires a valid enrollment key for managed mode; forbidden otherwise.
    pub public_key: Option<String>,
    pub environment: Option<String>,
    pub flake_name: Option<String>,
    /// `manual`, `auto_latest`, `pinned`, or [`ENVIRONMENT_DEFAULT_POLICY`].
    /// The last is resolved to the environment's current concrete policy when
    /// saved; only the concrete value is stored.
    pub deployment_policy: String,
}

/// Request-only deployment policy token.
///
/// The server copies the target environment's current `default_policy` at save
/// time and stores that concrete value. Later environment-default changes do
/// not update the registration; there is no live inheritance.
pub const ENVIRONMENT_DEFAULT_POLICY: &str = "environment_default";

/// Updates metadata and explicitly requested management authority atomically.
/// Conversion into managed requires a new key and an explicit manual policy;
/// operators can enable automatic deployment in a subsequent edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSystemRequest {
    /// Preserves omitted labels; null or an empty array clears all labels.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub tags: FieldUpdate<Vec<String>>,
    /// Preserves omitted notes; null or blank text clears them.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub description: FieldUpdate<String>,
    /// Preserves omission; null resets to legacy direct reachability.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub reachability: FieldUpdate<String>,
    /// Preserves the stored mode when omitted; never implicitly enrolls.
    pub management_mode: Option<ManagementMode>,
    /// Supplies new credentials only with an explicit managed-mode request.
    pub public_key: Option<String>,
    /// Preserves, clears, or sets the external resource's host association.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub parent_host_id: FieldUpdate<Uuid>,
    pub hostname: String,
    /// Tri-state FQDN update. Omitting the key preserves the persisted FQDN;
    /// sending `null` (or an empty string, normalized server-side) clears it.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub fqdn: FieldUpdate<String>,
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    pub flake_name: Option<String>,
    /// Concrete policy or [`ENVIRONMENT_DEFAULT_POLICY`], resolved when saved.
    pub deployment_policy: String,
    /// Full commit SHA of the registered flake to hold a `pinned` managed
    /// system on. Omission preserves the pin; null clears it. Saving a pin
    /// never requests or queues a deployment.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub pinned_commit: FieldUpdate<String>,
    /// Tri-state heartbeat interval in seconds. Omitting the key preserves the persisted value;
    /// sending `null` clears it (falls back to server default of 600s); sending a value sets it.
    /// Valid range: 15-900 seconds.
    ///
    /// `skip_serializing_if` is required: without it, `Unset` serializes as `null`,
    /// which a receiving server interprets as `Clear` and wipes the stored override.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub heartbeat_interval_secs: FieldUpdate<i32>,
}

/// Request payload for updating a system's public key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSystemPublicKeyRequest {
    pub public_key: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Pagination
// ─────────────────────────────────────────────────────────────────────────────

/// Wrapper for paginated list responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaginatedResponse<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

impl<T> PaginatedResponse<T> {
    /// Number of pages given the current `per_page`.
    pub fn total_pages(&self) -> i64 {
        if self.per_page == 0 {
            return 0;
        }
        (self.total + self.per_page - 1) / self.per_page
    }
}

/// Query parameters for the systems list endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SystemsListParams {
    /// Matches one exact operator label before pagination and total calculation.
    pub tag: Option<String>,
    /// Filters authorized resources before pagination and total calculation.
    pub management_mode: Option<ManagementMode>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub search: Option<String>,
    pub health_status: Option<HealthStatus>,
    pub deployment_status: Option<DeploymentStatus>,
    pub environment: Option<String>,
    pub sort_by: Option<String>,
    pub sort_order: Option<SortOrder>,
}

/// Request payload for rolling a system back to a specific commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemRollbackRequest {
    pub target_commit: String,
}

/// Request payload for rolling a system back to an exactly retained generation artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemRollbackGenerationRequest {
    /// Durable retained generation-artifact identity preferred by new clients.
    #[serde(default)]
    pub generation_snapshot_id: Option<Uuid>,
    /// System-local retained generation identity.
    #[serde(default)]
    pub generation: Option<i32>,
    /// Optional legacy narrowing hint. This field cannot authorize rollback by itself.
    #[serde(default)]
    pub store_path: Option<String>,
}

/// Selects how a manual deployment request treats an `auto_latest` policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentAction {
    /// Preserves the pre-TASK-440 omitted field for manual and pinned systems.
    /// An `auto_latest` system must select an explicit action.
    #[default]
    Legacy,
    /// Deploys under the system's current manual or pinned policy.
    Deploy,
    /// Deploys once without changing the persisted `auto_latest` policy.
    ContinueAutoLatest,
    /// Persists the manual policy before it attempts to deploy.
    ConvertToManual,
}

/// Request payload for deploying a system with a specific commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploySystemRequest {
    /// Full SHA-1 or SHA-256 commit identity to deploy.
    pub commit_sha: String,
    /// Specifies how the request handles an `auto_latest` system.
    #[serde(default)]
    pub action: ManualDeploymentAction,
    /// Stable retry identity. New clients must reuse this UUID until completion.
    ///
    /// When omitted, the server derives an identity that replays pending and
    /// terminal results for 24 hours. A request after that window can redeploy
    /// the same target. Reusing an explicit UUID with another system, commit,
    /// or action returns a typed conflict before policy conversion.
    #[serde(default)]
    pub request_id: Option<Uuid>,
}

/// Reports the persisted deployment policy after a manual deployment request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentPolicyState {
    /// The system remains on automatic latest-commit deployment.
    AutoLatest,
    /// The system uses manual deployment.
    Manual,
    /// The system remains pinned.
    Pinned,
}

/// Reports whether an `auto_latest` to manual conversion occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentConversionState {
    /// The request did not ask to change the persisted policy.
    NotRequested,
    /// The request changed the persisted policy to manual.
    Converted,
    /// A prior request already changed the persisted policy to manual.
    AlreadyManual,
}

/// Reports whether the deployment attempt created or reused pending work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentRequestState {
    /// The request created a pending deployment.
    Queued,
    /// The target already had an active pending deployment.
    AlreadyQueued,
    /// The deployment could not be queued.
    Failed,
    /// The request ID was already bound to a different commit or action.
    Conflict,
}

/// Describes the persisted policy and deployment result independently.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualDeploymentResponse {
    /// Legacy response status retained for deployed clients.
    pub status: String,
    /// Persisted policy after this request.
    pub policy: ManualDeploymentPolicyState,
    /// Policy conversion result for this request.
    pub conversion: ManualDeploymentConversionState,
    /// Pending deployment result for this request.
    pub deployment: ManualDeploymentRequestState,
    /// Existing or newly created pending deployment identity.
    pub deployment_id: Option<Uuid>,
    /// Human-readable result that does not hide partial success.
    pub message: String,
}

/// Contains tracked commits and the observational current revision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCommitsResponse {
    /// Tracked commits in stable newest-first order.
    pub commits: Vec<CommitInfo>,
    /// Full tracked SHA mapped to the current observation, when unambiguous.
    ///
    /// This field is observational and does not grant deployment or rollback authority.
    pub current_commit: Option<String>,
}

/// Describes one tracked commit and its Config observation prerequisite state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitInfo {
    /// Full immutable commit SHA.
    pub sha: String,
    /// Display-only abbreviated SHA.
    pub short_sha: String,
    /// Commit message.
    pub message: String,
    /// Commit author.
    pub author: String,
    /// RFC 3339 commit timestamp.
    pub timestamp: String,
    /// Indicates that exact targeted Config observations can start for this commit.
    #[serde(default)]
    pub config_inspectable: bool,
    /// Indicates that the server has observed this commit deployed on the system.
    #[serde(default)]
    pub deployed_here: bool,
}

/// Describes where one system is in the tracked branch history of its flake.
///
/// The response is observational. It does not grant deployment, rollback, or
/// policy authority. `GET /api/v1/systems/:id/flake-position` returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemFlakePositionResponse {
    /// Registered flake, or `None` when the system has no active flake.
    pub flake_id: Option<i32>,
    /// Registered flake name.
    pub flake_name: Option<String>,
    /// Tracked branch name. The server uses `main` when the flake has none.
    pub branch: Option<String>,
    /// Source of the commit order.
    pub ordering: FlakePositionOrdering,
    /// Branch commits ordered from HEAD (`position` 0) to older commits.
    ///
    /// The list has at least `FLAKE_POSITION_MIN_COMMITS` entries when the
    /// branch has them. It extends to two commits after the running commit and
    /// never exceeds `FLAKE_POSITION_MAX_COMMITS` entries.
    pub commits: Vec<FlakePositionCommit>,
    /// Full SHA of the observed running commit, when the server can map it.
    pub running_commit: Option<String>,
    /// Position of `running_commit` in `commits`. `None` when `unknown_reason`
    /// is set.
    pub running_position: Option<i64>,
    /// Reason the running position is unavailable.
    pub unknown_reason: Option<FlakePositionUnknownReason>,
    /// Position of the newest returned commit that the system has run, by
    /// `system_states` history. The lane marks it "last tracked" when the
    /// running position is unknown.
    pub last_tracked_position: Option<i64>,
}

/// Identifies how [`SystemFlakePositionResponse::commits`] is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionOrdering {
    /// Order of the last successful branch snapshot (`flake_branch_commit_snapshot`).
    BranchSnapshot,
    /// Fallback order by commit timestamp, newest first, used before the first
    /// branch snapshot exists.
    CommitTimestamp,
}

/// Explains why a system has no running position on its tracked branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionUnknownReason {
    /// The system has no active flake, or the flake has no tracked commits.
    NoHistory,
    /// The agent has not reported a running store path.
    NotObserved,
    /// The running store path maps to no tracked commit, for example after a
    /// local `nixos-rebuild`.
    Untracked,
    /// The running commit is tracked but is not on the tracked branch.
    OffBranch,
    /// The running commit is deeper than the bounded branch window.
    BeyondWindow,
}

/// Describes one branch commit in a flake-position lane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakePositionCommit {
    /// Dense branch index. 0 is HEAD; each step is one older commit.
    pub position: i64,
    /// Full commit SHA.
    pub sha: String,
    /// Commit message.
    pub message: String,
    /// Commit author.
    pub author: String,
    /// Commit timestamp.
    pub committed_at: DateTime<Utc>,
    /// Build state of this system's configuration at this commit.
    pub build_state: FlakePositionBuildState,
    /// Hostnames of other active systems that run this commit and that the
    /// caller can access, sorted ascending.
    pub peers: Vec<String>,
}

/// Build and publication state of one system configuration at one commit.
///
/// The server derives the state from `build_jobs` of the `nixos` derivation
/// whose name is the system configuration name, and from `cache_push_jobs`.
/// `ready` means deployable as far as build and publication go: a build job
/// succeeded and a completed cache push exists for the derivation output, the
/// same evidence `view_system_deployment_status` requires. A build that
/// succeeded without that cache push is `unpublished`. This is the state of
/// builds stuck in pending publication (TASK-527). Otherwise a queued or
/// running job gives `building`, a failed job gives `failed`, and a commit
/// without a build job gives `not_built`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionBuildState {
    /// A build job is queued or running and none has succeeded.
    Building,
    /// A build job succeeded and the output is confirmed in the deployment
    /// cache.
    Ready,
    /// A build job succeeded, but no completed cache push for the output is
    /// recorded.
    Unpublished,
    /// The last finished build jobs failed and none succeeded.
    Failed,
    /// No build job exists.
    NotBuilt,
}

/// Response containing available generations for rollback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemGenerationsResponse {
    pub generations: Vec<SystemGeneration>,
    pub current_generation: Option<i32>,
}

/// Information about a NixOS generation available for rollback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemGeneration {
    /// System-local NixOS generation number.
    pub generation: i32,
    /// First observed store path, when the agent reported one.
    pub store_path: Option<String>,
    /// Full producing commit identity, when derivation lineage is available.
    pub commit_hash: Option<String>,
    /// Time when the server first observed this generation.
    pub timestamp: DateTime<Utc>,
    /// True when this generation is the latest agent-reported generation.
    pub is_current: bool,
    /// Durable retained generation identity accepted by the rollback endpoint.
    #[serde(default)]
    pub generation_snapshot_id: Option<Uuid>,
    /// True only when exact retained artifact and derivation lineage can resolve rollback.
    #[serde(default)]
    pub rollback_eligible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyGenerationClosureRequest {
    pub store_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyGenerationClosureResponse {
    pub available: bool,
    pub message: String,
    pub last_seen_at: Option<DateTime<Utc>>,
}

/// Describes recent deployment progress with role-projected failure context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemDeploymentProgress {
    /// Contains only failure information permitted for the authenticated role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<DeploymentFailureView>,
    pub id: uuid::Uuid,
    pub stage: String,
    pub kind: String,
    pub target_store_path: String,
    pub target_commit: Option<String>,
    pub target_generation: Option<i64>,
    pub source: String,
    pub issued_at: DateTime<Utc>,
    pub delivered_at: Option<DateTime<Utc>>,
    pub applying_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failure_message: Option<String>,
}

/// A single system state transition for timeline/history views.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHistoryEntry {
    /// Contains only failure information permitted for the authenticated role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<DeploymentFailureView>,
    #[serde(default)]
    pub id: Option<uuid::Uuid>,
    pub timestamp: DateTime<Utc>,
    #[serde(default)]
    pub occurred_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub observed_at: Option<DateTime<Utc>>,
    pub store_path: Option<String>,
    pub system_configuration_name: Option<String>,
    pub change_reason: String,
    #[serde(default)]
    pub event_type: String,
    #[serde(default)]
    pub event_rank: Option<i16>,
    #[serde(default)]
    pub title: Option<String>,
    pub commit_hash: Option<String>,
    pub flake_name: Option<String>,
    pub flake_repo_url: Option<String>,
    pub actor: String,
    pub outcome: String,
    /// Authoritative event classification derived from `change_reason`:
    /// `cf_deployment`, `local_rebuild`, `restart`, `agent_restart`, or `state_change`.
    pub event_kind: String,
    /// Recorded generation number at this transition (from `system_states.generation`).
    pub generation: Option<i32>,
    #[serde(default)]
    pub previous_generation: Option<i64>,
    #[serde(default)]
    pub new_generation: Option<i64>,
    #[serde(default)]
    pub previous_store_path: Option<String>,
    #[serde(default)]
    pub new_store_path: Option<String>,
    #[serde(default)]
    pub previous_boot_id: Option<String>,
    #[serde(default)]
    pub new_boot_id: Option<String>,
    #[serde(default)]
    pub deployment_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub desired_target_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub correlation_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// Whether the running store path at this transition maps to a tracked flake commit.
    /// For out-of-band local rebuilds this distinguishes "reconciled" from
    /// "untracked / capture-to-flake".
    pub reconciled: bool,
    /// Whether this recorded generation's store path matched the current store path.
    pub generation_matches_current_store_path: Option<bool>,
    /// Per-event restart classification: "system_reboot", "agent_restart", "unknown", or None.
    /// Populated for startup transitions only; None for other event kinds.
    #[serde(default)]
    pub restart_type: Option<String>,
}

/// Agent-originated event shown on system details logs tab.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemAgentEvent {
    /// Identifies the persisted lifecycle event, absent for heartbeat telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Uuid>,
    /// Correlates this event with its deployment request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment_id: Option<Uuid>,
    /// Contains only failure information permitted for the authenticated role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<DeploymentFailureView>,
    pub timestamp: DateTime<Utc>,
    pub level: String,
    pub event_type: String,
    pub message: String,
    pub deployment_related: bool,
}

/// Generic response for accepted system mutation actions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemMutationResponse {
    pub status: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveScanEligibilityResponse {
    pub eligible: bool,
    pub reason: Option<String>,
    pub derivation_id: Option<i32>,
    pub config_name: Option<String>,
    pub hostname: Option<String>,
}

/// Reports accepted scan work with separate configuration and execution IDs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveScanTriggerResponse {
    /// Identifies the server-resolved exact artifact, when supplied by the server.
    #[serde(default)]
    pub derivation_id: Option<i32>,
    /// Identifies the selected configuration carrier before physical reuse.
    #[serde(default)]
    pub configuration_derivation_id: Option<i32>,
    pub scan_id: uuid::Uuid,
    pub status: String,
    pub message: String,
}

/// Binds an optional scan-request precondition to a previously displayed artifact.
/// The identifier is not authority: the server still resolves the authorized
/// registration's target and rejects mismatches before admitting work.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CveScanIntent {
    /// Expected server-resolved derivation; omission preserves older clients.
    #[serde(default)]
    pub expected_derivation_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveScanStatusResponse {
    pub scan_id: uuid::Uuid,
    pub derivation_id: i32,
    pub status: String,
    pub scanner_name: String,
    pub scheduled_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    pub total_vulnerabilities: i32,
    pub critical_count: i32,
    pub high_count: i32,
    pub medium_count: i32,
    pub low_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningFleetSummaryResponse {
    pub total_systems_scanned: i64,
    pub avg_fleet_score: Option<f64>,
    pub total_well_hardened_services: i64,
    pub total_moderately_hardened_services: i64,
    pub total_poorly_hardened_services: i64,
    pub total_vulnerable_services: i64,
    pub total_services_scanned: i64,
    pub last_scan_completed: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningTopServiceResponse {
    pub service_name: String,
    pub affected_systems_count: i64,
    pub avg_score: f64,
    pub min_score: i32,
    pub max_score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningSystemPostureResponse {
    pub system_id: Option<Uuid>,
    pub derivation_id: i32,
    pub config_name: String,
    pub hostname: Option<String>,
    pub environment_name: Option<String>,
    pub latest_scan_id: Option<Uuid>,
    pub overall_score: Option<i32>,
    pub risk_level: Option<String>,
    pub total_services: Option<i32>,
    pub well_hardened_count: Option<i32>,
    pub moderately_hardened_count: Option<i32>,
    pub poorly_hardened_count: Option<i32>,
    pub vulnerable_count: Option<i32>,
    pub last_scan_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningServiceResultResponse {
    pub id: Uuid,
    pub scan_id: Uuid,
    pub service_name: String,
    pub service_type: Option<String>,
    pub hardening_score: i32,
    pub risk_level: String,
    pub directives_detail: serde_json::Value,
    pub enabled_directives_count: i32,
    pub disabled_directives_count: i32,
    pub missing_directives_count: i32,
}

/// Selects one server-authorized hardening inventory target.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SystemHardeningInventoryParams {
    /// Selects `current`, `retained_generation`, or `exact_derivation`.
    pub target: Option<String>,
    /// Gives the UUID or integer identity required by a historical target.
    pub target_id: Option<String>,
}

/// Gives provenance and summary data for one completed hardening scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningScanProvenanceResponse {
    /// Identifies the exact completed scan that supplied `services`.
    pub scan_id: Uuid,
    /// Gives the time at which the scan was scheduled.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// Gives the time at which scan execution started.
    pub started_at: Option<DateTime<Utc>>,
    /// Gives the persisted completion time.
    pub completed_at: DateTime<Utc>,
    /// Gives the number of execution attempts.
    pub attempts: i32,
    /// Gives the number of service rows reported by the scan.
    pub total_services: i32,
    /// Gives the number of well-hardened services.
    pub well_hardened_count: i32,
    /// Gives the number of moderately hardened services.
    pub moderately_hardened_count: i32,
    /// Gives the number of poorly hardened services.
    pub poorly_hardened_count: i32,
    /// Gives the number of vulnerable services.
    pub vulnerable_count: i32,
    /// Gives the aggregate score when the scan produced one.
    pub overall_score: Option<i32>,
    /// Gives the persisted scan duration in milliseconds when available.
    pub scan_duration_ms: Option<i32>,
}

/// Reports the newest hardening attempt for one exact derivation.
///
/// This is lifecycle information and is not evidence. The field is independent
/// of [`SystemHardeningInventoryResponse::source`]: a `queued`, `scanning`, or
/// `failed` attempt never replaces or invalidates earlier completed evidence.
/// A derivation that was never scanned reports no attempt at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningScanAttemptResponse {
    /// Identifies the newest attempt.
    pub scan_id: Uuid,
    /// Gives the lifecycle state as `queued`, `scanning`, `failed`, or
    /// `completed`.
    pub state: String,
    /// Gives the immutable admission reason as `manual`, `legacy`,
    /// `post_build`, or `backfill`.
    pub source_trigger: String,
    /// Gives the admission time.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// Gives the execution start time, when execution started.
    pub started_at: Option<DateTime<Utc>>,
    /// Gives the terminal time, when the attempt finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// Counts execution attempts recorded for the attempt row.
    pub attempts: i32,
    /// Gives redacted, bounded failure text for a `failed` attempt only.
    pub error: Option<String>,
}

/// Returns hardening service rows for one exact system-owned derivation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHardeningInventoryResponse {
    /// Gives the normalized server-validated target identity.
    pub selection: SystemCveInventorySelection,
    /// Identifies the exact derivation when the target resolves.
    pub derivation_id: Option<i32>,
    /// Gives the latest completed scan for the resolved derivation.
    pub source: Option<HardeningScanProvenanceResponse>,
    /// Contains rows from exactly `source`, or no rows when no scan exists.
    pub services: Vec<HardeningServiceResultResponse>,
    /// Gives the newest attempt for the resolved derivation.
    ///
    /// `None` means the derivation was never scanned, or that the target did
    /// not resolve. It never means the attempt is unknown.
    pub attempt: Option<HardeningScanAttemptResponse>,
    /// Is true for retained-generation and exact-derivation targets.
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveHardeningJustificationRequest {
    pub directive_name: Option<String>,
    pub category: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningJustificationResponse {
    pub id: Uuid,
    pub system_id: Uuid,
    pub service_name: String,
    pub directive_name: Option<String>,
    pub category: Option<String>,
    pub reason: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningScanEligibilityResponse {
    pub eligible: bool,
    pub reason: Option<String>,
    pub derivation_id: Option<i32>,
    pub config_name: Option<String>,
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningScanTriggerResponse {
    pub scan_id: uuid::Uuid,
    pub status: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardeningScanStatusResponse {
    pub scan_id: uuid::Uuid,
    pub derivation_id: i32,
    pub status: String,
    pub error_message: Option<String>,
    pub scheduled_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    pub total_services: i32,
    pub overall_score: Option<i32>,
}

/// Sort direction for list queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    Asc,
    Desc,
}

// ─────────────────────────────────────────────────────────────────────────────
// Authentication Context DTOs — GET /api/auth/whoami
// ─────────────────────────────────────────────────────────────────────────────

/// Authentication mode the server is operating under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Development mode with local fixture users.
    Dev,
    /// Local username/password authentication.
    Local,
    /// OIDC-based authentication.
    Oidc,
}

/// User role in the RBAC system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum Role {
    Admin,
    Operator,
    Viewer,
}

/// Authenticated user information for the current session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
}

/// Authentication context exposed to the UI.
///
/// This is the single source of truth for auth state in the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthContext {
    /// Whether the user is authenticated.
    pub is_authenticated: bool,
    /// Authenticated user information (None if not authenticated).
    pub user: Option<AuthUser>,
    /// Roles assigned to the current user (empty if not authenticated).
    pub roles: Vec<Role>,
    /// Authentication mode the server is using.
    pub auth_mode: AuthMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiThemePreference {
    Dark,
    Light,
}

impl UiThemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDensityPreference {
    Comfortable,
    Compact,
}

impl UiDensityPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comfortable => "comfortable",
            Self::Compact => "compact",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemsViewPreference {
    Cards,
    Table,
}

impl SystemsViewPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Table => "table",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPreferencesDto {
    pub user_id: uuid::Uuid,
    pub theme: String,
    pub density: String,
    pub sidebar_collapsed: bool,
    pub default_systems_view: String,
    pub updated_at: DateTime<Utc>,
}

impl From<crate::models::user_preferences::UserPreferences> for UserPreferencesDto {
    fn from(value: crate::models::user_preferences::UserPreferences) -> Self {
        Self {
            user_id: value.user_id,
            theme: value.theme,
            density: value.density,
            sidebar_collapsed: value.sidebar_collapsed,
            default_systems_view: value.default_systems_view,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPreferencesResponse {
    pub preferences: Option<UserPreferencesDto>,
}

impl UserPreferencesResponse {
    pub fn new(preferences: Option<crate::models::user_preferences::UserPreferences>) -> Self {
        Self {
            preferences: preferences.map(UserPreferencesDto::from),
        }
    }
}

impl From<crate::models::user_preferences::UserPreferences> for UserPreferencesResponse {
    fn from(value: crate::models::user_preferences::UserPreferences) -> Self {
        Self {
            preferences: Some(UserPreferencesDto::from(value)),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateUserPreferences {
    pub theme: Option<UiThemePreference>,
    pub density: Option<UiDensityPreference>,
    pub sidebar_collapsed: Option<bool>,
    pub default_systems_view: Option<SystemsViewPreference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDeliveryChannel {
    InApp,
    Email,
    Both,
}

impl From<crate::models::user_notifications::NotificationDeliveryChannel>
    for NotificationDeliveryChannel
{
    fn from(value: crate::models::user_notifications::NotificationDeliveryChannel) -> Self {
        match value {
            crate::models::user_notifications::NotificationDeliveryChannel::InApp => Self::InApp,
            crate::models::user_notifications::NotificationDeliveryChannel::Email => Self::Email,
            crate::models::user_notifications::NotificationDeliveryChannel::Both => Self::Both,
        }
    }
}

impl From<NotificationDeliveryChannel>
    for crate::models::user_notifications::NotificationDeliveryChannel
{
    fn from(value: NotificationDeliveryChannel) -> Self {
        match value {
            NotificationDeliveryChannel::InApp => Self::InApp,
            NotificationDeliveryChannel::Email => Self::Email,
            NotificationDeliveryChannel::Both => Self::Both,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPreferencesDto {
    pub deploy_failures: bool,
    pub build_failures: bool,
    pub critical_cves: bool,
    pub policy_violations: bool,
    pub heartbeat_lost: bool,
    pub weekly_digest: bool,
    pub delivery_channel: NotificationDeliveryChannel,
    pub email_available: bool,
    pub delivery_email: Option<String>,
    pub email_unavailable_reason: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NotificationEmailCapability {
    pub available: bool,
    pub delivery_email: Option<String>,
    pub unavailable_reason: Option<String>,
}

impl NotificationPreferencesDto {
    pub fn from_model(
        value: crate::models::user_notifications::UserNotificationPreferences,
        email_capability: NotificationEmailCapability,
    ) -> Self {
        Self {
            deploy_failures: value.deploy_failures,
            build_failures: value.build_failures,
            critical_cves: value.critical_cves,
            policy_violations: value.policy_violations,
            heartbeat_lost: value.heartbeat_lost,
            weekly_digest: value.weekly_digest,
            delivery_channel: value.delivery_channel.into(),
            email_available: email_capability.available,
            delivery_email: email_capability.delivery_email,
            email_unavailable_reason: email_capability.unavailable_reason,
            updated_at: value.updated_at,
        }
    }
}

#[cfg(test)]
mod user_notifications_api_tests {
    use super::{
        NotificationDeliveryChannel, NotificationEmailCapability, NotificationPreferencesDto,
        decode_notification_cursor, encode_notification_cursor,
    };
    use crate::models::user_notifications;
    use chrono::Utc;
    use uuid::Uuid;

    fn preferences(
        delivery_channel: user_notifications::NotificationDeliveryChannel,
        weekly_digest: bool,
    ) -> user_notifications::UserNotificationPreferences {
        user_notifications::UserNotificationPreferences {
            user_id: Uuid::new_v4(),
            deploy_failures: true,
            build_failures: true,
            critical_cves: true,
            policy_violations: true,
            heartbeat_lost: false,
            weekly_digest,
            delivery_channel,
            deploy_failures_email_enabled_at: None,
            build_failures_email_enabled_at: None,
            critical_cves_email_enabled_at: None,
            policy_violations_email_enabled_at: None,
            heartbeat_lost_email_enabled_at: None,
            deploy_failures_in_app_enabled_at: Some(Utc::now()),
            build_failures_in_app_enabled_at: Some(Utc::now()),
            critical_cves_in_app_enabled_at: Some(Utc::now()),
            policy_violations_in_app_enabled_at: Some(Utc::now()),
            heartbeat_lost_in_app_enabled_at: None,
            weekly_digest_enabled_at: None,
            initialized_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn user_notifications_preferences_report_email_unavailable_reason() {
        let dto = NotificationPreferencesDto::from_model(
            preferences(
                user_notifications::NotificationDeliveryChannel::InApp,
                false,
            ),
            NotificationEmailCapability {
                available: false,
                delivery_email: Some("alice@example.com".to_string()),
                unavailable_reason: Some("Email delivery is not configured".to_string()),
            },
        );

        assert!(!dto.email_available);
        assert_eq!(dto.delivery_email.as_deref(), Some("alice@example.com"));
        assert_eq!(
            dto.email_unavailable_reason.as_deref(),
            Some("Email delivery is not configured")
        );
    }

    #[test]
    fn user_notifications_preferences_report_email_available() {
        let dto = NotificationPreferencesDto::from_model(
            preferences(user_notifications::NotificationDeliveryChannel::Both, true),
            NotificationEmailCapability {
                available: true,
                delivery_email: Some("alice@example.com".to_string()),
                unavailable_reason: None,
            },
        );

        assert!(dto.email_available);
        assert_eq!(dto.delivery_channel, NotificationDeliveryChannel::Both);
        assert!(dto.weekly_digest);
        assert!(dto.email_unavailable_reason.is_none());
    }

    #[test]
    fn user_notifications_cursor_round_trips_without_url_reserved_time_chars() {
        let id = Uuid::new_v4();
        let created_at = Utc::now();
        let cursor = encode_notification_cursor(created_at, id);

        assert!(!cursor.contains('+'));
        assert!(!cursor.contains(':'));

        let (decoded_created_at, decoded_id) =
            decode_notification_cursor(&cursor).expect("cursor decodes");
        assert_eq!(decoded_id, id);
        assert_eq!(
            decoded_created_at.timestamp_micros(),
            created_at.timestamp_micros()
        );
        assert!(decode_notification_cursor("not-a-cursor").is_none());
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateNotificationPreferences {
    pub deploy_failures: Option<bool>,
    pub build_failures: Option<bool>,
    pub critical_cves: Option<bool>,
    pub policy_violations: Option<bool>,
    pub heartbeat_lost: Option<bool>,
    pub weekly_digest: Option<bool>,
    pub delivery_channel: Option<NotificationDeliveryChannel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationCategory {
    DeployFailures,
    BuildFailures,
    CriticalCves,
    PolicyViolations,
    HeartbeatLost,
}

impl From<crate::models::user_notifications::UserNotificationCategory> for NotificationCategory {
    fn from(value: crate::models::user_notifications::UserNotificationCategory) -> Self {
        match value {
            crate::models::user_notifications::UserNotificationCategory::DeployFailures => {
                Self::DeployFailures
            }
            crate::models::user_notifications::UserNotificationCategory::BuildFailures => {
                Self::BuildFailures
            }
            crate::models::user_notifications::UserNotificationCategory::CriticalCves => {
                Self::CriticalCves
            }
            crate::models::user_notifications::UserNotificationCategory::PolicyViolations => {
                Self::PolicyViolations
            }
            crate::models::user_notifications::UserNotificationCategory::HeartbeatLost => {
                Self::HeartbeatLost
            }
        }
    }
}

/// Represents a user-visible notification with its persisted source identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserNotificationDto {
    pub id: Uuid,
    pub category: NotificationCategory,
    /// Identifies the notification source domain used to resolve a deep link.
    pub source_type: String,
    /// Preserves the source identity attached to the notification event.
    pub source_id: String,
    pub title: String,
    pub summary: String,
    pub route: String,
    pub created_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

impl From<crate::models::user_notifications::UserNotification> for UserNotificationDto {
    fn from(value: crate::models::user_notifications::UserNotification) -> Self {
        Self {
            id: value.id,
            category: value.category.into(),
            source_type: value.source_type,
            source_id: value.source_id,
            title: value.title,
            summary: value.summary,
            route: value.route,
            created_at: value.created_at,
            read_at: value.read_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserNotificationsResponse {
    pub notifications: Vec<UserNotificationDto>,
    pub unread_count: i64,
    pub next_cursor: Option<String>,
}

pub fn encode_notification_cursor(created_at: DateTime<Utc>, id: Uuid) -> String {
    format!("{}|{}", created_at.timestamp_micros(), id)
}

pub fn decode_notification_cursor(value: &str) -> Option<(DateTime<Utc>, Uuid)> {
    let (created_at, id) = value.split_once('|')?;
    Some((
        DateTime::from_timestamp_micros(created_at.parse().ok()?)?,
        Uuid::parse_str(id).ok()?,
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSessionDto {
    pub id: Uuid,
    pub current: bool,
    pub device_label: String,
    pub browser: String,
    pub operating_system: String,
    pub device_class: String,
    pub ip_address: Option<String>,
    pub auth_source: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSessionsResponse {
    pub sessions: Vec<UserSessionDto>,
}

/// Reports independent grant contributions without identity or credential data.
///
/// Each vector is sorted and deduplicated. Roles use Admin, Operator, Viewer
/// order; environments use lexical order. Overlapping contributions appear in
/// every applicable source. Unresolved legacy ownership is independent of local
/// and OIDC ownership; account login source does not determine grant ownership.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminUserGrantSources {
    /// Lists roles with an explicit local contribution.
    pub local_roles: Vec<Role>,
    /// Lists environments with an explicit local contribution.
    pub local_environments: Vec<String>,
    /// Lists roles with an OIDC identity contribution.
    pub oidc_roles: Vec<Role>,
    /// Lists environments with an OIDC identity contribution.
    pub oidc_environments: Vec<String>,
    /// Lists roles with unresolved legacy ownership.
    pub legacy_roles: Vec<Role>,
    /// Lists environments with unresolved legacy ownership.
    pub legacy_environments: Vec<String>,
}

/// Reports an administrator-visible account and its effective grant union.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminUserSummary {
    /// Identifies the account.
    pub id: String,
    /// Displays the account username and email.
    pub identifier: String,
    /// Describes account login source, not grant ownership.
    pub identity_source: IdentitySource,
    /// Reports the highest role across all grant contributions.
    pub role: Option<Role>,
    /// Reports whether the account is active.
    pub enabled: bool,
    /// Lists the sorted, deduplicated union of assigned memberships.
    ///
    /// This does not encode the Admin role's global browser-access bypass and
    /// never represents a wildcard grant for a restricted credential.
    pub environments: Vec<String>,
    /// Reports grant ownership when known by the server version.
    ///
    /// Older responses deserialize missing metadata as `None` (source unknown).
    /// Current servers always return `Some`, including empty vectors for an
    /// account without grants. Clients must not infer local grants from effective
    /// values or login source when this field is `None`.
    #[serde(default)]
    pub grant_sources: Option<AdminUserGrantSources>,
    /// Records the account's last update time.
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentitySource {
    LocalManaged,
    OidcDerived,
}

/// Audit event action classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    UserCreated,
    UserUpdated,
    UserDeleted,
    UserEnabled,
    UserDisabled,
    UserRoleAssigned,
    UserEnvironmentMembershipUpdated,
    OidcMappingChanged,
    /// A system or configuration registration was created.
    SystemCreated,
    /// Registration metadata, management authority or parent association changed.
    SystemUpdated,
    SystemSyncRequested,
    SystemDeployRequested,
    SystemRollbackRequested,
    /// A system's agent public key was replaced via `PUT /systems/:id/public-key`.
    /// The old key stops being accepted on the agent's next signed request.
    SystemKeyRotated,
    CveScanRequested,
    SessionInvalidated,
    /// An owner created an access token. The target is the public token id.
    AccessTokenCreated,
    /// An owner rotated an access token. The target is the replacement's public
    /// token id and the metadata names the replaced token.
    AccessTokenRotated,
    /// An owner revoked an access token. The target is the public token id.
    AccessTokenRevoked,
    /// Authorization denied an MCP write tool call. The target is the public
    /// token id; the metadata names the tool and a reason code only.
    McpWriteDenied,
    /// A note was added to a POA&M.
    PoamNote,
    /// A POA&M status changed.
    PoamStatusChanged,
    /// A milestone was added to a POA&M.
    PoamMilestoneAdded,
    /// A POA&M milestone changed.
    PoamMilestoneUpdated,
    /// A milestone was removed from a POA&M.
    PoamMilestoneRemoved,
    /// A POA&M verification attempt was recorded.
    PoamVerificationAttempted,
}

/// Admin audit log entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub actor: Option<String>,
    pub action: AuditAction,
    pub target: String,
    pub source: String,
    /// Access token through which an agent acted, or `None` for a browser or
    /// system action. The human owner stays in `actor`. The column is set to
    /// `NULL` when the token row is deleted with its owner.
    #[serde(default)]
    pub access_token_id: Option<Uuid>,
    /// `true` when an agent acted through an access token. Unlike
    /// `access_token_id`, the marker stays `true` after the token is deleted.
    #[serde(default)]
    pub via_agent: bool,
    /// Name of the token at the time of the action (the metadata snapshot),
    /// else its current name. `None` when neither is known.
    #[serde(default)]
    pub access_token_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcGroupMapping {
    pub id: String,
    pub group_name: String,
    pub role: Option<Role>,
    pub environments: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

/// Reports whether one server-derived setup coach step is complete.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupWizardStepStatus {
    /// Indicates whether at least one qualifying entity exists.
    pub complete: bool,
    /// Gives the number of qualifying persisted records or lineages for the step.
    pub count: i64,
}

/// Reports administrator setup coach progress derived from persisted state.
///
/// `all_required_complete` retains the original five infrastructure-step
/// contract. `all_coach_steps_complete` covers all nine coach steps, including
/// the per-user agent acknowledgment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupWizardProgressResponse {
    /// Indicates whether the current administrator dismissed the coach.
    pub dismissed: bool,
    /// Indicates whether the current administrator acknowledged agent setup.
    pub agent_acknowledged: bool,
    /// Reports environment setup progress.
    pub environment: SetupWizardStepStatus,
    /// Reports flake setup progress.
    pub flake: SetupWizardStepStatus,
    /// Reports builder setup progress.
    pub builder: SetupWizardStepStatus,
    /// Reports cache destination setup progress.
    pub cache: SetupWizardStepStatus,
    /// Reports progress for systems linked to an environment and flake.
    pub system: SetupWizardStepStatus,
    /// Reports policy lineage progress from user-attributed policy versions.
    pub policy: SetupWizardStepStatus,
    /// Reports progress from persisted compliance bundles.
    pub bundle: SetupWizardStepStatus,
    /// Reports progress from persisted POA&Ms across all lifecycle states.
    pub poam: SetupWizardStepStatus,
    /// Indicates whether the original five infrastructure steps are complete.
    pub all_required_complete: bool,
    /// Indicates whether all nine setup coach steps are complete.
    pub all_coach_steps_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupWizardDismissRequest {
    pub dismissed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupWizardAcknowledgeAgentRequest {
    pub acknowledged: bool,
}

/// Persisted classification banner configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationBannerConfig {
    pub enabled: bool,
    pub level: String,
    pub custom_text: String,
}

/// Request payload for updating the classification banner configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateClassificationBannerRequest {
    pub enabled: bool,
    pub level: String,
    pub custom_text: String,
}

/// Persisted server-wide automatic retry policy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutomaticRetryPolicyResponse {
    pub max_build_retries: i16,
    pub max_evaluation_retries: i16,
    pub backoff_seconds: i32,
    pub transient_only: bool,
}

/// Complete replacement payload for the automatic retry policy.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateAutomaticRetryPolicyRequest {
    pub max_build_retries: i16,
    pub max_evaluation_retries: i16,
    pub backoff_seconds: i32,
    pub transient_only: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// Error Response
// ─────────────────────────────────────────────────────────────────────────────

/// Standard error envelope for all API error responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    /// Machine-readable error code (e.g., "not_found", "validation_error").
    pub error: String,
    /// Human-readable error message.
    pub message: String,
    /// Optional additional context or structured validation errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Owner access tokens (TASK-534.3)
// ─────────────────────────────────────────────────────────────────────────────

/// Names an environment granted to an access token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEnvironmentDto {
    /// Stable environment id used for enforcement.
    pub id: Uuid,
    /// Display name; not used for authorization.
    pub name: String,
    /// Whether the environment is currently active.
    pub is_active: bool,
    /// Display color as `#RRGGBB`, or `null` when the stored value is not
    /// exactly that form. Never arbitrary text.
    pub color: Option<String>,
}

/// Describes one access token without any secret or hash.
///
/// `status` is one of `active`, `expiring_soon` (expires within 7 days),
/// `expired`, `revoked` or `owner_suspended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenDto {
    /// Public token id (the database primary key).
    pub id: Uuid,
    /// Owner-chosen display name.
    pub name: String,
    /// Always `mcp` in this release.
    pub audience: String,
    /// Masked hint such as `cfat_v1_8d12…`.
    pub display_hint: String,
    /// Granted scopes, sorted.
    pub scopes: Vec<String>,
    /// Granted environments, sorted by name.
    pub environments: Vec<AccessTokenEnvironmentDto>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Expiry time; fixed at issue.
    pub expires_at: DateTime<Utc>,
    /// Revocation time, or `null` while not revoked.
    pub revoked_at: Option<DateTime<Utc>>,
    /// Coarse last-use time, or `null`. Never a security input.
    pub last_used_at: Option<DateTime<Utc>>,
    /// Derived lifecycle status.
    pub status: String,
}

/// Returns the one-time create or rotate response: metadata plus the secret.
///
/// SECURITY: This type holds the plaintext token. It intentionally does not
/// implement `Debug` or `Clone` so the secret cannot reach logs by accident.
#[derive(Serialize)]
pub struct AccessTokenSecretDto {
    /// Token metadata, flattened into the response object.
    #[serde(flatten)]
    pub metadata: AccessTokenDto,
    /// Plaintext token, present only in this response.
    pub token: String,
    /// Id of the revoked token; present only for a rotation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced_token_id: Option<Uuid>,
}

/// Reports whether a granted environment is currently reachable by the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEffectiveEnvironmentDto {
    /// Granted environment id.
    pub id: Uuid,
    /// Display name.
    pub name: String,
    /// `true` when the environment is active and the owner may still use it.
    pub available: bool,
}

/// Reports whether a granted scope is currently permitted for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEffectiveScopeDto {
    /// Granted scope.
    pub scope: String,
    /// `true` when the owner's current role still permits the scope.
    pub permitted: bool,
}

/// Compares the immutable grant with the owner's current permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEffectiveDto {
    /// Granted environments with current availability.
    pub environments: Vec<AccessTokenEffectiveEnvironmentDto>,
    /// Granted scopes with current permission.
    pub scopes: Vec<AccessTokenEffectiveScopeDto>,
}

/// Names one audit event for a token, without actor or metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEventDto {
    /// `access_token_created`, `access_token_rotated` or `access_token_revoked`.
    pub action: String,
    /// Event time.
    pub created_at: DateTime<Utc>,
}

/// Returns token metadata plus effective access and at most 10 recent events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenDetailDto {
    /// Token metadata, flattened into the response object.
    #[serde(flatten)]
    pub metadata: AccessTokenDto,
    /// Granted versus currently effective access.
    pub effective: AccessTokenEffectiveDto,
    /// Newest first, at most 10.
    pub recent_events: Vec<AccessTokenEventDto>,
}

/// Returns one page of the owner's tokens, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenListDto {
    /// Tokens on this page.
    pub items: Vec<AccessTokenDto>,
    /// Applied page size.
    pub limit: i64,
    /// Applied offset.
    pub offset: i64,
    /// `true` when more tokens follow this page.
    pub has_more: bool,
    /// Offset of the next page, or `null` when `has_more` is false.
    pub next_offset: Option<i64>,
}

/// Describes the MCP consumer of access tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenMcpDto {
    /// Mirrors `mcp_enable`: `true` when the server serves `POST /mcp`.
    pub enabled: bool,
    /// Configured `mcp_public_url`, or `null` when MCP is disabled or the URL
    /// is not configured.
    pub url: Option<String>,
}

/// Names an environment the owner may select.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenPolicyEnvironmentDto {
    /// Environment id.
    pub id: Uuid,
    /// Display name.
    pub name: String,
    /// Display color as `#RRGGBB`, or `null` when the stored value is not
    /// exactly that form. Never arbitrary text.
    pub color: Option<String>,
    /// Mirrors `environments.is_production`. A create request that combines
    /// a write scope with a production environment must set
    /// `confirm_production_write`.
    pub is_production: bool,
}

/// Describes one scope in the policy catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenPolicyScopeDto {
    /// Scope string.
    pub scope: String,
    /// Human-readable label.
    pub label: String,
    /// `true` when the owner may select the scope now.
    pub available: bool,
    /// `true` when the create form preselects the scope.
    pub default_selected: bool,
    /// Why the scope is unavailable, or `null` when available.
    pub unavailable_reason: Option<String>,
}

/// Explains why the owner cannot create a token now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenCreateBlockedDto {
    /// `entitlements_stale` or `ownership_unresolved`.
    pub code: String,
    /// Safe explanation for display.
    pub message: String,
}

/// Returns the owner's effective access-token policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenPolicyDto {
    /// `false` when `access_tokens_enable` is off.
    pub enabled: bool,
    /// MCP consumer status.
    pub mcp: AccessTokenMcpDto,
    /// Always `mcp`: the audience of [`Self::scopes`]. Kept for deployed Web
    /// UI builds.
    pub audience: String,
    /// Preselected lifetime in days.
    pub default_lifetime_days: u32,
    /// Maximum lifetime in days.
    pub max_lifetime_days: u32,
    /// Lifetime choices in days, ascending.
    pub lifetime_options_days: Vec<u32>,
    /// Maximum non-revoked unexpired tokens per owner.
    pub max_active_tokens: u32,
    /// Active environments the owner may select, sorted by name.
    pub environments: Vec<AccessTokenPolicyEnvironmentDto>,
    /// Scope catalog of the `mcp` audience with availability for this owner.
    pub scopes: Vec<AccessTokenPolicyScopeDto>,
    /// Scope catalog of the `api` audience (REST GET allow-list,
    /// TASK-534.10.1): `cves:read`, `poams:read` and `systems:read`.
    pub api_scopes: Vec<AccessTokenPolicyScopeDto>,
    /// Set when the owner cannot create a token now.
    pub create_blocked: Option<AccessTokenCreateBlockedDto>,
    /// `true` when the owner has any external identity row. An OIDC-owned
    /// token pauses while the owner's entitlements are older than
    /// `entitlement_max_age_hours`.
    pub oidc_owned: bool,
    /// Configured entitlement max age in whole hours, rounded up. `null`
    /// unless `oidc_owned` is `true`.
    pub entitlement_max_age_hours: Option<u32>,
}

/// Carries the create request body.
///
/// Every field is optional at parse time so a missing field becomes a
/// field-level validation message. Unknown fields are rejected. Environment
/// ids stay text until validation so a malformed id also becomes a field
/// message.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAccessTokenRequest {
    /// Display name, 1 to 100 characters after trimming.
    #[serde(default)]
    pub name: Option<String>,
    /// `mcp` (authenticates `POST /mcp`) or `api` (authenticates the REST GET
    /// allow-list). Each scope must belong to the audience.
    #[serde(default)]
    pub audience: Option<String>,
    /// Lifetime in days, `1..=max_lifetime_days`.
    #[serde(default)]
    pub expires_in_days: Option<i64>,
    /// Explicit environment ids; never empty, at most 50.
    #[serde(default)]
    pub environment_ids: Option<Vec<String>>,
    /// Explicit scopes; never empty.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// Must be `true` when the scopes include a write scope (any scope that
    /// does not end in `:read`) and an environment has `is_production`.
    /// Ignored otherwise. Rotation keeps the original confirmation.
    #[serde(default)]
    pub confirm_production_write: Option<bool>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Unit Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_notification_dto_preserves_persisted_source_identity() {
        let notification = crate::models::user_notifications::UserNotification {
            id: Uuid::from_u128(1),
            user_id: Uuid::from_u128(2),
            category: crate::models::user_notifications::UserNotificationCategory::CriticalCves,
            source_occurrence_id: Some(Uuid::from_u128(3)),
            source_type: "cves".to_string(),
            source_id: "CVE-2025-12345".to_string(),
            title: "New critical CVE".to_string(),
            summary: "A critical CVE was reported.".to_string(),
            route: "/cves".to_string(),
            created_at: Utc::now(),
            read_at: None,
            dismissed_at: None,
        };

        let response = UserNotificationDto::from(notification);
        assert_eq!(response.source_type, "cves");
        assert_eq!(response.source_id, "CVE-2025-12345");
    }

    #[test]
    fn system_cve_inventory_page_serializes_pagination_contract() {
        let response = SystemCveInventoryPageResponse {
            authority: SystemCveInventoryAuthority::NoScan,
            exact_authority_failure: Some(ExactCveAuthorityFailureReason::MissingCurrentGeneration),
            source: None,
            attempt: None,
            current_state: Some(SystemCveCurrentAuthorityState::CurrentAuthorityUnavailable),
            running_target: None,
            system_id: None,
            selection: SystemCveInventorySelection::Current,
            evidence_representation: None,
            read_only: false,
            vulnerabilities: Vec::new(),
            metadata: SystemCveInventoryMetadata::default(),
            inventory_revision: "revision".into(),
            has_more: false,
            next_cursor: None,
        };
        let json = serde_json::to_value(response).expect("inventory response should serialize");
        assert_eq!(json["authority"], "no_scan");
        assert_eq!(json["current_state"], "current_authority_unavailable");
        assert!(json["vulnerabilities"].is_array());
        assert_eq!(json["metadata"]["total_findings"], 0);
        assert_eq!(json["has_more"], false);
        assert!(json["next_cursor"].is_null());

        let identity = serde_json::to_value(SystemCveInventoryRowIdentity {
            canonical_cve_id: "CVE-2099-0001".into(),
            canonical_package_name: "openssl".into(),
        })
        .expect("stable identity should serialize");
        assert_eq!(identity["canonical_cve_id"], "CVE-2099-0001");
        assert_eq!(identity["canonical_package_name"], "openssl");
    }

    #[test]
    fn hardening_inventory_serializes_unresolved_current_derivation_as_null() {
        let response = SystemHardeningInventoryResponse {
            selection: SystemCveInventorySelection::Current,
            derivation_id: None,
            source: None,
            attempt: None,
            services: Vec::new(),
            read_only: false,
        };

        let json = serde_json::to_value(response).expect("hardening inventory should serialize");
        assert!(json["derivation_id"].is_null());
        assert!(json["source"].is_null());
        assert_eq!(json["services"], serde_json::json!([]));
        assert_eq!(json["read_only"], false);
    }

    #[test]
    fn cache_health_omits_unavailable_capacity() {
        let health = CacheHealthSummary {
            status: CacheHealthStatus::Unknown,
            destination_count: 1,
            enabled_destination_count: 1,
            successful_pushes_24h: 0,
            failed_pushes_24h: 0,
            last_activity_at: None,
            used_bytes: None,
            capacity_bytes: None,
        };

        let json = serde_json::to_value(health).expect("cache health should serialize");
        assert!(json.get("used_bytes").is_none());
        assert!(json.get("capacity_bytes").is_none());
        assert_eq!(json["status"], "unknown");
    }

    #[test]
    fn activity_kind_has_stable_typed_wire_values() {
        assert_eq!(
            serde_json::to_value(DashboardActivityKind::Deployment).unwrap(),
            "deployment"
        );
        assert_eq!(
            serde_json::to_value(DashboardActivityKind::Evaluation).unwrap(),
            "evaluation"
        );
        assert_eq!(
            serde_json::to_value(DashboardActivityStatus::EvaluationSucceeded).unwrap(),
            "evaluation_succeeded"
        );
    }

    #[test]
    fn activity_identifier_fields_are_additive_for_older_payloads() {
        let activity: DashboardActivity = serde_json::from_value(serde_json::json!({
            "kind": "evaluation",
            "status": "evaluation_succeeded",
            "occurred_at": "2026-08-24T00:00:00Z",
            "title": "flake",
            "system_id": null,
            "flake_id": 1,
            "commit_id": 2,
            "commit_hash": "abc",
            "build_job_id": null,
            "deployment_id": null
        }))
        .unwrap();

        assert!(activity.id.is_empty());
        assert!(activity.evaluation_attempt_id.is_none());
    }

    #[test]
    fn evaluation_summary_remains_backward_compatible_without_successful_count() {
        let summary: EvalQueueSummary = serde_json::from_value(serde_json::json!({
            "active_count": 2,
            "completed_count": 4,
            "failed_count": 1,
            "execution_mode": "native",
            "items": [],
            "timestamp": "2026-08-24T00:00:00Z"
        }))
        .unwrap();

        assert_eq!(summary.completed_count, 4);
        assert_eq!(summary.failed_count, 1);
        assert_eq!(summary.successful_count, 0);
    }

    /// TASK-422's design fixture included deadline/POA&M strings on mock
    /// assignments, but the production immutable assignment snapshot has no
    /// such fields. The API must expose only metadata backed by that domain
    /// model rather than advertising keys that always serialize as `null`.
    ///
    /// This fails against the previous MR shape, which emitted
    /// `assignment_deadline: null` and `assignment_poam: null` on every row.
    #[test]
    fn compliance_rollup_serializes_only_backed_assignment_metadata() {
        let rollup = ComplianceSystemRollup {
            system_id: uuid::Uuid::new_v4(),
            hostname: "pinned-host".to_string(),
            environment: Some("production".to_string()),
            applies: true,
            total: 1,
            evaluated_total: 1,
            pass: 1,
            warn: 0,
            fail: 0,
            waiver: 0,
            not_checked: 0,
            not_applicable: 0,
            error: 0,
            report_only: 0,
            score: 100,
            resolution_state: Some("resolved".to_string()),
            assignment_status: Some("pinned".to_string()),
            assignment_reason: Some("Change freeze exception".to_string()),
            assignment_approved_by: Some("admin".to_string()),
        };

        let json = serde_json::to_value(rollup).expect("serialize compliance rollup");
        assert_eq!(
            json.get("assignment_reason")
                .and_then(|value| value.as_str()),
            Some("Change freeze exception")
        );
        assert_eq!(
            json.get("assignment_approved_by")
                .and_then(|value| value.as_str()),
            Some("admin")
        );
        assert!(
            json.get("assignment_deadline").is_none(),
            "do not advertise deadline until it has an immutable assignment field and mutation contract"
        );
        assert!(
            json.get("assignment_poam").is_none(),
            "do not advertise POA&M until it has an immutable assignment field and mutation contract"
        );
    }

    #[test]
    fn update_system_request_omitted_fqdn_is_unset() {
        // Older/partial clients that don't send `fqdn` must not clear it.
        let json = r#"{"hostname":"web01","deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest =
            serde_json::from_str(json).expect("payload without fqdn should deserialize");
        assert_eq!(req.fqdn, FieldUpdate::Unset);
        assert!(req.fqdn.is_unset());
    }

    #[test]
    fn update_system_request_null_fqdn_is_clear() {
        let json = r#"{"hostname":"web01","fqdn":null,"deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest =
            serde_json::from_str(json).expect("payload with null fqdn should deserialize");
        assert_eq!(req.fqdn, FieldUpdate::Clear);
    }

    #[test]
    fn update_system_request_value_fqdn_is_set() {
        let json =
            r#"{"hostname":"web01","fqdn":"web01.prod.cf.internal","deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest =
            serde_json::from_str(json).expect("payload with fqdn value should deserialize");
        assert_eq!(
            req.fqdn,
            FieldUpdate::Set("web01.prod.cf.internal".to_string())
        );
    }

    #[test]
    fn field_update_default_is_unset() {
        let value: FieldUpdate<String> = FieldUpdate::default();
        assert_eq!(value, FieldUpdate::Unset);
    }

    #[test]
    fn update_system_request_omitted_heartbeat_interval_is_unset() {
        // Older/partial clients that don't send `heartbeat_interval_secs` must not clear it.
        let json = r#"{"hostname":"web01","deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest = serde_json::from_str(json)
            .expect("payload without heartbeat_interval_secs should deserialize");
        assert_eq!(req.heartbeat_interval_secs, FieldUpdate::Unset);
    }

    #[test]
    fn update_system_request_null_heartbeat_interval_is_clear() {
        let json =
            r#"{"hostname":"web01","heartbeat_interval_secs":null,"deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest = serde_json::from_str(json)
            .expect("payload with null heartbeat_interval_secs should deserialize");
        assert_eq!(req.heartbeat_interval_secs, FieldUpdate::Clear);
    }

    #[test]
    fn update_system_request_value_heartbeat_interval_is_set() {
        let json =
            r#"{"hostname":"web01","heartbeat_interval_secs":120,"deployment_policy":"manual"}"#;
        let req: UpdateSystemRequest = serde_json::from_str(json)
            .expect("payload with heartbeat_interval_secs value should deserialize");
        assert_eq!(req.heartbeat_interval_secs, FieldUpdate::Set(120));
    }

    #[test]
    fn update_system_request_omits_unset_heartbeat_interval() {
        // Unset must be omitted entirely: serializing as `null` would be
        // interpreted as Clear by the receiving server (the original P1-3 bug).
        let request = UpdateSystemRequest {
            tags: FieldUpdate::Unset,
            description: FieldUpdate::Unset,
            reachability: FieldUpdate::Unset,
            management_mode: None,
            public_key: None,
            parent_host_id: FieldUpdate::Unset,
            hostname: "web01".into(),
            fqdn: FieldUpdate::Unset,
            system_configuration_name: None,
            environment: None,
            flake_name: None,
            deployment_policy: "manual".into(),
            pinned_commit: FieldUpdate::Unset,
            heartbeat_interval_secs: FieldUpdate::Unset,
        };

        let value = serde_json::to_value(request).expect("request should serialize");
        assert!(
            !value
                .as_object()
                .expect("request serializes as object")
                .contains_key("heartbeat_interval_secs"),
            "Unset heartbeat_interval_secs must be omitted from the payload"
        );
    }

    #[test]
    fn update_system_request_serializes_clear_heartbeat_interval_as_null() {
        let request = UpdateSystemRequest {
            tags: FieldUpdate::Unset,
            description: FieldUpdate::Unset,
            reachability: FieldUpdate::Unset,
            management_mode: None,
            public_key: None,
            parent_host_id: FieldUpdate::Unset,
            hostname: "web01".into(),
            fqdn: FieldUpdate::Unset,
            system_configuration_name: None,
            environment: None,
            flake_name: None,
            deployment_policy: "manual".into(),
            pinned_commit: FieldUpdate::Unset,
            heartbeat_interval_secs: FieldUpdate::Clear,
        };

        let value = serde_json::to_value(request).expect("request should serialize");
        assert_eq!(
            value.get("heartbeat_interval_secs"),
            Some(&serde_json::Value::Null),
            "Clear must serialize as explicit null"
        );
    }

    #[test]
    fn update_system_request_serializes_set_heartbeat_interval_as_value() {
        let request = UpdateSystemRequest {
            tags: FieldUpdate::Unset,
            description: FieldUpdate::Unset,
            reachability: FieldUpdate::Unset,
            management_mode: None,
            public_key: None,
            parent_host_id: FieldUpdate::Unset,
            hostname: "web01".into(),
            fqdn: FieldUpdate::Unset,
            system_configuration_name: None,
            environment: None,
            flake_name: None,
            deployment_policy: "manual".into(),
            pinned_commit: FieldUpdate::Unset,
            heartbeat_interval_secs: FieldUpdate::Set(120),
        };

        let value = serde_json::to_value(request).expect("request should serialize");
        assert_eq!(
            value.get("heartbeat_interval_secs"),
            Some(&serde_json::json!(120)),
            "Set(120) must serialize as 120"
        );
    }

    #[test]
    fn fleet_health_summary_total() {
        let summary = FleetHealthSummary {
            healthy: 10,
            warning: 3,
            critical: 1,
            offline: 2,
        };
        assert_eq!(summary.total(), 16);
    }

    #[test]
    fn deployment_status_summary_total() {
        let summary = DeploymentStatusSummary {
            up_to_date: 8,
            behind: 4,
            never_deployed: 2,
            unknown: 1,
        };
        assert_eq!(summary.total(), 15);
    }

    #[test]
    fn cve_summary_total() {
        let summary = CveSummary {
            critical: 2,
            high: 5,
            medium: 12,
            low: 30,
        };
        assert_eq!(summary.total(), 49);
    }

    #[test]
    fn paginated_response_total_pages() {
        let resp: PaginatedResponse<()> = PaginatedResponse {
            items: vec![],
            total: 25,
            page: 1,
            per_page: 10,
        };
        assert_eq!(resp.total_pages(), 3);
    }

    #[test]
    fn paginated_response_total_pages_exact() {
        let resp: PaginatedResponse<()> = PaginatedResponse {
            items: vec![],
            total: 20,
            page: 1,
            per_page: 10,
        };
        assert_eq!(resp.total_pages(), 2);
    }

    #[test]
    fn paginated_response_total_pages_zero_per_page() {
        let resp: PaginatedResponse<()> = PaginatedResponse {
            items: vec![],
            total: 20,
            page: 1,
            per_page: 0,
        };
        assert_eq!(resp.total_pages(), 0);
    }

    #[test]
    fn health_status_serializes_snake_case() {
        let json = serde_json::to_string(&HealthStatus::Healthy).unwrap();
        assert_eq!(json, r#""healthy""#);
    }

    #[test]
    fn health_status_deserializes_snake_case() {
        let status: HealthStatus = serde_json::from_str(r#""critical""#).unwrap();
        assert_eq!(status, HealthStatus::Critical);
    }

    #[test]
    fn health_status_unknown_round_trip_is_distinct_from_offline() {
        assert_eq!(
            serde_json::to_string(&HealthStatus::Unknown).unwrap(),
            r#""unknown""#
        );
        assert_eq!(
            serde_json::from_str::<HealthStatus>(r#""unknown""#).unwrap(),
            HealthStatus::Unknown
        );
        assert_eq!(
            serde_json::from_str::<HealthStatus>(r#""offline""#).unwrap(),
            HealthStatus::Offline
        );
    }

    #[test]
    fn deployment_status_serializes_snake_case() {
        let json = serde_json::to_string(&DeploymentStatus::UpToDate).unwrap();
        assert_eq!(json, r#""up_to_date""#);
    }

    #[test]
    fn cve_severity_serializes_snake_case() {
        let json = serde_json::to_string(&CveSeverity::Critical).unwrap();
        assert_eq!(json, r#""critical""#);
    }

    #[test]
    fn pipeline_stage_round_trips() {
        let stage = PipelineStage::ReadyForDeploy;
        let json = serde_json::to_string(&stage).unwrap();
        let back: PipelineStage = serde_json::from_str(&json).unwrap();
        assert_eq!(stage, back);
    }

    #[test]
    fn dashboard_summary_serializes() {
        let summary = DashboardSummary {
            fleet_health: FleetHealthSummary {
                healthy: 5,
                warning: 1,
                critical: 0,
                offline: 0,
            },
            deployment_status: DeploymentStatusSummary {
                up_to_date: 4,
                behind: 1,
                never_deployed: 1,
                unknown: 0,
            },
            cve_summary: CveSummary {
                critical: 0,
                high: 2,
                medium: 8,
                low: 15,
            },
            total_systems: 6,
            active_builds: 1,
            build_queue: Some(BuildQueueSummary {
                building_count: 1,
                queued_count: 0,
                failed_24h_count: 0,
                active_workers: 0,
                total_workers: 0,
                used_slots: 0,
                total_slots: 0,
                items: vec![],
                timestamp: Utc::now(),
            }),
            cache_health: None,
            recent_deployments: vec![],
            timestamp: Utc::now(),
        };
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["total_systems"], 6);
        assert_eq!(json["fleet_health"]["healthy"], 5);
        assert_eq!(json["cve_summary"]["total"], serde_json::Value::Null);
        // total() is a method, not serialized — verify the method works
        assert_eq!(summary.cve_summary.total(), 25);
    }

    #[test]
    fn api_error_omits_none_details() {
        let err = ApiError {
            error: "not_found".into(),
            message: "System not found".into(),
            details: None,
        };
        let json = serde_json::to_value(&err).unwrap();
        assert!(!json.as_object().unwrap().contains_key("details"));
    }

    #[test]
    fn api_error_includes_details_when_present() {
        let err = ApiError {
            error: "validation_error".into(),
            message: "Invalid parameters".into(),
            details: Some(serde_json::json!({"field": "hostname"})),
        };
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["details"]["field"], "hostname");
    }

    #[test]
    fn systems_list_params_default() {
        let params = SystemsListParams::default();
        assert!(params.page.is_none());
        assert!(params.search.is_none());
        assert!(params.health_status.is_none());
    }

    #[test]
    fn sort_order_serializes() {
        assert_eq!(serde_json::to_string(&SortOrder::Asc).unwrap(), r#""asc""#);
        assert_eq!(
            serde_json::to_string(&SortOrder::Desc).unwrap(),
            r#""desc""#
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// NixOS option metadata — GET /api/v1/nixos/options
// ─────────────────────────────────────────────────────────────────────────────

/// Describes one packaged NixOS option for policy authoring guidance.
///
/// Target evaluation remains authoritative because a target can use different
/// nixpkgs or additional modules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NixosOptionMetadata {
    /// Gives the canonical dotted option path.
    pub path: String,
    /// Classifies values that the policy editor can represent safely.
    pub value_type: NixosOptionValueType,
    /// Lists allowed enum values; other option types use an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<serde_json::Value>,
    /// Gives the rendered upstream option description when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Classifies the authoring value shape of a packaged NixOS option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NixosOptionValueType {
    /// Accepts a JSON Boolean.
    Boolean,
    /// Accepts one value from the metadata entry's enum values.
    Enum,
    /// Accepts a signed JSON integer.
    Integer,
    /// Accepts one string value.
    String,
    /// Accepts a string whose line boundaries are significant.
    Lines,
    /// Accepts a string when metadata cannot determine a safer type.
    Unknown,
}

/// Selects a bounded case-insensitive NixOS option metadata search.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NixosOptionsSearchQuery {
    /// Matches option paths first and rendered descriptions last.
    #[serde(default)]
    pub query: String,
    /// Requests a result count that the provider clamps to its supported range.
    pub limit: Option<usize>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Admin Config Health DTOs — GET /api/v1/admin/config-health
// ─────────────────────────────────────────────────────────────────────────────

/// A single pipeline readiness check with its result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigHealthCheck {
    /// Stable identifier for this check (e.g. `"no_flakes"`).
    pub id: String,
    /// Whether this check passed (no issue detected).
    pub passed: bool,
    /// Human-readable description shown to the admin when the check fails.
    pub message: String,
    /// URL path the admin can navigate to in order to resolve the issue.
    pub action_url: String,
}

/// Top-level response for `GET /api/v1/admin/config-health`.
///
/// Aggregates all pipeline readiness checks into a single response so the
/// UI can display a health overview without multiple round-trips.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigHealthResponse {
    /// `true` if at least one flake is configured.
    pub has_flakes: bool,
    /// `true` if at least one environment exists.
    pub has_environments: bool,
    /// `true` if at least one builder is registered.
    pub has_builders: bool,
    /// `true` if at least one cache destination is configured.
    pub has_cache_destinations: bool,
    /// Total number of failing checks (`checks` entries where `passed == false`).
    pub total_issues: u32,
    /// Per-check details for all pipeline readiness checks.
    pub checks: Vec<ConfigHealthCheck>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Admin Server Info DTOs — GET /api/v1/admin/server-info
// ─────────────────────────────────────────────────────────────────────────────

/// Runtime database information displayed in Admin → Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseRuntimeInfo {
    pub status: String,
    pub name: String,
    pub size: String,
    pub server_version: String,
}

/// Runtime server/build information displayed in Admin → Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerRuntimeInfoResponse {
    pub version: String,
    pub commit: Option<String>,
    pub uptime_seconds: u64,
    pub database: DatabaseRuntimeInfo,
    pub active_sessions: i64,
    pub oidc_issuer_url: Option<String>,
    pub tls_status: String,
    pub tls_detail: String,
}

/// MCP server status displayed in Admin → Server
/// (`GET /api/v1/admin/mcp/status`).
///
/// Every value comes from the declarative server configuration, constants of
/// [`crate::mcp`] and the access-token store. The endpoint never infers a URL
/// from request headers and reports no secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerStatusResponse {
    /// Mirrors `mcp_enable`.
    pub enabled: bool,
    /// Configured `mcp_public_url`, or `null` when not set.
    pub public_url: Option<String>,
    /// Accepted MCP protocol versions, preferred first.
    pub protocol_versions: Vec<String>,
    /// Transport description.
    pub transport: String,
    /// Credential type that `/mcp` accepts.
    pub authentication: String,
    /// The server's `auth_mode`: how owners sign in (`oidc` or `local`).
    pub login_source: String,
    /// Feature phase; `read-only` in this release.
    pub phase: String,
    /// Names of the tools this release implements. A token sees only the
    /// tools its scopes allow.
    pub tools: Vec<String>,
    /// Mirrors `access_tokens_enable`.
    pub access_tokens_enabled: bool,
    /// Mirrors `access_tokens_max_lifetime_days`.
    pub max_token_lifetime_days: u32,
    /// Non-revoked, unexpired access tokens across all owners.
    pub active_token_count: i64,
    /// Configuration warnings for display; empty when none apply.
    pub warnings: Vec<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Trust and Publication DTOs — Phase 1 Compliance Workflows
// ─────────────────────────────────────────────────────────────────────────────

/// Request to trust or reject a policy version.
///
/// Only admin users can trust/reject versions. A trust decision must include
/// an optional review note documenting the rationale.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustPolicyVersionRequest {
    /// true to trust, false to reject
    pub trusted: bool,
    /// Optional review note explaining the trust decision
    pub review_note: Option<String>,
}

/// Response after trusting/rejecting a policy version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustPolicyVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub trust_state: String,
    pub trusted_by: Option<Uuid>,
    pub trusted_at: Option<DateTime<Utc>>,
}

/// Request to trust or reject a bundle version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustBundleVersionRequest {
    pub trusted: bool,
    pub review_note: Option<String>,
}

/// Response after trusting/rejecting a bundle version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustBundleVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub trust_state: String,
    pub trusted_by: Option<Uuid>,
    pub trusted_at: Option<DateTime<Utc>>,
}

/// Request to publish a policy version.
///
/// Publishing freezes the version as immutable. Only admin users can publish.
/// Publishing may require that the version is trusted if it contains executable
/// imported content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishPolicyVersionRequest {
    /// Optional validation of the semantic digest to prevent accidental
    /// publication of a modified version.
    pub expected_semantic_digest: Option<String>,
}

/// Response after publishing a policy version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishPolicyVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub published_at: DateTime<Utc>,
    pub semantic_digest: String,
}

/// Request to create a new draft from a published policy version.
///
/// The draft inherits all metadata and configuration from the published version
/// but gets a new version ID and `derived_from_version_id` pointer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePolicyDraftRequest {
    /// Optional: override the version string (defaults to incrementing from published)
    pub new_version: Option<String>,
}

/// Response when a draft is created from a published policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePolicyDraftResponse {
    pub version_id: Uuid,
    pub version: String,
    pub publication_state: String,
    pub derived_from_version_id: Uuid,
}

/// Request to publish a bundle version.
///
/// Bundle publication is atomic: all included policy versions must be
/// published or the entire operation fails. The server may optionally
/// auto-publish eligible draft policy versions included in the bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishBundleVersionRequest {
    /// Optional: if true, attempt to auto-publish any included draft policies
    pub auto_publish_draft_policies: Option<bool>,
    /// Optional validation of the semantic digest
    pub expected_semantic_digest: Option<String>,
}

/// Response after publishing a bundle version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishBundleVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub published_at: DateTime<Utc>,
    pub semantic_digest: String,
    pub published_policy_count: i32,
    pub auto_published_policy_count: i32,
}

/// Request to create a new draft from a published bundle version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBundleDraftRequest {
    /// Optional: override the version string
    pub new_version: Option<String>,
}

/// Response when a draft is created from a published bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBundleDraftResponse {
    pub version_id: Uuid,
    pub version: String,
    pub publication_state: String,
    pub derived_from_version_id: Uuid,
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase 2: Compliance Bundle Assignment DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// A single value override targeting one policy in the effective set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyValueOverride {
    pub policy_version_id: Uuid,
    /// JSON path within the policy config, e.g. "rules.0.expression"
    pub value_path: String,
    pub value: serde_json::Value,
}

/// Request to create a compliance bundle assignment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAssignmentRequest {
    /// Exact immutable bundle version ID (must be in 'accepted' state).
    pub bundle_version_id: Uuid,
    /// "environment" or "system"
    pub scope_type: String,
    /// UUID of the environment or system.
    pub scope_id: Uuid,
    /// "enforce" (default) or "report_only"
    pub enforcement_mode: Option<String>,
    /// Policy version IDs to exclude from the baseline.
    pub exclusions: Option<Vec<Uuid>>,
    /// Additional policy version IDs to add beyond the baseline.
    pub additions: Option<Vec<Uuid>>,
    /// Value overrides targeting policies in the effective set.
    pub value_overrides: Option<Vec<PolicyValueOverride>>,
    /// User-provided reason/justification for the assignment.
    /// Displayed to explain why the system/environment is pinned to this version.
    /// Optional; if not provided, assignment.reason will be None in the response.
    pub reason: Option<String>,
}

/// Response when an assignment is created.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentResponse {
    pub id: Uuid,
    pub current_version_id: Uuid,
    pub bundle_id: Uuid,
    pub bundle_version_id: Uuid,
    pub scope_type: String,
    pub scope_id: Uuid,
    pub enforcement_mode: String,
    pub exclusions: Vec<Uuid>,
    pub additions: Vec<Uuid>,
    pub value_overrides: Vec<PolicyValueOverride>,
    pub assignment_overlay_digest: String,
    #[serde(default = "default_assignment_active")]
    pub active: bool,
    /// Reason/justification from the current immutable assignment version.
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_assignment_active() -> bool {
    true
}

/// Request to update an assignment (replaces exclusions, additions, overrides).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateAssignmentRequest {
    /// Immutable assignment version this update is expected to replace.
    pub expected_version_id: Uuid,
    pub enforcement_mode: Option<String>,
    pub exclusions: Option<Vec<Uuid>>,
    pub additions: Option<Vec<Uuid>>,
    pub value_overrides: Option<Vec<PolicyValueOverride>>,
    /// Tri-state reason/justification for the updated assignment.
    /// - Omitted: preserve existing reason from current immutable version
    /// - null: explicitly clear the reason
    /// - value: replace reason with this value (trimmed, validated)
    /// Displayed to explain why the system/environment is pinned to this version.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub reason: FieldUpdate<String>,
}

/// Request to preview an assignment before saving.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewAssignmentRequest {
    pub bundle_version_id: Uuid,
    pub scope_type: String,
    pub scope_id: Uuid,
    pub enforcement_mode: Option<String>,
    pub exclusions: Option<Vec<Uuid>>,
    pub additions: Option<Vec<Uuid>>,
    pub value_overrides: Option<Vec<PolicyValueOverride>>,
    pub reason: Option<String>,
}

/// A single resolved policy in the effective set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectivePolicyDto {
    pub policy_version_id: Uuid,
    pub policy_lineage_id: Uuid,
    pub policy_type: String,
    /// "baseline" or "addition"
    pub source: String,
    pub baseline_order: Option<i32>,
    pub addition_order: Option<i32>,
    pub overrides: Vec<PolicyValueOverride>,
    pub effective_config: serde_json::Value,
    pub enforcement_mode: String,
    #[serde(default)]
    pub provenance: Vec<crate::compliance::resolver::ProvenanceEntry>,
}

/// Response containing the resolved effective policy set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectivePolicySetResponse {
    pub bundle_version_id: Uuid,
    pub assignment_id: Option<Uuid>,
    pub scope_type: String,
    pub scope_id: Uuid,
    pub policies: Vec<EffectivePolicyDto>,
    pub effective_set_digest: String,
    pub warnings: Vec<String>,
    /// Assignment-aware rollup totals computed from the resolved effective set.
    #[serde(default)]
    pub rollup: Option<ComplianceRollupTotals>,
}

/// Structured resolution conflict returned as part of a 422 response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionConflictDto {
    pub code: String,
    pub message: String,
}
