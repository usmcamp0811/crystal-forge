//! Client-side API data transfer objects.
//!
//! These mirror the server-side DTOs in `packages/default/src/api/models.rs`
//! and define the JSON contract between the Crystal Forge server and web UI.
//!
//! Kept as a separate copy (rather than shared crate) because:
//! - The server crate has native dependencies (OpenSSL, SQLx) incompatible with wasm32
//! - Client-side DTOs may diverge (e.g. adding UI-only computed fields)

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
pub use uuid::Uuid;

// ─────────────────────────────────────────────────────────────────────────────
// FieldUpdate (PATCH semantics helper)
// ─────────────────────────────────────────────────────────────────────────────

/// Tri-state field update semantics for HTTP PATCH requests.
///
/// Distinguishes:
/// - field omitted          → [`FieldUpdate::Unset`]   (preserve stored value)
/// - field present as null  → [`FieldUpdate::Clear`]   (set to NULL)
/// - field present + value  → [`FieldUpdate::Set`]     (write the value)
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

/// Identifies deployment authority, independently of scan evidence and activity.
/// Legacy responses and registration requests default to managed enrollment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagementMode {
    /// Crystal Forge deploys the system through its enrolled agent.
    #[default]
    Managed,
    /// Another operator deploys the system; configuration scans prove no runtime.
    External,
    /// Tracks a configuration for assurance, not a running machine.
    Reference,
}

impl ManagementMode {
    /// Returns the exact server wire value and management CSS suffix.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::External => "external",
            Self::Reference => "reference",
        }
    }

    /// Returns the approved compact management label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Managed => "Managed",
            Self::External => "External",
            Self::Reference => "Reference",
        }
    }

    /// Returns the approved long label used by the management-mode picker
    /// and mode-filter options.
    pub fn long_label(self) -> &'static str {
        match self {
            Self::Managed => "Managed system",
            Self::External => "Externally managed",
            Self::Reference => "Reference configuration",
        }
    }

    /// Returns the approved management description, without claiming scan success.
    pub fn description(self) -> &'static str {
        match self {
            Self::Managed => "Crystal Forge deploys this system and an agent reports its state.",
            Self::External => {
                "Another system or team deploys it. Crystal Forge evaluates, builds and scans the configuration."
            }
            Self::Reference => {
                "A configuration tracked for security assurance. It is not a running machine."
            }
        }
    }
}

impl std::fmt::Display for ManagementMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Reports server operational health without inferring runtime from configuration evidence.
/// Nonmanaged registrations use [`Self::Unknown`], which is not an outage.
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
    /// Reports unavailable or inapplicable runtime health, not an offline machine.
    Unknown,
}

impl HealthStatus {
    /// CSS text color class from the design system.
    pub fn color_class(&self) -> &'static str {
        use crate::theme::health;
        match self {
            Self::Healthy => health::HEALTHY_TEXT,
            Self::Warning => health::WARNING_TEXT,
            Self::Critical => health::CRITICAL_TEXT,
            Self::Offline => health::OFFLINE_TEXT,
            Self::Unknown => health::OFFLINE_TEXT,
        }
    }

    /// CSS background color class from the design system.
    pub fn bg_class(&self) -> &'static str {
        use crate::theme::health;
        match self {
            Self::Healthy => health::HEALTHY_BG,
            Self::Warning => health::WARNING_BG,
            Self::Critical => health::CRITICAL_BG,
            Self::Offline => health::OFFLINE_BG,
            Self::Unknown => health::OFFLINE_BG,
        }
    }

    /// CSS dot (filled circle) color class from the design system.
    pub fn dot_class(&self) -> &'static str {
        use crate::theme::health;
        match self {
            Self::Healthy => health::HEALTHY_DOT,
            Self::Warning => health::WARNING_DOT,
            Self::Critical => health::CRITICAL_DOT,
            Self::Offline => health::OFFLINE_DOT,
            Self::Unknown => health::OFFLINE_DOT,
        }
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Healthy => "Healthy",
            Self::Warning => "Warning",
            Self::Critical => "Critical",
            Self::Offline => "Offline",
            Self::Unknown => "Unknown",
        }
    }
}

/// Deployment status relative to the latest available commit.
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

impl DeploymentStatus {
    /// CSS text color class from the design system.
    pub fn color_class(&self) -> &'static str {
        use crate::theme::deployment;
        match self {
            Self::UpToDate => deployment::UP_TO_DATE_TEXT,
            Self::Behind => deployment::BEHIND_TEXT,
            Self::Ahead => deployment::AHEAD_TEXT,
            Self::NeverDeployed => deployment::NEVER_DEPLOYED_TEXT,
            Self::NoCommitsAvailable => deployment::NO_COMMITS_TEXT,
            Self::Unknown => deployment::UNKNOWN_TEXT,
        }
    }

    /// CSS background color class from the design system.
    pub fn bg_class(&self) -> &'static str {
        use crate::theme::deployment;
        match self {
            Self::UpToDate => deployment::UP_TO_DATE_BG,
            Self::Behind => deployment::BEHIND_BG,
            Self::Ahead => deployment::AHEAD_BG,
            Self::NeverDeployed => deployment::NEVER_DEPLOYED_BG,
            Self::NoCommitsAvailable => deployment::NO_COMMITS_BG,
            Self::Unknown => deployment::UNKNOWN_BG,
        }
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::UpToDate => "Up to Date",
            Self::Behind => "Behind",
            Self::Ahead => "Ahead",
            Self::NeverDeployed => "Never Deployed",
            Self::NoCommitsAvailable => "No Commits",
            Self::Unknown => "Unknown",
        }
    }
}

/// CVE severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CveSeverity {
    Critical,
    High,
    Medium,
    Low,
    Unknown,
}

impl CveSeverity {
    /// CSS text color class from the design system.
    pub fn color_class(&self) -> &'static str {
        use crate::theme::cve;
        match self {
            Self::Critical => cve::CRITICAL_TEXT,
            Self::High => cve::HIGH_TEXT,
            Self::Medium => cve::MEDIUM_TEXT,
            Self::Low => cve::LOW_TEXT,
            Self::Unknown => cve::UNKNOWN_TEXT,
        }
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Critical => "Critical",
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
            Self::Unknown => "Unknown",
        }
    }
}

/// Pipeline stage for a NixOS system's build/deploy lifecycle.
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

impl PipelineStage {
    /// CSS text color class from the design system.
    pub fn color_class(&self) -> &'static str {
        use crate::theme::pipeline;
        match self {
            Self::DryRun => pipeline::DRY_RUN_TEXT,
            Self::ReadyForBuild => pipeline::READY_FOR_BUILD_TEXT,
            Self::Building => pipeline::BUILDING_TEXT,
            Self::BuildComplete => pipeline::BUILD_COMPLETE_TEXT,
            Self::ReadyForDeploy => pipeline::READY_FOR_DEPLOY_TEXT,
            Self::Unknown => pipeline::UNKNOWN_TEXT,
        }
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::DryRun => "Dry Run",
            Self::ReadyForBuild => "Ready for Build",
            Self::Building => "Building",
            Self::BuildComplete => "Build Complete",
            Self::ReadyForDeploy => "Ready for Deploy",
            Self::Unknown => "Unknown",
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Dashboard DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Top-level dashboard response aggregating fleet-wide metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardSummary {
    pub fleet_health: FleetHealthSummary,
    pub deployment_status: DeploymentStatusSummary,
    pub cve_summary: CveSummary,
    pub total_systems: i64,
    pub active_builds: i64,
    pub build_queue: Option<BuildQueueSummary>,
    #[serde(default)]
    pub cache_health: Option<CacheHealthSummary>,
    pub recent_deployments: Vec<RecentDeployment>,
    pub timestamp: DateTime<Utc>,
}

/// System counts grouped by health status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetHealthSummary {
    pub healthy: i64,
    pub warning: i64,
    pub critical: i64,
    pub offline: i64,
}

impl FleetHealthSummary {
    pub fn total(&self) -> i64 {
        self.healthy + self.warning + self.critical + self.offline
    }
}

/// System counts grouped by deployment status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentStatusSummary {
    pub up_to_date: i64,
    pub behind: i64,
    pub never_deployed: i64,
    pub unknown: i64,
}

impl DeploymentStatusSummary {
    pub fn total(&self) -> i64 {
        self.up_to_date + self.behind + self.never_deployed + self.unknown
    }
}

/// Fleet-wide CVE vulnerability counts by severity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveSummary {
    pub critical: i64,
    pub high: i64,
    pub medium: i64,
    pub low: i64,
}

impl CveSummary {
    pub fn total(&self) -> i64 {
        self.critical + self.high + self.medium + self.low
    }
}

/// Admin-only CVE dashboard fleet summary payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveDashboardSummary {
    pub total_open: i64,
    pub severity: CveSummary,
    pub affected_systems: i64,
    pub new_cves_last_7_days: i64,
    pub oldest_cve_age_days: Option<i64>,
}

/// Filters for CVE dashboard drill-down requests.
#[derive(Debug, Clone, Default)]
pub struct CveDashboardVulnerabilityParams {
    pub severity: Option<String>,
    pub status: Option<String>,
    pub system: Option<String>,
    pub environment: Option<String>,
    pub package: Option<String>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub limit: Option<i64>,
}

/// A CVE row for dashboard drill-down views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Top-affected system row for CVE dashboard visualization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveDashboardTopSystem {
    pub system_id: Uuid,
    pub hostname: String,
    pub total_cves: i64,
    pub critical_cves: i64,
    pub high_cves: i64,
    pub medium_cves: i64,
    pub low_cves: i64,
    pub days_since_scan: Option<i64>,
    pub last_cve_scan: Option<DateTime<Utc>>,
}

/// Scan freshness/coverage per system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveScanFreshnessRow {
    pub system_id: Uuid,
    pub hostname: String,
    pub days_since_scan: Option<i64>,
    pub last_cve_scan: Option<DateTime<Utc>>,
    pub total_cves: i64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Advanced CVE Dashboard DTOs (TASK-322)
// ─────────────────────────────────────────────────────────────────────────────

/// Filter parameters for CVE list, inventory, and export queries.
///
/// `severity`, `fix_status`, and `triage_status` hold one value or a
/// comma-separated list; the server OR-combines values within one filter and
/// AND-combines different filters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CveFilters {
    pub severity: Option<String>,
    pub fix_status: Option<String>,
    pub triage_status: Option<String>,
    pub package: Option<String>,
    pub search: Option<String>,
    pub sort: Option<String>,
    pub limit: Option<i64>,
    /// Restricts results to the union of these environments, intersected with
    /// the caller's server-side read scope. Empty means every visible
    /// environment.
    #[serde(default)]
    pub environment_ids: Vec<Uuid>,
}

/// Selects a server-scoped, filtered page of environment or host CVE inventory.
/// A missing group ID selects unassigned hosts only for environment members.
#[derive(Debug, Clone, PartialEq)]
pub struct CveInventoryQuery {
    /// `environment` or `host`.
    pub group_by: String,
    /// Exact group identity for membership requests.
    pub group_id: Option<Uuid>,
    /// Applies CVE/package filters before grouping and pagination.
    pub filters: CveFilters,
    /// Zero-based server page offset.
    pub offset: i64,
    /// Requested page size (1 through 200).
    pub limit: i64,
}

/// One complete finding aggregate for a scoped environment or host.
/// Pair counts are distinct CVE/package identities; hosts without findings
/// are not necessarily clean or scanned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveInventoryGroup {
    /// Environment or system ID; absent for unassigned hosts.
    pub group_id: Option<Uuid>,
    /// Environment name or hostname.
    pub name: String,
    /// Distinct CVE/package pairs after filters.
    pub cve_package_count: i64,
    /// Distinct CVE IDs after filters.
    pub cve_count: i64,
    /// Distinct critical CVE/package pairs after filters.
    pub critical_pair_count: i64,
    /// Distinct high CVE/package pairs after filters.
    pub high_pair_count: i64,
    /// Distinct medium CVE/package pairs after filters.
    pub medium_pair_count: i64,
    /// Distinct low CVE/package pairs after filters.
    pub low_pair_count: i64,
    /// Distinct unknown-severity CVE/package pairs after filters.
    pub unknown_pair_count: i64,
    /// Distinct CVE/package pairs marked exploited after filters.
    pub exploited_pair_count: i64,
    /// Distinct CVE/package pairs with an available fix after filters.
    pub patchable_pair_count: i64,
    /// Distinct hosts with findings in any section.
    pub host_count: i64,
    /// Authorized active hosts assigned to the environment, including hosts
    /// without findings. `None` for a host group. Not scan coverage.
    pub total_active_hosts: Option<i64>,
    /// Distinct hosts with current exposure.
    pub current_host_count: i64,
    /// Distinct hosts with scheduled-target exposure.
    pub scheduled_host_count: i64,
    /// Distinct hosts with historical-only evidence.
    pub historical_host_count: i64,
    /// Registered flake name for host groups only.
    pub flake_name: Option<String>,
    /// Deployment state for host groups only.
    pub deployment_status: Option<String>,
}

/// Server-ordered page of scoped CVE finding aggregates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveInventoryGroupPage {
    /// Groups in name and ID order.
    pub items: Vec<CveInventoryGroup>,
    /// Complete matching group count, not the loaded page count.
    pub total: i64,
    /// Continuation offset, absent at the end.
    pub next_offset: Option<i64>,
}

/// One host/CVE/package/section membership; never a clean-host assertion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveInventoryMember {
    /// Canonical CVE identity.
    pub cve_id: String,
    /// Retained package identity, if known.
    pub package_name: Option<String>,
    /// Stable system identity.
    pub system_id: Uuid,
    /// Assigned environment identity, if present.
    pub environment_id: Option<Uuid>,
    /// Current hostname.
    pub hostname: String,
    /// `current`, `scheduled_deployment_target`, or `historical`.
    pub inventory_section: String,
    /// Version from the selected inventory source.
    pub installed_version: String,
    /// Existing deployment status.
    pub deployment_status: Option<String>,
    /// Registered flake name.
    pub flake_name: Option<String>,
}

/// Server-ordered page of exact memberships within one group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveInventoryMemberPage {
    /// Exact member rows in CVE, package, system, and section order.
    pub items: Vec<CveInventoryMember>,
    /// Complete matching membership count.
    pub total: i64,
    /// Continuation offset, absent at the end.
    pub next_offset: Option<i64>,
}

/// Returns server-filtered CVE/package pairs in a bounded, scoped page.
/// A page is not evidence that the entire filtered collection was loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveInventoryPairPage {
    /// Pairs with the same identity and metadata as the CVE list.
    pub items: Vec<CveListItem>,
    /// Complete filtered pair count before pagination.
    pub total: i64,
    /// Next offset, absent after the final pair.
    pub next_offset: Option<i64>,
    /// Co-snapshot package unions, present only when the first page contains
    /// the whole filtered pair set. Never combine with another page or request.
    #[serde(default)]
    pub package_host_unions: Vec<CveInventoryPackageHostUnion>,
}

/// Counts distinct visible affected systems for one package in a complete pair page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CveInventoryPackageHostUnion {
    /// Gives the canonical package identity, if present.
    pub package_name: Option<String>,
    /// Counts filtered CVE/package pairs in this package.
    pub pair_count: i64,
    /// Counts the union of Current and scheduled-target hosts, excluding history-only hosts.
    pub affected_system_count: i64,
}

/// CVE list item for table views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Counts affected systems backed by exact immutable observations.
    #[serde(default)]
    pub exact_affected_count: i64,
    /// Counts affected systems visible only through legacy scan inventory.
    #[serde(default)]
    pub legacy_affected_count: i64,
    /// Counts systems affected in their exact current deployment when supplied.
    #[serde(default)]
    pub current_affected_count: Option<i64>,
    /// Counts exact active scheduled deployment targets when supplied.
    #[serde(default)]
    pub scheduled_deployment_target_count: Option<i64>,
    /// Counts systems represented by retained historical inventory when supplied.
    #[serde(default)]
    pub historical_inventory_count: Option<i64>,
    pub affected_environments: Option<Vec<String>>,
    pub first_seen: Option<DateTime<Utc>>,
    pub last_seen: Option<DateTime<Utc>>,
    pub age_days: i32,
    pub triage_status: String,
}

impl CveListItem {
    /// Returns presence-aware current, scheduled-target, and historical counts.
    pub(crate) fn inventory_counts(&self) -> (i64, i64, i64) {
        normalize_inventory_relation_counts(
            self.exact_affected_count,
            self.legacy_affected_count,
            self.current_affected_count,
            self.scheduled_deployment_target_count,
            self.historical_inventory_count,
        )
    }
}

/// CVE package group with aggregated statistics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CvePackageGroup {
    pub package_name: String,
    pub cve_count: i64,
    pub critical_count: i64,
    pub high_count: i64,
    pub medium_count: i64,
    pub low_count: i64,
    pub environments_count: i64,
    pub total_affected_systems: i64,
    /// Counts systems affected in their exact current deployment when supplied.
    #[serde(default)]
    pub current_affected_systems: Option<i64>,
    /// Counts exact active scheduled deployment targets when supplied.
    #[serde(default)]
    pub scheduled_deployment_target_systems: Option<i64>,
    /// Counts systems represented by retained historical inventory when supplied.
    #[serde(default)]
    pub historical_inventory_systems: Option<i64>,
    pub fixable_count: i64,
    pub outstanding_count: i64,
    pub exploited_count: i64,
    pub max_cvss: Option<f32>,
    pub severity_score: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cves: Option<Vec<CveListItem>>,
}

impl CvePackageGroup {
    /// Returns presence-aware current, scheduled-target, and historical counts.
    pub(crate) fn inventory_counts(&self) -> (i64, i64, i64) {
        normalize_inventory_relation_counts(
            0,
            0,
            self.current_affected_systems,
            self.scheduled_deployment_target_systems,
            self.historical_inventory_systems,
        )
    }
}

/// Detailed CVE information for the drawer view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// System affected by a CVE (for drawer detail view).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveAffectedSystemDetail {
    /// Identifies the affected managed system.
    pub system_id: Uuid,
    /// Gives the system hostname.
    pub hostname: String,
    /// Identifies the visible environment when one is assigned.
    #[serde(default)]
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
    #[serde(default)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CveJustificationInput {
    pub system_id: Option<Uuid>,
    pub category: String,
    pub reason: String,
}

/// Fleet-wide CVE statistics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub exact_systems_affected: i64,
    /// Counts distinct affected systems with at least one legacy-only finding.
    #[serde(default)]
    pub legacy_systems_affected: i64,
    /// Counts distinct systems with an exact current finding when supplied.
    #[serde(default)]
    pub current_systems_affected: Option<i64>,
    /// Counts distinct systems with an exact active scheduled-target finding.
    #[serde(default)]
    pub scheduled_deployment_target_systems: Option<i64>,
    /// Counts distinct systems represented by retained historical inventory.
    #[serde(default)]
    pub historical_inventory_systems: Option<i64>,
    /// Counts visible active systems without a usable completed scan.
    #[serde(default)]
    pub no_scan_systems: i64,
    pub outstanding: i64,
    pub accepted: i64,
    pub scheduled: i64,
}

impl CveFleetStats {
    /// Returns presence-aware current, scheduled-target, and historical counts.
    pub(crate) fn inventory_counts(&self) -> (i64, i64, i64) {
        normalize_inventory_relation_counts(
            self.exact_systems_affected,
            self.legacy_systems_affected,
            self.current_systems_affected,
            self.scheduled_deployment_target_systems,
            self.historical_inventory_systems,
        )
    }
}

// COMPATIBILITY: A response with no relation fields predates inventory sections.
// Its exact and legacy authority counts are the only safe relation sources. The
// compatibility affected count can combine authorities and must not become
// current exposure. Any explicit relation field selects the additive contract.
fn normalize_inventory_relation_counts(
    exact: i64,
    legacy: i64,
    current: Option<i64>,
    scheduled: Option<i64>,
    historical: Option<i64>,
) -> (i64, i64, i64) {
    if current.is_none() && scheduled.is_none() && historical.is_none() {
        (exact, 0, legacy)
    } else {
        (
            current.unwrap_or_default(),
            scheduled.unwrap_or_default(),
            historical.unwrap_or_default(),
        )
    }
}

/// Response from fleet rescan trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetRescanResponse {
    /// Counts distinct currently deployed derivations considered by the request.
    pub eligible_count: i64,
    /// Counts new pending scans created by the request.
    pub enqueued_count: i64,
    /// Counts eligible derivations that already had active work.
    pub reused_count: i64,
    /// Summarizes the enqueue result for presentation.
    pub message: String,
}

/// Response from an exact-derivation CVE rescan request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DerivationRescanResponse {
    /// Identifies the exact derivation requested by the caller.
    pub derivation_id: i32,
    /// Identifies the new or reused active scan.
    pub scan_id: Uuid,
    /// Is `true` when the request created a pending scan.
    pub enqueued: bool,
    /// Summarizes whether the endpoint queued or reused work.
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanSchedulePolicyResponse {
    pub on_build: bool,
    pub deployed_interval: String,
    pub recent_interval: String,
    pub archived_interval: String,
    pub archived_enabled: bool,
    pub rebuild_to_scan: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateScanSchedulePolicyRequest {
    pub on_build: bool,
    pub deployed_interval: String,
    pub recent_interval: String,
    pub archived_interval: String,
    pub archived_enabled: bool,
    pub rebuild_to_scan: bool,
}

/// Reports authoritative fleet scan coverage and lifecycle counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningStatsResponse {
    /// Counts scans currently owned by an executor.
    pub scanning: i64,
    /// Counts runnable scans waiting for executor ownership.
    pub queued: i64,
    /// Counts scans waiting for an exact build output.
    pub awaiting_build: i64,
    /// Counts scans waiting for an exact cache closure.
    pub awaiting_closure: i64,
    /// Counts completed evidence older than its rescan interval.
    pub stale: i64,
    /// Counts configurations without completed scan evidence.
    pub never_scanned: i64,
    /// Counts configurations whose latest lifecycle failed.
    pub failed: i64,
    /// Reports configuration coverage as an integer percentage.
    pub coverage_percent: i64,
}

/// Returns one bounded archive-aware page of exact scan lifecycles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningScanRecordsResponse {
    /// Contains rows in the server's deterministic collection order.
    pub items: Vec<ScanningScanRecordResponse>,
    /// Counts matching rows before response limiting and archive filtering.
    ///
    /// The count covers the whole server-filtered collection, not the returned
    /// page, so it stays truthful while pages accumulate in the browser.
    pub total: i64,
    /// Counts archived rows omitted when archived records are not requested.
    pub hidden_archived: i64,
    /// Is true when another request-bound keyset page exists.
    ///
    /// COMPATIBILITY: A server that predates request-bound scan-record
    /// pagination omits this field. The default reports a complete collection,
    /// which keeps the view from offering a continuation it cannot request.
    #[serde(default)]
    pub has_more: bool,
    /// Continues after the last returned stable scan identity.
    ///
    /// The value is opaque. It is only valid for the exact request parameters
    /// that produced it; the server rejects it for any other request identity.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// Selects the server lifecycle collection for one scan-record request.
///
/// Only [`ScanRecordCollectionParam::Completed`] accepts a continuation
/// cursor. The server rejects a cursor for every other collection because
/// nonterminal and mixed history rows have no stable keyset order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanRecordCollectionParam {
    /// Selects waiting, queued, and running rows.
    Active,
    /// Selects completed and failed rows.
    Completed,
    /// Selects every persisted lifecycle row.
    History,
}

impl ScanRecordCollectionParam {
    /// Returns the exact `collection` query value accepted by the server.
    pub fn as_param(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Completed => "completed",
            Self::History => "history",
        }
    }

    /// Is true when the server applies keyset pagination to this collection.
    pub fn supports_cursor(self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// Selects the fixed terminal status filter applied by the server.
///
/// The variants are fixed by the server contract. They are never derived from
/// loaded rows, so the filter keeps the same meaning on every page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanRecordStatusParam {
    /// Selects every terminal status.
    All,
    /// Selects successful terminal scans.
    Completed,
    /// Selects failed terminal scans.
    Failed,
}

impl ScanRecordStatusParam {
    /// Returns the exact `status` query value accepted by the server.
    pub fn as_param(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// Selects the revision class filter applied by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanRecordRevisionParam {
    /// Selects every revision class.
    All,
    /// Selects exact currently deployed revisions.
    Deployed,
    /// Selects the latest ready flake revision that is not deployed.
    Recent,
    /// Selects older flake revisions.
    Superseded,
}

impl ScanRecordRevisionParam {
    /// Returns the exact `revision` query value accepted by the server.
    pub fn as_param(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Deployed => "deployed",
            Self::Recent => "recent",
            Self::Superseded => "superseded",
        }
    }
}

/// Selects the primary ordering key applied by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanRecordSortParam {
    /// Orders by configuration name.
    Configuration,
    /// Orders by commit revision.
    Revision,
    /// Orders by terminal lifecycle status.
    Status,
    /// Orders lexicographically by critical, high, medium, and low counts.
    Severity,
    /// Orders by the authoritative terminal timestamp.
    Timestamp,
}

impl ScanRecordSortParam {
    /// Returns the exact `sort` query value accepted by the server.
    pub fn as_param(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::Revision => "revision",
            Self::Status => "status",
            Self::Severity => "severity",
            Self::Timestamp => "timestamp",
        }
    }
}

/// Selects the primary ordering direction applied by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanRecordDirectionParam {
    /// Orders the primary key from low to high.
    Asc,
    /// Orders the primary key from high to low.
    Desc,
}

impl ScanRecordDirectionParam {
    /// Returns the exact `direction` query value accepted by the server.
    pub fn as_param(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// Requests one bounded, server-filtered page of exact scan lifecycles.
///
/// Every field maps to one validated query parameter of
/// `GET /api/v1/scanning/scans`. The server owns search, status, revision,
/// latest-revision, ordering, archive visibility, and page bounds, so the
/// browser never filters or sorts a partially loaded collection and calls it
/// authoritative.
///
/// INVARIANT: `limit` must be 1 through 500. The server answers any other
/// value with a validation error instead of silently clamping the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanningScanRecordQuery {
    /// Selects the lifecycle collection.
    pub collection: ScanRecordCollectionParam,
    /// Includes archive-marked terminal rows when true.
    pub include_archived: bool,
    /// Restricts rows to one active system's exact flake and configuration.
    pub system_id: Option<Uuid>,
    /// Bounds the returned page to 1 through 500 rows.
    pub limit: u16,
    /// Searches configuration, flake, commit, scan UUID, and derivation ID.
    ///
    /// The server normalizes whitespace and case and rejects a value longer
    /// than 200 characters after normalization.
    pub search: Option<String>,
    /// Selects the terminal status filter.
    pub status: ScanRecordStatusParam,
    /// Selects the revision class filter.
    pub revision: ScanRecordRevisionParam,
    /// Requires the latest ready flake revision when true.
    pub latest_only: bool,
    /// Selects the primary ordering key.
    pub sort: ScanRecordSortParam,
    /// Selects the primary ordering direction.
    pub direction: ScanRecordDirectionParam,
    /// Continues from the opaque cursor returned by the previous page.
    ///
    /// The cursor is only accepted for [`ScanRecordCollectionParam::Completed`]
    /// and only with the parameters that produced it.
    pub after: Option<String>,
}

/// Describes one exact persisted scan lifecycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningScanRecordResponse {
    /// Lists all registered management modes associated with the exact artifact.
    /// Empty means no association was returned, not implicitly managed.
    #[serde(default)]
    pub management_modes: Vec<ManagementMode>,
    /// Identifies the immutable scan lifecycle.
    pub scan_id: Uuid,
    /// Identifies the exact derivation.
    pub derivation_id: i32,
    /// Contains the configuration name.
    pub hostname: String,
    /// Contains the owning flake name when available.
    pub flake_name: Option<String>,
    /// Contains the full immutable revision when available.
    pub commit_hash: Option<String>,
    /// Relates the artifact to a managed reported runtime; not proof of Current CVE authority.
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub is_latest_per_flake: bool,
    /// Contains the persisted lifecycle status.
    pub status: String,
    /// Contains canonical trigger provenance when recorded.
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
    /// Contains the scanner version when recorded.
    pub scanner_version: Option<String>,
    /// Contains bounded executor identity when recorded.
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
    /// Contains archive time when hidden by an administrator.
    pub archived_at: Option<DateTime<Utc>>,
    /// Is false until the server can enforce execution-owner cancellation.
    pub cancellable: bool,
}

/// Requests an idempotent archive-state change for terminal scans.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateScanningArchiveRequest {
    /// Selects at most 100 exact terminal scan identities.
    pub scan_ids: Vec<Uuid>,
    /// Archives rows when true and restores rows when false.
    pub archived: bool,
}

/// Reports an archive-state update result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateScanningArchiveResponse {
    /// Counts unique scan identities accepted by the server.
    pub requested: usize,
    /// Counts archive metadata records inserted or removed.
    pub changed: u64,
    /// Contains the requested resulting archive state.
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningQueueItemResponse {
    /// Lists every registered management mode associated with this artifact.
    #[serde(default)]
    pub management_modes: Vec<ManagementMode>,
    /// Identifies the exact derivation represented by the row.
    pub derivation_id: i32,
    /// Is `true` when the derivation has a built store path that can be scanned.
    pub rescan_eligible: bool,
    /// `None` when the system is deployed but has never been scanned.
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
    /// Freshness class: `deployed`, `recent`, or `archived`.
    #[serde(default)]
    pub freshness: String,
    /// Relates the artifact to a managed reported runtime. External/reference
    /// associations never establish this relation or Current CVE authority.
    #[serde(default)]
    pub is_current: bool,
    /// True when this derivation's commit is position-0 in the ready branch
    /// snapshot for its flake.
    #[serde(default)]
    pub is_latest_per_flake: bool,
    /// Persisted scan trigger source.
    #[serde(default)]
    pub source_trigger: Option<String>,
}

/// Paginated deployed configurations response (P2#6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningDeployedResponse {
    pub items: Vec<ScanningQueueItemResponse>,
    pub total: i64,
    pub has_more: bool,
    /// Opaque cursor for the next page. `None` when this is the last page.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningSystemsItemResponse {
    /// Contains the resource mode; older responses describe managed systems.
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
    #[serde(default)]
    pub current_medium: i64,
    #[serde(default)]
    pub current_low: i64,
    #[serde(default)]
    pub current_scan_id: Option<Uuid>,
    #[serde(default)]
    pub historical_evidence: bool,
    /// Identifies the derivation in the system's latest reported store path.
    pub current_derivation_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningActivityItemResponse {
    pub at: Option<DateTime<Utc>>,
    pub name: String,
    pub event: String,
    pub detail: String,
    pub status: String,
}

