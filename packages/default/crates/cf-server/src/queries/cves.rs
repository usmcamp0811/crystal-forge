//! CVE-related database queries for the advanced CVE dashboard.

use anyhow::Result;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

use crate::api::models::{
    CveAffectedSystemDetail, CveBatchPairIdentity, CveDetail, CveFilters, CveFleetStats,
    CveInventoryGroup, CveInventoryGroupPage, CveInventoryMember, CveInventoryMemberPage,
    CveInventoryPackageHostUnion, CveInventoryPairPage, CveInventoryProjectionParams,
    CveJustification, CveJustificationInput, CveListItem, CvePackageGroup,
    ExactCveAuthorityFailureReason, FleetCveInventorySection, SystemCveCurrentAuthorityState,
    SystemCveEvidenceRepresentation, SystemCveInventoryAttempt, SystemCveInventoryAuthority,
    SystemCveInventoryCandidate, SystemCveInventoryMetadata, SystemCveInventoryParams,
    SystemCveInventorySelection, SystemCveInventorySeverityCounts, SystemCveInventorySource,
    SystemCveRunningTarget, comma_filter_values,
};
use crate::auth::extractors::AuthenticatedUser;

/// Limits a CSV export while permitting one extra row for overflow detection.
///
/// The endpoint rejects a result above this bound. It never emits a partial
/// export. Callers must narrow the existing CVE filters when the bound is
/// exceeded.
pub const MAX_CVE_EXPORT_ROWS: i64 = 1_000;

/// Reports why a complete scoped CVE export could not be loaded.
#[derive(Debug)]
pub enum CveExportError {
    /// The filtered result exceeds [`MAX_CVE_EXPORT_ROWS`].
    TooManyRows,
    /// PostgreSQL could not load the scoped export rows.
    Database(sqlx::Error),
}

impl std::fmt::Display for CveExportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyRows => write!(
                formatter,
                "CVE export exceeds the {MAX_CVE_EXPORT_ROWS}-row limit; narrow the filters and retry"
            ),
            Self::Database(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for CveExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooManyRows => None,
            Self::Database(error) => Some(error),
        }
    }
}

/// Defines the environment boundary for an authenticated CVE dashboard read.
///
/// `All` is valid only for an authenticated Admin. Every non-Admin scope stores
/// the user's current environment memberships. An empty membership list returns
/// no occurrence-derived data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CveReadScope {
    /// Allows fleet-wide reads for an Admin.
    All,
    /// Allows reads only from the listed environments.
    Environments(Vec<Uuid>),
}

impl CveReadScope {
    /// Resolves the current dashboard scope for an authenticated user.
    ///
    /// An `api` access token resolves to exactly its effective environments,
    /// which admission already intersected with the owner's current state.
    ///
    /// # Errors
    ///
    /// Returns a database error when current environment memberships cannot be
    /// loaded for a non-Admin user.
    pub async fn for_user(pool: &PgPool, user: &AuthenticatedUser) -> Result<Self> {
        if let Some(environment_ids) = user.token_environment_ids() {
            return Ok(Self::Environments(
                environment_ids.iter().copied().collect(),
            ));
        }
        if user.is_admin() {
            return Ok(Self::All);
        }
        let environment_ids = sqlx::query_scalar::<_, Uuid>(
            "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id",
        )
        .bind(user.user_id)
        .fetch_all(pool)
        .await?;
        Ok(Self::Environments(environment_ids))
    }

    fn environment_ids(&self) -> Option<&[Uuid]> {
        match self {
            Self::All => None,
            Self::Environments(environment_ids) => Some(environment_ids),
        }
    }
}

/// Gives the default number of stable identities in an inventory page.
pub const DEFAULT_SYSTEM_CVE_INVENTORY_PAGE_SIZE: u16 = 100;
/// Gives the largest accepted system CVE inventory page.
pub const MAX_SYSTEM_CVE_INVENTORY_PAGE_SIZE: u16 = 500;
/// Gives the largest normalized inventory search in Unicode scalar values.
pub const MAX_SYSTEM_CVE_INVENTORY_SEARCH_CHARS: usize = 200;
const MAX_SYSTEM_CVE_INVENTORY_ROWS: u16 = 1_000;
const MAX_EXACT_SYSTEM_VULNERABILITIES: i64 = 1_000;
const MAX_FLEET_CVE_AFFECTED_SYSTEMS: usize = 1_000;

/// Reports that a fleet CVE detail exceeds its complete affected-system bound.
#[derive(Debug)]
pub struct CveInventoryOverflow;

impl std::fmt::Display for CveInventoryOverflow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "fleet CVE inventory exceeds the {MAX_FLEET_CVE_AFFECTED_SYSTEMS}-system limit"
        )
    }
}

impl std::error::Error for CveInventoryOverflow {}

/// Reports whether a fleet CVE detail exceeded its affected-system bound.
pub fn is_cve_inventory_overflow(error: &anyhow::Error) -> bool {
    error.downcast_ref::<CveInventoryOverflow>().is_some()
}

/// Reports that the complete legacy system inventory exceeds 1,000 rows.
#[derive(Debug)]
pub struct SystemCveInventoryOverflow;

impl std::fmt::Display for SystemCveInventoryOverflow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("system CVE inventory exceeds the 1000-row limit")
    }
}

impl std::error::Error for SystemCveInventoryOverflow {}

/// Reports whether a complete legacy system inventory exceeded 1,000 rows.
pub fn is_system_cve_inventory_overflow(error: &anyhow::Error) -> bool {
    error.downcast_ref::<SystemCveInventoryOverflow>().is_some()
}

fn reject_inventory_overflow<T>(rows: Vec<T>, distinct_system_count: i64) -> Result<Vec<T>> {
    if distinct_system_count > MAX_FLEET_CVE_AFFECTED_SYSTEMS as i64 {
        return Err(CveInventoryOverflow.into());
    }
    Ok(rows)
}

/// Reports a client-visible inventory pagination failure.
#[derive(Debug, PartialEq, Eq)]
pub enum SystemCveInventoryPageError {
    /// Reports an invalid page bound or filter value.
    InvalidRequest(&'static str),
    /// Reports a malformed or unsupported cursor.
    InvalidCursor,
    /// Reports that the cursor no longer names this source and filter scope.
    InventoryChanged,
    /// Reports that a target is not authorized for the visible system.
    TargetUnavailable,
}

impl std::fmt::Display for SystemCveInventoryPageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(message) => formatter.write_str(message),
            Self::InvalidCursor => formatter.write_str("invalid system CVE inventory cursor"),
            Self::InventoryChanged => formatter.write_str("system CVE inventory changed"),
            Self::TargetUnavailable => {
                formatter.write_str("system CVE inventory target unavailable")
            }
        }
    }
}

impl std::error::Error for SystemCveInventoryPageError {}

/// Returns the typed pagination failure contained in an inventory query error.
pub fn system_cve_inventory_page_error(
    error: &anyhow::Error,
) -> Option<&SystemCveInventoryPageError> {
    error.downcast_ref::<SystemCveInventoryPageError>()
}

/// Contains one vulnerability selected from authoritative deployed scan
/// evidence.
#[derive(Debug, sqlx::FromRow)]
pub struct ExactSystemVulnerabilityRow {
    /// Identifies the authoritative scan that supplied this row.
    pub scan_id: Uuid,
    /// Gives the package derivation path that supplied this row.
    pub occurrence_derivation_path: String,
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package identity used by exact-CVE findings.
    pub canonical_package_name: String,
    /// Gives the package name emitted by the scanner.
    pub package_name: String,
    /// Gives the package version emitted by the scanner.
    pub installed_version: String,
    /// Gives the normalized severity derived from current CVE metadata.
    pub severity: String,
    /// Gives the current CVSS v3 score when available.
    pub cvss_score: Option<f64>,
    /// Gives the current CVE description.
    pub description: String,
    /// Gives the current known fixed version for the exact package derivation.
    pub fixed_version: Option<String>,
    /// Gives the authoritative scan completion time.
    pub first_seen: Option<DateTime<Utc>>,
    /// Gives the current CVE publication time.
    pub published_at: Option<DateTime<Utc>>,
    /// Gives the current fix-availability status.
    pub status: String,
    /// Gives the applicable system or fleet justification category.
    pub justification_category: Option<String>,
    /// Gives the applicable system or fleet justification reason.
    pub justification_reason: Option<String>,
    /// Gives the applicable justification update time.
    pub justification_updated_at: Option<DateTime<Utc>>,
}

/// Contains one system inventory selected from either exact or legacy
/// evidence.
#[derive(Debug)]
pub struct SystemCveInventoryQuery {
    /// Identifies the single selected inventory authority.
    pub authority: SystemCveInventoryAuthority,
    /// Reports the first failed exact-evidence prerequisite for a fallback.
    pub exact_authority_failure: Option<ExactCveAuthorityFailureReason>,
    /// Gives real provenance for the selected completed scan.
    pub source: Option<SystemCveInventorySource>,
    /// Gives the newest attempt for the validated target, independent of source.
    pub attempt: Option<SystemCveInventoryAttempt>,
    /// Reports the explicit current state. Historical selections leave it `None`.
    pub current_state: Option<SystemCveCurrentAuthorityState>,
    /// Identifies a unique scoped match to the latest reported output.
    pub running_target: Option<SystemCveRunningTarget>,
    /// Gives the normalized server-validated target identity.
    pub selection: SystemCveInventorySelection,
    /// Gives the selected scan representation when a scan exists.
    pub evidence_representation: Option<SystemCveEvidenceRepresentation>,
    /// Is true when the selected target cannot authorize current remediation.
    pub read_only: bool,
    /// Contains rows from only the selected source.
    pub rows: Vec<ExactSystemVulnerabilityRow>,
    /// Gives complete totals over the active filter scope.
    pub metadata: SystemCveInventoryMetadata,
    /// Counts projected findings before applying request filters.
    pub(crate) unfiltered_findings: i64,
    /// Identifies the source plus dimensions that affect page membership,
    /// order, filters, or totals.
    pub inventory_revision: String,
    /// Reports whether another page exists after `rows`.
    pub has_more: bool,
    /// Continues after the last returned stable identity.
    pub next_cursor: Option<String>,
}

/// Contains validated and normalized inventory page inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemCveInventoryPageRequest {
    limit: u16,
    after: Option<String>,
    search: Option<String>,
    severities: Vec<String>,
    statuses: Vec<String>,
    selection: SystemCveInventorySelection,
    configuration_scan: Option<ConfigurationScanFilter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigurationScanFilter {
    explicit: bool,
    canonical_package: Option<String>,
}

impl Default for SystemCveInventoryPageRequest {
    fn default() -> Self {
        Self {
            limit: DEFAULT_SYSTEM_CVE_INVENTORY_PAGE_SIZE,
            after: None,
            search: None,
            severities: Vec::new(),
            statuses: Vec::new(),
            selection: SystemCveInventorySelection::Current,
            configuration_scan: None,
        }
    }
}

impl SystemCveInventoryPageRequest {
    /// Selects the complete legacy response up to its fixed compatibility bound.
    pub(crate) fn legacy_complete() -> Self {
        Self {
            limit: MAX_SYSTEM_CVE_INVENTORY_ROWS,
            ..Self::default()
        }
    }

    /// Validates and normalizes API query parameters.
    ///
    /// Search matching is case-insensitive. Repeated whitespace is collapsed,
    /// and case is lowered so equivalent searches have one cursor fingerprint.
    /// Severity and status values are comma-separated OR selections.
    ///
    /// # Errors
    ///
    /// Returns [`SystemCveInventoryPageError::InvalidRequest`] when `limit` is
    /// outside 1 through 500, search exceeds 200 Unicode scalar values, or a
    /// severity or status is outside its documented domain.
    pub fn from_params(params: SystemCveInventoryParams) -> Result<Self> {
        let selection =
            parse_inventory_selection(params.target.as_deref(), params.target_id.as_deref())?;
        let limit = params
            .limit
            .unwrap_or(DEFAULT_SYSTEM_CVE_INVENTORY_PAGE_SIZE);
        if !(1..=MAX_SYSTEM_CVE_INVENTORY_PAGE_SIZE).contains(&limit) {
            return Err(SystemCveInventoryPageError::InvalidRequest(
                "limit must be between 1 and 500",
            )
            .into());
        }
        let search = params.q.and_then(|value| {
            let normalized = value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            (!normalized.is_empty()).then_some(normalized)
        });
        if search
            .as_ref()
            .is_some_and(|value| value.chars().count() > MAX_SYSTEM_CVE_INVENTORY_SEARCH_CHARS)
        {
            return Err(SystemCveInventoryPageError::InvalidRequest(
                "q must be 200 characters or less after normalization",
            )
            .into());
        }
        let severities = normalize_inventory_set(
            params.severity,
            &["critical", "high", "medium", "low", "unknown"],
            "severity must contain only critical, high, medium, low, or unknown",
        )?;
        let statuses = normalize_inventory_set(
            params.status,
            &["open", "fix_available"],
            "status must contain only open or fix_available",
        )?;
        Ok(Self {
            limit,
            after: params.after,
            search,
            severities,
            statuses,
            selection,
            configuration_scan: None,
        })
    }

    /// Returns the normalized server-validated inventory target.
    #[must_use]
    pub fn selection(&self) -> SystemCveInventorySelection {
        self.selection
    }

    fn filter_fingerprint(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.search.as_deref().unwrap_or_default());
        digest.update([0]);
        digest.update(self.severities.join(","));
        digest.update([0]);
        digest.update(self.statuses.join(","));
        // Preserve browser cursor fingerprints and isolate the MCP scan mode.
        if let Some(filter) = &self.configuration_scan {
            digest.update(b"\0configuration_scan\0");
            digest.update([u8::from(filter.explicit)]);
            digest.update(filter.canonical_package.as_deref().unwrap_or_default());
        }
        hex::encode(digest.finalize())
    }

    fn canonical_package(&self) -> Option<&str> {
        self.configuration_scan
            .as_ref()?
            .canonical_package
            .as_deref()
    }

    /// Binds the inventory cursor to an MCP scan selection and exact package.
    pub(crate) fn for_configuration_scan(
        mut self,
        explicit: bool,
        canonical_package: Option<String>,
    ) -> Self {
        self.configuration_scan = Some(ConfigurationScanFilter {
            explicit,
            canonical_package,
        });
        self
    }

    /// Rejects continuation when the authorized selection no longer has evidence.
    ///
    /// # Errors
    /// Returns an invalid or changed cursor error if a continuation was supplied.
    pub(crate) fn require_first_page_without_source(&self) -> Result<()> {
        if let Some(cursor) = self.after.as_deref() {
            decode_system_cve_inventory_cursor(cursor)?;
            return Err(SystemCveInventoryPageError::InventoryChanged.into());
        }
        Ok(())
    }

    fn search_pattern(&self) -> Option<String> {
        self.search.as_deref().map(cve_substring_pattern)
    }
}

// INVARIANT: Every user-supplied fleet substring uses this pattern with an
// explicit SQL ESCAPE '\' clause. Only the outer percent signs are wildcards.
/// Severity filter values, upper-cased to match `severity_from_cvss`.
fn severity_filter_values(value: Option<&str>) -> Option<Vec<String>> {
    comma_filter_values(value).map(|values| values.iter().map(|v| v.to_uppercase()).collect())
}

/// Fix-status or triage-status filter values, lower-cased for comparison.
fn status_filter_values(value: Option<&str>) -> Option<Vec<String>> {
    comma_filter_values(value).map(|values| values.iter().map(|v| v.to_lowercase()).collect())
}

fn cve_substring_pattern(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn normalize_inventory_set(
    value: Option<String>,
    allowed: &[&str],
    error_message: &'static str,
) -> Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let values = value
        .split(',')
        .map(|item| item.trim().to_lowercase())
        .collect::<BTreeSet<_>>();
    if values.is_empty()
        || values
            .iter()
            .any(|item| item.is_empty() || !allowed.contains(&item.as_str()))
    {
        return Err(SystemCveInventoryPageError::InvalidRequest(error_message).into());
    }
    Ok(values.into_iter().collect())
}

fn parse_inventory_selection(
    target: Option<&str>,
    target_id: Option<&str>,
) -> Result<SystemCveInventorySelection> {
    SystemCveInventorySelection::from_target_params(target, target_id)
        .map_err(|message| SystemCveInventoryPageError::InvalidRequest(message).into())
}

/// Identifies the wire shape of [`SystemCveInventoryCursor`].
///
/// COMPATIBILITY: A prior revision encoded this field as `1` but required `2`
/// on decode, so every issued cursor was unconditionally rejected on the next
/// page request. That defect predated Current-authority changes and made
/// every multi-page System Detail CVE inventory browse fail after the first
/// page. The encoder and decoder now share this single constant so they
/// cannot diverge again. Increment it, and add explicit version handling,
/// only when the cursor's field shape changes incompatibly.
const SYSTEM_CVE_INVENTORY_CURSOR_VERSION: u8 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SystemCveInventoryCursor {
    version: u8,
    system_id: Uuid,
    authority: SystemCveInventoryAuthority,
    source_scan_id: Uuid,
    selection: SystemCveInventorySelection,
    evidence_representation: SystemCveEvidenceRepresentation,
    filter_fingerprint: String,
    inventory_revision: String,
    canonical_cve_id: String,
    canonical_package_name: String,
}

#[derive(Debug, sqlx::FromRow)]
struct SystemCveInventoryMetadataRow {
    total_findings: i64,
    unfiltered_findings: i64,
    total_cves: i64,
    total_packages: i64,
    cve_critical: i64,
    cve_high: i64,
    critical: i64,
    high: i64,
    medium: i64,
    low: i64,
    unknown: i64,
    revision_seed: String,
}

#[derive(Debug, sqlx::FromRow)]
struct InventoryAuthorityRow {
    exact_scan_id: Uuid,
    exact_completed_at: DateTime<Utc>,
    exact_scanner_name: String,
    exact_scanner_version: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct RunningMappingRow {
    state_present: bool,
    store_path: Option<String>,
    generation: Option<i32>,
    generation_matches_current_store_path: Option<bool>,
    reported_at: Option<DateTime<Utc>>,
    match_count: i64,
    derivation_id: Option<i32>,
    commit_hash: Option<String>,
}

// SECURITY: Select the most recent report BEFORE checking its fields. This
// query counts every scoped physical identity, not just the first 1,000 menu
// entries. Only enforced flat aliases collapse a match. Source SHA identifies
// the mapped artifact, not a latest-head guess about unknown runtime Git.
// Neither a candidate flag nor a completed scan proves output-to-target identity.
// Retained observations for nonmanaged registrations are history, not runtime
// authority. Keep the registration row but suppress its running observation.
async fn resolve_running_inventory_target(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
) -> Result<(
    SystemCveCurrentAuthorityState,
    Option<SystemCveRunningTarget>,
)> {
    let row = sqlx::query_as::<_, RunningMappingRow>(
        r#"WITH selected AS (
             SELECT system.id,system.hostname,system.flake_id,system.management_mode,
                    COALESCE(NULLIF(BTRIM(system.system_configuration_name), ''),system.hostname)
                      AS configuration_name
             FROM systems system WHERE system.id=$1
           ), observation AS (
             SELECT selected.*,state.id AS state_id,state.generation,
                    NULLIF(BTRIM(state.store_path), '') AS store_path,
                    state.generation_matches_current_store_path,
                    state.timestamp AS reported_at
             FROM selected LEFT JOIN LATERAL (
               SELECT candidate.id,candidate.generation,candidate.store_path,
                      candidate.generation_matches_current_store_path,candidate.timestamp
                FROM view_agent_current_system_states candidate WHERE candidate.hostname=selected.hostname
                 AND selected.management_mode='managed'
               ORDER BY candidate.timestamp DESC NULLS LAST,candidate.id DESC LIMIT 1
             ) state ON TRUE
           )
           SELECT observation.state_id IS NOT NULL AS state_present,
                  observation.store_path,observation.generation,
                  observation.generation_matches_current_store_path,
                  observation.reported_at,
                    matches.match_count,source.id AS derivation_id,source_commit.git_commit_hash AS commit_hash
           FROM observation
           CROSS JOIN LATERAL (
              SELECT COUNT(DISTINCT COALESCE(derivation.reused_from_derivation_id,derivation.id))::bigint AS match_count,
                     MIN(derivation.id) AS derivation_id
             FROM derivations derivation
             JOIN commits commit ON commit.id=derivation.commit_id
               AND commit.flake_id=observation.flake_id
             WHERE derivation.derivation_type='nixos'
               AND derivation.derivation_name=observation.configuration_name
               AND COALESCE(derivation.store_path,derivation.expected_store_path)=observation.store_path
             ) matches
            LEFT JOIN view_current_cve_authority authority ON authority.system_id=observation.id
            LEFT JOIN derivations source ON source.id=COALESCE(authority.derivation_id,matches.derivation_id)
            LEFT JOIN commits source_commit ON source_commit.id=source.commit_id"#,
    )
    .bind(system_id)
    .fetch_one(&mut **transaction)
    .await?;

    if !row.state_present {
        return Ok((SystemCveCurrentAuthorityState::NoRunningReport, None));
    }
    if row.generation.is_none()
        || row.store_path.is_none()
        || row.generation_matches_current_store_path != Some(true)
        || row.reported_at.is_none()
    {
        return Ok((SystemCveCurrentAuthorityState::InvalidRunningReport, None));
    }
    if row.match_count == 0 {
        return Ok((SystemCveCurrentAuthorityState::UnmappedRunning, None));
    }
    if row.match_count != 1 {
        return Ok((SystemCveCurrentAuthorityState::AmbiguousRunning, None));
    }
    let (Some(derivation_id), Some(commit_hash), Some(reported_at)) =
        (row.derivation_id, row.commit_hash, row.reported_at)
    else {
        return Err(anyhow::anyhow!("unique running mapping omitted identity"));
    };
    Ok((
        SystemCveCurrentAuthorityState::MappedRunningNoScan,
        Some(SystemCveRunningTarget {
            source_kind: Some("physical_artifact".into()),
            derivation_id,
            generation: row.generation,
            commit_hash,
            reported_at,
        }),
    ))
}

/// Fetches one CVE inventory source for the latest reported running target.
///
/// The function first resolves the latest reported running output to one
/// scoped derivation. Its completed schema-1 scan permits exact Current CVE
/// reads without depending on evaluation or retained-generation artifacts.
/// Missing, invalid, ambiguous, or unmatched observations return typed empty
/// states. It never unions sources or infers schema-1 observations from legacy
/// scan data.
///
/// All authority and row reads use one repeatable-read, read-only transaction.
/// Legacy rows have no exact observation identity and cannot authorize a
/// remediation mutation.
///
/// # Errors
///
/// Returns a database error if the consistent snapshot, authority, scan
/// provenance, or bounded finding rows cannot be loaded. Returns
/// [`SystemCveInventoryOverflow`] when the complete compatibility response
/// contains more than 1,000 stable rows.
pub async fn fetch_system_cve_inventory(
    pool: &PgPool,
    system_id: Uuid,
) -> Result<SystemCveInventoryQuery> {
    let inventory = fetch_system_cve_inventory_page(
        pool,
        system_id,
        &SystemCveInventoryPageRequest::legacy_complete(),
    )
    .await?;
    if inventory.has_more {
        return Err(SystemCveInventoryOverflow.into());
    }
    Ok(inventory)
}

/// Fetches one bounded inventory page without applying user visibility.
///
/// Authority selection, cursor validation, totals, and page rows share one
/// read-only repeatable-read transaction. Callers that serve an authenticated
/// request must use `fetch_authorized_system_cve_inventory_tx` instead.
///
/// # Errors
///
/// Returns a database error, malformed cursor error, or inventory-changed
/// conflict when the cursor binding no longer matches the selected source.
pub async fn fetch_system_cve_inventory_page(
    pool: &PgPool,
    system_id: Uuid,
    page: &SystemCveInventoryPageRequest,
) -> Result<SystemCveInventoryQuery> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *transaction)
        .await?;
    let inventory = fetch_system_cve_inventory_tx(&mut transaction, system_id, page).await?;
    transaction.commit().await?;
    Ok(inventory)
}

/// Fetches an inventory when the user can see the system in the same snapshot.
///
/// An active Viewer or Operator must have a current membership in the system's
/// environment. An active Admin can also read an unassigned system. The
/// visibility decision and evidence selection share one read-only,
/// repeatable-read transaction.
///
/// # Errors
///
/// Returns a database or pagination error. Returns `Ok(None)` when the system
/// is absent or hidden from the user.
pub async fn fetch_authorized_system_cve_inventory(
    pool: &PgPool,
    system_id: Uuid,
    user_id: Uuid,
) -> Result<Option<SystemCveInventoryQuery>> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *transaction)
        .await?;
    let inventory = fetch_authorized_system_cve_inventory_tx(
        &mut transaction,
        system_id,
        user_id,
        None,
        &SystemCveInventoryPageRequest::legacy_complete(),
    )
    .await?;
    transaction.commit().await?;
    match inventory {
        Some(inventory) if inventory.has_more => Err(SystemCveInventoryOverflow.into()),
        inventory => Ok(inventory),
    }
}

/// Fetches authorized inventory inside the caller's consistent snapshot.
///
/// # Errors
///
/// Returns a database or pagination error. Returns `Ok(None)` when the system
/// is absent or hidden from the user. Visibility is decided before cursor
/// parsing, which preserves hidden-as-absent non-disclosure.
///
/// `token_grant` is `Some` only for an `api` access token caller and holds
/// the token's immutable granted environments. The system must then also be
/// in an active granted environment. The check runs in the caller's snapshot,
/// together with the owner's current Admin role or membership, so a system
/// move or membership change between admission and this read cannot widen
/// access, and the owner's Admin role skips only the membership side.
pub(crate) async fn fetch_authorized_system_cve_inventory_tx(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    user_id: Uuid,
    token_grant: Option<&BTreeSet<Uuid>>,
    page: &SystemCveInventoryPageRequest,
) -> Result<Option<SystemCveInventoryQuery>> {
    let token_grant: Option<Vec<Uuid>> = token_grant.map(|ids| ids.iter().copied().collect());
    let visible = sqlx::query_scalar::<_, bool>(
        r#"SELECT EXISTS(
             SELECT 1 FROM systems system
             JOIN users actor ON actor.id=$2 AND actor.is_active
             WHERE system.id=$1
               AND EXISTS(
                 SELECT 1 FROM user_role_assignments assignment
                 WHERE assignment.user_id=actor.id
                   AND assignment.role IN ('viewer','operator','admin'))
               AND (
                 EXISTS(SELECT 1 FROM user_role_assignments assignment
                        WHERE assignment.user_id=actor.id AND assignment.role='admin')
                 OR EXISTS(SELECT 1 FROM user_environment_memberships membership
                           WHERE membership.user_id=actor.id
                             AND membership.environment_id=system.environment_id))
               AND ($3::uuid[] IS NULL OR EXISTS(
                 SELECT 1 FROM environments environment
                 WHERE environment.id=system.environment_id
                   AND environment.id=ANY($3::uuid[])
                   AND COALESCE(environment.is_active,false))))"#,
    )
    .bind(system_id)
    .bind(user_id)
    .bind(token_grant)
    .fetch_one(&mut **transaction)
    .await?;
    if !visible {
        return Ok(None);
    }
    // SECURITY: Cursor parsing occurs only after this visibility decision. A
    // hidden or absent system therefore returns the same result for every
    // cursor value and does not disclose source identity or cursor validity.
    let inventory = fetch_system_cve_inventory_tx(transaction, system_id, page).await?;
    Ok(Some(inventory))
}