/// Contains bounded operational diagnostics for one exact CVE scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningScanDetailResponse {
    /// Exact scan identity.
    pub scan_id: Uuid,
    /// Identifies the exact derivation scanned.
    pub derivation_id: i32,
    /// Contains the configuration identity.
    pub hostname: String,
    /// Contains the owning flake name when available.
    pub flake_name: Option<String>,
    /// Contains the full immutable revision when available.
    pub commit_hash: Option<String>,
    /// Current scan lifecycle status.
    pub status: String,
    /// Scanner implementation name.
    pub scanner_name: String,
    /// Scanner version, when recorded.
    pub scanner_version: Option<String>,
    /// Durable trigger provenance.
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
    /// Explains why the lifecycle is waiting.
    pub wait_reason: Option<String>,
    /// Identifies the build attempt most directly associated with this scan.
    pub build_job_id: Option<Uuid>,
    /// Contains that build attempt's current lifecycle status.
    pub build_status: Option<String>,
    /// Contains bounded executor identity when recorded.
    pub executor: Option<String>,
    /// Contains archive time when hidden by an administrator.
    pub archived_at: Option<DateTime<Utc>>,
    /// Is false until the server can enforce execution-owner cancellation.
    pub cancellable: bool,
    /// Chronologically ordered diagnostic events.
    pub events: Vec<ScanningScanDiagnosticEventResponse>,
    /// Is `true` when the fixed API response omitted later events.
    pub truncated: bool,
}

/// Describes one immutable execution-attempt diagnostic event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanningScanDiagnosticEventResponse {
    /// Immutable server identity for this diagnostic row.
    pub id: i64,
    /// Immutable execution token for the attempt.
    pub execution_id: Uuid,
    /// One-based attempt number.
    pub attempt_number: i32,
    /// Time at which the worker observed the event.
    pub occurred_at: DateTime<Utc>,
    /// Normalized event severity.
    pub level: String,
    /// Normalized event producer.
    pub source: String,
    /// Lifecycle or output event kind.
    pub event_type: String,
    /// Redacted bounded diagnostic text.
    pub message: String,
    /// Is `true` when output was omitted at a capture or persistence bound.
    pub truncated: bool,
}

/// A single recent deployment event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentDeployment {
    pub hostname: String,
    pub commit_hash: String,
    pub commit_message: Option<String>,
    pub deployed_at: DateTime<Utc>,
    pub status: DeploymentStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheHealthSummary {
    pub status: CacheHealthStatus,
    pub destination_count: i64,
    pub enabled_destination_count: i64,
    pub successful_pushes_24h: i64,
    pub failed_pushes_24h: i64,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub used_bytes: Option<i64>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardActivity {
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

// ─────────────────────────────────────────────────────────────────────────────
// System DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Lightweight system representation for list views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemSummary {
    /// Stores real operator labels, independent of runtime mode.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Stores optional registration notes.
    #[serde(default)]
    pub description: Option<String>,
    /// Identifies deployment authority; absent legacy fields mean managed.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Identifies the associated reporting parent, not a runtime observation.
    #[serde(default)]
    pub parent_host_id: Option<Uuid>,
    pub id: Uuid,
    pub hostname: String,
    #[serde(default)]
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    #[serde(default)]
    pub flake_id: Option<i32>,
    /// Primary IP from agent heartbeat. Not included in server list responses
    /// (use [`SystemNetworkInfo`] in [`SystemDetail`] for full network info).
    /// Defaults to `None` for compatibility with the backend DTO.
    #[serde(default)]
    pub primary_ip: Option<String>,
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemDetail {
    /// Stores operator labels retained across mode changes.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Stores optional operator context, separate from runtime observations.
    #[serde(default)]
    pub description: Option<String>,
    /// Reports a transition made by this edit only; ordinary reads omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_transition: Option<SystemManagementTransition>,
    /// Identifies deployment authority independently of configuration evidence.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Identifies the associated reporting parent, not a runtime observation.
    #[serde(default)]
    pub parent_host_id: Option<Uuid>,
    pub id: Uuid,
    pub hostname: String,
    #[serde(default)]
    pub fqdn: Option<String>,
    #[serde(default)]
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    pub is_active: bool,
    /// Stored concrete policy; an environment default was copied when saved.
    pub deployment_policy: String,
    /// Declared pin SHA for a managed `pinned` system; not a deployment target.
    #[serde(default)]
    pub pinned_commit: Option<String>,
    pub health_status: HealthStatus,
    pub deployment_status: DeploymentStatus,
    pub pipeline_stage: Option<PipelineStage>,
    pub nixos_version: Option<String>,
    pub kernel: Option<String>,
    pub agent_version: Option<String>,
    pub current_store_path: Option<String>,
    #[serde(default)]
    pub generation: Option<i32>,
    #[serde(default)]
    pub generation_matches_current_store_path: Option<bool>,
    pub hardware: SystemHardwareInfo,
    pub network: SystemNetworkInfo,
    pub security: SystemSecurityInfo,
    pub cve_counts: CveSummary,
    pub flake: Option<FlakeSummary>,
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
    /// Authoritative restart classification: "system_reboot", "agent_restart", "unknown", or None.
    #[serde(default)]
    pub restart_type: Option<String>,
    /// Timestamp of the heartbeat that triggered the last restart classification.
    #[serde(default)]
    pub last_restart_at: Option<DateTime<Utc>>,
    /// Stable SHA256 fingerprint of the system's registered agent public key.
    /// Read-only; the server derives it from `systems.public_key`. `None` when
    /// the server could not parse the stored key.
    #[serde(default)]
    pub public_key_fingerprint: Option<String>,
}

/// Reports an atomic mode change without implying deployment or runtime proof.
/// Conversion into managed commits manual policy; enabling automation is a later edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemManagementTransition {
    /// Identifies the prior authority re-read under the server lock.
    pub previous_mode: ManagementMode,
    /// Identifies the authority committed by this edit.
    pub management_mode: ManagementMode,
    /// Contains the committed policy, including manual initial enrollment.
    pub deployment_policy: String,
}

/// Contains configuration-only evidence from one server snapshot, never Current.
/// Histories are bounded prefixes. Missing counts are unknown, not zero findings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigurationAssurance {
    /// Identifies the registration, not the shared artifact owner.
    pub system_id: Uuid,
    /// Identifies deployment authority independently of evidence.
    pub management_mode: ManagementMode,
    /// Contains the effective registered configuration name.
    pub configuration_name: String,
    /// Identifies the registered flake, if assigned.
    pub flake_id: Option<i32>,
    /// Contains the registered branch, if assigned.
    pub branch: Option<String>,
    /// Identifies the ready branch snapshot head, not the last successful build.
    pub selected_revision: Option<RevisionEvidence>,
    /// Separates discovery from configuration and attempt outcomes.
    pub evaluation: EvaluationEvidence,
    /// Contains only the exact selected-revision/configuration artifact.
    pub selected_artifact: Option<ArtifactEvidence>,
    /// Contains the newest lifecycle for the selected artifact, including failures.
    pub selected_scan: Option<ScanEvidence>,
    /// Contains the newest completed or failed scan across revisions.
    pub latest_terminal_scan: Option<ScanEvidence>,
    /// Contains the newest sealed successful scan, possibly historical.
    pub latest_good_scan: Option<ScanEvidence>,
    /// Contains bounded retained evidence, not runtime history.
    pub history: EvidenceHistory,
}

/// Identifies an immutable source revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevisionEvidence {
    /// Identifies the persisted commit.
    pub commit_id: i32,
    /// Contains the full Git revision.
    pub sha: String,
    /// Contains the Git commit date.
    pub committed_at: DateTime<Utc>,
    /// Contains the recorded commit message.
    pub message: Option<String>,
}

/// Separates native discovery availability from evaluation success.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluationEvidence {
    /// Contains available, removed, or unavailable; only discovery proves removal.
    pub availability: String,
    /// Contains evaluated, eval_failed, an attempt state, or unavailable.
    pub state: String,
    /// Identifies the exact native evaluation attempt.
    pub attempt_id: Option<Uuid>,
    /// Contains a bounded redacted outcome or attempt failure.
    pub error: Option<String>,
    /// Contains outcome capture or attempt completion time.
    pub completed_at: Option<DateTime<Utc>>,
}

/// Identifies an exact derivation and its independent build/publication evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactEvidence {
    /// Identifies the derivation.
    pub derivation_id: i32,
    /// Identifies its source revision.
    pub revision: RevisionEvidence,
    /// Contains the persisted configuration name.
    pub configuration_name: String,
    /// Contains the derivation status name, not inferred publication status.
    pub state: String,
    /// Contains the evaluated derivation path, if available.
    pub derivation_path: Option<String>,
    /// Contains an actual output path, never an expected or running path.
    pub output_path: Option<String>,
    /// Contains the evaluated expected output, independent of completion.
    pub expected_output_path: Option<String>,
    /// Records an exact completed cache push, not present cache reachability.
    pub published_at: Option<DateTime<Utc>>,
    /// Contains a bounded redacted derivation failure.
    pub error: Option<String>,
    /// Contains the latest persisted build attempt, independent of artifact state.
    pub build: Option<BuildEvidence>,
    /// Identifies the physical derivation that actually built, which differs
    /// from `derivation_id` when this configuration reuses an exact artifact.
    /// Absent before execution evidence exists or from older servers.
    #[serde(default)]
    pub execution_derivation_id: Option<i32>,
    /// Source revision of the execution, which may predate `revision`.
    #[serde(default)]
    pub execution_revision: Option<RevisionEvidence>,
}

impl ArtifactEvidence {
    /// Returns the derivation that holds this artifact's build, scan and
    /// hardening evidence: the execution source when known, else itself.
    pub fn evidence_derivation_id(&self) -> i32 {
        self.execution_derivation_id.unwrap_or(self.derivation_id)
    }

    /// Returns true when this configuration reuses another derivation's build.
    pub fn reuses_execution(&self) -> bool {
        self.execution_derivation_id
            .is_some_and(|source| source != self.derivation_id)
    }
}

/// Identifies one real build attempt without treating success as publication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildEvidence {
    /// Identifies the build job.
    pub job_id: Uuid,
    /// Contains the persisted job status.
    pub state: String,
    /// Records queue creation time.
    pub created_at: DateTime<Utc>,
    /// Records execution start, if started.
    pub started_at: Option<DateTime<Utc>>,
    /// Records terminal time, if finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// Contains the server failure code, if recorded.
    pub failure_code: Option<String>,
}

/// Counts distinct non-whitelisted CVEs in one sealed scan; not runtime exposure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceCveCounts {
    /// Includes unknown-severity findings as well as the named severities.
    pub total: i64,
    /// Counts catalog CRITICAL CVEs.
    pub critical: i64,
    /// Counts catalog HIGH CVEs.
    pub high: i64,
    /// Counts catalog MEDIUM CVEs.
    pub medium: i64,
    /// Counts catalog LOW CVEs.
    pub low: i64,
}

/// Identifies a scan independently of the selected revision and runtime state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanEvidence {
    /// Identifies the persisted lifecycle.
    pub scan_id: Uuid,
    /// Identifies the exact scanned derivation.
    pub derivation_id: i32,
    /// Identifies the scanned revision, which can differ from the selection.
    pub revision: RevisionEvidence,
    /// Contains the scanned configuration name.
    pub configuration_name: String,
    /// Contains the persisted lifecycle status.
    pub state: String,
    /// Records lifecycle creation time.
    pub created_at: DateTime<Utc>,
    /// Records terminal time, if completed.
    pub completed_at: Option<DateTime<Utc>>,
    /// Identifies the evidence schema; only version 1 permits counts.
    pub evidence_schema_version: i32,
    /// Contains sealed counts, or null for unsealed or missing evidence.
    pub cves: Option<EvidenceCveCounts>,
    /// Contains a bounded redacted failure.
    pub error: Option<String>,
    /// Contains newest-first bounded persisted diagnostics.
    pub diagnostics: Vec<DiagnosticEvidence>,
    /// Reports omitted diagnostics beyond the server's limit.
    pub diagnostics_truncated: bool,
}

/// Contains one redacted scan diagnostic without execution credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticEvidence {
    /// Records event time.
    pub occurred_at: DateTime<Utc>,
    /// Contains the persisted severity.
    pub level: String,
    /// Contains the persisted event type.
    pub event_type: String,
    /// Contains bounded redacted diagnostic text.
    pub message: String,
}

/// Contains a native evaluation event with exact source identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluationEvent {
    /// Identifies the evaluated revision.
    pub revision: RevisionEvidence,
    /// Contains native configuration or attempt outcomes.
    pub evaluation: EvaluationEvidence,
    /// Records capture, completion, start, or queue time.
    pub occurred_at: DateTime<Utc>,
}

/// Contains newest-first prefixes, not an exhaustive or runtime timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceHistory {
    /// States the server's fixed per-kind response limit.
    pub limit_per_kind: i32,
    /// Contains native evaluation events for this flake/configuration.
    pub evaluations: Vec<EvaluationEvent>,
    /// Contains build attempts with exact derivation/revision identity.
    pub builds: Vec<ArtifactEvidence>,
    /// Contains scan lifecycles with exact derivation/revision identity.
    pub scans: Vec<ScanEvidence>,
}

/// Retains a parent report, not a guest generation or proof of scanned runtime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuestObservationRow {
    /// Identifies the immutable observation.
    pub id: i64,
    /// Identifies the external guest registration.
    pub guest_id: Uuid,
    /// Identifies the authenticated reporting parent at receipt time.
    pub parent_host_id: Uuid,
    /// Identifies the shared environment at receipt time.
    pub environment_id: Uuid,
    /// Retains the guest identity at receipt time.
    pub guest_identity: String,
    /// Contains the exact MicroVM systemd unit inspected.
    pub unit: String,
    /// Contains ActiveState, or null when collection was unavailable.
    pub unit_active_state: Option<String>,
    /// Contains a runner store object, never a guest current-system closure.
    pub runner_store_path: Option<String>,
    /// Records parent collection time; can be stale.
    pub observed_at: DateTime<Utc>,
    /// Records server receipt time; does not prove guest freshness.
    pub received_at: DateTime<Utc>,
}

/// Hardware information subset for system detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemHardwareInfo {
    pub cpu_brand: Option<String>,
    pub cpu_cores: Option<i32>,
    pub memory_gb: Option<f64>,
    pub uptime_secs: Option<i64>,
    pub board_serial: Option<String>,
    pub bios_version: Option<String>,
}

/// Network information subset for system detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Fallback used by `#[serde(default)]` when the server omits
/// `effective_heartbeat_interval_secs` (older server version).
fn default_effective_heartbeat_interval_secs() -> i32 {
    600
}

/// Security posture subset for system detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemSecurityInfo {
    pub tpm_present: Option<bool>,
    pub secure_boot_enabled: Option<bool>,
    pub fips_mode: Option<bool>,
    pub selinux_status: Option<String>,
}

/// Flake context for a system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeSummary {
    pub id: i32,
    pub name: String,
    pub repo_url: String,
    pub latest_commit: Option<String>,
}

/// Flake registry item used by flakes management.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeRegistryItem {
    pub id: i32,
    pub name: String,
    pub repo_url: String,
    pub branch: String,
    #[serde(default = "default_flake_build_scope")]
    pub build_scope: String,
    pub system_count: i64,
    /// Current sync state: "unknown" | "synced" | "syncing" | "error"
    #[serde(default = "default_sync_status")]
    pub sync_status: String,
    /// Timestamp of the most recent sync attempt (success or failure).
    #[serde(default)]
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The error text from the most recent failed sync, if any.
    #[serde(default)]
    pub last_sync_error: Option<String>,

    // ----- Enriched fields (TASK-397) -----
    #[serde(default)]
    pub latest_commit_hash: Option<String>,
    #[serde(default)]
    pub latest_commit_message: Option<String>,
    #[serde(default)]
    pub latest_commit_author: Option<String>,
    #[serde(default)]
    pub latest_commit_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub build_status: Option<String>,
    #[serde(default)]
    pub evaluation_status: Option<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub total_commit_count: i64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Evaluation and flake-output snapshot DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Identifies the durable lifecycle exposed by a snapshot API.
///
/// Config V2 active states describe targeted Config Inspector work. Primary
/// fallback and flake-output active states describe commit evaluation work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotLifecycle {
    /// The lifecycle-specific work is queued.
    Queued,
    /// The lifecycle-specific worker owns the work.
    Running,
    /// The lifecycle-specific work ended with a safe diagnostic.
    Failed,
    /// The snapshot is available for database-only reads.
    Available,
    /// No reusable snapshot exists for the revision.
    Unavailable,
}

/// Selects the baseline semantics for an evaluated-options request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotRevisionMode {
    /// Compares with the selected commit's Git first parent.
    #[default]
    Commit,
    /// Compares with the preceding retained generation snapshot.
    Generation,
}

impl SnapshotRevisionMode {
    /// Returns the server query value.
    pub fn as_query_value(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Generation => "generation",
        }
    }
}

/// Selects the server-side evaluated-option subset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluatedOptionFilter {
    /// Returns every matching option.
    #[default]
    All,
    /// Returns options with proven overridden definitions.
    Overridden,
    /// Returns options that differ from a valid baseline.
    Changed,
}

impl EvaluatedOptionFilter {
    /// Returns the server query value.
    pub fn as_query_value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Overridden => "overridden",
            Self::Changed => "changed",
        }
    }
}

/// Defines one bounded evaluated-options request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedOptionsRequest {
    /// Full immutable revision SHA.
    pub revision: String,
    /// Retained generation in generation mode.
    pub generation: Option<i32>,
    /// Comparison mode.
    pub mode: SnapshotRevisionMode,
    /// Debounced server-side search text.
    pub search: String,
    /// Active subset.
    pub filter: EvaluatedOptionFilter,
    /// Requested bounded page size.
    pub limit: i64,
    /// Requested bounded zero-based offset.
    pub offset: i64,
    /// Opaque token that binds the request to one selected artifact and baseline.
    pub snapshot_token: Option<String>,
}

/// Reports revision-global option counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatedOptionCounts {
    /// Number of options in the selected snapshot.
    pub all: i64,
    /// Number with proven overridden definitions.
    pub overridden: i64,
    /// Number changed from a valid baseline, or no count without a baseline.
    pub changed: Option<i64>,
}

/// Classifies whether the server observed the complete option inventory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionInventoryState {
    /// Every option-tree subtree was enumerated.
    Complete,
    /// Healthy observed options are available with unreadable prefixes.
    Partial,
    /// No meaningful option inventory is available.
    #[default]
    Unavailable,
}

/// Identifies one bounded unreadable option-tree prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionInventoryDiagnostic {
    /// Exact unreadable option path components.
    pub path_components: Vec<String>,
    /// Stable failure category.
    pub code: String,
    /// Stable redacted diagnostic.
    pub message: String,
}

/// Returns one bounded page of evaluated options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedOptionsPage {
    /// Selected snapshot lifecycle.
    pub lifecycle: SnapshotLifecycle,
    /// Completeness of the observed option inventory.
    #[serde(default)]
    pub option_inventory_state: OptionInventoryState,
    /// Bounded unreadable prefixes for a partial inventory.
    #[serde(default)]
    pub option_inventory_diagnostics: Vec<OptionInventoryDiagnostic>,
    /// True when bounding or redaction deduplication omitted diagnostic detail.
    #[serde(default)]
    pub option_inventory_diagnostics_truncated: bool,
    /// Full selected revision SHA.
    pub revision: String,
    /// Selected local generation identity in generation mode.
    #[serde(default)]
    pub generation: Option<i32>,
    /// Durable retained-generation snapshot identity.
    #[serde(default)]
    pub generation_snapshot_id: Option<Uuid>,
    /// Opaque token for the exact selected artifact and comparison baseline.
    #[serde(default)]
    pub snapshot_token: Option<String>,
    /// Full baseline SHA when comparison is available.
    pub baseline_revision: Option<String>,
    /// Preceding retained generation used as the generation-mode baseline.
    #[serde(default)]
    pub baseline_generation: Option<i32>,
    /// Whether Changed has a valid baseline.
    pub comparison_available: bool,
    /// Safe evaluation diagnostic for a failed snapshot.
    pub error: Option<String>,
    /// Number of distinct `(source_input, source_revision, source_path)` tuples.
    pub module_count: i64,
    /// End-to-end evaluator duration in milliseconds.
    pub evaluation_duration_ms: Option<i64>,
    /// Revision-global counts independent of search and active filter.
    pub counts: EvaluatedOptionCounts,
    /// Number of rows matching the active search and filter.
    pub total: i64,
    /// Bounded zero-based offset.
    pub offset: i64,
    /// Bounded page size.
    pub limit: i64,
    /// Rows in this page.
    pub options: Vec<EvaluatedOptionRow>,
}

/// Identifies an active registered flake and one exact active revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedFlakeIdentity {
    /// Registered flake database identity.
    pub flake_id: i32,
    /// Registered flake display name.
    pub flake_name: String,
    /// Registered repository URL after credential sanitization.
    pub repo_url: String,
    /// Full immutable revision.
    pub revision: String,
}

/// Aggregates one exact module source across the observed selected inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluationModuleSummary {
    /// Evaluator-provided flake input name.
    pub source_input: Option<String>,
    /// Evaluator-provided full source revision.
    pub source_revision: Option<String>,
    /// Exact Nix module source path, when available.
    pub source_path: Option<String>,
    /// Number of definitions emitted by this source.
    pub defined_count: i64,
    /// Number of options with a winning definition from this source.
    pub won_count: i64,
    /// Server-issued navigation identity after visibility checks.
    pub tracked_flake: Option<TrackedFlakeIdentity>,
}

/// Classifies selected-versus-running configuration drift by exact store identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationDrift {
    /// Selected and running store paths are exactly equal.
    Matches,
    /// Both exact paths are known and differ.
    Differs,
    /// One or both exact paths are unavailable.
    Unavailable,
}

/// Classifies the selected configuration against the latest agent observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentFingerprintStatus {
    /// The selected and latest agent-reported store paths are equal.
    Matches,
    /// Both exact store paths are available and differ.
    Differs,
    /// Either exact store path is unavailable.
    Unavailable,
}

/// Classifies exact running-store observations during the trailing seven days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SevenDayDriftStatus {
    /// Complete coverage contains only the selected store path.
    NoObservedDrift,
    /// Complete coverage contains another exact store path.
    ObservedDrift,
    /// Observation coverage is absent or contains an excessive gap.
    InsufficientCoverage,
}

/// Returns complete selected-revision Config summary metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedEvaluationSummary {
    /// Selected snapshot lifecycle.
    pub lifecycle: SnapshotLifecycle,
    /// Completeness of the observed option inventory.
    #[serde(default)]
    pub option_inventory_state: OptionInventoryState,
    /// Bounded unreadable prefixes for a partial inventory.
    #[serde(default)]
    pub option_inventory_diagnostics: Vec<OptionInventoryDiagnostic>,
    /// True when bounding or redaction deduplication omitted diagnostic detail.
    #[serde(default)]
    pub option_inventory_diagnostics_truncated: bool,
    /// Full selected revision SHA.
    pub revision: String,
    /// Selected retained generation in generation mode.
    pub generation: Option<i32>,
    /// Safe lifecycle or integrity diagnostic.
    pub error: Option<String>,
    /// Opaque token for the exact selected artifact and comparison baseline.
    #[serde(default)]
    pub snapshot_token: Option<String>,
    /// Preceding retained generation used as the generation-mode baseline.
    #[serde(default)]
    pub baseline_generation: Option<i32>,
    /// Authoritative number of module sources in the observed inventory.
    pub module_source_total: i64,
    /// Snapshot completion timestamp.
    pub completed_at: Option<DateTime<Utc>>,
    /// End-to-end evaluator duration in milliseconds.
    pub evaluation_duration_ms: Option<i64>,
    /// Exact count of observed persisted option rows.
    pub option_total: i64,
    /// Exact selected NixOS toplevel store path.
    pub selected_store_path: Option<String>,
    /// Existing closure package count, when calculated.
    pub closure_package_count: Option<i32>,
    /// Recursive Nix closure size in bytes from a complete local measurement.
    pub closure_size_bytes: Option<i64>,
    /// Exact latest running store path.
    pub running_store_path: Option<String>,
    /// Agent-reported profile match for the latest running state.
    pub running_profile_matches: Option<bool>,
    /// Number of selected option states that differ from the same-commit mode.
    pub host_delta_count: Option<i64>,
    /// Exact selected-versus-agent store identity status.
    pub agent_fingerprint: AgentFingerprintStatus,
    /// Exact running-store drift during the trailing seven days.
    pub seven_day_drift: SevenDayDriftStatus,
    /// Exact-store-identity drift classification.
    pub drift: EvaluationDrift,
}

/// Returns one bounded page of module sources for a selected evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluationModuleSourcesPage {
    /// Selected snapshot lifecycle.
    pub lifecycle: SnapshotLifecycle,
    /// Completeness of the observed option inventory.
    #[serde(default)]
    pub option_inventory_state: OptionInventoryState,
    /// Bounded unreadable prefixes for a partial inventory.
    #[serde(default)]
    pub option_inventory_diagnostics: Vec<OptionInventoryDiagnostic>,
    /// True when bounding or redaction deduplication omitted diagnostic detail.
    #[serde(default)]
    pub option_inventory_diagnostics_truncated: bool,
    /// Full selected revision SHA.
    pub revision: String,
    /// Selected retained generation in generation mode.
    pub generation: Option<i32>,
    /// Safe lifecycle or integrity diagnostic.
    pub error: Option<String>,
    /// Opaque persisted snapshot token that binds continuation pages.
    pub snapshot_token: Option<String>,
    /// Authoritative number of sources in the observed inventory.
    pub total: i64,
    /// Applied zero-based offset.
    pub offset: i64,
    /// Applied bounded page size.
    pub limit: i64,
    /// Sources in deterministic server order.
    pub sources: Vec<EvaluationModuleSummary>,
}

/// Adds baseline comparison data to one evaluated option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedOptionRow {
    /// Selected revision value and provenance, or no value when removed.
    pub option: Option<EvaluatedOption>,
    /// Baseline value when the option existed there.
    pub before: Option<EvaluatedOption>,
    /// Whether selected and baseline payloads differ.
    pub changed: Option<bool>,
    /// Type-aware change summary when a comparison is available.
    pub diff: Option<TypedOptionDiff>,
}

/// Classifies an option comparison without treating removal as missing data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionChangeKind {
    /// The option exists only in the selected snapshot.
    Added,
    /// The option exists only in the baseline snapshot.
    Removed,
    /// The option exists in both snapshots with different typed content.
    Modified,
    /// The option content is unchanged.
    Unchanged,
}

/// Describes typed additions and removals for an option comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypedOptionDiff {
    /// Option-level change classification.
    pub kind: OptionChangeKind,
    /// Safe value kind used for presentation.
    pub value_kind: String,
    /// Added values, package identities, elements, or attributes.
    pub added: Vec<Value>,
    /// Removed values, package identities, elements, or attributes.
    pub removed: Vec<Value>,
}

/// Represents an evaluated option without fabricating unsupported data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SafeOptionValue {
    /// A JSON scalar.
    Scalar(Value),
    /// Package identity and output metadata.
    Package(SafePackageValue),
    /// A bounded list of tagged values.
    List(Vec<SafeOptionValue>),
    /// A bounded attribute set.
    AttributeSet(serde_json::Map<String, Value>),
    /// A bounded submodule value.
    Submodule(serde_json::Map<String, Value>),
    /// A function or another value that cannot be serialized safely.
    Opaque { type_name: String },
    /// Evaluation did not produce a value.
    Failed(SafeEvaluationError),
}

/// Describes a package without depending on a live store path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafePackageValue {
    /// Package display name.
    pub name: Option<String>,
    /// Package pname.
    pub pname: Option<String>,
    /// Package version.
    pub version: Option<String>,
    /// Evaluated output path.
    pub output_path: Option<String>,
}

/// Describes a failed or deliberately unsupported evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafeEvaluationError {
    /// Stable machine-readable failure category.
    pub code: String,
    /// Redacted diagnostic suitable for display.
    pub message: String,
}

/// Identifies one option definition and its source provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionDefinitionProvenance {
    /// Source path reported by the Nix module system, when available.
    pub source_path: Option<String>,
    /// Source input when tracked metadata resolved it.
    pub source_input: Option<String>,
    /// Full source revision when resolved.
    pub source_revision: Option<String>,
    /// Safe definition value.
    pub value: Option<Value>,
    /// Whether evaluator metadata identifies this definition as winning.
    pub winning: bool,
    /// Module-system priority when available.
    #[serde(default)]
    pub priority: Option<i64>,
    /// Stable evaluator-provided definition status.
    #[serde(default)]
    pub status: Option<String>,
    /// Safe explanation of why this definition won or lost.
    #[serde(default)]
    pub winner_note: Option<String>,
    /// Server-issued navigation identity after visibility checks.
    #[serde(default)]
    pub tracked_flake: Option<TrackedFlakeIdentity>,
}

/// Contains the safe representation of one NixOS option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedOption {
    /// Full option path.
    pub path: String,
    /// Declared NixOS option type, when metadata supplied it.
    pub declared_type: Option<String>,
    /// Safe metadata evaluation failure, distinct from a missing declared type.
    #[serde(default)]
    pub metadata_error: Option<SafeEvaluationError>,
    /// Tagged evaluated value or explicit failure.
    pub value: SafeOptionValue,
    /// Complete provenance emitted by the evaluator.
    pub definitions: Vec<OptionDefinitionProvenance>,
    /// Whether provenance proves that lower-priority definitions exist.
    /// `None` means definition provenance was unavailable.
    pub overridden: Option<bool>,
}

/// Reports the result of an explicit targeted Config Inspector action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueConfigInspectionResponse {
    /// Full requested revision SHA.
    pub revision: String,
    /// Exact effective NixOS configuration name.
    pub configuration_name: String,
    /// Lifecycle after the idempotent action.
    pub lifecycle: SnapshotLifecycle,
    /// Whether this request inserted a queued inspection job.
    pub queued: bool,
}

/// Selects one bounded, non-authoritative Config Explorer observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigObservationKind {
    /// Lists immediate children at the option-tree root.
    Root,
    /// Lists immediate children below an exact structured prefix.
    Prefix,
    /// Reads safe value and basic metadata for one exact option.
    Option,
    /// Reads bounded definition provenance for one exact option.
    Provenance,
    /// Lists bounded identities with surviving non-default assignments.
    ConfiguredIndex,
}

/// Requests one exact Config Explorer operation without accepting Nix source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateConfigObservationRequest {
    /// Closed observation operation.
    pub kind: ConfigObservationKind,
    /// Exact option path components. Dotted text is not an identity.
    pub path_components: Vec<String>,
    /// Zero-based immediate-child offset. Non-tree operations require zero.
    #[serde(default)]
    pub child_offset: u32,
    /// True for a bounded automatic preview started without an explicit
    /// click. The server accepts this only for [`ConfigObservationKind::Option`]
    /// and applies a short execution budget instead of the explicit deadline.
    #[serde(default)]
    pub automatic: bool,
}

/// Describes the durable lifecycle of one scoped observation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigObservationLifecycle {
    /// The request is queued for a worker pass.
    Queued,
    /// The request is waiting for evaluator capacity.
    WaitingForCapacity,
    /// The evaluator is inspecting the requested scope.
    Running,
    /// An immutable observation is available.
    Succeeded,
    /// The bounded observation failed.
    Failed,
}

/// Reports one exact scoped request without evaluator internals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigObservationRequestResponse {
    /// Durable request identity.
    pub request_id: Uuid,
    /// Full immutable commit SHA.
    pub revision: String,
    /// Effective NixOS configuration name.
    pub configuration_name: String,
    /// Exact requested operation.
    pub kind: ConfigObservationKind,
    /// Exact requested path components.
    pub path_components: Vec<String>,
    /// Zero-based immediate-child offset included in the request identity.
    #[serde(default)]
    pub child_offset: u32,
    /// Current durable lifecycle.
    pub lifecycle: ConfigObservationLifecycle,
    /// Immutable observation identity after success.
    pub observation_id: Option<Uuid>,
    /// Bounded safe failure message after failure.
    pub error: Option<String>,
    /// Number of executions that acquired capacity.
    pub attempts: i32,
    /// Last running heartbeat, if the request is running.
    pub heartbeat_at: Option<DateTime<Utc>>,
    /// Whether the POST reused an active request or cached observation.
    #[serde(default)]
    pub reused: bool,
}

/// Classifies one immediate Config Explorer child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigObservationChildKind {
    /// The child is an exact option.
    Option,
    /// The child is an expandable prefix.
    Prefix,
    /// The child is unreadable and has no inferred descendants.
    Unavailable,
}

/// Identifies one immediate child by its exact structured path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigObservationChild {
    /// Exact child path components.
    pub path_components: Vec<String>,
    /// Stable content key supplied by the server.
    pub key: String,
    /// Child behavior observed by the server.
    pub kind: ConfigObservationChildKind,
}

/// Identifies one configured option without loading its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfiguredOptionIdentity {
    /// Exact option path components.
    pub path_components: Vec<String>,
    /// Stable content key supplied by the server.
    pub key: String,
}

/// Describes one bounded traversal diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigObservationDiagnostic {
    /// Exact affected path components.
    pub path_components: Vec<String>,
    /// Stable diagnostic category.
    pub code: String,
    /// Bounded safe diagnostic.
    pub message: String,
}

/// Describes one bounded configured-option classifier diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigClassifierDiagnostic {
    /// Stable content key for the affected option.
    pub key: String,
    /// Stable diagnostic category.
    pub code: String,
    /// Bounded safe diagnostic.
    pub message: String,
}

/// Describes one definition without claiming complete provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigObservationDefinition {
    /// Source path reported by the module system, when available.
    pub source_path: Option<String>,
    /// Module-system priority, when available.
    pub priority: Option<i64>,
}

/// Contains one typed, bounded Config Explorer payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigObservationPayload {
    /// Contains immediate children at the root.
    Root {
        /// Exact empty root path.
        path_components: Vec<String>,
        /// Applied zero-based child offset.
        child_offset: u32,
        /// Bounded immediate children.
        children: Vec<ConfigObservationChild>,
        /// Whether additional children were omitted.
        children_truncated: bool,
        /// Total immediate children before bounding.
        total_children: u64,
    },
    /// Contains immediate children below one exact prefix.
    Prefix {
        /// Exact requested prefix components.
        path_components: Vec<String>,
        /// Applied zero-based child offset.
        child_offset: u32,
        /// Bounded immediate children.
        children: Vec<ConfigObservationChild>,
        /// Whether additional children were omitted.
        children_truncated: bool,
        /// Total immediate children before bounding.
        total_children: u64,
    },
    /// Contains safe basic detail for one exact option.
    Option {
        /// Exact option path components.
        path_components: Vec<String>,
        /// Stable content key supplied by the server.
        key: String,
        /// Declared NixOS option type, when available.
        declared_type: Option<String>,
        /// Whether the module system reports the option as defined.
        is_defined: bool,
        /// Highest surviving module priority, when available.
        highest_prio: Option<i64>,
        /// Existing safe encoded-value contract.
        value: SafeOptionValue,
    },
    /// Contains separately requested bounded provenance.
    Provenance {
        /// Exact option path components.
        path_components: Vec<String>,
        /// Stable content key supplied by the server.
        key: String,
        /// Bounded definitions in server order.
        definitions: Vec<ConfigObservationDefinition>,
        /// Whether additional definitions were omitted.
        definitions_truncated: bool,
        /// Total definitions before bounding.
        total_definitions: u64,
    },
    /// Contains the independent bounded configured-options index.
    ConfiguredIndex {
        /// Exact empty index path.
        path_components: Vec<String>,
        /// Total option identities traversed.
        total_traversed: u64,
        /// Bounded traversal diagnostics.
        diagnostics: Vec<ConfigObservationDiagnostic>,
        /// Whether traversal diagnostics were omitted.
        diagnostics_truncated: bool,
        /// Bounded configured identities.
        configured: Vec<ConfiguredOptionIdentity>,
        /// Total configured identities before bounding.
        total_configured: u64,
        /// Whether configured identities were omitted.
        configured_truncated: bool,
        /// Bounded classifier diagnostics.
        classifier_diagnostics: Vec<ConfigClassifierDiagnostic>,
        /// Whether classifier diagnostics were omitted.
        classifier_diagnostics_truncated: bool,
    },
}

/// Returns one immutable, typed Config Explorer observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigObservationResponse {
    /// Immutable observation identity.
    pub observation_id: Uuid,
    /// Full immutable commit SHA.
    pub revision: String,
    /// Effective NixOS configuration name.
    pub configuration_name: String,
    /// Observation schema version.
    pub schema_version: i32,
    /// Exact operation that produced the payload.
    pub kind: ConfigObservationKind,
    /// Exact structured path components.
    pub path_components: Vec<String>,
    /// Applied immediate-child offset included in the observation identity.
    #[serde(default)]
    pub child_offset: u32,
    /// Typed redacted observation payload.
    pub payload: ConfigObservationPayload,
    /// Observation creation time.
    pub created_at: DateTime<Utc>,
}

/// Classifies a declared-to-managed flake system relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciledFlakeSystemState {
    /// The selected revision declares a managed configuration.
    Managed,
    /// The selected revision declares an unmanaged configuration.
    DeclaredUnmanaged,
    /// A managed system is absent from the selected revision.
    ManagedUndeclared,
}

/// Represents one system in authoritative flake reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciledFlakeSystem {
    /// Registered deployment authority; absent for unregistered declarations or
    /// older servers. Reconciliation state is not management authority.
    #[serde(default)]
    pub management_mode: Option<ManagementMode>,
    /// Declared or managed configuration name.
    pub configuration_name: String,
    /// Managed Crystal Forge system.
    pub system_id: Option<Uuid>,
    /// Managed hostname.
    pub hostname: Option<String>,
    /// Visible managed environment name.
    pub environment_name: Option<String>,
    /// Visible managed environment color.
    pub environment_color: Option<String>,
    /// Reconciled relationship state.
    pub state: ReconciledFlakeSystemState,
    /// Full deployed revision when it differs from the selected revision.
    pub deployed_revision: Option<String>,
    /// Whether multiple managed hosts collapse onto this output name.
    pub output_collapsed: bool,
}

/// Describes bounded top-level flake output collection paging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeOutputPagination {
    /// Applied zero-based offset.
    pub offset: usize,
    /// Applied per-collection limit.
    pub limit: usize,
    /// Number of visible reconciliation rows for the active systems filter.
    #[serde(default)]
    pub system_total: i64,
    /// Whether another reconciliation row exists after this page.
    #[serde(default)]
    pub systems_has_more: bool,
}

/// Describes one resolved input revision change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeInputRevisionBump {
    /// Stable lock node identity.
    pub node: String,
    /// Previous full locked revision.
    pub before: Option<String>,
    /// Selected full locked revision.
    pub after: Option<String>,
}

/// Summarizes selected flake outputs against the Git first parent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeOutputDelta {
    /// Exact added-system count before the bounded sample was truncated.
    pub systems_added_total: usize,
    /// Exact removed-system count before the bounded sample was truncated.
    pub systems_removed_total: usize,
    /// Exact added-module count before the bounded sample was truncated.
    pub modules_added_total: usize,
    /// Exact removed-module count before the bounded sample was truncated.
    pub modules_removed_total: usize,
    /// Exact added-input count before the bounded sample was truncated.
    pub inputs_added_total: usize,
    /// Exact removed-input count before the bounded sample was truncated.
    pub inputs_removed_total: usize,
    /// Exact input-revision-change count before the bounded sample was truncated.
    pub input_revision_bumps_total: usize,
    /// Declared systems added at the selected revision.
    pub systems_added: Vec<String>,
    /// Declared systems removed at the selected revision.
    pub systems_removed: Vec<String>,
    /// Exported modules added at the selected revision.
    pub modules_added: Vec<String>,
    /// Exported modules removed at the selected revision.
    pub modules_removed: Vec<String>,
    /// Lock nodes added at the selected revision.
    pub inputs_added: Vec<String>,
    /// Lock nodes removed at the selected revision.
    pub inputs_removed: Vec<String>,
    /// Lock inputs whose resolved revision changed.
    pub input_revision_bumps: Vec<FlakeInputRevisionBump>,
}

/// One safe option declaration exported by a flake module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeModuleDeclaration {
    /// Declared option path.
    pub path: String,
    /// Declared Nix option type.
    pub declared_type: String,
    /// Whether a safe default is present.
    pub has_default: bool,
    /// Safe default value when present.
    pub default: Option<Value>,
    /// Complete declaration source paths.
    pub source_paths: Vec<String>,
}

/// One exported `nixosModules` output and its cached analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeOutputModule {
    /// Exported module name.
    pub name: String,
    /// Module description when emitted.
    pub description: Option<String>,
    /// Flake input that owns the exported module attribute.
    pub source_input: Option<String>,
    /// Full source revision when available.
    pub source_revision: Option<String>,
    /// Source path relative to the owning input root.
    pub source_path: Option<String>,
    /// Bounded declaration details.
    pub declarations: Vec<FlakeModuleDeclaration>,
    /// Whether `declarations` contains the authoritative complete declaration set.
    #[serde(default)]
    pub declarations_complete: bool,
    /// Managed configurations that consume the module.
    pub consumers: Vec<String>,
    /// Authoritative declaration count.
    pub declaration_count: i64,
    /// Authoritative consumer count.
    pub consumer_count: i64,
    /// Safe module-analysis diagnostic.
    pub error: Option<String>,
}

/// Returns one stable page of declarations for an exported module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeModuleDeclarationsPage {
    /// Selected flake-output snapshot lifecycle.
    pub lifecycle: SnapshotLifecycle,
    /// Full selected revision SHA.
    pub revision: String,
    /// Exact exported module name.
    pub module_name: String,
    /// Safe lifecycle or integrity diagnostic.
    pub error: Option<String>,
    /// Content digest that binds all continuation pages to one snapshot.
    pub snapshot_token: Option<String>,
    /// Authoritative declaration count.
    pub total: i64,
    /// Applied zero-based offset.
    pub offset: usize,
    /// Applied page limit, at most 100.
    pub limit: usize,
    /// Declarations in deterministic stable order.
    pub declarations: Vec<FlakeModuleDeclaration>,
}

/// One resolved flake lock input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeOutputInput {
    /// Stable lock node identity.
    pub node: String,
    /// Root input names that resolve to this node.
    pub names: Vec<String>,
    /// Whether the root references this node directly.
    pub direct: bool,
    /// Whether this node is reachable only transitively.
    pub transitive: bool,
    /// Raw follows paths for root aliases.
    pub follows: Vec<Value>,
    /// Original lock metadata after server redaction.
    pub original: Value,
    /// Locked metadata after server redaction.
    pub locked: Value,
    /// Lock source type.
    pub source_type: String,
    /// Safe source URL when emitted.
    pub source: Option<String>,
    /// Full locked revision when emitted.
    pub locked_revision: Option<String>,
    /// Source update timestamp.
    pub last_modified: Option<i64>,
    /// Whether the input uses an indirect channel reference.
    pub channel: bool,
    /// Whether the lock source is revision-tracked.
    pub tracked: bool,
    /// Number of immediate children for a direct root input.
    pub direct_descendant_count: Option<i64>,
    /// Number of unique transitive descendants for a direct root input.
    pub transitive_descendant_count: Option<i64>,
}

/// Reports whether exported-module evaluation metadata was available.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeModuleEvaluation {
    /// Whether a nixpkgs library was available for module evaluation.
    pub available: bool,
    /// Library source used for evaluation.
    pub source: Option<String>,
    /// Safe diagnostic when evaluation was unavailable.
    pub error: Option<String>,
}

/// Typed configuration-independent flake output payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeOutputPayload {
    /// Declared `nixosConfigurations` names.
    pub declared_systems: Vec<String>,
    /// Exported module analysis.
    pub exported_modules: Vec<FlakeOutputModule>,
    /// Resolved lock inputs.
    pub inputs: Vec<FlakeOutputInput>,
    /// Authoritative direct input count.
    pub direct_input_count: i64,
    /// Authoritative resolved input count.
    pub resolved_input_count: i64,
    /// Safe lock-read diagnostic.
    pub lock_error: Option<String>,
    /// Exported-module evaluation state.
    pub module_evaluation: FlakeModuleEvaluation,
    /// Distinct full nixpkgs revisions in the lock graph.
    #[serde(rename = "nixpkgsRevisions")]
    pub nixpkgs_revisions: Vec<String>,
    /// Whether multiple nixpkgs revisions are resolved.
    pub multiple_nixpkgs_revisions: bool,
}

/// Returns cached revision-scoped flake outputs and reconciliation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeOutputSnapshotResponse {
    /// Declared-name page independent of modules/inputs; None means unavailable.
    #[serde(default)]
    pub declared_system_names: Option<Vec<String>>,
    /// Snapshot lifecycle.
    pub lifecycle: SnapshotLifecycle,
    /// Full selected revision SHA.
    pub revision: String,
    /// Full Git first-parent revision when known.
    pub first_parent_revision: Option<String>,
    /// Whether Git authoritatively resolved parent data.
    pub first_parent_resolved: bool,
    /// Whether the first-parent output snapshot is available.
    pub comparison_available: bool,
    /// Safe failure diagnostic.
    pub error: Option<String>,
    /// Digest that binds continuation pages to the selected snapshot version.
    pub snapshot_token: Option<String>,
    /// Selected-revision output payload.
    pub outputs: Option<FlakeOutputPayload>,
    /// First-parent output payload when available.
    pub previous_outputs: Option<FlakeOutputPayload>,
    /// Typed first-parent delta when comparison is available.
    pub delta: Option<FlakeOutputDelta>,
    /// Authoritative system reconciliation.
    pub systems: Vec<ReconciledFlakeSystem>,
    /// Number of managed systems for the flake.
    pub managed_system_count: i64,
    /// Number of declared configurations at the revision.
    pub declared_system_count: i64,
    /// Number of declared configurations in the usable Git first parent.
    pub previous_declared_system_count: Option<i64>,
    /// Revision-global visible declared-but-unmanaged count.
    pub declared_unmanaged_count: i64,
    /// Revision-global visible managed-but-undeclared count.
    pub managed_undeclared_count: i64,
    /// Revision-global count of visible managed rows sharing an output name.
    #[serde(default)]
    pub output_collapsed_count: i64,
    /// Revision-global count of visible systems pinned away from this revision.
    #[serde(default)]
    pub pinned_revision_count: i64,
    /// Revision-global count of direct inputs older than 90 days.
    #[serde(default)]
    pub stale_direct_input_count: i64,
    /// Number of exported modules at the revision before pagination.
    pub exported_module_count: i64,
    /// Applied collection pagination.
    pub pagination: FlakeOutputPagination,
}

/// Selects one flake-system reconciliation subset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakeSystemFilter {
    /// Returns every visible reconciliation row.
    #[default]
    All,
    /// Returns declarations without a visible managed system.
    DeclaredUnmanaged,
    /// Returns visible managed systems absent from the revision.
    ManagedUndeclared,
}

impl FlakeSystemFilter {
    /// Returns the server query representation.
    pub const fn as_query_value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::DeclaredUnmanaged => "declared_unmanaged",
            Self::ManagedUndeclared => "managed_undeclared",
        }
    }
}

fn default_sync_status() -> String {
    "unknown".to_string()
}

/// Navigation badge aggregate returned by GET /api/v1/navigation/badges.
/// Polled by the sidebar every 30 seconds. Counts are computed server-side
/// relative to the requesting user's last acknowledgment of each category
/// (persisted, survives refresh/re-login) — not raw totals. See
/// `alerts::acknowledge` for how the frontend records acknowledgment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NavigationBadges {
    /// Server-side `NOW()` captured when this response was computed. Must be
    /// echoed back as `observed_at` in POST /navigation/acknowledge so the
    /// server anchors `last_seen_at` to exactly the data the user saw, not to
    /// the (later) POST receive time.
    #[serde(default)]
    pub observed_at: Option<String>,
    #[serde(default)]
    pub systems_attention: i64,
    #[serde(default)]
    pub systems_total: i64,
    /// MD5 of the sorted alerting system IDs. Echo back in acknowledge body.
    #[serde(default)]
    pub systems_fingerprint: Option<String>,
    #[serde(default)]
    pub flakes_errored: i64,
    #[serde(default)]
    pub flakes_total: i64,
    #[serde(default)]
    pub environments_attention: i64,
    #[serde(default)]
    pub environments_total: i64,
    /// MD5 of the sorted alerting environment IDs. Echo back in acknowledge body.
    #[serde(default)]
    pub environments_fingerprint: Option<String>,
    #[serde(default)]
    pub builds_failed_new: i64,
    #[serde(default)]
    pub evals_failed_new: i64,
    #[serde(default)]
    pub cves_critical_new: i64,
    /// Server canonical occurrence IDs the user can dismiss per category.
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeCredentialSummary {
    pub flake_id: i32,
    pub auth_type: String,
    pub username: Option<String>,
    pub ssh_username: Option<String>,
    pub has_secret: bool,
}

/// Request payload for creating a flake.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateFlakeRequest {
    pub name: String,
    pub repo_url: String,
    pub branch: Option<String>,
    pub build_scope: Option<String>,
    /// Credential type saved after this request; the server checks it
    /// against `repo_url` (TASK-559).
    #[serde(default)]
    pub credential_auth_type: Option<String>,
}