/// Lists server-owned current, retained-generation, and derivation candidates.
///
/// The query returns `None` when the user cannot see the system. Candidate
/// identities are factual references, not authorization credentials; every
/// later inventory read revalidates the selected identity.
///
/// # Errors
///
/// Returns an error when visibility or candidate metadata cannot be loaded.
pub async fn fetch_authorized_system_cve_inventory_candidates(
    pool: &PgPool,
    system_id: Uuid,
    user_id: Uuid,
) -> Result<Option<Vec<SystemCveInventoryCandidate>>> {
    let visible = sqlx::query_scalar::<_, bool>(
        r#"SELECT EXISTS(
             SELECT 1 FROM systems system
             JOIN users actor ON actor.id=$2 AND actor.is_active
             WHERE system.id=$1
               AND EXISTS(SELECT 1 FROM user_role_assignments assignment
                 WHERE assignment.user_id=actor.id
                   AND assignment.role IN ('viewer','operator','admin'))
               AND (EXISTS(SELECT 1 FROM user_role_assignments assignment
                     WHERE assignment.user_id=actor.id AND assignment.role='admin')
                 OR EXISTS(SELECT 1 FROM user_environment_memberships membership
                     WHERE membership.user_id=actor.id
                       AND membership.environment_id=system.environment_id)))"#,
    )
    .bind(system_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    if !visible {
        return Ok(None);
    }

    let rows = sqlx::query(
        r#"WITH selected_system AS (
             SELECT system.id,system.hostname,system.flake_id,system.management_mode,
                    COALESCE(NULLIF(BTRIM(system.system_configuration_name), ''),system.hostname)
                      AS configuration_name
             FROM systems system WHERE system.id=$1
           ), latest_state AS (
             SELECT state.generation,state.store_path
             FROM selected_system system
             LEFT JOIN LATERAL (SELECT candidate.generation,candidate.store_path
                FROM view_agent_current_system_states candidate WHERE candidate.hostname=system.hostname
                 AND system.management_mode='managed'
               ORDER BY candidate.timestamp DESC NULLS LAST,candidate.id DESC LIMIT 1) state ON true
           ), candidates AS (
             SELECT 'current'::text AS kind,NULL::uuid AS generation_snapshot_id,
                    state.generation,derivation.id AS derivation_id,
                    commit.git_commit_hash,
                    TRUE AS is_current,
                    COALESCE(flake.snapshot_ready_at IS NOT NULL
                      AND head.commit_id=commit.id,FALSE) AS is_latest_per_flake
             FROM selected_system system CROSS JOIN latest_state state
             LEFT JOIN derivations derivation ON derivation.store_path=state.store_path
               AND derivation.derivation_name=system.configuration_name
               AND derivation.derivation_type='nixos'
             LEFT JOIN commits commit ON commit.id=derivation.commit_id
               AND commit.flake_id=system.flake_id
             LEFT JOIN flakes flake ON flake.id=system.flake_id
             LEFT JOIN flake_branch_commit_snapshot head ON head.flake_id=flake.id
               AND head.position=0
             WHERE system.management_mode='managed'
             UNION ALL
             SELECT 'retained_generation',retained.id,retained.generation,
                    derivation.id,commit.git_commit_hash,FALSE,
                    COALESCE(flake.snapshot_ready_at IS NOT NULL
                      AND head.commit_id=commit.id,FALSE)
             FROM selected_system system
             JOIN evaluation_generation_snapshots retained ON retained.system_id=system.id
             LEFT JOIN derivations derivation ON derivation.id=retained.derivation_id
               AND derivation.derivation_name=system.configuration_name
               AND derivation.derivation_type='nixos'
             LEFT JOIN commits commit ON commit.id=derivation.commit_id
               AND commit.flake_id=system.flake_id
             LEFT JOIN flakes flake ON flake.id=system.flake_id
             LEFT JOIN flake_branch_commit_snapshot head ON head.flake_id=flake.id
               AND head.position=0
             UNION ALL
              SELECT 'exact_derivation',NULL::uuid,NULL::int,derivation.id,
                     commit.git_commit_hash,
                     COALESCE(
                       state.store_path IS NOT NULL
                         AND derivation.store_path=state.store_path,
                       FALSE),
                    COALESCE(flake.snapshot_ready_at IS NOT NULL
                      AND head.commit_id=commit.id,FALSE)
             FROM selected_system system CROSS JOIN latest_state state
             JOIN commits commit ON commit.flake_id=system.flake_id
             JOIN derivations derivation ON derivation.commit_id=commit.id
               AND derivation.derivation_name=system.configuration_name
               AND derivation.derivation_type='nixos'
             LEFT JOIN flakes flake ON flake.id=system.flake_id
             LEFT JOIN flake_branch_commit_snapshot head ON head.flake_id=flake.id
               AND head.position=0
           )
           SELECT candidate.*,
                  scan.id AS scan_id,scan.completed_at,scan.scanner_name,
                  scan.scanner_version,scan.evidence_schema_version
           FROM candidates candidate
           LEFT JOIN LATERAL (SELECT item.id,item.completed_at,item.scanner_name,
                 item.scanner_version,item.evidence_schema_version
             FROM cve_scans item WHERE item.derivation_id=candidate.derivation_id
               AND item.status='completed' AND item.completed_at IS NOT NULL
             ORDER BY item.completed_at DESC,item.id DESC LIMIT 1) scan ON true
           ORDER BY candidate.is_current DESC,candidate.generation DESC NULLS LAST,
                    candidate.kind,candidate.derivation_id DESC NULLS LAST
           LIMIT 1000"#,
    )
    .bind(system_id)
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| {
            let kind: String = row.get("kind");
            let derivation_id: Option<i32> = row.get("derivation_id");
            let selection = match kind.as_str() {
                "current" => SystemCveInventorySelection::Current,
                "retained_generation" => SystemCveInventorySelection::RetainedGeneration {
                    generation_snapshot_id: row.get("generation_snapshot_id"),
                },
                "exact_derivation" => SystemCveInventorySelection::ExactDerivation {
                    derivation_id: derivation_id.ok_or_else(|| {
                        anyhow::anyhow!("exact derivation candidate omitted its identity")
                    })?,
                },
                _ => return Err(anyhow::anyhow!("unknown inventory candidate kind {kind}")),
            };
            let scan_id: Option<Uuid> = row.get("scan_id");
            let source = scan_id.map(|scan_id| SystemCveInventorySource {
                scan_id,
                scanner_name: row.get("scanner_name"),
                scanner_version: row.get("scanner_version"),
                completed_at: row.get("completed_at"),
            });
            let schema_version: Option<i32> = row.get("evidence_schema_version");
            Ok(SystemCveInventoryCandidate {
                selection,
                generation: row.get("generation"),
                commit_hash: row.get("git_commit_hash"),
                derivation_id,
                is_current: row.get("is_current"),
                is_latest_per_flake: row.get("is_latest_per_flake"),
                scan_available: source.is_some(),
                source,
                evidence_representation: schema_version.map(|version| {
                    if version == 1 {
                        SystemCveEvidenceRepresentation::Schema1Observations
                    } else {
                        SystemCveEvidenceRepresentation::Schema0Projection
                    }
                }),
                read_only: kind != "current",
            })
        })
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

// INVARIANT: The caller first validates derivation_id against the selected
// system, flake, and configuration. This separate lifecycle query must never
// select the completed source or infer mutation authority from an attempt.
/// Returns the latest lifecycle attempt for a previously authorized derivation.
///
/// # Errors
/// Returns database errors.
pub(crate) async fn newest_system_cve_attempt_tx(
    transaction: &mut Transaction<'_, Postgres>,
    derivation_id: i32,
) -> Result<Option<SystemCveInventoryAttempt>> {
    let row = sqlx::query_as::<_, (Uuid, i32, String, Option<DateTime<Utc>>)>(
        r#"SELECT id,derivation_id,COALESCE(NULLIF(status,''),'unknown')::text,
                  created_at
           FROM cve_scans WHERE derivation_id=$1
           ORDER BY COALESCE(created_at,scheduled_at) DESC NULLS LAST,id DESC
           LIMIT 1"#,
    )
    .bind(derivation_id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(row.map(
        |(scan_id, derivation_id, status, created_at)| SystemCveInventoryAttempt {
            scan_id,
            derivation_id,
            status,
            created_at,
        },
    ))
}

async fn fetch_historical_system_cve_inventory_tx(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    page: &SystemCveInventoryPageRequest,
) -> Result<SystemCveInventoryQuery> {
    // SECURITY: The browser supplies only a durable row identity. The server
    // proves system, flake, and effective configuration membership before it
    // resolves a derivation or scan. Store paths and commit hashes never grant
    // inventory access.
    let derivation_id = match page.selection {
        SystemCveInventorySelection::Current => {
            unreachable!("current target uses current resolver")
        }
        SystemCveInventorySelection::RetainedGeneration {
            generation_snapshot_id,
        } => {
            sqlx::query_scalar::<_, i32>(
                r#"SELECT derivation_execution_source(derivation.id)
                   FROM evaluation_generation_snapshots retained
                   JOIN systems system ON system.id=retained.system_id
                   JOIN derivations derivation ON derivation.id=retained.derivation_id
                     AND derivation.derivation_type='nixos'
                     AND derivation.derivation_name=COALESCE(
                       NULLIF(BTRIM(system.system_configuration_name), ''),system.hostname)
                   JOIN commits commit ON commit.id=derivation.commit_id
                     AND commit.flake_id=system.flake_id
                   WHERE retained.id=$2 AND retained.system_id=$1"#,
            )
            .bind(system_id)
            .bind(generation_snapshot_id)
            .fetch_optional(&mut **transaction)
            .await?
        }
        SystemCveInventorySelection::ExactDerivation { derivation_id } => {
            sqlx::query_scalar::<_, i32>(
                r#"SELECT derivation_execution_source(derivation.id)
                   FROM systems system
                   JOIN derivations derivation
                     ON derivation.id=$2 AND derivation.derivation_type='nixos'
                    AND derivation.derivation_name=COALESCE(
                      NULLIF(BTRIM(system.system_configuration_name), ''),system.hostname)
                   JOIN commits commit ON commit.id=derivation.commit_id
                    AND commit.flake_id=system.flake_id
                   WHERE system.id=$1"#,
            )
            .bind(system_id)
            .bind(derivation_id)
            .fetch_optional(&mut **transaction)
            .await?
        }
    }
    .ok_or(SystemCveInventoryPageError::TargetUnavailable)?;

    let attempt = newest_system_cve_attempt_tx(transaction, derivation_id).await?;

    let scan = sqlx::query_as::<_, (Uuid, DateTime<Utc>, String, Option<String>, i32)>(
        r#"SELECT id,completed_at,scanner_name,scanner_version,evidence_schema_version
           FROM cve_scans
           WHERE derivation_id=$1 AND status='completed' AND completed_at IS NOT NULL
           ORDER BY completed_at DESC,id DESC LIMIT 1"#,
    )
    .bind(derivation_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((scan_id, completed_at, scanner_name, scanner_version, schema_version)) = scan else {
        if let Some(cursor) = page.after.as_deref() {
            decode_system_cve_inventory_cursor(cursor)?;
            return Err(SystemCveInventoryPageError::InventoryChanged.into());
        }
        return Ok(SystemCveInventoryQuery {
            authority: SystemCveInventoryAuthority::NoScan,
            exact_authority_failure: None,
            source: None,
            attempt,
            current_state: None,
            running_target: None,
            selection: page.selection,
            evidence_representation: None,
            read_only: true,
            rows: Vec::new(),
            metadata: SystemCveInventoryMetadata::default(),
            unfiltered_findings: 0,
            inventory_revision: inventory_revision(&format!(
                "{system_id}|{:?}|no_scan",
                page.selection
            )),
            has_more: false,
            next_cursor: None,
        });
    };
    let evidence_representation = if schema_version == 1 {
        SystemCveEvidenceRepresentation::Schema1Observations
    } else {
        SystemCveEvidenceRepresentation::Schema0Projection
    };
    fetch_inventory_page_for_source(
        transaction,
        system_id,
        SystemCveInventoryAuthority::Legacy,
        None,
        SystemCveInventorySource {
            scan_id,
            scanner_name,
            scanner_version,
            completed_at,
        },
        attempt,
        None,
        page.selection,
        evidence_representation,
        true,
        None,
        page,
    )
    .await
}

/// Resolves one inventory page for the requested selection.
///
/// # Current authority rules
///
/// A `current` selection first checks the latest observation against every
/// physical artifact in the registered flake and effective configuration. Only
/// database-proven aliases collapse a match. One physical match selects the
/// actual source's newest completed schema-1 scan by
/// `completed_at DESC, id DESC`. That scan is exact Current CVE authority,
/// independent of retained Config or deployment provenance. Missing or
/// ambiguous mapping returns an explicit source-less state. This read does not
/// repair retained records or grant Config or rollback authority.
async fn fetch_system_cve_inventory_tx(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    page: &SystemCveInventoryPageRequest,
) -> Result<SystemCveInventoryQuery> {
    if page.selection != SystemCveInventorySelection::Current {
        return fetch_historical_system_cve_inventory_tx(transaction, system_id, page).await;
    }
    let (mapping_state, running_target) =
        resolve_running_inventory_target(transaction, system_id).await?;
    if running_target.is_none() {
        return empty_current_inventory(page, system_id, mapping_state, None, None, None);
    }
    let running_target = running_target
        .ok_or_else(|| anyhow::anyhow!("mapped running state omitted its derivation identity"))?;
    let attempt = newest_system_cve_attempt_tx(transaction, running_target.derivation_id).await?;
    // SECURITY: The shared CVE-only authority view selects the latest state
    // before validating generation/store agreement and counting all scoped
    // output candidates. A retained evaluation artifact is supplemental here.
    let authority = sqlx::query_as::<_, InventoryAuthorityRow>(
        r#"SELECT scan_id AS exact_scan_id,
                  scan_completed_at AS exact_completed_at,
                  scanner_name AS exact_scanner_name,
                  scanner_version AS exact_scanner_version
           FROM view_current_cve_authority
           WHERE system_id=$1 AND derivation_id=$2"#,
    )
    .bind(system_id)
    .bind(running_target.derivation_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if let Some(authority) = authority {
        let source = SystemCveInventorySource {
            scan_id: authority.exact_scan_id,
            scanner_name: authority.exact_scanner_name,
            scanner_version: authority.exact_scanner_version,
            completed_at: authority.exact_completed_at,
        };
        return fetch_inventory_page_for_source(
            transaction,
            system_id,
            SystemCveInventoryAuthority::Exact,
            None,
            source,
            attempt,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan),
            SystemCveInventorySelection::Current,
            SystemCveEvidenceRepresentation::Schema1Observations,
            false,
            Some(running_target),
            page,
        )
        .await;
    }

    empty_current_inventory(
        page,
        system_id,
        SystemCveCurrentAuthorityState::NoCurrentScan,
        Some(ExactCveAuthorityFailureReason::NoSchema1CurrentScan),
        Some(running_target),
        attempt,
    )
}

fn empty_current_inventory(
    page: &SystemCveInventoryPageRequest,
    system_id: Uuid,
    current_state: SystemCveCurrentAuthorityState,
    failure: Option<ExactCveAuthorityFailureReason>,
    running_target: Option<SystemCveRunningTarget>,
    attempt: Option<SystemCveInventoryAttempt>,
) -> Result<SystemCveInventoryQuery> {
    // SECURITY: Current has no evidence fallback. Substituting another
    // derivation's completed scan would present findings from a revision that
    // the system does not run and would let a stale scan authorize triage or
    // POA&M mutation. Both explicit states below are read-only, carry no
    // source, and return no rows.
    if let Some(cursor) = page.after.as_deref() {
        // A cursor was issued against a source that this read no longer
        // selects. Validate its encoding first so a malformed cursor keeps
        // returning 400 rather than 409.
        decode_system_cve_inventory_cursor(cursor)?;
        return Err(SystemCveInventoryPageError::InventoryChanged.into());
    }
    Ok(SystemCveInventoryQuery {
        authority: SystemCveInventoryAuthority::NoScan,
        exact_authority_failure: failure,
        source: None,
        attempt,
        current_state: Some(current_state),
        running_target: running_target.clone(),
        selection: SystemCveInventorySelection::Current,
        evidence_representation: None,
        read_only: true,
        rows: Vec::new(),
        metadata: SystemCveInventoryMetadata::default(),
        unfiltered_findings: 0,
        inventory_revision: inventory_revision(&format!(
            "{system_id}|current|{current_state:?}|{failure:?}|{running_target:?}"
        )),
        has_more: false,
        next_cursor: None,
    })
}

const EXACT_INVENTORY_CTE: &str = r#"WITH selected_observations AS (
             SELECT DISTINCT ON (observation.canonical_cve_id COLLATE "C",
                                   observation.canonical_package_name COLLATE "C")
                    observation.canonical_cve_id,observation.canonical_package_name,
                    observation.observed_package_name,
                    observation.observed_package_version,
                    observation.observed_derivation_path
             FROM cve_scan_vulnerability_observations observation
              WHERE observation.scan_id=$1 AND NOT observation.is_whitelisted
              ORDER BY observation.canonical_cve_id COLLATE "C",
                       observation.canonical_package_name COLLATE "C",
                       observation.observed_derivation_path COLLATE "C"
            ), inventory AS (
            SELECT $1::uuid AS scan_id,
                  observation.observed_derivation_path AS occurrence_derivation_path,
                  observation.canonical_cve_id AS cve_id,
                  observation.canonical_package_name,
                   observation.observed_package_name AS package_name,
                    observation.observed_package_version AS installed_version,
                    lower(severity_from_cvss(cve.cvss_v3_score)) AS severity,
                    cve.cvss_v3_score::double precision AS cvss_score,
                    scan.completed_at AS first_seen,
                    CASE WHEN EXISTS (
                      SELECT 1
                      FROM derivations package_derivation
                      JOIN package_vulnerabilities vulnerability
                        ON vulnerability.derivation_id=package_derivation.id
                       AND vulnerability.cve_id=observation.canonical_cve_id
                       AND vulnerability.fixed_version IS NOT NULL
                      WHERE package_derivation.derivation_path=
                            observation.observed_derivation_path
                    ) THEN 'fix_available' ELSE 'open' END AS status
           FROM selected_observations observation
           JOIN cve_scans scan ON scan.id=$1
           JOIN cves cve ON cve.id=observation.canonical_cve_id
             )"#;

const LEGACY_INVENTORY_CTE: &str = r#"WITH selected_findings AS (
              SELECT DISTINCT ON (
                       cve.id COLLATE "C",
                       COALESCE(package_derivation.pname,package_derivation.derivation_name) COLLATE "C")
                    scan.id AS scan_id,
                   package_derivation.derivation_path AS occurrence_derivation_path,
                  cve.id AS cve_id,
                  COALESCE(package_derivation.pname,package_derivation.derivation_name)
                    AS canonical_package_name,
                  package_derivation.derivation_name AS package_name,
                   COALESCE(package_derivation.version,'') AS installed_version,
                    lower(severity_from_cvss(cve.cvss_v3_score)) AS severity,
                    cve.cvss_v3_score::double precision AS cvss_score,
                    scan.completed_at AS first_seen,
                   CASE WHEN vulnerability.fixed_version IS NULL THEN 'open'
                        ELSE 'fix_available' END AS status
             FROM cve_scans scan
            JOIN scan_packages scan_package ON scan_package.scan_id=scan.id
           JOIN derivations package_derivation
             ON package_derivation.id=scan_package.derivation_id
             AND package_derivation.derivation_type='package'
           JOIN package_vulnerabilities vulnerability
             ON vulnerability.derivation_id=package_derivation.id
             AND NOT vulnerability.is_whitelisted
           JOIN cves cve ON cve.id=vulnerability.cve_id
              WHERE scan.id=$1
             ORDER BY cve.id COLLATE "C",
                      COALESCE(package_derivation.pname,package_derivation.derivation_name) COLLATE "C",
                      package_derivation.derivation_path COLLATE "C"
            ), inventory AS (
              SELECT * FROM selected_findings
             )"#;

const INVENTORY_FILTER_CTE: &str = r#", filtered AS (
              SELECT * FROM inventory
              WHERE ($3::text IS NULL OR cve_id ILIKE $3 ESCAPE '\'
                     OR canonical_package_name ILIKE $3 ESCAPE '\'
                     OR package_name ILIKE $3 ESCAPE '\'
                     OR installed_version ILIKE $3 ESCAPE '\')
                AND (cardinality($4::text[])=0 OR severity=ANY($4::text[]))
                AND (cardinality($5::text[])=0 OR status=ANY($5::text[]))
                AND ($6::text IS NULL OR canonical_package_name COLLATE "C"=$6)
            )"#;

/// Projects a previously authorized, sealed configuration scan with the shared
/// inventory and cursor. The result carries no running-system authority.
///
/// # Errors
/// Returns database, invalid cursor, or changed inventory errors.
pub(crate) async fn fetch_configuration_scan_page_tx(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    configuration_derivation_id: i32,
    source: SystemCveInventorySource,
    page: &SystemCveInventoryPageRequest,
) -> Result<SystemCveInventoryQuery> {
    fetch_inventory_page_for_source(
        transaction,
        system_id,
        SystemCveInventoryAuthority::Legacy,
        None,
        source,
        None,
        None,
        SystemCveInventorySelection::ExactDerivation {
            derivation_id: configuration_derivation_id,
        },
        SystemCveEvidenceRepresentation::Schema1Observations,
        true,
        None,
        page,
    )
    .await
}

async fn fetch_inventory_page_for_source(
    transaction: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    authority: SystemCveInventoryAuthority,
    exact_authority_failure: Option<ExactCveAuthorityFailureReason>,
    source: SystemCveInventorySource,
    attempt: Option<SystemCveInventoryAttempt>,
    current_state: Option<SystemCveCurrentAuthorityState>,
    selection: SystemCveInventorySelection,
    evidence_representation: SystemCveEvidenceRepresentation,
    read_only: bool,
    running_target: Option<SystemCveRunningTarget>,
    page: &SystemCveInventoryPageRequest,
) -> Result<SystemCveInventoryQuery> {
    let fingerprint = page.filter_fingerprint();
    let cursor = page
        .after
        .as_deref()
        .map(decode_system_cve_inventory_cursor)
        .transpose()?;
    if cursor.as_ref().is_some_and(|cursor| {
        cursor.system_id != system_id
            || cursor.authority != authority
            || cursor.source_scan_id != source.scan_id
            || cursor.selection != selection
            || cursor.evidence_representation != evidence_representation
            || cursor.filter_fingerprint != fingerprint
    }) {
        return Err(SystemCveInventoryPageError::InventoryChanged.into());
    }
    let after_cve = cursor
        .as_ref()
        .map(|cursor| cursor.canonical_cve_id.as_str());
    let after_package = cursor
        .as_ref()
        .map(|cursor| cursor.canonical_package_name.as_str());
    let search_pattern = page.search_pattern();
    let cte = match evidence_representation {
        SystemCveEvidenceRepresentation::Schema1Observations => EXACT_INVENTORY_CTE,
        SystemCveEvidenceRepresentation::Schema0Projection => LEGACY_INVENTORY_CTE,
    };
    let metadata_sql = inventory_metadata_sql(cte);
    let metadata = sqlx::query_as::<_, SystemCveInventoryMetadataRow>(&metadata_sql)
        .bind(source.scan_id)
        .bind(system_id)
        .bind(search_pattern.as_deref())
        .bind(&page.severities)
        .bind(&page.statuses)
        .bind(page.canonical_package())
        .bind(match authority {
            SystemCveInventoryAuthority::Exact => "exact",
            SystemCveInventoryAuthority::MappedRunning => "mapped_running",
            SystemCveInventoryAuthority::Legacy => "legacy",
            SystemCveInventoryAuthority::NoScan => "no_scan",
        })
        .fetch_one(&mut **transaction)
        .await?;
    let inventory_revision = inventory_revision(&metadata.revision_seed);
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.inventory_revision != inventory_revision)
    {
        return Err(SystemCveInventoryPageError::InventoryChanged.into());
    }
    let page_sql = inventory_page_sql(cte);
    let mut rows = sqlx::query_as::<_, ExactSystemVulnerabilityRow>(&page_sql)
        .bind(source.scan_id)
        .bind(system_id)
        .bind(search_pattern.as_deref())
        .bind(&page.severities)
        .bind(&page.statuses)
        .bind(page.canonical_package())
        .bind(after_cve)
        .bind(after_package)
        .bind(i64::from(page.limit) + 1)
        .fetch_all(&mut **transaction)
        .await?;
    let has_more = rows.len() > usize::from(page.limit);
    if has_more {
        rows.pop();
    }
    let next_cursor = if has_more {
        rows.last()
            .map(|row| {
                encode_system_cve_inventory_cursor(&SystemCveInventoryCursor {
                    version: SYSTEM_CVE_INVENTORY_CURSOR_VERSION,
                    system_id,
                    authority,
                    source_scan_id: source.scan_id,
                    selection,
                    evidence_representation,
                    filter_fingerprint: fingerprint,
                    inventory_revision: inventory_revision.clone(),
                    canonical_cve_id: row.cve_id.clone(),
                    canonical_package_name: row.canonical_package_name.clone(),
                })
            })
            .transpose()?
    } else {
        None
    };
    Ok(SystemCveInventoryQuery {
        authority,
        exact_authority_failure,
        source: Some(source),
        attempt,
        current_state,
        running_target,
        selection,
        evidence_representation: Some(evidence_representation),
        read_only,
        rows,
        metadata: SystemCveInventoryMetadata {
            total_findings: metadata.total_findings,
            total_cves: metadata.total_cves,
            total_packages: metadata.total_packages,
            cve_critical: Some(metadata.cve_critical),
            cve_high: Some(metadata.cve_high),
            severity: SystemCveInventorySeverityCounts {
                critical: metadata.critical,
                high: metadata.high,
                medium: metadata.medium,
                low: metadata.low,
                unknown: metadata.unknown,
            },
        },
        unfiltered_findings: metadata.unfiltered_findings,
        inventory_revision,
        has_more,
        next_cursor,
    })
}

fn inventory_metadata_sql(cte: &str) -> String {
    format!(
        r#"{cte}{INVENTORY_FILTER_CTE}
           , inventory_identity AS (
             SELECT COUNT(*) AS finding_count,
                    COALESCE(SUM(hashtextextended(jsonb_build_array(
                      cve_id,canonical_package_name,package_name,
                      installed_version,severity,status)::text,440))::text,'0') AS signature
             FROM inventory
           )
           SELECT COUNT(*)::bigint AS total_findings,
                  (SELECT finding_count FROM inventory_identity) AS unfiltered_findings,
                  COUNT(DISTINCT cve_id)::bigint AS total_cves,
                   COUNT(DISTINCT canonical_package_name)::bigint AS total_packages,
                   COUNT(DISTINCT cve_id) FILTER (WHERE severity='critical')::bigint AS cve_critical,
                   COUNT(DISTINCT cve_id) FILTER (WHERE severity='high')::bigint AS cve_high,
                  COUNT(*) FILTER (WHERE severity='critical')::bigint AS critical,
                  COUNT(*) FILTER (WHERE severity='high')::bigint AS high,
                  COUNT(*) FILTER (WHERE severity='medium')::bigint AS medium,
                  COUNT(*) FILTER (WHERE severity='low')::bigint AS low,
                  COUNT(*) FILTER (WHERE severity='unknown')::bigint AS unknown,
                  (SELECT concat_ws('|',$1::text,$2::text,$7::text,finding_count,signature)
                   FROM inventory_identity) AS revision_seed
           FROM filtered"#
    )
}

fn inventory_page_sql(cte: &str) -> String {
    format!(
        r#"{cte}{INVENTORY_FILTER_CTE}
           , selected_page AS (
             SELECT * FROM filtered
              WHERE ($7::text IS NULL OR
                    (cve_id COLLATE "C",canonical_package_name COLLATE "C") >
                     ($7::text COLLATE "C",$8::text COLLATE "C"))
             ORDER BY cve_id COLLATE "C",canonical_package_name COLLATE "C"
              LIMIT $9
           )
           SELECT filtered.scan_id,filtered.occurrence_derivation_path,
                  filtered.cve_id,filtered.canonical_package_name,
                  filtered.package_name,filtered.installed_version,
                  filtered.severity,filtered.cvss_score,
                  COALESCE(cve.description,'') AS description,
                   package_metadata.fixed_version,filtered.first_seen,
                  cve.published_date::timestamptz AS published_at,
                  filtered.status,
                  justification.category AS justification_category,
                  justification.reason AS justification_reason,
                  justification.updated_at AS justification_updated_at
           FROM selected_page filtered
           JOIN cves cve ON cve.id=filtered.cve_id
           LEFT JOIN LATERAL (
             SELECT vulnerability.fixed_version
             FROM derivations package_derivation
             JOIN package_vulnerabilities vulnerability
               ON vulnerability.derivation_id=package_derivation.id
              AND vulnerability.cve_id=filtered.cve_id
             WHERE package_derivation.derivation_path=
                   filtered.occurrence_derivation_path
             ORDER BY package_derivation.id DESC LIMIT 1
           ) package_metadata ON true
           LEFT JOIN LATERAL (
             SELECT candidate.category,candidate.reason,candidate.updated_at
             FROM system_cve_justifications candidate
             WHERE candidate.cve_id=filtered.cve_id
               AND (candidate.system_id=$2 OR candidate.system_id IS NULL)
             ORDER BY (candidate.system_id IS NOT NULL) DESC,
                      candidate.updated_at DESC LIMIT 1
           ) justification ON true
           ORDER BY filtered.cve_id COLLATE "C",
                    filtered.canonical_package_name COLLATE "C"
            LIMIT $9"#
    )
}

fn decode_system_cve_inventory_cursor(value: &str) -> Result<SystemCveInventoryCursor> {
    // SECURITY: The cursor is an unsigned position hint, not authority. A
    // caller can only skip rows in an inventory that visibility checks already
    // authorized; source, filter, and revision bindings are verified below.
    if value.is_empty() || value.len() > 8_192 {
        return Err(SystemCveInventoryPageError::InvalidCursor.into());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| SystemCveInventoryPageError::InvalidCursor)?;
    let cursor: SystemCveInventoryCursor =
        serde_json::from_slice(&bytes).map_err(|_| SystemCveInventoryPageError::InvalidCursor)?;
    if cursor.version != SYSTEM_CVE_INVENTORY_CURSOR_VERSION
        || cursor.filter_fingerprint.len() != 64
        || cursor.inventory_revision.len() != 64
        || cursor.canonical_cve_id.is_empty()
        || cursor.canonical_cve_id.len() > 20
        || cursor.canonical_package_name.is_empty()
        || cursor.canonical_package_name.len() > 4_096
    {
        return Err(SystemCveInventoryPageError::InvalidCursor.into());
    }
    Ok(cursor)
}

fn encode_system_cve_inventory_cursor(cursor: &SystemCveInventoryCursor) -> Result<String> {
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor)?);
    if encoded.len() > 8_192 {
        return Err(anyhow::anyhow!(
            "system CVE inventory cursor exceeds its bound"
        ));
    }
    Ok(encoded)
}

fn inventory_revision(seed: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(seed.as_bytes());
    hex::encode(digest.finalize())
}

/// Fetches vulnerabilities from the latest exact scan of the running output.
///
/// The shared Current CVE authority resolves the latest consistent observation,
/// unique scoped NixOS derivation, and newest completed schema-1 scan. Retained
/// evaluation-generation provenance is not required. One deterministic
/// occurrence represents each stable CVE and canonical-package identity.
///
/// # Errors
///
/// Returns a database error when authoritative evidence or current metadata
/// cannot be loaded.
pub async fn fetch_exact_system_vulnerabilities(
    pool: &PgPool,
    system_id: Uuid,
) -> Result<Vec<ExactSystemVulnerabilityRow>> {
    let rows = sqlx::query_as::<_, ExactSystemVulnerabilityRow>(
        r#"WITH authoritative_scan AS (
              SELECT system_id,scan_id,scan_completed_at AS completed_at
              FROM view_current_cve_authority WHERE system_id=$1
           ), selected_observations AS (
             SELECT DISTINCT ON (
                      observation.canonical_cve_id,
                      observation.canonical_package_name)
                    authority.system_id,authority.scan_id,
                    authority.completed_at,
                    observation.canonical_cve_id,
                    observation.canonical_package_name,
                    observation.observed_package_name,
                    observation.observed_package_version,
                    observation.observed_derivation_path
             FROM authoritative_scan authority
             JOIN cve_scan_vulnerability_observations observation
               ON observation.scan_id=authority.scan_id
             WHERE NOT observation.is_whitelisted
             ORDER BY observation.canonical_cve_id,
                      observation.canonical_package_name,
                      observation.observed_derivation_path
           )
           SELECT observation.scan_id,observation.observed_derivation_path
                      AS occurrence_derivation_path,
                  observation.canonical_cve_id AS cve_id,
                  observation.canonical_package_name,
                  observation.observed_package_name AS package_name,
                  observation.observed_package_version AS installed_version,
                  lower(severity_from_cvss(cve.cvss_v3_score)) AS severity,
                  cve.cvss_v3_score::double precision AS cvss_score,
                  COALESCE(cve.description,'') AS description,
                  package_metadata.fixed_version,
                  observation.completed_at AS first_seen,
                  cve.published_date::timestamptz AS published_at,
                  CASE WHEN package_metadata.fixed_version IS NULL
                       THEN 'open' ELSE 'fix_available' END AS status,
                  justification.category AS justification_category,
                  justification.reason AS justification_reason,
                  justification.updated_at AS justification_updated_at
           FROM selected_observations observation
           JOIN cves cve ON cve.id=observation.canonical_cve_id
           LEFT JOIN LATERAL (
             SELECT vulnerability.fixed_version
             FROM derivations package_derivation
             JOIN package_vulnerabilities vulnerability
               ON vulnerability.derivation_id=package_derivation.id
              AND vulnerability.cve_id=observation.canonical_cve_id
             WHERE package_derivation.derivation_path
                   =observation.observed_derivation_path
             ORDER BY package_derivation.id DESC LIMIT 1
           ) package_metadata ON true
           LEFT JOIN LATERAL (
             SELECT candidate.category,candidate.reason,candidate.updated_at
             FROM system_cve_justifications candidate
             WHERE candidate.cve_id=observation.canonical_cve_id
               AND (candidate.system_id=observation.system_id
                 OR candidate.system_id IS NULL)
             ORDER BY (candidate.system_id IS NOT NULL) DESC,
                      candidate.updated_at DESC
             LIMIT 1
           ) justification ON true
           ORDER BY cvss_score DESC NULLS LAST,cve_id,canonical_package_name
           LIMIT $2"#,
    )
    .bind(system_id)
    .bind(MAX_EXACT_SYSTEM_VULNERABILITIES)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Contains one current exact CVE occurrence on one system.
///
/// Each row comes from `view_current_exact_cve_occurrences`, which holds one
/// deterministic occurrence per system, canonical CVE, and canonical package
/// from the newest completed schema-1 scan of the system's running output.
#[derive(Debug, sqlx::FromRow)]
pub struct WorkItemRow {
    /// Identifies the affected system.
    pub system_id: Uuid,
    /// Gives the system hostname.
    pub hostname: String,
    /// Identifies the system's current environment.
    pub environment_id: Uuid,
    /// Gives the current environment name for display.
    pub environment_name: String,
    /// Identifies the scan that supplied the occurrence.
    pub scan_id: Uuid,
    /// Gives the scan completion time.
    pub scan_completed_at: DateTime<Utc>,
    /// Gives the canonical CVE identifier.
    pub cve_id: String,
    /// Gives the canonical package name.
    pub package_name: String,
    /// Gives the package version observed by the scan.
    pub installed_version: String,
    /// Gives the exact package derivation path observed by the scan.
    pub observed_derivation_path: String,
    /// Gives the known fixed version for this package derivation, if any.
    pub fixed_version: Option<String>,
    /// Gives `critical`, `high`, `medium`, `low`, or `unknown` from CVSS v3.
    pub severity: String,
}

/// Lists one keyset page of current exact CVE occurrences in the listed
/// environments.
///
/// Rows are ordered by canonical CVE, canonical package (both `COLLATE "C"`),
/// then system ID. `after` is the last key of the previous page in that order.
/// `severities` holds lowercase severity names; an empty slice applies no
/// severity filter. Severity uses the same `severity_from_cvss` expression as
/// the Fleet and System CVE inventories. The query returns at most `limit`
/// rows; callers request one extra row to detect another page.
///
/// SECURITY: An empty `environment_ids` slice returns no rows. It never means
/// all environments. Callers must pass only environments that the request is
/// authorized to read.
///
/// # Errors
///
/// Returns a database error when the page cannot be loaded.
pub async fn list_current_exact_work_items(
    pool: &PgPool,
    environment_ids: &[Uuid],
    severities: &[String],
    after: Option<(&str, &str, Uuid)>,
    limit: i64,
) -> Result<Vec<WorkItemRow>> {
    if environment_ids.is_empty() {
        return Ok(Vec::new());
    }
    // PERFORMANCE: The fixed-version lookup runs only for the page rows.
    let rows = sqlx::query_as::<_, WorkItemRow>(
        r#"WITH page AS (
             SELECT occurrence.system_id,system.hostname,occurrence.environment_id,
                    environment.name::text AS environment_name,occurrence.scan_id,
                    occurrence.completed_at AS scan_completed_at,occurrence.cve_id::text AS cve_id,
                    occurrence.package_name,occurrence.installed_version,
                    occurrence.observed_derivation_path,
                    lower(severity_from_cvss(cve.cvss_v3_score)) AS severity
             FROM view_current_exact_cve_occurrences occurrence
             JOIN systems system ON system.id=occurrence.system_id
             JOIN environments environment ON environment.id=occurrence.environment_id
             JOIN cves cve ON cve.id=occurrence.cve_id
             WHERE occurrence.environment_id=ANY($1)
               AND (cardinality($2::text[])=0
                    OR lower(severity_from_cvss(cve.cvss_v3_score))=ANY($2::text[]))
               AND ($3::text IS NULL OR
                    (occurrence.cve_id::text COLLATE "C",occurrence.package_name COLLATE "C",
                     occurrence.system_id) >
                    ($3::text COLLATE "C",$4::text COLLATE "C",$5::uuid))
             ORDER BY occurrence.cve_id::text COLLATE "C",occurrence.package_name COLLATE "C",
                      occurrence.system_id
             LIMIT $6
           )
           SELECT page.*,package_metadata.fixed_version::text AS fixed_version
           FROM page
           LEFT JOIN LATERAL (
             SELECT vulnerability.fixed_version
             FROM derivations package_derivation
             JOIN package_vulnerabilities vulnerability
               ON vulnerability.derivation_id=package_derivation.id
              AND vulnerability.cve_id=page.cve_id
             WHERE package_derivation.derivation_path=page.observed_derivation_path
             ORDER BY package_derivation.id DESC LIMIT 1
           ) package_metadata ON true
           ORDER BY page.cve_id COLLATE "C",page.package_name COLLATE "C",page.system_id"#,
    )
    .bind(environment_ids)
    .bind(severities)
    .bind(after.map(|key| key.0))
    .bind(after.map(|key| key.1))
    .bind(after.map(|key| key.2))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Describes the current CVE authority target of one system.
///
/// The values come from `view_current_cve_authority`: the latest consistent
/// running report, its unique NixOS derivation, and that derivation's newest
/// completed schema-1 scan. Flake repository URLs are never selected because
/// they can embed credentials.
#[derive(Debug, sqlx::FromRow)]
pub struct CurrentCveAuthorityTarget {
    /// Identifies the authoritative scan.
    pub scan_id: Uuid,
    /// Gives the scan completion time.
    pub scan_completed_at: DateTime<Utc>,
    /// Gives the scanner name recorded at completion.
    pub scanner_name: String,
    /// Gives the scanner version when recorded.
    pub scanner_version: Option<String>,
    /// Gives the generation from the latest running report.
    pub generation: Option<i32>,
    /// Gives the running system store path from the latest report.
    pub store_path: Option<String>,
    /// Gives the scanned NixOS derivation path when recorded.
    pub derivation_path: Option<String>,
    /// Gives the full commit hash of the scanned derivation's source commit.
    pub commit_hash: Option<String>,
}

/// Returns the current CVE authority target of one system, if one exists.
///
/// The caller must authorize the system before this call. `None` means the
/// system has no current exact CVE authority.
///
/// # Errors
///
/// Returns a database error when the target cannot be loaded.
pub async fn fetch_current_cve_authority_target(
    pool: &PgPool,
    system_id: Uuid,
) -> Result<Option<CurrentCveAuthorityTarget>> {
    let row = sqlx::query_as::<_, CurrentCveAuthorityTarget>(
        r#"SELECT authority.scan_id,authority.scan_completed_at,
                  authority.scanner_name::text AS scanner_name,
                  authority.scanner_version::text AS scanner_version,
                  authority.generation,authority.store_path::text AS store_path,
                  derivation.derivation_path::text AS derivation_path,
                  source_commit.git_commit_hash::text AS commit_hash
           FROM view_current_cve_authority authority
           LEFT JOIN derivations derivation ON derivation.id=authority.derivation_id
           LEFT JOIN commits source_commit ON source_commit.id=authority.commit_id
           WHERE authority.system_id=$1
           ORDER BY authority.scan_completed_at DESC,authority.scan_id DESC
           LIMIT 1"#,
    )
    .bind(system_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

fn default_cve_fleet_stats() -> CveFleetStats {
    CveFleetStats {
        total_cves: 0,
        critical: 0,
        high: 0,
        medium: 0,
        low: 0,
        exploited: 0,
        fixable: 0,
        environments_affected: 0,
        systems_affected: 0,
        exact_systems_affected: 0,
        legacy_systems_affected: 0,
        current_systems_affected: 0,
        scheduled_deployment_target_systems: 0,
        historical_inventory_systems: 0,
        no_scan_systems: 0,
        outstanding: 0,
        accepted: 0,
        scheduled: 0,
    }
}

// SECURITY: Scope current, scheduled-target, and historical authorities before
// aggregation. Mutation and disposition code does not use this read CTE.
const FLEET_INVENTORY_LIST_CTE: &str = r#"
WITH exact_authority_systems AS (
  SELECT system_id,scan_id
  FROM view_current_cve_authority
  WHERE $1::uuid[] IS NULL OR environment_id=ANY($1)
), exact_subjects AS (
  SELECT DISTINCT ON (occurrence.system_id,occurrence.cve_id,occurrence.package_name)
         occurrence.system_id,occurrence.environment_id,occurrence.environment_name,
         occurrence.cve_id,occurrence.package_name,occurrence.installed_version,
         package_metadata.fixed_version,occurrence.completed_at,
         'current'::text AS inventory_section
   FROM view_current_exact_cve_occurrences occurrence
   JOIN exact_authority_systems exact ON exact.system_id=occurrence.system_id
     AND exact.scan_id=occurrence.scan_id
  LEFT JOIN LATERAL (
    SELECT vulnerability.fixed_version
    FROM derivations package_derivation
    JOIN package_vulnerabilities vulnerability
      ON vulnerability.derivation_id=package_derivation.id
     AND vulnerability.cve_id=occurrence.cve_id
    WHERE package_derivation.derivation_path=occurrence.observed_derivation_path
    ORDER BY package_derivation.id DESC LIMIT 1
  ) package_metadata ON true
  WHERE $1::uuid[] IS NULL OR occurrence.environment_id=ANY($1)
  ORDER BY occurrence.system_id,occurrence.cve_id,occurrence.package_name,
           occurrence.observed_derivation_path
), scheduled_authority_systems AS (
  SELECT target.system_id,target.scan_id
  FROM view_active_scheduled_cve_scan_targets target
  WHERE $1::uuid[] IS NULL OR target.environment_id=ANY($1)
), scheduled_subjects AS (
  SELECT DISTINCT ON (occurrence.system_id,occurrence.cve_id,occurrence.package_name)
         occurrence.system_id,occurrence.environment_id,occurrence.environment_name,
         occurrence.cve_id,occurrence.package_name,occurrence.installed_version,
         package_metadata.fixed_version,occurrence.completed_at,
         'scheduled_deployment_target'::text AS inventory_section
  FROM view_active_scheduled_exact_cve_occurrences occurrence
  LEFT JOIN LATERAL (
    SELECT vulnerability.fixed_version
    FROM derivations package_derivation
    JOIN package_vulnerabilities vulnerability
      ON vulnerability.derivation_id=package_derivation.id
     AND vulnerability.cve_id=occurrence.cve_id
    WHERE package_derivation.derivation_path=occurrence.observed_derivation_path
    ORDER BY package_derivation.id DESC LIMIT 1
  ) package_metadata ON true
  WHERE $1::uuid[] IS NULL OR occurrence.environment_id=ANY($1)
  ORDER BY occurrence.system_id,occurrence.cve_id,occurrence.package_name,
           occurrence.observed_derivation_path
), historical_subjects AS (
  SELECT DISTINCT ON (
           system.id,view.cve_id,COALESCE(view.package_pname,view.package_name))
         system.id AS system_id,system.environment_id,environment.name AS environment_name,
         view.cve_id,COALESCE(view.package_pname,view.package_name) AS package_name,
         COALESCE(view.package_version,'') AS installed_version,view.fixed_version,
         view.completed_at,
          'historical'::text AS inventory_section
  FROM view_system_vulnerabilities view
  JOIN systems system ON system.hostname=view.hostname AND system.is_active
  LEFT JOIN environments environment ON environment.id=system.environment_id
  WHERE ($1::uuid[] IS NULL OR system.environment_id=ANY($1))
    AND NOT EXISTS(
      SELECT 1 FROM exact_authority_systems exact
      WHERE exact.system_id=system.id)
    AND NOT EXISTS(
      SELECT 1 FROM scheduled_authority_systems scheduled
      WHERE scheduled.system_id=system.id)
  ORDER BY system.id,view.cve_id,COALESCE(view.package_pname,view.package_name),
           view.derivation_path
), inventory_subjects AS (
  SELECT * FROM exact_subjects
  UNION ALL
  SELECT * FROM scheduled_subjects
  UNION ALL
  SELECT * FROM historical_subjects
), inventory_list AS (
  SELECT subject.cve_id,cve.cvss_v3_score,
         severity_from_cvss(cve.cvss_v3_score) AS severity,
         COALESCE(NULLIF(btrim(cve.description),''),cve.id) AS title,
         cve.vector AS cvss_vector,cve.published_date,cve.exploited,
          subject.package_name,COALESCE(
            max(subject.installed_version) FILTER (WHERE subject.inventory_section='current'),
            max(subject.installed_version) FILTER (
              WHERE subject.inventory_section='scheduled_deployment_target'),
            max(subject.installed_version)
          ) AS installed_version,
         max(subject.fixed_version) AS fixed_version,
         CASE WHEN max(subject.fixed_version) IS NULL THEN 'open'
              ELSE 'fix_available' END AS fix_status,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section IN ('current','scheduled_deployment_target'))::bigint
            AS affected_count,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section IN ('current','scheduled_deployment_target'))::bigint
            AS exact_affected_count,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section='historical')::bigint
            AS legacy_affected_count,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section='current')::bigint AS current_affected_count,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section='scheduled_deployment_target')::bigint
            AS scheduled_deployment_target_count,
          count(DISTINCT subject.system_id) FILTER (
            WHERE subject.inventory_section='historical')::bigint
            AS historical_inventory_count,
          array_agg(DISTINCT subject.environment_name ORDER BY subject.environment_name)
            FILTER (WHERE subject.environment_name IS NOT NULL
              AND subject.inventory_section IN ('current','scheduled_deployment_target'))
            AS affected_environments,
         min(subject.completed_at) AS first_seen,max(subject.completed_at) AS last_seen,
         COALESCE(EXTRACT(EPOCH FROM (now()-cve.published_date))/86400,0)::integer
           AS age_days,
          CASE WHEN NOT bool_or(subject.inventory_section='current') THEN 'inventory_only'
               ELSE COALESCE(max(exact_list.triage_status),'outstanding') END AS triage_status
  FROM inventory_subjects subject
  JOIN cves cve ON cve.id=subject.cve_id
  LEFT JOIN cve_list_for_environment_scope($1) exact_list
    ON exact_list.cve_id=subject.cve_id
   AND exact_list.package_name=subject.package_name
  GROUP BY subject.cve_id,cve.id,cve.cvss_v3_score,cve.description,cve.vector,
           cve.published_date,cve.exploited,subject.package_name
)
"#;

// SECURITY: Filter the already scoped CVE/package list before joining back to
// scoped subject rows. A page limit here would silently omit host memberships.
// PERFORMANCE: `deployment_status_once` is MATERIALIZED so PostgreSQL builds
// `view_system_deployment_status` once per statement. The planner estimates
// `visible_members` at one row; without the fence it re-ran the view for each
// membership row (21,044 times, 272 s, on the reckless production snapshot).
// `visible_members` carries the pair severity, exploit, and fix fields so that
// group aggregation does not join `filtered_pairs` a second time.
const FLEET_INVENTORY_PROJECTION_CTE: &str = r#"
, deployment_status_once AS MATERIALIZED (
  SELECT hostname,deployment_status FROM view_system_deployment_status
), filtered_pairs AS (
  SELECT item.*
  FROM inventory_list item
  WHERE ($3::text[] IS NULL OR UPPER(item.severity)=ANY($3))
    AND ($4::text[] IS NULL
      OR ('available'=ANY($4) AND item.fix_status='fix_available')
      OR ('pending'=ANY($4) AND item.fix_status='open')
      OR ('exploited'=ANY($4) AND item.exploited))
    AND ($5::text[] IS NULL OR LOWER(item.triage_status)=ANY($5))
    AND ($6::text IS NULL OR item.package_name ILIKE $6 ESCAPE '\')
    AND ($7::text IS NULL OR item.cve_id ILIKE $7 ESCAPE '\'
      OR item.package_name ILIKE $7 ESCAPE '\' OR item.title ILIKE $7 ESCAPE '\')
), visible_members AS (
  SELECT subject.*,system.hostname,flake.name AS flake_name,
         status.deployment_status,pair.severity AS pair_severity,
         pair.exploited AS pair_exploited,pair.fix_status AS pair_fix_status
  FROM inventory_subjects subject
  JOIN filtered_pairs pair ON pair.cve_id=subject.cve_id
    AND pair.package_name IS NOT DISTINCT FROM subject.package_name
  JOIN systems system ON system.id=subject.system_id AND system.is_active
  LEFT JOIN flakes flake ON flake.id=system.flake_id
  LEFT JOIN deployment_status_once status ON status.hostname=system.hostname
  WHERE ($2::uuid[] IS NULL OR subject.environment_id=ANY($2))
)
"#;

/// Returns [`FLEET_INVENTORY_LIST_CTE`] restricted to the requested
/// environment list bound at `requested` (a `uuid[]` parameter placeholder).
fn scoped_list_cte(requested: &str) -> String {
    // SECURITY: Intersect the optional environment list with the authorized
    // scope *inside* each inventory authority, before pair status aggregation.
    // Unauthorized IDs drop out of the intersection. A list with no
    // authorized ID becomes an empty scope, never an all-scope NULL.
    FLEET_INVENTORY_LIST_CTE.replace(
        "$1",
        &format!(
            "(CASE WHEN {requested}::uuid[] IS NULL THEN $1::uuid[] \
             WHEN $1::uuid[] IS NULL THEN {requested}::uuid[] \
             ELSE ARRAY(SELECT unnest($1::uuid[]) INTERSECT \
             SELECT unnest({requested}::uuid[])) END)"
        ),
    )
}

fn projection_cte() -> String {
    scoped_list_cte("$2")
}

fn projection_page(params: &CveInventoryProjectionParams) -> Result<(i64, i64)> {
    let offset = params.offset.unwrap_or(0);
    let limit = params.limit.unwrap_or(100);
    anyhow::ensure!(
        (0..=i64::MAX - 200).contains(&offset) && (1..=200).contains(&limit),
        "offset must be nonnegative and limit must be 1..200"
    );
    Ok((offset, limit))
}

fn projection_query<'a>(
    sql: &'a str,
    scope: &'a CveReadScope,
    params: &'a CveInventoryProjectionParams,
) -> sqlx::query::Query<'a, Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(sql)
        .bind(scope.environment_ids())
        .bind(params.environment_id.as_deref())
        .bind(severity_filter_values(params.severity.as_deref()))
        .bind(status_filter_values(params.fix_status.as_deref()))
        .bind(status_filter_values(params.triage_status.as_deref()))
        .bind(params.package.as_deref().map(cve_substring_pattern))
        .bind(params.search.as_deref().map(cve_substring_pattern))
}