/// Request payload for updating a flake.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateFlakeRequest {
    pub name: String,
    pub repo_url: String,
    pub branch: Option<String>,
    pub build_scope: Option<String>,
    /// Credential type saved after this request; the server checks it
    /// against `repo_url` (TASK-559).
    #[serde(default)]
    pub credential_auth_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateFlakeCredentialRequest {
    pub auth_type: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateFlakeCredentialRequest {
    pub auth_type: Option<String>,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestFlakeCredentialRequest {
    pub repo_url: Option<String>,
    pub branch: Option<String>,
    pub auth_type: String,
    pub username: Option<String>,
    pub secret: Option<String>,
    pub ssh_username: Option<String>,
    pub use_stored_secret_if_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestFlakeCredentialResponse {
    pub ok: bool,
    pub message: String,
    pub branch: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Environment DTOs — GET /api/v1/environments, GET /api/v1/environments/:id
// ─────────────────────────────────────────────────────────────────────────────

/// Per-environment system health + risk rollup returned by the environments API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EnvironmentRollup {
    pub active_system_count: i64,
    pub healthy: i64,
    pub warning: i64,
    pub critical: i64,
    pub offline: i64,
    pub cve_critical_high: i64,
    pub flakes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentCacheSummary {
    pub name: String,
    pub url: String,
    pub cache_type: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentComplianceSummary {
    pub id: Uuid,
    pub name: String,
    pub framework: String,
}

/// Lightweight environment summary returned by the environments API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentSummary {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    pub is_active: bool,
    /// Number of systems assigned to this environment.
    pub system_count: i64,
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
    #[serde(default)]
    pub compliance_assignments: Vec<AssignmentResponse>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentWithPolicies {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub color_hex: String,
    pub is_active: bool,
    pub system_count: i64,
    pub required_policy_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentPolicyMapEntry {
    pub environment_id: Uuid,
    pub required_policy_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceBundleSummary {
    pub id: Uuid,
    pub name: String,
    pub framework: String,
    pub version: String,
    pub description: Option<String>,
    pub layer: String,
    pub owner: String,
    pub last_review: Option<DateTime<Utc>>,
    pub policy_ids: Vec<Uuid>,
    pub required_envs: Vec<ComplianceEnvironmentRef>,
    pub control_count: i64,
    pub environment_count: i64,
    /// Active versioned bundle assignments across environment and system scopes.
    #[serde(default)]
    pub active_assignment_count: i64,
    #[serde(default)]
    pub current_draft_version_id: Option<Uuid>,
    #[serde(default)]
    pub current_published_version_id: Option<Uuid>,
    #[serde(default)]
    pub current_draft_version: Option<String>,
    #[serde(default)]
    pub current_published_version: Option<String>,
    #[serde(default)]
    pub versions: Vec<ComplianceBundleVersionSummary>,
    #[serde(default)]
    pub policy_count: i64,
    #[serde(default)]
    pub requirement_count: i64,
    #[serde(default)]
    pub applicable_system_count: i64,
    #[serde(default)]
    pub aggregate_score: Option<i64>,
}

/// A server-backed arrangement of Security-domain policy controls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceGroupingScheme {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub groups: Vec<ComplianceGroupingSchemeGroup>,
}

/// One named group in a custom grouping scheme. Policy IDs are lineages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceGroupingSchemeGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub pinned_policy_ids: Vec<Uuid>,
    #[serde(default)]
    pub excluded_policy_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceGroupingSchemeRequest {
    pub name: String,
    pub description: Option<String>,
    pub groups: Vec<ComplianceGroupingSchemeGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceBundleVersionSummary {
    pub id: Uuid,
    pub bundle_id: Uuid,
    pub version: String,
    pub publication_state: String,
    #[serde(default)]
    pub trust_state: String,
    pub semantic_digest: String,
    pub created_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
    pub derived_from_version_id: Option<Uuid>,
    pub control_count: i64,
    #[serde(default)]
    pub is_current_published: bool,
    #[serde(default)]
    pub is_current_draft: bool,
    /// Reports that an owner access token created this version through MCP.
    /// Absent in responses from servers before migration 0345.
    #[serde(default)]
    pub created_via_agent: bool,
    /// Token name recorded when the version was created through MCP; `None`
    /// when the server recorded no name.
    #[serde(default)]
    pub created_access_token_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceEnvironmentRef {
    pub id: Uuid,
    pub name: String,
    pub color_hex: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceBundleSystemsResponse {
    pub bundle_id: Uuid,
    #[serde(default)]
    pub bundle_version_id: Option<Uuid>,
    pub systems: Vec<ComplianceSystemRollup>,
    pub totals: ComplianceRollupTotals,
}

/// Response for GET /api/v1/systems/:system_id/compliance
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemComplianceBundlesResponse {
    pub system_id: Uuid,
    pub bundles: Vec<SystemComplianceBundle>,
}

/// Gives one bundle lineage and the server-resolved assignment for this system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemComplianceBundle {
    /// Contains catalog metadata, not the selected assignment revision.
    pub bundle: ComplianceBundleSummary,
    /// Contains this system's effective policy outcomes.
    pub rollup: ComplianceSystemRollup,
    /// Identifies the selected immutable assignment's bundle version, when supplied.
    #[serde(default)]
    pub assigned_bundle_version_id: Option<Uuid>,
    /// Gives the selected assignment's enforce or report-only mode, when supplied.
    #[serde(default)]
    pub assignment_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ComplianceRollupTotals {
    pub system_count: i64,
    pub fully_compliant_count: i64,
    pub pass: i64,
    pub warn: i64,
    pub fail: i64,
    pub waiver: i64,
    pub total_controls: i64,
    #[serde(default)]
    pub evaluated_controls: i64,
    #[serde(default)]
    pub not_checked: i64,
    #[serde(default)]
    pub not_applicable: i64,
    #[serde(default)]
    pub error: i64,
    pub overall_score: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceSystemRollup {
    pub system_id: Uuid,
    pub hostname: String,
    pub environment: Option<String>,
    pub applies: bool,
    pub total: i64,
    #[serde(default)]
    pub evaluated_total: i64,
    pub pass: i64,
    pub warn: i64,
    pub fail: i64,
    pub waiver: i64,
    #[serde(default)]
    pub not_checked: i64,
    #[serde(default)]
    pub not_applicable: i64,
    #[serde(default)]
    pub error: i64,
    #[serde(default)]
    pub report_only: i64,
    pub score: i64,
    #[serde(default)]
    pub resolution_state: Option<String>,
    #[serde(default)]
    pub assignment_status: Option<String>,
    #[serde(default)]
    pub assignment_reason: Option<String>,
    #[serde(default)]
    pub assignment_approved_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceControlStatus {
    Pass,
    Warn,
    Fail,
    Waiver,
    NotChecked,
    NotApplicable,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceEvidenceResponse {
    pub bundle_id: Uuid,
    #[serde(default)]
    pub bundle_version_id: Option<Uuid>,
    /// Framework from the exact bundle version used to produce this evidence.
    #[serde(default)]
    pub framework: Option<String>,
    pub system_id: Uuid,
    pub hostname: String,
    pub controls: Vec<ComplianceControlEvidence>,
    #[serde(default)]
    pub resolution_state: Option<String>,
}

/// Describes one normalized requirement mapping attached to compliance evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComplianceRequirementIdentity {
    /// Identifies the immutable requirement version.
    pub requirement_version_id: Uuid,
    /// Contains the framework-published requirement or control identifier.
    pub external_id: String,
    /// Contains the optional human-readable requirement title.
    pub title: Option<String>,
    /// Identifies the authoritative framework lineage.
    pub framework_id: Uuid,
    /// Contains the human-readable framework name.
    pub framework_name: String,
    /// Identifies the immutable framework release.
    pub framework_version_id: Uuid,
    /// Contains the human-readable framework release version.
    pub framework_version: String,
    /// Contains the optional human-readable framework release title.
    pub framework_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceControlEvidence {
    pub policy_id: Uuid,
    pub policy_name: String,
    pub status: ComplianceControlStatus,
    pub severity: String,
    pub summary: String,
    pub evidence_items: Vec<ComplianceEvidenceItem>,
    pub framework_mapping: String,
    /// Contains normalized mapping identity when supplied by the server.
    #[serde(default)]
    pub requirements: Vec<ComplianceRequirementIdentity>,
    /// Contains the authoritative composite assessment when one was recorded.
    #[serde(default)]
    pub composite_result: Option<CompositeAssessmentResult>,
    /// Identifies the stable server finding used for remediation actions.
    #[serde(default)]
    pub finding_id: Option<Uuid>,
    /// Binds a legacy finding to the exact authoritative observation.
    #[serde(default)]
    pub finding_observation: Option<FindingObservationReference>,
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

/// Identifies the authoritative evidence source behind a stable finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingObservationSource {
    /// Uses a deployed derivation's persisted Nix policy result.
    NixPolicyResult,
    /// Uses a completed CVE scan for the deployed derivation.
    CveScan,
}

/// References one exact observation that the server can recompute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingObservationReference {
    /// Selects the authoritative evidence resolver.
    pub source: FindingObservationSource,
    /// Identifies the source derivation or scan.
    pub source_id: String,
    /// Identifies the effective immutable policy version.
    pub policy_version_id: Uuid,
    /// Binds the source values and effective policy semantics.
    pub token: String,
}

/// Describes the server-computed result of one composite policy assessment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositeAssessmentResult {
    /// Identifies the persisted assessment when the server stored one.
    #[serde(default)]
    pub assessment_id: Option<Uuid>,
    /// Identifies the evaluation attempt that produced the assessment.
    #[serde(default)]
    pub evaluation_attempt_id: Option<Uuid>,
    /// Identifies the immutable policy semantics used for evaluation.
    pub policy_version_id: Uuid,
    /// Identifies the evaluated derivation when the assessment targeted one.
    #[serde(default)]
    pub target_store_path: Option<String>,
    /// Contains the digest of the effective policy set.
    #[serde(default)]
    pub effective_set_digest: Option<String>,
    /// Contains the digest of the effective policy configuration.
    #[serde(default)]
    pub effective_config_digest: Option<String>,
    /// Contains the server-derived aggregate assessment status.
    pub overall_status: String,
    /// Contains the ordered results for each evaluated policy rule.
    pub rule_results: Vec<CompositeAssessmentRuleResult>,
}

/// Describes one server-evaluated rule in a composite assessment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositeAssessmentRuleResult {
    /// Identifies the rule within its immutable policy version.
    pub rule_id: Uuid,
    /// Contains the rule evaluator kind.
    pub kind: String,
    /// Contains the evaluation phase in which the rule ran.
    pub phase: String,
    /// Contains the server-derived rule status.
    pub status: String,
    /// Contains the human-readable evaluation explanation.
    pub detail: String,
    /// Contains evaluator-specific evidence without changing its JSON shape.
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceEvidenceItem {
    pub kind: String,
    pub label: String,
    pub body: String,
    pub artifact: Option<ComplianceEvidenceArtifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceEvidenceArtifact {
    pub artifact_type: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateComplianceBundleRequest {
    pub name: String,
    pub framework: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub layer: Option<String>,
    pub required_envs: Vec<Uuid>,
    pub policy_ids: Vec<Uuid>,
    #[serde(default)]
    pub requirement_version_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateComplianceBundleRequest {
    pub name: String,
    pub framework: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub required_envs: Vec<Uuid>,
    pub policy_ids: Vec<Uuid>,
    #[serde(default)]
    pub requirement_version_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEnvironmentPoliciesRequest {
    pub required_policy_ids: Vec<uuid::Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentPolicySummary {
    pub id: Uuid,
    #[serde(default)]
    pub version_id: Option<Uuid>,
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
}

/// Search metadata for one NixOS option. The server derives these fields from
/// the pinned NixOS module option set; `value_type` controls the policy value
/// editor while unknown types deliberately fall back to a semantic string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NixosOptionValueType {
    /// Uses a boolean editor and JSON boolean value.
    Boolean,
    /// Uses the server-supplied set of allowed values.
    Enum,
    /// Uses a signed integer editor and JSON number value.
    Integer,
    /// Uses a single-line semantic string value.
    String,
    /// Uses a multiline semantic string value.
    Lines,
    /// Preserves an unrecognized type as a semantic string.
    Unknown,
}

impl NixosOptionValueType {
    /// Returns the stable editor type name used by policy authoring state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Enum => "enum",
            Self::Integer => "integer",
            Self::String => "string",
            Self::Lines => "lines",
            Self::Unknown => "unknown",
        }
    }
}

/// Describes one option from the server's pinned NixOS metadata index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NixosOptionMetadata {
    /// Contains the canonical NixOS option path.
    pub path: String,
    /// Selects the value editor without overriding target evaluation semantics.
    pub value_type: NixosOptionValueType,
    /// Contains allowed enum values when the option has a closed value set.
    #[serde(default)]
    pub enum_values: Vec<serde_json::Value>,
    /// Contains the option documentation supplied by the metadata index.
    #[serde(default)]
    pub description: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Deployment Policies CRUD DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Full deployment policy record with timestamps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentPolicyRecord {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub config: serde_json::Value,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Exact draft version shown by the policy-management API, when available.
    #[serde(default)]
    pub current_version_id: Option<Uuid>,
    #[serde(default)]
    pub versions: Vec<DeploymentPolicyVersionSummary>,
    /// Number of trusted/eligible policy_requirement_mappings for this policy version
    #[serde(default)]
    pub mapped_requirement_count: i64,
    /// Number of distinct bundle lineages using this policy version
    #[serde(default)]
    pub bundle_usage_count: i64,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub policy_type: String,
    #[serde(default)]
    pub config: serde_json::Value,
    #[serde(default)]
    pub enabled: bool,
    /// SRG IDs for this exact revision (from compliance_metadata).
    #[serde(default)]
    pub srg_ids: Vec<String>,
    /// CCI IDs for this exact revision (from compliance_metadata).
    #[serde(default)]
    pub cci_ids: Vec<String>,
    /// Policy category: "deployment", "pipeline", "rollout", "security"
    #[serde(default)]
    pub category: Option<String>,
    /// Framework string, e.g. "DISA STIG", "NIST 800-53", "CMMC 2.0", "CIS Benchmark", or custom
    #[serde(default)]
    pub framework: Option<String>,
    /// Severity: "hard", "medium", "low" — None means unrated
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
    /// Reports that an owner access token created this version through MCP.
    /// Absent in responses from servers before migration 0344.
    #[serde(default)]
    pub created_via_agent: bool,
    /// Token name recorded when the version was created through MCP; `None`
    /// when the server recorded no name.
    #[serde(default)]
    pub created_access_token_name: Option<String>,
    /// Evidence collection specifications for ATO audits
    #[serde(default)]
    pub evidence_specs: Vec<EvidenceSpec>,
    /// Authoritative imported-origin provenance recorded at import time.
    /// Empty for policies authored in Crystal Forge. Read-only: the editor
    /// renders it and never submits it.
    #[serde(default)]
    pub provenance: Vec<PolicyOriginProvenance>,
}

/// One authoritative imported-origin record for a policy version, mirroring the
/// server DTO. Populated from the immutable source artifact and its recorded
/// source-object mapping, including origins inherited from the version a draft
/// was derived from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyOriginProvenance {
    /// Identifies the immutable imported source artifact.
    pub source_artifact_id: Uuid,
    /// Contains the original source filename.
    pub filename: String,
    /// Contains the source artifact media type.
    pub media_type: String,
    /// Contains the artifact's lowercase SHA-256 digest.
    pub sha256: String,
    /// Contains the importer version that parsed the source.
    pub parser_version: String,
    /// Contains the detected XCCDF version when the artifact declared one.
    #[serde(default)]
    pub detected_xccdf_version: Option<String>,
    /// Contains the imported source object kind when available.
    #[serde(default)]
    pub object_kind: Option<String>,
    /// Contains the source object's stable external identity when available.
    #[serde(default)]
    pub source_identity: Option<String>,
    /// Describes the recorded import fidelity when available.
    #[serde(default)]
    pub fidelity: Option<String>,
    /// Identifies the user who imported the source when retained by the server.
    #[serde(default)]
    pub imported_by: Option<Uuid>,
    /// Contains the server-resolved importer display name when available.
    #[serde(default)]
    pub imported_by_display: Option<String>,
    /// Records when the source artifact was imported.
    pub imported_at: DateTime<Utc>,
    /// Identifies the first policy version created from this source object.
    pub origin_policy_version_id: Uuid,
    /// Counts derivation edges from the original imported policy version.
    #[serde(default)]
    pub lineage_depth: i32,
    /// Indicates that the current version inherited rather than created this origin.
    #[serde(default)]
    pub inherited: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleVersionPolicyMembership {
    pub policy_version_id: Uuid,
    pub policy_lineage_id: Uuid,
    pub policy_order: i32,
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyVersionUsageResponse {
    pub policy_version_id: Uuid,
    pub bundle_versions: Vec<PolicyVersionBundleUsage>,
    pub systems: Vec<PolicyVersionSystemUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Response for listing deployment policies with pagination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentPoliciesListResponse {
    pub policies: Vec<DeploymentPolicyRecord>,
    pub total: usize,
    pub limit: i64,
    pub offset: i64,
    /// Per-policy count of distinct active systems inheriting the policy.
    #[serde(default)]
    pub system_counts: HashMap<Uuid, i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyInterchangePreviewPolicy {
    pub lineage_id: Uuid,
    pub version_id: Uuid,
    pub version: String,
    pub name: String,
    pub policy_type: String,
    pub implementation_state: String,
    pub semantic_digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyInterchangePreviewResponse {
    pub source_sha256: String,
    pub filename: Option<String>,
    pub policy_count: usize,
    pub policies: Vec<PolicyInterchangePreviewPolicy>,
    pub publication_state: String,
    pub enabled: bool,
    pub trusted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyInterchangeImportResponse {
    pub created_policy_count: u32,
    pub reused_policy_count: u32,
    pub publication_state: String,
    pub enabled: bool,
    pub trusted: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// XCCDF Preview / Import DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// A single diagnostic (error or warning) from the XCCDF parser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfDiagnostic {
    pub code: String,
    pub summary: String,
    pub blocking: bool,
}

/// Parsed benchmark identity returned by the XCCDF preview endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfBenchmarkInfo {
    pub id: String,
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub version: Option<String>,
    pub status: Option<String>,
    pub platforms: Vec<String>,
}

/// Parsed profile returned by the XCCDF preview endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfProfileInfo {
    pub id: String,
    pub title: Option<String>,
    pub rule_count: usize,
    #[serde(default)]
    pub rule_ids: Vec<String>,
}

/// Parsed rule summary returned by the XCCDF preview endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfRuleInfo {
    pub id: String,
    pub title: Option<String>,
    /// Cleaned VulnDiscussion text (XML sub-element tags stripped by the server).
    #[serde(default)]
    pub description: Option<String>,
    pub severity: Option<String>,
    pub is_native: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub identifiers: Vec<serde_json::Value>,
    #[serde(default)]
    pub checks: Vec<serde_json::Value>,
    /// Fix/remediation.  Contains `"content"` (full text) and `"preview"` (same
    /// as content, retained for backward compatibility), plus fix metadata.
    #[serde(default)]
    pub fix: Option<serde_json::Value>,
    #[serde(default)]
    pub inferred_assertions: Vec<serde_json::Value>,
    #[serde(default)]
    pub references: Vec<serde_json::Value>,
    #[serde(default)]
    pub has_opaque_xml: bool,
}

/// Response body from `POST /api/v1/compliance/xccdf/preview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfPreviewResponse {
    pub sha256: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub document_class: Option<String>,
    #[serde(default)]
    pub fidelity: Option<String>,
    #[serde(default)]
    pub fidelity_losses: Vec<String>,
    #[serde(default)]
    pub xccdf_version: Option<String>,
    pub benchmark: Option<XccdfBenchmarkInfo>,
    #[serde(default)]
    pub profiles: Vec<XccdfProfileInfo>,
    #[serde(default)]
    pub rules: Vec<XccdfRuleInfo>,
    pub rule_count: usize,
    pub profile_count: usize,
    #[serde(default)]
    pub errors: Vec<XccdfDiagnostic>,
    #[serde(default)]
    pub warnings: Vec<XccdfDiagnostic>,
    /// CF-native reconciliation data (present only for CfNativeExact documents)
    #[serde(default)]
    pub cf_native_reconciliation: Option<CfNativeReconciliationPreview>,
    /// Requirement-aware reconciliation for a foreign DISA STIG.  This is
    /// server-computed from normalized framework/requirement/mapping data.
    #[serde(default)]
    pub foreign_stig_reconciliation: Option<ForeignStigReconciliationPreview>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigReconciliationPreview {
    pub framework: ForeignStigFrameworkReconciliation,
    #[serde(default)]
    pub requirements: Vec<ForeignStigRequirementReconciliation>,
    #[serde(default)]
    pub shared_implementation_groups: Vec<ForeignStigSharedImplementationGroup>,
    /// Requirements present in the previous release but absent from the upload.
    #[serde(default)]
    pub removed_requirements: Vec<ForeignStigRemovedRequirement>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigSharedImplementationGroup {
    pub group_id: String,
    #[serde(default)]
    pub requirement_keys: Vec<String>,
    pub recommended_action: String,
    pub has_existing_candidate: bool,
    #[serde(default)]
    pub existing_candidate: Option<ForeignStigSharedCandidate>,
    #[serde(default)]
    pub member_proofs: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigSharedCandidate {
    pub policy_id: Uuid,
    pub policy_version_id: Uuid,
    pub policy_name: String,
    pub confidence: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigRemovedRequirement {
    pub external_id: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigFrameworkReconciliation {
    pub canonical_source_key: String,
    pub canonical_release_key: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigRequirementReconciliation {
    pub rule_id: String,
    pub external_id: String,
    pub title: Option<String>,
    pub state: String,
    pub auto_resolvable: bool,
    pub inferred_enforcement: bool,
    #[serde(default)]
    pub candidates: Vec<ForeignStigPolicyCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigPolicyCandidate {
    pub policy_id: Uuid,
    pub policy_version_id: Uuid,
    pub policy_name: String,
    pub match_type: String,
    pub confidence: u8,
    #[serde(default)]
    pub match_reasons: Vec<String>,
    #[serde(default)]
    pub related_evidence: Option<ForeignStigRelatedEvidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignStigRelatedEvidence {
    #[serde(default)]
    pub shared_cci_ids: Vec<String>,
    #[serde(default)]
    pub shared_srg_ids: Vec<String>,
    pub related_requirement_version_id: Uuid,
    pub related_framework_id: Uuid,
    pub related_framework_name: String,
    pub related_external_id: String,
}

/// CF-native reconciliation preview for import
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfNativeReconciliationPreview {
    pub bundle: CfNativeBundleReconciliation,
    #[serde(default)]
    pub policies: Vec<CfNativePolicyReconciliation>,
    pub has_blocking_conflicts: bool,
    #[serde(default)]
    pub blocking_conflicts: Vec<CfNativeConflict>,
    pub signature_status: String,
    pub import_trust_state: String,
}

/// Bundle reconciliation state
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfNativeBundleReconciliation {
    pub lineage_id: String,
    pub version_id: String,
    pub name: String,
    pub version: String,
    pub semantic_digest: String,
    pub source_publication_state: String,
    pub reconciliation_state: String,
    #[serde(default)]
    pub local_lineage_id: Option<String>,
    #[serde(default)]
    pub local_version_id: Option<String>,
    #[serde(default)]
    pub local_semantic_digest: Option<String>,
    #[serde(default)]
    pub local_publication_state: Option<String>,
    #[serde(default)]
    pub local_trust_state: Option<String>,
    pub name_collision: bool,
    #[serde(default)]
    pub blocking_conflicts: Vec<CfNativeConflict>,
}

/// Individual policy reconciliation state
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfNativePolicyReconciliation {
    pub lineage_id: String,
    pub version_id: String,
    pub name: String,
    pub version: String,
    pub policy_type: String,
    pub implementation_state: String,
    pub semantic_digest: String,
    pub enabled_by_default: bool,
    pub reconciliation_state: String,
    #[serde(default)]
    pub local_lineage_id: Option<String>,
    #[serde(default)]
    pub local_version_id: Option<String>,
    #[serde(default)]
    pub local_semantic_digest: Option<String>,
    #[serde(default)]
    pub local_publication_state: Option<String>,
    #[serde(default)]
    pub local_trust_state: Option<String>,
    #[serde(default)]
    pub local_enabled: Option<bool>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    pub has_opaque_content: bool,
    pub name_collision: bool,
    #[serde(default)]
    pub blocking_conflicts: Vec<CfNativeConflict>,
}

/// Individual conflict during reconciliation
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfNativeConflict {
    pub code: String,
    pub summary: String,
    pub blocking: bool,
    #[serde(default)]
    pub details: serde_json::Value,
}

/// Single rule action in an XCCDF import plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum XccdfRuleImportAction {
    CreateNativeCustom {
        rule_id: String,
        customization: ImportedPolicyCustomization,
        custom_check: ImportedCustomCheck,
        evidence_requirements: Vec<ImportedEvidenceRequirement>,
    },
    CreateManual {
        rule_id: String,
        #[serde(default)]
        customization: ImportedPolicyCustomization,
        #[serde(default)]
        evidence_requirements: Vec<ImportedEvidenceRequirement>,
    },
    CreateUnbound {
        rule_id: String,
        #[serde(default)]
        customization: ImportedPolicyCustomization,
    },
    PreserveOpaque {
        rule_id: String,
        #[serde(default)]
        customization: ImportedPolicyCustomization,
    },
    MapExisting {
        rule_id: String,
        policy_version_id: Uuid,
        #[serde(default)]
        proof: Option<MapExistingProof>,
    },
    Exclude {
        rule_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapExistingProof {
    InheritedMapping,
    ExactTechnicalMatch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ImportedPolicyCustomization {
    pub policy_name: Option<String>,
    pub policy_description: Option<String>,
    pub implementation_note: Option<String>,
    #[serde(default)]
    pub policy_severity: Option<String>,
    #[serde(default)]
    pub policy_rationale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedCustomCheck {
    #[serde(default)]
    pub mode: String,
    pub rules: Vec<ImportedCustomCheckRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedCustomCheckRule {
    pub field_name: String,
    pub expression: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub strict: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportedEvidenceRequirement {
    Command {
        command: String,
        expected_output: String,
    },
    File {
        path: String,
        expected_content: String,
    },
    UnitState {
        unit: String,
        state: String,
    },
    Log {
        source: String,
        unit: Option<String>,
        pattern: String,
    },
    Attestation {
        description: String,
    },
}

/// Bundle metadata included in the XCCDF import plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportedBundlePlan {
    pub name: String,
    pub framework: String,
    pub version: String,
    pub layer: Option<String>,
    pub owner: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub environment_ids: Vec<Uuid>,
}

/// Import plan submitted to `POST /api/v1/compliance/xccdf/import`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfImportPlan {
    pub expected_sha256: String,
    pub selected_profile_id: Option<String>,
    pub selected_rule_ids: Vec<String>,
    pub rule_actions: Vec<XccdfRuleImportAction>,
    #[serde(default)]
    pub mapping_semantics: std::collections::HashMap<String, ImportedMappingSemantics>,
    pub bundle: ImportedBundlePlan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ImportedMappingSemantics {
    pub relationship: Option<String>,
    pub coverage: Option<String>,
    pub rationale: Option<String>,
    #[serde(default)]
    pub reviewed_related_candidate: Option<ReviewedRelatedCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedRelatedCandidate {
    pub policy_version_id: Uuid,
    pub related_requirement_version_id: Uuid,
    #[serde(default)]
    pub shared_cci_ids: Vec<String>,
    #[serde(default)]
    pub shared_srg_ids: Vec<String>,
}

#[cfg(test)]
mod xccdf_mapping_contract_tests {
    use super::*;

    #[test]
    fn map_existing_proofs_use_server_wire_names() {
        let action = XccdfRuleImportAction::MapExisting {
            rule_id: "rule-1".into(),
            policy_version_id: Uuid::nil(),
            proof: Some(MapExistingProof::ExactTechnicalMatch),
        };
        let value = serde_json::to_value(action).expect("serialize map action");
        assert_eq!(value["proof"], "exact_technical_match");
    }

    #[test]
    fn reviewed_related_candidate_preserves_evidence() {
        let semantics = ImportedMappingSemantics {
            relationship: Some("supports".into()),
            coverage: Some("partial".into()),
            rationale: Some("reviewed shared CCI".into()),
            reviewed_related_candidate: Some(ReviewedRelatedCandidate {
                policy_version_id: Uuid::nil(),
                related_requirement_version_id: Uuid::from_u128(1),
                shared_cci_ids: vec!["CCI-000770".into()],
                shared_srg_ids: vec!["SRG-OS-000109-GPOS-00051".into()],
            }),
        };
        let value = serde_json::to_value(semantics).expect("serialize reviewed semantics");
        assert_eq!(
            value["reviewed_related_candidate"]["shared_cci_ids"][0],
            "CCI-000770"
        );
        assert_eq!(value["coverage"], "partial");
    }
}

/// Response body from `POST /api/v1/compliance/xccdf/import`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XccdfImportResponse {
    #[serde(default)]
    pub bundle_version_id: Option<Uuid>,
    pub created_policy_count: u32,
    /// Server field name for reused exact versions
    /// (`XccdfCommittedImportResult.reused_policy_versions`).
    #[serde(default)]
    pub reused_policy_versions: u32,
    #[serde(default)]
    pub errors: Vec<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Trust / Publication DTOs
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustPolicyVersionRequest {
    pub trusted: bool,
    pub review_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustPolicyVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub trust_state: String,
    pub trusted_by: Option<Uuid>,
    pub trusted_at: Option<DateTime<Utc>>,
}

/// Requests publication of one immutable policy version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishPolicyVersionRequest {
    /// Supplies the server-authoritative digest for optimistic validation when
    /// available.
    pub expected_semantic_digest: Option<String>,
}

/// Requests a new mutable draft from the current published policy version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreatePolicyDraftRequest {
    /// Overrides the server-derived version when present.
    pub new_version: Option<String>,
}

/// Describes a policy draft created from an immutable published version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreatePolicyDraftResponse {
    /// Identifies the new mutable policy version.
    pub version_id: Uuid,
    /// Contains the explicit or server-derived version string.
    pub version: String,
    /// Contains the new version's publication state.
    pub publication_state: String,
    /// Identifies the immutable published source version.
    pub derived_from_version_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustBundleVersionRequest {
    pub trusted: bool,
    pub review_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrustBundleVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub trust_state: String,
    pub trusted_by: Option<Uuid>,
    pub trusted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishBundleVersionRequest {
    pub auto_publish_draft_policies: Option<bool>,
    pub expected_semantic_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishBundleVersionResponse {
    pub version_id: Uuid,
    pub publication_state: String,
    pub published_at: DateTime<Utc>,
    pub semantic_digest: String,
    pub published_policy_count: i32,
    pub auto_published_policy_count: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateBundleDraftRequest {
    pub new_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateBundleDraftResponse {
    pub version_id: Uuid,
    pub version: String,
    pub publication_state: String,
    pub derived_from_version_id: Uuid,
}

// ─────────────────────────────────────────────────────────────────────────────
// Assignment DTOs
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyValueOverride {
    pub policy_version_id: Uuid,
    pub value_path: String,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateAssignmentRequest {
    pub bundle_version_id: Uuid,
    /// "environment" or "system"
    pub scope_type: String,
    pub scope_id: Uuid,
    pub enforcement_mode: Option<String>,
    pub exclusions: Option<Vec<Uuid>>,
    pub additions: Option<Vec<Uuid>>,
    pub value_overrides: Option<Vec<PolicyValueOverride>>,
    /// User-provided reason/justification for the assignment.
    pub reason: Option<String>,
}

/// Request to replace an assignment's mutable overlay and enforcement mode.
///
/// The server creates a new immutable assignment version and compares
/// `expected_version_id` with the current version before doing so. Bundle
/// version rebinding is deliberately not part of this request.
///
/// Reason updates use tri-state semantics:
/// - omitted: preserve reason from current immutable version
/// - null: explicitly clear the reason
/// - value: replace reason
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateAssignmentRequest {
    pub expected_version_id: Uuid,
    pub enforcement_mode: Option<String>,
    pub exclusions: Option<Vec<Uuid>>,
    pub additions: Option<Vec<Uuid>>,
    pub value_overrides: Option<Vec<PolicyValueOverride>>,
    /// Tri-state reason/justification for the assignment update.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub reason: FieldUpdate<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignmentResponse {
    pub id: Uuid,
    pub current_version_id: Uuid,
    pub bundle_id: Uuid,
    pub bundle_version_id: Uuid,
    pub scope_type: String,
    pub scope_id: Uuid,
    pub enforcement_mode: String,
    #[serde(default)]
    pub exclusions: Vec<Uuid>,
    #[serde(default)]
    pub additions: Vec<Uuid>,
    #[serde(default)]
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

/// Server returns `{ "assignments": [...] }` — use this to deserialize then
/// extract the inner Vec.
/// A retained record that prevents permanent deletion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeletionBlocker {
    /// Machine-readable blocker kind, e.g. "immutable_history", "draft_bundle_membership".
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
    /// Number of references, when applicable.
    #[serde(default)]
    pub count: Option<i64>,
    /// Specific immutable version UUIDs that are blocking.
    #[serde(default)]
    pub version_ids: Vec<Uuid>,
    /// Classification supplied by the server. A false value means normal
    /// lifecycle actions cannot remove the blocker.
    #[serde(default)]
    pub removable: bool,
}

/// Whether a policy or bundle lineage can be permanently deleted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeletionEligibility {
    pub eligible: bool,
    #[serde(default)]
    pub blockers: Vec<DeletionBlocker>,
}

impl DeletionEligibility {
    pub fn permanently_blocked(&self) -> bool {
        self.blockers.iter().any(|blocker| !blocker.removable)
    }
}

/// Request body for bulk-deleting policies from the catalog's multi-select
/// toolbar (TASK-433 Phase 1 — policy catalog scaling).
#[derive(Debug, Clone, Serialize)]
pub struct BulkDeletePoliciesRequest {
    /// Identifies the policy lineages to delete independently.
    pub policy_ids: Vec<Uuid>,
}

/// One policy that a bulk-delete request could not remove, with the same
/// authoritative eligibility payload the single-policy delete endpoint
/// returns on conflict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BulkDeleteSkippedPolicy {
    /// Identifies the requested policy lineage that was not deleted.
    pub policy_id: Uuid,
    /// Stable machine-readable reason: "not_found" or "deletion_blocked".
    pub reason: String,
    /// Contains authoritative deletion blockers for a blocked policy.
    #[serde(default)]
    pub eligibility: Option<DeletionEligibility>,
}

/// Response for a bulk-delete request. Every requested id resolves into
/// exactly one of `deleted` or `skipped`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BulkDeletePoliciesResponse {
    /// Contains policy lineage IDs that the server deleted.
    pub deleted: Vec<Uuid>,
    /// Contains requested policies the server did not delete and the reason.
    #[serde(default)]
    pub skipped: Vec<BulkDeleteSkippedPolicy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssignmentListResponse {
    pub assignments: Vec<AssignmentResponse>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectivePolicyDto {
    pub policy_version_id: Uuid,
    pub policy_lineage_id: Uuid,
    pub policy_type: String,
    pub source: String,
    pub baseline_order: Option<i32>,
    pub addition_order: Option<i32>,
    #[serde(default)]
    pub overrides: Vec<PolicyValueOverride>,
    pub effective_config: serde_json::Value,
    pub enforcement_mode: String,
    #[serde(default)]
    pub provenance: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectivePolicySetResponse {
    pub bundle_version_id: Uuid,
    pub assignment_id: Option<Uuid>,
    pub scope_type: String,
    pub scope_id: Uuid,
    pub policies: Vec<EffectivePolicyDto>,
    pub effective_set_digest: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Request to create a new deployment policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateDeploymentPolicyRequest {
    pub name: String,
    pub description: Option<String>,
    pub policy_type: String,
    pub config: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// SRG IDs this policy satisfies. Normalised server-side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub srg_ids: Vec<String>,
    /// CCI mappings. Normalised server-side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cci_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmmc_level: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cis_section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// Evidence collection specifications for ATO audits
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_specs: Vec<EvidenceSpec>,
    /// Creates normalized requirement mappings with the new policy version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requirement_mappings: Vec<CreatePolicyMappingRequest>,
}

/// Request to update an existing deployment policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateDeploymentPolicyRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// When `Some`, replace the curated SRG mapping; `Some([])` clears it.
    /// `None` (omitted) preserves the existing value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub srg_ids: Option<Vec<String>>,
    /// When `Some`, replace the curated CCI mapping; `Some([])` clears it.
    /// `None` (omitted) preserves the existing value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cci_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Replaces, clears, or preserves the framework for `Some(Some(_))`,
    /// `Some(None)`, or `None`, respectively.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<Option<String>>,
    /// Replaces, clears, or preserves the severity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<Option<String>>,
    /// Replaces, clears, or preserves the control family.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_family: Option<Option<String>>,
    /// Replaces, clears, or preserves the CMMC level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cmmc_level: Option<Option<i32>>,
    /// Replaces, clears, or preserves the CIS section.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cis_section: Option<Option<String>>,
    /// Replaces, clears, or preserves the rationale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<Option<String>>,
    /// When `Some`, replace evidence specs; `Some([])` clears them.
    /// `None` (omitted) preserves the existing value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_specs: Option<Vec<EvidenceSpec>>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Flake Commit Timeline DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// A flake with its commit timeline for the dashboard widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeTimeline {
    pub flake_id: i32,
    pub flake_name: String,
    pub repo_url: String,
    pub commits: Vec<FlakeCommit>,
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
    /// Build is being cancelled (waiting for builder to stop).
    Cancelling,
    /// Build completed successfully.
    Complete,
    /// Build failed.
    Failed,
    /// Build was cancelled by user.
    Cancelled,
}

impl BuildStatus {
    /// Returns true if this status represents an active build (queued or building).
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Queued | Self::Building | Self::Cancelling)
    }

    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Queued => "Queued",
            Self::Building => "Building",
            Self::Cancelling => "Stopping",
            Self::Complete => "Complete",
            Self::Cancelled => "Cancelled",
            Self::Failed => "Failed",
        }
    }

    /// CSS color class for the status.
    pub fn color_class(&self) -> &'static str {
        match self {
            Self::Idle => "text-gray-400",
            Self::Queued => "text-blue-400",
            Self::Building => "text-cyan-400",
            Self::Cancelling => "text-amber-400",
            Self::Complete => "text-emerald-400",
            Self::Cancelled => "text-slate-400",
            Self::Failed => "text-red-400",
        }
    }
}

/// Response containing the git diff for a specific commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitDiffResponse {
    pub commit_hash: String,
    pub diff: String,
}

/// A single commit in a flake's history with deployment info.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FlakeCommit {
    /// Database commit ID.
    pub id: i32,
    /// Full commit hash.
    pub hash: String,
    /// Short commit message (first line).
    pub message: String,
    /// Commit author name.
    pub author: String,
    /// When the commit was made.
    pub committed_at: DateTime<Utc>,
    /// Number of systems currently deployed at this commit.
    pub system_count: i64,
    /// How many commits behind the latest this is (0 = latest).
    pub commits_behind: i64,
    /// nixosConfigurations discovered at this commit.
    ///
    /// Entries may include the suffix " [CF system]" when the configuration
    /// name matches a Crystal Forge system deployed at this commit.
    pub systems: Vec<String>,
    /// Per-configuration path details for commit details UI.
    #[serde(default)]
    pub system_paths: Vec<FlakeCommitSystemPath>,
    /// Current build status for this commit (if any build is in progress).
    #[serde(default)]
    pub build_status: Option<BuildStatus>,
    /// Dry-run/evaluation status for this commit.
    #[serde(default)]
    pub evaluation_status: Option<String>,
    /// Error message if evaluation failed.
    #[serde(default)]
    pub evaluation_error_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakeCommitSystemPath {
    pub config_name: String,
    #[serde(default)]
    pub is_cf_system: bool,
    #[serde(default)]
    pub cf_hostname: Option<String>,
    #[serde(default)]
    pub mapped_host_count: i64,
    #[serde(default)]
    pub expected_store_path: Option<String>,
    #[serde(default)]
    pub current_store_path: Option<String>,
    #[serde(default)]
    pub cve_scan_eligible: bool,
    #[serde(default)]
    pub cve_scan_blocked_reason: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Build Queue DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Query parameters for the paginated build queue endpoint.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildQueueParams {
    pub page: Option<i64>,
    pub limit: Option<i64>,
    /// Comma-separated statuses: queued, building, success, failed
    pub status: Option<String>,
    pub commit_hash: Option<String>,
    pub flake_name: Option<String>,
    pub config_name: Option<String>,
    pub queued_after: Option<DateTime<Utc>>,
    pub queued_before: Option<DateTime<Utc>>,
    pub search: Option<String>,
    pub latest_only: bool,
}

/// Paginated response for the build queue listing endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildQueuePageResponse {
    pub total: i64,
    #[serde(default)]
    pub domain_total: i64,
    pub page: i64,
    pub limit: i64,
    pub items: Vec<BuildQueueItem>,
}

/// Summary of the build queue for the dashboard widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildQueueSummary {
    /// Number of builds currently in progress.
    pub building_count: i64,
    /// Number of builds waiting in the queue.
    pub queued_count: i64,
    #[serde(default)]
    pub failed_24h_count: i64,
    #[serde(default)]
    pub active_workers: i64,
    #[serde(default)]
    pub total_workers: i64,
    #[serde(default)]
    pub used_slots: i64,
    #[serde(default)]
    pub total_slots: i64,
    /// List of active build items (building + queued, limited).
    pub items: Vec<BuildQueueItem>,
    /// Server timestamp for freshness.
    pub timestamp: DateTime<Utc>,
}

/// A single item in the build queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildQueueItem {
    #[serde(default)]
    pub job_id: Option<Uuid>,
    /// Database commit identity for exact-revision recovery.
    #[serde(default)]
    pub commit_id: Option<i32>,
    /// Server-owned terminal failure code used by operator recovery actions.
    #[serde(default)]
    pub server_failure_code: Option<String>,
    #[serde(default)]
    pub system_id: Option<Uuid>,
    #[serde(default)]
    pub flake_id: Option<i32>,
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
    #[serde(default)]
    pub builder_name: Option<String>,
    /// 1-indexed attempt number within this job's retry lineage.
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
    /// When the build was queued.
    pub queued_at: DateTime<Utc>,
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
    /// Total derivations for this system config at this commit.
    #[serde(default)]
    pub total_derivs: i64,
    /// Derivations that have completed a build.
    #[serde(default)]
    pub built_derivs: i64,
    /// Derivations pushed to cache.
    #[serde(default)]
    pub cached_derivs: i64,
}

/// Identifies the Builds collection that owns an exact attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildAttemptCollection {
    /// The attempt is queued, building, or stopping.
    Active,
    /// The attempt completed, failed, or was cancelled.
    Completed,
}

/// Contains one authorization-scoped build attempt and its owning collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildAttemptLookupResponse {
    /// Collection that the Builds view must select.
    pub collection: BuildAttemptCollection,
    /// Exact visible build attempt.
    pub attempt: BuildQueueItem,
}

/// Result of idempotently requeueing a terminal build attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequeueBuildJobResponse {
    /// New or existing active attempt identity.
    pub attempt_id: Uuid,
    /// Immutable lineage attempt number.
    pub attempt_number: i32,
    /// Current active attempt status.
    pub status: String,
    /// `created` or `reused`.
    pub outcome: String,
}

/// Structured error returned by the build requeue endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequeueBuildJobErrorResponse {
    /// Stable machine-readable error code.
    pub error: String,
    /// Human-readable error summary.
    pub message: String,
    /// Exact commit that requires authoritative re-evaluation.
    #[serde(default)]
    pub commit_id: Option<i32>,
    /// Current lifecycle status for a visible non-terminal conflict.
    #[serde(default)]
    pub status: Option<String>,
}

/// Result of requesting authoritative commit re-evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReEvaluateCommitResponse {
    /// Stable success marker.
    pub status: String,
    /// True when this request created queued evaluation work.
    pub queued: bool,
    /// Human-readable server outcome.
    pub message: String,
}

fn default_attempt_number() -> i32 {
    1
}

/// Summary of the evaluation queue for the evaluations page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalQueueSummary {
    pub active_count: i64,
    pub completed_count: i64,
    #[serde(default)]
    pub successful_count: i64,
    pub failed_count: i64,
    #[serde(default)]
    pub domain_total: i64,
    #[serde(default)]
    pub filtered_total: i64,
    pub execution_mode: String,
    pub items: Vec<EvalQueueItem>,
    pub timestamp: DateTime<Utc>,
}

/// A single commit item in the evaluation queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalQueueItem {
    /// Configuration coverage unavailable for this attempt or caller.
    #[serde(default)]
    pub policy_unavailable_count: i64,
    /// Discovered configurations explicitly not selected for execution.
    #[serde(default)]
    pub unselected_count: i64,
    /// True only when the represented attempt has a verified visible inventory.
    #[serde(default)]
    pub inventory_available: bool,
    /// Selected configurations without an attributable terminal gate result.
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
    pub systems: Vec<String>,
    pub system_count: i64,
    /// Counts persisted derivation records for this attempt, not closure
    /// packages or outputs. `None` means unavailable or unattributable legacy
    /// records. Isolated mock outcomes do not contribute to this count.
    #[serde(default)]
    pub derivation_count: Option<i64>,
    pub passed_count: i64,
    /// Known attempt-scoped counts are available, possibly with partial coverage.
    /// False means unavailable, not zero passing or complete coverage.
    #[serde(default)]
    pub policy_counts_available: bool,
    pub policy_failed_count: i64,
    pub eval_failed_count: i64,
    /// 1-indexed attempt number within this evaluation's retry lineage.
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
}

/// Request payload for persisting evaluation queue ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReorderEvalQueueRequest {
    pub ordered_commit_ids: Vec<i32>,
}

/// A single row in the eval history list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalHistoryItem {
    /// Configuration coverage unavailable for this attempt or caller.
    #[serde(default)]
    pub policy_unavailable_count: i64,
    /// Discovered configurations explicitly not selected for execution.
    #[serde(default)]
    pub unselected_count: i64,
    /// True only when the represented attempt has a verified visible inventory.
    #[serde(default)]
    pub inventory_available: bool,
    /// Selected configurations without an attributable terminal gate result.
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
    pub evaluation_completed_at: Option<DateTime<Utc>>,
    pub evaluation_duration_ms: Option<i64>,
    pub evaluation_error_message: Option<String>,
    pub system_count: i64,
    /// Counts persisted derivation records for this attempt, not closure
    /// packages or outputs. `None` means unavailable or unattributable legacy
    /// records. Isolated mock outcomes do not contribute to this count.
    #[serde(default)]
    pub derivation_count: Option<i64>,
    pub passed_count: i64,
    /// Known attempt-scoped counts are available, possibly with partial coverage.
    /// False means unavailable, not zero passing or complete coverage.
    #[serde(default)]
    pub policy_counts_available: bool,
    pub policy_failed_count: i64,
    pub eval_failed_count: i64,
    pub alert_occurrence_id: String,
    /// 1-indexed attempt number within this evaluation's retry lineage.
    #[serde(default = "default_attempt_number")]
    pub attempt_number: i32,
}

/// Paginated response for GET /api/v1/commits/eval-history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalHistoryPage {
    pub total_count: i64,
    #[serde(default)]
    pub domain_total: i64,
    pub page: i64,
    pub limit: i64,
    pub items: Vec<EvalHistoryItem>,
}

/// A single evaluation log entry (persisted to database).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalLogEntry {
    pub timestamp: DateTime<Utc>,
    pub sequence: i32,
    pub level: Option<String>,
    pub message: String,
}

/// Typed evaluation-time matrix wire contract, shared by matrix presentation.
#[path = "../views/evaluations/policy_wire.rs"]
pub mod eval_policy_matrix;

/// Returns flat compatibility evidence and optional captured provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPolicyMatrixResponse {
    /// Identifies the evaluated commit.
    pub commit_id: i32,
    /// Names compatibility checks, including the global platform check.
    pub policies: Vec<String>,
    /// Contains compatibility results by evaluator configuration.
    pub systems: Vec<EvalPolicySystemRow>,
    /// Contains attempt-scoped provenance; older servers can omit this field.
    #[serde(default)]
    pub matrix: Option<eval_policy_matrix::EvalPolicyMatrixSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPolicySystemRow {
    pub system_name: String,
    pub results: Vec<String>,
    #[serde(default)]
    pub details: Vec<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalDependencyGraphResponse {
    pub commit_id: i32,
    pub total_packages: i64,
    pub packages: Vec<EvalDependencyPackageRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalDependencyPackageRow {
    pub package_name: String,
    #[serde(default)]
    pub closure_counted: bool,
    /// Built (store_path present / BuildComplete).
    pub ready_count: i64,
    /// Evaluated but not yet built.
    pub pending_count: i64,
    /// Eval or build failed.
    pub failed_count: i64,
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
    /// Filters an exact operator label before pagination and counting.
    pub tag: Option<String>,
    /// Filters authorized registrations by authority before server pagination.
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemRollbackRequest {
    pub target_commit: String,
}

/// Requests rollback to an exact retained generation artifact.
///
/// Either the retained artifact identity or the system-local generation
/// authorizes target resolution. [`Self::store_path`] can only narrow that
/// server-side identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemRollbackGenerationRequest {
    /// Identifies the durable retained generation artifact.
    pub generation_snapshot_id: Option<Uuid>,
    /// Identifies the retained generation within its system.
    pub generation: Option<i32>,
    /// Narrows artifact resolution without granting rollback authority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
}

/// Selects how a manual deployment request treats an `auto_latest` policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentAction {
    /// Deploy under the current manual or pinned policy.
    #[default]
    Deploy,
    /// Deploy once and preserve the persisted `auto_latest` policy.
    ContinueAutoLatest,
    /// Persist the manual policy before attempting deployment.
    ConvertToManual,
}

/// Requests deployment of a specific commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploySystemRequest {
    /// Full 40- or 64-character hexadecimal commit identity to deploy.
    pub commit_sha: String,
    /// Specifies how the request handles an `auto_latest` system.
    #[serde(default)]
    pub action: ManualDeploymentAction,
    /// Stable identity reused while retrying the same deployment intent.
    pub request_id: Option<Uuid>,
}

/// Persisted system policy after a manual deployment request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentPolicyState {
    /// Automatic latest-commit deployment remains persisted.
    AutoLatest,
    /// Manual deployment is persisted.
    Manual,
    /// The pinned deployment policy remains persisted.
    Pinned,
}

/// Policy conversion result for a manual deployment request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentConversionState {
    /// The request did not ask to change policy.
    NotRequested,
    /// This request persisted the manual policy.
    Converted,
    /// An earlier request already persisted the manual policy.
    AlreadyManual,
}

/// Pending deployment result for a manual deployment request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualDeploymentRequestState {
    /// This request created pending deployment work.
    Queued,
    /// Active pending work already exists for this target.
    AlreadyQueued,
    /// No deployment work was queued by this attempt.
    Failed,
}

/// Reports persisted policy and deployment state independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualDeploymentResponse {
    /// Persisted policy after the request.
    pub policy: ManualDeploymentPolicyState,
    /// Policy conversion result.
    pub conversion: ManualDeploymentConversionState,
    /// Pending deployment result.
    pub deployment: ManualDeploymentRequestState,
    /// New or reused pending deployment identity.
    pub deployment_id: Option<Uuid>,
    /// Human-readable result including partial success.
    pub message: String,
}

/// Contains tracked commits and an observational current-revision mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemCommitsResponse {
    /// Tracked commits in stable newest-first order.
    pub commits: Vec<CommitInfo>,
    /// Full current SHA when the server mapped the observation unambiguously.
    pub current_commit: Option<String>,
}

/// Describes one tracked commit and its targeted Config prerequisites.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitInfo {
    /// Full immutable commit SHA used for requests and navigation.
    pub sha: String,
    /// Display-only abbreviated SHA.
    pub short_sha: String,
    /// Commit message.
    pub message: String,
    /// Commit author.
    pub author: String,
    /// RFC 3339 commit timestamp.
    pub timestamp: String,
    /// Indicates that exact targeted Config observations can start.
    #[serde(default)]
    pub config_inspectable: bool,
    /// Indicates that the server has observed this commit deployed on the system.
    #[serde(default)]
    pub deployed_here: bool,
}

/// Position of one system in the tracked branch history of its flake.
///
/// Mirrors the server `SystemFlakePositionResponse` returned by
/// `GET /api/v1/systems/:id/flake-position`. The data is observational and
/// grants no deployment authority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemFlakePosition {
    /// Registered flake, when the system has an active flake.
    pub flake_id: Option<i32>,
    /// Registered flake name.
    pub flake_name: Option<String>,
    /// Tracked branch name.
    pub branch: Option<String>,
    /// Source of the commit order.
    pub ordering: FlakePositionOrdering,
    /// Branch commits from HEAD (`position` 0) to older commits.
    pub commits: Vec<FlakePositionCommit>,
    /// Full SHA of the observed running commit, when mapped.
    pub running_commit: Option<String>,
    /// Index of the running commit in `commits`, when known.
    pub running_position: Option<i64>,
    /// Reason the running position is unavailable.
    pub unknown_reason: Option<FlakePositionUnknownReason>,
    /// Newest returned commit that the system has run, when known.
    #[serde(default)]
    pub last_tracked_position: Option<i64>,
}

/// Source of the flake-position commit order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionOrdering {
    /// Order of the last branch snapshot.
    BranchSnapshot,
    /// Timestamp fallback before the first branch snapshot.
    CommitTimestamp,
}

/// Reason a system has no running position on its tracked branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionUnknownReason {
    /// No active flake or no tracked commits.
    NoHistory,
    /// No running store path has been reported.
    NotObserved,
    /// The running store path maps to no tracked commit.
    Untracked,
    /// The running commit is not on the tracked branch.
    OffBranch,
    /// The running commit is deeper than the bounded branch window.
    BeyondWindow,
}

/// One branch commit in a flake-position lane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlakePositionCommit {
    /// Dense branch index; 0 is HEAD.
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
    /// Other accessible systems that run this commit.
    #[serde(default)]
    pub peers: Vec<String>,
}