/// Starts the read-only repeatable-read snapshot for one projection request.
///
/// Every statement of the request runs in this transaction, so totals and page
/// rows describe the same inventory.
async fn begin_projection_read(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    // PERFORMANCE: The projection's optional filters (`$n IS NULL OR ...`)
    // make a cached generic plan estimate one filtered pair. That plan joins
    // pairs to memberships with nested loops (40 million rejected rows, about
    // 9 s on the reckless snapshot). A custom plan uses the bound values and
    // took 1.3 s. `auto` mode can switch to the generic plan after five runs
    // on one pooled connection, so this transaction forces custom plans.
    sqlx::query("SET LOCAL plan_cache_mode = force_custom_plan")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Splits a projection result into its complete total and its page rows.
///
/// The statement LEFT JOINs a one-row `page_total` side to the page. A NULL
/// `key` column in the first row means that the page is empty; the LEFT JOIN
/// then returns that row only.
fn split_page_total<'r>(
    rows: &'r [sqlx::postgres::PgRow],
    key: &str,
) -> Result<(i64, &'r [sqlx::postgres::PgRow])> {
    let first = rows
        .first()
        .ok_or_else(|| anyhow::anyhow!("projection statement returned no total row"))?;
    let total: i64 = first.try_get("page_total")?;
    let empty = sqlx::ValueRef::is_null(&first.try_get_raw(key)?);
    Ok((total, if empty { &[] } else { rows }))
}

/// Returns a page of environment or host aggregates over the complete filtered
/// scoped inventory. Severity, exploited and patchable counts each count one
/// exact CVE/package pair per group, even across overlapping inventory sections.
/// Package and search filters match case-insensitive literal substrings.
/// `total_active_hosts` includes active hosts without findings for environments
/// only. It does not establish scan coverage or clean hosts.
///
/// # Errors
///
/// Returns a validation or database error when the page cannot be loaded.
pub async fn fetch_cve_inventory_groups(
    pool: &PgPool,
    scope: &CveReadScope,
    params: &CveInventoryProjectionParams,
) -> Result<CveInventoryGroupPage> {
    let (offset, limit) = projection_page(params)?;
    anyhow::ensure!(
        matches!(params.group_by.as_str(), "environment" | "host"),
        "group_by must be environment or host"
    );
    let sql = format!(
        "{}{FLEET_INVENTORY_PROJECTION_CTE}{}",
        projection_cte(),
        // INVARIANT: `visible_members` has one `filtered_pairs` row per
        // membership, so its `pair_*` fields equal the former second join.
        // PERFORMANCE: The one-row `total` side keeps the complete group count
        // when the requested page is past the end. The page is then one row
        // of NULL group fields, which the caller skips. One statement builds
        // the inventory once instead of once for a count and once for rows.
        r#", grouped AS MATERIALIZED (
          SELECT CASE WHEN $8='host' THEN member.system_id ELSE member.environment_id END AS group_id,
                  CASE WHEN $8='host' THEN member.hostname
                       ELSE COALESCE(environment.name,'Unassigned') END AS name,
                  count(DISTINCT (member.cve_id,member.package_name))::bigint AS cve_package_count,
                  count(DISTINCT member.cve_id)::bigint AS cve_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE UPPER(member.pair_severity)='CRITICAL')::bigint AS critical_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE UPPER(member.pair_severity)='HIGH')::bigint AS high_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE UPPER(member.pair_severity)='MEDIUM')::bigint AS medium_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE UPPER(member.pair_severity)='LOW')::bigint AS low_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE UPPER(member.pair_severity) NOT IN ('CRITICAL','HIGH','MEDIUM','LOW'))::bigint AS unknown_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE member.pair_exploited)::bigint AS exploited_pair_count,
                  count(DISTINCT (member.cve_id,member.package_name)) FILTER (WHERE member.pair_fix_status='fix_available')::bigint AS patchable_pair_count,
                 count(DISTINCT member.system_id)::bigint AS host_count,
                 count(DISTINCT member.system_id) FILTER (WHERE member.inventory_section='current')::bigint AS current_host_count,
                 count(DISTINCT member.system_id) FILTER (WHERE member.inventory_section='scheduled_deployment_target')::bigint AS scheduled_host_count,
                 count(DISTINCT member.system_id) FILTER (WHERE member.inventory_section='historical')::bigint AS historical_host_count,
                 CASE WHEN $8='host' THEN max(member.flake_name) END AS flake_name,
                 CASE WHEN $8='host' THEN max(member.deployment_status) END AS deployment_status
          FROM visible_members member
          LEFT JOIN environments environment ON environment.id=member.environment_id
          GROUP BY CASE WHEN $8='host' THEN member.system_id ELSE member.environment_id END,
                   CASE WHEN $8='host' THEN member.hostname ELSE COALESCE(environment.name,'Unassigned') END
        ), total AS (
          SELECT count(*)::bigint AS page_total FROM grouped
        )
        SELECT total.page_total,page.*
        FROM total
        LEFT JOIN LATERAL (
          SELECT group_id,name,cve_package_count,cve_count,
                 critical_pair_count,high_pair_count,medium_pair_count,low_pair_count,
                 unknown_pair_count,exploited_pair_count,patchable_pair_count,
                 host_count,current_host_count,scheduled_host_count,historical_host_count,
                 CASE WHEN $8='environment' THEN (
                   SELECT count(*)::bigint FROM systems active_host
                   WHERE active_host.is_active
                     AND active_host.environment_id IS NOT DISTINCT FROM grouped.group_id
                     AND ($1::uuid[] IS NULL OR active_host.environment_id=ANY($1))
                     AND ($2::uuid[] IS NULL OR active_host.environment_id=ANY($2))
                 ) END AS total_active_hosts,
                 flake_name,deployment_status
          FROM grouped ORDER BY name COLLATE "C",group_id NULLS FIRST
          OFFSET $9 LIMIT $10
        ) page ON true
        ORDER BY page.name COLLATE "C",page.group_id NULLS FIRST"#
    );
    let mut tx = begin_projection_read(pool).await?;
    let rows = projection_query(&sql, scope, params)
        .bind(&params.group_by)
        .bind(offset)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let (total, page) = split_page_total(&rows, "name")?;
    let items = page
        .iter()
        .map(CveInventoryGroup::from_row)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let next_offset =
        (offset + (items.len() as i64) < total).then_some(offset + items.len() as i64);
    Ok(CveInventoryGroupPage {
        items,
        total,
        next_offset,
    })
}

/// Returns paged exact host/CVE/package memberships in one query per page.
/// `group_id=None` selects unassigned environment hosts, never all groups.
/// Historical memberships are read-only; no row asserts a clean scan.
/// Package and search filters match case-insensitive literal substrings.
///
/// # Errors
///
/// Returns a validation or database error when the page cannot be loaded.
pub async fn fetch_cve_inventory_members(
    pool: &PgPool,
    scope: &CveReadScope,
    params: &CveInventoryProjectionParams,
) -> Result<CveInventoryMemberPage> {
    let (offset, limit) = projection_page(params)?;
    anyhow::ensure!(
        matches!(params.group_by.as_str(), "environment" | "host"),
        "group_by must be environment or host"
    );
    anyhow::ensure!(
        params.group_by != "host" || params.group_id.is_some(),
        "host membership requires group_id"
    );
    let sql = format!(
        "{}{FLEET_INVENTORY_PROJECTION_CTE}{}",
        projection_cte(),
        // PERFORMANCE: The one-row `total` side keeps the complete membership
        // count for a page past the end in the same single statement. See
        // `fetch_cve_inventory_groups`.
        r#", selected AS MATERIALIZED (
          SELECT member.* FROM visible_members member
          WHERE CASE WHEN $8='host' THEN member.system_id=$9
                     ELSE member.environment_id IS NOT DISTINCT FROM $9 END
        ), total AS (
          SELECT count(*)::bigint AS page_total FROM selected
        )
        SELECT total.page_total,page.*
        FROM total
        LEFT JOIN LATERAL (
          SELECT cve_id,package_name,system_id,environment_id,hostname,
                 inventory_section,installed_version,deployment_status,flake_name
          FROM selected
          ORDER BY cve_id COLLATE "C",package_name COLLATE "C",system_id,
                   inventory_section COLLATE "C"
          OFFSET $10 LIMIT $11
        ) page ON true
        ORDER BY page.cve_id COLLATE "C",page.package_name COLLATE "C",page.system_id,
                 page.inventory_section COLLATE "C""#
    );
    let mut tx = begin_projection_read(pool).await?;
    let rows = projection_query(&sql, scope, params)
        .bind(&params.group_by)
        .bind(params.group_id)
        .bind(offset)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let (total, page) = split_page_total(&rows, "cve_id")?;
    let items = page
        .iter()
        .map(CveInventoryMember::from_row)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let next_offset =
        (offset + (items.len() as i64) < total).then_some(offset + items.len() as i64);
    Ok(CveInventoryMemberPage {
        items,
        total,
        next_offset,
    })
}

/// Returns a bounded CVE/package page and an untruncated filtered total.
/// Scope and the optional environment filter apply before pair aggregation.
/// Package and search filters match case-insensitive literal substrings.
/// The stable order matches [`fetch_cve_list`]. Separate page requests may
/// observe different snapshots if inventory changes between requests.
/// Package host unions are available only for a complete first page and use
/// the same read-only repeatable-read snapshot as its count and pair rows.
///
/// # Errors
///
/// Returns an error for invalid paging or a failed database read.
pub async fn fetch_cve_inventory_pairs(
    pool: &PgPool,
    scope: &CveReadScope,
    params: &CveInventoryProjectionParams,
) -> Result<CveInventoryPairPage> {
    let (offset, limit) = projection_page(params)?;
    let cte = format!("{}{FLEET_INVENTORY_PROJECTION_CTE}", projection_cte());
    let count_sql = format!("{cte} SELECT count(*)::bigint FROM filtered_pairs");
    let page_sql = format!(
        "{cte}{}",
        r#"SELECT cve_id,cvss_v3_score::real AS cvss_v3_score,
                  UPPER(COALESCE(severity,'UNKNOWN')) AS severity,
                  COALESCE(title,'') AS title,cvss_vector,published_date,
                  COALESCE(exploited,false) AS exploited,package_name,
                  installed_version,fixed_version,
                  COALESCE(fix_status,'open') AS fix_status,
                  COALESCE(affected_count,0)::bigint AS affected_count,
                  exact_affected_count,legacy_affected_count,current_affected_count,
                  scheduled_deployment_target_count,historical_inventory_count,
                  affected_environments,first_seen,last_seen,
                  COALESCE(age_days,0)::int AS age_days,
                  LOWER(COALESCE(triage_status,'outstanding')) AS triage_status
           FROM filtered_pairs
           ORDER BY
             CASE WHEN $8='severity' THEN CASE UPPER(severity)
               WHEN 'CRITICAL' THEN 1 WHEN 'HIGH' THEN 2
               WHEN 'MEDIUM' THEN 3 WHEN 'LOW' THEN 4 ELSE 5 END END ASC NULLS LAST,
             CASE WHEN $8='severity' THEN cvss_v3_score END DESC NULLS LAST,
             CASE WHEN $8='cvss' THEN cvss_v3_score END DESC NULLS LAST,
             CASE WHEN $8='age' THEN age_days END ASC NULLS LAST,
             CASE WHEN $8='affected' THEN affected_count END DESC NULLS LAST,
             cve_id COLLATE "C" ASC,package_name COLLATE "C" ASC
           OFFSET $9 LIMIT $10"#
    );
    let union_sql = format!(
        "{cte}{}",
        r#"SELECT member.package_name,
                  count(DISTINCT member.cve_id)::bigint AS pair_count,
                  count(DISTINCT member.system_id) FILTER (
                    WHERE member.inventory_section IN ('current','scheduled_deployment_target')
                  )::bigint AS affected_system_count
           FROM visible_members member
           GROUP BY member.package_name
           ORDER BY member.package_name COLLATE "C" NULLS FIRST"#
    );
    // Both statements must see the same scoped inventory snapshot, including
    // an empty page requested past the end of the filtered pair set.
    let mut tx = begin_projection_read(pool).await?;
    let total: i64 = projection_query(&count_sql, scope, params)
        .fetch_one(&mut *tx)
        .await?
        .try_get(0)?;
    let items = sqlx::query_as::<_, CveListItem>(&page_sql)
        .bind(scope.environment_ids())
        .bind(params.environment_id.as_deref())
        .bind(severity_filter_values(params.severity.as_deref()))
        .bind(status_filter_values(params.fix_status.as_deref()))
        .bind(status_filter_values(params.triage_status.as_deref()))
        .bind(params.package.as_deref().map(cve_substring_pattern))
        .bind(params.search.as_deref().map(cve_substring_pattern))
        .bind(params.sort.as_deref().unwrap_or("severity"))
        .bind(offset)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    // INVARIANT: A package union cannot be reconstructed from pair counts:
    // two pairs may share a host. Read membership only after proving that this
    // first page contains the entire filtered pair set in this snapshot.
    let package_host_unions = if offset == 0 && total <= limit && items.len() as i64 == total {
        sqlx::query_as::<_, CveInventoryPackageHostUnion>(&union_sql)
            .bind(scope.environment_ids())
            .bind(params.environment_id.as_deref())
            .bind(severity_filter_values(params.severity.as_deref()))
            .bind(status_filter_values(params.fix_status.as_deref()))
            .bind(status_filter_values(params.triage_status.as_deref()))
            .bind(params.package.as_deref().map(cve_substring_pattern))
            .bind(params.search.as_deref().map(cve_substring_pattern))
            .fetch_all(&mut *tx)
            .await?
    } else {
        Vec::new()
    };
    tx.commit().await?;
    let next_offset =
        (offset + (items.len() as i64) < total).then_some(offset + items.len() as i64);
    Ok(CveInventoryPairPage {
        items,
        total,
        next_offset,
        package_host_unions,
    })
}

#[derive(sqlx::FromRow)]
struct CvePackageStatsRow {
    package_name: String,
    cve_count: i64,
    critical_count: i64,
    high_count: i64,
    medium_count: i64,
    low_count: i64,
    environments_count: i64,
    total_affected_systems: i64,
    current_affected_systems: i64,
    scheduled_deployment_target_systems: i64,
    historical_inventory_systems: i64,
    fixable_count: i64,
    outstanding_count: i64,
    exploited_count: i64,
    max_cvss: Option<f32>,
    severity_score: i64,
}

/// Fetches a bounded CVE/package list from the caller's visible occurrences.
///
/// Filters are AND combined. Search matches the CVE ID, package name, or title.
/// Package and search filters match case-insensitive literal substrings.
/// The query applies [`CveReadScope`] before every count and status rollup.
///
/// # Errors
///
/// Returns a database error when the scoped list cannot be loaded.
pub async fn fetch_cve_list(
    pool: &PgPool,
    scope: &CveReadScope,
    filters: &CveFilters,
) -> Result<Vec<CveListItem>> {
    let limit = filters.limit.unwrap_or(500).min(1000);
    Ok(fetch_cve_rows(pool, scope, filters, None, limit).await?)
}

/// Fetches every filtered CVE/package row when the result fits the export bound.
///
/// This query applies the same bounded inventory authority, caller scope,
/// filters, and ordering as [`fetch_cve_list`]. It does not apply the list
/// pagination parameter. The query requests one extra row so an oversized
/// result is rejected instead of silently truncated.
///
/// # Errors
///
/// Returns [`CveExportError::TooManyRows`] when the filtered result exceeds
/// [`MAX_CVE_EXPORT_ROWS`]. Returns [`CveExportError::Database`] when PostgreSQL
/// cannot load the scoped rows.
pub async fn fetch_cves_for_export(
    pool: &PgPool,
    scope: &CveReadScope,
    filters: &CveFilters,
) -> std::result::Result<Vec<CveListItem>, CveExportError> {
    let rows = fetch_cve_rows(pool, scope, filters, None, MAX_CVE_EXPORT_ROWS + 1)
        .await
        .map_err(CveExportError::Database)?;
    if rows.len() > MAX_CVE_EXPORT_ROWS as usize {
        return Err(CveExportError::TooManyRows);
    }
    Ok(rows)
}

/// Fetches exactly the listed CVE/package pairs that the caller can read.
///
/// The rows use the same scoped inventory, columns, and severity order as
/// [`fetch_cves_for_export`] without view filters. A listed pair outside the
/// caller's scope, or with no retained inventory, yields no row.
///
/// # Errors
///
/// Returns [`CveExportError::TooManyRows`] when more than
/// [`MAX_CVE_EXPORT_ROWS`] pairs are listed. Returns
/// [`CveExportError::Database`] when PostgreSQL cannot load the rows.
pub async fn fetch_selected_cves_for_export(
    pool: &PgPool,
    scope: &CveReadScope,
    pairs: &[CveBatchPairIdentity],
) -> std::result::Result<Vec<CveListItem>, CveExportError> {
    if pairs.len() > MAX_CVE_EXPORT_ROWS as usize {
        return Err(CveExportError::TooManyRows);
    }
    fetch_cve_rows(
        pool,
        scope,
        &CveFilters::default(),
        Some(pairs),
        MAX_CVE_EXPORT_ROWS,
    )
    .await
    .map_err(CveExportError::Database)
}

/// Returns the sorted names of requested environments inside the read scope.
///
/// Export documents use these names to label their environment scope.
/// Requested IDs outside the caller's scope are omitted, so the label never
/// discloses an environment that the caller cannot read.
///
/// # Errors
///
/// Returns a database error when the names cannot be loaded.
pub async fn fetch_scoped_environment_names(
    pool: &PgPool,
    scope: &CveReadScope,
    requested: &[Uuid],
) -> std::result::Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT name FROM environments \
         WHERE id=ANY($2) AND ($1::uuid[] IS NULL OR id=ANY($1)) \
         ORDER BY name COLLATE \"C\"",
    )
    .bind(scope.environment_ids())
    .bind(requested)
    .fetch_all(pool)
    .await
}