/// Server-derived build state of one system configuration at one commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakePositionBuildState {
    /// A build job is queued or running and none has succeeded.
    Building,
    /// A build job succeeded and the output is confirmed in the deployment
    /// cache. The commit is deployable as far as build and publication go.
    Ready,
    /// A build job succeeded, but a completed cache push for its output is not
    /// recorded. A deployment of this commit can wait or fail.
    Unpublished,
    /// Build jobs failed and none succeeded.
    Failed,
    /// No build job exists.
    NotBuilt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemGenerationsResponse {
    pub generations: Vec<SystemGeneration>,
    pub current_generation: Option<i32>,
}

/// Describes one system-local generation retained by the server.
///
/// Rollback eligibility depends on retained snapshot identity. A store path is
/// optional metadata and cannot authorize rollback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemGeneration {
    /// Identifies the generation within its system.
    pub generation: i32,
    /// Provides an optional store-path narrowing hint.
    pub store_path: Option<String>,
    /// Identifies the full commit associated with the generation, when known.
    pub commit_hash: Option<String>,
    /// Records when the server first observed the generation.
    pub timestamp: DateTime<Utc>,
    /// Indicates whether this generation is currently active.
    pub is_current: bool,
    /// Identifies the durable retained artifact that authorizes exact rollback.
    #[serde(default)]
    pub generation_snapshot_id: Option<Uuid>,
    /// Indicates whether the server can resolve exact retained rollback lineage.
    #[serde(default)]
    pub rollback_eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyGenerationClosureRequest {
    pub store_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyGenerationClosureResponse {
    pub available: bool,
    pub message: String,
    pub last_seen_at: Option<DateTime<Utc>>,
}

/// Contains server-authorized failure context. The server owns role projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentFailureView {
    /// Names the operation that failed.
    pub stage: String,
    /// Describes the classified cause or unavailable reason.
    pub summary: String,
    /// Distinguishes classified, legacy, and incomplete reporting.
    pub reason_status: String,
    /// Supplies the cause identifier when authorized.
    pub code: Option<String>,
    /// Supplies operational guidance when authorized.
    pub remediation_hint: Option<String>,
    /// Supplies the child exit status when authorized.
    pub exit_code: Option<i32>,
    /// Counts started attempts when authorized.
    pub attempt_count: Option<u32>,
    /// Supplies the attempt limit when authorized.
    pub max_attempts: Option<u32>,
    /// Contains separately authorized diagnostic evidence.
    pub diagnostics: Option<DeploymentFailureDiagnostics>,
}

/// Contains masked diagnostic evidence approved by the server for this caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentFailureDiagnostics {
    /// Contains bounded diagnostic lines.
    pub lines: Vec<String>,
    /// Identifies the sanitized cache endpoint, when supplied.
    pub cache_endpoint: Option<String>,
    /// Explains why diagnostic lines were suppressed.
    pub suppression_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemDeploymentProgress {
    /// Contains optional server-projected failure context.
    #[serde(default)]
    pub failure: Option<DeploymentFailureView>,
    pub id: Uuid,
    pub stage: String,
    pub kind: String,
    pub target_store_path: String,
    #[serde(default)]
    pub target_commit: Option<String>,
    #[serde(default)]
    pub target_generation: Option<i64>,
    pub source: String,
    pub issued_at: DateTime<Utc>,
    #[serde(default)]
    pub delivered_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub applying_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failure_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemHistoryEntry {
    /// Contains optional server-projected failure context.
    #[serde(default)]
    pub failure: Option<DeploymentFailureView>,
    #[serde(default)]
    pub id: Option<Uuid>,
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
    #[serde(default)]
    pub event_kind: String,
    /// Recorded generation number at this transition.
    #[serde(default)]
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
    pub deployment_id: Option<Uuid>,
    #[serde(default)]
    pub desired_target_id: Option<Uuid>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub correlation_id: Option<Uuid>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// Whether the running store path maps to a tracked flake commit.
    #[serde(default)]
    pub reconciled: bool,
    /// Whether this recorded generation matched the current store path.
    #[serde(default)]
    pub generation_matches_current_store_path: Option<bool>,
    /// Per-event restart classification: "system_reboot", "agent_restart", "unknown", or None.
    #[serde(default)]
    pub restart_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemAgentEvent {
    /// Identifies the persisted event for History-to-Logs correlation.
    #[serde(default)]
    pub event_id: Option<Uuid>,
    /// Identifies the deployment independently of its target commit.
    #[serde(default)]
    pub deployment_id: Option<Uuid>,
    /// Contains optional server-projected failure context.
    #[serde(default)]
    pub failure: Option<DeploymentFailureView>,
    pub timestamp: DateTime<Utc>,
    pub level: String,
    pub event_type: String,
    pub message: String,
    pub deployment_related: bool,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CveScanTriggerResponse {
    /// Identifies the selected configuration separately from actual scan source.
    #[serde(default)]
    pub configuration_derivation_id: Option<i32>,
    /// Identifies the server-resolved artifact; absent on older servers.
    #[serde(default)]
    pub derivation_id: Option<i32>,
    pub scan_id: uuid::Uuid,
    pub status: String,
    pub message: String,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardeningTopServiceResponse {
    pub service_name: String,
    pub affected_systems_count: i64,
    pub avg_score: f64,
    pub min_score: i32,
    pub max_score: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Identifies the completed hardening scan selected for one revision target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemHardeningInventorySourceResponse {
    /// Identifies the selected completed hardening scan.
    pub scan_id: Uuid,
    /// Gives the real scan completion time.
    pub completed_at: DateTime<Utc>,
    /// Gives the aggregate score persisted with the selected scan.
    pub overall_score: Option<i32>,
    /// Counts services persisted for the selected scan.
    pub total_services: i32,
}

/// Reports the newest hardening attempt for one exact revision target.
///
/// This is lifecycle information, not evidence. A `queued`, `scanning`, or
/// `failed` attempt never replaces the completed evidence carried by
/// [`SystemHardeningInventoryResponse::source`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemHardeningInventoryAttemptResponse {
    /// Identifies the newest attempt.
    pub scan_id: Uuid,
    /// Gives `queued`, `scanning`, `failed`, or `completed`.
    pub state: String,
    /// Gives `manual`, `legacy`, `post_build`, or `backfill`.
    pub source_trigger: String,
    /// Gives the admission time.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// Gives the execution start time, when execution started.
    pub started_at: Option<DateTime<Utc>>,
    /// Gives the terminal time, when the attempt finished.
    pub completed_at: Option<DateTime<Utc>>,
    /// Counts execution attempts recorded for the attempt.
    pub attempts: i32,
    /// Gives server-redacted, bounded failure text for a `failed` attempt.
    pub error: Option<String>,
}

/// Returns hardening evidence for one server-authorized system revision target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemHardeningInventoryResponse {
    /// Echoes the server-validated target selection.
    pub selection: SystemCveInventorySelection,
    /// Identifies the exact derivation, or is `None` when Current is unresolved.
    pub derivation_id: Option<i32>,
    /// Gives selected scan provenance, or `None` when this target has no scan.
    pub source: Option<SystemHardeningInventorySourceResponse>,
    /// Contains only service rows from the selected scan.
    pub services: Vec<HardeningServiceResultResponse>,
    /// Gives the newest attempt, or `None` when this target was never scanned.
    ///
    /// The default keeps responses from a server that predates the lifecycle
    /// contract readable. When completed `source` evidence exists, the UI
    /// derives the completed state instead of claiming the target was unscanned.
    #[serde(default)]
    pub attempt: Option<SystemHardeningInventoryAttemptResponse>,
    /// Is true when mutations cannot apply to the selected historical target.
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
pub struct SaveHardeningJustificationRequest {
    pub directive_name: Option<String>,
    pub category: Option<String>,
    pub reason: String,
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

/// Registers a resource; managed mode requires a real agent enrollment key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSystemRequest {
    /// Supplies labels in all modes; the server trims and deduplicates them.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Supplies optional operator notes; blank text clears them.
    pub description: Option<String>,
    /// Records the managed host address without changing agent transport.
    pub fqdn: Option<String>,
    /// Records direct/pull reachability using the existing server column.
    #[serde(default = "default_system_reachability")]
    pub reachability: String,
    /// Defaults legacy requests to managed enrollment.
    #[serde(default)]
    pub management_mode: ManagementMode,
    /// Associates external resources only; the server validates host scope.
    pub parent_host_id: Option<Uuid>,
    pub hostname: String,
    pub system_configuration_name: Option<String>,
    /// Supplies a real managed enrollment key; omit for external/reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    pub environment: Option<String>,
    pub flake_name: Option<String>,
    pub deployment_policy: String,
}

/// Updates metadata and explicitly requested management authority atomically.
/// Conversion into managed requires new credentials and explicit manual policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSystemRequest {
    /// Preserves omission; null or an empty array clears labels.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub tags: FieldUpdate<Vec<String>>,
    /// Preserves omission; null or blank text clears notes.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub description: FieldUpdate<String>,
    /// Preserves omission; null resets to direct reachability.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub reachability: FieldUpdate<String>,
    /// Preserves stored authority when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management_mode: Option<ManagementMode>,
    /// Supplies credentials only for an explicit managed conversion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// Preserves, clears, or sets the external resource's parent association.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub parent_host_id: FieldUpdate<Uuid>,
    pub hostname: String,
    /// Preserves omission; null or blank text clears the operator address.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub fqdn: FieldUpdate<String>,
    pub system_configuration_name: Option<String>,
    pub environment: Option<String>,
    pub flake_name: Option<String>,
    /// Concrete policy or [`ENVIRONMENT_DEFAULT_POLICY`], resolved when saved.
    pub deployment_policy: String,
    /// Full SHA to hold a `pinned` managed system on. Omission preserves the
    /// pin; null clears it. Saving a pin never requests a deployment.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub pinned_commit: FieldUpdate<String>,
    /// Tri-state heartbeat interval in seconds. Omitting the key preserves the persisted value;
    /// sending `null` clears it (falls back to server default of 600s); sending a value sets it.
    /// Valid range: 15-900 seconds.
    ///
    /// `skip_serializing_if` is required: without it, `Unset` serializes as `null`,
    /// which the server interprets as `Clear` and wipes the stored override.
    #[serde(default, skip_serializing_if = "FieldUpdate::is_unset")]
    pub heartbeat_interval_secs: FieldUpdate<i32>,
}

/// Request-only policy token: the server copies the environment's current
/// default policy when saved and stores that concrete value. Later changes to
/// the environment default do not update the registration.
pub const ENVIRONMENT_DEFAULT_POLICY: &str = "environment_default";

fn default_flake_build_scope() -> String {
    "cf_systems_only".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSystemPublicKeyRequest {
    pub public_key: String,
}

/// Sort direction for list queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    Asc,
    Desc,
}

// ─────────────────────────────────────────────────────────────────────────────
// System History / Events DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// A commit in the system's flake history with deployment status for this specific system.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemCommitHistory {
    /// Full commit hash.
    pub hash: String,
    /// Short commit message (first line).
    pub message: String,
    /// Commit author name.
    pub author: String,
    /// When the commit was made.
    pub committed_at: DateTime<Utc>,
    /// Whether this commit was deployed to this system.
    pub was_deployed: bool,
    /// When this commit was deployed to this system (if it was).
    pub deployed_at: Option<DateTime<Utc>>,
    /// Whether this is the currently running config on the system.
    pub is_current: bool,
    /// Whether this build is ready to deploy but not yet deployed.
    #[serde(default)]
    pub is_ready_to_deploy: bool,
    /// Build status for this commit (queued/building/etc).
    #[serde(default)]
    pub build_status: Option<BuildStatus>,
    /// Config diff summary (e.g., "+5 -3 lines" or "nginx, redis changed").
    pub diff_summary: Option<String>,
    /// Optional external flake repository URL for this timeline entry.
    #[serde(default)]
    pub flake_repo_url: Option<String>,
    /// Optional config identity shown on timeline cards.
    #[serde(default)]
    pub config_identity: Option<String>,
    /// Indicates that exact targeted Config observations can start.
    #[serde(default)]
    pub config_inspectable: bool,
}

/// Deployment log entry for the Logs tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeploymentLogEntry {
    /// Preserves exact persisted event identity for log anchors and deduplication.
    #[serde(default)]
    pub event_id: Option<Uuid>,
    /// Preserves deployment identity without conflating repeated attempts.
    #[serde(default)]
    pub deployment_id: Option<Uuid>,
    /// Log line content.
    pub message: String,
    /// Timestamp of the log entry.
    pub timestamp: DateTime<Utc>,
    /// Log level (info, warn, error).
    pub level: LogLevel,
    /// Optional phase/stage this log belongs to.
    pub phase: Option<String>,
}

/// Log severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

impl LogLevel {
    pub fn color_class(&self) -> &'static str {
        match self {
            Self::Info => "text-gray-400",
            Self::Warn => "text-yellow-400",
            Self::Error => "text-red-400",
            Self::Debug => "text-gray-500",
        }
    }
}

/// A CVE vulnerability detail for the CVE drilldown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemVulnerability {
    /// CVE ID (e.g., CVE-2024-1234).
    pub cve_id: String,
    /// Severity level.
    pub severity: CveSeverity,
    /// CVSS score if available.
    pub cvss_score: Option<f32>,
    /// Short description.
    pub description: String,
    /// Affected package name.
    pub package_name: String,
    /// Installed version.
    pub installed_version: String,
    /// Fixed version (if known).
    pub fixed_version: Option<String>,
    /// First observed in fleet scans.
    #[serde(default)]
    pub first_seen: Option<DateTime<Utc>>,
    /// When this CVE was published.
    #[serde(default)]
    pub published_at: Option<DateTime<Utc>>,
    /// Current status (open/fixed/ignored).
    #[serde(default)]
    pub status: Option<String>,
    /// Optional saved justification category for this system/CVE.
    #[serde(default)]
    pub justification_category: Option<String>,
    /// Optional saved justification reason for this system/CVE.
    #[serde(default)]
    pub justification_reason: Option<String>,
    /// Last update timestamp for saved justification.
    #[serde(default)]
    pub justification_updated_at: Option<DateTime<Utc>>,
    /// Contains server-issued exact-CVE remediation context when available.
    #[serde(default)]
    pub remediation: Option<crate::views::poam_api::CvePoamRelationship>,
}

/// Identifies one stable row in a system CVE inventory.
///
/// Display package names and versions are evidence context and are not part of
/// this identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SystemCveInventoryRowIdentity {
    /// Gives the canonical CVE identifier.
    pub canonical_cve_id: String,
    /// Gives the canonical package name.
    pub canonical_package_name: String,
}

/// Contains one vulnerability from a bounded system CVE inventory page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemCveInventoryVulnerability {
    /// Gives the stable identity used for pagination, deduplication, and row keys.
    pub stable_identity: SystemCveInventoryRowIdentity,
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package name independent of scanner display text.
    pub canonical_package_name: String,
    /// Gives the normalized CVSS severity.
    pub severity: CveSeverity,
    /// Gives the current CVSS v3 score when available.
    pub cvss_score: Option<f32>,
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
    /// Gives the truthful fix state, either `open` or `fix_available`.
    pub status: String,
    /// Gives the applicable system or fleet justification category.
    pub justification_category: Option<String>,
    /// Gives the applicable system or fleet justification reason.
    pub justification_reason: Option<String>,
    /// Gives the applicable justification update time.
    pub justification_updated_at: Option<DateTime<Utc>>,
    /// Provides exact remediation context only for an exact row on this page.
    #[serde(default)]
    pub remediation: Option<crate::views::poam_api::CvePoamRelationship>,
    /// Gives the effective host triage state, `accepted` or `scheduled`.
    /// `None` means OPEN or a read-only page. It drives quick selection only;
    /// per-row triage detail remains authoritative.
    #[serde(default)]
    pub triage_state: Option<String>,
}

/// Identifies the evidence authority used for a system CVE inventory read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveInventoryAuthority {
    /// Uses immutable schema-1 observations for the exact deployed generation.
    #[default]
    Exact,
    /// Shows the reported running target's scan without retained proof or writes.
    MappedRunning,
    /// Uses the bounded latest completed legacy scan.
    Legacy,
    /// Reports that no completed scan is usable for inventory display.
    NoScan,
}

/// Reports the first prerequisite that prevented exact CVE authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactCveAuthorityFailureReason {
    /// The latest state has no usable generation or store path.
    MissingCurrentGeneration,
    /// The generation is not verified to own the current store path.
    CurrentStoreMismatch,
    /// No retained snapshot binds the latest generation.
    RetainedGenerationUnavailable,
    /// The retained generation binds a different store path.
    RetainedStoreMismatch,
    /// The retained generation lineage is not verified.
    LineageUnverified,
    /// The retained evaluation snapshot is missing or unavailable.
    SnapshotUnavailable,
    /// The retained evaluation snapshot uses an unsupported integrity version.
    SnapshotUnsupported,
    /// The retained generation has no matching NixOS derivation.
    ExactDerivationUnavailable,
    /// The exact derivation has no completed schema-1 scan.
    NoSchema1CurrentScan,
}

/// Reports the explicit authority state of a Current system CVE inventory read.
///
/// Historical selections omit this state because they never claim authority for
/// the running deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveCurrentAuthorityState {
    /// Uses the newest completed schema-1 scan for the exact running derivation.
    ExactCurrentScan,
    /// Shows matching schema-1 findings without retained remediation proof.
    MappedRunningReadOnlyScan,
    /// Identifies a mapped running target without a completed schema-1 scan.
    MappedRunningNoScan,
    /// No running-state report exists.
    NoRunningReport,
    /// The latest report has incomplete or contradictory identity.
    InvalidRunningReport,
    /// The reported output has no registered flake/configuration derivation.
    UnmappedRunning,
    /// More than one scoped derivation matches the reported output.
    AmbiguousRunning,
    /// Reports that the exact running derivation has no completed schema-1 scan.
    NoCurrentScan,
    /// Reports that the server could not prove the current deployment identity.
    CurrentAuthorityUnavailable,
}

/// Identifies a uniquely matched reported running derivation independently
/// from the retained-generation proof required for mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveRunningTarget {
    /// Identifies the registered target; this is not a mutation credential.
    pub derivation_id: i32,
    /// Gives the reported generation only when it matches the running output.
    pub generation: Option<i32>,
    /// Gives the target's full registered commit hash.
    pub commit_hash: String,
    /// Gives the latest observation time.
    pub reported_at: DateTime<Utc>,
}

/// Gives provenance for the selected completed CVE scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventorySource {
    /// Identifies the selected scan.
    pub scan_id: Uuid,
    /// Gives the scanner implementation name.
    pub scanner_name: String,
    /// Gives the scanner implementation version when recorded.
    pub scanner_version: Option<String>,
    /// Gives the real scan completion time.
    pub completed_at: DateTime<Utc>,
}

/// Describes the newest scan attempt for one server-validated exact target.
///
/// This lifecycle fact cannot replace a completed source or authorize triage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryAttempt {
    /// Identifies the attempt, which may differ from the source scan.
    pub scan_id: Uuid,
    /// Identifies the exact derivation selected by the server.
    pub derivation_id: i32,
    /// Gives the persisted lifecycle status.
    pub status: String,
    /// Gives the persisted creation timestamp when present.
    pub created_at: Option<DateTime<Utc>>,
}

/// Selects one server-authorized system CVE inventory target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SystemCveInventorySelection {
    #[default]
    Current,
    RetainedGeneration {
        generation_snapshot_id: Uuid,
    },
    ExactDerivation {
        derivation_id: i32,
    },
}

/// Identifies the selected scan's finding representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemCveEvidenceRepresentation {
    Schema1Observations,
    Schema0Projection,
}

/// Describes one server-owned candidate for future revision selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryCandidate {
    pub selection: SystemCveInventorySelection,
    pub generation: Option<i32>,
    pub commit_hash: Option<String>,
    pub derivation_id: Option<i32>,
    pub is_current: bool,
    pub is_latest_per_flake: bool,
    pub source: Option<SystemCveInventorySource>,
    pub evidence_representation: Option<SystemCveEvidenceRepresentation>,
    pub scan_available: bool,
    pub read_only: bool,
}

/// Returns server-owned current and historical inventory candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryCandidatesResponse {
    pub items: Vec<SystemCveInventoryCandidate>,
}

/// Counts severities over the complete active inventory scope.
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
    /// Counts findings without a normalized CVSS severity.
    pub unknown: i64,
}

/// Contains authoritative totals for the complete active inventory scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCveInventoryMetadata {
    /// Counts stable CVE and canonical-package identities.
    pub total_findings: i64,
    /// Counts distinct canonical CVE identifiers.
    pub total_cves: i64,
    /// Counts distinct canonical package names.
    pub total_packages: i64,
    /// Counts severities over the same scope as the totals.
    pub severity: SystemCveInventorySeverityCounts,
    /// Counts distinct critical CVE IDs over the complete active filter scope.
    ///
    /// Absent for a missing completed source or an older server. It must not
    /// fall back to the finding count in `severity.critical`.
    #[serde(default)]
    pub cve_critical: Option<i64>,
    /// Counts distinct high CVE IDs over the complete active filter scope.
    ///
    /// Absent for a missing completed source or an older server.
    #[serde(default)]
    pub cve_high: Option<i64>,
}

/// Contains one non-unioned source for a system CVE inventory.
///
/// Legacy authority disables exact remediation context. It does not redefine
/// the ordinary system justification endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemCveInventoryPageResponse {
    /// Identifies the selected inventory authority.
    pub authority: SystemCveInventoryAuthority,
    /// Reports why exact authority was unavailable for a fallback response.
    pub exact_authority_failure: Option<ExactCveAuthorityFailureReason>,
    /// Reports the explicit state when [`Self::selection`] is Current.
    #[serde(default)]
    pub current_state: Option<SystemCveCurrentAuthorityState>,
    /// Gives the uniquely mapped running identity when the server proved it.
    #[serde(default)]
    pub running_target: Option<SystemCveRunningTarget>,
    /// Binds the payload to the requested visible system; older servers omit it.
    #[serde(default)]
    pub system_id: Option<Uuid>,
    /// Gives scan provenance, including when the scan is clean.
    pub source: Option<SystemCveInventorySource>,
    /// Gives the newest attempt for this exact target independently of source.
    #[serde(default)]
    pub attempt: Option<SystemCveInventoryAttempt>,
    #[serde(default)]
    pub selection: SystemCveInventorySelection,
    #[serde(default)]
    pub evidence_representation: Option<SystemCveEvidenceRepresentation>,
    #[serde(default)]
    pub read_only: bool,
    /// Contains findings from only the selected source.
    pub vulnerabilities: Vec<SystemCveInventoryVulnerability>,
    /// Gives complete scope totals independent of loaded page count.
    pub metadata: SystemCveInventoryMetadata,
    /// Identifies the selected inventory and mutable rendered dimensions.
    pub inventory_revision: String,
    /// Reports whether another bounded page exists.
    pub has_more: bool,
    /// Continues this exact system, source, and filter scope.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SaveSystemCveJustificationRequest {
    pub category: Option<String>,
    pub reason: String,
}

impl CveSeverity {
    /// CSS background color class from the design system.
    pub fn bg_class(&self) -> &'static str {
        use crate::theme::cve;
        match self {
            Self::Critical => cve::CRITICAL_BG,
            Self::High => cve::HIGH_BG,
            Self::Medium => cve::MEDIUM_BG,
            Self::Low => cve::LOW_BG,
            Self::Unknown => cve::LOW_BG,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Authentication Context DTOs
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDensityPreference {
    Comfortable,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemsViewPreference {
    Cards,
    Table,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserPreferencesDto {
    pub user_id: Uuid,
    pub theme: String,
    pub density: String,
    pub sidebar_collapsed: bool,
    pub default_systems_view: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserPreferencesResponse {
    pub preferences: Option<UserPreferencesDto>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateUserPreferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<UiThemePreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub density: Option<UiDensityPreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_collapsed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_systems_view: Option<SystemsViewPreference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDeliveryChannel {
    InApp,
    Email,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateNotificationPreferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deploy_failures: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_failures: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub critical_cves: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_violations: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_lost: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly_digest: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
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

/// Represents a user-visible notification with its persisted source identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserNotificationDto {
    pub id: Uuid,
    pub category: NotificationCategory,
    /// Identifies the server-owned notification source domain.
    #[serde(default)]
    pub source_type: String,
    /// Preserves the opaque source identity for validated navigation.
    #[serde(default)]
    pub source_id: String,
    pub title: String,
    pub summary: String,
    pub route: String,
    pub created_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserNotificationsResponse {
    pub notifications: Vec<UserNotificationDto>,
    pub unread_count: i64,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserSessionsResponse {
    pub sessions: Vec<UserSessionDto>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Owner access tokens (`/user/access-token*`, TASK-534.3)
// ─────────────────────────────────────────────────────────────────────────────

/// Lifecycle status of an owner access token, as computed by the server.
///
/// `Revoked` and `Expired` are terminal. `ExpiringSoon` is `Active` with seven
/// days or fewer left. `OwnerSuspended` means the token is valid but the owner
/// account currently grants it no access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessTokenStatus {
    /// The token authenticates requests.
    Active,
    /// The token is active and expires within seven days.
    ExpiringSoon,
    /// The expiry time has passed.
    Expired,
    /// The owner or an administrator revoked the token.
    Revoked,
    /// The owner account is disabled or lost the permissions behind the grant.
    OwnerSuspended,
    /// A status that this client version does not know.
    #[serde(other)]
    Unknown,
}

/// Environment included in a token grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessTokenEnvironmentDto {
    /// Environment identifier.
    pub id: Uuid,
    /// Environment display name.
    pub name: String,
    /// `false` when the environment was deactivated after the grant.
    pub is_active: bool,
    /// Display color as `#RRGGBB`. `None` for a server that sends no color or
    /// whose stored value is not that form.
    #[serde(default)]
    pub color: Option<String>,
}

/// Access token metadata. Never carries the secret or its hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessTokenDto {
    /// Public token identifier.
    pub id: Uuid,
    /// Owner-chosen name, unique among the owner's non-revoked tokens.
    pub name: String,
    /// Token audience: `"mcp"` or `"api"` (REST).
    pub audience: String,
    /// Non-secret token prefix, for example `cfat_v1_8d12…`.
    pub display_hint: String,
    /// Granted scopes, sorted.
    pub scopes: Vec<String>,
    /// Granted environments.
    pub environments: Vec<AccessTokenEnvironmentDto>,
    /// Issue time.
    pub created_at: DateTime<Utc>,
    /// Expiry time.
    pub expires_at: DateTime<Utc>,
    /// Revocation time, when revoked.
    pub revoked_at: Option<DateTime<Utc>>,
    /// Last successful use, when the token was ever used.
    pub last_used_at: Option<DateTime<Utc>>,
    /// Server-computed lifecycle status.
    pub status: AccessTokenStatus,
}

/// Page of the owner's tokens, newest first.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccessTokenListResponse {
    /// Tokens of this page.
    #[serde(alias = "tokens")]
    pub items: Vec<AccessTokenDto>,
    /// Offset of the next page. `None` on the last page.
    #[serde(default)]
    pub next_offset: Option<i64>,
}

/// Environment selectable for a new token.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenPolicyEnvironmentDto {
    /// Environment identifier sent in `environment_ids`.
    pub id: Uuid,
    /// Environment display name.
    pub name: String,
    /// Display color as `#RRGGBB`. `None` for a server that sends no color or
    /// whose stored value is not that form.
    #[serde(default)]
    pub color: Option<String>,
    /// `true` for a production environment. A token that combines a write
    /// scope with a production environment needs the production write
    /// confirmation. `false` for a server that does not send the field.
    #[serde(default)]
    pub is_production: bool,
}

/// Scope offered by the create form.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenPolicyScopeDto {
    /// Scope string sent in `scopes`, for example `cves:read`.
    pub scope: String,
    /// Human-readable scope label.
    pub label: String,
    /// `false` when the scope cannot be granted to this user now.
    pub available: bool,
    /// `true` when the form selects the scope initially.
    pub default_selected: bool,
    /// Why the scope is unavailable. Set only when `available` is `false`.
    #[serde(default)]
    pub unavailable_reason: Option<String>,
}

/// MCP server status reported in the token policy.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenMcpDto {
    /// `false` until the MCP server is enabled on this deployment.
    pub enabled: bool,
    /// External MCP endpoint, when configured.
    #[serde(default)]
    pub url: Option<String>,
}

/// Reason that the server refuses token creation or rotation for this user.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenCreateBlockedDto {
    /// Machine-readable reason.
    pub code: String,
    /// User-facing explanation.
    pub message: String,
}

/// Token limits and selectable grants for the signed-in user.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenPolicyDto {
    /// `false` when the server disabled access tokens.
    pub enabled: bool,
    /// MCP server status.
    pub mcp: AccessTokenMcpDto,
    /// Default audience of the create form (`mcp`).
    pub audience: String,
    /// Lifetime preselected in the create form, in days.
    pub default_lifetime_days: u32,
    /// Longest lifetime the server accepts, in days.
    pub max_lifetime_days: u32,
    /// Lifetimes offered by the create form, in days.
    pub lifetime_options_days: Vec<u32>,
    /// Maximum number of non-revoked, unexpired tokens per owner.
    pub max_active_tokens: u32,
    /// Environments the user may select.
    pub environments: Vec<AccessTokenPolicyEnvironmentDto>,
    /// Scopes of the `mcp` audience, available or not.
    pub scopes: Vec<AccessTokenPolicyScopeDto>,
    /// Scopes of the `api` (REST) audience, available or not. Empty from a
    /// server before TASK-534.10.1; the form then offers only MCP.
    #[serde(default)]
    pub api_scopes: Vec<AccessTokenPolicyScopeDto>,
    /// Set when creation is blocked for this user.
    #[serde(default)]
    pub create_blocked: Option<AccessTokenCreateBlockedDto>,
    /// `true` when the owner has an external (OIDC) identity. Such a token
    /// pauses while the owner's group membership is older than
    /// `entitlement_max_age_hours`. Absent on an older server, read as `false`.
    #[serde(default)]
    pub oidc_owned: bool,
    /// Whole hours that group membership stays fresh. `None` unless
    /// `oidc_owned` is `true`.
    #[serde(default)]
    pub entitlement_max_age_hours: Option<u32>,
}

/// Granted environment compared with the owner's current access.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenEffectiveEnvironmentDto {
    /// Environment identifier.
    pub id: Uuid,
    /// Environment display name.
    pub name: String,
    /// `false` when the owner no longer has access to the environment.
    pub available: bool,
}

/// Granted scope compared with the owner's current permissions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenEffectiveScopeDto {
    /// Scope string.
    pub scope: String,
    /// `false` when the owner's current role does not permit the scope.
    pub permitted: bool,
}

/// Granted access intersected with the owner's current access.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenEffectiveDto {
    /// Granted environments with current availability.
    pub environments: Vec<AccessTokenEffectiveEnvironmentDto>,
    /// Granted scopes with current permission.
    pub scopes: Vec<AccessTokenEffectiveScopeDto>,
}

/// Audit event recorded for a token.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccessTokenEventDto {
    /// Audit action, for example `access_token_created`.
    pub action: String,
    /// Event time.
    pub created_at: DateTime<Utc>,
}

/// Token metadata plus current effective access and recent events.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccessTokenDetailDto {
    /// Token metadata.
    #[serde(flatten)]
    pub token: AccessTokenDto,
    /// Granted versus currently effective access.
    pub effective: AccessTokenEffectiveDto,
    /// At most ten recent audit events, newest first.
    #[serde(default)]
    pub recent_events: Vec<AccessTokenEventDto>,
}

/// Request body of `POST /user/access-tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateAccessTokenRequest {
    /// Token name, 1 to 100 characters.
    pub name: String,
    /// Always `"mcp"` in v1.
    pub audience: String,
    /// Lifetime in days.
    pub expires_in_days: u32,
    /// Explicit environments. Never empty.
    pub environment_ids: Vec<Uuid>,
    /// Requested scopes. Never empty.
    pub scopes: Vec<String>,
    /// `true` when the owner confirmed that the token may request write
    /// operations in a production environment. The server requires it for a
    /// write scope combined with a production environment.
    pub confirm_production_write: bool,
}

/// Response of token creation or rotation: the only carrier of the secret.
///
/// SECURITY: `token` holds the plaintext credential. This type implements
/// [`std::fmt::Debug`] by hand to redact it, does not implement `Serialize`,
/// and must stay in the component state of the reveal view. Never log it,
/// format it, or store it outside that component.
#[derive(Clone, PartialEq, Deserialize)]
pub struct CreatedAccessTokenDto {
    /// Metadata of the new token.
    #[serde(flatten)]
    pub metadata: AccessTokenDto,
    /// Plaintext secret, shown once.
    pub token: String,
    /// Token revoked by this response. Set only by rotation.
    #[serde(default)]
    pub replaced_token_id: Option<Uuid>,
}

impl std::fmt::Debug for CreatedAccessTokenDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedAccessTokenDto")
            .field("metadata", &self.metadata)
            .field("token", &"<redacted>")
            .field("replaced_token_id", &self.replaced_token_id)
            .finish()
    }
}

#[cfg(test)]
mod access_token_dto_tests {
    use super::*;

    const TOKEN_ID: &str = "11111111-1111-4111-8111-111111111111";
    const ENV_ID: &str = "22222222-2222-4222-8222-222222222222";
    const SECRET: &str = "cfat_v1_SECRETSECRETSECRETSECRETSECRETSECRET";

    fn metadata_json() -> serde_json::Value {
        serde_json::json!({
            "id": TOKEN_ID,
            "name": "OpenCode - Sledge",
            "audience": "mcp",
            "display_hint": "cfat_v1_8d12…",
            "scopes": ["cves:read", "poams:read"],
            "environments": [{"id": ENV_ID, "name": "staging", "is_active": true, "color": "#fbbf24"}],
            "created_at": "2026-11-02T10:00:00Z",
            "expires_at": "2026-12-02T10:00:00Z",
            "revoked_at": null,
            "last_used_at": null,
            "status": "expiring_soon"
        })
    }

    #[test]
    fn policy_payload_decodes() {
        let policy: AccessTokenPolicyDto = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "mcp": {"enabled": false, "url": null},
            "audience": "mcp",
            "default_lifetime_days": 30,
            "max_lifetime_days": 90,
            "lifetime_options_days": [7, 30, 90],
            "max_active_tokens": 20,
            "environments": [{"id": ENV_ID, "name": "staging", "color": "#f87171",
                              "is_production": true}],
            "scopes": [
                {"scope": "cves:read", "label": "Read CVEs and systems",
                 "available": true, "default_selected": true, "unavailable_reason": null},
                {"scope": "poams:write", "label": "Update POA&M progress",
                 "available": false, "default_selected": false,
                 "unavailable_reason": "Requires Operator"}
            ],
            "api_scopes": [
                {"scope": "systems:read", "label": "Read systems",
                 "available": true, "default_selected": true, "unavailable_reason": null}
            ],
            "create_blocked": {"code": "entitlements_stale", "message": "Sign in again."},
            "oidc_owned": true,
            "entitlement_max_age_hours": 24
        }))
        .expect("policy decodes");
        assert_eq!(policy.environments[0].color.as_deref(), Some("#f87171"));
        assert!(policy.environments[0].is_production);
        assert!(policy.oidc_owned);
        assert_eq!(policy.entitlement_max_age_hours, Some(24));
        assert!(policy.enabled && !policy.mcp.enabled && policy.mcp.url.is_none());
        assert_eq!(policy.lifetime_options_days, vec![7, 30, 90]);
        assert_eq!(policy.api_scopes[0].scope, "systems:read");
        assert_eq!(
            policy.scopes[1].unavailable_reason.as_deref(),
            Some("Requires Operator")
        );
        assert_eq!(
            policy.create_blocked.map(|blocked| blocked.code),
            Some("entitlements_stale".to_string())
        );
    }

    #[test]
    fn payloads_without_color_and_oidc_fields_still_decode() {
        let policy: AccessTokenPolicyDto = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "mcp": {"enabled": true, "url": "https://forge.example.com/mcp"},
            "audience": "mcp",
            "default_lifetime_days": 30,
            "max_lifetime_days": 90,
            "lifetime_options_days": [7, 30, 90],
            "max_active_tokens": 20,
            "environments": [{"id": ENV_ID, "name": "staging"}],
            "scopes": []
        }))
        .expect("an older policy payload decodes");
        assert_eq!(policy.environments[0].color, None);
        assert!(!policy.environments[0].is_production);
        assert!(!policy.oidc_owned);
        assert_eq!(policy.entitlement_max_age_hours, None);
        assert!(policy.create_blocked.is_none());
        assert!(policy.api_scopes.is_empty());

        let mut value = metadata_json();
        value["environments"] =
            serde_json::json!([{"id": ENV_ID, "name": "staging", "is_active": true}]);
        let token: AccessTokenDto = serde_json::from_value(value).expect("older token decodes");
        assert_eq!(token.environments[0].color, None);

        let mut value = metadata_json();
        value["environments"] = serde_json::json!([{"id": ENV_ID, "name": "staging", "is_active": true, "color": null}]);
        let token: AccessTokenDto = serde_json::from_value(value).expect("null color decodes");
        assert_eq!(token.environments[0].color, None);
    }

    #[test]
    fn list_payload_decodes_and_item_has_no_secret_field() {
        let page: AccessTokenListResponse = serde_json::from_value(serde_json::json!({
            "items": [metadata_json()],
            "next_offset": 25
        }))
        .expect("list decodes");
        assert_eq!(page.next_offset, Some(25));
        assert_eq!(page.items[0].status, AccessTokenStatus::ExpiringSoon);
        assert_eq!(
            page.items[0].environments[0].color.as_deref(),
            Some("#fbbf24")
        );
        let reencoded = serde_json::to_value(&page.items[0]).expect("item encodes");
        assert!(reencoded.get("token").is_none());
        assert!(reencoded.get("secret_hash").is_none());
    }

    #[test]
    fn unknown_status_decodes_as_unknown() {
        let mut value = metadata_json();
        value["status"] = "paused".into();
        let token: AccessTokenDto = serde_json::from_value(value).expect("token decodes");
        assert_eq!(token.status, AccessTokenStatus::Unknown);
    }

    #[test]
    fn detail_payload_decodes_effective_access_and_events() {
        let mut value = metadata_json();
        value["effective"] = serde_json::json!({
            "environments": [{"id": ENV_ID, "name": "staging", "available": false}],
            "scopes": [
                {"scope": "cves:read", "permitted": true},
                {"scope": "poams:read", "permitted": false}
            ]
        });
        value["recent_events"] = serde_json::json!([{"action": "access_token_created", "created_at": "2026-11-02T10:00:00Z"}]);
        let detail: AccessTokenDetailDto = serde_json::from_value(value).expect("detail decodes");
        assert_eq!(detail.token.name, "OpenCode - Sledge");
        assert!(!detail.effective.environments[0].available);
        assert!(!detail.effective.scopes[1].permitted);
        assert_eq!(detail.recent_events[0].action, "access_token_created");
    }

    #[test]
    fn created_payload_decodes_token_and_debug_redacts_it() {
        let mut value = metadata_json();
        value["token"] = SECRET.into();
        value["replaced_token_id"] = "33333333-3333-4333-8333-333333333333".into();
        let created: CreatedAccessTokenDto =
            serde_json::from_value(value).expect("created decodes");
        assert_eq!(created.token, SECRET);
        assert!(created.replaced_token_id.is_some());
        let debug = format!("{created:?}");
        assert!(!debug.contains("SECRET"), "Debug output leaked the secret");
        assert!(debug.contains("<redacted>"));
        let pretty = format!("{created:#?}");
        assert!(!pretty.contains("SECRET"));
    }
}

/// Admin users list item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminUserSummary {
    pub id: String,
    pub identifier: String,
    pub identity_source: IdentitySource,
    /// Reports the effective role across all grant sources.
    pub role: Option<Role>,
    pub enabled: bool,
    /// Reports effective environments, independently of editable local grants.
    pub environments: Vec<String>,
    /// Contains source metadata; absence disables grant editing on older servers.
    #[serde(default)]
    pub grant_sources: Option<AdminUserGrantSources>,
    pub updated_at: DateTime<Utc>,
}

/// Separates independent local, IdP-managed, and unresolved legacy grants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminUserGrantSources {
    /// Lists every independently assigned local role.
    pub local_roles: Vec<Role>,
    /// Lists independently assigned local environments.
    pub local_environments: Vec<String>,
    /// Lists every IdP-managed role.
    pub oidc_roles: Vec<Role>,
    /// Lists IdP-managed environments.
    pub oidc_environments: Vec<String>,
    /// Lists roles whose ownership requires explicit classification.
    pub legacy_roles: Vec<Role>,
    /// Lists environments whose ownership requires explicit classification.
    pub legacy_environments: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentitySource {
    LocalManaged,
    OidcDerived,
}

/// Audit event action classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// A system's agent public key was replaced (TASK-435).
    SystemKeyRotated,
    SessionInvalidated,
    CveScanRequested,
    BuilderRotateKey,
    FlakeSync,
    EvalCancel,
    CacheCreate,
    PolicyEdit,
    UserCreate,
    SystemRollback,
    AuthLogin,
    AuthLoginDenied,
    BuildComplete,
    CveAccept,
    SystemDeploy,
    /// An owner created an access token.
    AccessTokenCreated,
    /// An owner replaced an access token; the old token is revoked.
    AccessTokenRotated,
    /// An owner revoked an access token.
    AccessTokenRevoked,
    /// Authorization denied an MCP write tool call of an access token.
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
    #[serde(other)]
    Unknown,
}

/// Admin audit log entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub actor: Option<String>,
    pub action: AuditAction,
    pub target: String,
    pub source: String,
    /// Access token through which an agent acted. `None` for browser and
    /// server actions, and for servers that do not send the field.
    #[serde(default)]
    pub access_token_id: Option<Uuid>,
    /// `true` when an agent acted through an access token. The server keeps
    /// it `true` after the token is deleted, when `access_token_id` is `None`.
    #[serde(default)]
    pub via_agent: bool,
    /// Token name recorded for the action, or `None` when the server no
    /// longer knows it.
    #[serde(default)]
    pub access_token_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OidcGroupMapping {
    pub id: String,
    pub group_name: String,
    pub role: Option<Role>,
    pub environments: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminUpsertOidcMappingRequest {
    pub group_name: String,
    pub role: Option<Role>,
    pub environments: Vec<String>,
}

/// Query parameters for admin audit event listing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminAuditEventsParams {
    pub actor: Option<String>,
    pub action: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

/// Request payload for creating a local admin-managed user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminCreateUserRequest {
    pub email: String,
    pub display_name: Option<String>,
    pub password: Option<String>,
    pub role: Role,
    pub environments: Vec<String>,
}

/// Updates account fields and explicitly selected local grant categories.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdminUpdateUserRequest {
    /// Replaces local/unresolved roles only when grant editing is explicit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// Updates account availability when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Replaces local/unresolved environments; an empty vector removes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<String>>,
    /// Resets the password when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Marks an intentional local grant mutation; omitted for account-only edits.
    #[serde(default, skip_serializing_if = "is_false")]
    pub edit_local_grants: bool,
    /// Removes local roles while preserving IdP and unresolved legacy roles.
    #[serde(default, skip_serializing_if = "is_false")]
    pub clear_local_role: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Reports whether one server-derived setup coach step is complete.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetupWizardStepStatus {
    /// Indicates whether at least one qualifying entity exists.
    pub complete: bool,
    /// Gives the number of qualifying persisted records or lineages for the step.
    pub count: i64,
}

/// Reports administrator setup coach progress derived from persisted state.
///
/// Optional coach fields preserve compatibility with the legacy six-step API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub policy: Option<SetupWizardStepStatus>,
    /// Reports compliance bundle lineage progress.
    #[serde(default)]
    pub bundle: Option<SetupWizardStepStatus>,
    /// Reports POA&M progress across all lifecycle states.
    #[serde(default)]
    pub poam: Option<SetupWizardStepStatus>,
    /// Indicates whether the original five infrastructure steps are complete.
    pub all_required_complete: bool,
    /// Indicates whether all nine setup coach steps are complete.
    #[serde(default)]
    pub all_coach_steps_complete: Option<bool>,
}

#[cfg(test)]
mod setup_wizard_tests {
    use super::*;

    #[test]
    fn older_setup_progress_preserves_absent_new_steps() {
        let progress: SetupWizardProgressResponse = serde_json::from_value(serde_json::json!({
            "dismissed": false,
            "agent_acknowledged": true,
            "environment": { "complete": true, "count": 1 },
            "flake": { "complete": true, "count": 1 },
            "builder": { "complete": true, "count": 1 },
            "cache": { "complete": true, "count": 1 },
            "system": { "complete": true, "count": 1 },
            "all_required_complete": true
        }))
        .expect("older setup progress should deserialize");

        assert_eq!(progress.policy, None);
        assert_eq!(progress.bundle, None);
        assert_eq!(progress.poam, None);
        assert_eq!(progress.all_coach_steps_complete, None);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupWizardDismissRequest {
    pub dismissed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupWizardAcknowledgeAgentRequest {
    pub acknowledged: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// Development Auth DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Request payload for dev mode login.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevLoginRequest {
    pub email: String,
}

/// Response from dev mode login endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevLoginResponse {
    pub user_id: String,
    pub email: String,
    pub display_name: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Local Auth DTOs
// ─────────────────────────────────────────────────────────────────────────────

/// Request payload for local login.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalLoginRequest {
    pub username: String,
    pub password: String,
}

/// Response from local login endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalLoginResponse {
    pub user_id: String,
    pub username: String,
    pub email: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Error Response
// ─────────────────────────────────────────────────────────────────────────────

/// Standard error envelope for API error responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Builder Management
// ─────────────────────────────────────────────────────────────────────────────

/// Builder status
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuilderStatus {
    #[serde(alias = "Active")]
    Active,
    #[serde(alias = "Inactive")]
    Inactive,
    #[serde(alias = "Offline")]
    Offline,
    #[serde(alias = "Draining")]
    Draining,
}

impl BuilderStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Active => "running",
            Self::Inactive => "paused",
            Self::Offline => "offline",
            Self::Draining => "draining",
        }
    }

    pub fn color_class(&self) -> &'static str {
        match self {
            Self::Active => "text-emerald-400",
            Self::Inactive => "text-amber-400",
            Self::Offline => "text-red-400",
            Self::Draining => "text-blue-400",
        }
    }

    pub fn bg_class(&self) -> &'static str {
        match self {
            Self::Active => "bg-emerald-500/10",
            Self::Inactive => "bg-amber-500/10",
            Self::Offline => "bg-red-500/10",
            Self::Draining => "bg-blue-500/10",
        }
    }

    pub fn dot_class(&self) -> &'static str {
        match self {
            Self::Active => "bg-emerald-400",
            Self::Inactive => "bg-amber-400",
            Self::Offline => "bg-red-400",
            Self::Draining => "bg-blue-400",
        }
    }

    /// JSX-compatible chip class matching BuildersView.jsx
    pub fn chip_class(&self) -> &'static str {
        match self {
            Self::Active => "chip-healthy",
            Self::Inactive => "chip-warning",
            Self::Offline => "chip-critical",
            Self::Draining => "chip-info",
        }
    }

    /// JSX-compatible dot color matching BuildersView.jsx
    pub fn dot_color(&self) -> &'static str {
        match self {
            Self::Active => "#34d399",
            Self::Inactive => "#fbbf24",
            Self::Offline => "#f87171",
            Self::Draining => "#60a5fa",
        }
    }
}

/// Builder assigned environment info
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BuilderEnvironmentInfo {
    pub name: String,
    pub color_hex: String,
}

/// Builder summary for list view
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BuilderSummary {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub arch: String,
    pub status: BuilderStatus,
    pub max_cpu_cores: Option<i32>,
    pub max_memory_mb: Option<i32>,
    pub max_concurrent_jobs: i32,
    pub enabled: bool,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub assigned_environment_count: i32,
    #[serde(default)]
    pub active_jobs: i32,
    #[serde(default)]
    pub queued_jobs: i32,
    #[serde(default)]
    pub assigned_environments: Vec<BuilderEnvironmentInfo>,
    pub public_key_fingerprint: String,
    pub registered: bool,
    #[serde(default)]
    pub load_avg: Option<f64>,
    #[serde(default)]
    pub completed_24h: i32,
    #[serde(default)]
    pub failed_24h: i32,
}

/// Full builder details
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuilderDetail {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub arch: String,
    pub public_key: String,
    #[serde(default)]
    pub public_key_fingerprint: String,
    pub status: BuilderStatus,
    pub max_cpu_cores: Option<i32>,
    pub max_memory_mb: Option<i32>,
    pub max_concurrent_jobs: i32,
    pub enabled: bool,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub assigned_environment_ids: Vec<Uuid>,
}

/// Response returned when creating a builder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuilderCreatedResponse {
    pub builder: BuilderDetail,
    #[serde(default)]
    pub private_key: Option<String>,
    #[serde(default)]
    pub assigned_environment_ids: Vec<Uuid>,
}