async fn fetch_cve_rows(
    pool: &PgPool,
    scope: &CveReadScope,
    filters: &CveFilters,
    pairs: Option<&[CveBatchPairIdentity]>,
    limit: i64,
) -> std::result::Result<Vec<CveListItem>, sqlx::Error> {
    let severity_param = severity_filter_values(filters.severity.as_deref());
    let fix_status_param = status_filter_values(filters.fix_status.as_deref());
    let triage_status_param = status_filter_values(filters.triage_status.as_deref());
    let package_param = filters.package.as_deref().map(cve_substring_pattern);
    let search_param = filters.search.as_deref().map(cve_substring_pattern);
    let sort_param = filters.sort.as_deref().unwrap_or("severity");

    let sql = format!(
        "{}{}",
        scoped_list_cte("$9"),
        r#"
        SELECT
            cve_id,
            cvss_v3_score::real AS cvss_v3_score,
            UPPER(COALESCE(severity, 'UNKNOWN')) AS severity,
            COALESCE(title, '') AS title,
            cvss_vector,
            published_date,
            COALESCE(exploited, FALSE) AS exploited,
            package_name,
            installed_version,
            fixed_version,
            COALESCE(fix_status, 'open') AS fix_status,
            COALESCE(affected_count, 0)::bigint AS affected_count,
            exact_affected_count,
            legacy_affected_count,
            current_affected_count,
            scheduled_deployment_target_count,
            historical_inventory_count,
            affected_environments,
            first_seen,
            last_seen,
            COALESCE(age_days, 0)::int AS age_days,
            LOWER(COALESCE(triage_status, 'outstanding')) AS triage_status
        FROM inventory_list
        WHERE
            ($2::text[] IS NULL OR UPPER(severity) = ANY($2))
            AND (
                $3::text[] IS NULL
                OR ('available' = ANY($3) AND fix_status = 'fix_available')
                OR ('pending' = ANY($3) AND fix_status = 'open')
                OR ('exploited' = ANY($3) AND exploited = TRUE)
            )
            AND ($4::text[] IS NULL OR LOWER(triage_status) = ANY($4))
            AND ($5::text IS NULL OR package_name ILIKE $5 ESCAPE '\')
            AND (
                $6::text IS NULL
                OR cve_id ILIKE $6 ESCAPE '\'
                OR package_name ILIKE $6 ESCAPE '\'
                OR title ILIKE $6 ESCAPE '\'
            )
            AND (
                $10::text[] IS NULL
                OR (cve_id, package_name) IN (
                    SELECT pair.cve_id, pair.package_name
                    FROM unnest($10::text[], $11::text[]) AS pair(cve_id, package_name)
                )
            )
        ORDER BY
            CASE
                WHEN $7 = 'severity' THEN
                    CASE UPPER(severity)
                        WHEN 'CRITICAL' THEN 1
                        WHEN 'HIGH' THEN 2
                        WHEN 'MEDIUM' THEN 3
                        WHEN 'LOW' THEN 4
                        ELSE 5
                    END
                ELSE NULL
            END ASC NULLS LAST,
            CASE WHEN $7 = 'severity' THEN cvss_v3_score END DESC NULLS LAST,
            CASE WHEN $7 = 'cvss' THEN cvss_v3_score END DESC NULLS LAST,
            CASE WHEN $7 = 'age' THEN age_days END ASC NULLS LAST,
            CASE WHEN $7 = 'affected' THEN affected_count END DESC NULLS LAST,
            cve_id COLLATE "C" ASC,
            package_name COLLATE "C" ASC
        LIMIT $8
        "#
    );
    let rows = sqlx::query_as::<_, CveListItem>(&sql)
        .bind(scope.environment_ids())
        .bind(severity_param)
        .bind(fix_status_param)
        .bind(triage_status_param)
        .bind(package_param)
        .bind(search_param)
        .bind(sort_param)
        .bind(limit)
        .bind(filters.environment_id.as_deref())
        .bind(pairs.map(|p| p.iter().map(|x| x.cve_id.clone()).collect::<Vec<_>>()))
        .bind(pairs.map(|p| {
            p.iter()
                .map(|x| x.canonical_package_name.clone())
                .collect::<Vec<_>>()
        }))
        .fetch_all(pool)
        .await?;

    Ok(rows)
}

/// Fetches CVEs grouped by package from the caller's visible occurrences.
///
/// Package system totals count distinct systems after all active filters.
/// Package and search filters match case-insensitive literal substrings.
///
/// # Errors
///
/// Returns a database error when scoped package aggregation fails.
pub async fn fetch_cve_packages_grouped(
    pool: &PgPool,
    scope: &CveReadScope,
    filters: &CveFilters,
) -> Result<Vec<CvePackageGroup>> {
    let severity_param = severity_filter_values(filters.severity.as_deref());
    let fix_status_param = status_filter_values(filters.fix_status.as_deref());
    let triage_status_param = status_filter_values(filters.triage_status.as_deref());
    let package_param = filters.package.as_deref().map(cve_substring_pattern);
    let search_param = filters.search.as_deref().map(cve_substring_pattern);

    // 1) Aggregate package cards over the full filtered dataset (no list-row cap).
    let package_sql = format!(
        "{}{}",
        scoped_list_cte("$7"),
        r#", filtered AS (
            SELECT
                cve_id,
                package_name,
                UPPER(COALESCE(severity, 'UNKNOWN')) AS severity,
                COALESCE(affected_count, 0)::bigint AS affected_count,
                current_affected_count,
                scheduled_deployment_target_count,
                historical_inventory_count,
                COALESCE(fix_status, 'open') AS fix_status,
                LOWER(COALESCE(triage_status, 'outstanding')) AS triage_status,
                COALESCE(exploited, FALSE) AS exploited,
                cvss_v3_score::real AS cvss_v3_score,
                affected_environments
            FROM inventory_list
            WHERE
                ($2::text[] IS NULL OR UPPER(severity) = ANY($2))
                AND (
                    $3::text[] IS NULL
                    OR ('available' = ANY($3) AND fix_status = 'fix_available')
                    OR ('pending' = ANY($3) AND fix_status = 'open')
                    OR ('exploited' = ANY($3) AND exploited = TRUE)
                )
                AND ($4::text[] IS NULL OR LOWER(triage_status) = ANY($4))
                AND ($5::text IS NULL OR package_name ILIKE $5 ESCAPE '\')
                AND (
                    $6::text IS NULL
                    OR cve_id ILIKE $6 ESCAPE '\'
                    OR package_name ILIKE $6 ESCAPE '\'
                    OR title ILIKE $6 ESCAPE '\'
                )
                AND package_name IS NOT NULL
        ),
        package_counts AS (
            SELECT
                package_name,
                COUNT(*)::bigint as cve_count,
                COUNT(*) FILTER (WHERE severity = 'CRITICAL')::bigint as critical_count,
                COUNT(*) FILTER (WHERE severity = 'HIGH')::bigint as high_count,
                COUNT(*) FILTER (WHERE severity = 'MEDIUM')::bigint as medium_count,
                COUNT(*) FILTER (WHERE severity = 'LOW')::bigint as low_count,
                COUNT(*) FILTER (WHERE fix_status = 'fix_available')::bigint as fixable_count,
                COUNT(*) FILTER (WHERE triage_status = 'outstanding')::bigint as outstanding_count,
                COUNT(*) FILTER (WHERE exploited = TRUE)::bigint as exploited_count,
                MAX(cvss_v3_score)::real as max_cvss,
                SUM(
                    CASE severity
                        WHEN 'CRITICAL' THEN 1000
                        WHEN 'HIGH' THEN 100
                        WHEN 'MEDIUM' THEN 10
                        WHEN 'LOW' THEN 1
                        ELSE 0
                    END
                )::bigint as severity_score
            FROM filtered
            GROUP BY package_name
        ),
        package_occurrence_counts AS (
            SELECT
                f.package_name,
                COUNT(DISTINCT subject.environment_id) FILTER (
                  WHERE subject.inventory_section IN ('current','scheduled_deployment_target'))::bigint
                  as environments_count,
                COUNT(DISTINCT subject.system_id) FILTER (
                  WHERE subject.inventory_section IN ('current','scheduled_deployment_target'))::bigint
                  as total_affected_systems,
                COUNT(DISTINCT subject.system_id) FILTER (
                  WHERE subject.inventory_section='current')::bigint
                  as current_affected_systems,
                COUNT(DISTINCT subject.system_id) FILTER (
                  WHERE subject.inventory_section='scheduled_deployment_target')::bigint
                  as scheduled_deployment_target_systems,
                COUNT(DISTINCT subject.system_id) FILTER (
                  WHERE subject.inventory_section='historical')::bigint
                  as historical_inventory_systems
            FROM filtered f
            JOIN inventory_subjects subject
              ON subject.cve_id=f.cve_id
             AND subject.package_name=f.package_name
            GROUP BY f.package_name
        )
        SELECT
            pc.package_name,
            pc.cve_count,
            pc.critical_count,
            pc.high_count,
            pc.medium_count,
            pc.low_count,
            COALESCE(po.environments_count, 0)::bigint as environments_count,
            COALESCE(po.total_affected_systems, 0)::bigint as total_affected_systems,
            COALESCE(po.current_affected_systems, 0)::bigint as current_affected_systems,
            COALESCE(po.scheduled_deployment_target_systems, 0)::bigint
              as scheduled_deployment_target_systems,
            COALESCE(po.historical_inventory_systems, 0)::bigint
              as historical_inventory_systems,
            pc.fixable_count,
            pc.outstanding_count,
            pc.exploited_count,
            pc.max_cvss,
            pc.severity_score
        FROM package_counts pc
        LEFT JOIN package_occurrence_counts po ON po.package_name = pc.package_name
        ORDER BY pc.severity_score DESC, pc.max_cvss DESC NULLS LAST, pc.package_name ASC
        LIMIT 100
        "#
    );
    let package_stats = sqlx::query_as::<_, CvePackageStatsRow>(&package_sql)
        .bind(scope.environment_ids())
        .bind(severity_param.clone())
        .bind(fix_status_param.clone())
        .bind(triage_status_param.clone())
        .bind(package_param.clone())
        .bind(search_param.clone())
        .bind(filters.environment_id.as_deref())
        .fetch_all(pool)
        .await?;

    let selected_packages: Vec<String> = package_stats
        .iter()
        .map(|row| row.package_name.clone())
        .collect();

    // 2) Fetch nested rows in one query; cap nested rows per package via ROW_NUMBER.
    let nested_sql = format!(
        "{}{}",
        scoped_list_cte("$8"),
        r#", filtered AS (
            SELECT
                cve_id,
                cvss_v3_score::real AS cvss_v3_score,
                UPPER(COALESCE(severity, 'UNKNOWN')) AS severity,
                COALESCE(title, '') AS title,
                cvss_vector,
                published_date,
                COALESCE(exploited, FALSE) AS exploited,
                package_name,
                installed_version,
                fixed_version,
                COALESCE(fix_status, 'open') AS fix_status,
                COALESCE(affected_count, 0)::bigint AS affected_count,
                exact_affected_count,
                legacy_affected_count,
                current_affected_count,
                scheduled_deployment_target_count,
                historical_inventory_count,
                affected_environments,
                first_seen,
                last_seen,
                COALESCE(age_days, 0)::int AS age_days,
                LOWER(COALESCE(triage_status, 'outstanding')) AS triage_status
            FROM inventory_list
            WHERE
                ($2::text[] IS NULL OR UPPER(severity) = ANY($2))
                AND (
                    $3::text[] IS NULL
                    OR ('available' = ANY($3) AND fix_status = 'fix_available')
                    OR ('pending' = ANY($3) AND fix_status = 'open')
                    OR ('exploited' = ANY($3) AND exploited = TRUE)
                )
                AND ($4::text[] IS NULL OR LOWER(triage_status) = ANY($4))
                AND ($5::text IS NULL OR package_name ILIKE $5 ESCAPE '\')
                AND (
                    $6::text IS NULL
                    OR cve_id ILIKE $6 ESCAPE '\'
                    OR package_name ILIKE $6 ESCAPE '\'
                    OR title ILIKE $6 ESCAPE '\'
                )
                AND package_name = ANY($7::text[])
        ),
        ranked AS (
            SELECT
                *,
                ROW_NUMBER() OVER (
                    PARTITION BY package_name
                    ORDER BY
                        CASE severity
                            WHEN 'CRITICAL' THEN 1
                            WHEN 'HIGH' THEN 2
                            WHEN 'MEDIUM' THEN 3
                            WHEN 'LOW' THEN 4
                            ELSE 5
                        END,
                        cvss_v3_score DESC NULLS LAST,
                        cve_id COLLATE "C" ASC,
                        package_name COLLATE "C" ASC
                ) AS rn
            FROM filtered
        )
        SELECT
            cve_id,cvss_v3_score,severity,title,cvss_vector,published_date,
            exploited,package_name,installed_version,fixed_version,fix_status,
            affected_count,exact_affected_count,legacy_affected_count,
            current_affected_count,scheduled_deployment_target_count,
            historical_inventory_count,
            affected_environments,first_seen,last_seen,age_days,
            triage_status
        FROM ranked
        WHERE rn <= 100
        ORDER BY package_name ASC, rn ASC
        "#
    );
    let nested_rows = sqlx::query_as::<_, CveListItem>(&nested_sql)
        .bind(scope.environment_ids())
        .bind(severity_param)
        .bind(fix_status_param)
        .bind(triage_status_param)
        .bind(package_param)
        .bind(search_param)
        .bind(&selected_packages)
        .bind(filters.environment_id.as_deref())
        .fetch_all(pool)
        .await?;

    let mut nested_by_package: HashMap<String, Vec<CveListItem>> = HashMap::new();
    for row in nested_rows {
        let pkg_key = row.package_name.clone().unwrap_or_default();
        nested_by_package.entry(pkg_key).or_default().push(row);
    }

    let mut result = Vec::new();
    for row in package_stats {
        let cves = nested_by_package
            .remove(&row.package_name)
            .unwrap_or_default();

        result.push(CvePackageGroup {
            package_name: row.package_name,
            cve_count: row.cve_count,
            critical_count: row.critical_count,
            high_count: row.high_count,
            medium_count: row.medium_count,
            low_count: row.low_count,
            environments_count: row.environments_count,
            total_affected_systems: row.total_affected_systems,
            current_affected_systems: row.current_affected_systems,
            scheduled_deployment_target_systems: row.scheduled_deployment_target_systems,
            historical_inventory_systems: row.historical_inventory_systems,
            fixable_count: row.fixable_count,
            outstanding_count: row.outstanding_count,
            exploited_count: row.exploited_count,
            max_cvss: row.max_cvss,
            severity_score: row.severity_score,
            cves: Some(cves),
        });
    }

    Ok(result)
}

/// Fetches one deterministic visible package row for a CVE.
///
/// The legacy route does not identify a package. When more than one visible
/// package has the CVE, this query returns the first canonical package name.
///
/// # Errors
///
/// Returns `sqlx::Error::RowNotFound` when the CVE has no occurrence in the
/// caller's scope, or a database error when the scoped read fails.
pub async fn fetch_cve_detail(
    pool: &PgPool,
    scope: &CveReadScope,
    cve_id: &str,
) -> Result<CveDetail> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#"
        SELECT
            v.cve_id,v.cvss_v3_score::real AS cvss_v3_score,
            COALESCE(v.severity, 'UNKNOWN') AS severity,
            COALESCE(v.title, '') AS title,v.cvss_vector,c.cwe_id,
            v.published_date,c.modified_date,
            COALESCE(v.exploited, FALSE) AS exploited,v.package_name,
            v.installed_version,v.fixed_version,
            NULL::text AS detection_method,
            COALESCE(v.fix_status, 'open') AS fix_status
        FROM inventory_list v
        LEFT JOIN cves c ON c.id = v.cve_id
        WHERE v.cve_id = $2
        ORDER BY v.package_name ASC
        LIMIT 1
        "#
    );
    let detail = sqlx::query_as::<_, CveDetail>(&sql)
        .bind(scope.environment_ids())
        .bind(cve_id)
        .fetch_one(pool)
        .await?;

    Ok(detail)
}

/// Fetches detailed metadata for one visible CVE and package identity.
///
/// Unlike the compatibility CVE-only route, this query cannot select metadata
/// from a different package that shares the same CVE.
///
/// # Errors
///
/// Returns `sqlx::Error::RowNotFound` when the package occurrence is not visible,
/// or a database error when the scoped read fails.
pub async fn fetch_cve_package_detail(
    pool: &PgPool,
    scope: &CveReadScope,
    cve_id: &str,
    package_name: &str,
) -> Result<CveDetail> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#"
        SELECT
            v.cve_id,v.cvss_v3_score::real AS cvss_v3_score,
            COALESCE(v.severity, 'UNKNOWN') AS severity,
            COALESCE(v.title, '') AS title,v.cvss_vector,c.cwe_id,
            v.published_date,c.modified_date,
            COALESCE(v.exploited, FALSE) AS exploited,v.package_name,
            v.installed_version,v.fixed_version,
            NULL::text AS detection_method,
            COALESCE(v.fix_status, 'open') AS fix_status
        FROM inventory_list v
        LEFT JOIN cves c ON c.id = v.cve_id
        WHERE v.cve_id = $2 AND v.package_name = $3
        LIMIT 1
        "#
    );
    Ok(sqlx::query_as::<_, CveDetail>(&sql)
        .bind(scope.environment_ids())
        .bind(cve_id)
        .bind(package_name)
        .fetch_one(pool)
        .await?)
}

#[derive(sqlx::FromRow)]
struct FleetAffectedSystemRow {
    system_id: Uuid,
    hostname: String,
    environment_id: Option<Uuid>,
    environment: Option<String>,
    primary_ip_address: Option<String>,
    flake_name: Option<String>,
    flake_id: Option<i32>,
    commit_hash: Option<String>,
    deployment_policy: String,
    current_package_version: Option<String>,
    inventory_authority: String,
    inventory_section: String,
    bounded_system_count: i64,
}

/// Fetches detailed CVE metadata in the caller's transaction.
///
/// Fleet triage uses this form so response construction either succeeds before
/// commit or rolls back with the mutation.
///
/// # Errors
///
/// Returns an error when the CVE metadata row is unavailable or PostgreSQL
/// cannot execute the query.
pub(crate) async fn fetch_cve_detail_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    scope: &CveReadScope,
    cve_id: &str,
    package_name: &str,
) -> Result<CveDetail> {
    Ok(sqlx::query_as::<_, CveDetail>(
        r#"SELECT v.cve_id,
                  v.cvss_v3_score::real AS cvss_v3_score,
                  COALESCE(v.severity,'UNKNOWN') AS severity,
                  COALESCE(v.title,'') AS title,
                  v.cvss_vector,c.cwe_id,v.published_date,c.modified_date,
                  COALESCE(v.exploited,FALSE) AS exploited,
                  v.package_name,v.installed_version,v.fixed_version,
                  NULL::text AS detection_method,
                  COALESCE(v.fix_status,'open') AS fix_status
           FROM cve_list_for_environment_scope($1) v
           LEFT JOIN cves c ON c.id=v.cve_id
           WHERE v.cve_id=$2 AND v.package_name=$3
           LIMIT 1"#,
    )
    .bind(scope.environment_ids())
    .bind(cve_id)
    .bind(package_name)
    .fetch_one(&mut **tx)
    .await?)
}

/// Fetches distinct visible systems affected by a specific CVE.
///
/// # Errors
///
/// Returns a database error when the bounded inventory cannot be loaded.
pub async fn fetch_cve_affected_systems(
    pool: &PgPool,
    scope: &CveReadScope,
    cve_id: &str,
) -> Result<Vec<CveAffectedSystemDetail>> {
    fetch_cve_inventory_systems(pool, scope, cve_id, None).await
}

/// Fetches visible fleet inventory systems for one CVE and optional package.
///
/// Current and scheduled-target rows use exact immutable observations.
/// Historical rows come from the bounded compatibility inventory and are
/// display-only. This function does not provide mutation subjects.
///
/// # Errors
///
/// Returns a database error when the bounded inventory cannot be loaded.
pub async fn fetch_cve_inventory_systems(
    pool: &PgPool,
    scope: &CveReadScope,
    cve_id: &str,
    package_name: Option<&str>,
) -> Result<Vec<CveAffectedSystemDetail>> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#"
        -- Bound distinct systems before section expansion. A system can appear
        -- in both current and scheduled sections, and every accepted section
        -- row must remain in the complete response.
        , selected_systems AS (
          SELECT subject.system_id
          FROM inventory_subjects subject
          WHERE subject.cve_id=$2 AND ($3::text IS NULL OR subject.package_name=$3)
          GROUP BY subject.system_id
          ORDER BY subject.system_id
          LIMIT $4
        ), selected_subjects AS (
          SELECT DISTINCT ON (subject.system_id,subject.inventory_section) subject.*
          FROM inventory_subjects subject
          JOIN selected_systems selected ON selected.system_id=subject.system_id
          WHERE subject.cve_id=$2 AND ($3::text IS NULL OR subject.package_name=$3)
          ORDER BY subject.system_id,subject.inventory_section,
                   subject.package_name COLLATE "C",
                   subject.installed_version COLLATE "C"
        )
        SELECT
            subject.system_id,system.hostname,system.environment_id,
            environment.name AS environment,state.primary_ip_address,
            flake.name AS flake_name,flake.id AS flake_id,NULL::text AS commit_hash,
            system.deployment_policy,
            subject.installed_version AS current_package_version,
             CASE WHEN subject.inventory_section='historical'
                  THEN 'legacy' ELSE 'exact' END AS inventory_authority,
             subject.inventory_section,
             (SELECT count(*) FROM selected_systems)::bigint AS bounded_system_count
        FROM selected_subjects subject
        JOIN systems system ON system.id=subject.system_id
        LEFT JOIN environments environment ON environment.id=system.environment_id
        LEFT JOIN flakes flake ON flake.id=system.flake_id
        LEFT JOIN LATERAL (
          SELECT candidate.primary_ip_address FROM view_agent_current_system_states candidate
          WHERE candidate.hostname=system.hostname
          ORDER BY candidate.timestamp DESC,candidate.id DESC LIMIT 1
        ) state ON true
        ORDER BY environment.name NULLS LAST,system.hostname,system.id,
                 subject.inventory_section
        "#
    );
    let systems = sqlx::query_as::<_, FleetAffectedSystemRow>(&sql)
        .bind(scope.environment_ids())
        .bind(cve_id)
        .bind(package_name)
        .bind((MAX_FLEET_CVE_AFFECTED_SYSTEMS + 1) as i64)
        .fetch_all(pool)
        .await?;

    let distinct_system_count = systems
        .first()
        .map(|row| row.bounded_system_count)
        .unwrap_or_default();
    let systems = reject_inventory_overflow(systems, distinct_system_count)?;

    systems
        .into_iter()
        .map(|row| {
            let inventory_authority = match row.inventory_authority.as_str() {
                "exact" => SystemCveInventoryAuthority::Exact,
                "legacy" => SystemCveInventoryAuthority::Legacy,
                value => anyhow::bail!("unknown fleet CVE inventory authority {value}"),
            };
            let inventory_section = match row.inventory_section.as_str() {
                "current" => FleetCveInventorySection::Current,
                "scheduled_deployment_target" => {
                    FleetCveInventorySection::ScheduledDeploymentTarget
                }
                "historical" => FleetCveInventorySection::Historical,
                value => anyhow::bail!("unknown fleet CVE inventory section {value}"),
            };
            Ok(CveAffectedSystemDetail {
                system_id: row.system_id,
                hostname: row.hostname,
                environment_id: row.environment_id,
                environment: row.environment,
                primary_ip_address: row.primary_ip_address,
                flake_name: row.flake_name,
                flake_id: row.flake_id,
                commit_hash: row.commit_hash,
                deployment_policy: row.deployment_policy,
                current_package_version: row.current_package_version,
                inventory_authority,
                inventory_section,
            })
        })
        .collect()
}

/// Fetches visible justification history for a CVE.
///
/// Admin reads retain fleet-wide and historical rows. Scoped reads return only
/// per-system rows backed by a current visible occurrence; they exclude
/// fleet-wide rows because those rows can disclose hidden CVE presence.
///
/// # Errors
///
/// Returns a database error when visible history cannot be loaded.
pub async fn fetch_cve_justifications(
    pool: &PgPool,
    scope: &CveReadScope,
    cve_id: &str,
) -> Result<Vec<CveJustification>> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#"
        SELECT 
            scj.system_id,scj.cve_id,scj.category,scj.reason,scj.updated_by,
            scj.updated_at,scj.created_at,u.username AS updated_by_username
        FROM system_cve_justifications scj
        LEFT JOIN users u ON scj.updated_by = u.id
        WHERE scj.cve_id = $2
          AND (
            $1::uuid[] IS NULL
            OR (scj.system_id IS NOT NULL AND EXISTS (
              SELECT 1 FROM exact_subjects subject
              WHERE subject.system_id=scj.system_id
                AND subject.cve_id=scj.cve_id
                AND subject.environment_id=ANY($1)
            ))
          )
        ORDER BY scj.updated_at DESC
        "#,
    );
    let justifications = sqlx::query_as::<_, CveJustification>(&sql)
        .bind(scope.environment_ids())
        .bind(cve_id)
        .fetch_all(pool)
        .await?;

    Ok(justifications)
}

/// Insert or update a CVE justification.
///
/// Fleet-wide rows (system_id IS NULL) use a separate partial-unique-index
/// conflict target so PostgreSQL can upsert them correctly — NULL values are
/// not considered equal by normal UNIQUE constraints, so repeated fleet-wide
/// saves would otherwise insert duplicates.
///
/// Per-system rows (system_id IS NOT NULL) continue to use the composite
/// primary key (system_id, cve_id) as the conflict target.
pub async fn insert_cve_justification(pool: &PgPool, input: &CveJustificationInput) -> Result<()> {
    let mut tx = pool.begin().await?;
    // CONCURRENCY: The canonical-CVE lock precedes every system and finding
    // lock so fleet and per-system justification writes serialize with POA&M.
    let system_ids = if let Some(system_id) = input.system_id {
        vec![system_id]
    } else {
        sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT DISTINCT system_id FROM poam_cve_findings WHERE canonical_cve_id=$1 ORDER BY system_id",
        )
        .bind(&input.cve_id)
        .fetch_all(&mut *tx)
        .await?
    };
    // CONCURRENCY: Justification state changes verification semantics. Acquire
    // each system sentinel and its sorted policy/CVE keys before mutation.
    crate::services::composite_enforcement::lock_poam_cve_scope_for_systems_tx(
        &mut tx,
        &input.cve_id,
        &system_ids,
    )
    .await?;
    if input.system_id.is_none() {
        // Fleet-wide: conflict on the partial unique index WHERE system_id IS NULL
        sqlx::query(
            r#"
            INSERT INTO system_cve_justifications
                (system_id, cve_id, category, reason, updated_by, updated_at)
            VALUES (NULL, $1, $2, $3, $4, NOW())
            ON CONFLICT (cve_id)
            WHERE system_id IS NULL
            DO UPDATE SET
                category   = EXCLUDED.category,
                reason     = EXCLUDED.reason,
                updated_by = EXCLUDED.updated_by,
                updated_at = NOW()
            "#,
        )
        .bind(&input.cve_id)
        .bind(&input.category)
        .bind(&input.reason)
        .bind(input.updated_by)
        .execute(&mut *tx)
        .await?;
    } else {
        // Per-system: conflict on partial unique index (system_id, cve_id)
        // WHERE system_id IS NOT NULL.
        sqlx::query(
            r#"
            INSERT INTO system_cve_justifications
                (system_id, cve_id, category, reason, updated_by, updated_at)
            VALUES ($1, $2, $3, $4, $5, NOW())
            ON CONFLICT (system_id, cve_id)
            WHERE system_id IS NOT NULL
            DO UPDATE SET
                category   = EXCLUDED.category,
                reason     = EXCLUDED.reason,
                updated_by = EXCLUDED.updated_by,
                updated_at = NOW()
            "#,
        )
        .bind(input.system_id)
        .bind(&input.cve_id)
        .bind(&input.category)
        .bind(&input.reason)
        .bind(input.updated_by)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Revoke the fleet-wide justification for a CVE (DELETE WHERE system_id IS NULL).
///
/// Per-system justifications are left untouched.
/// Returns Ok(()) whether or not a row existed (idempotent).
pub async fn revoke_fleet_cve_justification(pool: &PgPool, cve_id: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    let system_ids = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT DISTINCT system_id FROM poam_cve_findings WHERE canonical_cve_id=$1 ORDER BY system_id",
    )
    .bind(cve_id)
    .fetch_all(&mut *tx)
    .await?;
    crate::services::composite_enforcement::lock_poam_cve_scope_for_systems_tx(
        &mut tx,
        cve_id,
        &system_ids,
    )
    .await?;
    sqlx::query(
        r#"
        DELETE FROM system_cve_justifications
        WHERE cve_id = $1
          AND system_id IS NULL
        "#,
    )
    .bind(cve_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(())
}

/// Fetches CVE inventory statistics in the caller's scope.
///
/// CVE totals count current, scheduled-target, and historical package rows.
/// Compatibility affected totals count the distinct union of current and
/// scheduled systems. Historical totals are explicit and never contribute to
/// compatibility affected totals.
/// `no_scan_systems` counts active registrations in every management mode
/// without scan evidence. Managed coverage retains current, scheduled and legacy
/// completed-build scan semantics. Nonmanaged coverage requires sealed schema-1
/// evidence for the exact registered flake/configuration. Neither historical
/// coverage measure establishes Current authority or selected-head coverage.
///
/// # Errors
///
/// Returns a database error when scoped occurrence aggregation fails.
pub async fn fetch_cve_fleet_stats(pool: &PgPool, scope: &CveReadScope) -> Result<CveFleetStats> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#", scoped_systems AS (
          SELECT system.id,system.environment_id,
                  EXISTS(SELECT 1 FROM inventory_subjects subject
                         WHERE subject.system_id=system.id
                           AND subject.inventory_section='current') AS has_current,
                  EXISTS(SELECT 1 FROM inventory_subjects subject
                         WHERE subject.system_id=system.id
                           AND subject.inventory_section='scheduled_deployment_target')
                   AS has_scheduled_target,
                  EXISTS(SELECT 1 FROM inventory_subjects subject
                         WHERE subject.system_id=system.id
                           AND subject.inventory_section='historical') AS has_historical,
                   EXISTS(SELECT 1 FROM exact_authority_systems exact
                          WHERE exact.system_id=system.id)
                   OR EXISTS(SELECT 1 FROM scheduled_authority_systems scheduled
                             WHERE scheduled.system_id=system.id)
                   OR EXISTS(
                    SELECT 1 FROM derivations derivation
                    JOIN cve_scans scan ON scan.derivation_id=derivation.id
                     AND scan.status='completed' AND scan.completed_at IS NOT NULL
                      AND ((system.management_mode<>'managed'
                            AND scan.evidence_schema_version=1) OR (
                          system.management_mode='managed' AND EXISTS (
                            SELECT 1 FROM derivation_statuses status
                            WHERE status.id=derivation.status_id
                              AND status.name=ANY(ARRAY['build-complete','complete'])
                          )))
                    JOIN commits commit ON commit.id=derivation.commit_id
                   WHERE derivation.derivation_name=CASE
                           WHEN system.management_mode='managed' THEN system.hostname
                           ELSE COALESCE(NULLIF(BTRIM(system.system_configuration_name),''),system.hostname)
                         END
                       AND (system.management_mode='managed'
                            OR commit.flake_id=system.flake_id)
                      AND derivation.derivation_type='nixos') AS has_scan
          FROM systems system WHERE system.is_active
            AND ($1::uuid[] IS NULL OR system.environment_id=ANY($1))
        )
        SELECT COUNT(*)::bigint AS total_cves,
          COUNT(*) FILTER (WHERE severity='CRITICAL')::bigint AS critical,
          COUNT(*) FILTER (WHERE severity='HIGH')::bigint AS high,
          COUNT(*) FILTER (WHERE severity='MEDIUM')::bigint AS medium,
          COUNT(*) FILTER (WHERE severity='LOW')::bigint AS low,
          COUNT(*) FILTER (WHERE exploited)::bigint AS exploited,
          COUNT(*) FILTER (WHERE fix_status='fix_available')::bigint AS fixable,
          (SELECT COUNT(DISTINCT environment_id) FROM scoped_systems
           WHERE has_current OR has_scheduled_target)::bigint
            AS environments_affected,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_current OR has_scheduled_target)::bigint
            AS systems_affected,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_current OR has_scheduled_target)::bigint
            AS exact_systems_affected,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_historical)::bigint
            AS legacy_systems_affected,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_current)::bigint
            AS current_systems_affected,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_scheduled_target)::bigint
            AS scheduled_deployment_target_systems,
          (SELECT COUNT(*) FROM scoped_systems WHERE has_historical)::bigint
            AS historical_inventory_systems,
          (SELECT COUNT(*) FROM scoped_systems WHERE NOT has_scan)::bigint
            AS no_scan_systems,
          COUNT(*) FILTER (WHERE triage_status='outstanding')::bigint AS outstanding,
          COUNT(*) FILTER (WHERE triage_status='accepted')::bigint AS accepted,
          COUNT(*) FILTER (WHERE triage_status='scheduled')::bigint AS scheduled
        FROM inventory_list
        "#
    );
    let stats = sqlx::query_as::<_, CveFleetStats>(&sql)
        .bind(scope.environment_ids())
        .fetch_optional(pool)
        .await?;

    Ok(stats.unwrap_or_else(default_cve_fleet_stats))
}