/// Create builder request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateBuilderRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default = "default_arch")]
    pub arch: String,
    pub public_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cpu_cores: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_jobs: Option<i32>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub environment_ids: Vec<Uuid>,
}

fn default_arch() -> String {
    "x86_64-linux".to_string()
}

fn default_enabled() -> bool {
    true
}

/// Update builder request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateBuilderRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<BuilderStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cpu_cores: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_memory_mb: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_jobs: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Update builder environments request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateBuilderEnvironmentsRequest {
    pub environment_ids: Vec<Uuid>,
}

/// Update builder public key request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateBuilderPublicKeyRequest {
    pub public_key: String,
}

/// Builder metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuilderMetrics {
    pub id: i64,
    pub builder_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub cpu_usage_percent: f64,
    pub memory_usage_mb: i64,
    pub system_cpu_usage_percent: Option<f64>,
    pub system_memory_total_mb: Option<i64>,
    pub system_memory_used_mb: Option<i64>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Cache Management
// ─────────────────────────────────────────────────────────────────────────────

/// Cache destination configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CacheDestination {
    pub id: i32,
    pub name: String,
    pub cache_type: String,
    pub push_to: Option<String>,
    pub enabled: bool,
    pub signing_key_path: Option<String>,
    pub compression: Option<String>,
    pub s3_region: Option<String>,
    pub s3_profile: Option<String>,
    pub s3_access_key_id: Option<String>,
    pub s3_secret_access_key: Option<String>,
    pub s3_session_token: Option<String>,
    pub s3_endpoint_url: Option<String>,
    pub attic_token: Option<String>,
    pub attic_cache_name: Option<String>,
    pub attic_public_key: Option<String>,
    pub attic_ignore_upstream_cache_filter: Option<bool>,
    pub attic_jobs: Option<i32>,
    /// Indicates an active Attic token without exposing stored material.
    #[serde(default)]
    pub attic_token_configured: bool,
    /// Indicates a complete active S3 access-key identity.
    #[serde(default)]
    pub s3_credentials_configured: bool,
    /// Indicates an active S3 session token without exposing its value.
    #[serde(default)]
    pub s3_session_token_configured: bool,
    /// Indicates retained HTTP Basic credentials in the server-only URL.
    #[serde(default)]
    pub http_basic_auth_configured: bool,
    /// Indicates a legacy credential query that requires explicit migration.
    #[serde(default)]
    pub legacy_query_credentials_configured: bool,
    /// HTTPS write API URL; `push_to` remains the independent read URL.
    pub niks3_server_url: Option<String>,
    /// Trusted Nix signing keys for reads, including rotation overlap.
    #[serde(default)]
    pub niks3_public_keys: Vec<String>,
    /// Selected write authentication: `token` or `mtls`.
    pub niks3_write_auth_mode: Option<String>,
    /// Redacted write token; GET responses never populate this field.
    pub niks3_auth_token: Option<String>,
    /// Public PEM write client certificate.
    pub niks3_write_client_cert: Option<String>,
    /// Redacted write private key; GET responses never populate this field.
    pub niks3_write_client_key: Option<String>,
    /// Optional PEM trust anchor for the write server.
    pub niks3_write_ca_cert: Option<String>,
    /// Selected read authentication: `none`, `basic` or `mtls`.
    pub niks3_read_auth_mode: Option<String>,
    /// Public PEM read client certificate.
    pub niks3_read_client_cert: Option<String>,
    /// Redacted read private key; GET responses never populate this field.
    pub niks3_read_client_key: Option<String>,
    /// Optional PEM trust anchor for the read server.
    pub niks3_read_ca_cert: Option<String>,
    /// Indicates an existing write token without exposing its value.
    #[serde(default)]
    pub niks3_write_token_configured: bool,
    /// Indicates an existing complete write mTLS identity.
    #[serde(default)]
    pub niks3_write_mtls_configured: bool,
    /// Indicates an existing complete read mTLS identity.
    #[serde(default)]
    pub niks3_read_mtls_configured: bool,
    /// Indicates an active complete Basic read identity without returning either value.
    #[serde(default)]
    pub niks3_read_basic_configured: bool,
    pub parallel_uploads: Option<i32>,
    pub max_retries: Option<i32>,
    pub retry_delay_seconds: Option<i64>,
    pub push_timeout_seconds: Option<i64>,
    pub force_repush: Option<bool>,
    pub require_sigs: Option<bool>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

/// Classifies a request-local cache inventory observation.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheMetricsStatus {
    /// Contains provider-reported values with explicit measurement bases.
    Available,
    /// Indicates that the provider has no supported cheap inventory totals.
    Unsupported,
    /// Indicates that an observation could not be made.
    Unavailable,
    /// Indicates invalid configuration or invalid provider metadata.
    Error,
    /// Represents an unrecognized status without granting evidence to values.
    #[serde(other)]
    Unknown,
}

/// Contains a credential-free observation from `GET /caches/:id/metrics`.
/// Values are not persisted. Count and byte meanings depend on their explicit
/// bases. Logical bytes are not physical usage or capacity. Attic inventory does
/// not verify integrity or download availability. Missing values remain unknown.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CacheStorageMetrics {
    /// Classifies the observation; values are usable only when available.
    pub status: CacheMetricsStatus,
    /// Contains a reason code; presentation must map it to static explanations.
    pub reason_code: String,
    /// Contains the logical byte total for the reported basis, including zero.
    pub storage_bytes: Option<u64>,
    /// Identifies `reported_logical` (Niks3) or `uncompressed_nar_bytes` (Attic).
    /// Attic sums per-path NAR sizes, including repeated deduplicated bytes.
    pub storage_bytes_basis: Option<String>,
    /// Contains live tracked objects (Niks3) or cached Nix paths (Attic).
    pub object_count: Option<u64>,
    /// Identifies `live_tracked_objects` or `cached_nix_paths` respectively.
    pub object_count_basis: Option<String>,
    /// Contains Attic's cached Nix path count, equal to its compatibility object
    /// count. Niks3 returns null; tracked objects must not substitute for paths.
    pub path_count: Option<u64>,
    /// Contains the server's UTC observation time, not an upstream measurement time.
    pub measured_at: Option<DateTime<Utc>>,
}

/// Create cache destination request
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateCacheDestination {
    pub name: String,
    pub cache_type: String,
    pub push_to: Option<String>,
    pub enabled: Option<bool>,
    pub signing_key_path: Option<String>,
    pub compression: Option<String>,
    pub s3_region: Option<String>,
    pub s3_profile: Option<String>,
    pub s3_access_key_id: Option<String>,
    pub s3_secret_access_key: Option<String>,
    pub s3_session_token: Option<String>,
    pub s3_endpoint_url: Option<String>,
    pub attic_token: Option<String>,
    pub attic_cache_name: Option<String>,
    pub attic_public_key: Option<String>,
    pub attic_ignore_upstream_cache_filter: Option<bool>,
    pub attic_jobs: Option<i32>,
    pub parallel_uploads: Option<i32>,
    pub max_retries: Option<i32>,
    pub retry_delay_seconds: Option<i64>,
    pub push_timeout_seconds: Option<i64>,
    pub force_repush: Option<bool>,
    pub require_sigs: Option<bool>,
    pub environment_ids: Option<Vec<Uuid>>,
    /// HTTPS write API URL, separate from the read URL in `push_to`.
    pub niks3_server_url: Option<String>,
    /// Nonempty trusted Nix signing keys.
    #[serde(default)]
    pub niks3_public_keys: Vec<String>,
    /// Required Niks3 write mode: `token` or `mtls`.
    pub niks3_write_auth_mode: Option<String>,
    /// Plaintext replacement token, sent only in authenticated Save bodies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_auth_token: Option<String>,
    /// PEM write client certificate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_cert: Option<String>,
    /// PEM write private key, encrypted by the server on save.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_key: Option<String>,
    /// Optional PEM write server trust anchor.
    /// Preserves raw delimiter columns until server validation and normalization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_ca_cert: Option<String>,
    /// Required Niks3 read mode: `none`, `basic` or `mtls`.
    pub niks3_read_auth_mode: Option<String>,
    /// PEM read client certificate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_client_cert: Option<String>,
    /// PEM read private key, encrypted by the server on save.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_client_key: Option<String>,
    /// Optional PEM read server trust anchor.
    /// Preserves raw delimiter columns until server validation and normalization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_ca_cert: Option<String>,
    /// Supplies a replacement Basic read username only with its password.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_basic_username: Option<String>,
    /// Supplies a Basic password; allowed whitespace is preserved verbatim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_basic_password: Option<String>,
    /// Selects a non-mutating Niks3 test plane; Save omits this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_scope: Option<Niks3ProbeScope>,
}

/// Update cache destination request
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateCacheDestination {
    pub name: Option<String>,
    pub cache_type: Option<String>,
    pub push_to: Option<String>,
    pub enabled: Option<bool>,
    pub signing_key_path: Option<String>,
    pub compression: Option<String>,
    pub s3_region: Option<String>,
    pub s3_profile: Option<String>,
    /// Replaces the S3 access key ID; omission retains the configured identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_access_key_id: Option<String>,
    /// Replaces the S3 secret access key; omission retains stored material.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_secret_access_key: Option<String>,
    /// Retains the session token when omitted; an empty replacement clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_session_token: Option<String>,
    pub s3_endpoint_url: Option<String>,
    /// Replaces the Attic token; omission retains the configured token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attic_token: Option<String>,
    pub attic_cache_name: Option<String>,
    pub attic_public_key: Option<String>,
    pub attic_ignore_upstream_cache_filter: Option<bool>,
    pub attic_jobs: Option<i32>,
    pub parallel_uploads: Option<i32>,
    pub max_retries: Option<i32>,
    pub retry_delay_seconds: Option<i64>,
    pub push_timeout_seconds: Option<i64>,
    pub force_repush: Option<bool>,
    pub require_sigs: Option<bool>,
    pub environment_ids: Option<Vec<Uuid>>,
    /// Replaces the HTTPS write API URL.
    pub niks3_server_url: Option<String>,
    /// Replaces trusted signing keys when nonempty.
    #[serde(default)]
    pub niks3_public_keys: Vec<String>,
    /// Selects write mode; mode changes clear the previous identity atomically.
    pub niks3_write_auth_mode: Option<String>,
    /// Replaces the token; omission preserves the configured token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_auth_token: Option<String>,
    /// Replaces the write client certificate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_cert: Option<String>,
    /// Replaces the write private key; omission preserves it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_key: Option<String>,
    /// Replaces the write trust anchor; omission preserves it.
    /// Must preserve raw text because trimming can change the Go root set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_ca_cert: Option<String>,
    /// Selects read mode; `none` clears the read identity atomically.
    pub niks3_read_auth_mode: Option<String>,
    /// Replaces the read client certificate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_client_cert: Option<String>,
    /// Replaces the read private key; omission preserves it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_client_key: Option<String>,
    /// Replaces the read trust anchor; omission preserves it.
    /// Must preserve raw text because trimming can change the Go root set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_ca_cert: Option<String>,
    /// Explicitly clears the token; incompatible with a simultaneous replacement.
    #[serde(default)]
    pub clear_niks3_auth_token: bool,
    /// Explicitly clears the write key when changing authentication mode.
    #[serde(default)]
    pub clear_niks3_write_client_key: bool,
    /// Explicitly clears the read key when changing to public reads.
    #[serde(default)]
    pub clear_niks3_read_client_key: bool,
    /// Removes the custom write CA and restores system trust.
    #[serde(default)]
    pub clear_niks3_write_ca_cert: bool,
    /// Removes the custom read CA and restores system trust.
    #[serde(default)]
    pub clear_niks3_read_ca_cert: bool,
    /// Replaces the Basic username as part of an atomic read-identity pair.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_basic_username: Option<String>,
    /// Replaces the Basic password; omission retains it on the same authority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_read_basic_password: Option<String>,
    /// Selects a non-mutating Niks3 test plane; Save omits this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_scope: Option<Niks3ProbeScope>,
}

/// Selects the independently tested Niks3 plane without granting Save permission.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Niks3ProbeScope {
    /// Tests write metadata and protected API route/method access with the
    /// selected write identity. Does not upload, sign or publish objects.
    Write,
    /// Tests the read endpoint and selected read identity only.
    Read,
    /// Tests both planes using the complete configuration.
    All,
}

/// Supplies write-only discovery transport; tokens and read identities are excluded.
/// Private keys are sent only in authenticated request bodies, never diagnostics.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Niks3DiscoverRequest {
    /// HTTPS write API URL without userinfo, queries or fragments.
    pub server_url: String,
    /// Selects mTLS explicitly; omitted fields retain public URL-only discovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_auth_mode: Option<String>,
    /// Contains the draft client certificate chain for mTLS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_cert: Option<String>,
    /// Contains the draft private key for mTLS; GET never supplies it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_client_key: Option<String>,
    /// Contains an optional raw server trust bundle for server-side validation.
    /// Must preserve delimiter columns because trimming can change the root set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub niks3_write_ca_cert: Option<String>,
}

/// Identifies an allowlisted cache probe without preserving unknown wire text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheProbeKind {
    /// Reads the canonical named Attic cache-config API.
    AtticCacheConfig,
    /// Represents an unsupported probe kind; its evidence cannot prove access.
    #[serde(other)]
    Unknown,
}

/// Identifies the observed stage of a named-cache read probe.
/// A completed read does not establish upload authorization.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheProbeStage {
    /// Rejects the configured target before network access.
    TargetPolicy,
    /// Fails to resolve the configured server.
    Dns,
    /// Fails verified TLS setup or connectivity; no finer cause is asserted.
    Transport,
    /// Receives an upstream access denial; cache existence remains unresolved.
    Authentication,
    /// Receives a recognized named-cache-not-found response.
    CacheNotFound,
    /// Receives unexpected status or invalid cache-config metadata.
    Response,
    /// Validates successful named-cache configuration metadata.
    Complete,
    /// Represents unsupported stage text without exposing that text.
    #[serde(other)]
    Unknown,
}

/// Classifies the safe policy errors accepted by the Attic probe parser.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CacheProbePolicyError {
    /// Rejects local configuration or configured-target policy.
    InvalidCacheTestConfig,
    /// Rejects a legacy credential query before network access.
    LegacyQueryCredentialsUnsupported,
    /// Represents an unsupported error code; it must remain an API error.
    #[serde(other)]
    Unknown,
}

/// Reports non-mutating connectivity checks; absent authorization is untested.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CacheCredentialTestResult {
    /// Legacy aggregate result; does not establish cache write permission.
    #[serde(alias = "success")]
    pub ok: bool,
    /// Optional HTTP response code from the probe.
    pub status_code: Option<u16>,
    /// Untrusted legacy prose; presentation must use local diagnostic constants.
    pub message: String,
    /// Optional diagnostic classification; unknown values have no display authority.
    /// Missing codes preserve compatibility with older servers.
    #[serde(default)]
    pub diagnostic_code: Option<String>,
    /// Preserves the per-write outcome when aggregate discovery or read guidance
    /// differs. Decoding retains only recognized write diagnostic constants.
    /// Presentation also requires [`Niks3ProbeScope::Write`] or
    /// [`Niks3ProbeScope::All`]; codes never replace boolean evidence.
    #[serde(default, deserialize_with = "deserialize_write_probe_diagnostic")]
    pub write_probe_diagnostic_code: Option<String>,
    /// Untrusted endpoint metadata; probe presentation must not display this URL.
    pub tested_url: Option<String>,
    /// Identifies the typed probe; omission preserves older server compatibility.
    #[serde(default)]
    pub probe_kind: Option<CacheProbeKind>,
    /// Identifies the observed stage, never an inferred upstream error cause.
    #[serde(default)]
    pub stage: Option<CacheProbeStage>,
    /// Reports validated named-cache read access; omission means untested.
    #[serde(default)]
    pub cache_access_valid: Option<bool>,
    /// Reports native Attic visibility after complete named-cache validation.
    /// Missing evidence means unknown, never public. This response-only field
    /// does not describe configured credentials or establish write permission.
    #[serde(default)]
    pub cache_is_public: Option<bool>,
    /// Confirms token acceptance for a private cache read only.
    /// Public success and missing evidence do not establish token validity.
    #[serde(default)]
    pub token_auth_valid: Option<bool>,
    /// Contains an allowlisted classification for a structured HTTP 400 result.
    #[serde(default)]
    pub error: Option<CacheProbePolicyError>,
    /// Whether the Niks3 API responded.
    pub server_reachable: Option<bool>,
    /// Whether the public cache configuration passed validation.
    pub discovery_valid: Option<bool>,
    /// Contains the legacy Niks3 alias for protected write API route access.
    /// Does not establish upload or publication; `None` means untested.
    pub write_auth_valid: Option<bool>,
    /// Whether the independently authenticated read endpoint responded.
    pub read_endpoint_reachable: Option<bool>,
    /// Whether trusted signing keys were found.
    pub signing_keys_found: Option<bool>,
    /// Identifies the selected Niks3 probe plane; missing evidence stays untested.
    #[serde(default)]
    pub probe_scope: Option<Niks3ProbeScope>,
    /// Reports access to the probed write API route and method.
    /// Only `Some(true)` establishes API access. This field does not validate
    /// S3 upload, signing, or object publication; absence means untested.
    #[serde(default)]
    pub write_api_reachable: Option<bool>,
    /// Reports explicitly observed authentication for the probed write API.
    /// Metadata discovery and configured flags cannot establish this result.
    #[serde(default)]
    pub write_authn_valid: Option<bool>,
    /// Reports authorization for the probed write API route and method.
    /// This result does not establish successful object publication.
    #[serde(default)]
    pub write_authorization_valid: Option<bool>,
    /// Reports selected read endpoint access, not write readiness.
    #[serde(default)]
    pub read_access_valid: Option<bool>,
    /// Reports whether a configured signing key matches a key Niks3 advertises.
    /// `Some(true)` means a match and `Some(false)` means no overlap. `None`
    /// means not verified, as in the Read test, which cannot obtain advertised
    /// keys. Key format validity and artifact signature verification are
    /// separate assertions that this field does not report.
    #[serde(default)]
    pub signing_keys_valid: Option<bool>,
}

/// Returns local guidance for an exact allowlisted cache diagnostic code.
///
/// Codes are hints, not authentication or write-authorization evidence. Unknown,
/// decorated, or differently cased codes return `None`. Server prose and URLs
/// must never be used as a fallback.
pub fn cache_diagnostic_message(code: &str) -> Option<&'static str> {
    Some(match code {
        "ca_bundle_framing_invalid" => {
            "Server CA bundle framing is invalid. Check the PEM begin and end markers."
        }
        "ca_certificate_invalid" => {
            "Server CA bundle contains an invalid certificate. Check the certificate encoding."
        }
        "ca_bundle_content_unsupported" => {
            "Server CA bundle contains unsupported content. Use supported certificate PEM blocks."
        }
        "ca_bundle_trust_ambiguous" => {
            "Server CA bundle trust is ambiguous. Use an unambiguous certificate trust bundle."
        }
        "ca_bundle_empty" => {
            "Server CA bundle contains no certificates. Supply a certificate bundle or select system trust."
        }
        "ca_bundle_too_large" => {
            "Server CA bundle exceeds the supported size limit. Use a smaller certificate bundle."
        }
        "client_identity_invalid" => {
            "Client identity is invalid. Check the client certificate and matching private key."
        }
        "client_certificate_invalid" => {
            "Client certificate is invalid. Use a certificate-only chain with the leaf certificate first."
        }
        "client_private_key_invalid" => {
            "Client private key is invalid. Use exactly one supported unencrypted PEM private key."
        }
        "client_identity_mismatch" => {
            "Client identity does not match. The private key must match the first certificate in the client chain."
        }
        "tls_verification_failed" => {
            "TLS verification failed. Check server certificate trust and the selected client identity."
        }
        "dns_or_connection_failed" => {
            "DNS resolution or connection failed. Check the endpoint, DNS and connectivity."
        }
        "http_response_failed" => {
            "The endpoint returned an unsuccessful HTTP response. Check endpoint access and proxy configuration."
        }
        "invalid_niks3_metadata" => {
            "Niks3 metadata is invalid. Check the API endpoint and published cache configuration."
        }
        "signing_key_mismatch" => {
            "Configured signing public key does not match the signing keys advertised by Niks3."
        }
        "target_policy_rejected" => {
            "Target policy rejected the endpoint. Ask an administrator to review the permitted target policy."
        }
        "probe_timeout" => {
            "The cache probe timed out. Check endpoint availability and connectivity, then retry."
        }
        "token_rejected" => {
            "The write API rejected the selected token. Check the token and API endpoint."
        }
        "mtls_subject_rejected" => {
            "The write API rejected the selected client identity. Check the certificate and permitted identity."
        }
        "proxy_access_denied" => {
            "The proxy denied API access. Check its access policy for the selected identity."
        }
        "method_rejected" => {
            "The write API rejected the probe method. Check proxy routing and the supported API contract."
        }
        "route_unsupported" => {
            "The endpoint did not establish the supported write API contract. Check the API URL and proxy routes."
        }
        "unexpected_write_response" => {
            "The write API returned an unexpected probe response. Upload and publication remain untested."
        }
        "probe_response_too_large" => {
            "The probe response exceeded the supported size limit. API access and publication are not established by an oversized response."
        }
        "write_credentials_missing" => {
            "Write credentials are missing. Select a stored credential or enter a complete replacement. The write endpoint was not contacted."
        }
        "write_credentials_invalid" => {
            "Write credentials failed local validation. Check the token format or client identity. The write endpoint was not contacted; this is not an upstream credential rejection."
        }
        "auth_control_inconclusive" => {
            "The credential-omission control was inconclusive. API authentication and authorization are not established by metadata access."
        }
        "write_route_verified" => {
            "Protected write API route and method access was verified. S3 upload, signing and object publication remain untested."
        }
        "write_route_verified_certificate_gate" => {
            "The selected session reached the protected write API route, and transport rejected the certificate-omission control. Native Go subject enforcement is not proved. S3 upload, signing and object publication remain untested."
        }
        "read_access_verified" => {
            "Read endpoint access was verified. This does not establish write API access, upload or publication."
        }
        "probe_failed" => CACHE_PROBE_FAILURE_MESSAGE,
        _ => return None,
    })
}

/// Contains generic local guidance when a cache probe has no recognized code.
pub const CACHE_PROBE_FAILURE_MESSAGE: &str = "Test failed. Review the selected endpoint, identity, server trust and permitted target policy.";

// SECURITY: Read-only success and aggregate metadata diagnostics cannot be
// presented as per-write outcomes. Retain shared transport/identity failures,
// but never arbitrary upstream prose or an unsupported successful-read code.
fn write_probe_diagnostic_message(code: &str) -> Option<&'static str> {
    match code {
        "token_rejected"
        | "mtls_subject_rejected"
        | "proxy_access_denied"
        | "method_rejected"
        | "route_unsupported"
        | "auth_control_inconclusive"
        | "unexpected_write_response"
        | "probe_response_too_large"
        | "write_route_verified"
        | "write_route_verified_certificate_gate"
        | "write_credentials_missing"
        | "write_credentials_invalid"
        | "ca_bundle_framing_invalid"
        | "ca_certificate_invalid"
        | "ca_bundle_content_unsupported"
        | "ca_bundle_trust_ambiguous"
        | "ca_bundle_empty"
        | "ca_bundle_too_large"
        | "client_identity_invalid"
        | "client_certificate_invalid"
        | "client_private_key_invalid"
        | "client_identity_mismatch"
        | "tls_verification_failed"
        | "dns_or_connection_failed"
        | "http_response_failed"
        | "target_policy_rejected"
        | "probe_timeout"
        | "probe_failed" => cache_diagnostic_message(code),
        _ => None,
    }
}

fn deserialize_write_probe_diagnostic<'de, D>(decoder: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(decoder)?;
    Ok(value
        .as_str()
        .filter(|code| write_probe_diagnostic_message(code).is_some())
        .map(str::to_owned))
}

impl CacheCredentialTestResult {
    /// Returns allowlisted local guidance for the response's write-plane outcome.
    ///
    /// A write-only response may use its aggregate code for older servers. An
    /// all-plane response requires the explicit per-write code because read or
    /// discovery failure can replace the aggregate diagnostic. Read-only and
    /// missing-scope responses return `None`. Guidance never establishes evidence;
    /// callers must render the nullable write booleans independently.
    pub fn write_probe_diagnostic(&self) -> Option<&'static str> {
        match self.probe_scope {
            Some(Niks3ProbeScope::Write) => self
                .write_probe_diagnostic_code
                .as_deref()
                .and_then(write_probe_diagnostic_message)
                .or_else(|| {
                    self.diagnostic_code
                        .as_deref()
                        .and_then(write_probe_diagnostic_message)
                }),
            Some(Niks3ProbeScope::All) => self
                .write_probe_diagnostic_code
                .as_deref()
                .and_then(write_probe_diagnostic_message),
            _ => None,
        }
    }

    /// Returns static failure guidance without displaying untrusted response prose.
    ///
    /// The caller must use the individual evidence fields for probe outcomes.
    /// This message never establishes authentication or write authorization.
    pub fn failure_message(&self) -> &'static str {
        self.diagnostic_code
            .as_deref()
            .and_then(cache_diagnostic_message)
            .unwrap_or(CACHE_PROBE_FAILURE_MESSAGE)
    }
}

/// Contains public Niks3 discovery metadata; discovery does not save a cache.
#[derive(Clone, Deserialize, PartialEq)]
pub struct Niks3Discovery {
    /// Canonical HTTPS write API URL.
    pub server_url: String,
    /// Independent HTTPS Nix read URL.
    pub substituter_url: String,
    /// Published trusted Nix signing keys.
    pub public_keys: Vec<String>,
    /// Advertised OIDC audience; external providers are not initially supported.
    pub oidc_audience: Option<String>,
}

/// Cache push job status and details
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CachePushJob {
    pub id: i32,
    pub derivation_id: i32,
    pub status: String,
    pub store_path: Option<String>,
    pub scheduled_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    pub error_message: Option<String>,
    pub push_size_bytes: Option<i64>,
    pub push_duration_ms: Option<i32>,
    pub cache_destination: Option<String>,
}

/// Bulk job action request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkJobAction {
    pub job_ids: Vec<i32>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Admin Config Health DTOs — GET /api/v1/admin/config-health
// ─────────────────────────────────────────────────────────────────────────────

/// A single pipeline readiness check result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigHealthCheck {
    /// Stable identifier for this check (e.g. `"no_flakes"`).
    pub id: String,
    /// Whether this check passed (no issue detected).
    pub passed: bool,
    /// Human-readable description shown when the check fails.
    pub message: String,
    /// URL path the admin can navigate to in order to resolve the issue.
    pub action_url: String,
}

/// Top-level response for `GET /api/v1/admin/config-health`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigHealthResponse {
    pub has_flakes: bool,
    pub has_environments: bool,
    pub has_builders: bool,
    pub has_cache_destinations: bool,
    /// Total number of failing checks.
    pub total_issues: u32,
    /// Per-check details for all pipeline readiness checks.
    pub checks: Vec<ConfigHealthCheck>,
}

/// Runtime database information displayed in Admin → Server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatabaseRuntimeInfo {
    pub status: String,
    pub name: String,
    pub size: String,
    pub server_version: String,
}

/// Runtime server/build information displayed in Admin → Server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// MCP server status displayed in Admin → Server (`GET /admin/mcp/status`).
///
/// The server derives every value from its declarative NixOS configuration
/// and the access-token store. The UI displays the values and never changes
/// them. Every field except `enabled` uses `#[serde(default)]`, so a server
/// that omits a field still renders the card; an absent count or lifetime
/// decodes to `None` and displays as "Not reported", never as zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatusResponse {
    /// `true` when `services.crystal-forge.server.mcp` enables the endpoint.
    pub enabled: bool,
    /// Configured external MCP URL. `None` when the deployment does not
    /// configure one; the UI MUST NOT derive a URL from the browser location.
    #[serde(default)]
    pub public_url: Option<String>,
    /// MCP protocol versions that the server accepts.
    #[serde(default)]
    pub protocol_versions: Vec<String>,
    /// MCP transport, for example `streamable-http`.
    #[serde(default)]
    pub transport: String,
    /// Credential type that the endpoint accepts.
    #[serde(default)]
    pub authentication: String,
    /// User login source of this deployment: `oidc` or `local`.
    #[serde(default)]
    pub login_source: String,
    /// Supported feature phase, for example `read-only`.
    #[serde(default)]
    pub phase: String,
    /// Names of the MCP tools that the server exposes.
    #[serde(default)]
    pub tools: Vec<String>,
    /// `true` when the server accepts access-token issuance and use.
    #[serde(default)]
    pub access_tokens_enabled: bool,
    /// Longest access-token lifetime the server accepts, in days.
    #[serde(default)]
    pub max_token_lifetime_days: Option<u32>,
    /// Number of active (not revoked, not expired) access tokens.
    #[serde(default)]
    pub active_token_count: Option<u64>,
    /// Security health warnings that apply to the MCP configuration.
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod mcp_status_dto_tests {
    use super::*;

    #[test]
    fn mcp_status_decodes_full_payload() {
        let status: McpServerStatusResponse = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "public_url": "https://forge.example.com/mcp",
            "protocol_versions": ["2025-06-18", "2025-03-26"],
            "transport": "streamable-http",
            "authentication": "access_token",
            "login_source": "oidc",
            "phase": "read-only",
            "tools": ["list_cves", "get_cve_detail"],
            "access_tokens_enabled": true,
            "max_token_lifetime_days": 90,
            "active_token_count": 3,
            "warnings": ["public_url uses http"]
        }))
        .unwrap();
        assert!(status.enabled);
        assert_eq!(
            status.public_url.as_deref(),
            Some("https://forge.example.com/mcp")
        );
        assert_eq!(status.protocol_versions, ["2025-06-18", "2025-03-26"]);
        assert_eq!(status.transport, "streamable-http");
        assert_eq!(status.login_source, "oidc");
        assert_eq!(status.phase, "read-only");
        assert_eq!(status.tools, ["list_cves", "get_cve_detail"]);
        assert!(status.access_tokens_enabled);
        assert_eq!(status.max_token_lifetime_days, Some(90));
        assert_eq!(status.active_token_count, Some(3));
        assert_eq!(status.warnings, ["public_url uses http"]);
    }

    #[test]
    fn mcp_status_decodes_minimal_payload_with_defaults() {
        let status: McpServerStatusResponse =
            serde_json::from_value(serde_json::json!({"enabled": false, "public_url": null}))
                .unwrap();
        assert!(!status.enabled);
        assert_eq!(status.public_url, None);
        assert!(status.protocol_versions.is_empty());
        assert!(status.transport.is_empty() && status.phase.is_empty());
        assert!(status.tools.is_empty() && status.warnings.is_empty());
        assert!(!status.access_tokens_enabled);
        assert_eq!(status.max_token_lifetime_days, None);
        assert_eq!(status.active_token_count, None);
    }
}