/// Fetches distinct package names visible in the caller's scope.
///
/// # Errors
///
/// Returns a database error when the scoped package list cannot be loaded.
pub async fn fetch_package_names(pool: &PgPool, scope: &CveReadScope) -> Result<Vec<String>> {
    let sql = format!(
        "{FLEET_INVENTORY_LIST_CTE}{}",
        r#"
        SELECT DISTINCT package_name as "package_name!"
        FROM inventory_list
        WHERE package_name IS NOT NULL
        ORDER BY package_name
        LIMIT 500
        "#
    );
    let packages = sqlx::query_scalar::<_, String>(&sql)
        .bind(scope.environment_ids())
        .fetch_all(pool)
        .await?;

    Ok(packages)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use ed25519_dalek::SigningKey;
    use std::time::{Duration, Instant};

    use crate::models::public_key::PublicKey;
    use crate::models::systems::System;
    use crate::queries::commits::{get_commit_by_hash, insert_commit_with_metadata};
    use crate::queries::derivations::insert_derivation;
    use crate::queries::flakes::insert_flake;
    use crate::queries::systems::insert_system;

    use super::*;

    #[tokio::test]
    #[ignore = "requires an explicitly selected PostgreSQL connection; reads VALUES only"]
    async fn current_header_metadata_distinguishes_cves_findings_and_unknown() {
        let pool = PgPool::connect(
            &std::env::var("DATABASE_URL").expect("explicit test connection required"),
        )
        .await
        .expect("read-only test connection should open");
        // Read authored rows only. No schema, migration, fixture, or product row
        // is created. A shared CVE across packages must remain one header CVE.
        let cte = r#"WITH inventory(cve_id,canonical_package_name,package_name,installed_version,severity,status) AS (
            VALUES ('CVE-2099-1','a','a','1','critical','open'),
                   ('CVE-2099-1','b','b','1','critical','open'),
                   ('CVE-2099-2','c','c','1','high','open'),
                   ('CVE-2099-3','d','d','1','unknown','open')
         )"#;
        let sql = inventory_metadata_sql(cte);
        for (filter, expected) in [
            (vec![], (4, 3, 1, 1, 2, 1)),
            (vec!["critical".to_string()], (2, 1, 1, 0, 2, 0)),
        ] {
            let row = sqlx::query_as::<_, SystemCveInventoryMetadataRow>(&sql)
                .bind(Uuid::from_u128(1))
                .bind(Uuid::from_u128(2))
                .bind(None::<String>)
                .bind(filter)
                .bind(Vec::<String>::new())
                .bind(None::<String>)
                .bind("exact")
                .fetch_one(&pool)
                .await
                .expect("metadata query should execute");
            assert_eq!(
                (
                    row.total_findings,
                    row.total_cves,
                    row.cve_critical,
                    row.cve_high,
                    row.critical,
                    row.unknown
                ),
                expected
            );
        }
        pool.close().await;
    }

    #[test]
    fn projection_page_bounds_and_scope_intersection() {
        let mut params = CveInventoryProjectionParams {
            group_by: "environment".into(),
            environment_id: None,
            severity: None,
            fix_status: None,
            triage_status: None,
            package: None,
            search: None,
            sort: None,
            offset: None,
            limit: None,
            group_id: None,
        };
        assert_eq!(projection_page(&params).unwrap(), (0, 100));
        params.limit = Some(201);
        assert!(projection_page(&params).is_err());
        params.limit = Some(200);
        params.offset = Some(-1);
        assert!(projection_page(&params).is_err());
        params.offset = Some(201);
        assert_eq!(projection_page(&params).unwrap(), (201, 200));
        let sql = projection_cte();
        assert!(sql.contains("INTERSECT SELECT unnest($2::uuid[])"));
        assert!(!sql.contains("environment_id=ANY($1)"));
        let list_sql = scoped_list_cte("$9");
        assert!(list_sql.contains("INTERSECT SELECT unnest($9::uuid[])"));
        assert!(!list_sql.contains("environment_id=ANY($1)"));
    }

    #[test]
    fn fleet_inventory_bound_counts_distinct_systems_not_section_rows() {
        let section_rows = vec![(); MAX_FLEET_CVE_AFFECTED_SYSTEMS * 2];
        assert_eq!(
            reject_inventory_overflow(section_rows, MAX_FLEET_CVE_AFFECTED_SYSTEMS as i64)
                .expect("overlapping section rows remain within the system bound")
                .len(),
            MAX_FLEET_CVE_AFFECTED_SYSTEMS * 2
        );
        assert!(is_cve_inventory_overflow(
            &reject_inventory_overflow(Vec::<()>::new(), MAX_FLEET_CVE_AFFECTED_SYSTEMS as i64 + 1)
                .expect_err("the distinct-system overflow probe must remain hard bounded")
        ));
    }

    async fn inventory_test_system(pool: &PgPool, suffix: &str) -> (System, i32) {
        let repo_url = format!("https://example.test/cve-inventory-{suffix}.git");
        let flake = insert_flake(
            pool,
            &format!("cve-inventory-{suffix}"),
            &repo_url,
            "main",
            "cf_systems_only",
        )
        .await
        .expect("inventory flake should persist");
        let hash = format!("{:0>40}", &suffix[..suffix.len().min(32)]);
        insert_commit_with_metadata(
            pool,
            &hash,
            &repo_url,
            Utc::now(),
            Some("test"),
            Some("test"),
        )
        .await
        .expect("inventory commit should persist");
        let commit = get_commit_by_hash(pool, &hash)
            .await
            .expect("inventory commit should load");
        let key = SigningKey::from_bytes(&[43; 32]);
        let system = insert_system(
            pool,
            &System {
                id: Uuid::new_v4(),
                hostname: format!("inventory-{suffix}"),
                environment_id: None,
                is_active: true,
                management_mode: crate::models::systems::ManagementMode::Managed,
                agent_enrolled_at: None,
                public_key: Some(PublicKey::from_verifying_key(key.verifying_key())),
                parent_host_id: None,
                flake_id: Some(flake.id),
                derivation: String::new(),
                system_configuration_name: Some(format!("inventory-{suffix}")),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                desired_target: None,
                deployment_policy: "manual".into(),
            },
        )
        .await
        .expect("inventory system should persist");
        (system, commit.id)
    }

    async fn completed_legacy_scan(pool: &PgPool, system: &System, commit_id: i32) -> Uuid {
        let derivation_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,store_path)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                 now(),$4)
               RETURNING id"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{}-legacy.drv", system.hostname))
        .bind(commit_id)
        .bind(format!("/nix/store/{}-legacy", system.hostname))
        .fetch_one(pool)
        .await
        .expect("legacy derivation should persist");
        sqlx::query_scalar(
            r#"INSERT INTO cve_scans(
                 derivation_id,scanner_name,scanner_version,status,completed_at)
               VALUES($1,'legacy-scanner','0.9','completed',now()) RETURNING id"#,
        )
        .bind(derivation_id)
        .fetch_one(pool)
        .await
        .expect("legacy scan should persist")
    }

    async fn add_legacy_finding(pool: &PgPool, scan_id: Uuid, commit_id: i32, suffix: &str) {
        sqlx::query(
            r#"INSERT INTO cves(id,cvss_v3_score,description,published_date)
               VALUES('CVE-2099-4400',8.7,'legacy inventory finding','2099-01-01')"#,
        )
        .execute(pool)
        .await
        .expect("legacy CVE should persist");
        let package_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,pname,version)
               VALUES('legacy-package',$1,'package',$2,
                 (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                 now(),'legacy-package','1.0') RETURNING id"#,
        )
        .bind(format!("/nix/store/{suffix}-legacy-package.drv"))
        .bind(commit_id)
        .fetch_one(pool)
        .await
        .expect("legacy package derivation should persist");
        sqlx::query("INSERT INTO scan_packages(scan_id,derivation_id) VALUES($1,$2)")
            .bind(scan_id)
            .bind(package_id)
            .execute(pool)
            .await
            .expect("legacy scan package should persist");
        sqlx::query(
            r#"INSERT INTO package_vulnerabilities(
                 derivation_id,cve_id,is_whitelisted,fixed_version,detection_method)
               VALUES($1,'CVE-2099-4400',false,'1.1','legacy-scanner')"#,
        )
        .bind(package_id)
        .execute(pool)
        .await
        .expect("legacy package vulnerability should persist");
    }

    /// TASK-534.10.1 (review P0.2): the inventory transaction rechecks an
    /// `api` token grant against the system's environment in its own
    /// snapshot. A move, a lost membership or a deactivated environment after
    /// admission denies the read, and an Admin owner gains nothing outside
    /// the grant.
    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn authorized_system_inventory_rechecks_the_token_grant(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, _) = inventory_test_system(&pool, &suffix).await;
        let system_id = system.id;
        let admin = inventory_test_user(&pool, "admin", true).await;
        let operator = inventory_test_user(&pool, "operator", true).await;
        let mut environments = Vec::new();
        for label in ["granted", "other"] {
            let id: Uuid =
                sqlx::query_scalar("INSERT INTO environments(name) VALUES($1) RETURNING id")
                    .bind(format!("grant-{label}-{suffix}"))
                    .fetch_one(&pool)
                    .await
                    .expect("grant environment should persist");
            sqlx::query(
                "INSERT INTO user_environment_memberships(user_id,environment_id) VALUES($1,$2)",
            )
            .bind(operator)
            .bind(id)
            .execute(&pool)
            .await
            .expect("operator membership should persist");
            environments.push(id);
        }
        let (granted, other) = (environments[0], environments[1]);
        let grant: BTreeSet<Uuid> = [granted].into();
        let move_to = |environment: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query("UPDATE systems SET environment_id=$2 WHERE id=$1")
                    .bind(system_id)
                    .bind(environment)
                    .execute(&pool)
                    .await
                    .expect("system move should persist");
            }
        };
        let read = |user: Uuid, token_grant: Option<BTreeSet<Uuid>>| {
            let pool = pool.clone();
            async move {
                let mut transaction = pool.begin().await.expect("transaction should begin");
                let visible = fetch_authorized_system_cve_inventory_tx(
                    &mut transaction,
                    system_id,
                    user,
                    token_grant.as_ref(),
                    &SystemCveInventoryPageRequest::default(),
                )
                .await
                .expect("inventory read should not fail")
                .is_some();
                transaction
                    .rollback()
                    .await
                    .expect("transaction should roll back");
                visible
            }
        };

        move_to(granted).await;
        assert!(read(admin, Some(grant.clone())).await);
        assert!(read(operator, Some(grant.clone())).await);

        // The system moved out of the grant after admission.
        move_to(other).await;
        assert!(!read(admin, Some(grant.clone())).await);
        assert!(!read(operator, Some(grant.clone())).await);
        assert!(read(admin, None).await, "the Admin session is unchanged");

        // The owner lost the membership; the grant alone grants nothing.
        move_to(granted).await;
        sqlx::query("DELETE FROM user_environment_memberships WHERE user_id=$1")
            .bind(operator)
            .execute(&pool)
            .await
            .expect("membership removal should persist");
        assert!(!read(operator, Some(grant.clone())).await);

        // A deactivated granted environment grants nothing, even to an Admin
        // owner.
        sqlx::query("UPDATE environments SET is_active=false WHERE id=$1")
            .bind(granted)
            .execute(&pool)
            .await
            .expect("environment deactivation should persist");
        assert!(!read(admin, Some(grant.clone())).await);

        // Every role of the owner removed after admission.
        sqlx::query("UPDATE environments SET is_active=true WHERE id=$1")
            .bind(granted)
            .execute(&pool)
            .await
            .expect("environment reactivation should persist");
        assert!(read(admin, Some(grant.clone())).await);
        sqlx::query("DELETE FROM user_role_assignments WHERE user_id=$1")
            .bind(admin)
            .execute(&pool)
            .await
            .expect("role removal should persist");
        assert!(!read(admin, Some(grant)).await);
    }

    async fn inventory_test_user(pool: &PgPool, role: &str, active: bool) -> Uuid {
        let user_id = Uuid::new_v4();
        sqlx::query(
            r#"INSERT INTO users(
                 id,username,first_name,last_name,email,user_type,is_active)
               VALUES($1,$2,'Inventory','Tester',$3,'human',$4)"#,
        )
        .bind(user_id)
        .bind(format!("inv-{role}-{}", user_id.simple()))
        .bind(format!("inventory-{user_id}@example.test"))
        .bind(active)
        .execute(pool)
        .await
        .expect("inventory test user should persist");
        sqlx::query("INSERT INTO user_role_assignments(user_id,role) VALUES($1,$2::auth_role)")
            .bind(user_id)
            .bind(role)
            .execute(pool)
            .await
            .expect("inventory test role should persist");
        user_id
    }

    async fn attempt_test_derivation(
        pool: &PgPool,
        system: &System,
        commit_id: i32,
        suffix: &str,
    ) -> i32 {
        sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,store_path)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                 now(),$4) RETURNING id"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-attempt.drv"))
        .bind(commit_id)
        .bind(format!("/nix/store/{suffix}-attempt"))
        .fetch_one(pool)
        .await
        .expect("attempt test derivation should persist")
    }

    async fn attempt_test_scan(
        pool: &PgPool,
        derivation_id: i32,
        scan_id: Uuid,
        status: &str,
        created_at: &str,
        completed_at: Option<&str>,
    ) {
        sqlx::query(
            r#"INSERT INTO cve_scans(
                 id,derivation_id,scanner_name,status,created_at,evidence_schema_version)
               VALUES($1,$2,'sc1-attempt',$3,$4::timestamptz,0)"#,
        )
        .bind(scan_id)
        .bind(derivation_id)
        .bind(if completed_at.is_some() {
            "in_progress"
        } else {
            status
        })
        .bind(created_at)
        .execute(pool)
        .await
        .expect("attempt test scan should persist");
        if let Some(completed_at) = completed_at {
            sqlx::query(
                "UPDATE cve_scans SET status='completed',completed_at=$2::timestamptz,evidence_schema_version=1 WHERE id=$1",
            )
            .bind(scan_id)
            .bind(completed_at)
            .execute(pool)
            .await
            .expect("completed attempt should atomically seal its evidence");
        }
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn newest_attempt_keeps_completed_evidence_after_failed_queued_and_scanning(
        pool: PgPool,
    ) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let derivation_id = attempt_test_derivation(&pool, &system, commit_id, &suffix).await;
        sqlx::query(
            r#"INSERT INTO system_states(hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,7,true,now())"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-attempt"))
        .execute(&pool)
        .await
        .expect("running attempt test report should persist");

        let source_id = Uuid::new_v4();
        attempt_test_scan(
            &pool,
            derivation_id,
            source_id,
            "completed",
            "2026-09-23T10:00:00Z",
            Some("2026-09-23T10:01:00Z"),
        )
        .await;
        for (status, created_at) in [
            ("failed", "2026-09-23T10:02:00Z"),
            ("pending", "2026-09-23T10:03:00Z"),
            ("in_progress", "2026-09-23T10:04:00Z"),
        ] {
            let attempt_id = Uuid::new_v4();
            attempt_test_scan(&pool, derivation_id, attempt_id, status, created_at, None).await;
            let inventory = fetch_system_cve_inventory(&pool, system.id)
                .await
                .expect("the completed source and newest attempt should coexist");
            assert_eq!(
                inventory.source.as_ref().map(|source| source.scan_id),
                Some(source_id)
            );
            assert_eq!(
                inventory.attempt.as_ref().map(|attempt| attempt.scan_id),
                Some(attempt_id)
            );
            assert_eq!(
                inventory
                    .attempt
                    .as_ref()
                    .map(|attempt| attempt.status.as_str()),
                Some(status)
            );
            assert_eq!(
                inventory
                    .attempt
                    .as_ref()
                    .map(|attempt| attempt.derivation_id),
                Some(derivation_id)
            );
            assert_eq!(
                inventory.metadata.total_findings, 0,
                "a completed clean source remains clean"
            );
            assert_eq!(
                inventory.authority,
                SystemCveInventoryAuthority::MappedRunning
            );
            assert!(inventory.read_only);
            if status == "pending" {
                sqlx::query("UPDATE cve_scans SET status='failed' WHERE id=$1")
                    .bind(attempt_id)
                    .execute(&pool)
                    .await
                    .expect("prior queued attempt must become terminal before a new active scan");
            }
        }
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn newest_attempt_without_source_is_target_bound_and_orders_timestamp_then_id(
        pool: PgPool,
    ) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let a_id = attempt_test_derivation(&pool, &system, commit_id, &format!("{suffix}-a")).await;
        let b_commit_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO commits(
                 flake_id,git_commit_hash,commit_timestamp,message,author,
                 evaluation_status,evaluation_completed_at)
               SELECT flake_id,$1,now(),'attempt B','test','complete',now()
               FROM commits WHERE id=$2 RETURNING id"#,
        )
        .bind(format!("{suffix:b<40}"))
        .bind(commit_id)
        .fetch_one(&pool)
        .await
        .expect("second exact target commit should persist");
        let b_id =
            attempt_test_derivation(&pool, &system, b_commit_id, &format!("{suffix}-b")).await;
        let source_id = Uuid::from_u128(0x80);
        attempt_test_scan(
            &pool,
            a_id,
            source_id,
            "completed",
            "2026-09-23T10:00:00Z",
            Some("2026-09-23T10:01:00Z"),
        )
        .await;
        let a_selection = SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
            target: Some("exact_derivation".to_string()),
            target_id: Some(a_id.to_string()),
            ..Default::default()
        })
        .expect("A selection should parse");
        let b_selection = SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
            target: Some("exact_derivation".to_string()),
            target_id: Some(b_id.to_string()),
            ..Default::default()
        })
        .expect("B selection should parse");
        for (status, created_at) in [
            ("failed", "2026-09-23T10:05:00Z"),
            ("in_progress", "2026-09-23T10:06:00Z"),
        ] {
            let attempt_id = Uuid::new_v4();
            attempt_test_scan(&pool, b_id, attempt_id, status, created_at, None).await;
            let b = fetch_system_cve_inventory_page(&pool, system.id, &b_selection)
                .await
                .expect("B must remain readable without a completed source");
            assert!(b.source.is_none());
            assert_eq!(
                b.attempt.as_ref().map(|attempt| attempt.scan_id),
                Some(attempt_id)
            );
            assert_eq!(
                b.attempt.as_ref().map(|attempt| attempt.status.as_str()),
                Some(status)
            );
            let a = fetch_system_cve_inventory_page(&pool, system.id, &a_selection)
                .await
                .expect("B's newer attempt must not affect A");
            assert_eq!(
                a.source.as_ref().map(|source| source.scan_id),
                Some(source_id)
            );
            assert_eq!(
                a.attempt.as_ref().map(|attempt| attempt.scan_id),
                Some(source_id)
            );
        }

        let earlier_id = Uuid::from_u128(0x91);
        let later_id = Uuid::from_u128(0x92);
        attempt_test_scan(
            &pool,
            a_id,
            later_id,
            "failed",
            "2026-09-23T10:10:00Z",
            None,
        )
        .await;
        attempt_test_scan(
            &pool,
            a_id,
            earlier_id,
            "pending",
            "2026-09-23T10:10:00Z",
            None,
        )
        .await;
        let a = fetch_system_cve_inventory_page(&pool, system.id, &a_selection)
            .await
            .expect("tie-breaking must be independent of insertion order");
        assert_eq!(
            a.source.as_ref().map(|source| source.scan_id),
            Some(source_id)
        );
        assert_eq!(
            a.attempt.as_ref().map(|attempt| attempt.scan_id),
            Some(later_id)
        );
        assert_eq!(
            a.attempt.as_ref().map(|attempt| attempt.status.as_str()),
            Some("failed")
        );
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn retained_observation_loses_current_authority_but_keeps_exact_scan(pool: PgPool) {
        use axum::{
            body::Bytes,
            extract::State,
            http::{HeaderMap, StatusCode},
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use ed25519_dalek::Signer;

        async fn report(
            state: &crate::handlers::agent_request::CFState,
            key: &ed25519_dalek::SigningKey,
            payload: &crate::models::system_states::SystemState,
        ) -> axum::response::Response {
            let body = Bytes::from(serde_json::to_vec(payload).unwrap());
            let mut headers = HeaderMap::new();
            headers.insert("x-key-id", payload.hostname.parse().unwrap());
            headers.insert(
                "x-signature",
                STANDARD.encode(key.sign(&body).to_bytes()).parse().unwrap(),
            );
            crate::handlers::agent::heartbeat::log(
                State(state.clone()),
                State(state.pool.clone()),
                None,
                headers,
                body,
            )
            .await
        }

        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let (mut key, verifying) = crate::test_utils::crypto::generate_keypair();
        sqlx::query("UPDATE systems SET public_key=$2 WHERE id=$1")
            .bind(system.id)
            .bind(STANDARD.encode(verifying.to_bytes()))
            .execute(&pool)
            .await
            .unwrap();
        let state = crate::handlers::agent_request::CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            std::sync::Arc::new(crate::queue::QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let path = format!("/nix/store/{suffix}-retained");
        let derivation_id: i32 = sqlx::query_scalar(
            "INSERT INTO derivations(derivation_name,derivation_type,commit_id,status_id,store_path) VALUES($1,'nixos',$2,(SELECT id FROM derivation_statuses WHERE name='build-complete'),$3) RETURNING id",
        )
        .bind(&system.hostname)
        .bind(commit_id)
        .bind(&path)
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut payload = crate::test_utils::builders::SystemStateBuilder::new()
            .hostname(&system.hostname)
            .store_path(&path)
            .build();
        payload.generation = Some(1);
        payload.generation_matches_current_store_path = Some(true);
        payload.change_reason = "heartbeat".into();
        assert_eq!(
            report(&state, &key, &payload).await.status(),
            StatusCode::OK
        );
        let scan_id: Uuid = sqlx::query_scalar("INSERT INTO cve_scans(derivation_id,scanner_name,status) VALUES($1,'vulnix','in_progress') RETURNING id")
            .bind(derivation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE cve_scans SET status='completed',completed_at=now(),evidence_schema_version=1 WHERE id=$1")
            .bind(scan_id)
            .execute(&pool)
            .await
            .unwrap();
        let managed = fetch_system_cve_inventory(&pool, system.id).await.unwrap();
        assert_eq!(
            managed.current_state,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
        );
        assert!(!managed.read_only);
        let authority: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM view_current_cve_authority WHERE system_id=$1",
        )
        .bind(system.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(authority, 1);

        // Existing installations and ordinary key rotation retain legacy Current.
        let (rotated, verifying) = crate::test_utils::crypto::generate_keypair();
        sqlx::query(
            "UPDATE systems SET public_key=$2,agent_enrolled_at=clock_timestamp() WHERE id=$1",
        )
        .bind(system.id)
        .bind(STANDARD.encode(verifying.to_bytes()))
        .execute(&pool)
        .await
        .unwrap();
        key = rotated;
        let epoch: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT agent_enrolled_at FROM systems WHERE id=$1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            epoch.is_none(),
            "client input cannot reset legacy enrollment"
        );
        assert!(
            fetch_system_cve_inventory(&pool, system.id)
                .await
                .unwrap()
                .running_target
                .is_some()
        );

        for mode in ["external", "reference"] {
            sqlx::query("UPDATE systems SET management_mode=$2,public_key=NULL WHERE id=$1")
                .bind(system.id)
                .bind(mode)
                .execute(&pool)
                .await
                .unwrap();
            let current = fetch_system_cve_inventory(&pool, system.id).await.unwrap();
            assert!(current.read_only);
            assert!(current.running_target.is_none());
            assert!(current.source.is_none());
            let authority: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM view_current_cve_authority WHERE system_id=$1",
            )
            .bind(system.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(authority, 0, "{mode} cannot authorize POA&M via Current");
            let historical = fetch_system_cve_inventory_page(
                &pool,
                system.id,
                &SystemCveInventoryPageRequest {
                    selection: SystemCveInventorySelection::ExactDerivation { derivation_id },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(historical.read_only);
            assert_eq!(
                historical.source.as_ref().map(|source| source.scan_id),
                Some(scan_id)
            );

            // Re-enrollment must not turn retained history back into Current.
            let (fresh_key, verifying) = crate::test_utils::crypto::generate_keypair();
            sqlx::query("UPDATE systems SET management_mode='managed',public_key=$2 WHERE id=$1")
                .bind(system.id)
                .bind(STANDARD.encode(verifying.to_bytes()))
                .execute(&pool)
                .await
                .unwrap();
            let pending = fetch_system_cve_inventory(&pool, system.id).await.unwrap();
            assert!(
                pending.running_target.is_none(),
                "{mode} re-enrollment needs a new report"
            );
            assert!(pending.source.is_none());
            let authority: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM view_current_cve_authority WHERE system_id=$1",
            )
            .bind(system.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(authority, 0);
            let runtime: (Option<String>, Option<String>) = sqlx::query_as(
                "SELECT current_store_path,primary_ip_address FROM view_system_detail WHERE id=$1",
            )
            .bind(system.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(runtime, (None, None));
            let historical = fetch_system_cve_inventory_page(
                &pool,
                system.id,
                &SystemCveInventoryPageRequest {
                    selection: SystemCveInventorySelection::ExactDerivation { derivation_id },
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(
                historical.source.as_ref().map(|source| source.scan_id),
                Some(scan_id)
            );

            assert_eq!(
                report(&state, &key, &payload).await.status(),
                StatusCode::UNAUTHORIZED
            );
            let before: i64 =
                sqlx::query_scalar("SELECT count(*) FROM system_states WHERE hostname=$1")
                    .bind(&system.hostname)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let response = report(&state, &fresh_key, &payload).await;
            assert_eq!(response.status(), StatusCode::OK);
            let response: crate::handlers::agent::heartbeat::LogResponse = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert!(
                response.desired_target.is_none(),
                "conversion must not deploy"
            );
            let after: i64 =
                sqlx::query_scalar("SELECT count(*) FROM system_states WHERE hostname=$1")
                    .bind(&system.hostname)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                after,
                before + 1,
                "identical runtime requires a fresh full state"
            );
            let current = fetch_system_cve_inventory(&pool, system.id).await.unwrap();
            assert_eq!(
                current.current_state,
                Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
            );
            let authority: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM view_current_cve_authority WHERE system_id=$1",
            )
            .bind(system.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(authority, 1);
            let epoch: Option<DateTime<Utc>> =
                sqlx::query_scalar("SELECT agent_enrolled_at FROM systems WHERE id=$1")
                    .bind(system.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(epoch.is_some());
            sqlx::query("UPDATE systems SET public_key=$2,agent_enrolled_at=NULL WHERE id=$1")
                .bind(system.id)
                .bind(STANDARD.encode(verifying.to_bytes()))
                .execute(&pool)
                .await
                .unwrap();
            let unchanged: Option<DateTime<Utc>> =
                sqlx::query_scalar("SELECT agent_enrolled_at FROM systems WHERE id=$1")
                    .bind(system.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                unchanged, epoch,
                "metadata and key writes cannot erase the boundary"
            );
            assert_eq!(
                report(&state, &fresh_key, &payload).await.status(),
                StatusCode::OK
            );
            let deduped: i64 =
                sqlx::query_scalar("SELECT count(*) FROM system_states WHERE hostname=$1")
                    .bind(&system.hostname)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                deduped, after,
                "normal heartbeat dedup resumes after enrollment"
            );
            key = fresh_key;
        }
        let retained: i64 =
            sqlx::query_scalar("SELECT count(*) FROM system_states WHERE hostname=$1")
                .bind(&system.hostname)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            retained, 3,
            "one legacy report and two enrollment reports remain history"
        );
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn current_read_maps_latest_report_to_actionable_scoped_scan_without_artifact(
        pool: PgPool,
    ) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let store_path = format!("/nix/store/{suffix}-running");
        let derivation_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,store_path)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                 now(),$4) RETURNING id"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-running.drv"))
        .bind(commit_id)
        .bind(&store_path)
        .fetch_one(&pool)
        .await
        .expect("running derivation should persist");

        let missing_report = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("missing state should resolve");
        assert_eq!(
            missing_report.current_state,
            Some(SystemCveCurrentAuthorityState::NoRunningReport)
        );
        sqlx::query(
            r#"INSERT INTO system_states(hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,4,true,now())"#,
        )
        .bind(&system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("reported local activation should persist");
        let before_scan = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("known but unscanned target should resolve");
        assert_eq!(
            before_scan.current_state,
            Some(SystemCveCurrentAuthorityState::NoCurrentScan)
        );
        assert_eq!(
            before_scan
                .running_target
                .as_ref()
                .map(|target| target.derivation_id),
            Some(derivation_id)
        );
        assert!(before_scan.source.is_none());
        assert!(before_scan.read_only);

        let scan_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO cve_scans(derivation_id,scanner_name,status)
               VALUES($1,'sc1-local','in_progress') RETURNING id"#,
        )
        .bind(derivation_id)
        .fetch_one(&pool)
        .await
        .expect("scan should persist");
        sqlx::query(
            "UPDATE cve_scans SET status='completed', completed_at=now(), evidence_schema_version=1 WHERE id=$1",
        )
        .bind(scan_id)
        .execute(&pool)
        .await
        .expect("schema-1 scan should complete");
        let mapped = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("mapped scan should remain readable");
        assert_eq!(mapped.authority, SystemCveInventoryAuthority::Exact);
        assert_eq!(
            mapped.current_state,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
        );
        assert_eq!(mapped.exact_authority_failure, None);
        assert_eq!(
            mapped.source.as_ref().map(|source| source.scan_id),
            Some(scan_id)
        );
        assert_eq!(
            mapped
                .running_target
                .as_ref()
                .map(|target| target.derivation_id),
            Some(derivation_id)
        );
        assert!(!mapped.read_only);
        assert!(
            mapped.rows.is_empty(),
            "a completed empty source is not an absent source"
        );

        let populated_scan_id: Uuid = sqlx::query_scalar(
            "INSERT INTO cve_scans(derivation_id,scanner_name,status) VALUES($1,'sc1-local','in_progress') RETURNING id",
        )
        .bind(derivation_id)
        .fetch_one(&pool)
        .await
        .expect("new mutable scan should persist");
        for number in [1, 2] {
            let cve_id = format!("CVE-2099-{number:04}");
            sqlx::query(
                "INSERT INTO cves(id,cvss_v3_score,description,published_date) VALUES($1,8.0,'SC1 scan evidence','2099-01-01')",
            )
            .bind(&cve_id)
            .execute(&pool)
            .await
            .expect("CVE metadata should persist");
            sqlx::query(
                r#"INSERT INTO cve_scan_vulnerability_observations(
                     scan_id,canonical_cve_id,canonical_package_name,
                     observed_package_name,observed_package_version,
                     observed_derivation_path,is_whitelisted,detection_method)
                   VALUES($1,$2,$3,$3,'1.0',$4,false,'sc1-local')"#,
            )
            .bind(populated_scan_id)
            .bind(&cve_id)
            .bind(format!("sc1-package-{number}"))
            .bind(format!("/nix/store/{suffix}-sc1-package-{number}.drv"))
            .execute(&pool)
            .await
            .expect("schema-1 observation should persist");
        }
        sqlx::query("UPDATE cve_scans SET status='completed',completed_at=now()+interval '1 minute',evidence_schema_version=1 WHERE id=$1")
            .bind(populated_scan_id)
            .execute(&pool)
            .await
            .expect("populated scan should seal");
        let first_request = SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
            limit: Some(1),
            ..SystemCveInventoryParams::default()
        })
        .expect("bounded request should validate");
        let first_page = fetch_system_cve_inventory_page(&pool, system.id, &first_request)
            .await
            .expect("first exact Current page should load");
        assert_eq!(first_page.authority, SystemCveInventoryAuthority::Exact);
        assert_eq!(
            first_page.source.as_ref().map(|source| source.scan_id),
            Some(populated_scan_id)
        );
        assert_eq!(
            first_page
                .running_target
                .as_ref()
                .map(|target| target.derivation_id),
            Some(derivation_id)
        );
        assert_eq!(first_page.metadata.total_findings, 2);
        assert_eq!(first_page.rows[0].cve_id, "CVE-2099-0001");
        assert!(!first_page.read_only && first_page.has_more);
        let cursor = first_page
            .next_cursor
            .clone()
            .expect("second page should have a cursor");
        let second_request = SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
            limit: Some(1),
            after: Some(cursor.clone()),
            ..SystemCveInventoryParams::default()
        })
        .expect("continuation request should validate");
        let second_page = fetch_system_cve_inventory_page(&pool, system.id, &second_request)
            .await
            .expect("same-source continuation should load");
        assert_eq!(second_page.rows[0].cve_id, "CVE-2099-0002");
        assert_eq!(second_page.source, first_page.source);
        assert_eq!(second_page.authority, first_page.authority);
        assert!(!second_page.has_more);

        let environment_id: Uuid =
            sqlx::query_scalar("INSERT INTO environments(name) VALUES($1) RETURNING id")
                .bind(format!("sc1-{suffix}"))
                .fetch_one(&pool)
                .await
                .expect("triage test environment should persist");
        sqlx::query("UPDATE systems SET environment_id=$2 WHERE id=$1")
            .bind(system.id)
            .bind(environment_id)
            .execute(&pool)
            .await
            .expect("triage test system should join the environment");
        let admin = inventory_test_user(&pool, "admin", true).await;
        let actor = crate::services::poam::PoamActor {
            credential: crate::auth::authorization::CredentialIdentity::BrowserSession,
            user_id: admin,
            identifier: admin.to_string(),
            is_admin: true,
            can_mutate: true,
            environment_ids: vec![environment_id],
            request_origin: None,
        };
        let detail = crate::services::poam::system_cve_triage_detail(
            &pool,
            &actor,
            system.id,
            "CVE-2099-0001",
            "sc1-package-1",
        )
        .await;
        assert!(
            detail.is_ok(),
            "exact Current triage needs no Config artifact"
        );
        let mutation = crate::services::poam::triage_system_cve(
            &pool,
            &actor,
            system.id,
            "CVE-2099-0001",
            crate::api::models::SystemCveTriageRequest {
                canonical_package_name: "sc1-package-1".into(),
                scope: crate::api::models::SystemCveTriageScopeChoice::Host,
                action: crate::api::models::SystemCveTriageAction::AcceptRisk {
                    justification: "The risk is accepted for this test only.".into(),
                    review_date: None,
                },
                poam: None,
            },
            &crate::services::poam::SystemClock,
        )
        .await;
        assert!(mutation.is_ok(), "exact Current risk decision must save");

        // A later failed scan cannot erase the earlier completed source.
        let failed_id: Uuid = sqlx::query_scalar(
            "INSERT INTO cve_scans(derivation_id,scanner_name,status) VALUES($1,'sc1-local','in_progress') RETURNING id",
        )
        .bind(derivation_id)
        .fetch_one(&pool)
        .await
        .expect("retry should persist");
        sqlx::query("UPDATE cve_scans SET status='failed',completed_at=now()+interval '1 minute' WHERE id=$1")
            .bind(failed_id)
            .execute(&pool)
            .await
            .expect("failed retry should persist");
        let after_failure = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("completed evidence must survive failure");
        assert_eq!(
            after_failure.source.as_ref().map(|source| source.scan_id),
            Some(populated_scan_id)
        );
        assert_eq!(after_failure.rows.len(), 2);

        let clean_replacement: Uuid = sqlx::query_scalar(
            "INSERT INTO cve_scans(derivation_id,scanner_name,status) VALUES($1,'sc1-local','in_progress') RETURNING id",
        )
        .bind(derivation_id)
        .fetch_one(&pool)
        .await
        .expect("replacement scan should persist");
        sqlx::query(
            "UPDATE cve_scans SET status='completed',completed_at=now()+interval '2 minutes',evidence_schema_version=1 WHERE id=$1",
        )
        .bind(clean_replacement)
        .execute(&pool)
        .await
        .expect("replacement scan should complete");
        let changed = fetch_system_cve_inventory_page(&pool, system.id, &second_request)
            .await
            .expect_err("old cursor must not page a newer source");
        assert!(matches!(
            system_cve_inventory_page_error(&changed),
            Some(SystemCveInventoryPageError::InventoryChanged)
        ));

        // An out-of-scope derivation with the same expected output is not a
        // second authorized target and cannot supply Current evidence.
        let foreign_suffix = Uuid::new_v4().simple().to_string();
        let (_, foreign_commit_id) = inventory_test_system(&pool, &foreign_suffix).await;
        sqlx::query(
            r#"INSERT INTO derivations(derivation_name,derivation_path,derivation_type,
                 commit_id,status_id,expected_store_path)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='dry-run-pending' LIMIT 1),$4)"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-foreign.drv"))
        .bind(foreign_commit_id)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("foreign derivation should persist");
        let scoped = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("foreign flake must not affect Current mapping");
        assert_eq!(
            scoped
                .running_target
                .as_ref()
                .map(|target| target.derivation_id),
            Some(derivation_id)
        );

        let alternate_hash = "f".repeat(40);
        let repo_url = format!("https://example.test/cve-inventory-{suffix}.git");
        insert_commit_with_metadata(
            &pool,
            &alternate_hash,
            &repo_url,
            Utc::now(),
            Some("test"),
            Some("competing output"),
        )
        .await
        .expect("second scoped commit should persist");
        let alternate_id = get_commit_by_hash(&pool, &alternate_hash)
            .await
            .expect("second scoped commit should load")
            .id;
        sqlx::query(
            r#"INSERT INTO derivations(derivation_name,derivation_path,derivation_type,
                 commit_id,status_id,expected_store_path)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='dry-run-pending' LIMIT 1),$4)"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-competing.drv"))
        .bind(alternate_id)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("second scoped derivation should persist");
        let ambiguous = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("multiple scoped targets must not select a scan");
        assert_eq!(
            ambiguous.current_state,
            Some(SystemCveCurrentAuthorityState::AmbiguousRunning)
        );
        assert!(ambiguous.source.is_none());
        assert!(ambiguous.running_target.is_none());

        sqlx::query(
            r#"INSERT INTO system_states(hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,5,true,now()+interval '2 minutes')"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-unmapped"))
        .execute(&pool)
        .await
        .expect("latest unmapped observation should persist");
        let unmapped = fetch_system_cve_inventory(&pool, system.id)
            .await
            .expect("latest report must not fall back to earlier scan");
        assert_eq!(
            unmapped.current_state,
            Some(SystemCveCurrentAuthorityState::UnmappedRunning)
        );
        assert_eq!(unmapped.authority, SystemCveInventoryAuthority::NoScan);
        assert!(unmapped.source.is_none());
        assert!(unmapped.running_target.is_none());
    }

    // ── Query builder unit tests (pure logic, no DB connection needed) ──

    fn build_list_query(filters: &CveFilters) -> String {
        let mut query = String::from("SELECT * FROM view_cve_list_with_metadata WHERE 1=1\n");
        let mut conditions = Vec::new();

        if let Some(ref severity) = filters.severity {
            conditions.push(format!("AND severity = '{}'", severity.to_uppercase()));
        }
        if let Some(ref fix_status) = filters.fix_status {
            match fix_status.as_str() {
                "available" => conditions.push("AND fix_status = 'fix_available'".to_string()),
                "pending" => conditions.push("AND fix_status = 'open'".to_string()),
                "exploited" => conditions.push("AND exploited = TRUE".to_string()),
                _ => {}
            }
        }
        if let Some(ref triage_status) = filters.triage_status {
            conditions.push(format!("AND triage_status = '{}'", triage_status));
        }
        if let Some(ref package) = filters.package {
            conditions.push(format!(
                "AND package_name ILIKE '%{}%'",
                package.replace('\'', "''")
            ));
        }
        if let Some(ref search) = filters.search {
            let esc = search.replace('\'', "''");
            conditions.push(format!(
                "AND (cve_id ILIKE '%{0}%' OR package_name ILIKE '%{0}%' OR title ILIKE '%{0}%')",
                esc
            ));
        }
        for cond in conditions {
            query.push_str(&cond);
            query.push('\n');
        }
        query
    }

    #[test]
    fn no_filters_produces_base_query_only() {
        let q = build_list_query(&CveFilters::default());
        assert!(!q.contains("AND severity"));
        assert!(!q.contains("AND fix_status"));
        assert!(!q.contains("AND triage_status"));
        assert!(!q.contains("AND package_name"));
        assert!(!q.contains("AND (cve_id"));
    }

    #[test]
    fn severity_filter_uppercased_in_query() {
        let f = CveFilters {
            severity: Some("critical".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("severity = 'CRITICAL'"), "query: {}", q);
    }

    #[test]
    fn fix_status_available_maps_to_fix_available() {
        let f = CveFilters {
            fix_status: Some("available".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("fix_status = 'fix_available'"), "query: {}", q);
    }

    #[test]
    fn fix_status_pending_maps_to_open() {
        let f = CveFilters {
            fix_status: Some("pending".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("fix_status = 'open'"), "query: {}", q);
    }

    #[test]
    fn fix_status_exploited_maps_to_boolean_filter() {
        let f = CveFilters {
            fix_status: Some("exploited".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("exploited = TRUE"), "query: {}", q);
    }

    #[test]
    fn unknown_fix_status_is_silently_ignored() {
        let f = CveFilters {
            fix_status: Some("wontfix".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(!q.contains("AND fix_status"), "query: {}", q);
        assert!(!q.contains("wontfix"), "query: {}", q);
    }

    #[test]
    fn triage_status_filter_passed_through_verbatim() {
        for status in ["outstanding", "scheduled", "accepted"] {
            let f = CveFilters {
                triage_status: Some(status.to_string()),
                ..Default::default()
            };
            let q = build_list_query(&f);
            assert!(
                q.contains(&format!("triage_status = '{}'", status)),
                "query for status={}: {}",
                status,
                q
            );
        }
    }

    #[test]
    fn search_filter_escapes_single_quotes() {
        let f = CveFilters {
            search: Some("O'Reilly".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        // Single quote must be doubled to prevent SQL injection
        assert!(q.contains("O''Reilly"), "query: {}", q);
        assert!(!q.contains("O'Reilly") || q.matches("O''Reilly").count() > 0);
    }

    #[test]
    fn package_filter_escapes_single_quotes() {
        let f = CveFilters {
            package: Some("lib's-pkg".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("lib''s-pkg"), "query: {}", q);
    }

    #[test]
    fn multiple_filters_all_appear_in_query() {
        let f = CveFilters {
            severity: Some("high".to_string()),
            fix_status: Some("available".to_string()),
            triage_status: Some("outstanding".to_string()),
            search: Some("openssl".to_string()),
            ..Default::default()
        };
        let q = build_list_query(&f);
        assert!(q.contains("severity = 'HIGH'"));
        assert!(q.contains("fix_status = 'fix_available'"));
        assert!(q.contains("triage_status = 'outstanding'"));
        assert!(q.contains("openssl"));
    }

    #[test]
    fn cve_filters_default_all_none() {
        let f = CveFilters::default();
        assert!(f.severity.is_none());
        assert!(f.fix_status.is_none());
        assert!(f.triage_status.is_none());
        assert!(f.package.is_none());
        assert!(f.search.is_none());
        assert!(f.sort.is_none());
        assert!(f.limit.is_none());
    }

    #[test]
    fn default_cve_fleet_stats_is_all_zero() {
        let stats = default_cve_fleet_stats();
        assert_eq!(stats.total_cves, 0);
        assert_eq!(stats.critical, 0);
        assert_eq!(stats.high, 0);
        assert_eq!(stats.medium, 0);
        assert_eq!(stats.low, 0);
        assert_eq!(stats.exploited, 0);
        assert_eq!(stats.fixable, 0);
        assert_eq!(stats.environments_affected, 0);
        assert_eq!(stats.systems_affected, 0);
        assert_eq!(stats.outstanding, 0);
        assert_eq!(stats.accepted, 0);
        assert_eq!(stats.scheduled, 0);
    }

    #[test]
    fn inventory_page_parameters_are_bounded_and_normalized() {
        let request = SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
            limit: Some(500),
            q: Some("  OpenSSL   PACKAGE ".into()),
            severity: Some("HIGH,critical,high".into()),
            status: Some("fix_available,open".into()),
            ..SystemCveInventoryParams::default()
        })
        .expect("valid page parameters should normalize");
        assert_eq!(request.limit, 500);
        assert_eq!(request.search.as_deref(), Some("openssl package"));
        assert_eq!(request.severities, vec!["critical", "high"]);
        assert_eq!(request.statuses, vec!["fix_available", "open"]);

        for params in [
            SystemCveInventoryParams {
                limit: Some(0),
                ..SystemCveInventoryParams::default()
            },
            SystemCveInventoryParams {
                limit: Some(501),
                ..SystemCveInventoryParams::default()
            },
            SystemCveInventoryParams {
                severity: Some("urgent".into()),
                ..SystemCveInventoryParams::default()
            },
            SystemCveInventoryParams {
                status: Some("accepted".into()),
                ..SystemCveInventoryParams::default()
            },
        ] {
            let error = SystemCveInventoryPageRequest::from_params(params)
                .expect_err("invalid page parameter must fail");
            assert!(matches!(
                system_cve_inventory_page_error(&error),
                Some(SystemCveInventoryPageError::InvalidRequest(_))
            ));
        }
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn system_inventory_classifies_fallbacks_and_exact_precedence(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        // `inventory_test_system` reports no `system_states` row at all, so this
        // system has never established exact current authority. Before the
        // current-authority fix, `Current` fell back to the newest completed
        // scan for ANY matching derivation and labeled it `Legacy`. That
        // substitution is now removed: `Current` never renders a scan the
        // system is not proven to be running, regardless of what compatibility
        // evidence exists elsewhere for the same hostname. It must report the
        // explicit unavailable state instead.
        let (legacy_system, legacy_commit_id) = inventory_test_system(&pool, &suffix).await;
        let legacy_scan = completed_legacy_scan(&pool, &legacy_system, legacy_commit_id).await;
        add_legacy_finding(&pool, legacy_scan, legacy_commit_id, &suffix).await;

        let legacy = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("legacy inventory should load");
        assert_eq!(legacy.authority, SystemCveInventoryAuthority::NoScan);
        assert_eq!(legacy.exact_authority_failure, None);
        assert_eq!(
            legacy.current_state,
            Some(SystemCveCurrentAuthorityState::NoRunningReport)
        );
        assert!(
            legacy.source.is_none(),
            "Current must never substitute a scan from an unproven revision"
        );
        assert!(legacy.rows.is_empty());

        let duplicate_package_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,pname,version)
               VALUES('duplicate-legacy-package',$1,'package',$2,
                 (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                 now(),'legacy-package','1.0') RETURNING id"#,
        )
        .bind(format!("/nix/store/000-{suffix}-legacy-package.drv"))
        .bind(legacy_commit_id)
        .fetch_one(&pool)
        .await
        .expect("duplicate legacy package should persist");
        sqlx::query("INSERT INTO scan_packages(scan_id,derivation_id) VALUES($1,$2)")
            .bind(legacy_scan)
            .bind(duplicate_package_id)
            .execute(&pool)
            .await
            .expect("duplicate legacy scan package should persist");
        sqlx::query(
            r#"INSERT INTO package_vulnerabilities(
                 derivation_id,cve_id,is_whitelisted,fixed_version,detection_method)
               VALUES($1,'CVE-2099-4400',false,'1.1','legacy-scanner')"#,
        )
        .bind(duplicate_package_id)
        .execute(&pool)
        .await
        .expect("duplicate legacy vulnerability should persist");
        // Adding more legacy-only evidence must not change the outcome: with no
        // proven current identity, Current stays explicitly unavailable rather
        // than picking up (deduplicated or not) legacy findings.
        let still_unavailable = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("still-unavailable inventory should load");
        assert_eq!(
            still_unavailable.authority,
            SystemCveInventoryAuthority::NoScan
        );
        assert!(still_unavailable.source.is_none());
        assert!(still_unavailable.rows.is_empty());

        let clean_suffix = Uuid::new_v4().simple().to_string();
        let (clean_system, clean_commit_id) = inventory_test_system(&pool, &clean_suffix).await;
        completed_legacy_scan(&pool, &clean_system, clean_commit_id).await;
        let clean = fetch_system_cve_inventory(&pool, clean_system.id)
            .await
            .expect("clean-system inventory should load");
        assert_eq!(clean.authority, SystemCveInventoryAuthority::NoScan);
        assert!(
            clean.source.is_none(),
            "Current must not substitute a legacy scan even when it reports no findings"
        );
        assert!(clean.rows.is_empty());

        let no_scan_suffix = Uuid::new_v4().simple().to_string();
        let (no_scan_system, _) = inventory_test_system(&pool, &no_scan_suffix).await;
        let no_scan = fetch_system_cve_inventory(&pool, no_scan_system.id)
            .await
            .expect("no-scan inventory should load");
        assert_eq!(no_scan.authority, SystemCveInventoryAuthority::NoScan);
        assert!(no_scan.source.is_none());
        assert!(no_scan.rows.is_empty());

        let legacy_list = fetch_cve_list(
            &pool,
            &CveReadScope::All,
            &CveFilters {
                search: Some("CVE-2099-4400".to_string()),
                ..CveFilters::default()
            },
        )
        .await
        .expect("legacy fleet inventory should load");
        assert_eq!(legacy_list.len(), 1);
        assert_eq!(legacy_list[0].affected_count, 0);
        assert_eq!(legacy_list[0].exact_affected_count, 0);
        assert_eq!(legacy_list[0].legacy_affected_count, 1);
        assert_eq!(legacy_list[0].current_affected_count, 0);
        assert_eq!(legacy_list[0].scheduled_deployment_target_count, 0);
        assert_eq!(legacy_list[0].historical_inventory_count, 1);
        assert_eq!(legacy_list[0].triage_status, "inventory_only");
        let legacy_systems = fetch_cve_inventory_systems(
            &pool,
            &CveReadScope::All,
            "CVE-2099-4400",
            Some("legacy-package"),
        )
        .await
        .expect("legacy fleet systems should load");
        assert_eq!(legacy_systems.len(), 1);
        assert_eq!(
            legacy_systems[0].inventory_authority,
            SystemCveInventoryAuthority::Legacy
        );
        let legacy_stats = fetch_cve_fleet_stats(&pool, &CveReadScope::All)
            .await
            .expect("legacy fleet stats should load");
        assert_eq!(legacy_stats.systems_affected, 0);
        assert_eq!(legacy_stats.exact_systems_affected, 0);
        assert_eq!(legacy_stats.legacy_systems_affected, 1);
        assert_eq!(legacy_stats.historical_inventory_systems, 1);
        assert_eq!(legacy_stats.no_scan_systems, 1);

        let commit = sqlx::query_as::<_, crate::models::commits::Commit>(
            "SELECT * FROM commits WHERE id=$1",
        )
        .bind(legacy_commit_id)
        .fetch_one(&pool)
        .await
        .expect("exact fixture commit should load");
        let exact_derivation =
            insert_derivation(&pool, Some(&commit), &legacy_system.hostname, "nixos")
                .await
                .expect("exact derivation should persist");
        let store_path = format!("/nix/store/{}-exact", legacy_system.hostname);
        sqlx::query("UPDATE derivations SET store_path=$2,completed_at=now() WHERE id=$1")
            .bind(exact_derivation.id)
            .bind(&store_path)
            .execute(&pool)
            .await
            .expect("exact derivation store path should persist");
        let snapshot_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO evaluation_snapshots(
                 commit_id,configuration_name,lifecycle,integrity_version,
                 option_count,module_count,content_bytes)
               VALUES($1,$2,'available',0,0,0,0) RETURNING id"#,
        )
        .bind(legacy_commit_id)
        .bind(&legacy_system.hostname)
        .fetch_one(&pool)
        .await
        .expect("evaluation snapshot should persist");
        sqlx::query(
            r#"UPDATE evaluation_snapshots
               SET integrity_version=1
               WHERE id=$1"#,
        )
        .bind(snapshot_id)
        .execute(&pool)
        .await
        .expect("evaluation snapshot should certify");
        let mut legacy_lineage_transaction = pool
            .begin()
            .await
            .expect("legacy lineage fixture transaction should begin");
        sqlx::query("SET LOCAL session_replication_role='replica'")
            .execute(&mut *legacy_lineage_transaction)
            .await
            .expect("legacy lineage fixture should bypass current writer triggers");
        sqlx::query(
            r#"INSERT INTO evaluation_generation_snapshots(
                 system_id,generation,snapshot_id,derivation_id,commit_id,
                 source_store_path,configuration_name,lineage_verified)
               VALUES($1,7,$2,$3,$4,$5,$6,true)"#,
        )
        .bind(legacy_system.id)
        .bind(snapshot_id)
        .bind(exact_derivation.id)
        .bind(legacy_commit_id)
        .bind(&store_path)
        .bind(&legacy_system.hostname)
        .execute(&pool)
        .await
        .expect("retained generation should persist");
        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,7,true,now())"#,
        )
        .bind(&legacy_system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("current exact state should persist");
        let exact_scan_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO cve_scans(derivation_id,scanner_name,status)
               VALUES($1,'exact-scanner','in_progress') RETURNING id"#,
        )
        .bind(exact_derivation.id)
        .fetch_one(&pool)
        .await
        .expect("exact scan should persist");
        sqlx::query(
            r#"INSERT INTO cve_scan_vulnerability_observations(
                 scan_id,canonical_cve_id,canonical_package_name,
                 observed_package_name,observed_package_version,
                 observed_derivation_path,is_whitelisted,detection_method)
               VALUES($1,'CVE-2099-4400','exact-package','exact-package','2.0',
                      '/nix/store/exact-package.drv',false,'exact-scanner')"#,
        )
        .bind(exact_scan_id)
        .execute(&pool)
        .await
        .expect("exact observation should persist");
        sqlx::query(
            r#"INSERT INTO cve_scan_vulnerability_observations(
                 scan_id,canonical_cve_id,canonical_package_name,
                 observed_package_name,observed_package_version,
                 observed_derivation_path,is_whitelisted,detection_method)
               VALUES($1,'CVE-2099-4400','exact-package','duplicate-exact-package','2.1',
                      '/nix/store/zzz-exact-package.drv',false,'exact-scanner')"#,
        )
        .bind(exact_scan_id)
        .execute(&pool)
        .await
        .expect("duplicate exact observation should persist");
        sqlx::query(
            r#"UPDATE cve_scans SET status='completed',
                 completed_at=now()-interval '1 minute',
                  evidence_schema_version=1 WHERE id=$1"#,
        )
        .bind(exact_scan_id)
        .execute(&pool)
        .await
        .expect("exact scan should seal");

        let exact_vulnerable = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("exact inventory should load");
        assert_eq!(
            exact_vulnerable.authority,
            SystemCveInventoryAuthority::Exact
        );
        assert_eq!(
            exact_vulnerable
                .source
                .as_ref()
                .map(|source| source.scan_id),
            Some(exact_scan_id)
        );
        assert_eq!(exact_vulnerable.rows.len(), 1);
        assert_eq!(
            exact_vulnerable.rows[0].canonical_package_name,
            "exact-package"
        );
        assert_eq!(
            exact_vulnerable.rows[0].occurrence_derivation_path, "/nix/store/exact-package.drv",
            "duplicate exact observations must collapse before pagination"
        );
        assert!(exact_vulnerable.exact_authority_failure.is_none());
        let exact_list = fetch_cve_list(
            &pool,
            &CveReadScope::All,
            &CveFilters {
                search: Some("CVE-2099-4400".to_string()),
                ..CveFilters::default()
            },
        )
        .await
        .expect("exact fleet inventory should load");
        let exact_systems =
            fetch_cve_inventory_systems(&pool, &CveReadScope::All, "CVE-2099-4400", None)
                .await
                .expect("exact fleet systems should load");
        assert_eq!(
            exact_list.len(),
            1,
            "exact fleet rows: {exact_list:?}; systems: {exact_systems:?}"
        );
        assert_eq!(exact_list[0].affected_count, 1);
        assert_eq!(exact_list[0].exact_affected_count, 1);
        assert_eq!(exact_list[0].legacy_affected_count, 0);
        assert_eq!(exact_systems.len(), 1);
        assert_eq!(
            exact_systems[0].inventory_authority,
            SystemCveInventoryAuthority::Exact
        );

        let exact_clean_scan_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO cve_scans(derivation_id,scanner_name,status)
               VALUES($1,'exact-scanner','in_progress') RETURNING id"#,
        )
        .bind(exact_derivation.id)
        .fetch_one(&pool)
        .await
        .expect("exact clean scan should persist");
        sqlx::query(
            r#"UPDATE cve_scans SET status='completed',completed_at=now(),
                 evidence_schema_version=1 WHERE id=$1"#,
        )
        .bind(exact_clean_scan_id)
        .execute(&pool)
        .await
        .expect("exact clean scan should seal");
        let exact_clean = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("exact-clean inventory should load");
        assert_eq!(exact_clean.authority, SystemCveInventoryAuthority::Exact);
        assert_eq!(
            exact_clean.source.as_ref().map(|source| source.scan_id),
            Some(exact_clean_scan_id)
        );
        assert!(
            exact_clean.rows.is_empty(),
            "exact-clean must not return or duplicate stale legacy rows"
        );
        assert!(exact_clean.exact_authority_failure.is_none());

        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,8,true,now()+interval '1 minute')"#,
        )
        .bind(&legacy_system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("unretained current state should persist");
        // The reported output uniquely maps to the scanned derivation. Missing
        // retained Config proof does not downgrade exact Current CVE authority.
        let unretained = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("unretained inventory should report an explicit state");
        assert_eq!(unretained.authority, SystemCveInventoryAuthority::Exact);
        assert_eq!(unretained.exact_authority_failure, None);
        assert_eq!(
            unretained.current_state,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
        );
        assert_eq!(
            unretained.source.as_ref().map(|source| source.scan_id),
            Some(exact_clean_scan_id)
        );
        assert_eq!(
            unretained
                .running_target
                .as_ref()
                .map(|target| target.derivation_id),
            Some(exact_derivation.id)
        );
        assert!(!unretained.read_only);
        assert!(unretained.rows.is_empty());

        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,9,false,now()+interval '2 minutes')"#,
        )
        .bind(&legacy_system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("mismatched current state should persist");
        let mismatch = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("mismatched inventory should report an explicit state");
        assert_eq!(mismatch.authority, SystemCveInventoryAuthority::NoScan);
        assert_eq!(mismatch.exact_authority_failure, None);
        assert_eq!(
            mismatch.current_state,
            Some(SystemCveCurrentAuthorityState::InvalidRunningReport)
        );
        assert!(
            mismatch.source.is_none(),
            "a generation/store mismatch must not fall back to older exact evidence"
        );
        assert!(mismatch.rows.is_empty());
        let mismatched_fleet = fetch_cve_list(
            &pool,
            &CveReadScope::All,
            &CveFilters {
                search: Some("CVE-2099-4400".to_string()),
                ..CveFilters::default()
            },
        )
        .await
        .expect("mismatched fleet inventory should fall back");
        assert!(
            mismatched_fleet
                .iter()
                .all(|row| row.exact_affected_count == 0),
            "an older valid state must not retain exact fleet authority"
        );
        assert!(
            fetch_cve_inventory_systems(
                &pool,
                &CveReadScope::All,
                "CVE-2099-4400",
                Some("exact-package")
            )
            .await
            .expect("mismatched exact system array should load")
            .is_empty(),
            "the compatibility system array must reject older-state exact evidence"
        );

        sqlx::query(
            r#"INSERT INTO evaluation_generation_snapshots(
                 system_id,generation,snapshot_id,derivation_id,commit_id,
                 source_store_path,configuration_name,lineage_verified)
               VALUES($1,10,$2,$3,$4,$5,$6,false)"#,
        )
        .bind(legacy_system.id)
        .bind(snapshot_id)
        .bind(exact_derivation.id)
        .bind(legacy_commit_id)
        .bind(&store_path)
        .bind(&legacy_system.hostname)
        .execute(&mut *legacy_lineage_transaction)
        .await
        .expect("unverified retained generation should persist");
        legacy_lineage_transaction
            .commit()
            .await
            .expect("legacy lineage fixture transaction should commit");
        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,10,true,now()+interval '3 minutes')"#,
        )
        .bind(&legacy_system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("unverified-lineage current state should persist");
        let unverified = fetch_system_cve_inventory(&pool, legacy_system.id)
            .await
            .expect("unverified lineage should report an explicit state");
        assert_eq!(unverified.authority, SystemCveInventoryAuthority::Exact);
        assert_eq!(unverified.exact_authority_failure, None);
        assert_eq!(
            unverified.current_state,
            Some(SystemCveCurrentAuthorityState::ExactCurrentScan)
        );
        assert_eq!(
            unverified.source.as_ref().map(|source| source.scan_id),
            Some(exact_clean_scan_id)
        );
        assert!(!unverified.read_only);
        assert!(unverified.rows.is_empty());
    }

    #[sqlx::test]
    #[ignore = "runs in the PostgreSQL server-regressions check"]
    async fn inventory_candidates_treat_unbuilt_derivation_as_not_current(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let derivation_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='dry-run-pending' LIMIT 1))
               RETURNING id"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-unbuilt.drv"))
        .bind(commit_id)
        .fetch_one(&pool)
        .await
        .expect("unbuilt derivation should persist");
        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,7,true,now())"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-current"))
        .execute(&pool)
        .await
        .expect("current system state should persist");
        let admin_id = inventory_test_user(&pool, "admin", true).await;

        let candidates =
            fetch_authorized_system_cve_inventory_candidates(&pool, system.id, admin_id)
                .await
                .expect("candidate query should not decode a nullable boolean")
                .expect("admin should see the system");
        let exact = candidates
            .iter()
            .find(|candidate| {
                candidate.selection
                    == SystemCveInventorySelection::ExactDerivation { derivation_id }
            })
            .expect("unbuilt exact derivation candidate");

        assert_eq!(exact.derivation_id, Some(derivation_id));
        assert!(!exact.is_current);
        assert!(exact.read_only);
        assert!(!exact.scan_available);
        assert!(exact.source.is_none());
        assert!(exact.evidence_representation.is_none());
        assert!(candidates.iter().any(|candidate| {
            candidate.selection == SystemCveInventorySelection::Current
                && candidate.is_current
                && !candidate.read_only
        }));
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn authorized_system_inventory_enforces_role_membership_and_admin_scope(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, _) = inventory_test_system(&pool, &suffix).await;
        let viewer = inventory_test_user(&pool, "viewer", true).await;
        let operator = inventory_test_user(&pool, "operator", true).await;
        let admin = inventory_test_user(&pool, "admin", true).await;
        let inactive_admin = inventory_test_user(&pool, "admin", false).await;

        assert!(
            fetch_authorized_system_cve_inventory(&pool, system.id, admin)
                .await
                .expect("admin inventory read should succeed")
                .is_some(),
            "an active Admin can read an unassigned system"
        );
        for hidden_user in [viewer, operator, inactive_admin] {
            assert!(
                fetch_authorized_system_cve_inventory(&pool, system.id, hidden_user)
                    .await
                    .expect("hidden inventory read should not fail")
                    .is_none()
            );
        }
        let mut hidden_transaction = pool
            .begin()
            .await
            .expect("hidden cursor transaction should begin");
        let hidden_with_malformed_cursor = fetch_authorized_system_cve_inventory_tx(
            &mut hidden_transaction,
            system.id,
            viewer,
            None,
            &SystemCveInventoryPageRequest {
                after: Some("not-a-cursor".into()),
                ..SystemCveInventoryPageRequest::default()
            },
        )
        .await
        .expect("hidden system must not parse its cursor");
        assert!(hidden_with_malformed_cursor.is_none());
        hidden_transaction
            .rollback()
            .await
            .expect("hidden cursor transaction should roll back");
        assert!(
            fetch_authorized_system_cve_inventory(&pool, Uuid::new_v4(), admin)
                .await
                .expect("absent inventory read should not fail")
                .is_none(),
            "absent and hidden systems have the same query result"
        );

        let environment_id: Uuid =
            sqlx::query_scalar("INSERT INTO environments(name) VALUES($1) RETURNING id")
                .bind(format!("inventory-{suffix}"))
                .fetch_one(&pool)
                .await
                .expect("inventory environment should persist");
        sqlx::query("UPDATE systems SET environment_id=$2 WHERE id=$1")
            .bind(system.id)
            .bind(environment_id)
            .execute(&pool)
            .await
            .expect("inventory system assignment should persist");
        for member in [viewer, operator] {
            sqlx::query(
                "INSERT INTO user_environment_memberships(user_id,environment_id) VALUES($1,$2)",
            )
            .bind(member)
            .bind(environment_id)
            .execute(&pool)
            .await
            .expect("inventory membership should persist");
            assert!(
                fetch_authorized_system_cve_inventory(&pool, system.id, member)
                    .await
                    .expect("member inventory read should succeed")
                    .is_some()
            );
        }
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn system_inventory_paginates_1315_stable_findings(pool: PgPool) {
        // This test exercises `LEGACY_INVENTORY_CTE` pagination, filtering, and
        // query-plan shape through `Schema0Projection` evidence. That evidence
        // representation remains a legitimate historical/`ExactDerivation`
        // outcome; only the removed `Current`-selection substitution made it
        // reachable from `Current`. The fixture therefore selects the legacy
        // derivation directly by `ExactDerivation` instead of relying on
        // `SystemCveInventoryPageRequest::default()`'s `Current` selection.
        let suffix = Uuid::new_v4().simple().to_string();
        let (system, commit_id) = inventory_test_system(&pool, &suffix).await;
        let scan_id = completed_legacy_scan(&pool, &system, commit_id).await;
        let legacy_derivation_id: i32 =
            sqlx::query_scalar("SELECT derivation_id FROM cve_scans WHERE id=$1")
                .bind(scan_id)
                .fetch_one(&pool)
                .await
                .expect("legacy scan derivation id should load");
        let default_request = SystemCveInventoryPageRequest {
            selection: SystemCveInventorySelection::ExactDerivation {
                derivation_id: legacy_derivation_id,
            },
            ..SystemCveInventoryPageRequest::default()
        };
        sqlx::query(
            r#"INSERT INTO cves(id,cvss_v3_score,description,published_date)
               SELECT 'CVE-2098-' || lpad(value::text,4,'0'),5.0,
                      'bounded inventory finding','2098-01-01'
               FROM generate_series(1,1315) value"#,
        )
        .execute(&pool)
        .await
        .expect("overflow CVEs should persist");
        sqlx::query(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id,
                 completed_at,pname,version)
               SELECT 'overflow-package-' || value,
                      '/nix/store/overflow-package-' || value || '.drv','package',$1,
                      (SELECT id FROM derivation_statuses WHERE name='build-complete' LIMIT 1),
                      now(),'overflow-package-' || value,'1.0'
                FROM generate_series(1,1315) value"#,
        )
        .bind(commit_id)
        .execute(&pool)
        .await
        .expect("overflow package derivations should persist");
        sqlx::query(
            r#"INSERT INTO scan_packages(scan_id,derivation_id)
               SELECT $1,id FROM derivations
               WHERE commit_id=$2 AND pname LIKE 'overflow-package-%'"#,
        )
        .bind(scan_id)
        .bind(commit_id)
        .execute(&pool)
        .await
        .expect("overflow scan packages should persist");
        sqlx::query(
            r#"INSERT INTO package_vulnerabilities(
                 derivation_id,cve_id,is_whitelisted,detection_method)
               SELECT id,'CVE-2098-' || lpad(substring(pname from 18)::text,4,'0'),
                      false,'legacy-scanner'
               FROM derivations
               WHERE commit_id=$1 AND pname LIKE 'overflow-package-%'"#,
        )
        .bind(commit_id)
        .execute(&pool)
        .await
        .expect("overflow vulnerabilities should persist");
        sqlx::query("UPDATE cves SET cvss_v3_score=9.5 WHERE id<='CVE-2098-0010'")
            .execute(&pool)
            .await
            .expect("critical fixture severities should persist");
        sqlx::query(
            "UPDATE package_vulnerabilities SET fixed_version='2.0' WHERE cve_id='CVE-2098-0001'",
        )
        .execute(&pool)
        .await
        .expect("fixed-version fixture should persist");

        let empty_filters = Vec::<String>::new();
        let metadata_plan_started = Instant::now();
        let metadata_plan = sqlx::query_scalar::<_, String>(&format!(
            "EXPLAIN (ANALYZE, BUFFERS) {}",
            inventory_metadata_sql(LEGACY_INVENTORY_CTE)
        ))
        .bind(scan_id)
        .bind(system.id)
        .bind(Option::<String>::None)
        .bind(&empty_filters)
        .bind(&empty_filters)
        .bind(None::<String>)
        .bind("legacy")
        .fetch_all(&pool)
        .await
        .expect("metadata plan should execute")
        .join("\n");
        let metadata_plan_elapsed = metadata_plan_started.elapsed();
        let page_plan_started = Instant::now();
        let page_plan = sqlx::query_scalar::<_, String>(&format!(
            "EXPLAIN (ANALYZE, BUFFERS) {}",
            inventory_page_sql(LEGACY_INVENTORY_CTE)
        ))
        .bind(scan_id)
        .bind(system.id)
        .bind(Option::<String>::None)
        .bind(&empty_filters)
        .bind(&empty_filters)
        .bind(None::<String>)
        .bind(Some("CVE-2098-0500"))
        .bind(Some("overflow-package-500"))
        .bind(501_i64)
        .fetch_all(&pool)
        .await
        .expect("continuation page plan should execute")
        .join("\n");
        let page_plan_elapsed = page_plan_started.elapsed();
        eprintln!(
            "1,315-row inventory metadata plan ({:?}):\n{}\ncontinuation page plan ({page_plan_elapsed:?}):\n{}",
            metadata_plan_elapsed, metadata_plan, page_plan
        );
        assert!(!inventory_metadata_sql(LEGACY_INVENTORY_CTE).contains("LATERAL"));
        assert!(!inventory_metadata_sql(EXACT_INVENTORY_CTE).contains("LATERAL"));
        assert!(!metadata_plan.contains("system_cve_justifications"));
        assert!(!metadata_plan.contains("poam_"));
        assert!(page_plan.contains("Limit"));
        assert!(page_plan.contains("system_cve_justifications"));
        assert!(
            metadata_plan_elapsed < Duration::from_secs(10)
                && page_plan_elapsed < Duration::from_secs(10),
            "representative inventory plans must each execute within 10 seconds"
        );

        let legacy_complete = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: MAX_SYSTEM_CVE_INVENTORY_ROWS,
                ..default_request.clone()
            },
        )
        .await
        .expect("bounded complete page should load");
        assert!(
            legacy_complete.has_more,
            "the complete compatibility response must retain its fixed bound"
        );

        let mut request = SystemCveInventoryPageRequest {
            limit: 500,
            ..default_request.clone()
        };
        let mut identities = Vec::new();
        let mut page_count = 0;
        loop {
            let page = fetch_system_cve_inventory_page(&pool, system.id, &request)
                .await
                .expect("inventory page should load");
            page_count += 1;
            assert_eq!(page.metadata.total_findings, 1315);
            assert_eq!(page.metadata.total_cves, 1315);
            assert_eq!(page.metadata.total_packages, 1315);
            assert_eq!(page.metadata.severity.critical, 10);
            assert_eq!(page.metadata.severity.medium, 1305);
            identities.extend(
                page.rows
                    .iter()
                    .map(|row| (row.cve_id.clone(), row.canonical_package_name.clone())),
            );
            if !page.has_more {
                assert!(page.next_cursor.is_none());
                assert_eq!(page.rows.len(), 315);
                break;
            }
            assert_eq!(page.rows.len(), 500);
            request.after = page.next_cursor;
        }
        assert_eq!(page_count, 3);
        assert_eq!(identities.len(), 1315);
        assert!(identities.windows(2).all(|pair| pair[0] < pair[1]));
        let unique = identities.iter().collect::<BTreeSet<_>>();
        assert_eq!(unique.len(), identities.len());

        let filtered = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest::from_params(SystemCveInventoryParams {
                q: Some("  CVE-2098-0001  ".into()),
                severity: Some("critical,high".into()),
                status: Some("fix_available".into()),
                target: Some("exact_derivation".into()),
                target_id: Some(legacy_derivation_id.to_string()),
                ..SystemCveInventoryParams::default()
            })
            .expect("filters should validate"),
        )
        .await
        .expect("filtered inventory should load");
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.rows[0].cve_id, "CVE-2098-0001");
        assert_eq!(filtered.metadata.total_findings, 1);
        assert_eq!(filtered.metadata.total_cves, 1);
        assert_eq!(filtered.metadata.total_packages, 1);
        assert_eq!(filtered.metadata.severity.critical, 1);

        let first_page = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: 1,
                ..default_request.clone()
            },
        )
        .await
        .expect("cursor fixture page should load");
        let stable_revision = first_page.inventory_revision.clone();
        let cursor = first_page.next_cursor.expect("first page should continue");
        let malformed = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some("not-a-cursor".into()),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("malformed cursor must fail");
        assert_eq!(
            system_cve_inventory_page_error(&malformed),
            Some(&SystemCveInventoryPageError::InvalidCursor)
        );
        sqlx::query("UPDATE cves SET description='changed between pages' WHERE id='CVE-2098-0001'")
            .execute(&pool)
            .await
            .expect("display metadata change should persist");
        let changed_display = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor.clone()),
                ..default_request.clone()
            },
        )
        .await
        .expect("display metadata must not invalidate membership pagination");
        assert_eq!(changed_display.inventory_revision, stable_revision);
        let justification_user = inventory_test_user(&pool, "operator", true).await;
        sqlx::query(
            r#"INSERT INTO system_cve_justifications(
                 system_id,cve_id,category,reason,updated_by,updated_at)
               VALUES($1,'CVE-2098-0001','accepted_risk','test',$2,now())"#,
        )
        .bind(system.id)
        .bind(justification_user)
        .execute(&pool)
        .await
        .expect("justification should persist");
        let changed_justification = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor.clone()),
                ..default_request.clone()
            },
        )
        .await
        .expect("justification must not invalidate membership pagination");
        assert_eq!(changed_justification.inventory_revision, stable_revision);

        sqlx::query(
            "UPDATE derivations SET version='1.1' WHERE commit_id=$1 AND pname='overflow-package-2'",
        )
        .bind(commit_id)
        .execute(&pool)
        .await
        .expect("search field change should persist");
        let changed_search = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("search field change must invalidate membership pagination");
        assert_eq!(
            system_cve_inventory_page_error(&changed_search),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );

        let cursor = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: 1,
                ..default_request.clone()
            },
        )
        .await
        .expect("replacement cursor page should load")
        .next_cursor
        .expect("replacement page should continue");
        sqlx::query(
            "UPDATE derivations SET pname='renamed-package-3' WHERE commit_id=$1 AND pname='overflow-package-3'",
        )
        .bind(commit_id)
        .execute(&pool)
        .await
        .expect("stable identity change should persist");
        let changed_identity = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("stable identity change must invalidate membership pagination");
        assert_eq!(
            system_cve_inventory_page_error(&changed_identity),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );

        let cursor = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: 1,
                ..default_request.clone()
            },
        )
        .await
        .expect("identity replacement cursor page should load")
        .next_cursor
        .expect("identity replacement page should continue");
        sqlx::query("UPDATE cves SET cvss_v3_score=8.0 WHERE id='CVE-2098-0003'")
            .execute(&pool)
            .await
            .expect("severity change should persist");
        let changed_severity = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("severity change must invalidate membership pagination");
        assert_eq!(
            system_cve_inventory_page_error(&changed_severity),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );

        let cursor = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: 1,
                ..default_request.clone()
            },
        )
        .await
        .expect("severity replacement cursor page should load")
        .next_cursor
        .expect("severity replacement page should continue");
        sqlx::query(
            "UPDATE package_vulnerabilities SET fixed_version='2.0' WHERE cve_id='CVE-2098-0003'",
        )
        .execute(&pool)
        .await
        .expect("fix availability change should persist");
        let changed_fix_status = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("fix availability change must invalidate membership pagination");
        assert_eq!(
            system_cve_inventory_page_error(&changed_fix_status),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );

        let cursor = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                limit: 1,
                ..default_request.clone()
            },
        )
        .await
        .expect("fix-status replacement cursor page should load")
        .next_cursor
        .expect("fix-status replacement page should continue");
        let filter_mismatch = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor.clone()),
                severities: vec!["critical".into()],
                ..default_request.clone()
            },
        )
        .await
        .expect_err("filter-bound cursor must reject changed filters");
        assert_eq!(
            system_cve_inventory_page_error(&filter_mismatch),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );
        let other_suffix = Uuid::new_v4().simple().to_string();
        let (other_system, _) = inventory_test_system(&pool, &other_suffix).await;
        let cross_system = fetch_system_cve_inventory_page(
            &pool,
            other_system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor.clone()),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("cross-system cursor must not be accepted");
        // `default_request`'s `ExactDerivation` selection names a derivation
        // whose `derivation_name` matches only the original system's
        // configuration/hostname. For `other_system`, target resolution
        // therefore fails closed before the cursor is even inspected. This is
        // an equally non-disclosing rejection; the earlier `Current`-only test
        // observed `InventoryChanged` instead because Current always resolves
        // relative to the requesting system's own identity.
        assert_eq!(
            system_cve_inventory_page_error(&cross_system),
            Some(&SystemCveInventoryPageError::TargetUnavailable)
        );
        sqlx::query(
            r#"INSERT INTO cve_scans(
                 derivation_id,scanner_name,scanner_version,status,completed_at)
               SELECT derivation_id,'legacy-scanner','1.0','completed',now()+interval '1 minute'
               FROM cve_scans WHERE id=$1"#,
        )
        .bind(scan_id)
        .execute(&pool)
        .await
        .expect("newer legacy scan should persist");
        let stale = fetch_system_cve_inventory_page(
            &pool,
            system.id,
            &SystemCveInventoryPageRequest {
                after: Some(cursor),
                ..default_request.clone()
            },
        )
        .await
        .expect_err("source-bound cursor must reject a newer selected scan");
        assert_eq!(
            system_cve_inventory_page_error(&stale),
            Some(&SystemCveInventoryPageError::InventoryChanged)
        );
    }

    // ── Live DB tests (require running PostgreSQL with migrations applied) ──

    #[tokio::test]
    #[ignore = "requires test database"]
    async fn fetch_cve_list_no_filters_returns_ok() {
        let pool = crate::config::db_pool().await.expect("test db pool");
        let result = fetch_cve_list(&pool, &CveReadScope::All, &CveFilters::default()).await;
        assert!(result.is_ok(), "error: {:?}", result.err());
    }

    #[tokio::test]
    #[ignore = "requires test database"]
    async fn fetch_cve_fleet_stats_returns_ok() {
        let pool = crate::config::db_pool().await.expect("test db pool");
        let result = fetch_cve_fleet_stats(&pool, &CveReadScope::All).await;
        assert!(result.is_ok(), "error: {:?}", result.err());
    }

    #[tokio::test]
    #[ignore = "requires test database"]
    async fn fetch_cve_list_severity_filter_constrains_results() {
        let pool = crate::config::db_pool().await.expect("test db pool");
        let f = CveFilters {
            severity: Some("critical".to_string()),
            ..Default::default()
        };
        let result = fetch_cve_list(&pool, &CveReadScope::All, &f)
            .await
            .expect("query failed");
        for cve in &result {
            assert_eq!(
                cve.severity.to_uppercase(),
                "CRITICAL",
                "expected only CRITICAL cves, got: {:?}",
                cve.severity
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires test database"]
    async fn fetch_cve_list_limit_respected() {
        let pool = crate::config::db_pool().await.expect("test db pool");
        let f = CveFilters {
            limit: Some(5),
            ..Default::default()
        };
        let result = fetch_cve_list(&pool, &CveReadScope::All, &f)
            .await
            .expect("query failed");
        assert!(
            result.len() <= 5,
            "expected at most 5 results, got {}",
            result.len()
        );
    }
}