/// Persisted classification banner configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassificationBannerConfig {
    pub enabled: bool,
    pub level: String,
    pub custom_text: String,
}

/// Request payload for updating classification banner configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateClassificationBannerRequest {
    pub enabled: bool,
    pub level: String,
    pub custom_text: String,
}

/// Persisted server-wide automatic retry policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomaticRetryPolicy {
    pub max_build_retries: i16,
    pub max_evaluation_retries: i16,
    pub backoff_seconds: i32,
    pub transient_only: bool,
}

impl Default for AutomaticRetryPolicy {
    fn default() -> Self {
        Self {
            max_build_retries: 2,
            max_evaluation_retries: 1,
            backoff_seconds: 30,
            transient_only: true,
        }
    }
}

/// Complete replacement payload for the automatic retry policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAutomaticRetryPolicyRequest {
    pub max_build_retries: i16,
    pub max_evaluation_retries: i16,
    pub backoff_seconds: i32,
    pub transient_only: bool,
}

#[cfg(test)]
mod reconciliation_tests {
    use super::*;

    #[test]
    fn management_contract_defaults_and_optional_credentials() {
        let legacy = serde_json::json!({"hostname":"node", "deployment_policy":"manual"});
        let request: CreateSystemRequest = serde_json::from_value(legacy).unwrap();
        assert_eq!(request.management_mode, ManagementMode::Managed);
        assert_eq!(request.public_key, None);
        assert_eq!(request.parent_host_id, None);
        for (mode, wire) in [
            (ManagementMode::Managed, "managed"),
            (ManagementMode::External, "external"),
            (ManagementMode::Reference, "reference"),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), wire);
        }
        assert!(serde_json::from_str::<ManagementMode>("\"other\"").is_err());
        let external: CreateSystemRequest = serde_json::from_value(serde_json::json!({
            "hostname":"guest", "deployment_policy":"manual", "management_mode":"external"
        }))
        .unwrap();
        assert!(
            serde_json::to_value(external)
                .unwrap()
                .get("public_key")
                .is_none()
        );

        let mut summary =
            serde_json::to_value(crate::systems::adapter::fallback_systems().remove(0)).unwrap();
        summary.as_object_mut().unwrap().remove("management_mode");
        summary.as_object_mut().unwrap().remove("parent_host_id");
        let decoded: SystemSummary = serde_json::from_value(summary).unwrap();
        assert_eq!(decoded.management_mode, ManagementMode::Managed);
        assert_eq!(decoded.parent_host_id, None);

        let mut detail =
            serde_json::to_value(crate::systems::adapter::fallback_system_detail()).unwrap();
        for key in ["management_mode", "parent_host_id", "management_transition"] {
            detail.as_object_mut().unwrap().remove(key);
        }
        let decoded: SystemDetail = serde_json::from_value(detail).unwrap();
        assert_eq!(decoded.management_mode, ManagementMode::Managed);
        assert!(decoded.management_transition.is_none());
    }

    #[test]
    fn management_patch_preserves_omission_and_parent_tristate() {
        let original = serde_json::json!({"hostname":"guest", "deployment_policy":"manual"});
        let mut request: UpdateSystemRequest = serde_json::from_value(original).unwrap();
        assert_eq!(request.parent_host_id, FieldUpdate::Unset);
        let encoded = serde_json::to_value(&request).unwrap();
        for key in ["management_mode", "public_key", "parent_host_id"] {
            assert!(encoded.get(key).is_none(), "{key} must stay omitted");
        }
        request.parent_host_id = FieldUpdate::Clear;
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded["parent_host_id"], serde_json::Value::Null);
        assert_eq!(
            serde_json::from_value::<UpdateSystemRequest>(encoded)
                .unwrap()
                .parent_host_id,
            FieldUpdate::Clear
        );
        let parent = Uuid::from_u128(508);
        request.parent_host_id = FieldUpdate::Set(parent);
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded["parent_host_id"], parent.to_string());
        assert_eq!(
            serde_json::from_value::<UpdateSystemRequest>(encoded)
                .unwrap()
                .parent_host_id,
            FieldUpdate::Set(parent)
        );
        request.management_mode = Some(ManagementMode::Managed);
        request.public_key = Some("operator-supplied-key".into());
        let encoded = serde_json::to_value(request).unwrap();
        assert_eq!(encoded["management_mode"], "managed");
        assert_eq!(encoded["public_key"], "operator-supplied-key");
        assert_eq!(encoded["deployment_policy"], "manual");
    }

    #[test]
    fn field_update_default_is_unset() {
        let value: FieldUpdate<i32> = FieldUpdate::default();
        assert_eq!(value, FieldUpdate::Unset);
    }

    #[test]
    fn update_system_request_omits_unset_heartbeat_interval() {
        // Unset must be omitted entirely: serializing as `null` would be
        // interpreted as Clear by the server, wiping the stored override
        // during unrelated edits (the original P1-3 bug).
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
}

// ─────────────────────────────────────────────────────────────────────────────
// TASK-418: Compliance Frameworks, Requirements, Mappings, and Coverage
// ─────────────────────────────────────────────────────────────────────────────

/// Summary of a compliance framework lineage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceFrameworkSummary {
    pub id: Uuid,
    pub name: String,
    pub publisher: Option<String>,
    pub canonical_source_key: String,
    pub description: Option<String>,
    pub version_count: i64,
}

/// Summary of a specific framework version (release).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComplianceFrameworkVersionSummary {
    pub id: Uuid,
    pub framework_id: Uuid,
    pub version: String,
    pub canonical_release_key: String,
    pub title: Option<String>,
    pub published_at: Option<String>,
    pub semantic_digest: String,
    #[serde(default = "default_finalized")]
    pub migration_recovery_status: String,
    pub migration_recovery_reason: Option<String>,
    pub requirement_count: i64,
}

fn default_finalized() -> String {
    "finalized".to_string()
}

/// Compact projection used to split a bundle picker into mapped policies and
/// explicit custom additions for a selected normalized framework.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameworkMappedPolicyVersionsResponse {
    #[serde(default)]
    pub policy_version_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// A single requirement version row from a search or list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequirementVersionSummary {
    pub id: Uuid,
    pub requirement_id: Uuid,
    pub framework_version_id: Uuid,
    pub external_id: String,
    pub title: Option<String>,
    pub kind: String,
    pub severity: Option<String>,
    pub parent_requirement_version_id: Option<Uuid>,
    pub semantic_digest: String,
}

/// A policy-requirement mapping row returned by the list endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyMappingRow {
    pub id: Uuid,
    pub policy_version_id: Uuid,
    pub requirement_version_id: Uuid,
    pub relationship: String,
    pub coverage: String,
    pub rationale: Option<String>,
    pub provenance: String,
    pub trust_state: String,
    // Joined framework/requirement data for display.
    pub framework_id: Uuid,
    pub framework_name: String,
    pub framework_version_id: Uuid,
    pub framework_version: String,
    pub requirement_external_id: String,
    pub requirement_title: Option<String>,
}

/// Coverage classification for a single requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementCoverage {
    Full,
    Partial,
    Unmapped,
    /// The requirement's framework release is pending migration recovery and
    /// cannot supply authoritative evidence, but is still counted in the total.
    RecoveryRequired,
}

/// One row in the bundle requirement coverage report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleCoverageRow {
    pub requirement_version_id: Uuid,
    pub external_id: String,
    pub title: Option<String>,
    pub kind: String,
    pub parent_requirement_version_id: Option<Uuid>,
    pub coverage: RequirementCoverage,
    pub mapped_policy_version_ids: Vec<Uuid>,
    pub mappings: Vec<BundleCoverageMapping>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleCoverageMapping {
    pub policy_id: Uuid,
    pub policy_version_id: Uuid,
    pub policy_name: String,
    pub relationship: String,
    pub coverage: String,
    pub provenance: String,
    pub rationale: Option<String>,
}

/// Aggregated requirement coverage for a bundle version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleCoverageReport {
    pub bundle_version_id: Uuid,
    #[serde(default)]
    pub source_framework: Option<BundleCoverageSourceFramework>,
    #[serde(default)]
    pub frameworks: Vec<BundleCoverageFramework>,
    pub total_requirements: i64,
    pub full: i64,
    pub partial: i64,
    pub unmapped: i64,
    #[serde(default)]
    pub recovery_required: i64,
    pub rows: Vec<BundleCoverageRow>,
}

/// Authoritative source framework identity of a bundle version, independent of
/// requirement membership. A DISA STIG bundle with zero normalized requirements
/// still reports its source framework through this field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleCoverageSourceFramework {
    pub framework_id: Uuid,
    pub framework_name: String,
    pub framework_version_id: Uuid,
    pub framework_version: String,
    #[serde(default)]
    pub framework_publisher: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundleCoverageFramework {
    pub framework_id: Uuid,
    pub framework_name: String,
    pub framework_version_id: Uuid,
    pub framework_version: String,
    #[serde(default)]
    pub framework_publisher: Option<String>,
}

/// Request body for creating a requirement mapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreatePolicyMappingRequest {
    pub requirement_version_id: Uuid,
    pub relationship: String,
    pub coverage: String,
    pub rationale: Option<String>,
    #[serde(default = "default_provenance")]
    pub provenance: String,
}

fn default_provenance() -> String {
    "manual".to_string()
}

/// Request body for updating an existing mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePolicyMappingRequest {
    pub relationship: String,
    pub coverage: String,
    pub rationale: Option<String>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn health_status_unknown_round_trip_keeps_neutral_label() {
        use super::HealthStatus;
        let unknown: HealthStatus = serde_json::from_str(r#""unknown""#).unwrap();
        assert_eq!(unknown, HealthStatus::Unknown);
        assert_eq!(unknown.label(), "Unknown");
        assert_eq!(serde_json::to_string(&unknown).unwrap(), r#""unknown""#);
        assert_eq!(
            serde_json::from_str::<HealthStatus>(r#""offline""#).unwrap(),
            HealthStatus::Offline
        );
        assert_ne!(unknown, HealthStatus::Offline);
        assert_eq!(unknown.color_class(), crate::theme::health::OFFLINE_TEXT);
        assert_eq!(unknown.bg_class(), crate::theme::health::OFFLINE_BG);
        assert_eq!(unknown.dot_class(), crate::theme::health::OFFLINE_DOT);
    }

    #[test]
    fn cache_probe_evidence_defaults_untested_for_legacy_results() {
        let result: super::CacheCredentialTestResult =
            serde_json::from_value(serde_json::json!({"success":true,"message":"legacy"})).unwrap();
        assert!(result.ok);
        assert!(result.probe_kind.is_none());
        assert!(result.stage.is_none());
        assert!(result.cache_access_valid.is_none());
        assert!(result.cache_is_public.is_none());
        assert!(result.token_auth_valid.is_none());
        assert!(result.write_auth_valid.is_none());
        assert!(result.error.is_none());
    }

    #[test]
    fn cache_probe_wire_enums_discard_unknown_values_and_preserve_known_case() {
        let result: super::CacheCredentialTestResult = serde_json::from_value(
            serde_json::json!({"ok":true,"message":"untrusted","probe_kind":"unexpected-kind","stage":"unexpected-stage","error":"unexpected-code"})
        ).unwrap();
        assert_eq!(result.probe_kind, Some(super::CacheProbeKind::Unknown));
        assert_eq!(result.stage, Some(super::CacheProbeStage::Unknown));
        assert_eq!(result.error, Some(super::CacheProbePolicyError::Unknown));
        assert_eq!(
            serde_json::to_value(super::CacheProbeKind::AtticCacheConfig).unwrap(),
            "attic_cache_config"
        );
        assert_eq!(
            serde_json::to_value(super::CacheProbeStage::CacheNotFound).unwrap(),
            "cache_not_found"
        );
        assert_eq!(
            serde_json::to_value(super::CacheProbeStage::TargetPolicy).unwrap(),
            "target_policy"
        );
    }

    #[test]
    fn cache_update_omits_retained_secrets_but_preserves_explicit_session_clear() {
        let retained = serde_json::to_value(super::UpdateCacheDestination::default())
            .expect("serialize retained credential patch");
        for field in [
            "attic_token",
            "s3_access_key_id",
            "s3_secret_access_key",
            "s3_session_token",
            "niks3_auth_token",
            "niks3_write_client_key",
            "niks3_read_client_key",
        ] {
            assert!(retained.get(field).is_none(), "omit {field}");
        }
        let replacement = serde_json::to_value(super::UpdateCacheDestination {
            s3_access_key_id: Some("fixture-access".into()),
            s3_secret_access_key: Some("fixture-secret".into()),
            s3_session_token: Some(String::new()),
            ..Default::default()
        })
        .expect("serialize explicit credential replacement");
        assert_eq!(replacement["s3_session_token"], "");
        assert!(replacement.get("attic_token").is_none());
        assert!(replacement.get("niks3_auth_token").is_none());
    }

    #[test]
    fn cache_configured_flags_default_false_for_older_servers() {
        let legacy = serde_json::json!({
            "id": 7, "name": "fixture", "cache_type": "Attic",
            "enabled": true, "created_at": "2026-10-04T00:00:00Z",
            "updated_at": "2026-10-04T00:00:00Z"
        });
        let cache: super::CacheDestination =
            serde_json::from_value(legacy.clone()).expect("deserialize legacy destination");
        assert!(!cache.attic_token_configured);
        assert!(!cache.s3_credentials_configured);
        assert!(!cache.s3_session_token_configured);
        assert!(!cache.http_basic_auth_configured);
        assert!(!cache.legacy_query_credentials_configured);
        let mut configured = legacy;
        configured["attic_token_configured"] = true.into();
        configured["s3_credentials_configured"] = true.into();
        configured["s3_session_token_configured"] = true.into();
        configured["http_basic_auth_configured"] = true.into();
        configured["legacy_query_credentials_configured"] = true.into();
        let cache: super::CacheDestination =
            serde_json::from_value(configured).expect("deserialize configured flags");
        assert!(cache.attic_token_configured);
        assert!(cache.s3_credentials_configured);
        assert!(cache.s3_session_token_configured);
        assert!(cache.http_basic_auth_configured);
        assert!(cache.legacy_query_credentials_configured);
        assert!(cache.attic_token.is_none());
        assert!(cache.s3_secret_access_key.is_none());
        assert!(cache.s3_session_token.is_none());
    }

    use super::{
        ComplianceControlEvidence, ConfigObservationLifecycle, ConfigObservationPayload,
        ConfigObservationRequestResponse, ConfigObservationResponse, CreatePolicyDraftRequest,
        CreatePolicyDraftResponse, EvaluatedOption, EvaluationModuleSummary,
        ExactCveAuthorityFailureReason, SystemCommitsResponse, SystemCveCurrentAuthorityState,
        SystemCveInventoryAuthority, SystemCveInventoryPageResponse,
        SystemHardeningInventoryResponse, XccdfPreviewResponse,
        normalize_inventory_relation_counts,
    };

    #[test]
    fn inventory_relation_normalization_preserves_presence() {
        assert_eq!(
            normalize_inventory_relation_counts(3, 1, None, None, None),
            (3, 0, 1)
        );
        assert_eq!(
            normalize_inventory_relation_counts(9, 8, None, Some(2), Some(1)),
            (0, 2, 1)
        );
        assert_eq!(
            normalize_inventory_relation_counts(9, 8, Some(0), Some(0), Some(3)),
            (0, 0, 3)
        );
        assert_eq!(
            normalize_inventory_relation_counts(0, 0, None, None, None),
            (0, 0, 0),
            "a grouped compatibility total must not become current exposure"
        );
    }

    #[test]
    fn commit_inspectability_defaults_false_for_older_servers() {
        let response: SystemCommitsResponse = serde_json::from_value(serde_json::json!({
            "current_commit": null,
            "commits": [{
                "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "short_sha": "aaaaaaa",
                "message": "pending",
                "author": "Test",
                "timestamp": "2026-09-14T00:00:00Z"
            }]
        }))
        .expect("deserialize legacy commit response");

        assert!(!response.commits[0].config_inspectable);
        assert!(!response.commits[0].deployed_here);
    }

    #[test]
    fn hardening_inventory_accepts_unresolved_current_derivation() {
        let response: SystemHardeningInventoryResponse =
            serde_json::from_value(serde_json::json!({
                "selection": {"kind": "current"},
                "derivation_id": null,
                "source": null,
                "services": [],
                "read_only": false
            }))
            .expect("deserialize unresolved current hardening inventory");

        assert_eq!(response.derivation_id, None);
        assert!(response.source.is_none());
        assert!(response.services.is_empty());
        assert!(!response.read_only);
        // A response without the lifecycle field means "never scanned", not
        // "unknown". Older servers must stay readable.
        assert!(response.attempt.is_none());
    }

    #[test]
    fn hardening_inventory_keeps_completed_evidence_when_a_later_attempt_failed() {
        let response: SystemHardeningInventoryResponse =
            serde_json::from_value(serde_json::json!({
                "selection": {"kind": "current"},
                "derivation_id": 42,
                "source": {
                    "scan_id": "00000000-0000-0000-0000-000000000001",
                    "completed_at": "2026-09-01T00:00:00Z",
                    "overall_score": 71,
                    "total_services": 9
                },
                "services": [],
                "attempt": {
                    "scan_id": "00000000-0000-0000-0000-000000000002",
                    "state": "failed",
                    "source_trigger": "post_build",
                    "scheduled_at": "2026-09-02T00:00:00Z",
                    "started_at": "2026-09-02T00:01:00Z",
                    "completed_at": "2026-09-02T00:02:00Z",
                    "attempts": 3,
                    "error": "nix eval exited with status 1"
                },
                "read_only": false
            }))
            .expect("deserialize hardening inventory with a failed newer attempt");

        let source = response.source.expect("completed evidence must survive");
        assert_eq!(source.overall_score, Some(71));
        let attempt = response.attempt.expect("lifecycle attempt must be present");
        assert_eq!(attempt.state, "failed");
        assert_eq!(attempt.source_trigger, "post_build");
        assert_eq!(attempt.attempts, 3);
        assert_eq!(
            attempt.error.as_deref(),
            Some("nix eval exited with status 1")
        );
    }

    #[test]
    fn policy_draft_dtos_preserve_the_exact_server_contract() {
        let request = CreatePolicyDraftRequest { new_version: None };
        assert_eq!(
            serde_json::to_string(&request).expect("serialize policy draft request"),
            r#"{"new_version":null}"#
        );

        let version_id = uuid::Uuid::from_u128(1);
        let source_id = uuid::Uuid::from_u128(2);
        let response: CreatePolicyDraftResponse = serde_json::from_value(serde_json::json!({
            "version_id": version_id,
            "version": "2.0.0",
            "publication_state": "draft",
            "derived_from_version_id": source_id
        }))
        .expect("deserialize policy draft response");
        assert_eq!(response.version_id, version_id);
        assert_eq!(response.version, "2.0.0");
        assert_eq!(response.publication_state, "draft");
        assert_eq!(response.derived_from_version_id, source_id);
    }

    #[test]
    fn system_cve_inventory_deserializes_exact_legacy_and_no_scan_states() {
        let exact: SystemCveInventoryPageResponse = serde_json::from_value(serde_json::json!({
            "authority": "exact",
            "exact_authority_failure": null,
            "current_state": "exact_current_scan",
            "source": {
                "scan_id": "00000000-0000-0000-0000-000000000441",
                "scanner_name": "vulnix",
                "scanner_version": "1.10.1",
                "completed_at": "2026-09-14T21:00:00Z"
            },
            "vulnerabilities": [{
                "stable_identity": {
                    "canonical_cve_id": "CVE-2026-0440",
                    "canonical_package_name": "openssl"
                },
                "cve_id": "CVE-2026-0440",
                "canonical_package_name": "openssl",
                "severity": "high",
                "cvss_score": 8.1,
                "description": "Test finding",
                "package_name": "openssl-3.4.1",
                "installed_version": "3.4.1",
                "fixed_version": "3.4.2",
                "first_seen": null,
                "published_at": null,
                "status": "fix_available",
                "justification_category": null,
                "justification_reason": null,
                "justification_updated_at": null
            }],
            "metadata": {
                "total_findings": 1315,
                "total_cves": 1200,
                "total_packages": 415,
                "severity": {"critical": 15, "high": 300, "medium": 700, "low": 300, "unknown": 0}
            },
            "inventory_revision": "exact-revision",
            "has_more": true,
            "next_cursor": "opaque+/= cursor"
        }))
        .expect("exact-clean inventory should deserialize");
        assert_eq!(exact.authority, SystemCveInventoryAuthority::Exact);
        assert!(exact.exact_authority_failure.is_none());
        assert_eq!(
            exact.current_state,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
        );
        assert!(exact.source.is_some());
        assert_eq!(exact.vulnerabilities.len(), 1);
        assert_eq!(exact.metadata.total_findings, 1315);
        assert_eq!(exact.metadata.total_packages, 415);
        assert_eq!(exact.next_cursor.as_deref(), Some("opaque+/= cursor"));
        assert_eq!(
            exact.vulnerabilities[0].stable_identity.canonical_cve_id,
            "CVE-2026-0440"
        );

        let legacy: SystemCveInventoryPageResponse = serde_json::from_value(serde_json::json!({
            "authority": "legacy",
            "exact_authority_failure": "retained_generation_unavailable",
            "source": {
                "scan_id": "00000000-0000-0000-0000-000000000440",
                "scanner_name": "vulnix",
                "scanner_version": "1.10.1",
                "completed_at": "2026-09-14T20:00:00Z"
            },
            "vulnerabilities": [],
            "metadata": {
                "total_findings": 0,
                "total_cves": 0,
                "total_packages": 0,
                "severity": {"critical": 0, "high": 0, "medium": 0, "low": 0, "unknown": 0}
            },
            "inventory_revision": "legacy-revision",
            "has_more": false,
            "next_cursor": null
        }))
        .expect("legacy-clean inventory should deserialize");
        assert_eq!(legacy.authority, SystemCveInventoryAuthority::Legacy);
        assert_eq!(
            legacy.exact_authority_failure,
            Some(ExactCveAuthorityFailureReason::RetainedGenerationUnavailable)
        );
        assert!(legacy.source.is_some());
        assert!(legacy.vulnerabilities.is_empty());

        let no_scan: SystemCveInventoryPageResponse = serde_json::from_value(serde_json::json!({
            "authority": "no_scan",
            "exact_authority_failure": "missing_current_generation",
            "current_state": "current_authority_unavailable",
            "source": null,
            "vulnerabilities": [],
            "metadata": {
                "total_findings": 0,
                "total_cves": 0,
                "total_packages": 0,
                "severity": {"critical": 0, "high": 0, "medium": 0, "low": 0, "unknown": 0}
            },
            "inventory_revision": "no-scan-revision",
            "has_more": false,
            "next_cursor": null
        }))
        .expect("no-scan inventory should deserialize");
        assert_eq!(no_scan.authority, SystemCveInventoryAuthority::NoScan);
        assert_eq!(
            no_scan.current_state,
            Some(SystemCveCurrentAuthorityState::CurrentAuthorityUnavailable)
        );
        assert!(no_scan.source.is_none());
    }

    #[test]
    fn config_dtos_deserialize_missing_failed_and_known_v1_states() {
        let missing: EvaluatedOption = serde_json::from_value(serde_json::json!({
            "path": "services.example.missing",
            "declared_type": null,
            "metadata_error": null,
            "value": {"kind": "scalar", "value": true},
            "definitions": [{
                "source_path": null,
                "source_input": "self",
                "source_revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "value": null,
                "winning": true
            }],
            "overridden": null
        }))
        .expect("missing V2 metadata and provenance should deserialize");
        assert!(missing.declared_type.is_none());
        assert!(missing.metadata_error.is_none());
        assert!(missing.definitions[0].source_path.is_none());
        assert!(missing.overridden.is_none());

        let failed: EvaluatedOption = serde_json::from_value(serde_json::json!({
            "path": "services.example.failed",
            "declared_type": null,
            "metadata_error": {
                "code": "metadata_not_evaluated",
                "message": "Option metadata did not evaluate"
            },
            "value": {"kind": "scalar", "value": false},
            "definitions": [],
            "overridden": null
        }))
        .expect("failed V2 metadata should deserialize");
        assert_eq!(
            failed
                .metadata_error
                .as_ref()
                .map(|error| error.code.as_str()),
            Some("metadata_not_evaluated")
        );

        let known_v1: EvaluatedOption = serde_json::from_value(serde_json::json!({
            "path": "services.example.known",
            "declared_type": "boolean",
            "value": {"kind": "scalar", "value": true},
            "definitions": [{
                "source_path": "modules/example.nix",
                "source_input": "self",
                "source_revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "value": true,
                "winning": true
            }],
            "overridden": false
        }))
        .expect("known legacy V1 fields should deserialize");
        assert_eq!(known_v1.declared_type.as_deref(), Some("boolean"));
        assert!(known_v1.metadata_error.is_none());
        assert_eq!(known_v1.overridden, Some(false));

        let module: EvaluationModuleSummary = serde_json::from_value(serde_json::json!({
            "source_input": "self",
            "source_revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "source_path": null,
            "defined_count": 1,
            "won_count": 1,
            "tracked_flake": null
        }))
        .expect("nullable V2 module source path should deserialize");
        assert!(module.source_path.is_none());
    }

    #[test]
    fn scoped_config_observation_dtos_preserve_typed_payloads_and_lifecycle() {
        let error = serde_json::from_value::<ConfigObservationRequestResponse>(serde_json::json!({
            "request_id": "00000000-0000-0000-0000-000000000440",
            "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "configuration_name": "atlas-01",
            "kind": "waiting_for_capacity",
            "path_components": ["services"],
            "lifecycle": "waiting_for_capacity",
            "observation_id": null,
            "error": null,
            "attempts": 0,
            "heartbeat_at": null,
            "reused": true
        }))
        .expect_err("an operation kind cannot be replaced by a lifecycle value");
        assert!(error.to_string().contains("unknown variant"));

        let response: ConfigObservationResponse = serde_json::from_value(serde_json::json!({
            "observation_id": "00000000-0000-0000-0000-000000000441",
            "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "configuration_name": "atlas-01",
            "schema_version": 1,
            "kind": "configured_index",
            "path_components": [],
            "payload": {
                "kind": "configured_index",
                "path_components": [],
                "total_traversed": 16000,
                "diagnostics": [],
                "diagnostics_truncated": false,
                "configured": [{"path_components": ["services", "openssh", "enable"], "key": "a".repeat(64)}],
                "total_configured": 1,
                "configured_truncated": false,
                "classifier_diagnostics": [],
                "classifier_diagnostics_truncated": false
            },
            "created_at": "2026-09-11T20:00:00Z"
        }))
        .expect("configured-index observation should deserialize");
        assert_eq!(response.kind, super::ConfigObservationKind::ConfiguredIndex);
        let ConfigObservationPayload::ConfiguredIndex {
            configured,
            total_traversed,
            ..
        } = response.payload
        else {
            panic!("expected configured-index payload");
        };
        assert_eq!(
            configured[0].path_components,
            ["services", "openssh", "enable"]
        );
        assert_eq!(total_traversed, 16000);
        assert_eq!(
            ConfigObservationLifecycle::WaitingForCapacity,
            ConfigObservationLifecycle::WaitingForCapacity
        );
    }

    #[test]
    fn compliance_requirement_identity_is_additive_and_rolling_compatible() {
        let mut value = serde_json::json!({
            "policy_id": "00000000-0000-0000-0000-000000000001",
            "policy_name": "Mapped policy",
            "status": "pass",
            "severity": "high",
            "summary": "Passed",
            "evidence_items": [],
            "framework_mapping": "NIST SP 800-53 Rev. 5 · AC-2"
        });
        let legacy: ComplianceControlEvidence = serde_json::from_value(value.clone()).unwrap();
        assert!(legacy.requirements.is_empty());

        value["requirements"] = serde_json::json!([{
            "requirement_version_id": "00000000-0000-0000-0000-000000000002",
            "external_id": "AC-2",
            "title": "Account Management",
            "framework_id": "00000000-0000-0000-0000-000000000003",
            "framework_name": "NIST SP 800-53",
            "framework_version_id": "00000000-0000-0000-0000-000000000004",
            "framework_version": "Rev. 5",
            "framework_title": null
        }]);
        let enriched: ComplianceControlEvidence = serde_json::from_value(value).unwrap();
        assert_eq!(enriched.requirements[0].external_id, "AC-2");
        assert_eq!(enriched.requirements[0].framework_version, "Rev. 5");
    }

    #[test]
    fn deserializes_20ac_shared_implementation_group() {
        let preview: XccdfPreviewResponse = serde_json::from_value(serde_json::json!({
            "sha256": "fixture-stig-import-sha256",
            "rule_count": 2,
            "profile_count": 0,
            "foreign_stig_reconciliation": {
                "framework": {
                    "canonical_source_key": "disa-anduril-nixos-stig",
                    "canonical_release_key": "v1r2",
                    "state": "exact_release"
                },
                "requirements": [],
                "shared_implementation_groups": [{
                    "group_id": "fixture-shared-group",
                    "requirement_keys": ["V-999001", "V-999002"],
                    "recommended_action": "reuse_existing",
                    "has_existing_candidate": true,
                    "existing_candidate": {
                        "policy_id": "11111111-1111-4111-8111-111111111111",
                        "policy_version_id": "22222222-2222-4222-8222-222222222222",
                        "policy_name": "Fixture authoritative policy",
                        "confidence": 100
                    },
                    "member_proofs": {
                        "V-999001": "exact_technical",
                        "V-999002": "shared_implementation"
                    }
                }],
                "removed_requirements": []
            }
        }))
        .expect("20ac fixture should deserialize");

        let reconciliation = preview
            .foreign_stig_reconciliation
            .expect("foreign reconciliation");
        assert_eq!(reconciliation.shared_implementation_groups.len(), 1);

        let group = &reconciliation.shared_implementation_groups[0];
        assert_eq!(group.group_id, "fixture-shared-group");
        assert_eq!(group.requirement_keys, ["V-999001", "V-999002"]);
        assert_eq!(group.recommended_action, "reuse_existing");
        assert!(group.has_existing_candidate);

        let candidate = group.existing_candidate.as_ref().expect("candidate");
        assert_eq!(candidate.policy_name, "Fixture authoritative policy");
        assert_eq!(candidate.confidence, 100);
        assert_eq!(
            group.member_proofs.get("V-999001").map(String::as_str),
            Some("exact_technical")
        );
        assert_eq!(
            group.member_proofs.get("V-999002").map(String::as_str),
            Some("shared_implementation")
        );
    }
}
