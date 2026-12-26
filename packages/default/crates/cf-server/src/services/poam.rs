//! Implements POA&M lifecycle, authorization, and evidence services.
//!
//! This module validates actor scope and lifecycle transitions before invoking
//! persistence queries. Mutations record activity and audit events in the same
//! transaction. Verification and closure bind results to exact current policy
//! evidence so stale observations cannot close a POA&M.
//!
//! Restricted credentials are accepted only by `system_cve_triage_detail`,
//! `fleet_cve_batch_detail`, `cve_relationships`, and
//! `cve_relationships_for_rows` (including its transaction helper). Each returns
//! both CVE and POA&M metadata and requires audience `mcp` or `api`,
//! `cves:read`, and `poams:read`. Each endpoint admits only its own audience
//! before it calls these reads (`/mcp`: `mcp`; REST: `api`).
//! `restricted_detail` accepts only restricted credentials, requires audience
//! `mcp` or `api` and `poams:read`, and returns a complete POA&M only when every subject is in the
//! effective environments.
//! Other public reads require a browser session until safe MCP projections are
//! implemented.
//!
//! Restricted credentials can mutate only through [`restricted_progress`]
//! (scope `poams:write`) and [`restricted_verify`] (scope `poams:verify`),
//! and only with audience `mcp`; an `api` token can never mutate.
//! Each one revalidates the owner row, the token row, the scope and the owner
//! roles and memberships in the mutation transaction, never acts as Admin, and
//! requires every POA&M subject in the effective environments. Their activity
//! and audit rows record the access token id. Every other mutation rejects
//! restricted credentials.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::models::{
    CveAffectedEnvironment, CveAffectedSystemDetail, CveBatchAppliedPair, CveBatchDetailState,
    CveBatchDisposition, CveBatchEnvironmentSummary, CveBatchExistingState, CveBatchPairIdentity,
    CveBatchScheduleGrouping, CveBatchUnavailableReason, CveDispositionActor,
    CveEnvironmentDisposition, CveEnvironmentTriageAction, CveTriageConflictSubject,
    FleetCveBatchDetailItem, FleetCveBatchDetailRequest, FleetCveBatchDetailResponse,
    FleetCveBatchTriageRequest, FleetCveBatchTriageResponse, FleetCveDetail,
    FleetCveInventorySection, FleetCvePoamRequest, FleetCveTriageRequest, FleetCveTriageResponse,
    FleetCveTriageRollup, ScheduledPoamMetadata, SystemCveBatchTriageRequest,
    SystemCveEffectiveDispositionSource, SystemCveInventoryAuthority, SystemCveTriageAction,
    SystemCveTriageDetail, SystemCveTriageRequest, SystemCveTriageResponse, SystemCveTriageScope,
    SystemCveTriageScopeChoice, SystemCveTriageScopeKind,
};
use crate::compliance::canonical::semantic_digest;
use crate::compliance::resolver::{
    EffectivePolicy, ResolutionOutcome, resolve_system_effective_policies_in_tx,
    resolve_systems_effective_policies_in_tx,
};
use crate::models::auth_identity::AuthRole;
use crate::models::poam::*;
use crate::queries::compliance::{
    CveObservationValues, cve_observation_reference, nix_policy_observation_reference,
    nix_policy_result,
};
use crate::queries::poam::{self, insert_activity_and_audit};
use crate::services::composite_enforcement::{
    PersistedAssessmentIdentity, PersistedRuleIdentity,
    assessment_matches_current_assignment_epoch_in_tx, select_current_remediation_assessments,
};

/// Provides the current time used by POA&M lifecycle decisions.
pub trait PoamClock: Send + Sync {
    /// Returns the current UTC timestamp.
    fn now(&self) -> DateTime<Utc>;
    /// Returns the current UTC calendar date.
    fn today(&self) -> NaiveDate {
        self.now().date_naive()
    }
}

/// Provides production UTC time for POA&M operations.
pub struct SystemClock;
const MAX_POAM_RELATIONSHIPS: i64 = 100;
const LEGACY_RELATIONSHIP_HISTORY_LIMIT: i64 = 100;
const MAX_SHORT_TEXT_BYTES: usize = 256;
const MAX_SEARCH_BYTES: usize = 256;
const MAX_NOTE_BYTES: usize = 4_096;
const MAX_PLAN_BYTES: usize = 16_384;
const MAX_CANDIDATES_SCANNED: i64 = 1_000;
const MAX_CVE_RELATIONSHIP_ROWS: usize = 1_000;
const MAX_RESOLVER_FINDINGS: usize = 1_000;
const MAX_ROLLUP_POAMS: i64 = 1_000;
const MAX_ASSIGNEE_CATALOG_ITEMS: i64 = 1_000;
const MAX_FLEET_CVE_ENVIRONMENTS: usize = 100;
const MAX_FLEET_CVE_SUBJECTS: usize = 1_000;
const MAX_FLEET_CVE_CONFLICTS: usize = 100;
// INVARIANT: This bound follows the project's conventional bulk-action page
// size (see `MAX_POAM_RELATIONSHIPS`, `MAX_FLEET_CVE_ENVIRONMENTS`, and the
// Web UI's `MAX_BULK_PLANS`). A caller that needs more identities must submit
// additional bounded batches rather than receive a silently truncated one.
const MAX_FLEET_CVE_BATCH_IDENTITIES: usize = 100;
const RECONCILIATION_PAGE_SIZE: i64 = 16;
const RECONCILIATION_SUBJECT_LIMIT: usize = 100;
impl PoamClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Describes the authenticated actor and authorization scope for an operation.
#[derive(Debug, Clone)]
pub struct PoamActor {
    /// Preserves the original credential channel and immutable grant on refresh.
    pub credential: crate::auth::authorization::CredentialIdentity,
    /// Identifies the user recorded on mutations and audit events.
    pub user_id: Uuid,
    /// Contains the stable user identifier recorded in administrative audits.
    pub identifier: String,
    /// Indicates an effective browser Admin bypass; always false after a
    /// restricted credential refresh, including for an Admin owner.
    pub is_admin: bool,
    /// Indicates whether the actor may mutate POA&M resources.
    pub can_mutate: bool,
    /// Lists effective environments, intersected with the original grant on
    /// restricted credential refresh. Empty never means all environments.
    pub environment_ids: Vec<Uuid>,
    /// Identifies the request origin recorded with audit events, when available.
    pub request_origin: Option<String>,
}

impl PoamActor {
    /// Returns the public id of the acting access token, or `None` for a
    /// browser session. Activity, audit and verification rows record it.
    pub fn access_token_id(&self) -> Option<Uuid> {
        match &self.credential {
            crate::auth::authorization::CredentialIdentity::BrowserSession => None,
            crate::auth::authorization::CredentialIdentity::Restricted(grant) => {
                Some(grant.token_id())
            }
        }
    }
}

/// Represents an expected POA&M service failure.
#[derive(Debug)]
pub enum PoamError {
    /// Indicates that the resource is absent or hidden by actor scope.
    NotFound,
    /// Indicates that the actor lacks permission for the operation.
    Forbidden,
    /// Contains a stable code and message for invalid request data.
    Validation(&'static str, String),
    /// Contains a stable code and message for a lifecycle or revision conflict.
    Conflict(&'static str, String),
    /// Contains a stable conflict code, message, and bounded conflict details.
    ConflictDetails(&'static str, String, Value),
    /// Contains a stable code, message, and optional evidence for a failed
    /// operation precondition.
    Precondition(&'static str, String, Option<Value>),
    /// Wraps an unexpected persistence or internal data error.
    Database(anyhow::Error),
}

impl From<sqlx::Error> for PoamError {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value.into())
    }
}
impl From<anyhow::Error> for PoamError {
    fn from(value: anyhow::Error) -> Self {
        Self::Database(value)
    }
}

fn db_conflict(error: &sqlx::Error) -> Option<PoamError> {
    let constraint = error.as_database_error()?.constraint()?;
    match constraint {
        "poam_finding_links_one_active_remediation"
        | "poam_cve_finding_links_one_active_remediation"
        | "poam_configuration_cve_findings_cve_finding_id_key" => Some(PoamError::Conflict(
            "finding_already_managed",
            "The finding already has an active remediation".into(),
        )),
        "poam_configuration_remediation_conflict" => Some(configuration_remediation_conflict()),
        "poam_configuration_head_baseline" => Some(configuration_head_changed()),
        "poam_configuration_runtime_available" => Some(PoamError::Conflict(
            "runtime_evidence_available",
            "Current runtime evidence became available; retry creation".into(),
        )),
        "finding_waivers_one_accepted" => Some(PoamError::Conflict(
            "accepted_waiver_exists",
            "The finding already has an accepted waiver".into(),
        )),
        _ => None,
    }
}

async fn begin_serializable(pool: &PgPool) -> Result<Transaction<'_, Postgres>, PoamError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn poam_finding_keys(pool: &PgPool, id: Uuid) -> Result<Vec<(Uuid, Uuid, Uuid)>, PoamError> {
    Ok(sqlx::query_as(
        r#"SELECT f.id,f.system_id,f.policy_lineage_id
           FROM poam_finding_links link
           JOIN poam_findings f ON f.id=link.finding_id
           WHERE link.poam_id=$1 AND link.retired_at IS NULL
           ORDER BY f.system_id,f.policy_lineage_id"#,
    )
    .bind(id)
    .fetch_all(pool)
    .await?)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct CveFindingKey {
    id: Uuid,
    system_id: Uuid,
    canonical_cve_id: String,
    canonical_package_name: String,
}

async fn poam_cve_finding_keys(pool: &PgPool, id: Uuid) -> Result<Vec<CveFindingKey>, PoamError> {
    Ok(sqlx::query_as(
        r#"SELECT finding.id,finding.system_id,finding.canonical_cve_id,
                  finding.canonical_package_name
           FROM poam_cve_finding_links link
           JOIN poam_cve_findings finding ON finding.id=link.cve_finding_id
           WHERE link.poam_id=$1 AND link.retired_at IS NULL
           ORDER BY finding.system_id,finding.canonical_cve_id,
                    finding.canonical_package_name,finding.id"#,
    )
    .bind(id)
    .fetch_all(pool)
    .await?)
}

async fn lock_cve_finding_keys_tx(
    tx: &mut Transaction<'_, Postgres>,
    findings: &[CveFindingKey],
) -> Result<(), PoamError> {
    if findings.is_empty() {
        return Ok(());
    }
    sqlx::query(
        r#"SELECT lock_poam_cve_finding_key(key.system_id,key.cve_id,key.package_name)
           FROM (
             SELECT DISTINCT input.system_id,input.cve_id,input.package_name
             FROM UNNEST($1::uuid[],$2::text[],$3::text[])
               input(system_id,cve_id,package_name)
             ORDER BY input.system_id,input.cve_id,input.package_name
           ) key"#,
    )
    .bind(findings.iter().map(|row| row.system_id).collect::<Vec<_>>())
    .bind(
        findings
            .iter()
            .map(|row| row.canonical_cve_id.as_str())
            .collect::<Vec<_>>(),
    )
    .bind(
        findings
            .iter()
            .map(|row| row.canonical_package_name.as_str())
            .collect::<Vec<_>>(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn lock_cve_keys_tx(
    tx: &mut Transaction<'_, Postgres>,
    findings: &[CveFindingKey],
) -> Result<(), PoamError> {
    if findings.is_empty() {
        return Ok(());
    }
    sqlx::query(
        r#"SELECT lock_poam_cve_key(key.cve_id)
           FROM (SELECT DISTINCT unnest($1::text[]) AS cve_id ORDER BY cve_id) key"#,
    )
    .bind(
        findings
            .iter()
            .map(|row| row.canonical_cve_id.as_str())
            .collect::<Vec<_>>(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn lock_policy_finding_keys_for_systems_tx(
    tx: &mut Transaction<'_, Postgres>,
    system_ids: &[Uuid],
) -> Result<(), PoamError> {
    if system_ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        r#"SELECT lock_poam_finding_key(key.system_id,key.policy_lineage_id)
           FROM (
             SELECT finding.system_id,finding.policy_lineage_id
             FROM poam_findings finding
             WHERE finding.system_id=ANY($1)
             ORDER BY finding.system_id,finding.policy_lineage_id
           ) key"#,
    )
    .bind(system_ids)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn actor_can_access_systems_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    system_ids: &[Uuid],
) -> Result<bool, PoamError> {
    if actor.is_admin {
        return Ok(true);
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM systems WHERE id=ANY($1) AND environment_id=ANY($2)",
    )
    .bind(system_ids)
    .bind(&actor.environment_ids)
    .fetch_one(&mut **tx)
    .await?;
    Ok(count == system_ids.iter().copied().collect::<BTreeSet<_>>().len() as i64)
}

async fn current_mutating_actor_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_actor: &PoamActor,
) -> Result<PoamActor, PoamError> {
    // SECURITY: Access-token actors must use
    // `current_restricted_mutating_actor_tx`, which validates the token row.
    require_browser_session(request_actor)?;
    // SECURITY: Lock the identity rows after domain writer locks. A revocation
    // that won the race becomes visible before authorization; a later
    // revocation waits and linearizes after this mutation.
    let user = sqlx::query_as::<_, (String, bool)>(
        "SELECT email,is_active FROM users WHERE id=$1 FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PoamError::Forbidden)?;
    if !user.1 {
        return Err(PoamError::Forbidden);
    }
    let roles = sqlx::query_scalar::<_, AuthRole>(
        "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    let is_admin = roles.contains(&AuthRole::Admin);
    let can_mutate = is_admin || roles.contains(&AuthRole::Operator);
    if !can_mutate {
        return Err(PoamError::Forbidden);
    }
    let environment_ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(PoamActor {
        credential: request_actor.credential.clone(),
        user_id: request_actor.user_id,
        identifier: user.0,
        is_admin,
        can_mutate,
        environment_ids,
        request_origin: request_actor.request_origin.clone(),
    })
}

/// Reauthorizes an access-token actor for one POA&M mutation.
///
/// The returned actor has `is_admin = false` and `can_mutate = true`. Its
/// environments are the token grant intersected with the owner's current
/// memberships (an Admin owner skips only the membership side) and with the
/// active environments. An empty set is valid; the caller's visibility check
/// then returns `NotFound`.
///
/// # Errors
///
/// Returns `Forbidden` for a browser session, a missing or inactive owner, a
/// missing, revoked, expired or foreign token, a token or grant without
/// `scope`, and an owner without Operator or Admin.
async fn current_restricted_mutating_actor_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_actor: &PoamActor,
    scope: &'static str,
) -> Result<PoamActor, PoamError> {
    let crate::auth::authorization::CredentialIdentity::Restricted(grant) =
        &request_actor.credential
    else {
        return Err(PoamError::Forbidden);
    };
    // CONCURRENCY: Lock order is owner row, token row, roles, memberships,
    // all `FOR SHARE`, after any domain writer locks and after
    // `lock_restricted_scope_environments_tx` and
    // `lock_poam_subject_systems_tx`. Token revoke and issue lock the owner
    // row and then the token row in the same order, and role or membership
    // writers lock the owner row `FOR UPDATE`. A revocation or grant change
    // that committed first is visible here; a later one waits for this
    // transaction and linearizes after the mutation.
    let user = sqlx::query_as::<_, (String, bool)>(
        "SELECT email,is_active FROM users WHERE id=$1 FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PoamError::Forbidden)?;
    if !user.1 {
        return Err(PoamError::Forbidden);
    }
    // SECURITY: The token row is the revocation authority. The admitted grant
    // is not proof that the token is still live at mutation time.
    let token_live = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT id FROM api_access_tokens
           WHERE id=$1 AND user_id=$2 AND audience='mcp' AND revoked_at IS NULL
             AND expires_at>clock_timestamp()
           FOR SHARE"#,
    )
    .bind(grant.token_id())
    .bind(request_actor.user_id)
    .fetch_optional(&mut **tx)
    .await?
    .is_some();
    let scope_granted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM api_access_token_scopes WHERE token_id=$1 AND scope=$2)",
    )
    .bind(grant.token_id())
    .bind(scope)
    .fetch_one(&mut **tx)
    .await?;
    if !token_live || !scope_granted {
        return Err(PoamError::Forbidden);
    }
    let roles = sqlx::query_scalar::<_, AuthRole>(
        "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    let owner_is_admin = roles.contains(&AuthRole::Admin);
    if !owner_is_admin && !roles.contains(&AuthRole::Operator) {
        return Err(PoamError::Forbidden);
    }
    let memberships = sqlx::query_scalar::<_, Uuid>(
        "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id FOR SHARE",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    // SECURITY: The grant check repeats audience, expiry and scope against the
    // immutable admitted grant and intersects its environments. Admin removes
    // only the membership side, never the grant side.
    let granted = request_actor
        .credential
        .reading_environments(
            crate::auth::authorization::MCP_AUDIENCE,
            owner_is_admin,
            memberships,
            &[scope],
            Utc::now(),
        )
        .ok_or(PoamError::Forbidden)?;
    // SECURITY: A deactivated environment grants nothing. NULL `is_active` is
    // treated as inactive, as in `restricted_detail`. The caller locked every
    // granted environment row before this statement, so this new READ
    // COMMITTED snapshot includes a deactivation that committed while the
    // lock waited, and no deactivation can commit until this transaction ends.
    let environment_ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM environments WHERE id=ANY($1) AND COALESCE(is_active,false) ORDER BY id",
    )
    .bind(&granted)
    .fetch_all(&mut **tx)
    .await?;
    Ok(PoamActor {
        credential: request_actor.credential.clone(),
        user_id: request_actor.user_id,
        identifier: user.0,
        is_admin: false,
        can_mutate: true,
        environment_ids,
        request_origin: request_actor.request_origin.clone(),
    })
}

// CONCURRENCY: A restricted POA&M write locks its authorization scope in this
// order, and every step is optional only where noted:
//
// 1. canonical CVE advisory keys (verification only);
// 2. every environment of the admitted grant, `FOR SHARE`, in id order
//    (`lock_restricted_scope_environments_tx`);
// 3. system, policy-finding and CVE-finding advisory keys (verification
//    only);
// 4. every subject system of the POA&M, `FOR SHARE`, in id order
//    (`lock_poam_subject_systems_tx`);
// 5. owner, token, roles and memberships, `FOR SHARE`
//    (`current_restricted_mutating_actor_tx`);
// 6. the POA&M row `FOR UPDATE` (`lock_mutable_poam`).
//
// This is the order of the writers that change the scope. A system move
// (`update_system_handler`) locks CVE keys, then source and destination
// environments `FOR UPDATE` in id order, then the system advisory key and
// finding keys, then the system row `FOR UPDATE`, then the user `FOR SHARE`.
// Fleet triage, CVE acceptance renewal and scheduled-disposition
// reconciliation lock environments `FOR UPDATE` before systems. Those
// writers, `reopen` and `validate_cve_create_context_tx` lock systems before
// the actor and the POA&M row. Scan admission locks the environment and then
// the system `FOR SHARE`.
// Environment deletion is one DELETE that locks the environment row before
// its cascades reach memberships. The system metadata trigger only try-locks
// advisory keys and never waits. Because each transaction acquires these
// resources in the same relative order, no wait-for cycle can form.
//
// The environment `is_active` check and the POA&M visibility check run in
// statements after steps 2 and 4. Under READ COMMITTED they therefore observe
// a deactivation or a system move that committed while a lock waited, and no
// such change can commit before this transaction ends.

/// Locks every environment row of a restricted grant `FOR SHARE`.
///
/// The set is the admitted grant without the membership filter, so it is a
/// superset of every effective environment set that the later actor refresh
/// can compute. A browser session, or a grant that cannot use `scope`, locks
/// nothing; the actor refresh then returns `Forbidden`.
async fn lock_restricted_scope_environments_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_actor: &PoamActor,
    scope: &'static str,
) -> Result<(), PoamError> {
    if request_actor.credential.is_browser_session() {
        return Ok(());
    }
    // This function only takes locks; it authorizes nothing. The grant's own
    // read audience locks the environments of an `api` grant for
    // `restricted_detail` too. Mutations authorize separately and require
    // `mcp` (`current_restricted_mutating_actor_tx`).
    let granted = request_actor
        .credential
        .reading_environments(
            restricted_read_audience(&request_actor.credential),
            true,
            Vec::new(),
            &[scope],
            Utc::now(),
        )
        .unwrap_or_default();
    sqlx::query("SELECT id FROM environments WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(&granted)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Returns the systems whose environment decides restricted POA&M
/// visibility: every current and retired policy and exact-CVE subject, the
/// planning subject, and every directly assigned system. Environment-scoped
/// assignments depend on the environment row locked at step 2.
async fn poam_subject_system_ids_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<BTreeSet<Uuid>, PoamError> {
    let ids = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT finding.system_id FROM poam_finding_links link
           JOIN poam_findings finding ON finding.id=link.finding_id
           WHERE link.poam_id=$1
           UNION
           SELECT link.system_id FROM poam_cve_finding_links link WHERE link.poam_id=$1
           UNION
           SELECT system_id FROM poam_configuration_cve_findings WHERE poam_id=$1
           UNION
           SELECT assignment.system_id FROM poam_assignment_references reference
           JOIN compliance_bundle_assignment_versions version
             ON version.id=reference.assignment_version_id
           JOIN compliance_bundle_assignments assignment ON assignment.id=version.assignment_id
           WHERE reference.poam_id=$1 AND assignment.system_id IS NOT NULL"#,
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Locks every subject system row of POA&M `id` `FOR SHARE` in id order and
/// returns the locked set.
///
/// The set is read before the POA&M row lock. The caller must pass the result
/// to [`require_locked_subject_systems_tx`] after it locks the POA&M row.
///
/// SECURITY: This runs before the actor refresh and returns nothing to the
/// caller. An unauthorized request only takes short `FOR SHARE` locks and
/// then fails with the same result as before.
async fn lock_poam_subject_systems_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<BTreeSet<Uuid>, PoamError> {
    let ids = poam_subject_system_ids_tx(tx, id).await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(ids.iter().copied().collect::<Vec<_>>())
        .execute(&mut **tx)
        .await?;
    Ok(ids)
}

/// Requires that the POA&M has no subject system outside `locked`.
///
/// A link that committed after [`lock_poam_subject_systems_tx`] can add an
/// unlocked subject. Locking it after the POA&M row would invert the lock
/// order, so the request fails instead and the caller retries.
///
/// # Errors
///
/// Returns `Conflict` with `concurrent_finding_change` when a subject system
/// is not in `locked`.
async fn require_locked_subject_systems_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    locked: &BTreeSet<Uuid>,
) -> Result<(), PoamError> {
    if poam_subject_system_ids_tx(tx, id).await?.is_subset(locked) {
        Ok(())
    } else {
        Err(PoamError::Conflict(
            "concurrent_finding_change",
            "The POA&M subject set changed; retry the request".into(),
        ))
    }
}

async fn current_reading_actor_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_actor: &PoamActor,
) -> Result<PoamActor, PoamError> {
    // These four readers all return CVE and POA&M relationship metadata, so
    // both scopes are required, not a union of unrelated read capabilities.
    current_reading_actor_for_scopes_tx(tx, request_actor, &["cves:read", "poams:read"]).await
}

/// Returns the audience that a restricted read refresh accepts.
///
/// Reads accept both bearer audiences because each endpoint admits only its
/// own before it calls a service: `/mcp` admits `mcp` and the REST admission
/// (`auth::api_token`) admits `api`. Every other value maps to `mcp`, which
/// such a grant does not match, so the refresh fails closed. Mutations never
/// use this function; they require `mcp`.
fn restricted_read_audience(
    credential: &crate::auth::authorization::CredentialIdentity,
) -> &'static str {
    use crate::auth::authorization::{API_AUDIENCE, CredentialIdentity, MCP_AUDIENCE};
    match credential {
        CredentialIdentity::Restricted(grant) if grant.audience() == Some(API_AUDIENCE) => {
            API_AUDIENCE
        }
        _ => MCP_AUDIENCE,
    }
}

// SECURITY: `required_scopes` must list every scope needed by the response
// that the caller builds with the returned actor. A restricted credential is
// never refreshed into a browser Admin bypass or a mutating actor.
async fn current_reading_actor_for_scopes_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_actor: &PoamActor,
    required_scopes: &[&str],
) -> Result<PoamActor, PoamError> {
    let user = sqlx::query_as::<_, (String, bool)>("SELECT email,is_active FROM users WHERE id=$1")
        .bind(request_actor.user_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(PoamError::Forbidden)?;
    if !user.1 {
        return Err(PoamError::Forbidden);
    }
    let roles = sqlx::query_scalar::<_, AuthRole>(
        "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    let is_admin = roles.contains(&AuthRole::Admin);
    let can_mutate = is_admin || roles.contains(&AuthRole::Operator);
    if !is_admin && !can_mutate && !roles.contains(&AuthRole::Viewer) {
        return Err(PoamError::Forbidden);
    }
    let environment_ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id",
    )
    .bind(request_actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    let environment_ids = request_actor
        .credential
        .reading_environments(
            restricted_read_audience(&request_actor.credential),
            is_admin,
            environment_ids,
            required_scopes,
            Utc::now(),
        )
        .ok_or(PoamError::Forbidden)?;
    let browser = request_actor.credential.is_browser_session();
    // SECURITY: A deactivated environment grants a restricted credential
    // nothing, in this snapshot, even when the grant and the owner still name
    // it. NULL `is_active` counts as inactive, as in token admission. Browser
    // reads are unchanged.
    let environment_ids = if browser {
        environment_ids
    } else {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM environments
             WHERE id=ANY($1) AND COALESCE(is_active,false) ORDER BY id",
        )
        .bind(&environment_ids)
        .fetch_all(&mut **tx)
        .await?
    };
    Ok(PoamActor {
        credential: request_actor.credential.clone(),
        user_id: request_actor.user_id,
        identifier: user.0,
        is_admin: is_admin && browser,
        can_mutate: can_mutate && browser,
        environment_ids,
        request_origin: request_actor.request_origin.clone(),
    })
}

async fn require_visible(pool: &PgPool, actor: &PoamActor, poam_id: Uuid) -> Result<(), PoamError> {
    require_browser_session(actor)?;
    if poam::poam_visible(pool, poam_id, actor.is_admin, &actor.environment_ids).await? {
        Ok(())
    } else {
        Err(PoamError::NotFound)
    }
}

// SECURITY: Existing browser drawers can load plan text through a scoped
// disposition. Restricted reads must deny the entire response if that plan has
// hidden current or recorded subjects; no safe partial projection exists yet.
async fn require_restricted_poam_visibility_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    ids: &[Uuid],
) -> Result<(), PoamError> {
    if actor.credential.is_browser_session() || ids.is_empty() {
        return Ok(());
    }
    let hidden: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (
          SELECT 1 FROM unnest($1::uuid[]) requested(id)
          WHERE NOT poam_visible_to_environments(requested.id,$2)
          UNION ALL
          SELECT 1 FROM poam_finding_links link
          JOIN poam_findings finding ON finding.id=link.finding_id
          JOIN systems system ON system.id=finding.system_id
          WHERE link.poam_id=ANY($1)
            AND NOT COALESCE(system.environment_id=ANY($2),false)
          UNION ALL
          SELECT 1 FROM poam_cve_finding_links link
          JOIN systems system ON system.id=link.system_id
          WHERE link.poam_id=ANY($1)
            AND NOT COALESCE(system.environment_id=ANY($2),false)
        )"#,
    )
    .bind(ids)
    .bind(&actor.environment_ids)
    .fetch_one(&mut **tx)
    .await?;
    if hidden {
        Err(PoamError::NotFound)
    } else {
        Ok(())
    }
}

async fn require_restricted_disposition_visibility_tx<'a>(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    dispositions: impl Iterator<Item = &'a CveEnvironmentDisposition>,
) -> Result<(), PoamError> {
    let ids = dispositions
        .filter_map(|disposition| match disposition {
            CveEnvironmentDisposition::Scheduled { poam_id, .. } => Some(*poam_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    require_restricted_poam_visibility_tx(tx, actor, &ids).await
}

fn require_mutator(actor: &PoamActor) -> Result<(), PoamError> {
    require_browser_session(actor)?;
    if actor.can_mutate {
        Ok(())
    } else {
        Err(PoamError::Forbidden)
    }
}

/// Rejects restricted credentials on paths without a safe MCP representation.
///
/// # Errors
/// Returns `Forbidden` for every restricted credential, regardless of its role.
pub(crate) fn require_browser_session(actor: &PoamActor) -> Result<(), PoamError> {
    if actor.credential.is_browser_session() {
        Ok(())
    } else {
        Err(PoamError::Forbidden)
    }
}

fn page_bounds(limit: Option<i64>, offset: Option<i64>) -> Result<(i64, i64), PoamError> {
    let limit = limit.unwrap_or(25);
    let offset = offset.unwrap_or(0);
    if !(1..=100).contains(&limit) {
        return Err(PoamError::Validation(
            "invalid_limit",
            "limit must be between 1 and 100".into(),
        ));
    }
    if !(0..=10_000).contains(&offset) {
        return Err(PoamError::Validation(
            "invalid_offset",
            "offset must be between 0 and 10000".into(),
        ));
    }
    Ok((limit, offset))
}

fn relationship_page_bounds(
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<Option<(i64, i64)>, PoamError> {
    match (limit, offset) {
        // COMPATIBILITY: Deployed clients can omit pagination parameters. Keep
        // that request valid, but use the response's existing continuation
        // metadata so legacy requests cannot expand without a resource bound.
        (None, None) => Ok(Some((LEGACY_RELATIONSHIP_HISTORY_LIMIT, 0))),
        (None, Some(_)) => Err(PoamError::Validation(
            "invalid_relationship_pagination",
            "history_offset requires history_limit".into(),
        )),
        (Some(limit), offset) => page_bounds(Some(limit), offset).map(Some),
    }
}

fn validate_text_length(
    value: &str,
    max: usize,
    code: &'static str,
    field: &str,
) -> Result<(), PoamError> {
    if value.len() > max {
        return Err(PoamError::Validation(
            code,
            format!("{field} must not exceed {max} bytes"),
        ));
    }
    Ok(())
}

fn normalized_search(value: &mut Option<String>) {
    *value = value
        .take()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
}

#[derive(Debug)]
struct ResolvedAssignee {
    owner: String,
    kind: Option<&'static str>,
    user_id: Option<Uuid>,
    group_name: Option<String>,
}

fn normalize_oidc_group_name(value: &str) -> Result<String, PoamError> {
    // COMPATIBILITY: This is the same normalization and accepted character set
    // as the administrative OIDC group-mapping API.
    let normalized = value.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(PoamError::Validation(
            "invalid_assignee_group",
            "Group name is required".into(),
        ));
    }
    if normalized.len() > 128 {
        return Err(PoamError::Validation(
            "invalid_assignee_group",
            "Group name must be 128 characters or fewer".into(),
        ));
    }
    if !normalized
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/'))
    {
        return Err(PoamError::Validation(
            "invalid_assignee_group",
            "Group name may only contain letters, numbers, '-', '_', '.', ':', '/'".into(),
        ));
    }
    Ok(normalized)
}

async fn resolve_assignee_tx(
    tx: &mut Transaction<'_, Postgres>,
    request: &PoamAssigneeRequest,
) -> Result<ResolvedAssignee, PoamError> {
    match request {
        PoamAssigneeRequest::User { user_id } => {
            let user = sqlx::query_as::<_, (Option<String>, Option<String>, String, String)>(
                r#"SELECT first_name,last_name,username,email FROM users
                   WHERE id=$1 AND is_active AND user_type='human'"#,
            )
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| {
                PoamError::Validation(
                    "invalid_assignee_user",
                    "Assignee user must exist and be an active human user".into(),
                )
            })?;
            let full_name = format!(
                "{} {}",
                user.0.as_deref().unwrap_or_default().trim(),
                user.1.as_deref().unwrap_or_default().trim()
            )
            .trim()
            .to_owned();
            let owner = if !full_name.is_empty() {
                full_name
            } else if !user.2.trim().is_empty() {
                user.2.trim().to_owned()
            } else {
                user.3.trim().to_owned()
            };
            Ok(ResolvedAssignee {
                owner,
                kind: Some("user"),
                user_id: Some(*user_id),
                group_name: None,
            })
        }
        PoamAssigneeRequest::OidcGroup { group_name } => {
            let group_name = normalize_oidc_group_name(group_name)?;
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM oidc_group_mappings WHERE group_name=$1)",
            )
            .bind(&group_name)
            .fetch_one(&mut **tx)
            .await?;
            if !exists {
                return Err(PoamError::Validation(
                    "invalid_assignee_group",
                    "Assignee group must have a current OIDC group mapping".into(),
                ));
            }
            Ok(ResolvedAssignee {
                owner: group_name.clone(),
                kind: Some("oidc_group"),
                user_id: None,
                group_name: Some(group_name),
            })
        }
        PoamAssigneeRequest::Unassigned => Ok(ResolvedAssignee {
            owner: String::new(),
            kind: None,
            user_id: None,
            group_name: None,
        }),
    }
}

/// Returns the bounded assignee catalog available to POA&M mutators.
///
/// # Errors
///
/// Returns [`PoamError::Forbidden`] when the actor cannot mutate POA&Ms. It
/// returns a database error when the catalog cannot be loaded.
pub async fn assignee_catalog(
    pool: &PgPool,
    actor: &PoamActor,
) -> Result<PoamAssigneeCatalog, PoamError> {
    require_mutator(actor)?;
    Ok(poam::assignee_catalog(pool, MAX_ASSIGNEE_CATALOG_ITEMS).await?)
}

async fn require_poam_contexts_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
) -> Result<(), PoamError> {
    if actor.is_admin {
        return Ok(());
    }
    let inaccessible: bool = sqlx::query_scalar("SELECT NOT poam_visible_to_environments($1,$2)")
        .bind(id)
        .bind(&actor.environment_ids)
        .fetch_one(&mut **tx)
        .await?;
    if inaccessible {
        Err(PoamError::NotFound)
    } else {
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct AssessmentContext {
    assessment_id: Uuid,
    finding_id: Uuid,
    system_id: Uuid,
    policy_lineage_id: Uuid,
    policy_version_id: Uuid,
    derivation_id: i32,
    overall_outcome: String,
    target_store_path: String,
    effective_config_digest: String,
    effective_config: Value,
}

#[derive(Debug)]
struct FindingActionContext {
    assessment_id: Option<Uuid>,
    finding_id: Uuid,
    system_id: Uuid,
    policy_lineage_id: Uuid,
    policy_version_id: Uuid,
    overall_outcome: String,
}

async fn finding_action_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    assessment_id: Option<Uuid>,
    finding_id: Option<Uuid>,
    observation: Option<&FindingObservationReference>,
) -> Result<(Uuid, Uuid), PoamError> {
    let key = match (assessment_id, finding_id, observation) {
        (Some(assessment_id), None, None) => assessment_finding_key_tx(tx, assessment_id)
            .await?
            .ok_or(PoamError::NotFound)?,
        (None, Some(finding_id), Some(_)) => {
            sqlx::query_as("SELECT system_id,policy_lineage_id FROM poam_findings WHERE id=$1")
                .bind(finding_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(PoamError::NotFound)?
        }
        _ => {
            return Err(PoamError::Validation(
                "invalid_finding_observation",
                "Provide either assessment_id or both finding_id and observation".into(),
            ));
        }
    };
    // SECURITY: Only stable finding metadata is read before authorization. The
    // caller cannot distinguish stale, invalid, or missing observation data for
    // a system outside the caller's environment scope.
    if !actor_can_access_systems_tx(tx, actor, &[key.0]).await? {
        return Err(PoamError::NotFound);
    }
    Ok(key)
}

async fn finding_action_context_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    assessment_id: Option<Uuid>,
    finding_id: Option<Uuid>,
    observation: Option<&FindingObservationReference>,
) -> Result<FindingActionContext, PoamError> {
    match (assessment_id, finding_id, observation) {
        (Some(assessment_id), None, None) => {
            let context = assessment_context_tx(tx, assessment_id)
                .await?
                .ok_or(PoamError::NotFound)?;
            if !actor_can_access_systems_tx(tx, actor, &[context.system_id]).await? {
                return Err(PoamError::NotFound);
            }
            validate_current_assessment_tx(tx, &context).await?;
            Ok(FindingActionContext {
                assessment_id: Some(assessment_id),
                finding_id: context.finding_id,
                system_id: context.system_id,
                policy_lineage_id: context.policy_lineage_id,
                policy_version_id: context.policy_version_id,
                overall_outcome: context.overall_outcome,
            })
        }
        (None, Some(finding_id), Some(observation)) => {
            legacy_finding_action_context_tx(tx, actor, finding_id, observation).await
        }
        _ => Err(PoamError::Validation(
            "invalid_finding_observation",
            "Provide either assessment_id or both finding_id and observation".into(),
        )),
    }
}

async fn legacy_finding_action_context_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    finding_id: Uuid,
    requested: &FindingObservationReference,
) -> Result<FindingActionContext, PoamError> {
    let (system_id, policy_lineage_id): (Uuid, Uuid) = sqlx::query_as(
        "SELECT system_id,policy_lineage_id FROM poam_findings WHERE id=$1 FOR SHARE",
    )
    .bind(finding_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    // SECURITY: Resolve policy and observation details only after the caller's
    // environment scope is known to include the finding's system.
    if !actor_can_access_systems_tx(tx, actor, &[system_id]).await? {
        return Err(PoamError::NotFound);
    }
    let ResolutionOutcome::Resolved(resolved) =
        resolve_system_effective_policies_in_tx(tx, system_id).await?
    else {
        return Err(PoamError::Precondition(
            "policy_conflict",
            "Current effective policy set has conflicts".into(),
            None,
        ));
    };
    let policy = resolved
        .policies
        .iter()
        .find(|policy| policy.policy_lineage_id == policy_lineage_id)
        .ok_or_else(|| {
            PoamError::Precondition(
                "stale_finding",
                "Finding policy is no longer effective for the system".into(),
                None,
            )
        })?;
    // SECURITY: Retained observations survive mode changes, but only a current
    // managed registration can authorize a runtime finding action.
    let deployed: Option<(i32, String, Value)> = sqlx::query_as(
        r#"SELECT derivation.id,deployed.store_path,derivation.policy_results
           FROM systems system
           JOIN LATERAL (
             SELECT state.store_path FROM view_agent_current_system_states state
             WHERE state.hostname=system.hostname AND state.store_path IS NOT NULL
               AND btrim(state.store_path)<>''
             ORDER BY state.timestamp DESC,state.id DESC LIMIT 1
           ) deployed ON true
           JOIN derivations derivation
             ON COALESCE(derivation.store_path,derivation.expected_store_path)=deployed.store_path
            AND derivation.derivation_type='nixos'
            WHERE system.id=$1 AND system.management_mode='managed'
           ORDER BY derivation.completed_at DESC NULLS LAST,derivation.id DESC LIMIT 1"#,
    )
    .bind(system_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (derivation_id, target_store_path, policy_results) = deployed.ok_or_else(|| {
        PoamError::Precondition(
            "stale_finding",
            "No current deployed policy observation exists".into(),
            None,
        )
    })?;
    let current = match requested.source {
        FindingObservationSource::NixPolicyResult => {
            if !matches!(
                policy.policy_type.as_str(),
                "require_packages" | "custom_check" | "require_cf_agent"
            ) {
                return Err(PoamError::Validation(
                    "invalid_finding_observation",
                    "Observation source does not match the policy type".into(),
                ));
            }
            let (passed, details) = nix_policy_result(
                &policy_results,
                Some(policy.policy_version_id),
                policy_lineage_id,
            )
            .map_err(|error| {
                PoamError::Precondition("invalid_finding_observation", error.to_string(), None)
            })?
            .ok_or_else(|| {
                PoamError::Precondition(
                    "stale_finding",
                    "The deployed evaluation has no current policy result".into(),
                    None,
                )
            })?;
            (
                nix_policy_observation_reference(
                    system_id,
                    policy_lineage_id,
                    policy.policy_version_id,
                    &resolved.effective_set_digest,
                    &semantic_digest(&policy.effective_config),
                    derivation_id,
                    &target_store_path,
                    passed,
                    details.as_deref(),
                ),
                if passed { "pass" } else { "fail" },
            )
        }
        FindingObservationSource::CveScan => {
            if policy.policy_type != "require_cve_check" {
                return Err(PoamError::Validation(
                    "invalid_finding_observation",
                    "Observation source does not match the policy type".into(),
                ));
            }
            let (scan_id, critical_count, high_count): (Uuid, i32, i32) = sqlx::query_as(
                r#"SELECT id,critical_count,high_count FROM cve_scans
                   WHERE derivation_id=$1 AND status='completed'
                   ORDER BY completed_at DESC NULLS LAST,id DESC LIMIT 1"#,
            )
            .bind(derivation_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| {
                PoamError::Precondition(
                    "stale_finding",
                    "The deployed derivation has no completed CVE scan".into(),
                    None,
                )
            })?;
            let max_critical = policy
                .effective_config
                .get("max_critical")
                .and_then(Value::as_i64)
                .unwrap_or(i64::MAX);
            let max_high = policy
                .effective_config
                .get("max_high")
                .and_then(Value::as_i64);
            let passed = i64::from(critical_count) <= max_critical
                && max_high.is_none_or(|max| i64::from(high_count) <= max);
            (
                cve_observation_reference(CveObservationValues {
                    system_id,
                    policy_lineage_id,
                    policy_version_id: policy.policy_version_id,
                    effective_set_digest: &resolved.effective_set_digest,
                    effective_config_digest: &semantic_digest(&policy.effective_config),
                    derivation_id,
                    target_store_path: &target_store_path,
                    scan_id,
                    critical_count,
                    high_count,
                    max_critical,
                    max_high,
                }),
                if passed { "pass" } else { "fail" },
            )
        }
    };
    if current.0 != *requested {
        return Err(PoamError::Precondition(
            "stale_finding",
            "Observation was superseded by newer authoritative evidence".into(),
            None,
        ));
    }
    Ok(FindingActionContext {
        assessment_id: None,
        finding_id,
        system_id,
        policy_lineage_id,
        policy_version_id: policy.policy_version_id,
        overall_outcome: current.1.to_string(),
    })
}

async fn assessment_context_tx(
    tx: &mut Transaction<'_, Postgres>,
    assessment_id: Uuid,
) -> Result<Option<AssessmentContext>, PoamError> {
    Ok(sqlx::query_as::<_, AssessmentContext>(
        r#"
        SELECT a.id AS assessment_id, f.id AS finding_id, a.system_id,
               a.policy_lineage_id, a.policy_version_id, a.derivation_id,
               a.overall_outcome,
               a.target_store_path,
               a.effective_config_digest, a.effective_config
        FROM composite_policy_assessments a
        JOIN poam_findings f ON f.system_id=a.system_id AND f.policy_lineage_id=a.policy_lineage_id
        WHERE a.id=$1 FOR SHARE OF a, f"#,
    )
    .bind(assessment_id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn assessment_finding_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    assessment_id: Uuid,
) -> Result<Option<(Uuid, Uuid)>, PoamError> {
    Ok(sqlx::query_as(
        "SELECT system_id,policy_lineage_id FROM composite_policy_assessments WHERE id=$1",
    )
    .bind(assessment_id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn validate_current_assessment_tx(
    tx: &mut Transaction<'_, Postgres>,
    context: &AssessmentContext,
) -> Result<(), PoamError> {
    // SECURITY: Configuration assessments remain readable after conversion;
    // retained runtime state must not authorize remediation or closure.
    let current_store: Option<String> = sqlx::query_scalar(
        r#"
        SELECT ss.store_path FROM systems s JOIN view_agent_current_system_states ss ON ss.hostname=s.hostname
        WHERE s.id=$1 AND s.management_mode='managed'
          AND ss.store_path IS NOT NULL AND btrim(ss.store_path)<>''
        ORDER BY ss.timestamp DESC,ss.id DESC LIMIT 1"#,
    )
    .bind(context.system_id)
    .fetch_optional(&mut **tx)
    .await?;
    if current_store.as_deref() != Some(context.target_store_path.as_str()) {
        return Err(PoamError::Precondition(
            "stale_finding",
            "Assessment is not for the currently deployed system target".into(),
            None,
        ));
    }
    let resolved = resolve_system_effective_policies_in_tx(tx, context.system_id).await?;
    let ResolutionOutcome::Resolved(resolved) = resolved else {
        return Err(PoamError::Precondition(
            "policy_conflict",
            "Current effective policy set has conflicts".into(),
            None,
        ));
    };
    let Some(policy) = resolved
        .policies
        .iter()
        .find(|policy| policy.policy_lineage_id == context.policy_lineage_id)
    else {
        return Err(PoamError::Precondition(
            "stale_finding",
            "Finding policy is no longer effective for the system".into(),
            None,
        ));
    };
    if policy.policy_version_id != context.policy_version_id
        || semantic_digest(&policy.effective_config) != context.effective_config_digest
        || policy.effective_config != context.effective_config
    {
        return Err(PoamError::Precondition(
            "stale_finding",
            "Finding does not match the current effective policy context".into(),
            None,
        ));
    }
    let assessments = sqlx::query_as::<_, PersistedAssessmentIdentity>(
        r#"SELECT id,policy_lineage_id,policy_version_id,effective_set_digest,
                  effective_config_digest,effective_config
           FROM composite_policy_assessments
           WHERE system_id=$1 AND derivation_id=$2 AND target_store_path=$3
           ORDER BY updated_at DESC,id DESC FOR SHARE"#,
    )
    .bind(context.system_id)
    .bind(context.derivation_id)
    .bind(&context.target_store_path)
    .fetch_all(&mut **tx)
    .await?;
    let assessment_ids = assessments
        .iter()
        .map(|assessment| assessment.id)
        .collect::<Vec<_>>();
    let rules = sqlx::query_as::<_, PersistedRuleIdentity>(
        r#"SELECT assessment_id,rule_id,ordinal,kind,phase,outcome,blocking
           FROM composite_policy_rule_results
           WHERE assessment_id=ANY($1)
           ORDER BY assessment_id,ordinal FOR SHARE"#,
    )
    .bind(&assessment_ids)
    .fetch_all(&mut **tx)
    .await?;
    let compatible =
        select_current_remediation_assessments(&resolved, policy, &assessments, &rules)?;
    let epochs_match = if let Some(ids) = compatible.as_ref() {
        let mut valid = ids.contains(&context.assessment_id);
        for id in ids {
            let selected_policy = assessments
                .iter()
                .find(|row| row.id == *id)
                .and_then(|row| {
                    resolved
                        .policies
                        .iter()
                        .find(|p| p.policy_lineage_id == row.policy_lineage_id)
                });
            let Some(selected_policy) = selected_policy else {
                valid = false;
                break;
            };
            if !assessment_matches_current_assignment_epoch_in_tx(tx, selected_policy, *id).await? {
                valid = false;
                break;
            }
        }
        valid
    } else {
        false
    };
    if !epochs_match {
        return Err(PoamError::Precondition(
            "stale_finding",
            "Assessment was superseded by a newer authoritative observation".into(),
            None,
        ));
    }
    Ok(())
}

async fn lock_assessment_finding_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    key: (Uuid, Uuid),
) -> Result<(), PoamError> {
    crate::services::composite_enforcement::lock_poam_system_key_tx(tx, key.0).await?;
    // CONCURRENCY: A narrow policy action still acquires the complete policy
    // level for its system before it locks evidence or POA&M rows.
    lock_policy_finding_keys_for_systems_tx(tx, &[key.0]).await?;
    Ok(())
}

async fn observation_snapshot_tx(
    tx: &mut Transaction<'_, Postgres>,
    assessment_id: Uuid,
) -> Result<Option<Value>, PoamError> {
    let snapshot: Option<Value> = sqlx::query_scalar(
        r#"SELECT jsonb_build_object(
             'assessment',to_jsonb(assessment),
             'rules',COALESCE((SELECT jsonb_agg(to_jsonb(result) ORDER BY result.ordinal,result.rule_id)
               FROM composite_policy_rule_results result
               WHERE result.assessment_id=assessment.id),'[]'::jsonb))
           FROM composite_policy_assessments assessment WHERE assessment.id=$1"#,
    )
    .bind(assessment_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(snapshot)
}

async fn validate_assignment_refs_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    ids: &[Uuid],
) -> Result<(), PoamError> {
    if ids.is_empty() {
        return Ok(());
    }
    let rows = sqlx::query_as::<_, (Uuid, Option<Uuid>, Option<Uuid>)>(
        r#"
        SELECT av.id, a.system_id, COALESCE(a.environment_id, s.environment_id)
        FROM compliance_bundle_assignment_versions av
        JOIN compliance_bundle_assignments a ON a.id=av.assignment_id
        LEFT JOIN systems s ON s.id=a.system_id WHERE av.id=ANY($1)"#,
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() != ids.iter().copied().collect::<BTreeSet<_>>().len()
        || (!actor.is_admin
            && rows.iter().any(|(_, _, environment)| {
                environment.is_none_or(|id| !actor.environment_ids.contains(&id))
            }))
    {
        return Err(PoamError::NotFound);
    }
    Ok(())
}

async fn validate_assignment_compatibility_tx(
    tx: &mut Transaction<'_, Postgres>,
    assignment_version_ids: &[Uuid],
    finding_contexts: &[(Uuid, Uuid)],
) -> Result<(), PoamError> {
    if assignment_version_ids.is_empty() {
        return Ok(());
    }
    let system_ids = finding_contexts.iter().map(|row| row.0).collect::<Vec<_>>();
    let lineage_ids = finding_contexts.iter().map(|row| row.1).collect::<Vec<_>>();
    let compatible_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(DISTINCT version.id)
           FROM compliance_bundle_assignment_versions version
           JOIN compliance_bundle_assignments assignment ON assignment.id=version.assignment_id
           WHERE version.id=ANY($1)
              AND EXISTS (
                SELECT 1
                FROM UNNEST($2::uuid[],$3::uuid[]) context(system_id,policy_lineage_id)
                JOIN systems system ON system.id=context.system_id
                WHERE (assignment.system_id=context.system_id
                    OR assignment.environment_id=system.environment_id)
                  AND (
                    EXISTS (
                      SELECT 1 FROM compliance_assignment_additions addition
                      JOIN deployment_policy_versions policy_version ON policy_version.id=addition.policy_version_id
                      WHERE addition.assignment_version_id=version.id
                        AND policy_version.policy_id=context.policy_lineage_id
                    )
                    OR EXISTS (
                      SELECT 1 FROM compliance_bundle_version_policies membership
                      JOIN deployment_policy_versions policy_version ON policy_version.id=membership.policy_version_id
                      WHERE membership.bundle_version_id=version.bundle_version_id
                        AND membership.selected
                        AND policy_version.policy_id=context.policy_lineage_id
                        AND NOT EXISTS (
                          SELECT 1 FROM compliance_assignment_exclusions exclusion
                          WHERE exclusion.assignment_version_id=version.id
                            AND exclusion.policy_version_id=membership.policy_version_id
                        )
                    )
                  )
                )"#,
    )
    .bind(assignment_version_ids)
    .bind(system_ids)
    .bind(lineage_ids)
    .fetch_one(&mut **tx)
    .await?;
    if compatible_count
        != assignment_version_ids
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .len() as i64
    {
        return Err(PoamError::Validation(
            "incompatible_assignment_reference",
            "Assignment references must overlap a linked finding scope and policy lineage".into(),
        ));
    }
    Ok(())
}

async fn validate_cve_assignment_compatibility_tx(
    tx: &mut Transaction<'_, Postgres>,
    assignment_version_ids: &[Uuid],
    system_ids: &[Uuid],
) -> Result<(), PoamError> {
    if assignment_version_ids.is_empty() {
        return Ok(());
    }
    let compatible_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(DISTINCT version.id)
           FROM compliance_bundle_assignment_versions version
           JOIN compliance_bundle_assignments assignment
             ON assignment.id=version.assignment_id
           WHERE version.id=ANY($1)
             AND EXISTS (
               SELECT 1 FROM systems system
               WHERE system.id=ANY($2)
                 AND (assignment.system_id=system.id
                   OR assignment.environment_id=system.environment_id)
             )"#,
    )
    .bind(assignment_version_ids)
    .bind(system_ids)
    .fetch_one(&mut **tx)
    .await?;
    if compatible_count != assignment_version_ids.len() as i64 {
        return Err(PoamError::Validation(
            "incompatible_assignment_reference",
            "Assignment references must overlap an exact-CVE finding system".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct CveLinkBaseline {
    system_id: Uuid,
    scan_id: Uuid,
    scan_derivation_id: i32,
    scan_completed_at: DateTime<Utc>,
    generation_snapshot_id: Option<Uuid>,
    generation: i32,
    target_store_path: String,
    occurrence_derivation_path: String,
    observed_package_version: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct CurrentCveOccurrence {
    system_id: Uuid,
    scan_id: Uuid,
    scan_derivation_id: i32,
    scan_completed_at: DateTime<Utc>,
    generation_snapshot_id: Option<Uuid>,
    generation: i32,
    target_store_path: String,
    canonical_cve_id: String,
    canonical_package_name: String,
    observed_package_name: String,
    observed_package_version: String,
    occurrence_derivation_path: String,
    is_whitelisted: bool,
    is_justified: bool,
}

impl CurrentCveOccurrence {
    fn reference(&self) -> CveObservationReference {
        CveObservationReference {
            system_id: self.system_id,
            scan_id: self.scan_id,
            occurrence_derivation_path: self.occurrence_derivation_path.clone(),
            canonical_cve_id: self.canonical_cve_id.clone(),
            canonical_package_name: self.canonical_package_name.clone(),
        }
    }

    fn baseline(&self) -> CveLinkBaseline {
        CveLinkBaseline {
            system_id: self.system_id,
            scan_id: self.scan_id,
            scan_derivation_id: self.scan_derivation_id,
            scan_completed_at: self.scan_completed_at,
            generation_snapshot_id: self.generation_snapshot_id,
            generation: self.generation,
            target_store_path: self.target_store_path.clone(),
            occurrence_derivation_path: self.occurrence_derivation_path.clone(),
            observed_package_version: self.observed_package_version.clone(),
        }
    }
}

async fn current_cve_occurrence_tx(
    tx: &mut Transaction<'_, Postgres>,
    reference: &CveObservationReference,
) -> Result<CurrentCveOccurrence, PoamError> {
    let occurrence = select_current_cve_occurrence_tx(
        tx,
        reference.system_id,
        &reference.canonical_cve_id,
        &reference.canonical_package_name,
        Some(&reference.occurrence_derivation_path),
    )
    .await?
    .ok_or_else(|| {
        PoamError::Precondition(
            "stale_cve_observation",
            "Exact CVE observation is not present in current deployed evidence".into(),
            None,
        )
    })?;
    if occurrence.reference() != *reference {
        return Err(PoamError::Precondition(
            "stale_cve_observation",
            "Exact CVE observation was superseded by newer deployed evidence".into(),
            None,
        ));
    }
    Ok(occurrence)
}

async fn select_current_cve_occurrence_tx(
    tx: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    cve_id: &str,
    package: &str,
    occurrence_path: Option<&str>,
) -> Result<Option<CurrentCveOccurrence>, PoamError> {
    Ok(sqlx::query_as::<_, CurrentCveOccurrence>(
        r#"SELECT authority.system_id,authority.scan_id,
                   authority.derivation_id AS scan_derivation_id,
                   authority.scan_completed_at,
                   authority.generation_snapshot_id,
                   authority.generation,authority.store_path AS target_store_path,
                   observation.canonical_cve_id,
                  observation.canonical_package_name,
                  observation.observed_package_name,
                  observation.observed_package_version,
                  observation.observed_derivation_path AS occurrence_derivation_path,
                  observation.is_whitelisted,
                  EXISTS(SELECT 1 FROM system_cve_justifications justification
                    WHERE justification.cve_id=observation.canonical_cve_id
                      AND (justification.system_id IS NULL
                         OR justification.system_id=authority.system_id)) AS is_justified
           FROM view_current_cve_authority authority
            JOIN cve_scan_vulnerability_observations observation
              ON observation.scan_id=authority.scan_id
            WHERE authority.system_id=$1
              AND ($2::text IS NULL OR observation.observed_derivation_path=$2)
              AND observation.canonical_cve_id=$3
              AND observation.canonical_package_name=$4
            ORDER BY observation.is_whitelisted,observation.observed_derivation_path COLLATE "C"
            LIMIT 1"#,
    )
    .bind(system_id)
    .bind(occurrence_path)
    .bind(cve_id)
    .bind(package)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn validate_cve_create_context_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    reference: &CveObservationReference,
) -> Result<CurrentCveOccurrence, PoamError> {
    // CONCURRENCY: The single-system convenience path uses the same complete
    // lock levels as fleet triage: CVE, all system sentinels, all policy keys,
    // then all exact keys. It does not interleave keys for this one subject.
    lock_fleet_cve_scope_tx(
        tx,
        &reference.canonical_cve_id,
        &[reference.system_id],
        &reference.canonical_package_name,
    )
    .await?;
    // SECURITY: The system row lock serializes environment moves. An update
    // that wins commits before this read; an update that loses cannot change
    // authorization until this mutation commits.
    let environment_id: Option<Uuid> =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 FOR UPDATE")
            .bind(reference.system_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(PoamError::NotFound)?;
    let is_active: Option<bool> =
        sqlx::query_scalar("SELECT is_active FROM users WHERE id=$1 FOR SHARE")
            .bind(actor.user_id)
            .fetch_optional(&mut **tx)
            .await?;
    if is_active != Some(true) {
        return Err(PoamError::Forbidden);
    }
    let roles = sqlx::query_scalar::<_, AuthRole>(
        "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
    )
    .bind(actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    let is_admin = roles.contains(&AuthRole::Admin);
    if !is_admin && !roles.contains(&AuthRole::Operator) {
        return Err(PoamError::Forbidden);
    }
    let environment_ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id FOR SHARE",
    )
    .bind(actor.user_id)
    .fetch_all(&mut **tx)
    .await?;
    if !is_admin && !environment_id.is_some_and(|id| environment_ids.contains(&id)) {
        return Err(PoamError::NotFound);
    }
    let occurrence = current_cve_occurrence_tx(tx, reference).await?;
    require_remediable_cve_occurrence(&occurrence)?;
    Ok(occurrence)
}

fn require_remediable_cve_occurrence(occurrence: &CurrentCveOccurrence) -> Result<(), PoamError> {
    if occurrence.is_whitelisted {
        return Err(PoamError::Precondition(
            "cve_occurrence_whitelisted",
            "Scanner-whitelisted CVE evidence cannot start remediation".into(),
            None,
        ));
    }
    if occurrence.is_justified {
        return Err(PoamError::Precondition(
            "cve_occurrence_justified",
            "A justified CVE remains independent from POA&M remediation".into(),
            None,
        ));
    }
    Ok(())
}

fn configuration_remediation_conflict() -> PoamError {
    PoamError::Conflict(
        "configuration_plan_exists",
        "This finding is reserved for its configuration planning POA&M; use MCP create_cve_poam to hand it off to runtime remediation".into(),
    )
}

fn configuration_head_changed() -> PoamError {
    PoamError::Precondition(
        "head_finding_not_current",
        "The expected sealed HEAD scan does not contain this eligible finding; refresh list_scan_findings".into(),
        None,
    )
}

async fn require_verifiable_poam_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<(), PoamError> {
    let planning: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM poam_configuration_cve_findings WHERE poam_id=$1 AND NOT runtime_linked)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if planning {
        return Err(PoamError::Conflict(
            "configuration_planning_only",
            "Configuration planning POA&Ms are not eligible for verification or closure".into(),
        ));
    }
    Ok(())
}

/// Creates or reuses one POA&M for a stable system/CVE/package identity.
///
/// Uses an authoritative runtime occurrence when present, attaching it to the
/// same POA&M if a planning subject exists. Otherwise a new planning subject
/// requires the expected sealed HEAD scan. The handoff retains the original
/// configuration baseline and records a separate runtime baseline.
///
/// # Errors
/// Returns authorization, validation, evidence, conflict, or database errors.
pub(crate) async fn restricted_create_cve_poam(
    pool: &PgPool,
    actor: &PoamActor,
    request: CreateScannedCvePoamRequest,
) -> Result<Value, PoamError> {
    const SCOPE: &str = "poams:create";
    let system_id = request.system_id;
    let cve_id = &request.cve_id;
    let package = &request.canonical_package_name;
    let mut tx = pool.begin().await?;

    // Take the shared CVE key before environments and the remaining fleet
    // locks. READ COMMITTED refreshes evidence and ownership after any wait.
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(cve_id)
        .execute(&mut *tx)
        .await?;
    lock_restricted_scope_environments_tx(&mut tx, actor, SCOPE).await?;
    lock_fleet_cve_scope_tx(&mut tx, cve_id, &[system_id], package).await?;
    sqlx::query("SELECT id FROM systems WHERE id=$1 FOR SHARE")
        .bind(system_id)
        .execute(&mut *tx)
        .await?;
    let actor = current_restricted_mutating_actor_tx(&mut tx, actor, SCOPE).await?;
    if !actor_can_access_systems_tx(&mut tx, &actor, &[system_id]).await? {
        return Err(PoamError::NotFound);
    }

    let existing = sqlx::query_as::<_, (Uuid, Uuid, bool, Uuid, i64, String)>(
        r#"SELECT p.id,finding.id,subject.planning,subject.baseline_scan_id,p.revision,p.status
           FROM poam_cve_findings finding
           CROSS JOIN LATERAL (
             SELECT poam_id,false AS planning,baseline_scan_id FROM poam_cve_finding_links
             WHERE cve_finding_id=finding.id AND retired_at IS NULL
             UNION ALL
             SELECT poam_id,true,baseline_scan_id FROM poam_configuration_cve_findings
             WHERE cve_finding_id=finding.id AND NOT runtime_linked
           ) subject JOIN poams p ON p.id=subject.poam_id
           WHERE finding.system_id=$1 AND finding.canonical_cve_id=$2
             AND finding.canonical_package_name=$3 FOR UPDATE OF p"#,
    )
    .bind(system_id)
    .bind(cve_id)
    .bind(package)
    .fetch_optional(&mut *tx)
    .await?;
    let current =
        select_current_cve_occurrence_tx(&mut tx, system_id, cve_id, package, None).await?;
    if let Some((id, finding_id, mut planning, mut baseline_scan_id, mut revision, status)) =
        existing
    {
        require_restricted_poam_visibility_tx(&mut tx, &actor, &[id]).await?;
        if let (true, Some(occurrence)) = (planning, &current) {
            require_remediable_cve_occurrence(occurrence)?;
            // INVARIANT: The marker and first runtime link commit together.
            // The runtime insert guard revalidates Current evidence; the
            // configuration baseline supplies no data to that insert.
            sqlx::query(
                "UPDATE poam_configuration_cve_findings SET runtime_linked=true WHERE poam_id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            materialize_exact_subjects_tx(
                &mut tx,
                id,
                actor.user_id,
                &[occurrence.baseline()],
                cve_id,
                package,
            )
            .await?;
            revision = bump_and_audit(
                &mut tx,
                &actor,
                id,
                "cve_finding_linked",
                json!({"cve_finding_id":finding_id,"observation":occurrence.reference(),
                    "system_id":system_id,"canonical_cve_id":cve_id,"canonical_package_name":package,
                    "configuration_handoff":true,"configuration_baseline_scan_id":baseline_scan_id}),
            )
            .await?;
            planning = false;
            baseline_scan_id = occurrence.scan_id;
        }
        tx.commit().await?;
        return Ok(
            json!({"poam_id":id,"created":false,"revision":revision,"status":status,
            "evidence_kind": if planning { "configuration_scan" } else { "runtime_cve" },
            "baseline_scan_id":baseline_scan_id}),
        );
    }

    let title = request.title.trim();
    let plan = request.plan.trim();
    if title.is_empty() || title.contains('\0') || plan.contains('\0') {
        return Err(PoamError::Validation(
            "invalid_plan_text",
            "Title is required; title and plan must not contain NUL".into(),
        ));
    }
    validate_text_length(title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
    validate_text_length(plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
    if let Some(occurrence) = &current {
        require_remediable_cve_occurrence(occurrence)?;
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO poams(title,plan,risk,created_by) VALUES($1,$2,'medium',$3) RETURNING id",
    )
    .bind(title)
    .bind(plan)
    .bind(actor.user_id)
    .fetch_one(&mut *tx)
    .await?;

    let (evidence_kind, baseline_scan_id) = if let Some(occurrence) = &current {
        materialize_exact_subjects_tx(
            &mut tx,
            id,
            actor.user_id,
            &[occurrence.baseline()],
            cve_id,
            package,
        )
        .await?;
        ("runtime_cve", occurrence.scan_id)
    } else {
        // Resolve the HEAD carrier, newest eligible scan and occurrence in one
        // statement snapshot. The trigger also checks the baseline at insert.
        let result = sqlx::query(
            r#"WITH evidence AS MATERIALIZED (
                 SELECT scan.*,observation.observed_derivation_path,observation.observed_package_version
                 FROM systems system
                 CROSS JOIN LATERAL configuration_head_cve_scan(system.flake_id,
                   COALESCE(NULLIF(BTRIM(system.system_configuration_name),''),system.hostname)) scan
                 JOIN cve_scan_vulnerability_observations observation ON observation.scan_id=scan.scan_id
                 WHERE system.id=$2 AND scan.scan_id=$5 AND scan.scanned_system_store_path IS NOT NULL
                   AND observation.canonical_cve_id=$3 AND observation.canonical_package_name=$4
                   AND NOT observation.is_whitelisted
                 ORDER BY observation.observed_derivation_path COLLATE "C" LIMIT 1
               ), identity AS (
                 INSERT INTO poam_cve_findings(system_id,canonical_cve_id,canonical_package_name)
                 SELECT $2,$3,$4 FROM evidence
                 ON CONFLICT(system_id,canonical_cve_id,canonical_package_name)
                 DO UPDATE SET canonical_package_name=EXCLUDED.canonical_package_name RETURNING id
               )
               INSERT INTO poam_configuration_cve_findings(poam_id,cve_finding_id,system_id,
                 canonical_cve_id,canonical_package_name,baseline_head_commit_id,baseline_head_commit_hash,
                 baseline_configuration_derivation_id,baseline_scan_id,baseline_scan_derivation_id,
                 baseline_scan_commit_id,baseline_scan_commit_hash,baseline_scan_completed_at,
                 baseline_scanned_store_path,baseline_occurrence_derivation_path,baseline_observed_package_version)
               SELECT $1,identity.id,$2,$3,$4,evidence.head_commit_id,evidence.head_commit_hash,
                 evidence.configuration_derivation_id,evidence.scan_id,evidence.derivation_id,
                 evidence.commit_id,evidence.commit_hash,evidence.completed_at,evidence.scanned_system_store_path,
                 evidence.observed_derivation_path,evidence.observed_package_version
               FROM evidence CROSS JOIN identity"#,
        )
        .bind(id)
        .bind(system_id)
        .bind(cve_id)
        .bind(package)
        .bind(request.expected_scan_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| db_conflict(&error).unwrap_or_else(|| error.into()))?;
        if result.rows_affected() == 0 {
            return Err(configuration_head_changed());
        }
        ("configuration_scan", request.expected_scan_id)
    };
    insert_activity_and_audit(
        &mut tx,
        id,
        actor.user_id,
        &actor.identifier,
        "created",
        &json!({"poam_id":id,"revision":1,"evidence_kind":evidence_kind,
            "baseline_scan_id":baseline_scan_id,"system_id":system_id,
            "canonical_cve_id":cve_id,"canonical_package_name":package}),
        actor.request_origin.as_deref(),
        actor.access_token_id(),
    )
    .await?;
    tx.commit().await?;
    Ok(
        json!({"poam_id":id,"created":true,"revision":1,"status":"open",
        "evidence_kind":evidence_kind,"baseline_scan_id":baseline_scan_id}),
    )
}

/// Creates a POA&M from one current failing finding.
///
/// The operation validates assignment references, creates optional default
/// milestones, and records creation activity atomically.
///
/// # Errors
///
/// Returns an authorization, validation, conflict, precondition, not-found, or
/// database error when the corresponding creation requirement is not met.
pub async fn create(
    pool: &PgPool,
    actor: &PoamActor,
    request: CreatePoamRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    let tx = pool.begin().await?;
    let (tx, poam_id) = create_policy_poam_tx(tx, actor, request, clock).await?;
    tx.commit().await?;
    detail(pool, actor, poam_id, clock).await
}

// CONCURRENCY: The caller can retain the finding lock and keep POA&M creation
// inside a larger acceptance replacement transaction. An error drops the
// uncommitted transaction and its link, milestone, and activity writes.
async fn create_policy_poam_tx<'a>(
    mut tx: Transaction<'a, Postgres>,
    actor: &PoamActor,
    request: CreatePoamRequest,
    clock: &dyn PoamClock,
) -> Result<(Transaction<'a, Postgres>, Uuid), PoamError> {
    require_mutator(actor)?;
    if request.assignee.is_some() && !request.owner.trim().is_empty() {
        return Err(PoamError::Validation(
            "ambiguous_assignee",
            "Provide either a non-empty owner or a typed assignee, not both".into(),
        ));
    }
    let title = request.title.trim();
    if title.is_empty() {
        return Err(PoamError::Validation(
            "invalid_title",
            "Title is required".into(),
        ));
    }
    validate_text_length(title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
    validate_text_length(&request.plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
    validate_text_length(
        &request.owner,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "owner",
    )?;
    if request.assignment_version_ids.len() > 100 {
        return Err(PoamError::Validation(
            "too_many_assignment_references",
            "At most 100 assignment references are allowed".into(),
        ));
    }
    let mut assignment_version_ids = request.assignment_version_ids.clone();
    assignment_version_ids.sort_unstable();
    assignment_version_ids.dedup();
    let resolved_assignee = match request.assignee.as_ref() {
        Some(assignee) => Some(resolve_assignee_tx(&mut tx, assignee).await?),
        None => None,
    };
    // CONCURRENCY: Assessment, derivation-result, and CVE-scan writers acquire
    // this stable key before commit. Acquire it before resolving evidence so a
    // writer that wins the lock is visible to the following READ COMMITTED
    // statements, and a writer that loses the lock commits after this action.
    let key = finding_action_key_tx(
        &mut tx,
        actor,
        request.assessment_id,
        request.finding_id,
        request.observation.as_ref(),
    )
    .await?;
    lock_assessment_finding_key_tx(&mut tx, key).await?;
    let context = finding_action_context_tx(
        &mut tx,
        actor,
        request.assessment_id,
        request.finding_id,
        request.observation.as_ref(),
    )
    .await?;
    if !actor_can_access_systems_tx(&mut tx, actor, &[context.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    if context.overall_outcome != "fail" {
        return Err(PoamError::Precondition(
            "finding_not_failed",
            "A POA&M can only be created from a current Fail finding".into(),
            None,
        ));
    }
    validate_assignment_refs_tx(&mut tx, actor, &assignment_version_ids).await?;
    validate_assignment_compatibility_tx(
        &mut tx,
        &assignment_version_ids,
        &[(context.system_id, context.policy_lineage_id)],
    )
    .await?;
    let poam_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO poams(title,plan,owner,owner_kind,owner_user_id,owner_group_name,target_date,risk,created_by)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id"#,
    )
    .bind(title)
    .bind(request.plan.trim())
    .bind(
        resolved_assignee
            .as_ref()
            .map_or_else(|| request.owner.trim(), |assignee| assignee.owner.as_str()),
    )
    .bind(resolved_assignee.as_ref().and_then(|assignee| assignee.kind))
    .bind(resolved_assignee.as_ref().and_then(|assignee| assignee.user_id))
    .bind(
        resolved_assignee
            .as_ref()
            .and_then(|assignee| assignee.group_name.as_deref()),
    )
    .bind(request.target_date.or_else(|| {
        request
            .default_milestones
            .then(|| clock.today() + Duration::days(56))
    }))
    .bind(request.risk.as_str())
    .bind(actor.user_id)
    .fetch_one(&mut *tx)
    .await?;
    if let Err(error) =
        sqlx::query("INSERT INTO poam_finding_links(poam_id,finding_id,linked_by) VALUES($1,$2,$3)")
            .bind(poam_id)
            .bind(context.finding_id)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await
    {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    for assignment_version_id in &assignment_version_ids {
        sqlx::query("INSERT INTO poam_assignment_references(poam_id,assignment_id,assignment_version_id,added_by) SELECT $1,assignment_id,id,$3 FROM compliance_bundle_assignment_versions WHERE id=$2")
            .bind(poam_id).bind(assignment_version_id).bind(actor.user_id).execute(&mut *tx).await?;
    }
    if request.default_milestones {
        let offsets = [14_i64, 28, 35, 49, 56];
        let titles = [
            "Update NixOS module",
            "Deploy to staging",
            "Validate new configuration",
            "Deploy to production",
            "Verify compliance evaluation passes",
        ];
        for (ordinal, (offset, milestone_title)) in offsets.into_iter().zip(titles).enumerate() {
            sqlx::query("INSERT INTO poam_milestones(poam_id,ordinal,title,target_date,created_by,updated_by) VALUES($1,$2,$3,$4,$5,$5)")
                .bind(poam_id).bind(ordinal as i32).bind(milestone_title)
                .bind(clock.today() + Duration::days(offset)).bind(actor.user_id).execute(&mut *tx).await?;
        }
    }
    let mut payload:Value=sqlx::query_scalar(r#"SELECT jsonb_build_object(
      'poam',jsonb_build_object('id',id,'human_number',human_number,'title',title,'plan',plan,
        'owner',owner,'assignee',poam_assignee_view(poams),'target_date',target_date,'risk',risk,'status',status,'revision',revision,
        'created_by',created_by,'created_at',created_at),
       'finding',jsonb_build_object('finding_id',$2::uuid,'assessment_id',$3::uuid,'observation',$4::jsonb),
      'assignments',COALESCE((SELECT jsonb_agg(jsonb_build_object('assignment_id',assignment_id,
        'assignment_version_id',assignment_version_id,'added_by',added_by,'added_at',added_at)
        ORDER BY assignment_version_id) FROM poam_assignment_references WHERE poam_id=$1),'[]'::jsonb),
      'milestones',COALESCE((SELECT jsonb_agg(to_jsonb(milestone) ORDER BY ordinal)
        FROM poam_milestones milestone WHERE poam_id=$1),'[]'::jsonb)) FROM poams WHERE id=$1"#)
      .bind(poam_id).bind(context.finding_id).bind(context.assessment_id)
      .bind(serde_json::to_value(&request.observation).unwrap_or(Value::Null))
      .fetch_one(&mut *tx).await?;
    payload["poam_id"] = json!(poam_id);
    payload["revision"] = json!(1);
    insert_activity_and_audit(
        &mut tx,
        poam_id,
        actor.user_id,
        &actor.identifier,
        "created",
        &payload,
        actor.request_origin.as_deref(),
        actor.access_token_id(),
    )
    .await?;
    for assignment_version_id in &assignment_version_ids {
        insert_activity_and_audit(&mut tx,poam_id,actor.user_id,&actor.identifier,"assignment_linked",
          &json!({"poam_id":poam_id,"revision":1,"assignment_version_id":assignment_version_id,"initial":true}),
          actor.request_origin.as_deref(),actor.access_token_id()).await?;
    }
    if request.default_milestones {
        let milestones=sqlx::query_as::<_,(Uuid,i32,String,NaiveDate)>("SELECT id,ordinal,title,target_date FROM poam_milestones WHERE poam_id=$1 ORDER BY ordinal")
          .bind(poam_id).fetch_all(&mut *tx).await?;
        for (milestone_id, ordinal, title, target_date) in milestones {
            insert_activity_and_audit(&mut tx,poam_id,actor.user_id,&actor.identifier,"milestone_added",
              &json!({"poam_id":poam_id,"revision":1,"milestone_id":milestone_id,"ordinal":ordinal,
                "title":title,"target_date":target_date,"initial":true}),actor.request_origin.as_deref(),
              actor.access_token_id()).await?;
        }
    }
    Ok((tx, poam_id))
}

/// Creates a POA&M from one current unwhitelisted and unjustified CVE occurrence.
///
/// Stable finding identity excludes package version. The operation re-resolves
/// the server-issued observation and enforces one active remediation while the
/// exact finding advisory key is held.
///
/// # Errors
///
/// Returns an authorization, validation, conflict, precondition, not-found, or
/// database error when creation requirements are not met.
pub async fn create_cve(
    pool: &PgPool,
    actor: &PoamActor,
    request: CreateCvePoamRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    if request.assignee.is_some() && !request.owner.trim().is_empty() {
        return Err(PoamError::Validation(
            "ambiguous_assignee",
            "Provide either a non-empty owner or a typed assignee, not both".into(),
        ));
    }
    let title = request.title.trim();
    if title.is_empty() {
        return Err(PoamError::Validation(
            "invalid_title",
            "Title is required".into(),
        ));
    }
    validate_text_length(title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
    validate_text_length(&request.plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
    validate_text_length(
        &request.owner,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "owner",
    )?;
    if request.assignment_version_ids.len() > MAX_POAM_RELATIONSHIPS as usize {
        return Err(PoamError::Validation(
            "too_many_assignment_references",
            "At most 100 assignment references are allowed".into(),
        ));
    }
    let mut assignment_version_ids = request.assignment_version_ids.clone();
    assignment_version_ids.sort_unstable();
    assignment_version_ids.dedup();
    let mut tx = pool.begin().await?;
    let occurrence = validate_cve_create_context_tx(&mut tx, actor, &request.observation).await?;
    let resolved_assignee = match request.assignee.as_ref() {
        Some(assignee) => Some(resolve_assignee_tx(&mut tx, assignee).await?),
        None => None,
    };
    validate_assignment_refs_tx(&mut tx, actor, &assignment_version_ids).await?;
    validate_cve_assignment_compatibility_tx(
        &mut tx,
        &assignment_version_ids,
        &[occurrence.system_id],
    )
    .await?;
    let poam_id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO poams(title,plan,owner,owner_kind,owner_user_id,
              owner_group_name,target_date,risk,created_by)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id"#,
    )
    .bind(title)
    .bind(request.plan.trim())
    .bind(
        resolved_assignee
            .as_ref()
            .map_or_else(|| request.owner.trim(), |assignee| assignee.owner.as_str()),
    )
    .bind(
        resolved_assignee
            .as_ref()
            .and_then(|assignee| assignee.kind),
    )
    .bind(
        resolved_assignee
            .as_ref()
            .and_then(|assignee| assignee.user_id),
    )
    .bind(
        resolved_assignee
            .as_ref()
            .and_then(|assignee| assignee.group_name.as_deref()),
    )
    .bind(request.target_date.or_else(|| {
        request
            .default_milestones
            .then(|| clock.today() + Duration::days(56))
    }))
    .bind(request.risk.as_str())
    .bind(actor.user_id)
    .fetch_one(&mut *tx)
    .await?;
    let cve_finding_id = materialize_exact_subjects_tx(
        &mut tx,
        poam_id,
        actor.user_id,
        &[occurrence.baseline()],
        &occurrence.canonical_cve_id,
        &occurrence.canonical_package_name,
    )
    .await?
    .into_iter()
    .next()
    .ok_or_else(|| PoamError::Database(anyhow::anyhow!("exact subject was not materialized")))?;
    for assignment_version_id in &assignment_version_ids {
        sqlx::query("INSERT INTO poam_assignment_references(poam_id,assignment_id,assignment_version_id,added_by) SELECT $1,assignment_id,id,$3 FROM compliance_bundle_assignment_versions WHERE id=$2")
            .bind(poam_id).bind(assignment_version_id).bind(actor.user_id)
            .execute(&mut *tx).await?;
    }
    if request.default_milestones {
        for (ordinal, (offset, milestone_title)) in [14_i64, 28, 35, 49, 56]
            .into_iter()
            .zip([
                "Update NixOS module",
                "Deploy to staging",
                "Validate new configuration",
                "Deploy to production",
                "Verify CVE remediation passes",
            ])
            .enumerate()
        {
            sqlx::query("INSERT INTO poam_milestones(poam_id,ordinal,title,target_date,created_by,updated_by) VALUES($1,$2,$3,$4,$5,$5)")
                .bind(poam_id).bind(ordinal as i32).bind(milestone_title)
                .bind(clock.today() + Duration::days(offset)).bind(actor.user_id)
                .execute(&mut *tx).await?;
        }
    }
    insert_activity_and_audit(
        &mut tx,
        poam_id,
        actor.user_id,
        &actor.identifier,
        "created",
        &json!({
            "poam_id": poam_id,
            "revision": 1,
            "finding": {
                "cve_finding_id": cve_finding_id,
                "observation": request.observation,
                "system_id": occurrence.system_id,
                "canonical_cve_id": occurrence.canonical_cve_id,
                "canonical_package_name": occurrence.canonical_package_name
            }
        }),
        actor.request_origin.as_deref(),
        actor.access_token_id(),
    )
    .await?;
    let detail = cve_poam_detail_tx(&mut tx, actor, poam_id, clock).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Lists POA&Ms visible to an actor using the requested filters and page.
///
/// Filters that require current policy context are resolved against
/// authoritative evidence and have bounded candidate expansion.
///
/// # Errors
///
/// Returns a validation error for invalid or overly broad filters and a
/// database error when visible summaries or policy context cannot be loaded.
pub async fn list(
    pool: &PgPool,
    actor: &PoamActor,
    query: &PoamListQuery,
    clock: &dyn PoamClock,
) -> Result<Page<PoamSummary>, PoamError> {
    let mut tx = pool.begin().await?;
    let page = list_tx(&mut tx, actor, query, clock).await?;
    tx.commit().await?;
    Ok(page)
}

/// Lists visible POA&Ms using only the caller's transaction snapshot.
///
/// # Errors
///
/// Returns the same validation and database errors as [`list`].
pub async fn list_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    query: &PoamListQuery,
    clock: &dyn PoamClock,
) -> Result<Page<PoamSummary>, PoamError> {
    let mut query = query.clone();
    require_browser_session(actor)?;
    normalized_search(&mut query.owner);
    normalized_search(&mut query.requirement);
    normalized_search(&mut query.q);
    for value in [&query.owner, &query.requirement, &query.q]
        .into_iter()
        .flatten()
    {
        validate_text_length(value, MAX_SEARCH_BYTES, "search_too_long", "search")?;
    }
    let (limit, offset) = page_bounds(query.limit, query.offset)?;
    if query.status.as_deref().is_some_and(|status| {
        !matches!(
            status,
            "open" | "in_progress" | "blocked" | "awaiting_verification" | "completed" | "active"
        )
    }) {
        return Err(PoamError::Validation(
            "invalid_status",
            "Unknown POA&M status".into(),
        ));
    }
    if query
        .risk
        .as_deref()
        .is_some_and(|risk| !matches!(risk, "high" | "medium" | "low"))
    {
        return Err(PoamError::Validation(
            "invalid_risk",
            "Unknown POA&M risk".into(),
        ));
    }
    if query.policy_lineage_id.is_none() && query.bundle_id.is_none() && query.requirement.is_none()
    {
        return Ok(poam::list_tx(
            tx,
            &query,
            clock.today(),
            actor.is_admin,
            &actor.environment_ids,
        )
        .await?);
    }

    let needed = offset.saturating_add(limit).saturating_add(1) as usize;
    let requirement_ids = if let Some(requirement) = query.requirement.as_deref() {
        let ids=sqlx::query_scalar::<_,Uuid>("SELECT id FROM compliance_requirement_versions WHERE external_id ILIKE $1 OR title ILIKE $1 LIMIT $2")
          .bind(format!("%{}%",requirement.trim())).bind(MAX_RESOLVER_FINDINGS as i64 + 1).fetch_all(&mut **tx).await?;
        if ids.len() > MAX_RESOLVER_FINDINGS {
            return Err(PoamError::Validation(
                "candidate_scan_limit",
                "The query is too broad; add a narrower filter".into(),
            ));
        }
        ids
    } else {
        Vec::new()
    };
    let mut candidate_query = query.clone();
    candidate_query.bundle_id = None;
    candidate_query.requirement = None;
    candidate_query.limit = Some(100);
    candidate_query.offset = Some(0);
    let mut matches = Vec::new();
    let mut scanned = 0i64;
    loop {
        let candidates = poam::list_tx(
            tx,
            &candidate_query,
            clock.today(),
            actor.is_admin,
            &actor.environment_ids,
        )
        .await?;
        if candidates.items.is_empty() {
            break;
        }
        scanned += candidates.items.len() as i64;
        let matching_ids =
            canonical_context_match_ids_tx(tx, &query, &candidates.items, &requirement_ids, clock)
                .await?;
        matches.extend(
            candidates
                .items
                .into_iter()
                .filter(|summary| matching_ids.contains(&summary.id)),
        );
        if matches.len() >= needed || !candidates.has_more {
            break;
        }
        if scanned >= MAX_CANDIDATES_SCANNED {
            return Err(PoamError::Validation(
                "candidate_scan_limit",
                "The query is too broad; add a narrower filter".into(),
            ));
        }
        candidate_query.offset = candidates.next_offset;
    }

    let has_more = matches.len() > offset.saturating_add(limit) as usize;
    let items = matches
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    Ok(Page {
        items,
        limit,
        offset,
        has_more,
        next_offset: has_more.then_some(offset + limit),
    })
}

/// Lists authenticated POA&Ms with batched register context for the selected page.
///
/// # Errors
///
/// Returns the same validation, visibility, and database errors as [`list`],
/// or a database error when the page context cannot be loaded.
pub async fn list_register(
    pool: &PgPool,
    actor: &PoamActor,
    query: &PoamListQuery,
    clock: &dyn PoamClock,
) -> Result<Page<PoamRegisterSummary>, PoamError> {
    let page = list(pool, actor, query, clock).await?;
    Ok(poam::register_page(pool, page, actor.is_admin, &actor.environment_ids).await?)
}

/// Loads a bounded register page entirely within the caller's transaction.
///
/// Callers needing a stable export snapshot must begin a REPEATABLE READ
/// transaction before the first page. The existing candidate scan limit still
/// applies separately to each page; this method does not expand it.
///
/// # Errors
///
/// Returns the same validation and database errors as [`list_register`].
pub async fn list_register_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    query: &PoamListQuery,
    clock: &dyn PoamClock,
) -> Result<Page<PoamRegisterSummary>, PoamError> {
    let page = list_tx(tx, actor, query, clock).await?;
    Ok(poam::register_page_tx(tx, page, actor.is_admin, &actor.environment_ids).await?)
}

async fn canonical_context_match_ids_tx(
    tx: &mut Transaction<'_, Postgres>,
    query: &PoamListQuery,
    candidates: &[PoamSummary],
    requirement_ids: &[Uuid],
    clock: &dyn PoamClock,
) -> Result<BTreeSet<Uuid>, PoamError> {
    let poam_ids = candidates.iter().map(|poam| poam.id).collect::<Vec<_>>();
    let active = sqlx::query_as::<_, (Uuid, Uuid, Uuid, Uuid)>(
        r#"SELECT link.poam_id,finding.id,finding.system_id,finding.policy_lineage_id
      FROM poam_current_finding_links link JOIN poams poam ON poam.id=link.poam_id
      JOIN poam_findings finding ON finding.id=link.finding_id
      WHERE link.poam_id=ANY($1) AND poam.status<>'completed'"#,
    )
    .bind(&poam_ids)
    .fetch_all(&mut **tx)
    .await?;
    let tuples = active
        .iter()
        .map(|row| (row.1, row.2, row.3))
        .collect::<Vec<_>>();
    let active_items = if tuples.is_empty() {
        Vec::new()
    } else {
        current_verification_items_tx(tx, &tuples, clock.now()).await?
    };
    let completed = sqlx::query_as::<_, (Uuid, Uuid, Vec<Uuid>, Vec<Uuid>)>(
        r#"SELECT poam.id,item.policy_lineage_id,
      item.bundle_ids,item.requirement_version_ids FROM poams poam JOIN poam_verification_items item
      ON item.attempt_id=poam.closure_attempt_id WHERE poam.id=ANY($1)"#,
    )
    .bind(&poam_ids)
    .fetch_all(&mut **tx)
    .await?;
    let assignment_bundle_poams = if let Some(bundle_id) = query.bundle_id {
        sqlx::query_scalar::<_,Uuid>(r#"SELECT DISTINCT reference.poam_id FROM poam_assignment_references reference
          JOIN compliance_bundle_assignment_versions version ON version.id=reference.assignment_version_id
          JOIN compliance_bundle_versions bundle_version ON bundle_version.id=version.bundle_version_id
          WHERE reference.poam_id=ANY($1) AND bundle_version.bundle_id=$2"#).bind(&poam_ids).bind(bundle_id).fetch_all(&mut **tx).await?
    } else {
        Vec::new()
    };
    Ok(candidates
        .iter()
        .filter_map(|summary| {
            let active_matches = active
                .iter()
                .filter(|row| row.0 == summary.id)
                .filter_map(|row| active_items.iter().find(|item| item.finding_id == row.1));
            let completed_matches = completed.iter().filter(|row| row.0 == summary.id);
            let policy_ok = query.policy_lineage_id.is_none_or(|lineage| {
                active
                    .iter()
                    .any(|row| row.0 == summary.id && row.3 == lineage)
                    || completed_matches.clone().any(|row| row.1 == lineage)
            });
            let bundle_ok = query.bundle_id.is_none_or(|bundle| {
                assignment_bundle_poams.contains(&summary.id)
                    || active_matches
                        .clone()
                        .any(|item| item.bundle_ids.contains(&bundle))
                    || completed_matches.clone().any(|row| row.2.contains(&bundle))
            });
            let requirement_ok = query.requirement.is_none()
                || active_matches.clone().any(|item| {
                    item.requirement_version_ids
                        .iter()
                        .any(|id| requirement_ids.contains(id))
                })
                || completed_matches
                    .clone()
                    .any(|row| row.3.iter().any(|id| requirement_ids.contains(id)));
            (policy_ok && bundle_ok && requirement_ok).then_some(summary.id)
        })
        .collect())
}

/// Returns a POA&M with default bounded history pages.
///
/// # Errors
///
/// Returns [`PoamError::NotFound`] when the POA&M is absent or outside the
/// actor's scope. It returns a validation or database error on load failure.
pub async fn detail(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    detail_with_history(pool, actor, id, &PoamDetailQuery::default(), clock).await
}

async fn hydrate_requirement_metadata_tx(
    tx: &mut Transaction<'_, Postgres>,
    detail: &mut PoamDetail,
) -> Result<(), PoamError> {
    // PERFORMANCE: One metadata query hydrates the current finding page and all
    // bounded verification items in the response.
    let requirement_version_ids = detail
        .findings
        .iter()
        .flat_map(|finding| finding.requirement_version_ids.iter().copied())
        .chain(
            detail
                .verification_attempts
                .iter()
                .flat_map(|attempt| attempt.items.iter())
                .flat_map(|item| item.requirement_version_ids.iter().copied()),
        )
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let requirement_metadata =
        poam::finding_requirement_metadata(tx, &requirement_version_ids).await?;
    for finding in &mut detail.findings {
        finding.requirements = sqlx::types::Json(
            requirement_metadata
                .iter()
                .filter(|requirement| {
                    finding
                        .requirement_version_ids
                        .contains(&requirement.requirement_version_id)
                })
                .cloned()
                .collect(),
        );
    }
    for item in detail
        .verification_attempts
        .iter_mut()
        .flat_map(|attempt| attempt.items.iter_mut())
    {
        item.requirements = sqlx::types::Json(
            requirement_metadata
                .iter()
                .filter(|requirement| {
                    item.requirement_version_ids
                        .contains(&requirement.requirement_version_id)
                })
                .cloned()
                .collect(),
        );
    }
    Ok(())
}

async fn cve_poam_detail_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    let mut detail = poam::detail(
        tx,
        id,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        100,
        None,
        None,
        100,
        None,
        None,
        10,
        None,
        None,
    )
    .await?
    .ok_or(PoamError::NotFound)?;
    let keys = detail
        .cve_findings
        .iter()
        .filter(|finding| finding.link_active)
        .map(|finding| CveFindingKey {
            id: finding.id,
            system_id: finding.system_id,
            canonical_cve_id: finding.canonical_cve_id.clone(),
            canonical_package_name: finding.canonical_package_name.clone(),
        })
        .collect::<Vec<_>>();
    let items = current_cve_verification_items_tx(tx, &keys, None).await?;
    for finding in &mut detail.cve_findings {
        let Some(item) = items.iter().find(|item| item.cve_finding_id == finding.id) else {
            continue;
        };
        finding.current_derivation_id = item.scan_derivation_id;
        finding.current_target_store_path = item.target_store_path.clone();
        finding.current_scan_id = item.scan_id;
        finding.current_scan_completed_at = item.scan_completed_at;
        finding.current_generation = item.generation;
        finding.current_generation_snapshot_id = item.generation_snapshot_id;
        finding.current_occurrence_derivation_path = item.occurrence_derivation_path.clone();
        finding.current_observed_package_version = item.observed_package_version.clone();
        finding.resolution_state = item.result.clone();
    }
    hydrate_requirement_metadata_tx(tx, &mut detail).await?;
    Ok(detail)
}

/// Returns a POA&M with caller-selected cursor-based history pages.
///
/// Current findings are refreshed from authoritative assessment evidence.
/// Historical verification items retain their captured system and policy
/// identity, and requirement metadata is hydrated for display.
///
/// # Errors
///
/// Returns a not-found error for an inaccessible POA&M, a validation error for
/// invalid cursor or limit combinations, or a database error on query failure.
pub async fn detail_with_history(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    query: &PoamDetailQuery,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    let detail = detail_with_history_tx(&mut tx, actor, id, query, clock).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Returns a complete POA&M to a restricted MCP credential, or not found.
///
/// The read reloads the active owner's roles and memberships, intersects them
/// with the immutable grant (audience `mcp` or `api`, unexpired, scope `poams:read`),
/// and keeps only active environments. The POA&M is returned only when every
/// current context and every current or retired policy and CVE finding subject
/// is inside that set. No partial or scoped projection exists. The detail is
/// loaded with the same bounded default history pages as [`detail`], without
/// an Admin bypass, in the same transaction as the visibility decision.
///
/// Free text such as titles, plans, notes and activity payloads is returned
/// as stored. Callers that forward it to an LLM must treat it as untrusted.
///
/// # Errors
///
/// Returns [`PoamError::Forbidden`] for a browser-session actor and for denied
/// owner or credential authority. Returns [`PoamError::NotFound`] when the
/// POA&M is absent or any subject is outside the effective environments; the
/// two cases are indistinguishable. Returns `Conflict` with
/// `concurrent_finding_change` when a visible POA&M gained a subject while
/// the read waited for its locks; the caller may retry. Returns a database
/// error on load failure.
pub async fn restricted_detail(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    if actor.credential.is_browser_session() {
        return Err(PoamError::Forbidden);
    }
    // CONCURRENCY: The visibility decision and the whole response load run
    // under the restricted write lock order (see the comment above
    // `lock_restricted_scope_environments_tx`), with the POA&M row `FOR SHARE`
    // instead of `FOR UPDATE`: grant environments, every current and recorded
    // subject system, the owner state, then the POA&M row. A system move, an
    // environment change and a new or retired finding link each need one of
    // these rows exclusively, so none can commit between the decision and the
    // last load statement. The current-finding refresh also takes `FOR SHARE`
    // locks, so the transaction cannot be READ ONLY.
    let mut tx = pool.begin().await?;
    lock_restricted_scope_environments_tx(&mut tx, actor, "poams:read").await?;
    let locked_subjects = lock_poam_subject_systems_tx(&mut tx, id).await?;
    let mut actor = current_reading_actor_for_scopes_tx(&mut tx, actor, &["poams:read"]).await?;
    // SECURITY: A deactivated environment grants nothing, even when the token
    // and the owner still name it. NULL `is_active` is treated as inactive.
    actor.environment_ids = sqlx::query_scalar(
        "SELECT id FROM environments WHERE id=ANY($1) AND COALESCE(is_active,false) ORDER BY id",
    )
    .bind(&actor.environment_ids)
    .fetch_all(&mut *tx)
    .await?;
    // Every subject writer locks this row `FOR UPDATE` in its transaction:
    // the link-table triggers `lock_poam_finding_family_parent` (migration
    // 0259) and `protect_poam_configuration_cve_finding` (0346) on every
    // insert, update or delete, and `link_assignment` through
    // `lock_mutable_poam` (`poam_assignment_references` has no trigger). The
    // subject set therefore cannot change after this point until the read
    // commits, and an uncommitted change is never visible to it.
    let exists = sqlx::query_scalar::<_, Uuid>("SELECT id FROM poams WHERE id=$1 FOR SHARE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .is_some();
    let visible = exists
        && sqlx::query_scalar::<_, bool>("SELECT poam_visible_to_environments($1,$2)")
            .bind(id)
            .bind(&actor.environment_ids)
            .fetch_one(&mut *tx)
            .await?;
    if !visible {
        return Err(PoamError::NotFound);
    }
    require_restricted_poam_visibility_tx(&mut tx, &actor, &[id]).await?;
    // SECURITY: Visibility is decided first, so a hidden POA&M is always the
    // indistinguishable 404. A subject linked after the system locks above is
    // inside the scope (the checks passed) but unlocked; locking it now would
    // invert the lock order, so the read fails and the caller retries.
    require_locked_subject_systems_tx(&mut tx, id, &locked_subjects).await?;
    let detail =
        detail_with_history_tx(&mut tx, &actor, id, &PoamDetailQuery::default(), clock).await?;
    tx.commit().await?;
    Ok(detail)
}

// SECURITY: The caller must authorize `actor` for `id` before this call. The
// loader applies only the actor's environment filter, not a visibility check.
async fn detail_with_history_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    query: &PoamDetailQuery,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    let (finding_limit, _) = page_bounds(Some(query.finding_limit.unwrap_or(100)), None)?;
    let (activity_limit, _) = page_bounds(Some(query.activity_limit.unwrap_or(100)), None)?;
    let (verification_limit, _) = page_bounds(Some(query.verification_limit.unwrap_or(10)), None)?;
    for (at, id) in [
        (query.finding_before_at, query.finding_before_id),
        (query.activity_before_at, query.activity_before_id),
        (query.verification_before_at, query.verification_before_id),
    ] {
        if at.is_some() != id.is_some() {
            return Err(PoamError::Validation(
                "invalid_history_cursor",
                "History cursor timestamps and IDs must be supplied together".into(),
            ));
        }
    }
    if verification_limit > 10 {
        return Err(PoamError::Validation(
            "invalid_verification_limit",
            "verification_limit must be between 1 and 10".into(),
        ));
    }
    let mut detail = poam::detail(
        tx,
        id,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        finding_limit,
        query.finding_before_at,
        query.finding_before_id,
        activity_limit,
        query.activity_before_at,
        query.activity_before_id,
        verification_limit,
        query.verification_before_at,
        query.verification_before_id,
    )
    .await?
    .ok_or(PoamError::NotFound)?;
    if detail.poam.status != "completed" {
        let tuples = detail
            .findings
            .iter()
            .filter(|finding| finding.link_active)
            .map(|finding| (finding.id, finding.system_id, finding.policy_lineage_id))
            .collect::<Vec<_>>();
        let items = current_verification_items_tx(tx, &tuples, clock.now()).await?;
        for finding in &mut detail.findings {
            if !finding.link_active {
                continue;
            }
            if let Some(item) = items.iter().find(|item| item.finding_id == finding.id) {
                finding.current_assessment_id = item.assessment_id;
                finding.current_outcome = item.observed_outcome.clone();
                finding.current_policy_version_id = item.policy_version_id;
                finding.current_target_store_path = item.target_store_path.clone();
                finding.assessment_updated_at = item.assessment_updated_at;
                finding.effective_set_digest = item.effective_set_digest.clone();
                finding.effective_config_digest = item.effective_config_digest.clone();
                finding.bundle_ids = item.bundle_ids.clone();
                finding.bundle_version_ids = item.bundle_version_ids.clone();
                finding.requirement_version_ids = item.requirement_version_ids.clone();
                finding.resolution_state = item.result.clone();
            }
        }
        let cve_keys = detail
            .cve_findings
            .iter()
            .filter(|finding| finding.link_active)
            .map(|finding| CveFindingKey {
                id: finding.id,
                system_id: finding.system_id,
                canonical_cve_id: finding.canonical_cve_id.clone(),
                canonical_package_name: finding.canonical_package_name.clone(),
            })
            .collect::<Vec<_>>();
        let cve_items = current_cve_verification_items_tx(tx, &cve_keys, None).await?;
        for finding in &mut detail.cve_findings {
            let Some(item) = cve_items
                .iter()
                .find(|item| item.cve_finding_id == finding.id)
            else {
                continue;
            };
            finding.current_derivation_id = item.scan_derivation_id;
            finding.current_target_store_path = item.target_store_path.clone();
            finding.current_scan_id = item.scan_id;
            finding.current_scan_completed_at = item.scan_completed_at;
            finding.current_generation = item.generation;
            finding.current_generation_snapshot_id = item.generation_snapshot_id;
            finding.current_occurrence_derivation_path = item.occurrence_derivation_path.clone();
            finding.current_observed_package_version = item.observed_package_version.clone();
            finding.resolution_state = item.result.clone();
        }
    }
    hydrate_requirement_metadata_tx(tx, &mut detail).await?;
    Ok(detail)
}

async fn lock_mutable_poam(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
) -> Result<String, PoamError> {
    let row = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision,status FROM poams WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    require_poam_contexts_tx(tx, actor, id).await?;
    // SECURITY: A restricted actor needs every current and recorded subject in
    // scope. The check runs under the row lock and before the revision and
    // status checks, so a hidden POA&M never reveals its revision or state.
    // Browser sessions return early without a query.
    require_restricted_poam_visibility_tx(tx, actor, &[id]).await?;
    if row.0 != revision {
        return Err(PoamError::Conflict(
            "stale_revision",
            "POA&M revision is stale".into(),
        ));
    }
    if row.1 == "completed" {
        return Err(PoamError::Conflict(
            "poam_completed",
            "Completed POA&M must be reopened before mutation".into(),
        ));
    }
    Ok(row.1)
}

async fn bump_and_audit(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    kind: &str,
    mut payload: Value,
) -> Result<i64, PoamError> {
    let revision: i64 = sqlx::query_scalar(
        "UPDATE poams SET revision=revision+1,updated_at=NOW() WHERE id=$1 RETURNING revision",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    payload["poam_id"] = json!(id);
    payload["revision"] = json!(revision);
    insert_activity_and_audit(
        tx,
        id,
        actor.user_id,
        &actor.identifier,
        kind,
        &payload,
        actor.request_origin.as_deref(),
        actor.access_token_id(),
    )
    .await?;
    Ok(revision)
}

/// Updates mutable POA&M fields using optimistic revision control.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the update cannot be applied atomically.
pub async fn update(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: UpdatePoamRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    if request.owner.is_some() && request.assignee.is_some() {
        return Err(PoamError::Validation(
            "ambiguous_assignee",
            "Provide either owner or assignee in an update, not both".into(),
        ));
    }
    if request
        .title
        .as_deref()
        .is_some_and(|v| v.trim().is_empty())
    {
        return Err(PoamError::Validation(
            "invalid_title",
            "Title cannot be empty".into(),
        ));
    }
    if let Some(title) = request.title.as_deref() {
        validate_text_length(title.trim(), MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
    }
    if let Some(plan) = request.plan.as_deref() {
        validate_text_length(plan.trim(), MAX_PLAN_BYTES, "text_too_long", "plan")?;
    }
    if let Some(owner) = request.owner.as_deref() {
        validate_text_length(owner.trim(), MAX_SHORT_TEXT_BYTES, "text_too_long", "owner")?;
    }
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    let resolved_assignee = match request.assignee.as_ref() {
        Some(assignee) => Some(resolve_assignee_tx(&mut tx, assignee).await?),
        None => None,
    };
    let old:Value=sqlx::query_scalar("SELECT jsonb_build_object('title',title,'plan',plan,'owner',owner,'assignee',poam_assignee_view(poams),'target_date',target_date,'risk',risk) FROM poams WHERE id=$1")
      .bind(id).fetch_one(&mut *tx).await?;
    let owner = resolved_assignee
        .as_ref()
        .map(|assignee| assignee.owner.as_str())
        .or_else(|| request.owner.as_deref().map(str::trim));
    let assignee_changed = resolved_assignee.is_some() || request.owner.is_some();
    sqlx::query(r#"UPDATE poams SET title=COALESCE($2,title),plan=COALESCE($3,plan),owner=COALESCE($4,owner),
        owner_kind=CASE WHEN $5 THEN $6 ELSE owner_kind END,
        owner_user_id=CASE WHEN $5 THEN $7 ELSE owner_user_id END,
        owner_group_name=CASE WHEN $5 THEN $8 ELSE owner_group_name END,
        target_date=CASE WHEN $9 THEN $10 ELSE target_date END,risk=COALESCE($11,risk) WHERE id=$1"#)
        .bind(id).bind(request.title.as_deref().map(str::trim)).bind(request.plan.as_deref().map(str::trim))
        .bind(owner).bind(assignee_changed)
        .bind(resolved_assignee.as_ref().and_then(|assignee| assignee.kind))
        .bind(resolved_assignee.as_ref().and_then(|assignee| assignee.user_id))
        .bind(resolved_assignee.as_ref().and_then(|assignee| assignee.group_name.as_deref()))
        .bind(request.target_date.is_some()).bind(request.target_date.flatten())
        .bind(request.risk.map(PoamRisk::as_str)).execute(&mut *tx).await?;
    let new:Value=sqlx::query_scalar("SELECT jsonb_build_object('title',title,'plan',plan,'owner',owner,'assignee',poam_assignee_view(poams),'target_date',target_date,'risk',risk) FROM poams WHERE id=$1")
      .bind(id).fetch_one(&mut *tx).await?;
    if old == new {
        tx.commit().await?;
        return detail(pool, actor, id, clock).await;
    }
    bump_and_audit(&mut tx, actor, id, "updated", json!({"old":old,"new":new})).await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

fn transition_allowed(from: &str, to: PoamStatus) -> bool {
    let to = to.as_str();
    if from == to {
        return false;
    }
    matches!(
        (from, to),
        ("open", "in_progress" | "blocked" | "awaiting_verification")
            | ("in_progress", "open" | "blocked" | "awaiting_verification")
            | ("blocked", "open" | "in_progress" | "awaiting_verification")
            | ("awaiting_verification", "in_progress" | "blocked")
    )
}

fn validate_transition(status: PoamStatus, note: Option<&str>) -> Result<(), PoamError> {
    if status == PoamStatus::Completed {
        return Err(PoamError::Validation(
            "close_required",
            "Completed is only entered through close".into(),
        ));
    }
    if let Some(note) = note {
        validate_text_length(note, MAX_NOTE_BYTES, "text_too_long", "note")?;
    }
    Ok(())
}

fn validated_note(text: &str) -> Result<&str, PoamError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PoamError::Validation(
            "invalid_note",
            "Note is required".into(),
        ));
    }
    validate_text_length(text, MAX_NOTE_BYTES, "text_too_long", "note")?;
    Ok(text)
}

fn validated_new_milestone_title(title: &str) -> Result<&str, PoamError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(PoamError::Validation(
            "invalid_milestone",
            "Milestone title is required".into(),
        ));
    }
    validate_text_length(
        title,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "milestone title",
    )?;
    Ok(title)
}

fn validate_milestone_update(title: Option<&str>) -> Result<(), PoamError> {
    if title.is_some_and(|v| v.trim().is_empty()) {
        return Err(PoamError::Validation(
            "invalid_milestone",
            "Milestone title cannot be empty".into(),
        ));
    }
    if let Some(title) = title {
        validate_text_length(
            title.trim(),
            MAX_SHORT_TEXT_BYTES,
            "text_too_long",
            "milestone title",
        )?;
    }
    Ok(())
}

// The progress helpers below share one contract. The caller has authorized
// `actor`, called `lock_mutable_poam` for `id` in `tx` (which returned `from`),
// and validated the inputs with the matching `validate*` function. Each helper
// applies the change, bumps the revision, records activity and audit through
// `bump_and_audit`, and returns the new revision with the activity payload.
// The caller commits. Browser and access-token paths use the same helpers, so
// the transition rules, limits and SQL cannot diverge.

async fn transition_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    from: &str,
    status: PoamStatus,
    note: Option<&str>,
) -> Result<(i64, Value), PoamError> {
    if status == PoamStatus::AwaitingVerification {
        require_verifiable_poam_tx(tx, id).await?;
    }
    if !transition_allowed(from, status) {
        return Err(PoamError::Conflict(
            "invalid_transition",
            format!("Cannot transition from {from} to {}", status.as_str()),
        ));
    }
    sqlx::query("UPDATE poams SET status=$2 WHERE id=$1")
        .bind(id)
        .bind(status.as_str())
        .execute(&mut **tx)
        .await?;
    let change = json!({"from":from,"to":status,"note":note});
    let revision = bump_and_audit(tx, actor, id, "status_changed", change.clone()).await?;
    Ok((revision, change))
}

async fn add_note_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    text: &str,
) -> Result<(i64, Value), PoamError> {
    let change = json!({"text":text});
    let revision = bump_and_audit(tx, actor, id, "note", change.clone()).await?;
    Ok((revision, change))
}

async fn add_milestone_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    title: &str,
    target_date: NaiveDate,
) -> Result<(i64, Value), PoamError> {
    let milestone_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM poam_milestones WHERE poam_id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
    if milestone_count >= MAX_POAM_RELATIONSHIPS {
        return Err(PoamError::Validation(
            "too_many_milestones",
            "A POA&M can contain at most 100 milestones".into(),
        ));
    }
    let (mid,ordinal):(Uuid,i32)=sqlx::query_as("INSERT INTO poam_milestones(poam_id,ordinal,title,target_date,created_by,updated_by) VALUES($1,(SELECT COALESCE(MAX(ordinal)+1,0) FROM poam_milestones WHERE poam_id=$1),$2,$3,$4,$4) RETURNING id,ordinal")
      .bind(id).bind(title).bind(target_date).bind(actor.user_id).fetch_one(&mut **tx).await?;
    let change =
        json!({"milestone_id":mid,"ordinal":ordinal,"title":title,"target_date":target_date});
    let revision = bump_and_audit(tx, actor, id, "milestone_added", change.clone()).await?;
    Ok((revision, change))
}

/// Applies the present milestone fields and records `milestone_updated`.
///
/// Returns `None` when every present field already has the requested value
/// (title compared after trimming, completion compared as a state). In that
/// case the function writes nothing: the milestone row, `updated_at`,
/// `updated_by`, the POA&M revision and the activity and audit rows stay
/// unchanged. The browser and access-token paths share this rule.
async fn update_milestone_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    milestone_id: Uuid,
    title: Option<&str>,
    target_date: Option<NaiveDate>,
    completed: Option<bool>,
) -> Result<Option<(i64, Value)>, PoamError> {
    // CONCURRENCY: The caller holds the POA&M row lock; the milestone row lock
    // keeps the no-op decision and the UPDATE on the same row version.
    let current = sqlx::query_as::<_, (Value, String, NaiveDate, bool)>(
        "SELECT to_jsonb(milestone),title,target_date,completed_at IS NOT NULL FROM poam_milestones milestone WHERE poam_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(milestone_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((old, old_title, old_target_date, old_completed)) = current else {
        return Err(PoamError::NotFound);
    };
    let title = title.map(str::trim);
    let changes_title = title.is_some_and(|title| title != old_title);
    let changes_target_date = target_date.is_some_and(|date| date != old_target_date);
    let changes_completed = completed.is_some_and(|completed| completed != old_completed);
    if !changes_title && !changes_target_date && !changes_completed {
        return Ok(None);
    }
    sqlx::query("UPDATE poam_milestones SET title=COALESCE($3,title),target_date=COALESCE($4,target_date),completed_at=CASE WHEN $5::bool IS NULL THEN completed_at WHEN $5 THEN COALESCE(completed_at,NOW()) ELSE NULL END,completed_by=CASE WHEN $5::bool IS NULL THEN completed_by WHEN $5 THEN COALESCE(completed_by,$6) ELSE NULL END,updated_by=$6,updated_at=NOW() WHERE poam_id=$1 AND id=$2")
      .bind(id).bind(milestone_id).bind(title).bind(target_date).bind(completed).bind(actor.user_id).execute(&mut **tx).await?;
    let new: Value = sqlx::query_scalar(
        "SELECT to_jsonb(milestone) FROM poam_milestones milestone WHERE poam_id=$1 AND id=$2",
    )
    .bind(id)
    .bind(milestone_id)
    .fetch_one(&mut **tx)
    .await?;
    let change = json!({"milestone_id":milestone_id,"old":old,"new":new});
    let revision = bump_and_audit(tx, actor, id, "milestone_updated", change.clone()).await?;
    Ok(Some((revision, change)))
}

async fn remove_milestone_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    id: Uuid,
    milestone_id: Uuid,
) -> Result<(i64, Value), PoamError> {
    let old: Option<Value> = sqlx::query_scalar(
        "DELETE FROM poam_milestones WHERE poam_id=$1 AND id=$2 RETURNING to_jsonb(poam_milestones)",
    )
    .bind(id)
    .bind(milestone_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(old) = old else {
        return Err(PoamError::NotFound);
    };
    let change = json!({"milestone_id":milestone_id,"old":old});
    let revision = bump_and_audit(tx, actor, id, "milestone_removed", change.clone()).await?;
    Ok((revision, change))
}

/// Transitions an active POA&M between non-terminal workflow states.
///
/// Completion is excluded and must use [`close`].
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the transition is not valid at the supplied revision.
pub async fn transition(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: TransitionPoamRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    validate_transition(request.status, request.note.as_deref())?;
    let mut tx = pool.begin().await?;
    let from = lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    transition_tx(
        &mut tx,
        actor,
        id,
        &from,
        request.status,
        request.note.as_deref(),
    )
    .await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Adds an audited note to an active POA&M.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the note cannot be recorded at the supplied revision.
pub async fn add_note(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: AddNoteRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let text = validated_note(&request.text)?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    add_note_tx(&mut tx, actor, id, text).await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Adds a milestone to an active POA&M.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the milestone cannot be recorded at the supplied revision.
pub async fn add_milestone(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: AddMilestoneRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let title = validated_new_milestone_title(&request.title)?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    add_milestone_tx(&mut tx, actor, id, title, request.target_date).await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Updates one milestone and records the changed state in the audit history.
///
/// A request whose present fields already match the milestone changes
/// nothing: it returns the detail at the request revision and records no
/// activity or audit event.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the milestone cannot be updated at the supplied revision.
pub async fn update_milestone(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    milestone_id: Uuid,
    request: UpdateMilestoneRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    validate_milestone_update(request.title.as_deref())?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    update_milestone_tx(
        &mut tx,
        actor,
        id,
        milestone_id,
        request.title.as_deref(),
        request.target_date,
        request.completed,
    )
    .await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Removes one milestone from an active POA&M.
///
/// # Errors
///
/// Returns an authorization, not-found, conflict, or database error when the
/// milestone cannot be removed at the supplied revision.
pub async fn remove_milestone(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    milestone_id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, revision).await?;
    remove_milestone_tx(&mut tx, actor, id, milestone_id).await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Selects the one progress change of an access-token POA&M write.
///
/// The set is closed. It excludes risk, title, plan, owner, assignee, target
/// date, finding links, waivers, closure and reopening. Each variant has the
/// same validation, limits and SQL as the matching browser function.
#[derive(Debug, Clone)]
pub enum RestrictedProgressAction {
    /// Adds a note, as [`add_note`]. The text is trimmed, required and at
    /// most 4096 bytes.
    AddNote {
        /// Gives the note text.
        text: String,
    },
    /// Changes the workflow status, as [`transition`]. Only the non-terminal
    /// transitions of [`PoamStatus`] are allowed. `Completed` is rejected
    /// with `close_required`, so this action never closes a POA&M.
    SetStatus {
        /// Gives the destination status.
        status: PoamStatus,
        /// Gives optional context of at most 4096 bytes for the activity.
        note: Option<String>,
    },
    /// Adds a milestone, as [`add_milestone`]. The title is trimmed,
    /// required and at most 256 bytes. A POA&M has at most 100 milestones.
    AddMilestone {
        /// Gives the milestone title.
        title: String,
        /// Gives the planned completion date.
        target_date: NaiveDate,
    },
    /// Changes the fields that are present, as [`update_milestone`].
    UpdateMilestone {
        /// Identifies a milestone of the POA&M.
        milestone_id: Uuid,
        /// Replaces the title when present; it cannot be blank.
        title: Option<String>,
        /// Replaces the target date when present.
        target_date: Option<NaiveDate>,
        /// Marks the milestone complete or incomplete when present.
        completed: Option<bool>,
    },
    /// Removes one milestone, as [`remove_milestone`].
    RemoveMilestone {
        /// Identifies a milestone of the POA&M.
        milestone_id: Uuid,
    },
}

/// Reports the committed result of [`restricted_progress`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct RestrictedWriteOutcome {
    /// Identifies the POA&M.
    pub poam_id: Uuid,
    /// Gives the current revision. It equals the request revision when the
    /// action changed nothing.
    pub revision: i64,
    /// Gives the current workflow status.
    pub status: PoamStatus,
    /// Gives the recorded activity payload, or `None` when the action changed
    /// nothing and recorded no activity.
    pub changed: Option<Value>,
}

fn stored_status(status: &str) -> Result<PoamStatus, PoamError> {
    serde_json::from_value(Value::String(status.to_owned())).map_err(|error| {
        PoamError::Database(anyhow::anyhow!("invalid stored POA&M status: {error}"))
    })
}

/// Applies one progress action for an access-token actor.
///
/// One transaction locks the granted environments and the POA&M subject
/// systems `FOR SHARE`, reauthorizes the token and owner with scope
/// `poams:write`, locks the POA&M at `revision`, requires every current and
/// recorded subject in the effective environments, validates and applies the
/// action, and records activity and audit rows with the token id. An
/// environment deactivation or a subject system move therefore either
/// commits before the authorization check and is observed, or waits for this
/// transaction. The owner is the recorded actor. The refreshed actor is never
/// Admin.
///
/// # Errors
///
/// - [`PoamError::Forbidden`] for a browser session, an inactive owner, a
///   revoked, expired or foreign token, a token without `poams:write`, or an
///   owner without Operator or Admin.
/// - [`PoamError::NotFound`] when the POA&M or milestone is absent or any
///   POA&M subject is outside the effective environments.
/// - [`PoamError::Validation`] for invalid input, including `close_required`
///   for `SetStatus` to `Completed`.
/// - [`PoamError::Conflict`] with `stale_revision`, `poam_completed`,
///   `invalid_transition`, or `concurrent_finding_change` when a subject
///   system was linked after the subject lock was taken.
/// - [`PoamError::Database`] on a persistence failure.
pub async fn restricted_progress(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    action: RestrictedProgressAction,
) -> Result<RestrictedWriteOutcome, PoamError> {
    if actor.credential.is_browser_session() {
        return Err(PoamError::Forbidden);
    }
    let mut tx = pool.begin().await?;
    // CONCURRENCY: Steps 2, 4, 5 and 6 of the restricted lock order (see
    // `lock_restricted_scope_environments_tx`). The environment and system
    // locks keep the authorization scope fixed until commit.
    lock_restricted_scope_environments_tx(&mut tx, actor, "poams:write").await?;
    let locked_systems = lock_poam_subject_systems_tx(&mut tx, id).await?;
    let actor = current_restricted_mutating_actor_tx(&mut tx, actor, "poams:write").await?;
    let from = lock_mutable_poam(&mut tx, &actor, id, revision).await?;
    require_locked_subject_systems_tx(&mut tx, id, &locked_systems).await?;
    // SECURITY: Inputs are validated after authorization, so a caller without
    // authority receives the same result for every input.
    let mut status = stored_status(&from)?;
    let change = match action {
        RestrictedProgressAction::AddNote { text } => {
            let text = validated_note(&text)?;
            Some(add_note_tx(&mut tx, &actor, id, text).await?)
        }
        RestrictedProgressAction::SetStatus { status: to, note } => {
            validate_transition(to, note.as_deref())?;
            let change = transition_tx(&mut tx, &actor, id, &from, to, note.as_deref()).await?;
            status = to;
            Some(change)
        }
        RestrictedProgressAction::AddMilestone { title, target_date } => {
            let title = validated_new_milestone_title(&title)?;
            Some(add_milestone_tx(&mut tx, &actor, id, title, target_date).await?)
        }
        RestrictedProgressAction::UpdateMilestone {
            milestone_id,
            title,
            target_date,
            completed,
        } => {
            validate_milestone_update(title.as_deref())?;
            update_milestone_tx(
                &mut tx,
                &actor,
                id,
                milestone_id,
                title.as_deref(),
                target_date,
                completed,
            )
            .await?
        }
        RestrictedProgressAction::RemoveMilestone { milestone_id } => {
            Some(remove_milestone_tx(&mut tx, &actor, id, milestone_id).await?)
        }
    };
    tx.commit().await?;
    let (revision, changed) = match change {
        Some((revision, change)) => (revision, Some(change)),
        None => (revision, None),
    };
    Ok(RestrictedWriteOutcome {
        poam_id: id,
        revision,
        status,
        changed,
    })
}

/// Links a current failing finding to an active POA&M.
///
/// The finding must share the POA&M's policy lineage. Another active POA&M
/// must not manage it. Evidence validation and link creation are atomic.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when the finding cannot be linked.
pub async fn link_finding(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: AddFindingRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    // CONCURRENCY: Resolve authoritative evidence only after acquiring the
    // finding key shared with assessment, derivation-result, and scan writers.
    let key = finding_action_key_tx(
        &mut tx,
        actor,
        request.assessment_id,
        request.finding_id,
        request.observation.as_ref(),
    )
    .await?;
    lock_assessment_finding_key_tx(&mut tx, key).await?;
    let context = finding_action_context_tx(
        &mut tx,
        actor,
        request.assessment_id,
        request.finding_id,
        request.observation.as_ref(),
    )
    .await?;
    if !actor_can_access_systems_tx(&mut tx, actor, &[context.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    if context.overall_outcome != "fail" {
        return Err(PoamError::Precondition(
            "finding_not_failed",
            "Only current Fail findings can be linked".into(),
            None,
        ));
    }
    // Closure and assessment writers lock finding keys before POA&M rows. Keep
    // link mutation in the same order so a concurrent close cannot deadlock.
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    let finding_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM poam_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if finding_count >= MAX_POAM_RELATIONSHIPS {
        return Err(PoamError::Validation(
            "too_many_findings",
            "A POA&M can contain at most 100 active findings".into(),
        ));
    }
    let compatible: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
      SELECT 1 FROM poam_finding_links l JOIN poam_findings f ON f.id=l.finding_id
      WHERE l.poam_id=$1 AND l.retired_at IS NULL AND f.policy_lineage_id=$2)"#,
    )
    .bind(id)
    .bind(context.policy_lineage_id)
    .fetch_one(&mut *tx)
    .await?;
    if !compatible {
        return Err(PoamError::Validation(
            "incompatible_finding",
            "Findings must share deployment-policy lineage".into(),
        ));
    }
    if let Err(error) =
        sqlx::query("INSERT INTO poam_finding_links(poam_id,finding_id,linked_by) VALUES($1,$2,$3)")
            .bind(id)
            .bind(context.finding_id)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await
    {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    bump_and_audit(&mut tx,actor,id,"finding_linked",json!({"finding_id":context.finding_id,"assessment_id":context.assessment_id,"observation":&request.observation,"system_id":context.system_id,"policy_lineage_id":context.policy_lineage_id})).await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Retires an active finding link while retaining at least one finding.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the link cannot be retired at the supplied revision.
pub async fn unlink_finding(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    finding_id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let key: (Uuid, Uuid) = sqlx::query_as(
        r#"SELECT finding.system_id,finding.policy_lineage_id
           FROM poam_finding_links link
           JOIN poam_findings finding ON finding.id=link.finding_id
           WHERE link.poam_id=$1 AND finding.id=$2 AND link.retired_at IS NULL"#,
    )
    .bind(id)
    .bind(finding_id)
    .fetch_optional(pool)
    .await?
    .ok_or(PoamError::NotFound)?;
    let mut tx = pool.begin().await?;
    lock_assessment_finding_key_tx(&mut tx, key).await?;
    lock_mutable_poam(&mut tx, actor, id, revision).await?;
    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM poam_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if active_count <= 1 {
        return Err(PoamError::Validation(
            "finding_required",
            "A POA&M must retain at least one finding".into(),
        ));
    }
    let affected=sqlx::query("UPDATE poam_finding_links SET retired_at=NOW(),retired_by=$3,retirement_reason='unlinked' WHERE poam_id=$1 AND finding_id=$2 AND retired_at IS NULL")
      .bind(id).bind(finding_id).bind(actor.user_id).execute(&mut *tx).await?.rows_affected();
    if affected == 0 {
        return Err(PoamError::NotFound);
    }
    bump_and_audit(
        &mut tx,
        actor,
        id,
        "finding_unlinked",
        json!({"finding_id":finding_id}),
    )
    .await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Links a current exact CVE occurrence to an active exact-CVE POA&M.
///
/// The requested occurrence retains its exact system/CVE/package identity.
/// A CVE remediation POA&M can contain distinct exact CVE/package findings,
/// but cannot contain policy finding history. CVE links have no 100-member
/// ceiling; the detail endpoint pages their history.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when the occurrence cannot be linked atomically.
pub async fn link_cve_finding(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: AddCveFindingRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    let occurrence = validate_cve_create_context_tx(&mut tx, actor, &request.observation).await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    // INVARIANT: Family membership is historical. An otherwise empty live
    // CVE episode can have retired links; never classify it as a policy plan
    // merely because it has no active CVE link at this instant.
    let family: (bool, bool) = sqlx::query_as(
        r#"SELECT EXISTS(SELECT 1 FROM poam_cve_finding_links WHERE poam_id=$1),
                  EXISTS(SELECT 1 FROM poam_finding_links WHERE poam_id=$1)"#,
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !family.0 || family.1 {
        return Err(PoamError::Validation(
            "incompatible_finding",
            "An exact-CVE link cannot be added to a policy POA&M".into(),
        ));
    }
    let cve_finding_id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO poam_cve_findings(system_id,canonical_cve_id,canonical_package_name)
           VALUES($1,$2,$3)
           ON CONFLICT(system_id,canonical_cve_id,canonical_package_name)
           DO UPDATE SET canonical_package_name=EXCLUDED.canonical_package_name RETURNING id"#,
    )
    .bind(occurrence.system_id)
    .bind(&occurrence.canonical_cve_id)
    .bind(&occurrence.canonical_package_name)
    .fetch_one(&mut *tx)
    .await?;
    if let Err(error) = sqlx::query(
        r#"INSERT INTO poam_cve_finding_links(poam_id,cve_finding_id,system_id,
              canonical_cve_id,canonical_package_name,baseline_scan_id,
              baseline_scan_derivation_id,baseline_scan_completed_at,
              baseline_generation_snapshot_id,baseline_generation,
              baseline_target_store_path,baseline_occurrence_derivation_path,
              baseline_observed_package_version,linked_by)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)"#,
    )
    .bind(id)
    .bind(cve_finding_id)
    .bind(occurrence.system_id)
    .bind(&occurrence.canonical_cve_id)
    .bind(&occurrence.canonical_package_name)
    .bind(occurrence.scan_id)
    .bind(occurrence.scan_derivation_id)
    .bind(occurrence.scan_completed_at)
    .bind(occurrence.generation_snapshot_id)
    .bind(occurrence.generation)
    .bind(&occurrence.target_store_path)
    .bind(&occurrence.occurrence_derivation_path)
    .bind(&occurrence.observed_package_version)
    .bind(actor.user_id)
    .execute(&mut *tx)
    .await
    {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    bump_and_audit(
        &mut tx,
        actor,
        id,
        "cve_finding_linked",
        json!({"cve_finding_id":cve_finding_id,"observation":request.observation,
            "system_id":occurrence.system_id,"canonical_cve_id":occurrence.canonical_cve_id,
            "canonical_package_name":occurrence.canonical_package_name}),
    )
    .await?;
    // Build the authorized response while the system and POA&M rows remain
    // locked. An environment move after commit cannot turn success into a
    // post-commit not-found error.
    let detail = cve_poam_detail_tx(&mut tx, actor, id, clock).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Retires one active exact-CVE link while retaining at least one exact finding.
///
/// The operation reloads authorization after its writer locks. When the link is
/// the environment's final active exact link for this POA&M, the operation also
/// retires that environment's SCHEDULED disposition. The response is built
/// before commit.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the link cannot be retired at the supplied revision.
pub async fn unlink_cve_finding(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    cve_finding_id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let key = sqlx::query_as::<_, CveFindingKey>(
        r#"SELECT finding.id,finding.system_id,finding.canonical_cve_id,
                  finding.canonical_package_name
           FROM poam_cve_finding_links link
           JOIN poam_cve_findings finding ON finding.id=link.cve_finding_id
           WHERE link.poam_id=$1 AND finding.id=$2 AND link.retired_at IS NULL"#,
    )
    .bind(id)
    .bind(cve_finding_id)
    .fetch_optional(pool)
    .await?
    .ok_or(PoamError::NotFound)?;
    let mut tx = pool.begin().await?;
    lock_fleet_cve_scope_tx(
        &mut tx,
        &key.canonical_cve_id,
        &[key.system_id],
        &key.canonical_package_name,
    )
    .await?;
    let environment_id: Option<Uuid> =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 FOR UPDATE")
            .bind(key.system_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(PoamError::NotFound)?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    if !actor_can_access_systems_tx(&mut tx, &actor, &[key.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    lock_mutable_poam(&mut tx, &actor, id, revision).await?;
    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM poam_cve_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if active_count <= 1 {
        return Err(PoamError::Validation(
            "finding_required",
            "A POA&M must retain at least one finding".into(),
        ));
    }
    let affected = sqlx::query("UPDATE poam_cve_finding_links SET retired_at=NOW(),retired_by=$3,retirement_reason='unlinked' WHERE poam_id=$1 AND cve_finding_id=$2 AND retired_at IS NULL")
        .bind(id).bind(cve_finding_id).bind(actor.user_id).execute(&mut *tx).await?.rows_affected();
    if affected == 0 {
        return Err(PoamError::NotFound);
    }
    if let Some(environment_id) = environment_id {
        sqlx::query(
            r#"UPDATE cve_environment_dispositions disposition
               SET retired_at=$5,retired_by=$6,retirement_reason='poam_environment_unlinked'
               WHERE disposition.canonical_cve_id=$1
                 AND disposition.canonical_package_name=$2
                 AND disposition.environment_id=$3 AND disposition.poam_id=$4
                 AND disposition.state='scheduled' AND disposition.retired_at IS NULL
                 AND NOT EXISTS(
                   SELECT 1 FROM poam_cve_finding_links link
                   JOIN systems system ON system.id=link.system_id
                   WHERE link.poam_id=$4 AND link.retired_at IS NULL
                     AND link.canonical_cve_id=$1
                     AND link.canonical_package_name=$2
                     AND system.environment_id=$3)"#,
        )
        .bind(&key.canonical_cve_id)
        .bind(&key.canonical_package_name)
        .bind(environment_id)
        .bind(id)
        .bind(clock.now())
        .bind(actor.user_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        r#"UPDATE cve_system_dispositions
           SET retired_at=$5,retired_by=$6,retirement_reason='poam_host_unlinked'
           WHERE canonical_cve_id=$1 AND canonical_package_name=$2
             AND system_id=$3 AND poam_id=$4 AND state='scheduled'
             AND retired_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM poam_cve_finding_links link
               WHERE link.poam_id=$4 AND link.system_id=$3
                 AND link.canonical_cve_id=$1
                 AND link.canonical_package_name=$2 AND link.retired_at IS NULL)"#,
    )
    .bind(&key.canonical_cve_id)
    .bind(&key.canonical_package_name)
    .bind(key.system_id)
    .bind(id)
    .bind(clock.now())
    .bind(actor.user_id)
    .execute(&mut *tx)
    .await?;
    bump_and_audit(
        &mut tx,
        &actor,
        id,
        "cve_finding_unlinked",
        json!({"cve_finding_id":cve_finding_id}),
    )
    .await?;
    let detail = cve_poam_detail_tx(&mut tx, &actor, id, clock).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Links an immutable assignment version to an active POA&M.
///
/// The assignment must be visible to the actor. Its scope and policy lineage
/// must overlap an active finding.
///
/// # Errors
///
/// Returns an authorization, validation, not-found, conflict, or database
/// error when the assignment reference cannot be linked.
pub async fn link_assignment(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    request: AssignmentReferenceRequest,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, request.revision).await?;
    let assignment_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM poam_assignment_references WHERE poam_id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if assignment_count >= MAX_POAM_RELATIONSHIPS {
        return Err(PoamError::Validation(
            "too_many_assignment_references",
            "A POA&M can contain at most 100 assignment references".into(),
        ));
    }
    validate_assignment_refs_tx(&mut tx, actor, &[request.assignment_version_id]).await?;
    let finding_contexts = sqlx::query_as::<_, (Uuid, Uuid)>(
        r#"SELECT finding.system_id,finding.policy_lineage_id
           FROM poam_finding_links link
           JOIN poam_findings finding ON finding.id=link.finding_id
           WHERE link.poam_id=$1 AND link.retired_at IS NULL
           ORDER BY finding.system_id,finding.policy_lineage_id"#,
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if finding_contexts.is_empty() {
        let system_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT system_id FROM poam_cve_finding_links WHERE poam_id=$1 AND retired_at IS NULL ORDER BY system_id",
        )
        .bind(id).fetch_all(&mut *tx).await?;
        validate_cve_assignment_compatibility_tx(
            &mut tx,
            &[request.assignment_version_id],
            &system_ids,
        )
        .await?;
    } else {
        validate_assignment_compatibility_tx(
            &mut tx,
            &[request.assignment_version_id],
            &finding_contexts,
        )
        .await?;
    }
    let inserted = sqlx::query("INSERT INTO poam_assignment_references(poam_id,assignment_id,assignment_version_id,added_by) SELECT $1,assignment_id,id,$3 FROM compliance_bundle_assignment_versions WHERE id=$2 ON CONFLICT DO NOTHING")
      .bind(id).bind(request.assignment_version_id).bind(actor.user_id).execute(&mut *tx).await?;
    if inserted.rows_affected() == 0 {
        tx.commit().await?;
        return detail(pool, actor, id, clock).await;
    }
    bump_and_audit(
        &mut tx,
        actor,
        id,
        "assignment_linked",
        json!({"assignment_version_id":request.assignment_version_id}),
    )
    .await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Removes an immutable assignment-version reference from an active POA&M.
///
/// # Errors
///
/// Returns an authorization, not-found, conflict, or database error when the
/// reference cannot be removed at the supplied revision.
pub async fn unlink_assignment(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    assignment_version_id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let mut tx = pool.begin().await?;
    lock_mutable_poam(&mut tx, actor, id, revision).await?;
    validate_assignment_refs_tx(&mut tx, actor, &[assignment_version_id]).await?;
    if sqlx::query(
        "DELETE FROM poam_assignment_references WHERE poam_id=$1 AND assignment_version_id=$2",
    )
    .bind(id)
    .bind(assignment_version_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 0
    {
        return Err(PoamError::NotFound);
    }
    bump_and_audit(
        &mut tx,
        actor,
        id,
        "assignment_unlinked",
        json!({"assignment_version_id":assignment_version_id}),
    )
    .await?;
    tx.commit().await?;
    detail(pool, actor, id, clock).await
}

/// Lists current failing findings that can be linked to a POA&M.
///
/// Candidates are visible to the actor and share the POA&M policy lineage. The
/// service validates current authoritative evidence before returning them.
///
/// # Errors
///
/// Returns a not-found error for an inaccessible POA&M, a validation error for
/// invalid bounds or broad searches, or a database error on query failure.
pub async fn compatible(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Page<CompatibleFinding>, PoamError> {
    let (limit, offset) = page_bounds(Some(limit), Some(offset))?;
    let q = q.map(str::trim).filter(|value| !value.is_empty());
    if let Some(q) = q {
        validate_text_length(q, MAX_SEARCH_BYTES, "search_too_long", "search")?;
    }
    require_visible(pool, actor, id).await?;
    let needed = offset
        .checked_add(limit)
        .and_then(|value| value.checked_add(1))
        .ok_or_else(|| {
            PoamError::Validation("invalid_offset", "Pagination range overflowed".into())
        })?;
    let mut valid = Vec::new();
    let mut candidate_offset = 0;
    loop {
        let mut candidates = poam::compatible_findings(
            pool,
            id,
            q,
            100,
            candidate_offset,
            actor.is_admin,
            &actor.environment_ids,
        )
        .await?;
        if candidates.is_empty() {
            break;
        }
        let candidate_count = candidates.len() as i64;
        let tuples = candidates
            .iter()
            .map(|finding| {
                (
                    finding.finding_id,
                    finding.system_id,
                    finding.policy_lineage_id,
                )
            })
            .collect::<Vec<_>>();
        let mut tx = pool.begin().await?;
        let items = current_verification_items_tx(&mut tx, &tuples, Utc::now()).await?;
        tx.commit().await?;
        candidates.retain_mut(|finding| {
            let Some(item) = items.iter().find(|item| {
                item.finding_id == finding.finding_id
                    && item.observed_outcome.as_deref() == Some("fail")
                    && !matches!(item.result.as_str(), "stale" | "missing")
            }) else {
                return false;
            };
            finding.assessment_id = item.assessment_id;
            finding.outcome = item.observed_outcome.clone();
            true
        });
        valid.extend(candidates);
        if valid.len() as i64 >= needed || candidate_count < 100 {
            break;
        }
        candidate_offset += candidate_count;
        if candidate_offset >= MAX_CANDIDATES_SCANNED {
            return Err(PoamError::Validation(
                "candidate_scan_limit",
                "The query is too broad; add a narrower search".into(),
            ));
        }
    }
    let has_more = valid.len() as i64 > offset + limit;
    let items = valid
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    Ok(Page {
        items,
        limit,
        offset,
        has_more,
        next_offset: has_more.then_some(offset + limit),
    })
}

/// Returns visible relationships for current composite assessments.
///
/// When both pagination arguments are absent, the response uses the bounded
/// compatibility page and reports truncation through `historical_has_more` and
/// `historical_next_offset`. Supplying `history_limit` selects an explicit
/// per-finding page; `history_offset` is invalid without a limit.
///
/// # Errors
///
/// Returns [`PoamError::Validation`] for invalid IDs or pagination and
/// [`PoamError::Database`] when a persistence operation fails.
pub async fn finding_relationships(
    pool: &PgPool,
    actor: &PoamActor,
    assessment_ids: &[Uuid],
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<FindingPoamRelationship>, PoamError> {
    require_browser_session(actor)?;
    if assessment_ids.is_empty() || assessment_ids.len() > MAX_POAM_RELATIONSHIPS as usize {
        return Err(PoamError::Validation(
            "invalid_assessment_ids",
            "Between 1 and 100 assessment IDs are required".into(),
        ));
    }
    let history_page = relationship_page_bounds(history_limit, history_offset)?;
    let candidates = poam::visible_assessment_findings(
        pool,
        assessment_ids,
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let tuples = candidates
        .iter()
        .map(|row| (row.1, row.2, row.3))
        .collect::<Vec<_>>();
    let authoritative = if tuples.is_empty() {
        Vec::new()
    } else {
        let mut tx = pool.begin().await?;
        let items = current_verification_items_tx(&mut tx, &tuples, clock.now()).await?;
        tx.commit().await?;
        items
    };
    let visible = candidates
        .into_iter()
        .filter(|candidate| {
            authoritative.iter().any(|item| {
                item.finding_id == candidate.1
                    && item.assessment_id == Some(candidate.0)
                    && !matches!(item.result.as_str(), "stale" | "missing")
            })
        })
        .collect::<Vec<_>>();
    let finding_ids = visible.iter().map(|row| row.1).collect::<Vec<_>>();
    let summaries = poam::finding_poam_summaries(
        pool,
        &finding_ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        history_page,
    )
    .await?;
    Ok(visible
        .into_iter()
        .map(|(assessment_id, finding_id, _, _)| {
            let active_poam = summaries
                .iter()
                .find(|(related_finding, active, _)| *related_finding == finding_id && *active)
                .map(|(_, _, summary)| summary.clone());
            let active_id = active_poam.as_ref().map(|summary| summary.id);
            let mut seen = BTreeSet::new();
            let mut historical_poams = summaries
                .iter()
                .filter(|(related_finding, active, summary)| {
                    *related_finding == finding_id
                        && !*active
                        && Some(summary.id) != active_id
                        && seen.insert(summary.id)
                })
                .map(|(_, _, summary)| summary.clone())
                .collect::<Vec<_>>();
            let historical_has_more = history_page
                .is_some_and(|(history_limit, _)| historical_poams.len() as i64 > history_limit);
            if let Some((history_limit, _)) = history_page {
                historical_poams.truncate(history_limit as usize);
            }
            FindingPoamRelationship {
                assessment_id: Some(assessment_id),
                finding_id,
                active_poam,
                historical_poams,
                historical_has_more,
                historical_next_offset: history_page.and_then(|(history_limit, history_offset)| {
                    historical_has_more.then_some(history_offset + history_limit)
                }),
            }
        })
        .collect())
}

/// Returns visible POA&M relationships for stable finding IDs.
///
/// Findings outside the actor's environment scope are omitted. The request
/// must contain between 1 and 100 IDs. When both pagination arguments are
/// absent, the response uses the bounded compatibility page and reports its
/// continuation metadata. `history_offset` requires `history_limit`.
///
/// # Errors
///
/// Returns [`PoamError::Validation`] for an empty or oversized request and
/// [`PoamError::Database`] when persistence queries fail.
pub async fn finding_relationships_by_finding(
    pool: &PgPool,
    actor: &PoamActor,
    finding_ids: &[Uuid],
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<FindingPoamRelationship>, PoamError> {
    require_browser_session(actor)?;
    if finding_ids.is_empty() || finding_ids.len() > MAX_POAM_RELATIONSHIPS as usize {
        return Err(PoamError::Validation(
            "invalid_finding_ids",
            "Between 1 and 100 finding IDs are required".into(),
        ));
    }
    let history_page = relationship_page_bounds(history_limit, history_offset)?;
    let visible =
        poam::visible_findings(pool, finding_ids, actor.is_admin, &actor.environment_ids).await?;
    let visible_ids = visible.iter().map(|row| row.0).collect::<Vec<_>>();
    let summaries = poam::finding_poam_summaries(
        pool,
        &visible_ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        history_page,
    )
    .await?;
    Ok(visible
        .into_iter()
        .map(|(finding_id, _, _)| {
            let active_poam = summaries
                .iter()
                .find(|(related_finding, active, _)| *related_finding == finding_id && *active)
                .map(|(_, _, summary)| summary.clone());
            let active_id = active_poam.as_ref().map(|summary| summary.id);
            let mut seen = BTreeSet::new();
            let mut historical_poams = summaries
                .iter()
                .filter(|(related_finding, active, summary)| {
                    *related_finding == finding_id
                        && !*active
                        && Some(summary.id) != active_id
                        && seen.insert(summary.id)
                })
                .map(|(_, _, summary)| summary.clone())
                .collect::<Vec<_>>();
            let historical_has_more = history_page
                .is_some_and(|(history_limit, _)| historical_poams.len() as i64 > history_limit);
            if let Some((history_limit, _)) = history_page {
                historical_poams.truncate(history_limit as usize);
            }
            FindingPoamRelationship {
                assessment_id: None,
                finding_id,
                active_poam,
                historical_poams,
                historical_has_more,
                historical_next_offset: history_page.and_then(|(history_limit, history_offset)| {
                    historical_has_more.then_some(history_offset + history_limit)
                }),
            }
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct FleetCveSubject {
    system_id: Uuid,
    hostname: String,
    environment_id: Uuid,
    environment_name: String,
    primary_ip_address: Option<String>,
    flake_name: Option<String>,
    flake_id: Option<i32>,
    commit_hash: Option<String>,
    deployment_policy: String,
    observed_package_version: String,
    scan_id: Uuid,
    scan_derivation_id: i32,
    scan_completed_at: DateTime<Utc>,
    generation_snapshot_id: Option<Uuid>,
    generation: i32,
    target_store_path: String,
    occurrence_derivation_path: String,
}

impl FleetCveSubject {
    fn baseline(&self) -> CveLinkBaseline {
        CveLinkBaseline {
            system_id: self.system_id,
            scan_id: self.scan_id,
            scan_derivation_id: self.scan_derivation_id,
            scan_completed_at: self.scan_completed_at,
            generation_snapshot_id: self.generation_snapshot_id,
            generation: self.generation,
            target_store_path: self.target_store_path.clone(),
            occurrence_derivation_path: self.occurrence_derivation_path.clone(),
            observed_package_version: self.observed_package_version.clone(),
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct CveDispositionRow {
    scope_id: Uuid,
    state: String,
    justification: Option<String>,
    review_date: Option<NaiveDate>,
    accepted_by: Option<Uuid>,
    accepted_at: Option<DateTime<Utc>>,
    poam_id: Option<Uuid>,
    scheduled_by: Option<Uuid>,
    scheduled_at: Option<DateTime<Utc>>,
    actor_display: String,
    active_poam_id: Option<Uuid>,
    poam_human_id: Option<String>,
    poam_title: Option<String>,
    poam_plan: Option<String>,
    poam_target_date: Option<NaiveDate>,
    poam_risk: Option<String>,
    poam_assignee: Option<sqlx::types::Json<PoamAssigneeView>>,
}

async fn fleet_cve_subjects_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    cve_id: &str,
    package_name: &str,
    environment_ids: Option<&[Uuid]>,
) -> Result<Vec<FleetCveSubject>, PoamError> {
    let requested_environments = environment_ids.unwrap_or(&[]);
    let rows = sqlx::query_as::<_, FleetCveSubject>(
        r#"WITH current_subjects AS (
             SELECT DISTINCT ON (system.id)
                    system.id AS system_id,system.hostname,
                    system.environment_id,environment.name AS environment_name,
                     state.primary_ip_address,flake.name AS flake_name,
                    flake.id AS flake_id,commit.git_commit_hash AS commit_hash,
                    system.deployment_policy,
                    observation.observed_package_version,
                     authority.scan_id,authority.derivation_id AS scan_derivation_id,
                     authority.scan_completed_at,
                     authority.generation_snapshot_id,authority.generation,
                     authority.store_path AS target_store_path,
                    observation.observed_derivation_path AS occurrence_derivation_path
             FROM systems system
              JOIN view_current_cve_authority authority
                ON authority.system_id=system.id
              JOIN environments environment ON environment.id=authority.environment_id
              JOIN LATERAL (
                SELECT current.primary_ip_address FROM view_agent_current_system_states current
                WHERE current.hostname=system.hostname
                ORDER BY current.timestamp DESC NULLS LAST,current.id DESC LIMIT 1
              ) state ON true
              JOIN commits commit ON commit.id=authority.commit_id
              LEFT JOIN flakes flake ON flake.id=system.flake_id
              JOIN cve_scan_vulnerability_observations observation
                ON observation.scan_id=authority.scan_id
              AND observation.canonical_cve_id=$1
              AND observation.canonical_package_name=$2
              AND NOT observation.is_whitelisted
             WHERE system.is_active
               AND ($3 OR system.environment_id=ANY($4))
               AND ($5 OR system.environment_id=ANY($6))
             ORDER BY system.id,observation.observed_derivation_path
           )
           SELECT * FROM current_subjects ORDER BY environment_name,hostname,system_id
           LIMIT $7"#,
    )
    .bind(cve_id)
    .bind(package_name)
    .bind(actor.is_admin)
    .bind(&actor.environment_ids)
    .bind(environment_ids.is_none())
    .bind(requested_environments)
    .bind((MAX_FLEET_CVE_SUBJECTS + 1) as i64)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() > MAX_FLEET_CVE_SUBJECTS {
        return Err(PoamError::Validation(
            "cve_scope_too_large",
            "Exact CVE triage is limited to 1000 currently affected systems".into(),
        ));
    }
    Ok(rows)
}

async fn fleet_cve_dispositions_tx(
    tx: &mut Transaction<'_, Postgres>,
    cve_id: &str,
    package_name: &str,
    environment_ids: &[Uuid],
) -> Result<BTreeMap<Uuid, CveEnvironmentDisposition>, PoamError> {
    let rows = sqlx::query_as::<_, CveDispositionRow>(
        r#"SELECT disposition.environment_id AS scope_id,disposition.state,
                  disposition.justification,disposition.review_date,
                  disposition.accepted_by,disposition.accepted_at,
                  disposition.poam_id,disposition.scheduled_by,
                  disposition.scheduled_at,
                   COALESCE(NULLIF(btrim(concat_ws(' ',actor.first_name,actor.last_name)),''),
                            NULLIF(btrim(actor.username),''),actor.email,
                            COALESCE(disposition.accepted_by,disposition.scheduled_by)::text)
                     AS actor_display,
                   poam.id AS active_poam_id,
                   CASE WHEN poam.id IS NOT NULL
                     THEN 'POAM-' || lpad(poam.human_number::text,4,'0')
                   END AS poam_human_id,
                   poam.title AS poam_title,poam.plan AS poam_plan,
                   poam.target_date AS poam_target_date,poam.risk AS poam_risk,
                   CASE WHEN poam.id IS NOT NULL THEN poam_assignee_view(poam) END
                     AS poam_assignee
           FROM cve_current_environment_dispositions disposition
           LEFT JOIN users actor ON actor.id=COALESCE(
              disposition.accepted_by,disposition.scheduled_by)
           LEFT JOIN poams poam ON poam.id=disposition.poam_id
             AND poam.status<>'completed'
           WHERE disposition.canonical_cve_id=$1
             AND disposition.canonical_package_name=$2
             AND disposition.environment_id=ANY($3)
           ORDER BY disposition.environment_id"#,
    )
    .bind(cve_id)
    .bind(package_name)
    .bind(environment_ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| Ok((row.scope_id, cve_disposition_from_row(row)?)))
        .collect()
}

fn cve_disposition_from_row(
    row: CveDispositionRow,
) -> Result<CveEnvironmentDisposition, PoamError> {
    let disposition = match row.state.as_str() {
        "accepted" => CveEnvironmentDisposition::Accepted {
            justification: row.justification.ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!(
                    "accepted CVE disposition lacks justification"
                ))
            })?,
            review_date: row.review_date,
            actor: CveDispositionActor {
                user_id: row.accepted_by.ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("accepted CVE disposition lacks actor"))
                })?,
                display: row.actor_display,
            },
            accepted_at: row.accepted_at.ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!("accepted CVE disposition lacks timestamp"))
            })?,
        },
        "scheduled" => CveEnvironmentDisposition::Scheduled {
            poam_id: row.poam_id.ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!("scheduled CVE disposition lacks POA&M"))
            })?,
            // SECURITY: Build an optional candidate before coherence
            // cleanup. Stale persisted rows fail closed as OPEN instead
            // of turning the complete drawer read into a database error.
            poam: match (
                row.active_poam_id,
                row.poam_human_id,
                row.poam_title,
                row.poam_plan,
                row.poam_target_date,
                row.poam_risk.as_deref(),
                row.poam_assignee,
            ) {
                (
                    Some(id),
                    Some(human_id),
                    Some(title),
                    Some(plan),
                    Some(target_date),
                    Some(risk),
                    Some(assignee),
                ) if row.poam_id == Some(id) => {
                    let risk = match risk {
                        "high" => Some(PoamRisk::High),
                        "medium" => Some(PoamRisk::Medium),
                        "low" => Some(PoamRisk::Low),
                        _ => None,
                    };
                    let assignee = assignee.0;
                    if matches!(
                        &assignee,
                        PoamAssigneeView::User {
                            available: true,
                            ..
                        } | PoamAssigneeView::OidcGroup {
                            available: true,
                            ..
                        }
                    ) {
                        risk.map(|risk| ScheduledPoamMetadata {
                            id,
                            human_id,
                            title,
                            plan,
                            target_date,
                            risk,
                            assignee,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            },
            actor: CveDispositionActor {
                user_id: row.scheduled_by.ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("scheduled CVE disposition lacks actor"))
                })?,
                display: row.actor_display,
            },
            scheduled_at: row.scheduled_at.ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!("scheduled CVE disposition lacks timestamp"))
            })?,
        },
        _ => {
            return Err(PoamError::Database(anyhow::anyhow!(
                "unknown CVE disposition state"
            )));
        }
    };
    Ok(disposition)
}

async fn system_cve_disposition_tx(
    tx: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    cve_id: &str,
    package_name: &str,
) -> Result<Option<CveEnvironmentDisposition>, PoamError> {
    let row = sqlx::query_as::<_, CveDispositionRow>(
        r#"SELECT disposition.system_id AS scope_id,disposition.state,
                  disposition.justification,disposition.review_date,
                  disposition.accepted_by,disposition.accepted_at,
                  disposition.poam_id,disposition.scheduled_by,
                  disposition.scheduled_at,
                  COALESCE(NULLIF(btrim(concat_ws(' ',actor.first_name,actor.last_name)),''),
                           NULLIF(btrim(actor.username),''),actor.email,
                           COALESCE(disposition.accepted_by,disposition.scheduled_by)::text)
                    AS actor_display,
                  poam.id AS active_poam_id,
                  CASE WHEN poam.id IS NOT NULL
                    THEN 'POAM-' || lpad(poam.human_number::text,4,'0')
                  END AS poam_human_id,
                  poam.title AS poam_title,poam.plan AS poam_plan,
                  poam.target_date AS poam_target_date,poam.risk AS poam_risk,
                  CASE WHEN poam.id IS NOT NULL THEN poam_assignee_view(poam) END
                    AS poam_assignee
           FROM cve_current_system_dispositions disposition
           LEFT JOIN users actor ON actor.id=COALESCE(
             disposition.accepted_by,disposition.scheduled_by)
           LEFT JOIN poams poam ON poam.id=disposition.poam_id
             AND poam.status<>'completed'
           WHERE disposition.system_id=$1
             AND disposition.canonical_cve_id=$2
             AND disposition.canonical_package_name=$3"#,
    )
    .bind(system_id)
    .bind(cve_id)
    .bind(package_name)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let disposition = cve_disposition_from_row(row)?;
    if let CveEnvironmentDisposition::Scheduled { poam_id, poam, .. } = &disposition {
        let coherent: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(
                 SELECT 1 FROM poam_cve_finding_links
                 WHERE poam_id=$1 AND system_id=$2 AND canonical_cve_id=$3
                   AND canonical_package_name=$4 AND retired_at IS NULL)"#,
        )
        .bind(poam_id)
        .bind(system_id)
        .bind(cve_id)
        .bind(package_name)
        .fetch_one(&mut **tx)
        .await?;
        // SECURITY: A stale host schedule fails closed as no override. It must
        // not mask a coherent environment default after its exact link is lost.
        if poam.is_none() || !coherent {
            return Ok(None);
        }
    }
    Ok(Some(disposition))
}

async fn retain_coherent_scheduled_dispositions_tx(
    tx: &mut Transaction<'_, Postgres>,
    dispositions: &mut BTreeMap<Uuid, CveEnvironmentDisposition>,
    subjects: &[FleetCveSubject],
    cve_id: &str,
    package_name: &str,
) -> Result<(), PoamError> {
    let scheduled = dispositions
        .iter()
        .filter_map(|(environment_id, disposition)| match disposition {
            CveEnvironmentDisposition::Scheduled { poam_id, poam, .. } => {
                Some((*environment_id, *poam_id, poam.is_some()))
            }
            CveEnvironmentDisposition::Accepted { .. } => None,
        })
        .collect::<Vec<_>>();
    if scheduled.is_empty() {
        return Ok(());
    }
    let overridden_system_ids = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT system_id FROM cve_current_system_dispositions
           WHERE canonical_cve_id=$1 AND canonical_package_name=$2
             AND system_id=ANY($3) ORDER BY system_id"#,
    )
    .bind(cve_id)
    .bind(package_name)
    .bind(
        subjects
            .iter()
            .map(|subject| subject.system_id)
            .collect::<Vec<_>>(),
    )
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect::<BTreeSet<_>>();
    let rows = sqlx::query_as::<_, (Uuid, Uuid, String, Vec<Uuid>)>(
        r#"SELECT requested.environment_id,requested.poam_id,poam.status,
                  COALESCE(array_agg(link.system_id ORDER BY link.system_id)
                    FILTER (WHERE link.system_id IS NOT NULL),'{}'::uuid[])
           FROM UNNEST($1::uuid[],$2::uuid[]) requested(environment_id,poam_id)
           JOIN poams poam ON poam.id=requested.poam_id
            LEFT JOIN poam_cve_finding_links link
              ON link.poam_id=requested.poam_id AND link.retired_at IS NULL
             AND link.canonical_cve_id=$3 AND link.canonical_package_name=$4
             AND EXISTS(SELECT 1 FROM systems system WHERE system.id=link.system_id
                        AND system.environment_id=requested.environment_id)
             AND NOT EXISTS(SELECT 1 FROM cve_current_system_dispositions host
                 WHERE host.system_id=link.system_id
                   AND host.canonical_cve_id=$3
                   AND host.canonical_package_name=$4)
           GROUP BY requested.environment_id,requested.poam_id,poam.status
           ORDER BY requested.environment_id"#,
    )
    .bind(scheduled.iter().map(|row| row.0).collect::<Vec<_>>())
    .bind(scheduled.iter().map(|row| row.1).collect::<Vec<_>>())
    .bind(cve_id)
    .bind(package_name)
    .fetch_all(&mut **tx)
    .await?;
    for (environment_id, poam_id, has_complete_metadata) in scheduled {
        let expected = subjects
            .iter()
            .filter(|subject| {
                subject.environment_id == environment_id
                    && !overridden_system_ids.contains(&subject.system_id)
            })
            .map(|subject| subject.system_id)
            .collect::<BTreeSet<_>>();
        // INVARIANT: Current environment-owned subjects must all have a link.
        // Extra active links remain historical when a host becomes clean or
        // moves away; they must not invalidate the scheduled disposition.
        let coherent = has_complete_metadata
            && rows.iter().any(|row| {
                row.0 == environment_id
                    && row.1 == poam_id
                    && row.2 != "completed"
                    && expected.is_subset(&row.3.iter().copied().collect::<BTreeSet<_>>())
            });
        if !coherent {
            // SECURITY: Corrupt, stale, or completed remediation references
            // fail closed as OPEN instead of claiming current fleet coverage.
            dispositions.remove(&environment_id);
        }
    }
    Ok(())
}

fn fleet_cve_rollup(environments: &[CveAffectedEnvironment]) -> FleetCveTriageRollup {
    let accepted = environments
        .iter()
        .filter(|environment| {
            matches!(
                environment.disposition,
                Some(CveEnvironmentDisposition::Accepted { .. })
            )
        })
        .count();
    let scheduled = environments
        .iter()
        .filter(|environment| {
            matches!(
                environment.disposition,
                Some(CveEnvironmentDisposition::Scheduled { .. })
            )
        })
        .count();
    match (accepted, scheduled, environments.len()) {
        (0, 0, _) => FleetCveTriageRollup::Outstanding,
        (accepted, 0, total) if accepted == total => FleetCveTriageRollup::Accepted,
        (0, scheduled, total) if scheduled == total => FleetCveTriageRollup::Scheduled,
        _ => FleetCveTriageRollup::Partial,
    }
}

/// Returns the visible fleet drawer state for one exact CVE/package identity.
///
/// The read uses only exact observed Current CVE evidence. It does not enqueue a
/// scan, infer an occurrence from mutable package rows, or disclose hidden
/// environments.
///
/// # Errors
///
/// Returns not found when no current subject is visible, validation for an
/// invalid identity, or a database error when the bounded read fails.
async fn fleet_cve_detail_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    cve_id: &str,
    package_name: &str,
) -> Result<FleetCveDetail, PoamError> {
    let subjects = fleet_cve_subjects_tx(tx, actor, cve_id, package_name, None).await?;
    if subjects.is_empty() {
        return Err(PoamError::NotFound);
    }
    let environment_ids = subjects
        .iter()
        .map(|subject| subject.environment_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut dispositions =
        fleet_cve_dispositions_tx(tx, cve_id, package_name, &environment_ids).await?;
    retain_coherent_scheduled_dispositions_tx(
        tx,
        &mut dispositions,
        &subjects,
        cve_id,
        package_name,
    )
    .await?;
    let read_scope = if actor.is_admin {
        crate::queries::cves::CveReadScope::All
    } else {
        crate::queries::cves::CveReadScope::Environments(actor.environment_ids.clone())
    };
    let detail =
        crate::queries::cves::fetch_cve_detail_tx(tx, &read_scope, cve_id, package_name).await?;
    let mut environments = Vec::with_capacity(environment_ids.len());
    for environment_id in environment_ids {
        let environment_subjects = subjects
            .iter()
            .filter(|subject| subject.environment_id == environment_id)
            .collect::<Vec<_>>();
        let environment_name = environment_subjects[0].environment_name.clone();
        let systems = environment_subjects
            .iter()
            .map(|subject| CveAffectedSystemDetail {
                system_id: subject.system_id,
                hostname: subject.hostname.clone(),
                environment_id: Some(subject.environment_id),
                environment: Some(subject.environment_name.clone()),
                primary_ip_address: subject.primary_ip_address.clone(),
                flake_name: subject.flake_name.clone(),
                flake_id: subject.flake_id,
                commit_hash: subject.commit_hash.clone(),
                deployment_policy: subject.deployment_policy.clone(),
                current_package_version: Some(subject.observed_package_version.clone()),
                inventory_authority: SystemCveInventoryAuthority::Exact,
                inventory_section: FleetCveInventorySection::Current,
            })
            .collect::<Vec<_>>();
        environments.push(CveAffectedEnvironment {
            environment_id,
            environment_name,
            affected_system_count: systems.len() as i64,
            exact_affected_system_count: systems.len() as i64,
            legacy_affected_system_count: 0,
            current_affected_system_count: systems.len() as i64,
            scheduled_deployment_target_count: 0,
            historical_inventory_system_count: 0,
            systems,
            disposition: dispositions.remove(&environment_id),
        });
    }
    Ok(FleetCveDetail {
        cve: detail,
        canonical_package_name: package_name.to_owned(),
        rollup: fleet_cve_rollup(&environments),
        affected_system_count: subjects.len() as i64,
        exact_affected_system_count: subjects.len() as i64,
        exact_mutation_target_count: subjects.len() as i64,
        legacy_affected_system_count: 0,
        current_affected_system_count: subjects.len() as i64,
        scheduled_deployment_target_count: 0,
        historical_inventory_system_count: 0,
        no_scan_system_count: 0,
        unassigned_affected_system_count: 0,
        unassigned_systems: Vec::new(),
        environments,
    })
}

/// Returns the visible fleet drawer state for one exact CVE/package identity.
///
/// The read uses only exact observed Current CVE evidence. It does not enqueue a
/// scan, infer an occurrence from mutable package rows, or disclose hidden
/// environments.
///
/// # Errors
///
/// Returns not found when no current subject is visible, validation for an
/// invalid identity, or a database error when the bounded read fails.
pub async fn fleet_cve_detail(
    pool: &PgPool,
    actor: &PoamActor,
    cve_id: &str,
    package_name: &str,
) -> Result<FleetCveDetail, PoamError> {
    require_browser_session(actor)?;
    let cve_id = cve_id.trim().to_ascii_uppercase();
    let package_name = package_name.trim();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    let mut tx = pool.begin().await?;
    let detail = fleet_cve_detail_tx(&mut tx, actor, &cve_id, package_name).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Returns display inventory for one visible fleet CVE/package identity.
///
/// The function separates exact current findings, exact active scheduled
/// deployment targets, and retained historical findings. Dispositions remain
/// attached only to exact current environments. This read does not supply
/// subjects to any mutation; fleet mutations independently call
/// `fleet_cve_subjects_tx`.
///
/// # Errors
///
/// Returns not found when no exact or legacy finding is visible. Returns a
/// validation or database error when the identity or bounded reads fail.
pub async fn fleet_cve_inventory_detail(
    pool: &PgPool,
    actor: &PoamActor,
    cve_id: &str,
    package_name: &str,
) -> Result<FleetCveDetail, PoamError> {
    require_browser_session(actor)?;
    let cve_id = cve_id.trim().to_ascii_uppercase();
    let package_name = package_name.trim();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    let read_scope = if actor.is_admin {
        crate::queries::cves::CveReadScope::All
    } else {
        crate::queries::cves::CveReadScope::Environments(actor.environment_ids.clone())
    };
    let systems = match crate::queries::cves::fetch_cve_inventory_systems(
        pool,
        &read_scope,
        &cve_id,
        Some(package_name),
    )
    .await
    {
        Ok(value) => value,
        Err(error) if crate::queries::cves::is_cve_inventory_overflow(&error) => {
            return Err(PoamError::Validation(
                "cve_scope_too_large",
                "CVE inventory is limited to 1000 affected systems".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    if systems.is_empty() {
        return Err(PoamError::NotFound);
    }

    let exact_detail = match fleet_cve_detail(pool, actor, &cve_id, package_name).await {
        Ok(detail) => Some(detail),
        Err(PoamError::NotFound) => None,
        Err(error) => return Err(error),
    };
    let dispositions = exact_detail
        .as_ref()
        .map(|detail| {
            detail
                .environments
                .iter()
                .map(|environment| (environment.environment_id, environment.disposition.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let mut grouped = BTreeMap::<Uuid, (String, Vec<CveAffectedSystemDetail>)>::new();
    let mut unassigned_systems = Vec::new();
    for system in systems {
        let Some(environment_id) = system.environment_id else {
            unassigned_systems.push(system);
            continue;
        };
        let environment_name = system
            .environment
            .clone()
            .unwrap_or_else(|| "Unknown environment".to_string());
        grouped
            .entry(environment_id)
            .or_insert_with(|| (environment_name, Vec::new()))
            .1
            .push(system);
    }
    let mut environments = Vec::with_capacity(grouped.len());
    for (environment_id, (environment_name, systems)) in grouped {
        let current_system_ids = systems
            .iter()
            .filter(|system| system.inventory_section == FleetCveInventorySection::Current)
            .map(|system| system.system_id)
            .collect::<BTreeSet<_>>();
        let scheduled_system_ids = systems
            .iter()
            .filter(|system| {
                system.inventory_section == FleetCveInventorySection::ScheduledDeploymentTarget
            })
            .map(|system| system.system_id)
            .collect::<BTreeSet<_>>();
        let historical_system_ids = systems
            .iter()
            .filter(|system| system.inventory_section == FleetCveInventorySection::Historical)
            .map(|system| system.system_id)
            .collect::<BTreeSet<_>>();
        let affected_count = current_system_ids.union(&scheduled_system_ids).count() as i64;
        environments.push(CveAffectedEnvironment {
            environment_id,
            environment_name,
            affected_system_count: affected_count,
            exact_affected_system_count: affected_count,
            legacy_affected_system_count: historical_system_ids.len() as i64,
            current_affected_system_count: current_system_ids.len() as i64,
            scheduled_deployment_target_count: scheduled_system_ids.len() as i64,
            historical_inventory_system_count: historical_system_ids.len() as i64,
            systems,
            disposition: dispositions.get(&environment_id).cloned().flatten(),
        });
    }
    let current_count = environments
        .iter()
        .map(|environment| environment.current_affected_system_count)
        .sum::<i64>()
        + unassigned_systems
            .iter()
            .filter(|system| system.inventory_section == FleetCveInventorySection::Current)
            .count() as i64;
    let scheduled_count = environments
        .iter()
        .map(|environment| environment.scheduled_deployment_target_count)
        .sum::<i64>()
        + unassigned_systems
            .iter()
            .filter(|system| {
                system.inventory_section == FleetCveInventorySection::ScheduledDeploymentTarget
            })
            .count() as i64;
    let exact_mutation_target_count = environments
        .iter()
        .map(|environment| environment.current_affected_system_count)
        .sum();
    let historical_count = environments
        .iter()
        .map(|environment| environment.historical_inventory_system_count)
        .sum::<i64>()
        + unassigned_systems
            .iter()
            .filter(|system| system.inventory_section == FleetCveInventorySection::Historical)
            .count() as i64;
    let cve =
        crate::queries::cves::fetch_cve_package_detail(pool, &read_scope, &cve_id, package_name)
            .await?;
    let no_scan_system_count = crate::queries::cves::fetch_cve_fleet_stats(pool, &read_scope)
        .await?
        .no_scan_systems;
    let unassigned_affected_system_ids = unassigned_systems
        .iter()
        .filter(|system| {
            matches!(
                system.inventory_section,
                FleetCveInventorySection::Current
                    | FleetCveInventorySection::ScheduledDeploymentTarget
            )
        })
        .map(|system| system.system_id)
        .collect::<BTreeSet<_>>();
    Ok(FleetCveDetail {
        cve,
        canonical_package_name: package_name.to_owned(),
        rollup: exact_detail
            .as_ref()
            .map(|detail| detail.rollup)
            .unwrap_or(FleetCveTriageRollup::Outstanding),
        affected_system_count: environments
            .iter()
            .map(|environment| environment.affected_system_count)
            .sum::<i64>()
            + unassigned_affected_system_ids.len() as i64,
        exact_affected_system_count: environments
            .iter()
            .map(|environment| environment.exact_affected_system_count)
            .sum::<i64>()
            + unassigned_affected_system_ids.len() as i64,
        exact_mutation_target_count,
        legacy_affected_system_count: historical_count,
        current_affected_system_count: current_count,
        scheduled_deployment_target_count: scheduled_count,
        historical_inventory_system_count: historical_count,
        no_scan_system_count,
        unassigned_affected_system_count: unassigned_affected_system_ids.len() as i64,
        unassigned_systems,
        environments,
    })
}

async fn lock_fleet_cve_scope_tx(
    tx: &mut Transaction<'_, Postgres>,
    cve_id: &str,
    system_ids: &[Uuid],
    package_name: &str,
) -> Result<(), PoamError> {
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(cve_id)
        .execute(&mut **tx)
        .await?;
    // CONCURRENCY: Acquire every level for the complete request before any
    // evidence or lifecycle row is locked. Never interleave policy and exact
    // keys per system; that order deadlocks with fleet operations.
    for system_id in system_ids.iter().copied().collect::<BTreeSet<_>>() {
        crate::services::composite_enforcement::lock_poam_system_key_tx(tx, system_id).await?;
    }
    sqlx::query(
        r#"SELECT lock_poam_finding_key(key.system_id,key.policy_lineage_id)
           FROM (
             SELECT finding.system_id,finding.policy_lineage_id
             FROM poam_findings finding WHERE finding.system_id=ANY($1)
             ORDER BY finding.system_id,finding.policy_lineage_id
           ) key"#,
    )
    .bind(system_ids)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        r#"SELECT lock_poam_cve_finding_key(
                    key.system_id,key.canonical_cve_id,key.canonical_package_name)
           FROM (
             SELECT DISTINCT system_id,canonical_cve_id,canonical_package_name
             FROM (
               SELECT finding.system_id,finding.canonical_cve_id,
                      finding.canonical_package_name
               FROM poam_cve_findings finding WHERE finding.system_id=ANY($1)
               UNION ALL
               SELECT requested.system_id,$2,$3
               FROM unnest($1::uuid[]) requested(system_id)
             ) all_keys
             ORDER BY system_id,canonical_cve_id,canonical_package_name
           ) key"#,
    )
    .bind(system_ids)
    .bind(cve_id)
    .bind(package_name)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn materialize_exact_subjects_tx(
    tx: &mut Transaction<'_, Postgres>,
    poam_id: Uuid,
    actor_id: Uuid,
    baselines: &[CveLinkBaseline],
    cve_id: &str,
    package_name: &str,
) -> Result<Vec<Uuid>, PoamError> {
    let mut finding_ids = Vec::with_capacity(baselines.len());
    for baseline in baselines {
        let finding_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO poam_cve_findings(
                  system_id,canonical_cve_id,canonical_package_name)
               VALUES($1,$2,$3)
               ON CONFLICT(system_id,canonical_cve_id,canonical_package_name)
               DO UPDATE SET canonical_package_name=EXCLUDED.canonical_package_name
               RETURNING id"#,
        )
        .bind(baseline.system_id)
        .bind(cve_id)
        .bind(package_name)
        .fetch_one(&mut **tx)
        .await?;
        if let Err(error) = sqlx::query(
            r#"INSERT INTO poam_cve_finding_links(
                  poam_id,cve_finding_id,system_id,canonical_cve_id,
                  canonical_package_name,baseline_scan_id,
                  baseline_scan_derivation_id,baseline_scan_completed_at,
                  baseline_generation_snapshot_id,baseline_generation,
                  baseline_target_store_path,baseline_occurrence_derivation_path,
                  baseline_observed_package_version,linked_by)
               VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)"#,
        )
        .bind(poam_id)
        .bind(finding_id)
        .bind(baseline.system_id)
        .bind(cve_id)
        .bind(package_name)
        .bind(baseline.scan_id)
        .bind(baseline.scan_derivation_id)
        .bind(baseline.scan_completed_at)
        .bind(baseline.generation_snapshot_id)
        .bind(baseline.generation)
        .bind(&baseline.target_store_path)
        .bind(&baseline.occurrence_derivation_path)
        .bind(&baseline.observed_package_version)
        .bind(actor_id)
        .execute(&mut **tx)
        .await
        {
            return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
        }
        finding_ids.push(finding_id);
    }
    Ok(finding_ids)
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct ReconciliationSubject {
    system_id: Uuid,
    scan_id: Uuid,
    scan_derivation_id: i32,
    scan_completed_at: DateTime<Utc>,
    generation_snapshot_id: Option<Uuid>,
    generation: i32,
    target_store_path: String,
    occurrence_derivation_path: String,
    observed_package_version: String,
}

/// Retires environment-owned CVE links when a system leaves that environment.
///
/// This function runs inside the authorized system-metadata transaction after
/// the caller has locked its CVE keys, both environments, the system sentinel,
/// and its finding keys. It leaves direct host-owned links unchanged. Each
/// immutable link remains in POA&M history, so the destination environment may
/// attach the stable finding to a different active remediation episode.
///
/// # Errors
///
/// Returns a database error if a page cannot be selected or retired. All pages
/// are part of the caller's transaction and must roll back together on error.
pub(crate) async fn retire_moved_environment_cve_links_tx(
    tx: &mut Transaction<'_, Postgres>,
    system_id: Uuid,
    former_environment_id: Uuid,
    actor_id: Uuid,
) -> Result<(), PoamError> {
    // CONCURRENCY: A bounded keyset page prevents a large historical fleet
    // from becoming one unbounded UPDATE. The system/environment/CVE locks
    // already held by the caller protect the selected ownership throughout.
    let mut after = None;
    loop {
        let links = sqlx::query_scalar::<_, Uuid>(
            r#"SELECT link.id FROM poam_cve_finding_links link
               JOIN cve_current_environment_dispositions disposition
                 ON disposition.poam_id=link.poam_id
                AND disposition.environment_id=$2
                AND disposition.canonical_cve_id=link.canonical_cve_id
                AND disposition.canonical_package_name=link.canonical_package_name
                AND disposition.state='scheduled'
               WHERE link.system_id=$1 AND link.retired_at IS NULL
                 AND ($3::uuid IS NULL OR link.id>$3)
                 AND NOT EXISTS (
                   SELECT 1 FROM cve_current_system_dispositions host
                   WHERE host.system_id=link.system_id
                     AND host.canonical_cve_id=link.canonical_cve_id
                     AND host.canonical_package_name=link.canonical_package_name)
               ORDER BY link.id LIMIT 100"#,
        )
        .bind(system_id)
        .bind(former_environment_id)
        .bind(after)
        .fetch_all(&mut **tx)
        .await?;
        if links.is_empty() {
            break;
        }
        sqlx::query(
            r#"UPDATE poam_cve_finding_links
               SET retired_at=clock_timestamp(),retired_by=$2,
                   retirement_reason='environment_moved'
               WHERE id=ANY($1) AND retired_at IS NULL"#,
        )
        .bind(&links)
        .bind(actor_id)
        .execute(&mut **tx)
        .await?;
        after = links.last().copied();
    }
    Ok(())
}

async fn reconciliation_subjects_tx(
    tx: &mut Transaction<'_, Postgres>,
    environment_id: Uuid,
    cve_id: &str,
    package_name: &str,
    poam_id: Uuid,
) -> Result<Vec<ReconciliationSubject>, PoamError> {
    // PERFORMANCE: The anti-join limits work to one page of uncovered current
    // subjects. Linking this page removes it from the next sweep's first page;
    // historical clean links never count toward the current subject page.
    let subjects = sqlx::query_as::<_, ReconciliationSubject>(
        r#"SELECT DISTINCT ON (authority.system_id) authority.system_id,
                  authority.scan_id,authority.derivation_id AS scan_derivation_id,
                  authority.scan_completed_at,authority.generation_snapshot_id,
                  authority.generation,authority.store_path AS target_store_path,
                  observation.observed_derivation_path AS occurrence_derivation_path,
                  observation.observed_package_version
           FROM view_current_cve_authority authority
           JOIN cve_scan_vulnerability_observations observation
             ON observation.scan_id=authority.scan_id
            AND observation.canonical_cve_id=$2
            AND observation.canonical_package_name=$3
            AND NOT observation.is_whitelisted
           WHERE authority.environment_id=$1
             AND NOT EXISTS (
               SELECT 1 FROM cve_current_system_dispositions host
               WHERE host.system_id=authority.system_id
                 AND host.canonical_cve_id=$2
                 AND host.canonical_package_name=$3)
             AND NOT EXISTS (
               SELECT 1 FROM poam_cve_finding_links link
               WHERE link.poam_id=$4 AND link.system_id=authority.system_id
                 AND link.canonical_cve_id=$2
                 AND link.canonical_package_name=$3
                 AND link.retired_at IS NULL)
            ORDER BY authority.system_id,observation.observed_derivation_path
            LIMIT $5"#,
    )
    .bind(environment_id)
    .bind(cve_id)
    .bind(package_name)
    .bind(poam_id)
    .bind(RECONCILIATION_SUBJECT_LIMIT as i64)
    .fetch_all(&mut **tx)
    .await?;
    Ok(subjects)
}

async fn reconcile_scheduled_environment_cve_disposition(
    pool: &PgPool,
    disposition_id: Uuid,
    environment_id: Uuid,
    cve_id: &str,
    package_name: &str,
) -> Result<(), PoamError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(cve_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT id FROM environments WHERE id=$1 FOR UPDATE")
        .bind(environment_id)
        .execute(&mut *tx)
        .await?;
    // CONCURRENCY: Read the policy's POA&M ID without locking its row yet.
    // Acquire system and finding keys before the disposition/POA&M row locks;
    // compare this ID again after all waits before using the missing page.
    let preliminary_poam_id: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT poam_id FROM cve_current_environment_dispositions
           WHERE id=$1 AND environment_id=$2 AND canonical_cve_id=$3
             AND canonical_package_name=$4 AND state='scheduled'"#,
    )
    .bind(disposition_id)
    .bind(environment_id)
    .bind(cve_id)
    .bind(package_name)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(preliminary_poam_id) = preliminary_poam_id else {
        return Ok(());
    };
    let before = reconciliation_subjects_tx(
        &mut tx,
        environment_id,
        cve_id,
        package_name,
        preliminary_poam_id,
    )
    .await?;
    let system_ids = before.iter().map(|row| row.system_id).collect::<Vec<_>>();
    lock_fleet_cve_scope_tx(&mut tx, cve_id, &system_ids, package_name).await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&system_ids)
        .execute(&mut *tx)
        .await?;
    // CONCURRENCY: An earlier missing subject can displace a selected one
    // during a lock wait. Reject that page instead of linking stale evidence.
    // Later missing subjects remain for the next tick. Closure checks the
    // entire affected set independently, so this page cannot authorize it.
    let current = reconciliation_subjects_tx(
        &mut tx,
        environment_id,
        cve_id,
        package_name,
        preliminary_poam_id,
    )
    .await?;
    if before != current {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "Scheduled environment subjects changed while acquiring locks".into(),
        ));
    }
    // SECURITY: An unavailable owner or incomplete plan does not establish a
    // coherent scheduled disposition. Do not attach a new active finding to
    // such a POA&M; a later repaired plan can be retried by the periodic pass.
    let disposition: Option<(Uuid, Uuid)> = sqlx::query_as(
        r#"SELECT disposition.poam_id,disposition.scheduled_by
           FROM cve_environment_dispositions disposition
           JOIN poams poam ON poam.id=disposition.poam_id
            WHERE disposition.id=$1 AND disposition.environment_id=$2
              AND disposition.canonical_cve_id=$3
              AND disposition.canonical_package_name=$4
              AND disposition.retired_at IS NULL AND disposition.state='scheduled'
              AND poam.status<>'completed'
              AND poam.target_date IS NOT NULL
              AND ((poam.owner_kind='user' AND poam.owner_user_id IS NOT NULL
                    AND poam.owner_group_name IS NULL
                    AND EXISTS (SELECT 1 FROM users assignee
                      WHERE assignee.id=poam.owner_user_id AND assignee.is_active
                        AND assignee.user_type='human'))
                OR (poam.owner_kind='oidc_group' AND poam.owner_user_id IS NULL
                    AND poam.owner_group_name IS NOT NULL
                    AND btrim(poam.owner_group_name)<>''
                    AND EXISTS (SELECT 1 FROM oidc_group_mappings mapping
                      WHERE mapping.group_name=poam.owner_group_name)))
            FOR UPDATE OF disposition,poam"#,
    )
    .bind(disposition_id)
    .bind(environment_id)
    .bind(cve_id)
    .bind(package_name)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((poam_id, scheduled_by)) = disposition {
        if poam_id != preliminary_poam_id {
            return Err(PoamError::Conflict(
                "cve_evidence_changed",
                "Scheduled environment POA&M changed while acquiring locks".into(),
            ));
        }
        let missing = current
            .iter()
            .map(|row| CveLinkBaseline {
                system_id: row.system_id,
                scan_id: row.scan_id,
                scan_derivation_id: row.scan_derivation_id,
                scan_completed_at: row.scan_completed_at,
                generation_snapshot_id: row.generation_snapshot_id,
                generation: row.generation,
                target_store_path: row.target_store_path.clone(),
                occurrence_derivation_path: row.occurrence_derivation_path.clone(),
                observed_package_version: row.observed_package_version.clone(),
            })
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            // PERSISTENCE: linked_by attributes the automatic link to the
            // FK-backed original scheduling decision, not a new operator act.
            materialize_exact_subjects_tx(
                &mut tx,
                poam_id,
                scheduled_by,
                &missing,
                cve_id,
                package_name,
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Repairs one bounded keyset page of active scheduled environment CVE scopes.
///
/// Each scope repairs at most 100 missing members per tick. A returned cursor
/// advances even when a scope still has missing members; `None` wraps the
/// periodic sweep to its first page. Failed scopes also retry on wrap.
///
/// # Errors
///
/// Returns a database error when candidate paging fails. Individual scope
/// failures are logged and do not commit partial links or block later scopes.
///
/// # Examples
///
/// ```no_run
/// # async fn sweep(pool: &sqlx::PgPool) -> Result<(), crystal_forge::services::poam::PoamError> {
/// let mut cursor = None;
/// loop {
///     cursor = crystal_forge::services::poam::reconcile_scheduled_environment_cve_page(
///         pool, cursor,
///     ).await?;
///     if cursor.is_none() {
///         break;
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub async fn reconcile_scheduled_environment_cve_page(
    pool: &PgPool,
    after: Option<Uuid>,
) -> Result<Option<Uuid>, PoamError> {
    let rows = sqlx::query_as::<_, (Uuid, Uuid, String, String)>(
        r#"SELECT disposition.id,disposition.environment_id,
                  disposition.canonical_cve_id,disposition.canonical_package_name
           FROM cve_environment_dispositions disposition
           JOIN poams poam ON poam.id=disposition.poam_id
           WHERE disposition.retired_at IS NULL AND disposition.state='scheduled'
             AND poam.status<>'completed'
             AND ($1::uuid IS NULL OR disposition.id>$1)
           ORDER BY disposition.id LIMIT $2"#,
    )
    .bind(after)
    .bind(RECONCILIATION_PAGE_SIZE + 1)
    .fetch_all(pool)
    .await?;
    let has_more = rows.len() > RECONCILIATION_PAGE_SIZE as usize;
    let mut cursor = None;
    for (id, environment_id, cve_id, package_name) in
        rows.into_iter().take(RECONCILIATION_PAGE_SIZE as usize)
    {
        if let Err(error) = reconcile_scheduled_environment_cve_disposition(
            pool,
            id,
            environment_id,
            &cve_id,
            &package_name,
        )
        .await
        {
            tracing::warn!(disposition_id = %id, error = ?error,
                "Scheduled CVE membership repair will retry on the next sweep");
        }
        cursor = Some(id);
    }
    Ok(if has_more { cursor } else { None })
}

/// Repairs scheduled CVE membership affected by a committed system-state change.
///
/// The system ID only scopes candidate discovery; the service resolves current
/// evidence and disposition under its own ordered locks.
///
/// # Errors
///
/// Returns an error if more than 16 scheduled scopes need repair or a selected
/// scope fails its bounded, post-lock evidence checks.
pub async fn reconcile_scheduled_environment_cves_for_system(
    pool: &PgPool,
    system_id: Uuid,
) -> Result<(), PoamError> {
    let rows = sqlx::query_as::<_, (Uuid, Uuid, String, String)>(
        r#"SELECT disposition.id,disposition.environment_id,
                  disposition.canonical_cve_id,disposition.canonical_package_name
           FROM systems system
           JOIN cve_environment_dispositions disposition
             ON disposition.environment_id=system.environment_id
            AND disposition.retired_at IS NULL AND disposition.state='scheduled'
           JOIN poams poam ON poam.id=disposition.poam_id AND poam.status<>'completed'
           WHERE system.id=$1 ORDER BY disposition.id LIMIT $2"#,
    )
    .bind(system_id)
    .bind(RECONCILIATION_PAGE_SIZE + 1)
    .fetch_all(pool)
    .await?;
    if rows.len() > RECONCILIATION_PAGE_SIZE as usize {
        return Err(PoamError::Conflict(
            "cve_scope_too_large",
            "System environment has more than 16 scheduled CVE scopes".into(),
        ));
    }
    for (id, environment_id, cve_id, package_name) in rows {
        reconcile_scheduled_environment_cve_disposition(
            pool,
            id,
            environment_id,
            &cve_id,
            &package_name,
        )
        .await?;
    }
    Ok(())
}

/// Schedules best-effort repair after a committed system or host decision change.
///
/// The periodic keyset sweep retries failures; this hook never changes the
/// outcome of the triggering request.
pub fn schedule_scheduled_environment_cve_reconciliation_for_system(
    pool: &PgPool,
    system_id: Uuid,
) {
    let pool = pool.clone();
    tokio::spawn(async move {
        if let Err(error) = reconcile_scheduled_environment_cves_for_system(&pool, system_id).await
        {
            tracing::warn!(%system_id, error = ?error,
                "Scheduled CVE membership repair deferred to periodic sweep");
        }
    });
}

/// Schedules bounded best-effort repair for systems using a sealed exact scan.
///
/// Scan completion remains successful if repair is delayed or a scan affects
/// more than 100 current systems; the periodic sweep covers those cases.
pub fn schedule_scheduled_environment_cve_reconciliation_for_scan(pool: &PgPool, scan_id: Uuid) {
    let pool = pool.clone();
    tokio::spawn(async move {
        let systems = sqlx::query_scalar::<_, Uuid>(
            "SELECT system_id FROM view_current_cve_authority WHERE scan_id=$1 ORDER BY system_id LIMIT 101",
        )
        .bind(scan_id)
        .fetch_all(&pool)
        .await;
        match systems {
            Ok(systems) if systems.len() <= RECONCILIATION_SUBJECT_LIMIT => {
                for system_id in systems {
                    if let Err(error) =
                        reconcile_scheduled_environment_cves_for_system(&pool, system_id).await
                    {
                        tracing::warn!(%scan_id, %system_id, error = ?error,
                            "Scheduled CVE scan membership repair deferred to periodic sweep");
                    }
                }
            }
            Ok(_) => tracing::warn!(%scan_id,
                "Exact scan covers over 100 systems; periodic CVE repair will cover them"),
            Err(error) => tracing::warn!(%scan_id, error = %error,
                "Scheduled CVE scan membership repair deferred to periodic sweep"),
        }
    });
}

/// Schedules best-effort repair for one committed environment disposition.
///
/// The scheduled scope and original actor are reloaded by the repair service;
/// no caller-supplied user or current evidence authorizes a link.
pub fn schedule_scheduled_environment_cve_reconciliation_for_environment(
    pool: &PgPool,
    environment_id: Uuid,
    cve_id: String,
    package_name: String,
) {
    let pool = pool.clone();
    tokio::spawn(async move {
        let row = sqlx::query_scalar::<_, Uuid>(
            r#"SELECT id FROM cve_current_environment_dispositions
               WHERE environment_id=$1 AND canonical_cve_id=$2
                 AND canonical_package_name=$3 AND state='scheduled'"#,
        )
        .bind(environment_id)
        .bind(&cve_id)
        .bind(&package_name)
        .fetch_optional(&pool)
        .await;
        match row {
            Ok(Some(id)) => {
                if let Err(error) = reconcile_scheduled_environment_cve_disposition(
                    &pool,
                    id,
                    environment_id,
                    &cve_id,
                    &package_name,
                )
                .await
                {
                    tracing::warn!(%id, error = ?error,
                        "Scheduled CVE environment repair deferred to periodic sweep");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%environment_id, error = %error,
                "Scheduled CVE environment repair deferred to periodic sweep"),
        }
    });
}

async fn insert_fleet_cve_poam_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    subjects: &[FleetCveSubject],
    cve_id: &str,
    package_name: &str,
    request: &FleetCvePoamRequest,
    resolved_assignee: &ResolvedAssignee,
    clock: &dyn PoamClock,
) -> Result<Uuid, PoamError> {
    let poam_id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO poams(title,plan,owner,owner_kind,owner_user_id,
              owner_group_name,target_date,risk,created_by)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id"#,
    )
    .bind(request.title.trim())
    .bind(request.plan.trim())
    .bind(&resolved_assignee.owner)
    .bind(resolved_assignee.kind)
    .bind(resolved_assignee.user_id)
    .bind(resolved_assignee.group_name.as_deref())
    .bind(request.target_date)
    .bind(request.risk.as_str())
    .bind(actor.user_id)
    .fetch_one(&mut **tx)
    .await?;
    materialize_exact_subjects_tx(
        tx,
        poam_id,
        actor.user_id,
        &subjects
            .iter()
            .map(FleetCveSubject::baseline)
            .collect::<Vec<_>>(),
        cve_id,
        package_name,
    )
    .await?;
    if request.default_milestones {
        for (ordinal, (offset, title)) in [14_i64, 28, 35, 49, 56]
            .into_iter()
            .zip([
                "Update NixOS module",
                "Deploy to staging",
                "Validate new configuration",
                "Deploy to production",
                "Verify CVE remediation passes",
            ])
            .enumerate()
        {
            let target_date = if ordinal == 4 {
                request.target_date
            } else {
                (clock.today() + Duration::days(offset)).min(request.target_date)
            };
            sqlx::query("INSERT INTO poam_milestones(poam_id,ordinal,title,target_date,created_by,updated_by) VALUES($1,$2,$3,$4,$5,$5)")
                .bind(poam_id).bind(ordinal as i32).bind(title).bind(target_date)
                .bind(actor.user_id).execute(&mut **tx).await?;
        }
    }
    insert_activity_and_audit(
        tx,
        poam_id,
        actor.user_id,
        &actor.identifier,
        "created",
        &json!({
            "poam_id":poam_id,"revision":1,"source":"fleet_cve_triage",
            "canonical_cve_id":cve_id,"canonical_package_name":package_name,
            "subject_count":subjects.len()
        }),
        actor.request_origin.as_deref(),
        actor.access_token_id(),
    )
    .await?;
    Ok(poam_id)
}

async fn compatible_existing_fleet_poam_tx(
    tx: &mut Transaction<'_, Postgres>,
    poam_id: Uuid,
    request: &FleetCvePoamRequest,
    assignee: &ResolvedAssignee,
    expected_system_ids: &BTreeSet<Uuid>,
    cve_id: &str,
    package_name: &str,
    allow_compatible_overlap: bool,
) -> Result<bool, PoamError> {
    let row: Option<(
        String,
        String,
        String,
        Option<String>,
        Option<Uuid>,
        Option<String>,
        Option<NaiveDate>,
        String,
        String,
    )> = sqlx::query_as(
        r#"SELECT title,plan,owner,owner_kind,owner_user_id,owner_group_name,
                  target_date,risk,status FROM poams WHERE id=$1 FOR SHARE"#,
    )
    .bind(poam_id)
    .fetch_optional(&mut **tx)
    .await?;
    let metadata_matches = row.is_some_and(|row| {
        row.0 == request.title.trim()
            && row.1 == request.plan.trim()
            && row.2 == assignee.owner
            && row.3.as_deref() == assignee.kind
            && row.4 == assignee.user_id
            && row.5 == assignee.group_name
            && row.6 == Some(request.target_date)
            && row.7 == request.risk.as_str()
            && row.8 != "completed"
    });
    if !metadata_matches {
        return Ok(false);
    }
    let active_policy_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM poam_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
    )
    .bind(poam_id)
    .fetch_one(&mut **tx)
    .await?;
    let active_exact_subjects = sqlx::query_as::<_, (Uuid, String, String)>(
        r#"SELECT system_id,canonical_cve_id,canonical_package_name
           FROM poam_cve_finding_links
           WHERE poam_id=$1 AND retired_at IS NULL
           ORDER BY system_id,canonical_cve_id,canonical_package_name"#,
    )
    .bind(poam_id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect::<BTreeSet<_>>();
    let expected_subjects = expected_system_ids
        .iter()
        .map(|system_id| (*system_id, cve_id.to_owned(), package_name.to_owned()))
        .collect::<BTreeSet<_>>();
    let exact_subjects_match = if allow_compatible_overlap {
        // CONCURRENCY: The canonical CVE lock serializes changes to every
        // same-CVE link before this read. A System Detail action can reuse a
        // compatible POA&M shared by another environment or expand a host-only
        // POA&M to the complete derived environment subject set.
        (expected_subjects.is_subset(&active_exact_subjects)
            || active_exact_subjects.is_subset(&expected_subjects))
            && active_exact_subjects
                .iter()
                .all(|row| row.1 == cve_id && row.2 == package_name)
    } else {
        // INVARIANT: A scheduled environment owns its current affected subset;
        // historical clean or moved-out links remain in the remediation episode.
        !active_exact_subjects.is_empty()
            && active_exact_subjects
                .iter()
                .all(|row| row.1 == cve_id && row.2 == package_name)
    };
    Ok(active_policy_count == 0 && exact_subjects_match)
}

fn system_cve_triage_detail_from_subjects(
    selected_system_id: Uuid,
    cve_id: &str,
    package_name: &str,
    subjects: &[FleetCveSubject],
    host_disposition: Option<CveEnvironmentDisposition>,
    environment_disposition: Option<CveEnvironmentDisposition>,
) -> Result<SystemCveTriageDetail, PoamError> {
    let selected = subjects
        .iter()
        .find(|subject| subject.system_id == selected_system_id)
        .ok_or(PoamError::NotFound)?;
    let systems = subjects
        .iter()
        .map(|subject| CveAffectedSystemDetail {
            system_id: subject.system_id,
            hostname: subject.hostname.clone(),
            environment_id: Some(subject.environment_id),
            environment: Some(subject.environment_name.clone()),
            primary_ip_address: subject.primary_ip_address.clone(),
            flake_name: subject.flake_name.clone(),
            flake_id: subject.flake_id,
            commit_hash: subject.commit_hash.clone(),
            deployment_policy: subject.deployment_policy.clone(),
            current_package_version: Some(subject.observed_package_version.clone()),
            inventory_authority: SystemCveInventoryAuthority::Exact,
            inventory_section: FleetCveInventorySection::Current,
        })
        .collect::<Vec<_>>();
    let (effective_disposition, effective_source) = if let Some(disposition) = &host_disposition {
        (
            Some(disposition.clone()),
            SystemCveEffectiveDispositionSource::Host,
        )
    } else if let Some(disposition) = &environment_disposition {
        (
            Some(disposition.clone()),
            SystemCveEffectiveDispositionSource::Environment,
        )
    } else {
        (None, SystemCveEffectiveDispositionSource::None)
    };
    Ok(SystemCveTriageDetail {
        canonical_cve_id: cve_id.to_owned(),
        canonical_package_name: package_name.to_owned(),
        scope: SystemCveTriageScope {
            kind: SystemCveTriageScopeKind::CurrentExactAffectedHostsInEnvironment,
            selected_system_id,
            selected_system_hostname: selected.hostname.clone(),
            environment_id: selected.environment_id,
            environment_name: selected.environment_name.clone(),
            exact_affected_system_count: systems.len() as i64,
        },
        systems,
        host_disposition,
        environment_disposition,
        disposition: effective_disposition.clone(),
        effective_disposition,
        effective_source,
    })
}

async fn system_cve_triage_detail_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    selected_system_id: Uuid,
    cve_id: &str,
    package_name: &str,
) -> Result<SystemCveTriageDetail, PoamError> {
    if !actor_can_access_systems_tx(tx, actor, &[selected_system_id]).await? {
        return Err(PoamError::NotFound);
    }
    let environment_id: Option<Uuid> =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 AND is_active")
            .bind(selected_system_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let environment_id = environment_id.ok_or(PoamError::NotFound)?;
    let subjects =
        fleet_cve_subjects_tx(tx, actor, cve_id, package_name, Some(&[environment_id])).await?;
    if !subjects
        .iter()
        .any(|subject| subject.system_id == selected_system_id)
    {
        return Err(PoamError::NotFound);
    }
    let mut dispositions =
        fleet_cve_dispositions_tx(tx, cve_id, package_name, &[environment_id]).await?;
    require_restricted_disposition_visibility_tx(tx, actor, dispositions.values()).await?;
    retain_coherent_scheduled_dispositions_tx(
        tx,
        &mut dispositions,
        &subjects,
        cve_id,
        package_name,
    )
    .await?;
    let host_disposition =
        system_cve_disposition_tx(tx, selected_system_id, cve_id, package_name).await?;
    require_restricted_disposition_visibility_tx(tx, actor, host_disposition.iter()).await?;
    system_cve_triage_detail_from_subjects(
        selected_system_id,
        cve_id,
        package_name,
        &subjects,
        host_disposition,
        dispositions.remove(&environment_id),
    )
}

/// Returns System Detail triage state for one current exact occurrence.
///
/// The server derives the selected system's current environment and includes
/// every current exact affected host in that environment. Legacy, stale,
/// whitelisted, and no-scan inventory cannot produce this detail.
///
/// Restricted credentials require audience `mcp` or `api`, an unexpired grant, and both
/// `cves:read` and `poams:read` because the response includes related metadata.
/// The read reloads the active owner's roles and memberships and intersects
/// them with the original environment grant; Admin ownership cannot widen it.
/// Browser-session behavior is unchanged.
///
/// # Errors
///
/// Returns not found when the system is hidden or lacks the selected current
/// exact occurrence. An unsafe shared POA&M, including a hidden recorded subject,
/// fails the whole response with [`PoamError::NotFound`], not a partial plan.
/// Returns [`PoamError::Forbidden`] for denied owner or credential authority,
/// or validation or database errors for invalid input or persistence failures.
pub async fn system_cve_triage_detail(
    pool: &PgPool,
    actor: &PoamActor,
    selected_system_id: Uuid,
    cve_id: &str,
    package_name: &str,
) -> Result<SystemCveTriageDetail, PoamError> {
    let cve_id = cve_id.trim().to_ascii_uppercase();
    let package_name = package_name.trim();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let actor = current_reading_actor_tx(&mut tx, actor).await?;
    let detail =
        system_cve_triage_detail_tx(&mut tx, &actor, selected_system_id, &cve_id, package_name)
            .await?;
    tx.commit().await?;
    Ok(detail)
}

#[derive(Debug, Clone, Copy)]
enum CveTriageMutationScope {
    Fleet,
    System {
        selected_system_id: Uuid,
        environment_id: Uuid,
    },
}

enum CveTriageMutationResult {
    Fleet(FleetCveTriageResponse),
    System(SystemCveTriageResponse),
    Conversion(CveAcceptanceConversion),
}

/// Applies environment-scoped exact-CVE triage in one transaction.
///
/// The server derives every subject from exact observed Current CVE evidence.
/// The request cannot supply or omit host identities. All scheduled environments
/// use one POA&M, while accepted environments produce no remediation or PASS
/// evidence. The operation reloads authorization after its writer locks and
/// builds the response before commit.
///
/// # Errors
///
/// Returns authorization, validation, bounded typed conflict, not-found, or
/// database errors when the complete action set cannot commit atomically.
pub async fn triage_fleet_cve(
    pool: &PgPool,
    actor: &PoamActor,
    cve_id: &str,
    request: FleetCveTriageRequest,
    clock: &dyn PoamClock,
) -> Result<FleetCveTriageResponse, PoamError> {
    for retry in 0..3 {
        match triage_cve_once(
            pool,
            actor,
            cve_id,
            request.clone(),
            CveTriageMutationScope::Fleet,
            clock,
            None,
        )
        .await
        {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            Ok(CveTriageMutationResult::Fleet(response)) => return Ok(response),
            Ok(CveTriageMutationResult::System(_)) => {
                return Err(PoamError::Database(anyhow::anyhow!(
                    "fleet CVE triage returned system detail"
                )));
            }
            Ok(CveTriageMutationResult::Conversion(_)) => {
                unreachable!("ordinary fleet triage cannot convert")
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

/// Applies one disposition to a selected system's host or environment scope.
///
/// The request cannot provide system, environment, or host-list identities.
/// Host scope changes only the path system's exact finding. Environment scope
/// derives and changes all current exact subjects in the path system's current
/// environment. A host disposition takes precedence on reads.
///
/// # Errors
///
/// Returns authorization, validation, bounded typed conflict, not-found, or
/// database errors when the selected mutation cannot commit atomically.
pub async fn triage_system_cve(
    pool: &PgPool,
    actor: &PoamActor,
    selected_system_id: Uuid,
    cve_id: &str,
    request: SystemCveTriageRequest,
    clock: &dyn PoamClock,
) -> Result<SystemCveTriageResponse, PoamError> {
    if request.scope == SystemCveTriageScopeChoice::Host {
        for retry in 0..3 {
            match triage_system_host_cve_once(
                pool,
                actor,
                selected_system_id,
                cve_id,
                request.clone(),
                clock,
                None,
            )
            .await
            {
                Err(PoamError::Database(error))
                    if retry < 2 && is_serialization_failure(&error) =>
                {
                    continue;
                }
                result => return result.map(|(response, _)| response),
            }
        }
        unreachable!();
    }
    let current = system_cve_triage_detail(
        pool,
        actor,
        selected_system_id,
        cve_id,
        &request.canonical_package_name,
    )
    .await?;
    let environment_id = current.scope.environment_id;
    let action = match request.action {
        SystemCveTriageAction::LeaveOpen => {
            CveEnvironmentTriageAction::LeaveOpen { environment_id }
        }
        SystemCveTriageAction::AcceptRisk {
            justification,
            review_date,
        } => CveEnvironmentTriageAction::AcceptRisk {
            environment_id,
            justification,
            review_date,
        },
        SystemCveTriageAction::SchedulePatch => {
            CveEnvironmentTriageAction::SchedulePatch { environment_id }
        }
    };
    let fleet_request = FleetCveTriageRequest {
        canonical_package_name: request.canonical_package_name,
        actions: vec![action],
        poam: request.poam,
    };
    for retry in 0..3 {
        match triage_cve_once(
            pool,
            actor,
            cve_id,
            fleet_request.clone(),
            CveTriageMutationScope::System {
                selected_system_id,
                environment_id,
            },
            clock,
            None,
        )
        .await
        {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            Ok(CveTriageMutationResult::System(response)) => return Ok(response),
            Ok(CveTriageMutationResult::Fleet(_)) => {
                return Err(PoamError::Database(anyhow::anyhow!(
                    "system CVE triage returned fleet detail"
                )));
            }
            Ok(CveTriageMutationResult::Conversion(_)) => {
                unreachable!("ordinary system triage cannot convert")
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

async fn triage_system_host_cve_once(
    pool: &PgPool,
    actor: &PoamActor,
    selected_system_id: Uuid,
    cve_id: &str,
    request: SystemCveTriageRequest,
    clock: &dyn PoamClock,
    conversion: Option<CveAcceptanceSource>,
) -> Result<(SystemCveTriageResponse, Option<CveAcceptanceConversion>), PoamError> {
    require_mutator(actor)?;
    let cve_id = cve_id.trim().to_ascii_uppercase();
    let package_name = request.canonical_package_name.trim().to_owned();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        &package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    let schedules = matches!(request.action, SystemCveTriageAction::SchedulePatch);
    if schedules != request.poam.is_some() {
        return Err(PoamError::Validation(
            "invalid_poam_payload",
            "Provide one POA&M payload exactly when the host schedules patching".into(),
        ));
    }
    if let SystemCveTriageAction::AcceptRisk { justification, .. } = &request.action {
        if !(10..=2_000).contains(&justification.trim().len()) {
            return Err(PoamError::Validation(
                "invalid_acceptance_justification",
                "Acceptance justification must be between 10 and 2000 bytes".into(),
            ));
        }
    }
    if let Some(poam) = &request.poam {
        if poam.title.trim().is_empty() || poam.plan.trim().is_empty() {
            return Err(PoamError::Validation(
                "invalid_poam_payload",
                "Scheduled remediation requires a title and plan".into(),
            ));
        }
        validate_text_length(&poam.title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
        validate_text_length(&poam.plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
        if matches!(poam.assignee, PoamAssigneeRequest::Unassigned) {
            return Err(PoamError::Validation(
                "invalid_poam_assignee",
                "Scheduled remediation requires a typed user or group assignee".into(),
            ));
        }
    }

    let mut tx = pool.begin().await?;
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(&cve_id)
        .execute(&mut *tx)
        .await?;
    let environment_id: Uuid =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 AND is_active")
            .bind(selected_system_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
            .ok_or(PoamError::NotFound)?;
    let before = fleet_cve_subjects_tx(
        &mut tx,
        actor,
        &cve_id,
        &package_name,
        Some(&[environment_id]),
    )
    .await?;
    let before_selected = before
        .iter()
        .find(|subject| subject.system_id == selected_system_id)
        .cloned()
        .ok_or(PoamError::NotFound)?;
    // CONCURRENCY: Host and environment writers share the canonical order:
    // CVE, sorted system sentinels, policy keys, then exact finding keys.
    lock_fleet_cve_scope_tx(&mut tx, &cve_id, &[selected_system_id], &package_name).await?;
    sqlx::query("SELECT id FROM systems WHERE id=$1 FOR UPDATE")
        .bind(selected_system_id)
        .execute(&mut *tx)
        .await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    let current_environment_id: Option<Uuid> =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 AND is_active")
            .bind(selected_system_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    if current_environment_id != Some(environment_id) {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The selected system's environment changed; refresh and retry".into(),
        ));
    }
    let subjects = fleet_cve_subjects_tx(
        &mut tx,
        &actor,
        &cve_id,
        &package_name,
        Some(&[environment_id]),
    )
    .await?;
    let selected = subjects
        .iter()
        .find(|subject| subject.system_id == selected_system_id)
        .cloned()
        .ok_or_else(|| {
            PoamError::Conflict(
                "cve_evidence_changed",
                "The selected system no longer has the current exact occurrence; refresh and retry"
                    .into(),
            )
        })?;
    if selected != before_selected {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The selected system's exact occurrence changed; refresh and retry".into(),
        ));
    }

    if let Some(source) = conversion {
        conversion_source_guard_tx(&mut tx, source, selected_system_id, &cve_id, &package_name)
            .await?;
    }

    let current_host: Option<(String, Option<Uuid>)> = sqlx::query_as(
        r#"SELECT state,poam_id FROM cve_current_system_dispositions
           WHERE system_id=$1 AND canonical_cve_id=$2
             AND canonical_package_name=$3 FOR UPDATE"#,
    )
    .bind(selected_system_id)
    .bind(&cve_id)
    .bind(&package_name)
    .fetch_optional(&mut *tx)
    .await?;
    let active_link_poam: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT poam_id FROM poam_cve_finding_links
           WHERE system_id=$1 AND canonical_cve_id=$2
             AND canonical_package_name=$3 AND retired_at IS NULL"#,
    )
    .bind(selected_system_id)
    .bind(&cve_id)
    .bind(&package_name)
    .fetch_optional(&mut *tx)
    .await?;
    let inherited_poam_id: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT poam_id FROM cve_current_environment_dispositions
           WHERE environment_id=$1 AND canonical_cve_id=$2
             AND canonical_package_name=$3 AND state='scheduled'"#,
    )
    .bind(environment_id)
    .bind(&cve_id)
    .bind(&package_name)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let resolved_assignee = match request.poam.as_ref() {
        Some(poam) => Some(resolve_assignee_tx(&mut tx, &poam.assignee).await?),
        None => None,
    };
    let mut poam_id = None;
    let mut poam_reused = false;
    if let Some(poam_request) = request.poam.as_ref() {
        let assignee = resolved_assignee.as_ref().ok_or_else(|| {
            PoamError::Database(anyhow::anyhow!("scheduled host lacks a resolved assignee"))
        })?;
        if let Some(existing_id) = active_link_poam {
            if compatible_existing_fleet_poam_tx(
                &mut tx,
                existing_id,
                poam_request,
                assignee,
                &[selected_system_id].into_iter().collect(),
                &cve_id,
                &package_name,
                true,
            )
            .await?
            {
                poam_id = Some(existing_id);
                poam_reused = true;
            } else {
                return Err(PoamError::ConflictDetails(
                    "cve_subjects_already_managed",
                    "The host is managed by an incompatible POA&M".into(),
                    json!({"subjects":[CveTriageConflictSubject {
                        system_id:selected.system_id,
                        hostname:selected.hostname.clone(),
                        environment_id:selected.environment_id,
                        poam_id:Some(existing_id),
                    }],"truncated":false}),
                ));
            }
        } else {
            poam_id = Some(
                insert_fleet_cve_poam_tx(
                    &mut tx,
                    &actor,
                    std::slice::from_ref(&selected),
                    &cve_id,
                    &package_name,
                    poam_request,
                    assignee,
                    clock,
                )
                .await?,
            );
        }
    }

    let now = clock.now();
    if !schedules && let Some(active_poam_id) = active_link_poam {
        let current_host_poam = current_host
            .as_ref()
            .and_then(|(state, poam_id)| (state == "scheduled").then_some(*poam_id).flatten());
        if current_host_poam != Some(active_poam_id) && inherited_poam_id != Some(active_poam_id) {
            return Err(PoamError::ConflictDetails(
                "cve_subjects_already_managed",
                "The host is managed by an incompatible POA&M".into(),
                json!({"subjects":[CveTriageConflictSubject {
                    system_id:selected.system_id,
                    hostname:selected.hostname.clone(),
                    environment_id:selected.environment_id,
                    poam_id:Some(active_poam_id),
                }],"truncated":false}),
            ));
        }
        let keep_inherited_link = matches!(request.action, SystemCveTriageAction::LeaveOpen)
            && inherited_poam_id == Some(active_poam_id);
        if !keep_inherited_link {
            let active_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM poam_cve_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
            )
            .bind(active_poam_id)
            .fetch_one(&mut *tx)
            .await?;
            if active_count <= 1 {
                let can_detach_host_only: bool = sqlx::query_scalar(
                    r#"SELECT NOT EXISTS(
                         SELECT 1 FROM cve_environment_dispositions
                         WHERE poam_id=$1)
                       AND 1=(SELECT COUNT(DISTINCT ROW(
                         system_id,canonical_cve_id,canonical_package_name))
                         FROM poam_cve_finding_links WHERE poam_id=$1)"#,
                )
                .bind(active_poam_id)
                .fetch_one(&mut *tx)
                .await?;
                if current_host_poam != Some(active_poam_id) || !can_detach_host_only {
                    return Err(PoamError::ConflictDetails(
                        "poam_final_subject",
                        "Changing this host disposition would remove the final active subject from a POA&M".into(),
                        json!({"poam_ids":[active_poam_id]}),
                    ));
                }
            }
            // PERSISTENCE: A host override owns its exact subject. Retire only
            // that link; peer environment subjects and disposition history stay
            // active.
            sqlx::query(
                r#"UPDATE poam_cve_finding_links
                   SET retired_at=$5,retired_by=$6,retirement_reason='host_triage_changed'
                   WHERE poam_id=$1 AND system_id=$2 AND canonical_cve_id=$3
                     AND canonical_package_name=$4 AND retired_at IS NULL"#,
            )
            .bind(active_poam_id)
            .bind(selected_system_id)
            .bind(&cve_id)
            .bind(&package_name)
            .bind(now)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    // CONCURRENCY: Retire the host decision before restoring an inherited
    // environment link. The database replay guard must not see a still-active
    // accepted-risk override during this same locked transaction.
    sqlx::query(
        r#"UPDATE cve_system_dispositions
           SET retired_at=$4,retired_by=$5,retirement_reason=$6
           WHERE system_id=$1 AND canonical_cve_id=$2
             AND canonical_package_name=$3 AND retired_at IS NULL"#,
    )
    .bind(selected_system_id)
    .bind(&cve_id)
    .bind(&package_name)
    .bind(now)
    .bind(actor.user_id)
    .bind(if conversion.is_some() {
        "converted_to_poam"
    } else if matches!(request.action, SystemCveTriageAction::LeaveOpen) {
        "host_triage_open"
    } else {
        "host_triage_changed"
    })
    .execute(&mut *tx)
    .await?;
    if matches!(request.action, SystemCveTriageAction::LeaveOpen) {
        if let Some(inherited_poam_id) = inherited_poam_id {
            let active_system_ids = sqlx::query_scalar::<_, Uuid>(
                r#"SELECT link.system_id FROM poam_cve_finding_links link
                   JOIN systems system ON system.id=link.system_id
                   JOIN poams poam ON poam.id=link.poam_id AND poam.status<>'completed'
                   WHERE link.poam_id=$1 AND link.canonical_cve_id=$2
                     AND link.canonical_package_name=$3 AND link.retired_at IS NULL
                     AND system.environment_id=$4 ORDER BY link.system_id"#,
            )
            .bind(inherited_poam_id)
            .bind(&cve_id)
            .bind(&package_name)
            .bind(environment_id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
            let other_overridden_system_ids = sqlx::query_scalar::<_, Uuid>(
                r#"SELECT system_id FROM cve_current_system_dispositions
                   WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                     AND system_id=ANY($3) AND system_id<>$4 ORDER BY system_id"#,
            )
            .bind(&cve_id)
            .bind(&package_name)
            .bind(
                subjects
                    .iter()
                    .map(|subject| subject.system_id)
                    .collect::<Vec<_>>(),
            )
            .bind(selected_system_id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
            let expected_inherited = subjects
                .iter()
                .filter(|subject| !other_overridden_system_ids.contains(&subject.system_id))
                .map(|subject| subject.system_id)
                .collect::<BTreeSet<_>>();
            let active_inherited_system_ids = active_system_ids
                .difference(&other_overridden_system_ids)
                .copied()
                .collect::<BTreeSet<_>>();
            let mut expected_without_selected = expected_inherited.clone();
            expected_without_selected.remove(&selected_system_id);
            if active_inherited_system_ids == expected_without_selected {
                // PERSISTENCE: Clearing a host schedule can expose an older
                // environment schedule. Restore only its missing exact link;
                // never change POA&M status or create verification evidence.
                materialize_exact_subjects_tx(
                    &mut tx,
                    inherited_poam_id,
                    actor.user_id,
                    &[selected.baseline()],
                    &cve_id,
                    &package_name,
                )
                .await?;
            }
        }
    }
    match &request.action {
        SystemCveTriageAction::LeaveOpen => {}
        SystemCveTriageAction::AcceptRisk {
            justification,
            review_date,
        } => {
            sqlx::query(
                r#"INSERT INTO cve_system_dispositions(
                     canonical_cve_id,canonical_package_name,system_id,state,
                     justification,review_date,accepted_by,accepted_at)
                   VALUES($1,$2,$3,'accepted',$4,$5,$6,$7)"#,
            )
            .bind(&cve_id)
            .bind(&package_name)
            .bind(selected_system_id)
            .bind(justification.trim())
            .bind(review_date)
            .bind(actor.user_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        SystemCveTriageAction::SchedulePatch => {
            sqlx::query(
                r#"INSERT INTO cve_system_dispositions(
                     canonical_cve_id,canonical_package_name,system_id,state,
                     poam_id,scheduled_by,scheduled_at)
                   VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
            )
            .bind(&cve_id)
            .bind(&package_name)
            .bind(selected_system_id)
            .bind(poam_id.ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!("scheduled host lacks a POA&M"))
            })?)
            .bind(actor.user_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query(
        r#"INSERT INTO admin_audit_events(
             actor_user_id,actor_identifier,action,target,request_origin,metadata)
           VALUES($1,$2,'system_host_cve_triaged',$3,$4,$5)"#,
    )
    .bind(actor.user_id)
    .bind(&actor.identifier)
    .bind(format!("cve:{cve_id}:{package_name}"))
    .bind(actor.request_origin.as_deref())
    .bind(
        json!({"canonical_cve_id":cve_id,"canonical_package_name":package_name,
        "system_id":selected_system_id,"environment_id":environment_id,
        "poam_id":poam_id,"poam_reused":poam_reused,"scope":"host"}),
    )
    .execute(&mut *tx)
    .await?;

    let conversion_result = if let Some(source) = conversion {
        Some(
            conversion_event_tx(
                &mut tx,
                &actor,
                source,
                selected_system_id,
                &cve_id,
                &package_name,
                poam_id.ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("conversion lacks a POA&M"))
                })?,
                poam_reused,
                now,
                request.poam.as_ref().ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("conversion metadata missing"))
                })?,
            )
            .await?,
        )
    } else {
        None
    };

    let mut environment_dispositions =
        fleet_cve_dispositions_tx(&mut tx, &cve_id, &package_name, &[environment_id]).await?;
    retain_coherent_scheduled_dispositions_tx(
        &mut tx,
        &mut environment_dispositions,
        &subjects,
        &cve_id,
        &package_name,
    )
    .await?;
    let host_disposition =
        system_cve_disposition_tx(&mut tx, selected_system_id, &cve_id, &package_name).await?;
    let detail = system_cve_triage_detail_from_subjects(
        selected_system_id,
        &cve_id,
        &package_name,
        &subjects,
        host_disposition,
        environment_dispositions.remove(&environment_id),
    )?;
    tx.commit().await?;
    schedule_scheduled_environment_cve_reconciliation_for_system(pool, selected_system_id);
    Ok((
        SystemCveTriageResponse {
            detail,
            poam_id,
            poam_reused,
        },
        conversion_result,
    ))
}

/// Selects the immutable accepted-risk decision family and source row UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CveAcceptanceSource {
    /// Identifies a host override decision.
    Host(Uuid),
    /// Identifies an environment default decision.
    Environment(Uuid),
}

impl CveAcceptanceSource {
    fn id(self) -> Uuid {
        match self {
            Self::Host(id) | Self::Environment(id) => id,
        }
    }
}

/// Identifies the accepted successor and its new server-owned review deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CveAcceptanceRenewal {
    /// Identifies the original immutable decision.
    pub predecessor_id: Uuid,
    /// Identifies the accepted successor, including on an idempotent retry.
    pub successor_id: Uuid,
    /// Is the successor's review deadline, 90 calendar days after review.
    pub review_date: NaiveDate,
}

/// Identifies the remediation that replaced one immutable CVE acceptance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CveAcceptanceConversion {
    /// Identifies the retired accepted decision.
    pub predecessor_id: Uuid,
    /// Identifies the scheduled decision created by conversion; a later
    /// disposition can retire that decision without changing this result.
    pub successor_id: Uuid,
    /// Identifies the created or explicitly compatible reused remediation.
    pub poam_id: Uuid,
    /// Reports whether the original conversion reused an existing plan.
    pub poam_reused: bool,
}

fn cve_source_conflict() -> PoamError {
    PoamError::Conflict(
        "cve_source_changed",
        "The CVE acceptance version changed; refresh and retry".into(),
    )
}

// CONCURRENCY: Call only after the canonical CVE and scope locks and after
// reloading the actor. This guard and the disposition replacement share a tx.
async fn conversion_source_guard_tx(
    tx: &mut Transaction<'_, Postgres>,
    source: CveAcceptanceSource,
    scope_id: Uuid,
    cve_id: &str,
    package_name: &str,
) -> Result<(), PoamError> {
    let row = renewal_source_tx(tx, source).await?;
    if row.scope_id != scope_id
        || row.canonical_cve_id != cve_id
        || row.canonical_package_name != package_name
        || row.state != "accepted"
        || row.retired_at.is_some()
    {
        return Err(cve_source_conflict());
    }
    let (table, column) = match source {
        CveAcceptanceSource::Host(_) => ("cve_system_dispositions", "system_id"),
        CveAcceptanceSource::Environment(_) => ("cve_environment_dispositions", "environment_id"),
    };
    let active: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM {table} WHERE {column}=$1 AND canonical_cve_id=$2 AND canonical_package_name=$3 AND retired_at IS NULL FOR UPDATE"
    ))
    .bind(scope_id).bind(cve_id).bind(package_name)
    .fetch_optional(&mut **tx).await?;
    if active != Some(source.id()) {
        return Err(cve_source_conflict());
    }
    Ok(())
}

async fn conversion_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    source: CveAcceptanceSource,
    scope_id: Uuid,
    cve_id: &str,
    package_name: &str,
    poam_id: Uuid,
    poam_reused: bool,
    now: DateTime<Utc>,
    request: &FleetCvePoamRequest,
) -> Result<CveAcceptanceConversion, PoamError> {
    let (table, column, scope_name) = match source {
        CveAcceptanceSource::Host(_) => ("cve_system_dispositions", "system_id", "host"),
        CveAcceptanceSource::Environment(_) => (
            "cve_environment_dispositions",
            "environment_id",
            "environment",
        ),
    };
    let successor_id: Uuid = sqlx::query_scalar(&format!(
        "SELECT id FROM {table} WHERE {column}=$1 AND canonical_cve_id=$2 AND canonical_package_name=$3 AND retired_at IS NULL AND state='scheduled' AND poam_id=$4"
    ))
    .bind(scope_id).bind(cve_id).bind(package_name).bind(poam_id)
    .fetch_one(&mut **tx).await?;
    let request_digest = semantic_digest(
        &serde_json::to_value(request)
            .map_err(|error| PoamError::Database(anyhow::Error::new(error)))?,
    );
    sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata,created_at) VALUES($1,$2,'cve_acceptance_converted',$3,$4,$5,$6)")
        .bind(actor.user_id).bind(&actor.identifier)
        .bind(format!("cve:{cve_id}:{package_name}"))
        .bind(actor.request_origin.as_deref())
        .bind(json!({"source_type":scope_name,"scope_id":scope_id,
            "predecessor_id":source.id(),"successor_id":successor_id,
            "poam_id":poam_id,"poam_reused":poam_reused,"request_digest":request_digest,
            "canonical_cve_id":cve_id,"canonical_package_name":package_name}))
        .bind(now).execute(&mut **tx).await?;
    Ok(CveAcceptanceConversion {
        predecessor_id: source.id(),
        successor_id,
        poam_id,
        poam_reused,
    })
}

/// Converts one accepted CVE source revision to scheduled remediation.
///
/// The host path preserves the environment default and peer overrides. The
/// environment path derives every exact Current subject without a host override.
/// A retry of the identical source and metadata returns its committed plan and
/// scheduled decision even after later plan edits or disposition changes. A
/// different request is a source-version conflict and never creates a plan.
/// No verification result or technical finding status is changed.
///
/// # Errors
///
/// Returns forbidden or not-found for an inaccessible source, a conflict for a
/// stale revision, changed evidence, or incompatible plan, and a database error
/// when the atomic mutation cannot commit.
pub async fn convert_cve_acceptance(
    pool: &PgPool,
    actor: &PoamActor,
    source: CveAcceptanceSource,
    expected_source_id: Uuid,
    poam: FleetCvePoamRequest,
    clock: &dyn PoamClock,
) -> Result<CveAcceptanceConversion, PoamError> {
    require_mutator(actor)?;
    if source.id() != expected_source_id {
        return Err(cve_source_conflict());
    }
    for retry in 0..3 {
        match convert_cve_acceptance_once(pool, actor, source, poam.clone(), clock).await {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {}
            // A peer can commit after our preflight but before the triage
            // source guard. Reenter under the CVE lock to read its replacement.
            Err(PoamError::Conflict("cve_source_changed", _)) if retry < 2 => {}
            result => return result,
        }
    }
    unreachable!()
}

async fn convert_cve_acceptance_once(
    pool: &PgPool,
    actor: &PoamActor,
    source: CveAcceptanceSource,
    poam: FleetCvePoamRequest,
    clock: &dyn PoamClock,
) -> Result<CveAcceptanceConversion, PoamError> {
    // A separate preflight reads only immutable source identity. Both paths
    // reload permissions and the decision after acquiring the triage locks.
    let mut tx = pool.begin().await?;
    let initial = renewal_source_tx(&mut tx, source).await?;
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(&initial.canonical_cve_id)
        .execute(&mut *tx)
        .await?;
    let current = renewal_source_tx(&mut tx, source).await?;
    if current.scope_id != initial.scope_id
        || current.canonical_cve_id != initial.canonical_cve_id
        || current.canonical_package_name != initial.canonical_package_name
    {
        return Err(cve_source_conflict());
    }
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    let environment_id = match source {
        CveAcceptanceSource::Host(_) => sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT environment_id FROM systems WHERE id=$1 AND is_active",
        )
        .bind(current.scope_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
        .ok_or(PoamError::NotFound)?,
        CveAcceptanceSource::Environment(_) => current.scope_id,
    };
    if !actor.is_admin && !actor.environment_ids.contains(&environment_id) {
        return Err(PoamError::NotFound);
    }
    if current.retired_at.is_some() {
        if current.retirement_reason.as_deref() != Some("converted_to_poam") {
            return Err(cve_source_conflict());
        }
        let (table, column, scope_name) = match source {
            CveAcceptanceSource::Host(_) => ("cve_system_dispositions", "system_id", "host"),
            CveAcceptanceSource::Environment(_) => (
                "cve_environment_dispositions",
                "environment_id",
                "environment",
            ),
        };
        let event: Option<(Uuid, Uuid, bool, String)> = sqlx::query_as(&format!(
            "SELECT scheduled.id,scheduled.poam_id,(audit.metadata->>'poam_reused')::boolean,audit.metadata->>'request_digest' FROM admin_audit_events audit JOIN {table} scheduled ON scheduled.id=(audit.metadata->>'successor_id')::uuid AND scheduled.{column}=$3 AND scheduled.canonical_cve_id=$4 AND scheduled.canonical_package_name=$5 AND scheduled.state='scheduled' AND scheduled.poam_id=(audit.metadata->>'poam_id')::uuid WHERE audit.action='cve_acceptance_converted' AND audit.metadata->>'source_type'=$1 AND audit.metadata->>'predecessor_id'=$2 ORDER BY audit.created_at DESC LIMIT 1"
        ))
        .bind(scope_name).bind(source.id().to_string())
        .bind(current.scope_id).bind(&current.canonical_cve_id)
        .bind(&current.canonical_package_name).fetch_optional(&mut *tx).await?;
        let Some((successor_id, poam_id, poam_reused, request_digest)) = event else {
            return Err(cve_source_conflict());
        };
        // CONCURRENCY: A retry reads the immutable committed command, not the
        // mutable POA&M fields or current disposition state. Later plan edits
        // and remediation progress must not create a second plan or obscure the
        // result of a committed conversion.
        let submitted_digest = semantic_digest(
            &serde_json::to_value(&poam)
                .map_err(|error| PoamError::Database(anyhow::Error::new(error)))?,
        );
        if request_digest != submitted_digest {
            return Err(cve_source_conflict());
        }
        tx.commit().await?;
        return Ok(CveAcceptanceConversion {
            predecessor_id: source.id(),
            successor_id,
            poam_id,
            poam_reused,
        });
    }
    if current.state != "accepted" {
        return Err(cve_source_conflict());
    }
    let selected_system_id = match source {
        CveAcceptanceSource::Host(_) => current.scope_id,
        CveAcceptanceSource::Environment(_) => {
            let subjects = fleet_cve_subjects_tx(
                &mut tx,
                &actor,
                &current.canonical_cve_id,
                &current.canonical_package_name,
                Some(&[environment_id]),
            )
            .await?;
            subjects
                .first()
                .ok_or_else(|| {
                    PoamError::Conflict(
                        "cve_evidence_changed",
                        "No current exact CVE subjects remain for this scope".into(),
                    )
                })?
                .system_id
        }
    };
    tx.commit().await?;
    match source {
        CveAcceptanceSource::Host(_) => {
            let request = SystemCveTriageRequest {
                canonical_package_name: current.canonical_package_name,
                scope: SystemCveTriageScopeChoice::Host,
                action: SystemCveTriageAction::SchedulePatch,
                poam: Some(poam),
            };
            triage_system_host_cve_once(
                pool,
                &actor,
                selected_system_id,
                &current.canonical_cve_id,
                request,
                clock,
                Some(source),
            )
            .await?
            .1
            .ok_or_else(|| PoamError::Database(anyhow::anyhow!("conversion result missing")))
        }
        CveAcceptanceSource::Environment(_) => {
            let request = FleetCveTriageRequest {
                canonical_package_name: current.canonical_package_name,
                actions: vec![CveEnvironmentTriageAction::SchedulePatch { environment_id }],
                poam: Some(poam),
            };
            match triage_cve_once(
                pool,
                &actor,
                &current.canonical_cve_id,
                request,
                CveTriageMutationScope::System {
                    selected_system_id,
                    environment_id,
                },
                clock,
                Some(source),
            )
            .await?
            {
                CveTriageMutationResult::Conversion(result) => Ok(result),
                _ => Err(PoamError::Database(anyhow::anyhow!(
                    "conversion result missing"
                ))),
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct RenewalSourceRow {
    canonical_cve_id: String,
    canonical_package_name: String,
    scope_id: Uuid,
    state: String,
    justification: Option<String>,
    review_date: Option<NaiveDate>,
    accepted_by: Option<Uuid>,
    accepted_at: Option<DateTime<Utc>>,
    retired_at: Option<DateTime<Utc>>,
    retirement_reason: Option<String>,
}

async fn renewal_source_tx(
    tx: &mut Transaction<'_, Postgres>,
    source: CveAcceptanceSource,
) -> Result<RenewalSourceRow, PoamError> {
    let sql = match source {
        CveAcceptanceSource::Host(_) => {
            "SELECT canonical_cve_id,canonical_package_name,system_id AS scope_id,state,justification,review_date,accepted_by,accepted_at,retired_at,retirement_reason FROM cve_system_dispositions WHERE id=$1"
        }
        CveAcceptanceSource::Environment(_) => {
            "SELECT canonical_cve_id,canonical_package_name,environment_id AS scope_id,state,justification,review_date,accepted_by,accepted_at,retired_at,retirement_reason FROM cve_environment_dispositions WHERE id=$1"
        }
    };
    sqlx::query_as(sql)
        .bind(source.id())
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(PoamError::NotFound)
}

/// Renews one host or environment CVE acceptance by its typed source row UUID.
///
/// The source row is never edited except for retirement. The successor preserves
/// its original approver, approval time, justification, and canonical scope.
/// The same-transaction audit links both row UUIDs and the exact Current evidence.
/// The audit also binds the successor to the predecessor's RA number. A fresh
/// acceptance after terminal retirement receives its own RA number on insert.
/// A retry returns that successor only while it remains the active decision;
/// later triage of the same source is a stale-version conflict.
///
/// # Errors
///
/// Returns forbidden or not-found for inaccessible sources, and a conflict for
/// a stale revision, changed exact evidence, or a source that is not accepted.
pub async fn renew_cve_acceptance(
    pool: &PgPool,
    actor: &PoamActor,
    source: CveAcceptanceSource,
    expected_source_id: Uuid,
    clock: &dyn PoamClock,
) -> Result<CveAcceptanceRenewal, PoamError> {
    require_mutator(actor)?;
    if source.id() != expected_source_id {
        return Err(PoamError::Conflict(
            "cve_source_changed",
            "The CVE acceptance version changed; refresh and retry".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    let before = renewal_source_tx(&mut tx, source).await?;
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(&before.canonical_cve_id)
        .execute(&mut *tx)
        .await?;
    if let CveAcceptanceSource::Environment(_) = source {
        sqlx::query("SELECT id FROM environments WHERE id=$1 FOR UPDATE")
            .bind(before.scope_id)
            .execute(&mut *tx)
            .await?;
    }
    let host_environment_id = if matches!(source, CveAcceptanceSource::Host(_)) {
        Some(
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT environment_id FROM systems WHERE id=$1 AND is_active",
            )
            .bind(before.scope_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
            .ok_or(PoamError::NotFound)?,
        )
    } else {
        None
    };
    let subject_environment_id = host_environment_id.unwrap_or(before.scope_id);
    if !actor.is_admin && !actor.environment_ids.contains(&subject_environment_id) {
        return Err(PoamError::NotFound);
    }
    let before_subjects = fleet_cve_subjects_tx(
        &mut tx,
        actor,
        &before.canonical_cve_id,
        &before.canonical_package_name,
        Some(std::slice::from_ref(&subject_environment_id)),
    )
    .await?;
    let system_ids = match source {
        CveAcceptanceSource::Host(_) => vec![before.scope_id],
        CveAcceptanceSource::Environment(_) => before_subjects
            .iter()
            .map(|subject| subject.system_id)
            .collect::<Vec<_>>(),
    };
    if system_ids.is_empty() {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "No current exact CVE subjects remain for this scope".into(),
        ));
    }
    lock_fleet_cve_scope_tx(
        &mut tx,
        &before.canonical_cve_id,
        &system_ids,
        &before.canonical_package_name,
    )
    .await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&system_ids)
        .execute(&mut *tx)
        .await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    let current = renewal_source_tx(&mut tx, source).await?;
    if current.scope_id != before.scope_id
        || current.canonical_cve_id != before.canonical_cve_id
        || current.canonical_package_name != before.canonical_package_name
    {
        return Err(PoamError::Conflict(
            "cve_source_changed",
            "The CVE acceptance version changed; refresh and retry".into(),
        ));
    }
    let current_host_environment_id = if matches!(source, CveAcceptanceSource::Host(_)) {
        sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT environment_id FROM systems WHERE id=$1 AND is_active",
        )
        .bind(current.scope_id)
        .fetch_optional(&mut *tx)
        .await?
        .flatten()
    } else {
        None
    };
    if host_environment_id != current_host_environment_id {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The host's environment changed; refresh and retry".into(),
        ));
    }
    if !actor.is_admin && !actor.environment_ids.contains(&subject_environment_id) {
        return Err(PoamError::NotFound);
    }
    let subjects = fleet_cve_subjects_tx(
        &mut tx,
        &actor,
        &current.canonical_cve_id,
        &current.canonical_package_name,
        Some(std::slice::from_ref(&subject_environment_id)),
    )
    .await?;
    let applicable = match source {
        CveAcceptanceSource::Host(_) => {
            let selected = subjects
                .iter()
                .filter(|row| row.system_id == current.scope_id)
                .count();
            selected == 1
                && before_subjects
                    .iter()
                    .find(|row| row.system_id == current.scope_id)
                    == subjects
                        .iter()
                        .find(|row| row.system_id == current.scope_id)
                && sqlx::query_scalar::<_, bool>("SELECT is_active FROM systems WHERE id=$1")
                    .bind(current.scope_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .unwrap_or(false)
        }
        CveAcceptanceSource::Environment(_) => {
            !subjects.is_empty()
                && subjects
                    .iter()
                    .all(|row| row.environment_id == current.scope_id)
                && before_subjects == subjects
        }
    };
    if !applicable {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "Current exact CVE evidence or affected scope changed; refresh and retry".into(),
        ));
    }
    let (table, scope_column, scope_name) = match source {
        CveAcceptanceSource::Host(_) => ("cve_system_dispositions", "system_id", "host"),
        CveAcceptanceSource::Environment(_) => (
            "cve_environment_dispositions",
            "environment_id",
            "environment",
        ),
    };
    // CONCURRENCY: The CVE and scope locks serialize triage and retries. A
    // successor audit is consulted only after the source and active decision
    // are rechecked; it cannot revive a later retired successor.
    let active_id: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM {table} WHERE canonical_cve_id=$1 AND canonical_package_name=$2 AND {scope_column}=$3 AND retired_at IS NULL FOR UPDATE"
    ))
    .bind(&current.canonical_cve_id)
    .bind(&current.canonical_package_name)
    .bind(current.scope_id)
    .fetch_optional(&mut *tx)
    .await?;
    if current.retired_at.is_some() {
        if current.retirement_reason.as_deref() == Some("renewed") {
            let successor: Option<(Uuid, Option<NaiveDate>)> = sqlx::query_as(&format!(
                "SELECT successor.id,successor.review_date FROM admin_audit_events audit JOIN {table} successor ON successor.id=(audit.metadata->>'successor_id')::uuid WHERE audit.action='cve_acceptance_renewed' AND audit.metadata->>'source_type'=$1 AND audit.metadata->>'predecessor_id'=$2 ORDER BY audit.created_at DESC LIMIT 1"
            ))
            .bind(scope_name)
            .bind(source.id().to_string())
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((successor_id, Some(review_date))) = successor
                && active_id == Some(successor_id)
            {
                tx.commit().await?;
                return Ok(CveAcceptanceRenewal {
                    predecessor_id: source.id(),
                    successor_id,
                    review_date,
                });
            }
        }
        return Err(PoamError::Conflict(
            "cve_source_changed",
            "The CVE acceptance version changed; refresh and retry".into(),
        ));
    }
    if current.state != "accepted" || active_id != Some(source.id()) {
        return Err(PoamError::Conflict(
            "cve_source_changed",
            "Only the current accepted CVE decision can be renewed".into(),
        ));
    }
    let now = clock.now();
    let deadline = now.date_naive() + Duration::days(90);
    let evidence = subjects
        .iter()
        .filter(|row| {
            matches!(source, CveAcceptanceSource::Environment(_))
                || row.system_id == current.scope_id
        })
        .map(|row| {
            json!({"system_id":row.system_id,"scan_id":row.scan_id,
            "scan_derivation_id":row.scan_derivation_id,
            "scan_completed_at":row.scan_completed_at,
            "generation_snapshot_id":row.generation_snapshot_id,
            "generation":row.generation,
            "target_store_path":row.target_store_path,
            "occurrence_derivation_path":row.occurrence_derivation_path,
            "observed_package_version":row.observed_package_version})
        })
        .collect::<Vec<_>>();
    let overridden_system_ids = if matches!(source, CveAcceptanceSource::Environment(_)) {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT system_id FROM cve_current_system_dispositions WHERE canonical_cve_id=$1 AND canonical_package_name=$2 AND system_id=ANY($3) ORDER BY system_id",
        )
        .bind(&current.canonical_cve_id)
        .bind(&current.canonical_package_name)
        .bind(&system_ids)
        .fetch_all(&mut *tx)
        .await?
    } else {
        Vec::new()
    };
    let retire = format!(
        "UPDATE {table} SET retired_at=$2,retired_by=$3,retirement_reason='renewed' WHERE id=$1 AND retired_at IS NULL"
    );
    sqlx::query(&retire)
        .bind(source.id())
        .bind(now)
        .bind(actor.user_id)
        .execute(&mut *tx)
        .await?;
    let insert = format!(
        "INSERT INTO {table}(canonical_cve_id,canonical_package_name,{scope_column},state,justification,review_date,accepted_by,accepted_at) VALUES($1,$2,$3,'accepted',$4,$5,$6,$7) RETURNING id"
    );
    let successor_id: Uuid = sqlx::query_scalar(&insert)
        .bind(&current.canonical_cve_id)
        .bind(&current.canonical_package_name)
        .bind(current.scope_id)
        .bind(current.justification.as_deref())
        .bind(deadline)
        .bind(current.accepted_by)
        .bind(current.accepted_at)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata,created_at) VALUES($1,$2,'cve_acceptance_renewed',$3,$4,$5,$6)",
    )
    .bind(actor.user_id)
    .bind(&actor.identifier)
    .bind(format!("cve:{}:{}", current.canonical_cve_id, current.canonical_package_name))
    .bind(actor.request_origin.as_deref())
    .bind(json!({"source_type":scope_name,"scope_id":current.scope_id,
        "predecessor_id":source.id(),"successor_id":successor_id,
        "canonical_cve_id":current.canonical_cve_id,
        "canonical_package_name":current.canonical_package_name,
        "reviewed_at":now,"previous_review_date":current.review_date,
        "review_date":deadline,"evidence":evidence,
        "host_override_system_ids":overridden_system_ids}))
    .bind(now)
    .execute(&mut *tx)
    .await?;
    // INVARIANT: The audit event is the authoritative CVE renewal link.
    // Rebind only after that event exists, under the same source locks and
    // transaction. A retry returns the existing source without allocating.
    sqlx::query("SELECT link_cve_risk_acceptance_id($1,$2,$3)")
        .bind(if matches!(source, CveAcceptanceSource::Host(_)) {
            "cve_host"
        } else {
            "cve_environment"
        })
        .bind(source.id())
        .bind(successor_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(CveAcceptanceRenewal {
        predecessor_id: source.id(),
        successor_id,
        review_date: deadline,
    })
}

async fn triage_cve_once(
    pool: &PgPool,
    actor: &PoamActor,
    cve_id: &str,
    request: FleetCveTriageRequest,
    mutation_scope: CveTriageMutationScope,
    clock: &dyn PoamClock,
    conversion: Option<CveAcceptanceSource>,
) -> Result<CveTriageMutationResult, PoamError> {
    require_mutator(actor)?;
    let cve_id = cve_id.trim().to_ascii_uppercase();
    let package_name = request.canonical_package_name.trim().to_owned();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        &package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    if request.actions.is_empty() || request.actions.len() > MAX_FLEET_CVE_ENVIRONMENTS {
        return Err(PoamError::Validation(
            "invalid_environment_actions",
            "Triage requires between 1 and 100 environment actions".into(),
        ));
    }
    let mut actions = BTreeMap::new();
    let mut duplicate_environment_id = false;
    for action in request.actions {
        if actions.insert(action.environment_id(), action).is_some() {
            duplicate_environment_id = true;
        }
    }
    let scheduled_environment_ids = actions
        .iter()
        .filter_map(|(environment_id, action)| {
            matches!(action, CveEnvironmentTriageAction::SchedulePatch { .. })
                .then_some(*environment_id)
        })
        .collect::<BTreeSet<_>>();
    if scheduled_environment_ids.is_empty() != request.poam.is_none() {
        return Err(PoamError::Validation(
            "invalid_poam_payload",
            "Provide one POA&M payload exactly when an environment schedules patching".into(),
        ));
    }
    for action in actions.values() {
        if let CveEnvironmentTriageAction::AcceptRisk { justification, .. } = action {
            let justification = justification.trim();
            if !(10..=2_000).contains(&justification.len()) {
                return Err(PoamError::Validation(
                    "invalid_acceptance_justification",
                    "Acceptance justification must be between 10 and 2000 bytes".into(),
                ));
            }
        }
    }
    if let Some(poam) = request.poam.as_ref() {
        if poam.title.trim().is_empty() || poam.plan.trim().is_empty() {
            return Err(PoamError::Validation(
                "invalid_poam_payload",
                "Scheduled remediation requires a title and plan".into(),
            ));
        }
        validate_text_length(&poam.title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
        validate_text_length(&poam.plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
        if matches!(poam.assignee, PoamAssigneeRequest::Unassigned) {
            return Err(PoamError::Validation(
                "invalid_poam_assignee",
                "Scheduled remediation requires a typed user or group assignee".into(),
            ));
        }
    }

    let requested_environment_ids = actions.keys().copied().collect::<Vec<_>>();
    // READ COMMITTED makes every statement after a lock wait observe the
    // writer that released that lock. Environment and sorted system locks make
    // the resulting subject set stable through commit.
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT lock_poam_cve_key($1)")
        .bind(&cve_id)
        .execute(&mut *tx)
        .await?;
    let environment_filter = match mutation_scope {
        CveTriageMutationScope::Fleet => None,
        CveTriageMutationScope::System { environment_id, .. } => Some(vec![environment_id]),
    };
    // CONCURRENCY: Both scopes use the same CVE -> environment -> system ->
    // finding lock order. The system scope changes only subject derivation; it
    // does not introduce a host-only mutation path.
    let before = fleet_cve_subjects_tx(
        &mut tx,
        actor,
        &cve_id,
        &package_name,
        environment_filter.as_deref(),
    )
    .await?;
    if let CveTriageMutationScope::System {
        selected_system_id, ..
    } = mutation_scope
        && !before
            .iter()
            .any(|subject| subject.system_id == selected_system_id)
    {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The selected system no longer has the current exact occurrence; refresh and retry"
                .into(),
        ));
    }
    let environment_ids = before
        .iter()
        .map(|subject| subject.environment_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    sqlx::query("SELECT id FROM environments WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&environment_ids)
        .execute(&mut *tx)
        .await?;
    let mut system_ids = before
        .iter()
        .map(|subject| subject.system_id)
        .collect::<BTreeSet<_>>();
    let linked_system_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"SELECT DISTINCT link.system_id
           FROM poam_cve_finding_links link
           JOIN systems system ON system.id=link.system_id
           WHERE link.retired_at IS NULL
             AND link.canonical_cve_id=$1
             AND link.canonical_package_name=$2
             AND system.environment_id=ANY($3)
           ORDER BY link.system_id"#,
    )
    .bind(&cve_id)
    .bind(&package_name)
    .bind(&environment_ids)
    .fetch_all(&mut *tx)
    .await?;
    system_ids.extend(linked_system_ids);
    let system_ids = system_ids.into_iter().collect::<Vec<_>>();
    lock_fleet_cve_scope_tx(&mut tx, &cve_id, &system_ids, &package_name).await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&system_ids)
        .execute(&mut *tx)
        .await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    let subjects = fleet_cve_subjects_tx(
        &mut tx,
        &actor,
        &cve_id,
        &package_name,
        environment_filter.as_deref(),
    )
    .await?;
    if before
        .iter()
        .map(|row| row.system_id)
        .collect::<BTreeSet<_>>()
        != subjects
            .iter()
            .map(|row| row.system_id)
            .collect::<BTreeSet<_>>()
    {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "Affected systems changed while triage acquired locks; retry the request".into(),
        ));
    }
    if let CveTriageMutationScope::System {
        selected_system_id,
        environment_id,
    } = mutation_scope
        && !subjects.iter().any(|subject| {
            subject.system_id == selected_system_id && subject.environment_id == environment_id
        })
    {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The selected system's exact occurrence or environment changed; refresh and retry"
                .into(),
        ));
    }
    let affected_environments = subjects
        .iter()
        .map(|subject| subject.environment_id)
        .collect::<BTreeSet<_>>();
    let requested_environments = requested_environment_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    if duplicate_environment_id || requested_environments != affected_environments {
        // SECURITY: The generic conflict does not identify whether an extra ID
        // is unknown, hidden, or merely no longer affected.
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The complete visible affected environment set changed; refresh and retry".into(),
        ));
    }

    if let Some(source) = conversion {
        let CveAcceptanceSource::Environment(_) = source else {
            return Err(cve_source_conflict());
        };
        let environment_id = *requested_environment_ids
            .first()
            .ok_or_else(cve_source_conflict)?;
        conversion_source_guard_tx(&mut tx, source, environment_id, &cve_id, &package_name).await?;
    }

    let overridden_system_ids = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT system_id FROM cve_current_system_dispositions
           WHERE canonical_cve_id=$1 AND canonical_package_name=$2
             AND system_id=ANY($3) ORDER BY system_id"#,
    )
    .bind(&cve_id)
    .bind(&package_name)
    .bind(
        subjects
            .iter()
            .map(|subject| subject.system_id)
            .collect::<Vec<_>>(),
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect::<BTreeSet<_>>();
    let scheduled_subjects = subjects
        .iter()
        .filter(|subject| {
            scheduled_environment_ids.contains(&subject.environment_id)
                && !overridden_system_ids.contains(&subject.system_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let scheduleable_environment_ids = scheduled_subjects
        .iter()
        .map(|subject| subject.environment_id)
        .collect::<BTreeSet<_>>();
    if scheduled_environment_ids
        .iter()
        .any(|environment_id| !scheduleable_environment_ids.contains(environment_id))
    {
        return Err(PoamError::Conflict(
            "cve_disposition_conflict",
            "An environment has no exact subjects without host overrides; clear a host override before scheduling the environment"
                .into(),
        ));
    }
    let scheduled_system_ids = scheduled_subjects
        .iter()
        .map(|subject| subject.system_id)
        .collect::<Vec<_>>();
    let active_scheduled_links: Vec<(Uuid, Uuid)> = if scheduled_system_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            r#"SELECT link.system_id,link.poam_id
               FROM poam_cve_finding_links link
               WHERE link.system_id=ANY($1) AND link.canonical_cve_id=$2
                 AND link.canonical_package_name=$3 AND link.retired_at IS NULL
               ORDER BY link.system_id,link.poam_id"#,
        )
        .bind(&scheduled_system_ids)
        .bind(&cve_id)
        .bind(&package_name)
        .fetch_all(&mut *tx)
        .await?
    };
    let host_schedule_links: Vec<(Uuid, Uuid)> = sqlx::query_as(
        r#"SELECT link.system_id,link.poam_id
           FROM poam_cve_finding_links link
           JOIN systems system ON system.id=link.system_id
           JOIN cve_current_system_dispositions host
             ON host.system_id=link.system_id
            AND host.canonical_cve_id=link.canonical_cve_id
            AND host.canonical_package_name=link.canonical_package_name
            AND host.state='scheduled' AND host.poam_id=link.poam_id
           WHERE link.retired_at IS NULL AND link.canonical_cve_id=$1
             AND link.canonical_package_name=$2
             AND system.environment_id=ANY($3)
           ORDER BY link.system_id,link.poam_id"#,
    )
    .bind(&cve_id)
    .bind(&package_name)
    .bind(
        scheduled_environment_ids
            .iter()
            .copied()
            .collect::<Vec<_>>(),
    )
    .fetch_all(&mut *tx)
    .await?;
    let retiring_environment_ids = actions
        .iter()
        .filter_map(|(environment_id, action)| {
            (!matches!(action, CveEnvironmentTriageAction::SchedulePatch { .. }))
                .then_some(*environment_id)
        })
        .collect::<Vec<_>>();
    let retiring_links: Vec<(Uuid, Uuid, Uuid)> = if retiring_environment_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            r#"SELECT link.poam_id,link.cve_finding_id,link.system_id
               FROM poam_cve_finding_links link
               JOIN systems system ON system.id=link.system_id
               WHERE link.retired_at IS NULL AND link.canonical_cve_id=$1
                  AND link.canonical_package_name=$2
                  AND system.environment_id=ANY($3)
                   AND NOT EXISTS(
                     SELECT 1 FROM cve_current_system_dispositions host
                     WHERE host.system_id=link.system_id
                       AND host.canonical_cve_id=link.canonical_cve_id
                       AND host.canonical_package_name=link.canonical_package_name)
               ORDER BY link.poam_id,link.system_id,link.cve_finding_id"#,
        )
        .bind(&cve_id)
        .bind(&package_name)
        .bind(&retiring_environment_ids)
        .fetch_all(&mut *tx)
        .await?
    };
    let resolved_assignee = match request.poam.as_ref() {
        Some(poam) => Some(resolve_assignee_tx(&mut tx, &poam.assignee).await?),
        None => None,
    };
    let mut poam_id = None;
    let mut poam_reused = false;
    if let Some(poam_request) = request.poam.as_ref() {
        let resolved_assignee = resolved_assignee.as_ref().ok_or_else(|| {
            PoamError::Database(anyhow::anyhow!(
                "validated scheduled action lacks a resolved assignee"
            ))
        })?;
        let active_poams = active_scheduled_links
            .iter()
            .map(|row| row.1)
            .collect::<BTreeSet<_>>();
        if active_scheduled_links.is_empty() {
            let host_poams = host_schedule_links
                .iter()
                .map(|row| row.1)
                .collect::<BTreeSet<_>>();
            if host_poams.len() == 1 {
                let existing_id = *host_poams.first().expect("one host POA&M");
                let expected_existing_system_ids = scheduled_subjects
                    .iter()
                    .map(|subject| subject.system_id)
                    .chain(
                        host_schedule_links
                            .iter()
                            .filter(|row| row.1 == existing_id)
                            .map(|row| row.0),
                    )
                    .collect::<BTreeSet<_>>();
                if compatible_existing_fleet_poam_tx(
                    &mut tx,
                    existing_id,
                    poam_request,
                    resolved_assignee,
                    &expected_existing_system_ids,
                    &cve_id,
                    &package_name,
                    true,
                )
                .await?
                {
                    poam_id = Some(existing_id);
                    poam_reused = true;
                }
            }
            if poam_id.is_none() {
                poam_id = Some(
                    insert_fleet_cve_poam_tx(
                        &mut tx,
                        &actor,
                        &scheduled_subjects,
                        &cve_id,
                        &package_name,
                        poam_request,
                        resolved_assignee,
                        clock,
                    )
                    .await?,
                );
            }
        } else if active_poams.len() == 1 {
            let existing_id = *active_poams.first().expect("one active POA&M");
            let expected_existing_system_ids = scheduled_subjects
                .iter()
                .map(|subject| subject.system_id)
                .chain(
                    retiring_links
                        .iter()
                        .filter(|row| row.0 == existing_id)
                        .map(|row| row.2),
                )
                .chain(
                    host_schedule_links
                        .iter()
                        .filter(|row| row.1 == existing_id)
                        .map(|row| row.0),
                )
                .collect::<BTreeSet<_>>();
            if compatible_existing_fleet_poam_tx(
                &mut tx,
                existing_id,
                poam_request,
                resolved_assignee,
                &expected_existing_system_ids,
                &cve_id,
                &package_name,
                matches!(mutation_scope, CveTriageMutationScope::System { .. }),
            )
            .await?
            {
                poam_id = Some(existing_id);
                poam_reused = true;
            }
        }
        if poam_id.is_none() {
            let conflicts = scheduled_subjects
                .iter()
                .map(|subject| CveTriageConflictSubject {
                    system_id: subject.system_id,
                    hostname: subject.hostname.clone(),
                    environment_id: subject.environment_id,
                    poam_id: active_scheduled_links
                        .iter()
                        .find(|link| link.0 == subject.system_id)
                        .map(|link| link.1),
                })
                .filter(|subject| {
                    subject.poam_id.is_some()
                        || active_scheduled_links.len() != scheduled_subjects.len()
                })
                .take(MAX_FLEET_CVE_CONFLICTS)
                .collect::<Vec<_>>();
            return Err(PoamError::ConflictDetails(
                "cve_subjects_already_managed",
                "Scheduled subjects are partially managed, use another POA&M, or have incompatible POA&M metadata".into(),
                json!({"subjects":conflicts,"truncated":scheduled_subjects.len()>MAX_FLEET_CVE_CONFLICTS}),
            ));
        }
        if poam_reused {
            let linked_system_ids = active_scheduled_links
                .iter()
                .map(|row| row.0)
                .collect::<BTreeSet<_>>();
            let missing_baselines = scheduled_subjects
                .iter()
                .filter(|subject| !linked_system_ids.contains(&subject.system_id))
                .map(FleetCveSubject::baseline)
                .collect::<Vec<_>>();
            if !missing_baselines.is_empty() {
                // PERSISTENCE: A compatible host-only POA&M can become the
                // environment default. Add only the server-recomputed exact
                // subjects; incompatible active links were rejected above.
                materialize_exact_subjects_tx(
                    &mut tx,
                    poam_id.expect("reused POA&M identity"),
                    actor.user_id,
                    &missing_baselines,
                    &cve_id,
                    &package_name,
                )
                .await?;
            }
        }
    }

    for retiring_poam_id in retiring_links
        .iter()
        .map(|row| row.0)
        .collect::<BTreeSet<_>>()
    {
        let active_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM poam_cve_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
        )
        .bind(retiring_poam_id)
        .fetch_one(&mut *tx)
        .await?;
        let retiring_count = retiring_links
            .iter()
            .filter(|row| row.0 == retiring_poam_id)
            .count() as i64;
        if active_count <= retiring_count {
            return Err(PoamError::ConflictDetails(
                "poam_final_subject",
                "Changing this disposition would remove the final active subject from a POA&M"
                    .into(),
                json!({"poam_ids":[retiring_poam_id]}),
            ));
        }
    }
    if !retiring_environment_ids.is_empty() {
        sqlx::query(
            r#"UPDATE poam_cve_finding_links link
               SET retired_at=$4,retired_by=$5,retirement_reason='fleet_triage_changed'
               FROM systems system
               WHERE system.id=link.system_id AND link.retired_at IS NULL
                  AND link.canonical_cve_id=$1
                  AND link.canonical_package_name=$2
                  AND system.environment_id=ANY($3)
                   AND NOT EXISTS(
                     SELECT 1 FROM cve_current_system_dispositions host
                     WHERE host.system_id=link.system_id
                       AND host.canonical_cve_id=link.canonical_cve_id
                       AND host.canonical_package_name=link.canonical_package_name)"#,
        )
        .bind(&cve_id)
        .bind(&package_name)
        .bind(&retiring_environment_ids)
        .bind(clock.now())
        .bind(actor.user_id)
        .execute(&mut *tx)
        .await?;
    }

    let current_dispositions =
        fleet_cve_dispositions_tx(&mut tx, &cve_id, &package_name, &environment_ids).await?;
    let now = clock.now();
    for (environment_id, action) in &actions {
        let unchanged_accepted = matches!(
           (action, current_dispositions.get(environment_id)),
           (
               CveEnvironmentTriageAction::AcceptRisk {
                   justification,
                   review_date,
                   ..
               },
                Some(CveEnvironmentDisposition::Accepted {
                    justification: current_justification,
                    review_date: current_review_date,
                    ..
                })
            ) if justification.trim() == current_justification
                && review_date == current_review_date
        );
        if unchanged_accepted {
            continue;
        }
        sqlx::query(
            r#"UPDATE cve_environment_dispositions
               SET retired_at=$4,retired_by=$5,retirement_reason=$6
               WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                 AND environment_id=$3 AND retired_at IS NULL"#,
        )
        .bind(&cve_id)
        .bind(&package_name)
        .bind(environment_id)
        .bind(now)
        .bind(actor.user_id)
        .bind(if conversion.is_some() {
            "converted_to_poam"
        } else {
            "triage_changed"
        })
        .execute(&mut *tx)
        .await?;
        match action {
            CveEnvironmentTriageAction::LeaveOpen { .. } => {}
            CveEnvironmentTriageAction::AcceptRisk {
                justification,
                review_date,
                ..
            } => {
                sqlx::query(
                    r#"INSERT INTO cve_environment_dispositions(
                          canonical_cve_id,canonical_package_name,environment_id,
                          state,justification,review_date,accepted_by,accepted_at)
                       VALUES($1,$2,$3,'accepted',$4,$5,$6,$7)"#,
                )
                .bind(&cve_id)
                .bind(&package_name)
                .bind(environment_id)
                .bind(justification.trim())
                .bind(review_date)
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            CveEnvironmentTriageAction::SchedulePatch { .. } => {
                let scheduled_poam_id = poam_id.ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("validated scheduled action lacks a POA&M"))
                })?;
                sqlx::query(
                    r#"INSERT INTO cve_environment_dispositions(
                          canonical_cve_id,canonical_package_name,environment_id,
                          state,poam_id,scheduled_by,scheduled_at)
                       VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
                )
                .bind(&cve_id)
                .bind(&package_name)
                .bind(environment_id)
                .bind(scheduled_poam_id)
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    let audit_action = match mutation_scope {
        CveTriageMutationScope::Fleet => "fleet_cve_triaged",
        CveTriageMutationScope::System { .. } => "system_environment_cve_triaged",
    };
    sqlx::query(
        r#"INSERT INTO admin_audit_events(
              actor_user_id,actor_identifier,action,target,request_origin,metadata)
           VALUES($1,$2,$3,$4,$5,$6)"#,
    )
    .bind(actor.user_id)
    .bind(&actor.identifier)
    .bind(audit_action)
    .bind(format!("cve:{cve_id}:{package_name}"))
    .bind(actor.request_origin.as_deref())
    .bind(json!({
        "canonical_cve_id":cve_id,"canonical_package_name":package_name,
        "environment_ids":environment_ids,"affected_system_count":subjects.len(),
        "poam_id":poam_id,"poam_reused":poam_reused,
        "scope":audit_action
    }))
    .execute(&mut *tx)
    .await?;
    let conversion_result = if let Some(source) = conversion {
        Some(
            conversion_event_tx(
                &mut tx,
                &actor,
                source,
                requested_environment_ids[0],
                &cve_id,
                &package_name,
                poam_id.ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("conversion lacks a POA&M"))
                })?,
                poam_reused,
                now,
                request.poam.as_ref().ok_or_else(|| {
                    PoamError::Database(anyhow::anyhow!("conversion metadata missing"))
                })?,
            )
            .await?,
        )
    } else {
        None
    };
    // Build the authoritative response before commit. A later read race cannot
    // turn a committed triage mutation into an HTTP failure.
    let result = if let Some(conversion) = conversion_result {
        CveTriageMutationResult::Conversion(conversion)
    } else {
        match mutation_scope {
            CveTriageMutationScope::Fleet => {
                CveTriageMutationResult::Fleet(FleetCveTriageResponse {
                    detail: fleet_cve_detail_tx(&mut tx, &actor, &cve_id, &package_name).await?,
                    detail_scope:
                        crate::api::models::FleetCveMutationDetailScope::ExactMutationSubjects,
                    poam_id,
                    poam_reused,
                })
            }
            CveTriageMutationScope::System {
                selected_system_id,
                environment_id,
            } => {
                let mut dispositions =
                    fleet_cve_dispositions_tx(&mut tx, &cve_id, &package_name, &[environment_id])
                        .await?;
                retain_coherent_scheduled_dispositions_tx(
                    &mut tx,
                    &mut dispositions,
                    &subjects,
                    &cve_id,
                    &package_name,
                )
                .await?;
                let host_disposition =
                    system_cve_disposition_tx(&mut tx, selected_system_id, &cve_id, &package_name)
                        .await?;
                CveTriageMutationResult::System(SystemCveTriageResponse {
                    detail: system_cve_triage_detail_from_subjects(
                        selected_system_id,
                        &cve_id,
                        &package_name,
                        &subjects,
                        host_disposition,
                        dispositions.remove(&environment_id),
                    )?,
                    poam_id,
                    poam_reused,
                })
            }
        }
    };
    tx.commit().await?;
    for environment_id in environment_ids {
        schedule_scheduled_environment_cve_reconciliation_for_environment(
            pool,
            environment_id,
            cve_id.clone(),
            package_name.clone(),
        );
    }
    Ok(result)
}

fn is_canonical_cve_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("CVE-") else {
        return false;
    };
    let mut parts = rest.split('-');
    matches!(parts.next(), Some(year) if year.len()==4 && year.bytes().all(|b| b.is_ascii_digit()))
        && matches!(parts.next(), Some(sequence) if sequence.len()>=4 && sequence.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_none()
}

fn canonicalize_batch_pair(pair: &CveBatchPairIdentity) -> Result<(String, String), PoamError> {
    let cve_id = pair.cve_id.trim().to_ascii_uppercase();
    let package_name = pair.canonical_package_name.trim().to_owned();
    if !is_canonical_cve_id(&cve_id) || package_name.is_empty() {
        return Err(PoamError::Validation(
            "invalid_cve_identity",
            "A canonical CVE ID and package name are required".into(),
        ));
    }
    validate_text_length(
        &package_name,
        MAX_SHORT_TEXT_BYTES,
        "text_too_long",
        "package",
    )?;
    Ok((cve_id, package_name))
}

// INVARIANT: The active disposition row ID is immutable and changes on every
// retirement/replacement. Include its absence too: an OPEN decision becoming
// accepted or scheduled must invalidate even a zero-subject token. Sort exact
// scan/occurrence membership before hashing; display names are not evidence.
fn batch_evidence_token(
    subjects: &[FleetCveSubject],
    environment_id: Uuid,
    disposition_id: Option<Uuid>,
) -> String {
    let mut evidence = subjects
        .iter()
        .filter(|subject| subject.environment_id == environment_id)
        .map(|subject| {
            (
                subject.system_id,
                subject.scan_id,
                subject.scan_derivation_id,
                subject.scan_completed_at,
                subject.generation_snapshot_id,
                subject.generation,
                subject.target_store_path.as_str(),
                subject.occurrence_derivation_path.as_str(),
                subject.observed_package_version.as_str(),
            )
        })
        .collect::<Vec<_>>();
    evidence.sort_unstable();
    semantic_digest(
        &json!({"environment_id":environment_id,"subjects":evidence,"disposition_id":disposition_id}),
    )
}

// SECURITY: Read only the exact selected pair/environment keys in one statement.
// The caller's transaction supplies either the hydration snapshot or the
// post-lock mutation view; a separate pool read could mix two decision epochs.
async fn batch_disposition_ids_tx(
    tx: &mut Transaction<'_, Postgres>,
    pairs: &[(String, String)],
    environment_ids: &[Uuid],
) -> Result<BTreeMap<(String, String, Uuid), Uuid>, PoamError> {
    let cve_ids = pairs.iter().map(|pair| pair.0.clone()).collect::<Vec<_>>();
    let packages = pairs.iter().map(|pair| pair.1.clone()).collect::<Vec<_>>();
    let rows: Vec<(String, String, Uuid, Uuid)> = sqlx::query_as(
        r#"SELECT disposition.canonical_cve_id::text,
                  disposition.canonical_package_name,disposition.environment_id,
                  disposition.id
           FROM UNNEST($1::text[],$2::text[]) AS pair(cve_id,package_name)
           JOIN cve_current_environment_dispositions disposition
             ON disposition.canonical_cve_id=pair.cve_id
            AND disposition.canonical_package_name=pair.package_name
           WHERE disposition.environment_id=ANY($3)"#,
    )
    .bind(cve_ids)
    .bind(packages)
    .bind(environment_ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(cve_id, package_name, environment_id, id)| {
            ((cve_id, package_name, environment_id), id)
        })
        .collect())
}

fn batch_evidence_conflict(cve_id: &str, package_name: &str, environment_id: Uuid) -> PoamError {
    PoamError::ConflictDetails(
        "batch_evidence_changed",
        "Exact current CVE evidence changed since batch hydration; refresh and retry".into(),
        json!({"pair":{"cve_id":cve_id,"canonical_package_name":package_name},
               "environment_id":environment_id}),
    )
}

// SECURITY: Inventory classification uses only active systems visible to the
// reloaded actor. Neither the fallback reason nor its empty environment list
// distinguishes nonexistent pairs from pairs in another operator's scope.
async fn batch_visible_inventory_only_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    cve_id: &str,
    package_name: &str,
) -> Result<bool, PoamError> {
    Ok(sqlx::query_scalar::<_, bool>(
        r#"SELECT EXISTS (
             SELECT 1 FROM view_active_scheduled_exact_cve_occurrences occurrence
             JOIN systems system ON system.id=occurrence.system_id AND system.is_active
             WHERE occurrence.cve_id=$1 AND occurrence.package_name=$2
               AND ($3 OR system.environment_id=ANY($4))
           ) OR EXISTS (
             SELECT 1 FROM view_system_vulnerabilities history
             JOIN systems system ON system.hostname=history.hostname AND system.is_active
             WHERE history.cve_id=$1
               AND COALESCE(history.package_pname,history.package_name)=$2
               AND ($3 OR system.environment_id=ANY($4))
               AND NOT EXISTS (SELECT 1 FROM view_current_cve_authority current
                               WHERE current.system_id=system.id)
               AND NOT EXISTS (SELECT 1 FROM view_active_scheduled_cve_scan_targets scheduled
                               WHERE scheduled.system_id=system.id)
           )"#,
    )
    .bind(cve_id)
    .bind(package_name)
    .bind(actor.is_admin)
    .bind(&actor.environment_ids)
    .fetch_one(&mut **tx)
    .await?)
}

/// Hydrates authoritative batch metadata for exact CVE/package identities.
///
/// The browser's selection may reference identities from pages it has not
/// loaded. This reads current exact evidence for exactly the named
/// identities, independent of any visible table state, in one repeatable-read
/// snapshot. Every requested identity is returned. A pair without visible
/// Current evidence is unavailable and has no environment or host authority;
/// visible inventory-only evidence is distinguished from absent or inaccessible
/// evidence without disclosing which hidden scope contains the pair.
/// Actionable items carry opaque tokens that bind each exact subject set and
/// active environment disposition row ID (or its absence) in that same
/// snapshot. Unavailable items carry no tokens, advisory metadata, or scope.
/// A new or replaced decision requires hydration again before mutation.
///
/// Restricted credentials require audience `mcp` or `api`, an unexpired grant, and both
/// `cves:read` and `poams:read` because hydration reads related POA&M metadata.
/// The read reloads the active owner's roles and memberships and intersects
/// them with the original environment grant; Admin ownership cannot widen it.
/// Browser-session behavior is unchanged.
///
/// # Errors
///
/// Returns a validation error when the pair list is empty, exceeds the
/// bounded batch identity limit, or names a malformed identity; a forbidden
/// error when owner or credential authority denies the read; or a database
/// error when evidence cannot be loaded. An unsafe shared POA&M, including a
/// hidden recorded subject, fails the whole response with
/// [`PoamError::NotFound`], not partial batch metadata.
pub async fn fleet_cve_batch_detail(
    pool: &PgPool,
    actor: &PoamActor,
    request: FleetCveBatchDetailRequest,
) -> Result<FleetCveBatchDetailResponse, PoamError> {
    if request.pairs.is_empty() || request.pairs.len() > MAX_FLEET_CVE_BATCH_IDENTITIES {
        return Err(PoamError::Validation(
            "invalid_batch_pairs",
            format!(
                "Batch hydration requires between 1 and {MAX_FLEET_CVE_BATCH_IDENTITIES} exact CVE/package identities"
            ),
        ));
    }
    let mut pairs = Vec::with_capacity(request.pairs.len());
    for pair in &request.pairs {
        pairs.push(canonicalize_batch_pair(pair)?);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let actor = current_reading_actor_tx(&mut tx, actor).await?;
    let cve_ids = pairs
        .iter()
        .map(|(cve_id, _)| cve_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let advisories: BTreeMap<String, (String, Option<f32>)> =
        sqlx::query_as::<_, (String, String, Option<f32>)>(
            r#"SELECT id,lower(severity_from_cvss(cvss_v3_score)),cvss_v3_score::real
           FROM cves WHERE id=ANY($1)"#,
        )
        .bind(&cve_ids)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|(cve_id, severity, cvss)| (cve_id, (severity, cvss)))
        .collect();
    let mut hydrated = Vec::with_capacity(pairs.len());
    for (cve_id, package_name) in pairs {
        let subjects = fleet_cve_subjects_tx(&mut tx, &actor, &cve_id, &package_name, None).await?;
        let unavailable_reason = if subjects.is_empty() {
            Some(
                if batch_visible_inventory_only_tx(&mut tx, &actor, &cve_id, &package_name).await? {
                    CveBatchUnavailableReason::InventoryOnly
                } else {
                    CveBatchUnavailableReason::StaleOrInaccessible
                },
            )
        } else {
            None
        };
        hydrated.push((cve_id, package_name, subjects, unavailable_reason));
    }
    // A zero-subject token for another selected pair in the same environment
    // detects a newly affected pair/environment between hydration and submit.
    let environment_ids = hydrated
        .iter()
        .flat_map(|(_, _, subjects, _)| subjects.iter().map(|subject| subject.environment_id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let disposition_ids = batch_disposition_ids_tx(
        &mut tx,
        &hydrated
            .iter()
            .filter(|(_, _, subjects, _)| !subjects.is_empty())
            .map(|(cve_id, package_name, _, _)| (cve_id.clone(), package_name.clone()))
            .collect::<Vec<_>>(),
        &environment_ids,
    )
    .await?;
    let mut items = Vec::with_capacity(hydrated.len());
    for (cve_id, package_name, subjects, unavailable_reason) in hydrated {
        if let Some(reason) = unavailable_reason {
            items.push(FleetCveBatchDetailItem {
                cve_id,
                canonical_package_name: package_name,
                state: CveBatchDetailState::Unavailable,
                unavailable_reason: Some(reason),
                severity: "unknown".into(),
                cvss_v3_score: None,
                environments: Vec::new(),
            });
            continue;
        }
        let affected_environment_ids = subjects
            .iter()
            .map(|subject| subject.environment_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let dispositions =
            fleet_cve_dispositions_tx(&mut tx, &cve_id, &package_name, &affected_environment_ids)
                .await?;
        require_restricted_disposition_visibility_tx(&mut tx, &actor, dispositions.values())
            .await?;
        let mut environments = environment_ids
            .iter()
            .map(|environment_id| {
                let count = subjects
                    .iter()
                    .filter(|subject| subject.environment_id == *environment_id)
                    .count() as i64;
                let environment_name = subjects
                    .iter()
                    .find(|subject| subject.environment_id == *environment_id)
                    .map(|subject| subject.environment_name.clone())
                    .unwrap_or_default();
                let existing_state =
                    dispositions
                        .get(environment_id)
                        .map(|disposition| match disposition {
                            CveEnvironmentDisposition::Accepted { .. } => {
                                CveBatchExistingState::Accepted
                            }
                            CveEnvironmentDisposition::Scheduled { .. } => {
                                CveBatchExistingState::Scheduled
                            }
                        });
                CveBatchEnvironmentSummary {
                    environment_id: *environment_id,
                    environment_name,
                    exact_affected_system_count: count,
                    existing_state,
                    evidence_token: batch_evidence_token(
                        &subjects,
                        *environment_id,
                        disposition_ids
                            .get(&(cve_id.clone(), package_name.clone(), *environment_id))
                            .copied(),
                    ),
                }
            })
            .collect::<Vec<_>>();
        environments.sort_by(|a, b| a.environment_name.cmp(&b.environment_name));
        let (severity, cvss_v3_score) = advisories
            .get(&cve_id)
            .cloned()
            .unwrap_or_else(|| ("unknown".to_string(), None));
        items.push(FleetCveBatchDetailItem {
            cve_id,
            canonical_package_name: package_name,
            state: CveBatchDetailState::Actionable,
            unavailable_reason: None,
            severity,
            cvss_v3_score,
            environments,
        });
    }
    tx.commit().await?;
    Ok(FleetCveBatchDetailResponse { items })
}

async fn lock_batch_cve_keys_tx(
    tx: &mut Transaction<'_, Postgres>,
    cve_ids: &[String],
) -> Result<(), PoamError> {
    sqlx::query(
        r#"SELECT lock_poam_cve_key(key.cve_id)
           FROM (SELECT DISTINCT unnest($1::text[]) AS cve_id ORDER BY cve_id) key"#,
    )
    .bind(cve_ids)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Locks the exact-CVE-finding key for every real `(system, cve, package)`
/// triple observed by the batch, generalizing [`lock_fleet_cve_scope_tx`]
/// across more than one CVE/package pair.
///
/// CONCURRENCY: `all_system_ids` bounds the existing-row lookup; the
/// `requested_*` arrays carry only the exact triples actually affected by
/// this batch, never a synthetic cross-product of every system and pair.
async fn lock_batch_fleet_cve_finding_keys_tx(
    tx: &mut Transaction<'_, Postgres>,
    all_system_ids: &[Uuid],
    requested_system_ids: &[Uuid],
    requested_cve_ids: &[String],
    requested_packages: &[String],
) -> Result<(), PoamError> {
    sqlx::query(
        r#"SELECT lock_poam_cve_finding_key(
                    key.system_id,key.canonical_cve_id,key.canonical_package_name)
           FROM (
             SELECT DISTINCT system_id,canonical_cve_id,canonical_package_name
             FROM (
               SELECT finding.system_id,finding.canonical_cve_id,
                      finding.canonical_package_name
               FROM poam_cve_findings finding WHERE finding.system_id=ANY($1)
               UNION ALL
               SELECT * FROM UNNEST($2::uuid[],$3::text[],$4::text[])
                 AS requested(system_id,cve_id,package)
             ) all_keys
             ORDER BY system_id,canonical_cve_id,canonical_package_name
           ) key"#,
    )
    .bind(all_system_ids)
    .bind(requested_system_ids)
    .bind(requested_cve_ids)
    .bind(requested_packages)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Generates a POA&M title for one exact CVE/package identity, matching the
/// existing single-CVE fleet triage title format exactly
/// (`"{cve_id} - patch {package}"`).
fn batch_pair_title(cve_id: &str, package_name: &str) -> String {
    format!("{cve_id} - patch {package_name}")
}

/// Maps one CVE's advisory severity to the existing production POA&M risk
/// categories used for single-CVE fleet triage.
fn batch_pair_risk(cve_id: &str, severities: &BTreeMap<String, String>) -> PoamRisk {
    match severities.get(cve_id).map(String::as_str) {
        Some("critical") | Some("high") => PoamRisk::High,
        Some("medium") => PoamRisk::Medium,
        _ => PoamRisk::Low,
    }
}

#[derive(Debug, Clone)]
struct BatchTriageTarget {
    cve_id: String,
    package_name: String,
    environment_id: Uuid,
    subjects: Vec<FleetCveSubject>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum BatchScheduleKey {
    One,
    Package(String),
    Environment(Uuid),
}

fn batch_schedule_key(
    grouping: CveBatchScheduleGrouping,
    target: &BatchTriageTarget,
) -> BatchScheduleKey {
    match grouping {
        CveBatchScheduleGrouping::One => BatchScheduleKey::One,
        CveBatchScheduleGrouping::PerPackage => {
            BatchScheduleKey::Package(target.package_name.clone())
        }
        CveBatchScheduleGrouping::PerEnvironment => {
            BatchScheduleKey::Environment(target.environment_id)
        }
    }
}

/// Creates the POA&Ms for a scheduled batch and links each target's exact
/// subjects to its group's POA&M.
///
/// Returns the POA&M for every schedule group and the created IDs in creation
/// order. An `AcceptRisk` disposition creates nothing. `source` names the
/// calling mutation in each POA&M's creation activity.
///
/// # Errors
///
/// Returns a validation error for an oversized generated title or plan, or a
/// database error. The caller owns the transaction and its writer locks.
async fn create_batch_schedule_poams_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    clock: &dyn PoamClock,
    targets: &[BatchTriageTarget],
    disposition: &CveBatchDisposition,
    source: &str,
) -> Result<(BTreeMap<BatchScheduleKey, Uuid>, Vec<Uuid>), PoamError> {
    let mut poam_ids_created: Vec<Uuid> = Vec::new();
    // INVARIANT: Group plans can share distinct CVE identities under 0296,
    // but each disposition and link still belongs to its exact pair/host.
    let mut target_poam_id: BTreeMap<BatchScheduleKey, Uuid> = BTreeMap::new();
    if let CveBatchDisposition::SchedulePatch {
        grouping,
        assignee,
        target_date,
        plan,
        default_milestones,
    } = disposition
    {
        let resolved_assignee = resolve_assignee_tx(&mut *tx, assignee).await?;
        let cve_id_list = targets
            .iter()
            .map(|target| target.cve_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let severities: BTreeMap<String, String> = sqlx::query_as::<_, (String, String)>(
            r#"SELECT id,lower(severity_from_cvss(cvss_v3_score)) FROM cves WHERE id=ANY($1)"#,
        )
        .bind(&cve_id_list)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        let mut groups: BTreeMap<BatchScheduleKey, Vec<&BatchTriageTarget>> = BTreeMap::new();
        for target in targets {
            groups
                .entry(batch_schedule_key(*grouping, target))
                .or_default()
                .push(target);
        }
        for (key, members) in &groups {
            let first = members[0];
            let title = match key {
                BatchScheduleKey::One => "Patch selected CVEs".to_string(),
                BatchScheduleKey::Package(package) if members.len() == 1 => {
                    batch_pair_title(&first.cve_id, package)
                }
                BatchScheduleKey::Package(package) => format!("Patch {package} CVEs"),
                BatchScheduleKey::Environment(_) => {
                    format!("Patch CVEs in {}", first.subjects[0].environment_name)
                }
            };
            // The plan's risk is the highest advisory risk among its exact
            // members; a low-risk pair must not downgrade a high-risk group.
            let risk = if members
                .iter()
                .any(|target| batch_pair_risk(&target.cve_id, &severities) == PoamRisk::High)
            {
                PoamRisk::High
            } else if members
                .iter()
                .any(|target| batch_pair_risk(&target.cve_id, &severities) == PoamRisk::Medium)
            {
                PoamRisk::Medium
            } else {
                PoamRisk::Low
            };
            let group_plan = if plan.trim().is_empty() {
                match key {
                    BatchScheduleKey::Package(package) => format!("Upgrade {package} to a patched release and verify with an exact follow-up scan."),
                    _ => "Upgrade affected packages to patched releases and verify with exact follow-up scans.".to_string(),
                }
            } else {
                plan.trim().to_string()
            };
            validate_text_length(&title, MAX_SHORT_TEXT_BYTES, "text_too_long", "title")?;
            validate_text_length(&group_plan, MAX_PLAN_BYTES, "text_too_long", "plan")?;
            let poam_id: Uuid = sqlx::query_scalar(
                r#"INSERT INTO poams(title,plan,owner,owner_kind,owner_user_id,
                      owner_group_name,target_date,risk,created_by)
                   VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id"#,
            )
            .bind(&title)
            .bind(&group_plan)
            .bind(&resolved_assignee.owner)
            .bind(resolved_assignee.kind)
            .bind(resolved_assignee.user_id)
            .bind(resolved_assignee.group_name.as_deref())
            .bind(target_date)
            .bind(risk.as_str())
            .bind(actor.user_id)
            .fetch_one(&mut **tx)
            .await?;
            poam_ids_created.push(poam_id);
            target_poam_id.insert(key.clone(), poam_id);
            if *default_milestones {
                for (ordinal, (offset, milestone_title)) in [14_i64, 28, 35, 49, 56]
                    .into_iter()
                    .zip([
                        "Update NixOS module",
                        "Deploy to staging",
                        "Validate new configuration",
                        "Deploy to production",
                        "Verify CVE remediation passes",
                    ])
                    .enumerate()
                {
                    let milestone_date = if ordinal == 4 {
                        *target_date
                    } else {
                        (clock.today() + Duration::days(offset)).min(*target_date)
                    };
                    sqlx::query(
                        r#"INSERT INTO poam_milestones(poam_id,ordinal,title,target_date,
                              created_by,updated_by) VALUES($1,$2,$3,$4,$5,$5)"#,
                    )
                    .bind(poam_id)
                    .bind(ordinal as i32)
                    .bind(milestone_title)
                    .bind(milestone_date)
                    .bind(actor.user_id)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            insert_activity_and_audit(
                &mut *tx,
                poam_id,
                actor.user_id,
                &actor.identifier,
                "created",
                &json!({
                    "poam_id":poam_id,"revision":1,"source":source,
                    "grouping":format!("{grouping:?}"),
                    "pairs":members.iter().map(|member| format!("{}:{}",member.cve_id,member.package_name)).collect::<Vec<_>>(),
                    "subject_count":members.iter().map(|target| target.subjects.len()).sum::<usize>()
                }),
                actor.request_origin.as_deref(),
                actor.access_token_id(),
            )
            .await?;
        }
        for target in targets {
            let poam_id = target_poam_id[&batch_schedule_key(*grouping, target)];
            let baselines = target
                .subjects
                .iter()
                .map(FleetCveSubject::baseline)
                .collect::<Vec<_>>();
            materialize_exact_subjects_tx(
                &mut *tx,
                poam_id,
                actor.user_id,
                &baselines,
                &target.cve_id,
                &target.package_name,
            )
            .await?;
        }
    }
    Ok((target_poam_id, poam_ids_created))
}

/// Applies one bounded, atomic batch CVE triage mutation across many exact
/// pairs and a chosen set of environments.
///
/// Retries serialization failures, matching ordinary single-CVE fleet
/// triage.
///
/// # Errors
///
/// Returns a validation error for malformed, out-of-bound, or entirely
/// ineligible input (no applicable writable pair/environment), a
/// forbidden error when the actor cannot mutate or names an environment
/// outside its scope, a conflict error when current evidence changed while
/// locks were acquired or a disposition changed since hydration, or a
/// database error on persistence failure.
pub async fn triage_fleet_cves_batch(
    pool: &PgPool,
    actor: &PoamActor,
    request: FleetCveBatchTriageRequest,
    clock: &dyn PoamClock,
) -> Result<FleetCveBatchTriageResponse, PoamError> {
    for retry in 0..3 {
        match triage_fleet_cves_batch_once(pool, actor, request.clone(), clock).await {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            result => return result,
        }
    }
    unreachable!()
}

// INVARIANT: Unlike single-CVE fleet triage, a batch request need not supply a
// disposition for every currently affected environment of a pair. It applies
// its one chosen disposition only to the picked environments where that pair
// is actually found and leaves every other environment fully untouched. An
// environment/pair combination that already carries an active `Scheduled`
// disposition is never written by this endpoint, independent of
// `skip_existing`; overwriting an existing schedule requires the single-CVE
// triage endpoint, which can safely retire and reuse or replace one active
// remediation link. This keeps the batch mutation free of the final-active-
// subject POA&M-emptying hazard that single-CVE triage must otherwise guard.
async fn triage_fleet_cves_batch_once(
    pool: &PgPool,
    actor: &PoamActor,
    request: FleetCveBatchTriageRequest,
    clock: &dyn PoamClock,
) -> Result<FleetCveBatchTriageResponse, PoamError> {
    require_mutator(actor)?;
    if request.pairs.is_empty() || request.pairs.len() > MAX_FLEET_CVE_BATCH_IDENTITIES {
        return Err(PoamError::Validation(
            "invalid_batch_pairs",
            format!(
                "Batch triage requires between 1 and {MAX_FLEET_CVE_BATCH_IDENTITIES} exact CVE/package identities"
            ),
        ));
    }
    if request.environment_ids.is_empty()
        || request.environment_ids.len() > MAX_FLEET_CVE_ENVIRONMENTS
    {
        return Err(PoamError::Validation(
            "invalid_environment_actions",
            format!(
                "Batch triage requires between 1 and {MAX_FLEET_CVE_ENVIRONMENTS} environments"
            ),
        ));
    }
    if !actor.is_admin {
        let allowed = actor.environment_ids.iter().collect::<BTreeSet<_>>();
        if request
            .environment_ids
            .iter()
            .any(|id| !allowed.contains(id))
        {
            return Err(PoamError::Forbidden);
        }
    }
    let mut pairs = BTreeSet::new();
    for pair in &request.pairs {
        pairs.insert(canonicalize_batch_pair(pair)?);
    }
    let environment_ids = request
        .environment_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if request.expected_tokens.len() != pairs.len() * environment_ids.len() {
        return Err(PoamError::Validation(
            "invalid_batch_evidence_tokens",
            "A hydration token is required for every selected pair and environment".into(),
        ));
    }
    let mut expected_tokens = BTreeMap::new();
    for token in &request.expected_tokens {
        let key = canonicalize_batch_pair(&token.pair)?;
        if !pairs.contains(&key)
            || !environment_ids.contains(&token.environment_id)
            || expected_tokens
                .insert((key, token.environment_id), token.evidence_token.as_str())
                .is_some()
        {
            return Err(PoamError::Validation(
                "invalid_batch_evidence_tokens",
                "Batch evidence tokens must uniquely match the selected pairs and environments"
                    .into(),
            ));
        }
    }
    match &request.disposition {
        CveBatchDisposition::AcceptRisk { justification, .. } => {
            let justification = justification.trim();
            if !(10..=2_000).contains(&justification.len()) {
                return Err(PoamError::Validation(
                    "invalid_acceptance_justification",
                    "Acceptance justification must be between 10 and 2000 bytes".into(),
                ));
            }
        }
        CveBatchDisposition::SchedulePatch { assignee, plan, .. } => {
            if !plan.trim().is_empty() {
                validate_text_length(plan.trim(), MAX_PLAN_BYTES, "text_too_long", "plan")?;
            }
            if matches!(assignee, PoamAssigneeRequest::Unassigned) {
                return Err(PoamError::Validation(
                    "invalid_poam_assignee",
                    "Scheduled remediation requires a typed user or group assignee".into(),
                ));
            }
        }
    }

    let mut tx = pool.begin().await?;
    let cve_ids = pairs
        .iter()
        .map(|(cve_id, _)| cve_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // CONCURRENCY: Every distinct CVE key is locked in one sorted statement,
    // the same pattern `reopen` uses for a POA&M spanning multiple CVEs, so a
    // concurrent batch or single-CVE mutation cannot deadlock against this
    // transaction's lock acquisition order.
    lock_batch_cve_keys_tx(&mut tx, &cve_ids).await?;
    let locked_environments: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM environments WHERE id=ANY($1) ORDER BY id FOR UPDATE")
            .bind(&environment_ids)
            .fetch_all(&mut *tx)
            .await?;
    if locked_environments != environment_ids {
        return Err(PoamError::Conflict(
            "batch_environment_missing",
            "A selected environment no longer exists; refresh and retry".into(),
        ));
    }

    let mut before_subjects: BTreeMap<(String, String), Vec<FleetCveSubject>> = BTreeMap::new();
    for (cve_id, package_name) in &pairs {
        let subjects =
            fleet_cve_subjects_tx(&mut tx, actor, cve_id, package_name, Some(&environment_ids))
                .await?;
        before_subjects.insert((cve_id.clone(), package_name.clone()), subjects);
    }
    let all_system_ids = before_subjects
        .values()
        .flat_map(|subjects| subjects.iter().map(|subject| subject.system_id))
        .collect::<BTreeSet<_>>();
    for system_id in &all_system_ids {
        crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, *system_id)
            .await?;
    }
    let system_ids_vec = all_system_ids.into_iter().collect::<Vec<_>>();
    lock_policy_finding_keys_for_systems_tx(&mut tx, &system_ids_vec).await?;
    let mut requested_system_ids = Vec::new();
    let mut requested_cve_ids = Vec::new();
    let mut requested_packages = Vec::new();
    for ((cve_id, package_name), subjects) in &before_subjects {
        for subject in subjects {
            requested_system_ids.push(subject.system_id);
            requested_cve_ids.push(cve_id.clone());
            requested_packages.push(package_name.clone());
        }
    }
    lock_batch_fleet_cve_finding_keys_tx(
        &mut tx,
        &system_ids_vec,
        &requested_system_ids,
        &requested_cve_ids,
        &requested_packages,
    )
    .await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&system_ids_vec)
        .execute(&mut *tx)
        .await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    // SECURITY: The actor may have lost environment membership since the
    // request was constructed. Check the full selected scope after reload.
    if pairs.len() > MAX_FLEET_CVE_BATCH_IDENTITIES
        || environment_ids.len() > MAX_FLEET_CVE_ENVIRONMENTS
    {
        return Err(PoamError::Validation(
            "invalid_batch_size",
            "Batch selection exceeds its limit".into(),
        ));
    }
    if !actor.is_admin
        && environment_ids
            .iter()
            .any(|id| !actor.environment_ids.contains(id))
    {
        return Err(PoamError::Forbidden);
    }

    let pair_keys = pairs.iter().cloned().collect::<Vec<_>>();
    let disposition_ids = batch_disposition_ids_tx(&mut tx, &pair_keys, &environment_ids).await?;

    // CONCURRENCY: Re-derive every pair's exact subject set after every lock
    // is held. Any change fails the complete batch atomically; a partially
    // stale batch never commits a partially stale mutation.
    let mut after_subjects: BTreeMap<(String, String), Vec<FleetCveSubject>> = BTreeMap::new();
    for (cve_id, package_name) in &pairs {
        let subjects = fleet_cve_subjects_tx(
            &mut tx,
            &actor,
            cve_id,
            package_name,
            Some(&environment_ids),
        )
        .await?;
        let key = (cve_id.clone(), package_name.clone());
        for environment_id in &environment_ids {
            let disposition_id = disposition_ids
                .get(&(cve_id.clone(), package_name.clone(), *environment_id))
                .copied();
            let current = batch_evidence_token(&subjects, *environment_id, disposition_id);
            if before_subjects
                .get(&key)
                .map(|before| batch_evidence_token(before, *environment_id, disposition_id))
                != Some(current.clone())
                || expected_tokens
                    .get(&(key.clone(), *environment_id))
                    .copied()
                    != Some(current.as_str())
            {
                return Err(batch_evidence_conflict(
                    cve_id,
                    package_name,
                    *environment_id,
                ));
            }
        }
        // SECURITY: An entirely unavailable pair must fail even if a caller
        // supplies the valid zero-subject token for every picked environment.
        // A visible pair present only in an unpicked environment may still be
        // skipped under the existing batch contract.
        if subjects.is_empty()
            && fleet_cve_subjects_tx(&mut tx, &actor, cve_id, package_name, None)
                .await?
                .is_empty()
        {
            return Err(PoamError::Conflict(
                "batch_pair_unavailable",
                "A selected CVE/package pair is no longer actionable; refresh and retry".into(),
            ));
        }
        // INVARIANT: A pair may be current only in an unpicked environment.
        // Its picked-environment zero-subject token still has to match, but
        // that pair is skipped rather than aborting the other exact targets.
        // An identity that lost a picked subject fails the token comparison
        // above before it reaches this branch.
        after_subjects.insert(key, subjects);
    }

    let overridden: BTreeSet<(Uuid, String, String)> = if matches!(
        request.disposition,
        CveBatchDisposition::SchedulePatch { .. }
    ) && !system_ids_vec.is_empty()
    {
        sqlx::query_as::<_, (Uuid, String, String)>(
            r#"SELECT system_id,canonical_cve_id,canonical_package_name
                   FROM cve_current_system_dispositions WHERE system_id=ANY($1)"#,
        )
        .bind(&system_ids_vec)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect()
    } else {
        BTreeSet::new()
    };

    let mut pair_dispositions: BTreeMap<
        (String, String),
        BTreeMap<Uuid, CveEnvironmentDisposition>,
    > = BTreeMap::new();
    for (key, subjects) in &after_subjects {
        let env_ids = subjects
            .iter()
            .map(|subject| subject.environment_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if env_ids.is_empty() {
            continue;
        }
        let dispositions = fleet_cve_dispositions_tx(&mut tx, &key.0, &key.1, &env_ids).await?;
        pair_dispositions.insert(key.clone(), dispositions);
    }

    let mut targets: Vec<BatchTriageTarget> = Vec::new();
    let mut applied_pairs: BTreeMap<(String, String), Vec<Uuid>> = BTreeMap::new();
    let mut skipped_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (key, subjects) in &after_subjects {
        let (cve_id, package_name) = key.clone();
        let empty = BTreeMap::new();
        let dispositions = pair_dispositions.get(key).unwrap_or(&empty);
        let env_ids = subjects
            .iter()
            .map(|subject| subject.environment_id)
            .collect::<BTreeSet<_>>();
        let mut wrote_any = false;
        for environment_id in env_ids {
            let existing = dispositions.get(&environment_id);
            let unchanged_accepted = matches!(
                (&request.disposition, existing),
                (
                    CveBatchDisposition::AcceptRisk { justification, review_date },
                    Some(CveEnvironmentDisposition::Accepted {
                        justification: current_justification,
                        review_date: current_review_date,
                        ..
                    })
                ) if justification.trim() == current_justification
                    && review_date == current_review_date
            );
            let eligible = match existing {
                None => true,
                Some(CveEnvironmentDisposition::Accepted { .. }) => {
                    !request.skip_existing && !unchanged_accepted
                }
                Some(CveEnvironmentDisposition::Scheduled { .. }) => false,
            };
            if !eligible {
                continue;
            }
            let mut env_subjects = subjects
                .iter()
                .filter(|subject| subject.environment_id == environment_id)
                .cloned()
                .collect::<Vec<_>>();
            if matches!(
                request.disposition,
                CveBatchDisposition::SchedulePatch { .. }
            ) {
                env_subjects.retain(|subject| {
                    !overridden.contains(&(subject.system_id, cve_id.clone(), package_name.clone()))
                });
            }
            if env_subjects.is_empty() {
                continue;
            }
            wrote_any = true;
            applied_pairs
                .entry(key.clone())
                .or_default()
                .push(environment_id);
            targets.push(BatchTriageTarget {
                cve_id: cve_id.clone(),
                package_name: package_name.clone(),
                environment_id,
                subjects: env_subjects,
            });
        }
        if !wrote_any {
            skipped_pairs.insert(key.clone());
        }
    }
    if targets.is_empty() {
        return Err(PoamError::Validation(
            "batch_no_applicable_targets",
            "No selected CVE/package identity has an applicable, writable environment".into(),
        ));
    }

    let now = clock.now();
    let (target_poam_id, poam_ids_created) = create_batch_schedule_poams_tx(
        &mut tx,
        &actor,
        clock,
        &targets,
        &request.disposition,
        "fleet_cve_batch_triage",
    )
    .await?;

    for target in &targets {
        let existing = pair_dispositions
            .get(&(target.cve_id.clone(), target.package_name.clone()))
            .and_then(|dispositions| dispositions.get(&target.environment_id));
        if existing.is_some() {
            sqlx::query(
                r#"UPDATE cve_environment_dispositions
                   SET retired_at=$4,retired_by=$5,retirement_reason='fleet_batch_triage_changed'
                   WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                     AND environment_id=$3 AND retired_at IS NULL"#,
            )
            .bind(&target.cve_id)
            .bind(&target.package_name)
            .bind(target.environment_id)
            .bind(now)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await?;
        }
        match &request.disposition {
            CveBatchDisposition::AcceptRisk {
                justification,
                review_date,
            } => {
                sqlx::query(
                    r#"INSERT INTO cve_environment_dispositions(
                          canonical_cve_id,canonical_package_name,environment_id,
                          state,justification,review_date,accepted_by,accepted_at)
                       VALUES($1,$2,$3,'accepted',$4,$5,$6,$7)"#,
                )
                .bind(&target.cve_id)
                .bind(&target.package_name)
                .bind(target.environment_id)
                .bind(justification.trim())
                .bind(review_date)
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            CveBatchDisposition::SchedulePatch { grouping, .. } => {
                let poam_id = target_poam_id[&batch_schedule_key(*grouping, target)];
                sqlx::query(
                    r#"INSERT INTO cve_environment_dispositions(
                          canonical_cve_id,canonical_package_name,environment_id,
                          state,poam_id,scheduled_by,scheduled_at)
                       VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
                )
                .bind(&target.cve_id)
                .bind(&target.package_name)
                .bind(target.environment_id)
                .bind(poam_id)
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    sqlx::query(
        r#"INSERT INTO admin_audit_events(
              actor_user_id,actor_identifier,action,target,request_origin,metadata)
           VALUES($1,$2,'fleet_cve_batch_triaged',$3,$4,$5)"#,
    )
    .bind(actor.user_id)
    .bind(&actor.identifier)
    .bind(format!("cves:batch:{}", targets.len()))
    .bind(actor.request_origin.as_deref())
    .bind(json!({
        "requested_pair_count":pairs.len(),"applied_target_count":targets.len(),
        "applied_pairs":applied_pairs.keys().map(|(cve_id,package)| format!("{cve_id}:{package}")).collect::<Vec<_>>(),
        "skipped_pairs":skipped_pairs.iter().map(|(cve_id,package)| format!("{cve_id}:{package}")).collect::<Vec<_>>(),
        "poam_ids":poam_ids_created
    }))
    .execute(&mut *tx)
    .await?;

    let applied = applied_pairs
        .into_iter()
        .map(
            |((cve_id, package_name), environment_ids)| CveBatchAppliedPair {
                pair: CveBatchPairIdentity {
                    cve_id,
                    canonical_package_name: package_name,
                },
                environment_ids,
            },
        )
        .collect::<Vec<_>>();
    let skipped = skipped_pairs
        .into_iter()
        .map(|(cve_id, package_name)| CveBatchPairIdentity {
            cve_id,
            canonical_package_name: package_name,
        })
        .collect::<Vec<_>>();
    tx.commit().await?;
    for target in &targets {
        schedule_scheduled_environment_cve_reconciliation_for_environment(
            pool,
            target.environment_id,
            target.cve_id.clone(),
            target.package_name.clone(),
        );
    }
    Ok(FleetCveBatchTriageResponse {
        applied,
        skipped,
        poam_ids: poam_ids_created,
    })
}

/// Applies one atomic host-override decision to many CVE/package pairs on one
/// system, from System Detail batch triage.
///
/// Retries serialization failures, matching single-CVE triage. See
/// [`SystemCveBatchTriageRequest`] for the scope and skip rules. The response
/// reuses [`FleetCveBatchTriageResponse`]; each applied pair lists the
/// system's environment, which is evidence context only. No environment
/// default is written.
///
/// # Errors
///
/// Returns a validation error for malformed or out-of-bound input or when no
/// pair is writable, not found when the system is absent or hidden, a
/// forbidden error when the actor cannot mutate, a conflict error when a pair
/// is not a current exact occurrence on the system or its evidence or
/// environment changed while locks were acquired, or a database error.
pub async fn triage_system_cves_batch(
    pool: &PgPool,
    actor: &PoamActor,
    system_id: Uuid,
    request: SystemCveBatchTriageRequest,
    clock: &dyn PoamClock,
) -> Result<FleetCveBatchTriageResponse, PoamError> {
    for retry in 0..3 {
        match triage_system_cves_batch_once(pool, actor, system_id, request.clone(), clock).await {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            result => return result,
        }
    }
    unreachable!()
}

async fn triage_system_cves_batch_once(
    pool: &PgPool,
    actor: &PoamActor,
    system_id: Uuid,
    request: SystemCveBatchTriageRequest,
    clock: &dyn PoamClock,
) -> Result<FleetCveBatchTriageResponse, PoamError> {
    require_mutator(actor)?;
    if request.pairs.is_empty() || request.pairs.len() > MAX_FLEET_CVE_BATCH_IDENTITIES {
        return Err(PoamError::Validation(
            "invalid_batch_pairs",
            format!(
                "Batch triage requires between 1 and {MAX_FLEET_CVE_BATCH_IDENTITIES} exact CVE/package identities"
            ),
        ));
    }
    let mut pairs = BTreeSet::new();
    for pair in &request.pairs {
        pairs.insert(canonicalize_batch_pair(pair)?);
    }
    match &request.disposition {
        CveBatchDisposition::AcceptRisk { justification, .. } => {
            if !(10..=2_000).contains(&justification.trim().len()) {
                return Err(PoamError::Validation(
                    "invalid_acceptance_justification",
                    "Acceptance justification must be between 10 and 2000 bytes".into(),
                ));
            }
        }
        CveBatchDisposition::SchedulePatch { assignee, plan, .. } => {
            if !plan.trim().is_empty() {
                validate_text_length(plan.trim(), MAX_PLAN_BYTES, "text_too_long", "plan")?;
            }
            if matches!(assignee, PoamAssigneeRequest::Unassigned) {
                return Err(PoamError::Validation(
                    "invalid_poam_assignee",
                    "Scheduled remediation requires a typed user or group assignee".into(),
                ));
            }
        }
    }

    let mut tx = pool.begin().await?;
    // SECURITY: A hidden or absent system returns not found before any lock
    // or evidence read can reveal whether it exists.
    let environment_id: Uuid =
        sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 AND is_active")
            .bind(system_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
            .ok_or(PoamError::NotFound)?;
    if !actor_can_access_systems_tx(&mut tx, actor, &[system_id]).await? {
        return Err(PoamError::NotFound);
    }
    let cve_ids = pairs
        .iter()
        .map(|(cve_id, _)| cve_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // CONCURRENCY: Canonical writer order, generalized from single host
    // triage to many CVEs: all CVE keys in one sorted statement, then the
    // system sentinel, policy finding keys, exact finding keys, and the
    // system row. Every writer locks a CVE key first, so holding all of this
    // batch's CVE keys before the system sentinel cannot deadlock.
    lock_batch_cve_keys_tx(&mut tx, &cve_ids).await?;
    let mut before = BTreeMap::new();
    for (cve_id, package_name) in &pairs {
        let subject = fleet_cve_subjects_tx(&mut tx, actor, cve_id, package_name, Some(&[environment_id]))
            .await?
            .into_iter()
            .find(|subject| subject.system_id == system_id)
            .ok_or_else(|| {
                PoamError::Conflict(
                    "batch_pair_unavailable",
                    "A selected CVE/package pair is not a current exact finding on this system; refresh and retry".into(),
                )
            })?;
        before.insert((cve_id.clone(), package_name.clone()), subject);
    }
    crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, system_id).await?;
    lock_policy_finding_keys_for_systems_tx(&mut tx, &[system_id]).await?;
    let requested_cve_ids = pairs
        .iter()
        .map(|(cve_id, _)| cve_id.clone())
        .collect::<Vec<_>>();
    let requested_packages = pairs
        .iter()
        .map(|(_, package)| package.clone())
        .collect::<Vec<_>>();
    lock_batch_fleet_cve_finding_keys_tx(
        &mut tx,
        &[system_id],
        &vec![system_id; pairs.len()],
        &requested_cve_ids,
        &requested_packages,
    )
    .await?;
    let current_environment_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT environment_id FROM systems WHERE id=$1 AND is_active FOR UPDATE",
    )
    .bind(system_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    if current_environment_id != Some(environment_id) {
        return Err(PoamError::Conflict(
            "cve_evidence_changed",
            "The selected system's environment changed; refresh and retry".into(),
        ));
    }
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    // SECURITY: The actor may have lost environment membership since the
    // request started. Recheck visibility after the identity reload.
    if !actor_can_access_systems_tx(&mut tx, &actor, &[system_id]).await? {
        return Err(PoamError::Forbidden);
    }

    // CONCURRENCY: Re-derive every exact occurrence after all locks are held.
    // Any change fails the complete batch; no partially stale write commits.
    let mut targets = Vec::new();
    let mut existing_accepted = BTreeSet::new();
    let mut skipped_pairs = BTreeSet::new();
    for ((cve_id, package_name), before_subject) in &before {
        let subject = fleet_cve_subjects_tx(
            &mut tx,
            &actor,
            cve_id,
            package_name,
            Some(&[environment_id]),
        )
        .await?
        .into_iter()
        .find(|subject| subject.system_id == system_id);
        if subject.as_ref() != Some(before_subject) {
            return Err(PoamError::Conflict(
                "cve_evidence_changed",
                "A selected exact occurrence changed; refresh and retry".into(),
            ));
        }
        let current_host =
            system_cve_disposition_tx(&mut tx, system_id, cve_id, package_name).await?;
        let active_link: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM poam_cve_finding_links
                 WHERE system_id=$1 AND canonical_cve_id=$2
                   AND canonical_package_name=$3 AND retired_at IS NULL)"#,
        )
        .bind(system_id)
        .bind(cve_id)
        .bind(package_name)
        .fetch_one(&mut *tx)
        .await?;
        let unchanged_accepted = matches!(
            (&request.disposition, &current_host),
            (
                CveBatchDisposition::AcceptRisk { justification, review_date },
                Some(CveEnvironmentDisposition::Accepted {
                    justification: current_justification,
                    review_date: current_review_date,
                    ..
                })
            ) if justification.trim() == current_justification
                && review_date == current_review_date
        );
        // INVARIANT: An active link means a POA&M (host or inherited
        // environment schedule) manages this exact subject. Only single-CVE
        // triage may retire that link, so batch never writes such a pair.
        let eligible = !active_link
            && match &current_host {
                None => true,
                Some(CveEnvironmentDisposition::Accepted { .. }) => {
                    !request.skip_existing && !unchanged_accepted
                }
                Some(CveEnvironmentDisposition::Scheduled { .. }) => false,
            };
        if !eligible {
            skipped_pairs.insert((cve_id.clone(), package_name.clone()));
            continue;
        }
        if current_host.is_some() {
            existing_accepted.insert((cve_id.clone(), package_name.clone()));
        }
        targets.push(BatchTriageTarget {
            cve_id: cve_id.clone(),
            package_name: package_name.clone(),
            environment_id,
            subjects: vec![before_subject.clone()],
        });
    }
    if targets.is_empty() {
        return Err(PoamError::Validation(
            "batch_no_applicable_targets",
            "No selected CVE/package identity is writable on this system".into(),
        ));
    }

    let now = clock.now();
    let (target_poam_id, poam_ids_created) = create_batch_schedule_poams_tx(
        &mut tx,
        &actor,
        clock,
        &targets,
        &request.disposition,
        "system_cve_batch_triage",
    )
    .await?;
    for target in &targets {
        if existing_accepted.contains(&(target.cve_id.clone(), target.package_name.clone())) {
            sqlx::query(
                r#"UPDATE cve_system_dispositions
                   SET retired_at=$4,retired_by=$5,retirement_reason='host_batch_triage_changed'
                   WHERE system_id=$1 AND canonical_cve_id=$2
                     AND canonical_package_name=$3 AND retired_at IS NULL"#,
            )
            .bind(system_id)
            .bind(&target.cve_id)
            .bind(&target.package_name)
            .bind(now)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await?;
        }
        match &request.disposition {
            CveBatchDisposition::AcceptRisk {
                justification,
                review_date,
            } => {
                sqlx::query(
                    r#"INSERT INTO cve_system_dispositions(
                         canonical_cve_id,canonical_package_name,system_id,state,
                         justification,review_date,accepted_by,accepted_at)
                       VALUES($1,$2,$3,'accepted',$4,$5,$6,$7)"#,
                )
                .bind(&target.cve_id)
                .bind(&target.package_name)
                .bind(system_id)
                .bind(justification.trim())
                .bind(review_date)
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            CveBatchDisposition::SchedulePatch { grouping, .. } => {
                sqlx::query(
                    r#"INSERT INTO cve_system_dispositions(
                         canonical_cve_id,canonical_package_name,system_id,state,
                         poam_id,scheduled_by,scheduled_at)
                       VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
                )
                .bind(&target.cve_id)
                .bind(&target.package_name)
                .bind(system_id)
                .bind(target_poam_id[&batch_schedule_key(*grouping, target)])
                .bind(actor.user_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    sqlx::query(
        r#"INSERT INTO admin_audit_events(
             actor_user_id,actor_identifier,action,target,request_origin,metadata)
           VALUES($1,$2,'system_host_cve_batch_triaged',$3,$4,$5)"#,
    )
    .bind(actor.user_id)
    .bind(&actor.identifier)
    .bind(format!("system:{system_id}:cves:batch:{}", targets.len()))
    .bind(actor.request_origin.as_deref())
    .bind(json!({
        "system_id":system_id,"environment_id":environment_id,"scope":"host",
        "requested_pair_count":pairs.len(),
        "applied_pairs":targets.iter().map(|target| format!("{}:{}",target.cve_id,target.package_name)).collect::<Vec<_>>(),
        "skipped_pairs":skipped_pairs.iter().map(|(cve_id,package)| format!("{cve_id}:{package}")).collect::<Vec<_>>(),
        "poam_ids":poam_ids_created
    }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    schedule_scheduled_environment_cve_reconciliation_for_system(pool, system_id);
    Ok(FleetCveBatchTriageResponse {
        applied: targets
            .into_iter()
            .map(|target| CveBatchAppliedPair {
                pair: CveBatchPairIdentity {
                    cve_id: target.cve_id,
                    canonical_package_name: target.package_name,
                },
                environment_ids: vec![environment_id],
            })
            .collect(),
        skipped: skipped_pairs
            .into_iter()
            .map(|(cve_id, package_name)| CveBatchPairIdentity {
                cve_id,
                canonical_package_name: package_name,
            })
            .collect(),
        poam_ids: poam_ids_created,
    })
}

/// Returns server-issued exact-CVE occurrence context and POA&M relationships.
///
/// The response is derived only from the latest completed schema-1 scan for
/// the system's exact deployed derivation. The read reloads the actor and
/// resolves authorization, occurrences, and all disclosed POA&M summaries in
/// one repeatable-read transaction. Inaccessible systems return
/// [`PoamError::NotFound`] before evidence details are loaded.
///
/// Restricted credentials require audience `mcp` or `api`, an unexpired grant, and both
/// `cves:read` and `poams:read` because the response includes POA&M relationships.
/// The read reloads the active owner's roles and memberships and intersects
/// them with the original environment grant; Admin ownership cannot widen it.
/// Browser-session behavior is unchanged.
///
/// # Errors
///
/// Returns a validation error for invalid history bounds, a not-found error for
/// inaccessible systems, or a database error when evidence cannot be loaded.
/// Returns [`PoamError::Forbidden`] for denied owner or credential authority.
/// If a selected POA&M summary has unsafe shared or hidden recorded subjects,
/// returns [`PoamError::NotFound`] for the whole response instead of exposing
/// partial plan metadata. POA&Ms excluded by visibility filtering stay omitted.
pub async fn cve_relationships(
    pool: &PgPool,
    actor: &PoamActor,
    system_id: Uuid,
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<CvePoamRelationship>, PoamError> {
    let history_page = relationship_page_bounds(history_limit, history_offset)?
        .unwrap_or((LEGACY_RELATIONSHIP_HISTORY_LIMIT, 0));
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let actor = current_reading_actor_tx(&mut tx, actor).await?;
    if !actor_can_access_systems_tx(&mut tx, &actor, &[system_id]).await? {
        return Err(PoamError::NotFound);
    }
    let occurrences = sqlx::query_as::<_, CurrentCveOccurrence>(
        r#"SELECT authority.system_id,authority.scan_id,
                   authority.derivation_id AS scan_derivation_id,
                   authority.scan_completed_at,
                   authority.generation_snapshot_id,
                   authority.generation,authority.store_path AS target_store_path,
                   observation.canonical_cve_id,
                  observation.canonical_package_name,
                  observation.observed_package_name,
                  observation.observed_package_version,
                  observation.observed_derivation_path AS occurrence_derivation_path,
                  observation.is_whitelisted,
                  EXISTS(SELECT 1 FROM system_cve_justifications justification
                    WHERE justification.cve_id=observation.canonical_cve_id
                      AND (justification.system_id IS NULL
                         OR justification.system_id=authority.system_id)) AS is_justified
           FROM view_current_cve_authority authority
            JOIN cve_scan_vulnerability_observations observation
              ON observation.scan_id=authority.scan_id
            WHERE authority.system_id=$1
           ORDER BY observation.canonical_cve_id,observation.canonical_package_name,
                     observation.observed_derivation_path
           LIMIT $2"#,
    )
    .bind(system_id)
    .bind(MAX_POAM_RELATIONSHIPS)
    .fetch_all(&mut *tx)
    .await?;
    let relationships =
        hydrate_cve_relationships_tx(&mut tx, &actor, system_id, occurrences, history_page, clock)
            .await?;
    tx.commit().await?;
    Ok(relationships)
}

/// Returns exact-CVE remediation context for the supplied vulnerability rows.
///
/// Each row key is resolved only against the latest completed schema-1 scan for
/// the system's exact observed Current derivation. Missing row keys produce
/// no relationship. Scan and derivation-path fields bind returned version
/// evidence to the row's exact occurrence; they do not extend the stable
/// system, CVE, and canonical-package finding identity. At most 1,000 row keys
/// are accepted in one request.
///
/// Restricted credentials require audience `mcp` or `api`, an unexpired grant, and both
/// `cves:read` and `poams:read` because the response includes POA&M relationships.
/// The read reloads the active owner's roles and memberships and intersects
/// them with the original environment grant; Admin ownership cannot widen it.
/// Browser-session behavior is unchanged.
///
/// # Errors
///
/// Returns a validation error for invalid history bounds or an oversized batch,
/// a not-found error for an inaccessible system, or a database error when
/// authoritative evidence or relationship history cannot be loaded.
/// Returns [`PoamError::Forbidden`] for denied owner or credential authority.
/// If a selected POA&M summary has unsafe shared or hidden recorded subjects,
/// returns [`PoamError::NotFound`] for the whole response instead of exposing
/// partial plan metadata. POA&Ms excluded by visibility filtering stay omitted.
pub async fn cve_relationships_for_rows(
    pool: &PgPool,
    actor: &PoamActor,
    system_id: Uuid,
    row_keys: &[CveRelationshipRowKey],
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<CvePoamRelationship>, PoamError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let relationships = cve_relationships_for_rows_tx(
        &mut tx,
        actor,
        system_id,
        row_keys,
        history_limit,
        history_offset,
        clock,
    )
    .await?;
    tx.commit().await?;
    Ok(relationships)
}

/// Returns exact-CVE remediation context inside the caller's snapshot.
///
/// The function reloads the actor's active roles and memberships before it
/// authorizes disclosure. The caller must use the same transaction for the
/// inventory rows that supplied `row_keys`.
///
/// # Errors
///
/// Returns the same errors as [`cve_relationships_for_rows`].
pub(crate) async fn cve_relationships_for_rows_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    system_id: Uuid,
    row_keys: &[CveRelationshipRowKey],
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<CvePoamRelationship>, PoamError> {
    let history_page = relationship_page_bounds(history_limit, history_offset)?
        .unwrap_or((LEGACY_RELATIONSHIP_HISTORY_LIMIT, 0));
    if row_keys.len() > MAX_CVE_RELATIONSHIP_ROWS {
        return Err(PoamError::Validation(
            "invalid_batch_size",
            "At most 1000 CVE vulnerability rows can be hydrated".into(),
        ));
    }
    let actor = current_reading_actor_tx(tx, actor).await?;
    if !actor_can_access_systems_tx(tx, &actor, &[system_id]).await? {
        return Err(PoamError::NotFound);
    }
    if row_keys.is_empty() {
        return Ok(Vec::new());
    }
    let cve_ids = row_keys
        .iter()
        .map(|key| key.canonical_cve_id.as_str())
        .collect::<Vec<_>>();
    let package_names = row_keys
        .iter()
        .map(|key| key.canonical_package_name.as_str())
        .collect::<Vec<_>>();
    let scan_ids = row_keys.iter().map(|key| key.scan_id).collect::<Vec<_>>();
    let occurrence_derivation_paths = row_keys
        .iter()
        .map(|key| key.occurrence_derivation_path.as_str())
        .collect::<Vec<_>>();
    let occurrences = sqlx::query_as::<_, CurrentCveOccurrence>(
        r#"WITH requested AS (
             SELECT * FROM UNNEST($2::text[],$3::text[],$4::uuid[],$5::text[])
               WITH ORDINALITY AS row(canonical_cve_id,
                                      canonical_package_name,scan_id,
                                      occurrence_derivation_path,ordinal)
           )
             SELECT authority.system_id,authority.scan_id,
                    authority.derivation_id AS scan_derivation_id,
                    authority.scan_completed_at,
                    authority.generation_snapshot_id,
                    authority.generation,authority.store_path AS target_store_path,
                   observation.canonical_cve_id,
                  observation.canonical_package_name,
                  observation.observed_package_name,
                  observation.observed_package_version,
                  observation.observed_derivation_path AS occurrence_derivation_path,
                  observation.is_whitelisted,
                  EXISTS(SELECT 1 FROM system_cve_justifications justification
                    WHERE justification.cve_id=observation.canonical_cve_id
                      AND (justification.system_id IS NULL
                         OR justification.system_id=authority.system_id)) AS is_justified
            FROM requested
            JOIN view_current_cve_authority authority ON authority.system_id=$1
            JOIN cve_scan_vulnerability_observations observation
              ON observation.scan_id=authority.scan_id
             AND observation.scan_id=requested.scan_id
             AND observation.canonical_cve_id=requested.canonical_cve_id
             AND observation.canonical_package_name=requested.canonical_package_name
             AND observation.observed_derivation_path
                 =requested.occurrence_derivation_path
             AND NOT observation.is_whitelisted
            ORDER BY requested.ordinal"#,
    )
    .bind(system_id)
    .bind(&cve_ids)
    .bind(&package_names)
    .bind(&scan_ids)
    .bind(&occurrence_derivation_paths)
    .fetch_all(&mut **tx)
    .await?;
    hydrate_cve_relationships_tx(tx, &actor, system_id, occurrences, history_page, clock).await
}

async fn hydrate_cve_relationships_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    system_id: Uuid,
    occurrences: Vec<CurrentCveOccurrence>,
    history_page: (i64, i64),
    clock: &dyn PoamClock,
) -> Result<Vec<CvePoamRelationship>, PoamError> {
    let cve_ids = occurrences
        .iter()
        .map(|occurrence| occurrence.canonical_cve_id.as_str())
        .collect::<Vec<_>>();
    let package_names = occurrences
        .iter()
        .map(|occurrence| occurrence.canonical_package_name.as_str())
        .collect::<Vec<_>>();
    let finding_rows = sqlx::query_as::<_, (Uuid, String, String)>(
        r#"SELECT DISTINCT finding.id,finding.canonical_cve_id,
                           finding.canonical_package_name
           FROM UNNEST($2::text[],$3::text[])
             AS requested(canonical_cve_id,canonical_package_name)
           JOIN poam_cve_findings finding
             ON finding.system_id=$1
            AND finding.canonical_cve_id=requested.canonical_cve_id
            AND finding.canonical_package_name=requested.canonical_package_name"#,
    )
    .bind(system_id)
    .bind(&cve_ids)
    .bind(&package_names)
    .fetch_all(&mut **tx)
    .await?;
    let finding_ids = finding_rows.iter().map(|row| row.0).collect::<Vec<_>>();
    // SECURITY: A restricted reader checks every related plan, current and
    // historical, before the summary query drops plans it cannot see and
    // before history paging. Any plan with a subject outside the effective
    // environments denies the whole read (full or not found). Browser
    // sessions keep the filtered summaries.
    if !actor.credential.is_browser_session() {
        let related = poam::cve_finding_related_poam_ids_tx(tx, &finding_ids).await?;
        require_restricted_poam_visibility_tx(tx, actor, &related).await?;
    }
    let summaries = poam::cve_finding_poam_summaries_tx(
        tx,
        &finding_ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        history_page,
    )
    .await?;
    require_restricted_poam_visibility_tx(
        tx,
        actor,
        &summaries
            .iter()
            .map(|(_, _, summary)| summary.id)
            .collect::<Vec<_>>(),
    )
    .await?;
    Ok(occurrences
        .into_iter()
        .map(|occurrence| {
            let finding_id = finding_rows
                .iter()
                .find(|row| {
                    row.1 == occurrence.canonical_cve_id
                        && row.2 == occurrence.canonical_package_name
                })
                .map(|row| row.0);
            let active_poam = finding_id.and_then(|finding_id| {
                summaries
                    .iter()
                    .find(|(id, active, _)| *id == finding_id && *active)
                    .map(|(_, _, summary)| summary.clone())
            });
            let active_id = active_poam.as_ref().map(|summary| summary.id);
            let mut seen = BTreeSet::new();
            let mut historical_poams = finding_id
                .into_iter()
                .flat_map(|finding_id| {
                    summaries.iter().filter(move |(id, active, summary)| {
                        *id == finding_id && !*active && Some(summary.id) != active_id
                    })
                })
                .filter(|(_, _, summary)| seen.insert(summary.id))
                .map(|(_, _, summary)| summary.clone())
                .collect::<Vec<_>>();
            let historical_has_more = historical_poams.len() as i64 > history_page.0;
            historical_poams.truncate(history_page.0 as usize);
            CvePoamRelationship {
                cve_finding_id: finding_id,
                observation: occurrence.reference(),
                observed_package_name: occurrence.observed_package_name,
                observed_package_version: occurrence.observed_package_version,
                is_whitelisted: occurrence.is_whitelisted,
                is_justified: occurrence.is_justified,
                active_poam,
                historical_poams,
                historical_has_more,
                historical_next_offset: historical_has_more
                    .then_some(history_page.1 + history_page.0),
            }
        })
        .collect())
}

/// Returns visible active POA&Ms compatible with one authoritative finding.
///
/// The server resolves `observation` against current deployed evidence before
/// it searches by the finding's policy lineage. Inaccessible findings return
/// [`PoamError::NotFound`] without revealing observation state.
///
/// # Errors
///
/// Returns a validation error for invalid bounds or search text, a precondition
/// error for stale or non-failing evidence, and a database error for query
/// failures.
pub async fn compatible_for_finding(
    pool: &PgPool,
    actor: &PoamActor,
    finding_id: Uuid,
    observation: &FindingObservationReference,
    q: Option<&str>,
    limit: Option<i64>,
    offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Page<PoamSummary>, PoamError> {
    require_browser_session(actor)?;
    let (limit, offset) = page_bounds(limit, offset)?;
    let q = q.map(str::trim).filter(|value| !value.is_empty());
    if let Some(q) = q {
        validate_text_length(q, MAX_SEARCH_BYTES, "search_too_long", "search")?;
    }
    let mut tx = pool.begin().await?;
    let context =
        finding_action_context_tx(&mut tx, actor, None, Some(finding_id), Some(observation))
            .await?;
    if !actor_can_access_systems_tx(&mut tx, actor, &[context.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    if context.overall_outcome != "fail" {
        return Err(PoamError::Precondition(
            "finding_not_failed",
            "Only a current Fail finding can search compatible POA&Ms".into(),
            None,
        ));
    }
    tx.commit().await?;
    let mut items = poam::compatible_poams(
        pool,
        context.finding_id,
        context.policy_lineage_id,
        q,
        clock.today(),
        limit,
        offset,
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    Ok(Page {
        items,
        limit,
        offset,
        has_more,
        next_offset: has_more.then_some(offset + limit),
    })
}

/// Returns visible active POA&Ms compatible with one current assessment.
///
/// The assessment must be current, visible, and failing. Results share its
/// policy lineage and exclude POA&Ms already linked to the finding.
///
/// # Errors
///
/// Returns a validation error for invalid bounds, a not-found error for hidden
/// assessments, a precondition error for stale evidence, or a database error.
pub async fn compatible_for_assessment(
    pool: &PgPool,
    actor: &PoamActor,
    assessment_id: Uuid,
    q: Option<&str>,
    limit: Option<i64>,
    offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Page<PoamSummary>, PoamError> {
    require_browser_session(actor)?;
    let (limit, offset) = page_bounds(limit, offset)?;
    let q = q.map(str::trim).filter(|value| !value.is_empty());
    if let Some(q) = q {
        validate_text_length(q, MAX_SEARCH_BYTES, "search_too_long", "search")?;
    }
    let mut tx = pool.begin().await?;
    let context = assessment_context_tx(&mut tx, assessment_id)
        .await?
        .ok_or(PoamError::NotFound)?;
    if !actor_can_access_systems_tx(&mut tx, actor, &[context.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    validate_current_assessment_tx(&mut tx, &context).await?;
    if context.overall_outcome != "fail" {
        return Err(PoamError::Precondition(
            "finding_not_failed",
            "Only a current Fail finding can search compatible POA&Ms".into(),
            None,
        ));
    }
    tx.commit().await?;
    let mut items = poam::compatible_poams(
        pool,
        context.finding_id,
        context.policy_lineage_id,
        q,
        clock.today(),
        limit,
        offset,
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let has_more = items.len() as i64 > limit;
    if has_more {
        items.truncate(limit as usize);
    }
    Ok(Page {
        items,
        limit,
        offset,
        has_more,
        next_offset: has_more.then_some(offset + limit),
    })
}

/// Returns visible POA&M relationships for immutable assignment versions.
///
/// When both pagination arguments are absent, the response uses the bounded
/// compatibility page and reports truncation through `poams_has_more` and
/// `poams_next_offset`. Supplying `history_limit` selects an explicit
/// per-assignment page; `history_offset` is invalid without a limit.
///
/// # Errors
///
/// Returns [`PoamError::Validation`] for invalid IDs or pagination and
/// [`PoamError::Database`] when a persistence operation fails.
pub async fn assignment_relationships(
    pool: &PgPool,
    actor: &PoamActor,
    assignment_version_ids: &[Uuid],
    history_limit: Option<i64>,
    history_offset: Option<i64>,
    clock: &dyn PoamClock,
) -> Result<Vec<AssignmentPoamRelationship>, PoamError> {
    require_browser_session(actor)?;
    if assignment_version_ids.is_empty()
        || assignment_version_ids.len() > MAX_POAM_RELATIONSHIPS as usize
    {
        return Err(PoamError::Validation(
            "invalid_assignment_version_ids",
            "Between 1 and 100 assignment-version IDs are required".into(),
        ));
    }
    let history_page = relationship_page_bounds(history_limit, history_offset)?;
    let visible_ids = poam::visible_assignment_versions(
        pool,
        assignment_version_ids,
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let summaries = poam::assignment_poam_summaries(
        pool,
        &visible_ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        history_page,
    )
    .await?;
    Ok(visible_ids
        .into_iter()
        .map(|assignment_version_id| {
            let mut related = summaries
                .iter()
                .filter(|(related_id, _)| *related_id == assignment_version_id)
                .map(|(_, summary)| summary.clone())
                .collect::<Vec<_>>();
            let poams_has_more =
                history_page.is_some_and(|(history_limit, _)| related.len() as i64 > history_limit);
            if let Some((history_limit, _)) = history_page {
                related.truncate(history_limit as usize);
            }
            AssignmentPoamRelationship {
                assignment_version_id,
                poams: related,
                poams_has_more,
                poams_next_offset: history_page.and_then(|(history_limit, history_offset)| {
                    poams_has_more.then_some(history_offset + history_limit)
                }),
            }
        })
        .collect())
}

/// Creates a pending waiver request for one current failing finding.
///
/// The stored observation snapshot and token bind later decisions to the exact
/// evidence validated during creation.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when the waiver request cannot be created.
pub async fn create_waiver(
    pool: &PgPool,
    actor: &PoamActor,
    request: CreateWaiverRequest,
) -> Result<Value, PoamError> {
    require_mutator(actor)?;
    if request.justification.trim().is_empty() {
        return Err(PoamError::Validation(
            "invalid_justification",
            "Justification is required".into(),
        ));
    }
    validate_text_length(
        request.justification.trim(),
        MAX_NOTE_BYTES,
        "text_too_long",
        "justification",
    )?;
    let mut tx = pool.begin().await?;
    let payload = create_waiver_tx(&mut tx, actor, request, None).await?;
    tx.commit().await?;
    Ok(payload)
}

async fn create_waiver_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    request: CreateWaiverRequest,
    renewal: Option<(Uuid, DateTime<Utc>, NaiveDate)>,
) -> Result<Value, PoamError> {
    require_mutator(actor)?;
    if request.justification.trim().is_empty() {
        return Err(PoamError::Validation(
            "invalid_justification",
            "Justification is required".into(),
        ));
    }
    validate_text_length(
        request.justification.trim(),
        MAX_NOTE_BYTES,
        "text_too_long",
        "justification",
    )?;
    let legacy_finding_id = request
        .assessment_id
        .is_none()
        .then_some(request.finding_id);
    let key = finding_action_key_tx(
        tx,
        actor,
        request.assessment_id,
        legacy_finding_id,
        request.observation.as_ref(),
    )
    .await?;
    lock_assessment_finding_key_tx(tx, key).await?;
    let context = finding_action_context_tx(
        tx,
        actor,
        request.assessment_id,
        legacy_finding_id,
        request.observation.as_ref(),
    )
    .await?;
    if context.finding_id != request.finding_id {
        return Err(PoamError::NotFound);
    }
    if !actor_can_access_systems_tx(tx, actor, &[context.system_id]).await? {
        return Err(PoamError::NotFound);
    }
    if context.overall_outcome != "fail" {
        return Err(PoamError::Precondition(
            "finding_not_failed",
            "A waiver can only be requested for a current Fail finding".into(),
            None,
        ));
    }
    let (policy_version_id, observation_snapshot, observation_token) = if let Some(assessment_id) =
        request.assessment_id
    {
        let observation_snapshot = observation_snapshot_tx(tx, assessment_id)
            .await?
            .ok_or(PoamError::NotFound)?;
        let observation_token = semantic_digest(&observation_snapshot);
        (
            context.policy_version_id,
            observation_snapshot,
            observation_token,
        )
    } else {
        let items = current_verification_items_tx(
            tx,
            &[(
                context.finding_id,
                context.system_id,
                context.policy_lineage_id,
            )],
            Utc::now(),
        )
        .await?;
        let item = items.into_iter().next().ok_or(PoamError::NotFound)?;
        if item.observed_outcome.as_deref() != Some("fail")
            || item.assessment_id.is_some()
            || item.policy_version_id != Some(context.policy_version_id)
        {
            return Err(PoamError::Precondition(
                "finding_not_failed",
                "A waiver can only be requested for an exact current legacy Fail finding".into(),
                None,
            ));
        }
        (
            context.policy_version_id,
            item.observation_snapshot.ok_or_else(|| {
                PoamError::Precondition(
                    "stale_finding",
                    "Legacy finding evidence is incomplete".into(),
                    None,
                )
            })?,
            item.observation_token.ok_or_else(|| {
                PoamError::Precondition(
                    "stale_finding",
                    "Legacy finding evidence is incomplete".into(),
                    None,
                )
            })?,
        )
    };
    let waiver_id:Uuid=sqlx::query_scalar("INSERT INTO finding_waivers(finding_id,justification,policy_version_id,assessment_id,observation_token,observation_snapshot,created_by,predecessor_id,predecessor_updated_at,review_due_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING id")
      .bind(request.finding_id).bind(request.justification.trim()).bind(policy_version_id).bind(request.assessment_id).bind(&observation_token).bind(&observation_snapshot).bind(actor.user_id)
      .bind(renewal.map(|value| value.0)).bind(renewal.map(|value| value.1)).bind(renewal.map(|value| value.2)).fetch_one(&mut **tx).await?;
    let payload = json!({"waiver_id":waiver_id,"finding_id":request.finding_id,"assessment_id":request.assessment_id,"status":"pending"});
    sqlx::query("INSERT INTO finding_waiver_events(waiver_id,actor_user_id,to_status,payload) VALUES($1,$2,'pending',$3)")
      .bind(waiver_id).bind(actor.user_id).bind(&payload).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata) VALUES($1,$2,'finding_waiver_created',$3,$4,$5)")
      .bind(actor.user_id).bind(&actor.identifier).bind(format!("finding:{}",request.finding_id)).bind(actor.request_origin.as_deref()).bind(&payload).execute(&mut **tx).await?;
    Ok(payload)
}

/// Lists waiver records for an administrator.
///
/// # Errors
///
/// Returns [`PoamError::Forbidden`] for non-admin actors. It returns a
/// validation error for invalid filters or a database error on load failure.
pub async fn list_waivers(
    pool: &PgPool,
    actor: &PoamActor,
    query: &WaiverListQuery,
) -> Result<Page<WaiverView>, PoamError> {
    require_browser_session(actor)?;
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    if query.status.as_deref().is_some_and(|status| {
        !matches!(
            status,
            "pending" | "accepted" | "rejected" | "expired" | "revoked"
        )
    }) {
        return Err(PoamError::Validation(
            "invalid_waiver_status",
            "Unknown waiver status".into(),
        ));
    }
    page_bounds(query.limit, query.offset)?;
    Ok(poam::list_waivers(pool, query).await?)
}

/// Returns one waiver record to an administrator.
///
/// # Errors
///
/// Returns [`PoamError::Forbidden`] for non-admin actors,
/// [`PoamError::NotFound`] for an absent waiver, or a database error.
pub async fn waiver(pool: &PgPool, actor: &PoamActor, id: Uuid) -> Result<WaiverView, PoamError> {
    require_browser_session(actor)?;
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    poam::waiver(pool, id).await?.ok_or(PoamError::NotFound)
}

/// Applies an administrator decision to a waiver.
///
/// The transition is validated against the waiver lifecycle and current
/// evidence while holding the finding lock.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when the decision cannot be applied.
pub async fn decide_waiver(
    pool: &PgPool,
    actor: &PoamActor,
    waiver_id: Uuid,
    request: WaiverDecisionRequest,
    clock: &dyn PoamClock,
) -> Result<Value, PoamError> {
    require_browser_session(actor)?;
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    if request.status != WaiverDecision::Accepted && request.expires_at.is_some() {
        return Err(PoamError::Validation(
            "invalid_expiry",
            "expires_at is only valid when accepting a waiver".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    let payload = decide_waiver_tx(&mut tx, actor, waiver_id, request, clock).await?;
    tx.commit().await?;
    Ok(payload)
}

async fn decide_waiver_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: &PoamActor,
    waiver_id: Uuid,
    request: WaiverDecisionRequest,
    clock: &dyn PoamClock,
) -> Result<Value, PoamError> {
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    let decision = request.status.as_str();
    if decision != "accepted" && request.expires_at.is_some() {
        return Err(PoamError::Validation(
            "invalid_expiry",
            "expires_at is only valid when accepting a waiver".into(),
        ));
    }
    let key=sqlx::query_as::<_,(Uuid,Uuid)>("SELECT f.system_id,f.policy_lineage_id FROM finding_waivers w JOIN poam_findings f ON f.id=w.finding_id WHERE w.id=$1")
      .bind(waiver_id).fetch_optional(&mut **tx).await?.ok_or(PoamError::NotFound)?;
    lock_assessment_finding_key_tx(tx, key).await?;
    let row=sqlx::query_as::<_,(Uuid,String,Uuid,Option<Uuid>,Uuid,String,Value)>("SELECT w.finding_id,w.status,f.system_id,w.assessment_id,w.policy_version_id,w.observation_token,w.observation_snapshot FROM finding_waivers w JOIN poam_findings f ON f.id=w.finding_id WHERE w.id=$1 FOR UPDATE OF w")
      .bind(waiver_id).fetch_optional(&mut **tx).await?.ok_or(PoamError::NotFound)?;
    if !actor_can_access_systems_tx(tx, actor, &[row.2]).await? {
        return Err(PoamError::NotFound);
    }
    let allowed = matches!(
        (row.1.as_str(), decision),
        ("pending", "accepted" | "rejected") | ("accepted", "revoked" | "expired")
    );
    if !allowed {
        return Err(PoamError::Conflict(
            "invalid_waiver_transition",
            format!("Cannot transition waiver from {} to {}", row.1, decision),
        ));
    }
    if decision == "accepted" && request.expires_at.is_some_and(|at| at <= clock.now()) {
        return Err(PoamError::Validation(
            "invalid_expiry",
            "Accepted waiver expiry must be in the future".into(),
        ));
    }
    if decision == "accepted" {
        if let Some(assessment_id) = row.3 {
            let context = assessment_context_tx(tx, assessment_id)
                .await?
                .ok_or(PoamError::NotFound)?;
            if context.finding_id != row.0 || context.overall_outcome != "fail" {
                return Err(PoamError::Precondition(
                    "waiver_wrong_context",
                    "Only the exact current Fail finding context can be accepted".into(),
                    None,
                ));
            }
            validate_current_assessment_tx(tx, &context).await?;
            if observation_snapshot_tx(tx, assessment_id)
                .await?
                .map(|snapshot| semantic_digest(&snapshot))
                .as_deref()
                != Some(row.5.as_str())
            {
                return Err(PoamError::Precondition(
                    "waiver_observation_changed",
                    "The exact Fail observation changed after waiver submission".into(),
                    None,
                ));
            }
        } else {
            let finding = sqlx::query_as::<_, (Uuid, Uuid)>(
                "SELECT system_id,policy_lineage_id FROM poam_findings WHERE id=$1",
            )
            .bind(row.0)
            .fetch_one(&mut **tx)
            .await?;
            let item =
                current_verification_items_tx(tx, &[(row.0, finding.0, finding.1)], clock.now())
                    .await?
                    .into_iter()
                    .next()
                    .ok_or(PoamError::NotFound)?;
            if item.assessment_id.is_some()
                || item.observed_outcome.as_deref() != Some("fail")
                || item.policy_version_id != Some(row.4)
                || item.observation_token.as_deref() != Some(row.5.as_str())
                || item.observation_snapshot.as_ref() != Some(&row.6)
            {
                return Err(PoamError::Precondition(
                    "waiver_observation_changed",
                    "The exact legacy Fail observation changed after waiver submission".into(),
                    None,
                ));
            }
        }
        let expired_ids=sqlx::query_scalar::<_,Uuid>("UPDATE finding_waivers SET status='expired',updated_at=$2 WHERE finding_id=$1 AND status='accepted' AND expires_at<=$2 RETURNING id")
             .bind(row.0).bind(clock.now()).fetch_all(&mut **tx).await?;
        for expired_id in expired_ids {
            let expired_payload = json!({"waiver_id":expired_id,"finding_id":row.0,"from":"accepted","to":"expired","reason":"elapsed"});
            sqlx::query("INSERT INTO finding_waiver_events(waiver_id,actor_user_id,from_status,to_status,payload) VALUES($1,$2,'accepted','expired',$3)")
                 .bind(expired_id).bind(actor.user_id).bind(&expired_payload).execute(&mut **tx).await?;
            sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata) VALUES($1,$2,'finding_waiver_status_changed',$3,$4,$5)")
                 .bind(actor.user_id).bind(&actor.identifier).bind(format!("finding:{}",row.0)).bind(actor.request_origin.as_deref()).bind(&expired_payload).execute(&mut **tx).await?;
        }
    }
    if let Err(error) = sqlx::query(r#"UPDATE finding_waivers SET status=$2,accepted_by=CASE WHEN $2='accepted' THEN $3 ELSE accepted_by END,
      accepted_at=CASE WHEN $2='accepted' THEN $4 ELSE accepted_at END,expires_at=CASE WHEN $2='accepted' THEN $5 ELSE expires_at END,updated_at=$4 WHERE id=$1"#)
      .bind(waiver_id).bind(decision).bind(actor.user_id).bind(clock.now()).bind(request.expires_at).execute(&mut **tx).await {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    let payload = json!({"waiver_id":waiver_id,"finding_id":row.0,"from":row.1,"to":decision,"expires_at":request.expires_at});
    sqlx::query("INSERT INTO finding_waiver_events(waiver_id,actor_user_id,from_status,to_status,payload) VALUES($1,$2,$3,$4,$5)")
      .bind(waiver_id).bind(actor.user_id).bind(&row.1).bind(decision).bind(&payload).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata) VALUES($1,$2,'finding_waiver_status_changed',$3,$4,$5)")
      .bind(actor.user_id).bind(&actor.identifier).bind(format!("finding:{}",row.0)).bind(actor.request_origin.as_deref()).bind(&payload).execute(&mut **tx).await?;
    Ok(payload)
}

/// Reports the one committed policy waiver replacement, including on retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiverConversion {
    /// Identifies the selected acceptance that was replaced.
    pub waiver_id: Uuid,
    /// Identifies the policy-family remediation plan.
    pub poam_id: Uuid,
    /// Indicates whether the plan existed before conversion.
    pub poam_reused: bool,
}

/// Converts one exact policy waiver revision into policy-family remediation.
///
/// The selected waiver alone is revoked when active. An already expired waiver
/// stays expired in history. Both forms require the same exact Current Fail
/// version and observation. A retry with the same source revision and request
/// returns the durable replacement even if the plan changes later.
/// No assessment, technical outcome, or host override is modified.
///
/// # Errors
///
/// Returns forbidden if the actor loses Admin or operator authority, not-found
/// for an inaccessible finding, conflict for a stale version or incompatible
/// plan, and precondition for superseded Fail evidence. Database errors roll
/// back the entire conversion transaction.
pub async fn convert_waiver_to_poam(
    pool: &PgPool,
    actor: &PoamActor,
    waiver_id: Uuid,
    expected_updated_at: DateTime<Utc>,
    mut request: CreatePoamRequest,
    reuse_poam_id: Option<Uuid>,
    clock: &dyn PoamClock,
) -> Result<WaiverConversion, PoamError> {
    require_browser_session(actor)?;
    if !actor.is_admin || !actor.can_mutate {
        return Err(PoamError::Forbidden);
    }
    if request.assessment_id.is_some()
        || request.finding_id.is_some()
        || request.observation.is_some()
    {
        return Err(PoamError::Validation(
            "invalid_finding_observation",
            "Conversion resolves the source finding and observation on the server".into(),
        ));
    }
    let digest = semantic_digest(&json!({"metadata":request,"reuse_poam_id":reuse_poam_id}));
    let mut tx = pool.begin().await?;
    let key = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT f.system_id,f.policy_lineage_id FROM finding_waivers w JOIN poam_findings f ON f.id=w.finding_id WHERE w.id=$1",
    )
    .bind(waiver_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    // CONCURRENCY: Assessment writers, waiver decisions, and POA&M link writers
    // all serialize on this key before acquiring waiver or plan row locks.
    lock_assessment_finding_key_tx(&mut tx, key).await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    if !actor.is_admin || !actor.can_mutate {
        return Err(PoamError::Forbidden);
    }
    if !actor_can_access_systems_tx(&mut tx, &actor, &[key.0]).await? {
        return Err(PoamError::NotFound);
    }
    let source = sqlx::query_as::<_, (Uuid, String, Uuid, Option<Uuid>, String, Value, DateTime<Utc>)>(
        "SELECT finding_id,status,policy_version_id,assessment_id,observation_token,observation_snapshot,updated_at FROM finding_waivers WHERE id=$1 FOR UPDATE",
    )
    .bind(waiver_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    let replacement = sqlx::query_as::<_, (Uuid, DateTime<Utc>, String, bool)>(
        "SELECT poam_id,source_updated_at,request_digest,reused FROM finding_waiver_poam_replacements WHERE waiver_id=$1",
    )
    .bind(waiver_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((poam_id, version, saved_digest, reused)) = replacement {
        if version != expected_updated_at || saved_digest != digest {
            return Err(PoamError::Conflict(
                "waiver_source_changed",
                "Conversion request differs from the committed replacement".into(),
            ));
        }
        // CONCURRENCY: This row records the committed command, not the
        // current mutable plan. A retry never creates another plan because
        // a later plan edit, unlink, or closure changed its presentation.
        tx.commit().await?;
        return Ok(WaiverConversion {
            waiver_id,
            poam_id,
            poam_reused: reused,
        });
    }
    if source.6 != expected_updated_at || !matches!(source.1.as_str(), "accepted" | "expired") {
        return Err(PoamError::Conflict(
            "waiver_source_changed",
            "The accepted waiver version changed; refresh and retry".into(),
        ));
    }
    let observation = if source.3.is_none() {
        let (kind, source_id) = match source.5.get("source").and_then(Value::as_str) {
            Some("nix_policy_result") => (
                FindingObservationSource::NixPolicyResult,
                source
                    .5
                    .get("derivation_id")
                    .and_then(Value::as_i64)
                    .map(|v| v.to_string()),
            ),
            Some("cve_scan") => (
                FindingObservationSource::CveScan,
                source
                    .5
                    .get("scan_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
            _ => {
                return Err(PoamError::Precondition(
                    "waiver_observation_changed",
                    "Source observation is unavailable".into(),
                    None,
                ));
            }
        };
        Some(FindingObservationReference {
            source: kind,
            source_id: source_id.ok_or_else(|| {
                PoamError::Precondition(
                    "waiver_observation_changed",
                    "Source observation is incomplete".into(),
                    None,
                )
            })?,
            policy_version_id: source.2,
            token: source.4.clone(),
        })
    } else {
        None
    };
    let context = finding_action_context_tx(
        &mut tx,
        &actor,
        source.3,
        observation.as_ref().map(|_| source.0),
        observation.as_ref(),
    )
    .await?;
    if context.finding_id != source.0
        || context.policy_version_id != source.2
        || context.overall_outcome != "fail"
    {
        return Err(PoamError::Precondition(
            "waiver_observation_changed",
            "The source is not the exact Current Fail".into(),
            None,
        ));
    }
    let exact = if let Some(assessment_id) = source.3 {
        observation_snapshot_tx(&mut tx, assessment_id)
            .await?
            .as_ref()
            == Some(&source.5)
    } else {
        let item = current_verification_items_tx(&mut tx, &[(source.0, key.0, key.1)], clock.now())
            .await?
            .into_iter()
            .next()
            .ok_or(PoamError::NotFound)?;
        item.assessment_id.is_none() && item.observation_snapshot.as_ref() == Some(&source.5)
    };
    if !exact || semantic_digest(&source.5) != source.4 {
        return Err(PoamError::Precondition(
            "waiver_observation_changed",
            "The source observation changed".into(),
            None,
        ));
    }
    request.assessment_id = source.3;
    request.finding_id = observation.as_ref().map(|_| source.0);
    request.observation = observation;
    let (mut tx, poam_id, poam_reused) = if let Some(id) = reuse_poam_id {
        // A reuse never silently edits ownership, plan metadata, or evidence.
        let existing = sqlx::query_as::<_, (String, String, String, Option<String>, Option<Uuid>, Option<String>, Option<NaiveDate>, String, String)>(
            "SELECT title,plan,owner,owner_kind,owner_user_id,owner_group_name,target_date,risk,status FROM poams WHERE id=$1 FOR UPDATE",
        ).bind(id).fetch_optional(&mut *tx).await?.ok_or(PoamError::NotFound)?;
        require_poam_contexts_tx(&mut tx, &actor, id).await?;
        let assignee = match request.assignee.as_ref() {
            Some(value) => Some(resolve_assignee_tx(&mut tx, value).await?),
            None => None,
        };
        let owner = assignee
            .as_ref()
            .map_or_else(|| request.owner.trim(), |v| v.owner.as_str());
        if existing.0 != request.title.trim()
            || existing.1 != request.plan.trim()
            || existing.2 != owner
            || existing.3.as_deref() != assignee.as_ref().and_then(|v| v.kind)
            || existing.4 != assignee.as_ref().and_then(|v| v.user_id)
            || existing.5.as_deref() != assignee.as_ref().and_then(|v| v.group_name.as_deref())
            || existing.6 != request.target_date
            || existing.7 != request.risk.as_str()
            || existing.8 == "completed"
        {
            return Err(PoamError::Conflict(
                "incompatible_poam",
                "The selected plan metadata or lifecycle is incompatible".into(),
            ));
        }
        let compatible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM poam_finding_links l JOIN poam_findings f ON f.id=l.finding_id WHERE l.poam_id=$1 AND l.retired_at IS NULL AND f.policy_lineage_id=$2) AND NOT EXISTS(SELECT 1 FROM poam_cve_finding_links WHERE poam_id=$1 AND retired_at IS NULL)",
        ).bind(id).bind(key.1).fetch_one(&mut *tx).await?;
        let linked: Option<Uuid> = sqlx::query_scalar(
            "SELECT poam_id FROM poam_finding_links WHERE finding_id=$1 AND retired_at IS NULL",
        )
        .bind(source.0)
        .fetch_optional(&mut *tx)
        .await?;
        if !compatible || linked.is_some_and(|value| value != id) {
            return Err(PoamError::Conflict(
                "incompatible_poam",
                "The finding is managed by an incompatible plan".into(),
            ));
        }
        validate_assignment_refs_tx(&mut tx, &actor, &request.assignment_version_ids).await?;
        validate_assignment_compatibility_tx(&mut tx, &request.assignment_version_ids, &[key])
            .await?;
        let refs: Vec<Uuid> = sqlx::query_scalar("SELECT assignment_version_id FROM poam_assignment_references WHERE poam_id=$1 ORDER BY assignment_version_id")
            .bind(id).fetch_all(&mut *tx).await?;
        let mut requested = request.assignment_version_ids.clone();
        requested.sort_unstable();
        requested.dedup();
        let milestones: Vec<(i32, String)> = sqlx::query_as(
            "SELECT ordinal,title FROM poam_milestones WHERE poam_id=$1 ORDER BY ordinal",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let standard = [
            "Update NixOS module",
            "Deploy to staging",
            "Validate new configuration",
            "Deploy to production",
            "Verify compliance evaluation passes",
        ];
        let same_milestones = if request.default_milestones {
            milestones.len() == standard.len()
                && milestones
                    .iter()
                    .enumerate()
                    .all(|(index, row)| row.0 == index as i32 && row.1 == standard[index])
        } else {
            milestones.is_empty()
        };
        if refs != requested || !same_milestones {
            return Err(PoamError::Conflict(
                "incompatible_poam",
                "Plan assignment or milestone scope differs".into(),
            ));
        }
        if linked.is_none() {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM poam_finding_links WHERE poam_id=$1 AND retired_at IS NULL",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if count >= MAX_POAM_RELATIONSHIPS {
                return Err(PoamError::Conflict(
                    "incompatible_poam",
                    "The selected plan has no finding capacity".into(),
                ));
            }
            sqlx::query(
                "INSERT INTO poam_finding_links(poam_id,finding_id,linked_by) VALUES($1,$2,$3)",
            )
            .bind(id)
            .bind(source.0)
            .bind(actor.user_id)
            .execute(&mut *tx)
            .await?;
            bump_and_audit(&mut tx, &actor, id, "finding_linked", json!({"finding_id":source.0,"assessment_id":source.3,"observation":request.observation,"conversion_waiver_id":waiver_id})).await?;
        }
        (tx, id, true)
    } else {
        let (tx, id) = create_policy_poam_tx(tx, &actor, request, clock).await?;
        (tx, id, false)
    };
    if source.1 == "accepted" {
        decide_waiver_tx(
            &mut tx,
            &actor,
            waiver_id,
            WaiverDecisionRequest {
                status: WaiverDecision::Revoked,
                expires_at: None,
            },
            clock,
        )
        .await?;
    }
    let now = clock.now();
    let event = json!({"source":"policy_waiver","waiver_id":waiver_id,"source_updated_at":expected_updated_at,
        "poam_id":poam_id,"finding_id":source.0,"poam_reused":poam_reused,
        "policy_version_id":source.2,"observation_token":source.4,
        "from":source.1,"to":if source.1 == "accepted" { "revoked" } else { "expired" },
        "reason":"converted_to_poam"});
    sqlx::query("INSERT INTO finding_waiver_poam_replacements(waiver_id,source_updated_at,poam_id,finding_id,converted_by,converted_at,request_digest,reused) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(waiver_id).bind(expected_updated_at).bind(poam_id).bind(source.0)
        .bind(actor.user_id).bind(now).bind(&digest).bind(poam_reused).execute(&mut *tx).await?;
    // This is a conversion event, not a second lifecycle transition. The
    // decision service already recorded accepted -> revoked in this tx.
    sqlx::query("INSERT INTO finding_waiver_events(waiver_id,actor_user_id,from_status,to_status,payload) VALUES($1,$2,NULL,$3,$4)")
        .bind(waiver_id).bind(actor.user_id)
        .bind(if source.1 == "accepted" { "revoked" } else { "expired" })
        .bind(&event).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata) VALUES($1,$2,'finding_waiver_converted',$3,$4,$5)")
        .bind(actor.user_id).bind(&actor.identifier).bind(format!("finding:{}",source.0))
        .bind(actor.request_origin.as_deref()).bind(&event).execute(&mut *tx).await?;
    bump_and_audit(&mut tx, &actor, poam_id, "waiver_converted", event).await?;
    tx.commit().await?;
    Ok(WaiverConversion {
        waiver_id,
        poam_id,
        poam_reused,
    })
}

/// Identifies the successor approval and its independent review deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiverRenewal {
    /// Identifies the original approved waiver.
    pub predecessor_id: Uuid,
    /// Identifies the newly approved waiver, including on exact retry.
    pub successor_id: Uuid,
    /// Dates the next review without changing authorization expiration.
    pub review_due_at: NaiveDate,
}

/// Renews an approved policy waiver through a linked, newly approved request.
///
/// The source's approval and expiration remain immutable. A waiver whose
/// authorization has already elapsed is not renewable, even if its status has
/// not yet been changed to `expired`. A retry with the same source revision
/// returns the active successor without writing another approval.
///
/// # Errors
///
/// Returns forbidden for a non-admin, conflict for stale or terminal sources,
/// precondition for elapsed authorization or changed Fail evidence, and a
/// database error if the linked successor cannot be persisted atomically.
pub async fn renew_waiver(
    pool: &PgPool,
    actor: &PoamActor,
    source_id: Uuid,
    expected_updated_at: DateTime<Utc>,
    clock: &dyn PoamClock,
) -> Result<WaiverRenewal, PoamError> {
    require_browser_session(actor)?;
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    let mut tx = pool.begin().await?;
    let key = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT f.system_id,f.policy_lineage_id FROM finding_waivers w JOIN poam_findings f ON f.id=w.finding_id WHERE w.id=$1",
    )
    .bind(source_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    // CONCURRENCY: Serialize source decisions and successor creation on the
    // finding key before locking the source row or reading the actor's roles.
    lock_assessment_finding_key_tx(&mut tx, key).await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    if !actor.is_admin {
        return Err(PoamError::Forbidden);
    }
    let source = sqlx::query_as::<_, (Uuid, String, String, Uuid, Option<Uuid>, Uuid, String, Value, DateTime<Utc>, Option<DateTime<Utc>>)>(
        "SELECT finding_id,status,justification,policy_version_id,assessment_id,created_by,observation_token,observation_snapshot,updated_at,expires_at FROM finding_waivers WHERE id=$1 FOR UPDATE",
    )
    .bind(source_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    let previous_review_due_at: Option<NaiveDate> =
        sqlx::query_scalar("SELECT review_due_at FROM finding_waivers WHERE id=$1")
            .bind(source_id)
            .fetch_one(&mut *tx)
            .await?;
    let successor = sqlx::query_as::<_, (Uuid, String, NaiveDate)>(
        "SELECT id,status,review_due_at FROM finding_waivers WHERE predecessor_id=$1 AND predecessor_updated_at=$2 FOR UPDATE",
    )
    .bind(source_id)
    .bind(expected_updated_at)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((successor_id, status, review_due_at)) = successor {
        if source.1 == "revoked" && status == "accepted" {
            tx.commit().await?;
            return Ok(WaiverRenewal {
                predecessor_id: source_id,
                successor_id,
                review_due_at,
            });
        }
    }
    if source.8 != expected_updated_at || source.1 != "accepted" {
        return Err(PoamError::Conflict(
            "waiver_source_changed",
            "The approved waiver version changed; refresh and retry".into(),
        ));
    }
    if source.9.is_some_and(|expiry| expiry <= clock.now()) {
        return Err(PoamError::Precondition(
            "waiver_authorization_elapsed",
            "The waiver authorization expired before renewal".into(),
            None,
        ));
    }
    let observation = if source.4.is_some() {
        None
    } else {
        let source_type = source.7.get("source").and_then(Value::as_str);
        let (kind, source_id) = match source_type {
            Some("nix_policy_result") => (
                FindingObservationSource::NixPolicyResult,
                source
                    .7
                    .get("derivation_id")
                    .and_then(Value::as_i64)
                    .map(|id| id.to_string()),
            ),
            Some("cve_scan") => (
                FindingObservationSource::CveScan,
                source
                    .7
                    .get("scan_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
            _ => {
                return Err(PoamError::Precondition(
                    "waiver_observation_changed",
                    "The original observation cannot be resolved".into(),
                    None,
                ));
            }
        };
        Some(FindingObservationReference {
            source: kind,
            source_id: source_id.ok_or_else(|| {
                PoamError::Precondition(
                    "waiver_observation_changed",
                    "The original observation is incomplete".into(),
                    None,
                )
            })?,
            policy_version_id: source.3,
            token: source.6.clone(),
        })
    };
    let now = clock.now();
    let review_due_at = now.date_naive() + Duration::days(90);
    decide_waiver_tx(
        &mut tx,
        &actor,
        source_id,
        WaiverDecisionRequest {
            status: WaiverDecision::Revoked,
            expires_at: None,
        },
        clock,
    )
    .await?;
    let pending = create_waiver_tx(
        &mut tx,
        &actor,
        CreateWaiverRequest {
            finding_id: source.0,
            assessment_id: source.4,
            observation,
            justification: source.2,
        },
        Some((source_id, expected_updated_at, review_due_at)),
    )
    .await?;
    let successor_id = pending["waiver_id"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| PoamError::Database(anyhow::anyhow!("waiver creation returned no UUID")))?;
    // INVARIANT: A new current Fail must resolve to the same version and
    // observation. A different observation cannot inherit old authorization.
    let same_evidence: bool = sqlx::query_scalar(
        "SELECT policy_version_id=$2 AND assessment_id IS NOT DISTINCT FROM $3 AND observation_token=$4 AND observation_snapshot=$5 FROM finding_waivers WHERE id=$1",
    )
    .bind(successor_id).bind(source.3).bind(source.4).bind(&source.6).bind(&source.7)
    .fetch_one(&mut *tx).await?;
    if !same_evidence {
        return Err(PoamError::Precondition(
            "waiver_observation_changed",
            "The exact Fail observation changed after the original approval".into(),
            None,
        ));
    }
    decide_waiver_tx(
        &mut tx,
        &actor,
        successor_id,
        WaiverDecisionRequest {
            status: WaiverDecision::Accepted,
            expires_at: source.9,
        },
        clock,
    )
    .await?;
    sqlx::query("INSERT INTO admin_audit_events(actor_user_id,actor_identifier,action,target,request_origin,metadata,created_at) VALUES($1,$2,'finding_waiver_renewed',$3,$4,$5,$6)")
        .bind(actor.user_id).bind(&actor.identifier).bind(format!("finding:{}", source.0))
        .bind(actor.request_origin.as_deref())
        .bind(json!({"predecessor_id":source_id,"predecessor_updated_at":expected_updated_at,
            "successor_id":successor_id,"reviewed_at":now,
            "previous_review_due_at":previous_review_due_at,"review_due_at":review_due_at,
            "authorization_expires_at":source.9,"finding_id":source.0,
            "policy_version_id":source.3,"observation_token":source.6}))
        .bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(WaiverRenewal {
        predecessor_id: source_id,
        successor_id,
        review_due_at,
    })
}

#[derive(Debug)]
struct VerificationItem {
    finding_id: Uuid,
    system_id: Uuid,
    policy_lineage_id: Uuid,
    result: String,
    policy_version_id: Option<Uuid>,
    assessment_id: Option<Uuid>,
    derivation_id: Option<i32>,
    target_store_path: Option<String>,
    effective_set_digest: Option<String>,
    effective_config_digest: Option<String>,
    effective_config: Option<Value>,
    observed_outcome: Option<String>,
    observation_token: Option<String>,
    observation_snapshot: Option<Value>,
    assessment_updated_at: Option<DateTime<Utc>>,
    bundle_ids: Vec<Uuid>,
    bundle_version_ids: Vec<Uuid>,
    requirement_version_ids: Vec<Uuid>,
    waiver_id: Option<Uuid>,
    detail: String,
}

#[derive(Debug, Clone)]
struct CveVerificationItem {
    cve_finding_id: Uuid,
    system_id: Uuid,
    canonical_cve_id: String,
    canonical_package_name: String,
    baseline: Option<CveLinkBaseline>,
    result: String,
    scan_id: Option<Uuid>,
    scan_derivation_id: Option<i32>,
    scan_completed_at: Option<DateTime<Utc>>,
    generation_snapshot_id: Option<Uuid>,
    generation: Option<i32>,
    target_store_path: Option<String>,
    occurrence_present: bool,
    occurrence_derivation_path: Option<String>,
    observed_package_version: Option<String>,
    detail: String,
}

async fn current_cve_verification_items_tx(
    tx: &mut Transaction<'_, Postgres>,
    findings: &[CveFindingKey],
    poam_id: Option<Uuid>,
) -> Result<Vec<CveVerificationItem>, PoamError> {
    let mut items = Vec::with_capacity(findings.len());
    for finding in findings {
        let baseline = if let Some(poam_id) = poam_id {
            let resolved = sqlx::query_as::<
                _,
                (
                    Uuid,
                    i32,
                    DateTime<Utc>,
                    Option<Uuid>,
                    i32,
                    String,
                    String,
                    String,
                ),
            >(
                r#"SELECT baseline_scan_id,baseline_scan_derivation_id,
                          baseline_scan_completed_at,baseline_generation_snapshot_id,
                          baseline_generation,baseline_target_store_path,
                          baseline_occurrence_derivation_path,
                          baseline_observed_package_version
                   FROM poam_cve_finding_links
                   WHERE poam_id=$1 AND cve_finding_id=$2 AND retired_at IS NULL"#,
            )
            .bind(poam_id)
            .bind(finding.id)
            .fetch_optional(&mut **tx)
            .await?
            .map(|row| CveLinkBaseline {
                system_id: finding.system_id,
                scan_id: row.0,
                scan_derivation_id: row.1,
                scan_completed_at: row.2,
                generation_snapshot_id: row.3,
                generation: row.4,
                target_store_path: row.5,
                occurrence_derivation_path: row.6,
                observed_package_version: row.7,
            });
            if resolved.is_none() {
                return Err(PoamError::Conflict(
                    "concurrent_finding_change",
                    "The active exact-CVE link changed during verification".into(),
                ));
            }
            resolved
        } else {
            None
        };
        let deployed: Option<(i32, String, Option<Uuid>, i32, Uuid, DateTime<Utc>)> =
            sqlx::query_as(
                r#"SELECT derivation_id,store_path,generation_snapshot_id,generation,
                      scan_id,scan_completed_at
               FROM view_current_cve_authority WHERE system_id=$1"#,
            )
            .bind(finding.system_id)
            .fetch_optional(&mut **tx)
            .await?;
        let Some((
            derivation_id,
            target_store_path,
            generation_snapshot_id,
            generation,
            scan_id,
            scan_completed_at,
        )) = deployed
        else {
            items.push(CveVerificationItem {
                cve_finding_id: finding.id,
                system_id: finding.system_id,
                canonical_cve_id: finding.canonical_cve_id.clone(),
                canonical_package_name: finding.canonical_package_name.clone(),
                baseline,
                result: "missing".into(),
                scan_id: None,
                scan_derivation_id: None,
                scan_completed_at: None,
                generation_snapshot_id: None,
                generation: None,
                target_store_path: None,
                occurrence_present: false,
                occurrence_derivation_path: None,
                observed_package_version: None,
                detail: "No exact deployed derivation can be resolved".into(),
            });
            continue;
        };
        // INVARIANT: Evaluate the newest exact Current scan before the timing
        // gate. An older clean scan must never replace a newer affected scan.
        if baseline
            .as_ref()
            .is_some_and(|linked| scan_completed_at <= linked.scan_completed_at)
        {
            items.push(CveVerificationItem {
                cve_finding_id: finding.id,
                system_id: finding.system_id,
                canonical_cve_id: finding.canonical_cve_id.clone(),
                canonical_package_name: finding.canonical_package_name.clone(),
                baseline,
                result: "missing".into(),
                scan_id: None,
                scan_derivation_id: None,
                scan_completed_at: None,
                generation_snapshot_id: None,
                generation: None,
                target_store_path: None,
                occurrence_present: false,
                occurrence_derivation_path: None,
                observed_package_version: None,
                detail: if poam_id.is_some() {
                    "No completed schema-1 scan is strictly newer than the immutable link baseline"
                        .into()
                } else {
                    "No completed schema-1 scan exists for the exact deployed derivation".into()
                },
            });
            continue;
        };
        // INVARIANT: One current CVE/package can have several package paths.
        // A whitelisted path must not mask an unwhitelisted affected path.
        let occurrence: Option<(String, String, bool)> = sqlx::query_as(
            r#"SELECT observed_derivation_path,observed_package_version,is_whitelisted
               FROM cve_scan_vulnerability_observations
               WHERE scan_id=$1 AND canonical_cve_id=$2
                  AND canonical_package_name=$3
                ORDER BY is_whitelisted,observed_derivation_path COLLATE "C"
                LIMIT 1"#,
        )
        .bind(scan_id)
        .bind(&finding.canonical_cve_id)
        .bind(&finding.canonical_package_name)
        .fetch_optional(&mut **tx)
        .await?;
        let justified: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM system_cve_justifications
               WHERE cve_id=$1 AND (system_id IS NULL OR system_id=$2))"#,
        )
        .bind(&finding.canonical_cve_id)
        .bind(finding.system_id)
        .fetch_one(&mut **tx)
        .await?;
        let (result, detail) = match (&occurrence, justified) {
            (None, _) => (
                "pass",
                "Exact occurrence is absent from current sealed evidence",
            ),
            (Some((_, _, true)), _) => (
                "whitelisted",
                "Exact occurrence remains present but is scanner-whitelisted",
            ),
            (Some(_), true) => (
                "justified",
                "Exact occurrence remains present with an applicable justification",
            ),
            (Some(_), false) => ("fail", "Exact unwhitelisted occurrence remains present"),
        };
        items.push(CveVerificationItem {
            cve_finding_id: finding.id,
            system_id: finding.system_id,
            canonical_cve_id: finding.canonical_cve_id.clone(),
            canonical_package_name: finding.canonical_package_name.clone(),
            baseline,
            result: result.into(),
            scan_id: Some(scan_id),
            scan_derivation_id: Some(derivation_id),
            scan_completed_at: Some(scan_completed_at),
            generation_snapshot_id,
            generation: Some(generation),
            target_store_path: Some(target_store_path),
            occurrence_present: occurrence.is_some(),
            occurrence_derivation_path: occurrence.as_ref().map(|row| row.0.clone()),
            observed_package_version: occurrence.as_ref().map(|row| row.1.clone()),
            detail: detail.into(),
        });
    }
    Ok(items)
}

async fn insert_cve_verification_items(
    tx: &mut Transaction<'_, Postgres>,
    attempt_id: Uuid,
    items: &[CveVerificationItem],
    now: DateTime<Utc>,
) -> Result<(), PoamError> {
    // PERFORMANCE: Each row binds 25 fields. Limit a statement to 100 rows,
    // well below PostgreSQL's 65,535-parameter ceiling. The caller seals the
    // attempt only after every page succeeds in this same transaction.
    for page in items.chunks(RECONCILIATION_SUBJECT_LIMIT) {
        let mut builder = sqlx::QueryBuilder::<Postgres>::new(
            "INSERT INTO poam_cve_verification_items(attempt_id,cve_finding_id,system_id,canonical_cve_id,canonical_package_name,baseline_scan_id,baseline_scan_derivation_id,baseline_scan_completed_at,baseline_generation_snapshot_id,baseline_generation,baseline_target_store_path,baseline_occurrence_derivation_path,baseline_observed_package_version,result,scan_id,scan_derivation_id,scan_completed_at,generation_snapshot_id,generation,target_store_path,occurrence_present,occurrence_derivation_path,observed_package_version,detail,observed_at) ",
        );
        builder.push_values(page, |mut row, item| {
            row.push_bind(attempt_id)
                .push_bind(item.cve_finding_id)
                .push_bind(item.system_id)
                .push_bind(&item.canonical_cve_id)
                .push_bind(&item.canonical_package_name)
                .push_bind(item.baseline.as_ref().map(|value| value.scan_id))
                .push_bind(item.baseline.as_ref().map(|value| value.scan_derivation_id))
                .push_bind(item.baseline.as_ref().map(|value| value.scan_completed_at))
                .push_bind(
                    item.baseline
                        .as_ref()
                        .and_then(|value| value.generation_snapshot_id),
                )
                .push_bind(item.baseline.as_ref().map(|value| value.generation))
                .push_bind(item.baseline.as_ref().map(|value| &value.target_store_path))
                .push_bind(
                    item.baseline
                        .as_ref()
                        .map(|value| &value.occurrence_derivation_path),
                )
                .push_bind(
                    item.baseline
                        .as_ref()
                        .map(|value| &value.observed_package_version),
                )
                .push_bind(&item.result)
                .push_bind(item.scan_id)
                .push_bind(item.scan_derivation_id)
                .push_bind(item.scan_completed_at)
                .push_bind(item.generation_snapshot_id)
                .push_bind(item.generation)
                .push_bind(&item.target_store_path)
                .push_bind(item.occurrence_present)
                .push_bind(&item.occurrence_derivation_path)
                .push_bind(&item.observed_package_version)
                .push_bind(&item.detail)
                .push_bind(now);
        });
        builder.build().execute(&mut **tx).await?;
    }
    Ok(())
}

async fn uncovered_environment_cve_subject_tx(
    tx: &mut Transaction<'_, Postgres>,
    poam_id: Uuid,
) -> Result<bool, PoamError> {
    // SECURITY: Call only after the POA&M's CVE key locks. Recheck current
    // ownership after lock waits so verification cannot omit a new subject.
    Ok(sqlx::query_scalar(
        r#"SELECT EXISTS (
            SELECT 1 FROM cve_current_environment_dispositions disposition
            JOIN view_current_exact_cve_occurrences subject
              ON subject.environment_id=disposition.environment_id
             AND subject.cve_id=disposition.canonical_cve_id
             AND subject.package_name=disposition.canonical_package_name
            WHERE disposition.poam_id=$1 AND disposition.state='scheduled'
              AND NOT EXISTS (
                SELECT 1 FROM cve_current_system_dispositions host
                WHERE host.system_id=subject.system_id
                  AND host.canonical_cve_id=subject.cve_id
                  AND host.canonical_package_name=subject.package_name)
              AND NOT EXISTS (
                SELECT 1 FROM poam_cve_finding_links link
                WHERE link.poam_id=$1 AND link.system_id=subject.system_id
                  AND link.canonical_cve_id=subject.cve_id
                  AND link.canonical_package_name=subject.package_name
                  AND link.retired_at IS NULL))"#,
    )
    .bind(poam_id)
    .fetch_one(&mut **tx)
    .await?)
}

#[derive(Debug, sqlx::FromRow)]
struct AssessmentObservation {
    system_id: Uuid,
    policy_lineage_id: Uuid,
    policy_version_id: Uuid,
    assessment_id: Uuid,
    derivation_id: i32,
    target_store_path: String,
    effective_set_digest: String,
    effective_config_digest: String,
    overall_outcome: String,
    effective_config: Value,
    assessment_updated_at: DateTime<Utc>,
    observation_snapshot: Value,
}

impl AssessmentObservation {
    fn identity(&self) -> PersistedAssessmentIdentity {
        PersistedAssessmentIdentity {
            id: self.assessment_id,
            policy_lineage_id: self.policy_lineage_id,
            policy_version_id: self.policy_version_id,
            effective_set_digest: self.effective_set_digest.clone(),
            effective_config_digest: self.effective_config_digest.clone(),
            effective_config: self.effective_config.clone(),
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct LegacyDeployedEvidence {
    system_id: Uuid,
    derivation_id: i32,
    target_store_path: String,
    policy_results: Value,
    observed_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
struct LegacyCveEvidence {
    derivation_id: i32,
    scan_id: Uuid,
    critical_count: i32,
    high_count: i32,
}

#[derive(Debug)]
struct LegacyObservation {
    derivation_id: i32,
    target_store_path: String,
    effective_set_digest: String,
    effective_config_digest: String,
    effective_config: Value,
    observed_outcome: String,
    observation_token: String,
    observation_snapshot: Value,
    observed_at: DateTime<Utc>,
}

fn policy_bundle_context(policy: &EffectivePolicy) -> (Vec<Uuid>, Vec<Uuid>) {
    let bundle_ids = policy
        .provenance
        .iter()
        .filter(|entry| entry.authoritative)
        .filter_map(|entry| entry.bundle_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let bundle_version_ids = policy
        .provenance
        .iter()
        .filter(|entry| entry.authoritative)
        .filter_map(|entry| entry.bundle_version_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    (bundle_ids, bundle_version_ids)
}

async fn current_legacy_observations_tx(
    tx: &mut Transaction<'_, Postgres>,
    findings: &[(Uuid, Uuid, Uuid)],
    resolved_by_system: &HashMap<Uuid, ResolutionOutcome>,
) -> Result<HashMap<(Uuid, Uuid), LegacyObservation>, PoamError> {
    let system_ids = findings.iter().map(|row| row.1).collect::<Vec<_>>();
    let deployed = sqlx::query_as::<_, LegacyDeployedEvidence>(
        r#"SELECT requested.system_id,derivation.id AS derivation_id,
             state.store_path AS target_store_path,derivation.policy_results,
             state.timestamp AS observed_at
           FROM (SELECT DISTINCT unnest($1::uuid[]) AS system_id) requested
            JOIN systems system ON system.id=requested.system_id
              AND system.management_mode='managed'
           JOIN LATERAL (
             SELECT state.store_path,state.timestamp FROM view_agent_current_system_states state
             WHERE state.hostname=system.hostname AND state.store_path IS NOT NULL
               AND btrim(state.store_path)<>''
             ORDER BY state.timestamp DESC,state.id DESC LIMIT 1
           ) state ON true
           JOIN LATERAL (
             SELECT derivation.id,derivation.policy_results
             FROM derivations derivation
             WHERE COALESCE(derivation.store_path,derivation.expected_store_path)=state.store_path
               AND derivation.derivation_type='nixos'
             ORDER BY derivation.completed_at DESC NULLS LAST,derivation.id DESC LIMIT 1
           ) derivation ON true"#,
    )
    .bind(&system_ids)
    .fetch_all(&mut **tx)
    .await?;
    let derivation_ids = deployed
        .iter()
        .map(|evidence| evidence.derivation_id)
        .collect::<Vec<_>>();
    let scans = sqlx::query_as::<_, LegacyCveEvidence>(
        r#"SELECT DISTINCT ON (derivation_id) derivation_id,id AS scan_id,
             critical_count,high_count
           FROM cve_scans WHERE derivation_id=ANY($1) AND status='completed'
           ORDER BY derivation_id,completed_at DESC NULLS LAST,id DESC"#,
    )
    .bind(&derivation_ids)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|scan| (scan.derivation_id, scan))
    .collect::<HashMap<_, _>>();
    let deployed = deployed
        .into_iter()
        .map(|evidence| (evidence.system_id, evidence))
        .collect::<HashMap<_, _>>();

    let mut observations = HashMap::new();
    for (_, system_id, lineage_id) in findings {
        let Some(ResolutionOutcome::Resolved(resolved)) = resolved_by_system.get(system_id) else {
            continue;
        };
        let Some(policy) = resolved
            .policies
            .iter()
            .find(|policy| policy.policy_lineage_id == *lineage_id)
        else {
            continue;
        };
        let Some(evidence) = deployed.get(system_id) else {
            continue;
        };
        let effective_config_digest = semantic_digest(&policy.effective_config);
        let (reference, snapshot, passed) = match policy.policy_type.as_str() {
            "require_packages" | "custom_check" | "require_cf_agent" => {
                let Some((passed, details)) = nix_policy_result(
                    &evidence.policy_results,
                    Some(policy.policy_version_id),
                    *lineage_id,
                )
                .ok()
                .flatten() else {
                    continue;
                };
                let snapshot = json!({
                    "source": "nix_policy_result",
                    "system_id": system_id,
                    "policy_lineage_id": lineage_id,
                    "policy_version_id": policy.policy_version_id,
                    "effective_set_digest": resolved.effective_set_digest,
                    "effective_config_digest": effective_config_digest,
                    "derivation_id": evidence.derivation_id,
                    "target_store_path": evidence.target_store_path,
                    "passed": passed,
                    "details": details,
                });
                (
                    nix_policy_observation_reference(
                        *system_id,
                        *lineage_id,
                        policy.policy_version_id,
                        &resolved.effective_set_digest,
                        &effective_config_digest,
                        evidence.derivation_id,
                        &evidence.target_store_path,
                        passed,
                        details.as_deref(),
                    ),
                    snapshot,
                    passed,
                )
            }
            "require_cve_check" => {
                let Some(scan) = scans.get(&evidence.derivation_id) else {
                    continue;
                };
                let max_critical = policy
                    .effective_config
                    .get("max_critical")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX);
                let max_high = policy
                    .effective_config
                    .get("max_high")
                    .and_then(Value::as_i64);
                let passed = i64::from(scan.critical_count) <= max_critical
                    && max_high.is_none_or(|max| i64::from(scan.high_count) <= max);
                let values = CveObservationValues {
                    system_id: *system_id,
                    policy_lineage_id: *lineage_id,
                    policy_version_id: policy.policy_version_id,
                    effective_set_digest: &resolved.effective_set_digest,
                    effective_config_digest: &effective_config_digest,
                    derivation_id: evidence.derivation_id,
                    target_store_path: &evidence.target_store_path,
                    scan_id: scan.scan_id,
                    critical_count: scan.critical_count,
                    high_count: scan.high_count,
                    max_critical,
                    max_high,
                };
                let snapshot = json!({
                    "source": "cve_scan",
                    "system_id": system_id,
                    "policy_lineage_id": lineage_id,
                    "policy_version_id": policy.policy_version_id,
                    "effective_set_digest": resolved.effective_set_digest,
                    "effective_config_digest": effective_config_digest,
                    "derivation_id": evidence.derivation_id,
                    "target_store_path": evidence.target_store_path,
                    "scan_id": scan.scan_id,
                    "critical_count": scan.critical_count,
                    "high_count": scan.high_count,
                    "max_critical": max_critical,
                    "max_high": max_high,
                });
                (cve_observation_reference(values), snapshot, passed)
            }
            _ => continue,
        };
        debug_assert_eq!(reference.token, semantic_digest(&snapshot));
        observations.insert(
            (*system_id, *lineage_id),
            LegacyObservation {
                derivation_id: evidence.derivation_id,
                target_store_path: evidence.target_store_path.clone(),
                effective_set_digest: resolved.effective_set_digest.clone(),
                effective_config_digest,
                effective_config: policy.effective_config.clone(),
                observed_outcome: if passed { "pass" } else { "fail" }.into(),
                observation_token: reference.token,
                observation_snapshot: snapshot,
                observed_at: evidence.observed_at,
            },
        );
    }
    Ok(observations)
}

fn closure_result_is_accepted(result: &str) -> bool {
    match result {
        "pass" | "waiver" => true,
        "fail" | "error" | "not_checked" | "missing" | "stale" | "unknown" | "warn"
        | "not_applicable" => false,
        _ => false,
    }
}

async fn current_verification_items_tx(
    tx: &mut Transaction<'_, Postgres>,
    findings: &[(Uuid, Uuid, Uuid)],
    now: DateTime<Utc>,
) -> Result<Vec<VerificationItem>, PoamError> {
    let system_ids = findings.iter().map(|row| row.1).collect::<Vec<_>>();
    let lineage_ids = findings.iter().map(|row| row.2).collect::<Vec<_>>();
    sqlx::query(
        r#"SELECT lock_poam_finding_key(key.system_id, key.policy_lineage_id)
           FROM (
             SELECT DISTINCT input.system_id, input.policy_lineage_id
             FROM UNNEST($1::uuid[], $2::uuid[]) AS input(system_id, policy_lineage_id)
             ORDER BY input.system_id, input.policy_lineage_id
           ) key"#,
    )
    .bind(&system_ids)
    .bind(&lineage_ids)
    .execute(&mut **tx)
    .await?;

    let resolved_by_system = resolve_systems_effective_policies_in_tx(tx, &system_ids).await?;
    let legacy_observations =
        current_legacy_observations_tx(tx, findings, &resolved_by_system).await?;
    let policy_version_ids = resolved_by_system
        .values()
        .flat_map(|outcome| match outcome {
            ResolutionOutcome::Resolved(set) => set
                .policies
                .iter()
                .map(|policy| policy.policy_version_id)
                .collect::<Vec<_>>(),
            ResolutionOutcome::Conflict(_) => Vec::new(),
        })
        .collect::<Vec<_>>();
    let requirement_rows=sqlx::query_as::<_,(Uuid,Uuid)>("SELECT policy_version_id,requirement_version_id FROM policy_requirement_mappings WHERE policy_version_id=ANY($1) ORDER BY policy_version_id,requirement_version_id")
      .bind(&policy_version_ids).fetch_all(&mut **tx).await?;
    let mut requirements_by_policy = HashMap::<Uuid, Vec<Uuid>>::new();
    for (policy_version_id, requirement_version_id) in requirement_rows {
        requirements_by_policy
            .entry(policy_version_id)
            .or_default()
            .push(requirement_version_id);
    }

    // If a writer committed while this serializable transaction waited on the
    // advisory key, locking its old snapshot forces PostgreSQL to retry rather
    // than allowing closure to trust the pre-wait assessment image.
    sqlx::query(
        r#"SELECT a.id FROM composite_policy_assessments a
           JOIN UNNEST($1::uuid[],$2::uuid[]) key(system_id,policy_lineage_id)
             ON key.system_id=a.system_id AND key.policy_lineage_id=a.policy_lineage_id
           ORDER BY a.system_id,a.policy_lineage_id,a.id FOR SHARE OF a"#,
    )
    .bind(&system_ids)
    .bind(&lineage_ids)
    .execute(&mut **tx)
    .await?;

    // SECURITY: Neither legacy nor composite configuration evidence can close
    // runtime findings once the registration loses managed authority. Existing
    // system locks and latest-observation checks still govern managed evidence.
    let observations = sqlx::query_as::<_, AssessmentObservation>(
        r#"SELECT a.system_id,a.policy_lineage_id,a.policy_version_id,a.id AS assessment_id,
             a.derivation_id,a.target_store_path,a.effective_set_digest,
              a.effective_config_digest,a.overall_outcome,a.effective_config,a.updated_at AS assessment_updated_at,
             jsonb_build_object('assessment',to_jsonb(a),'rules',COALESCE((
               SELECT jsonb_agg(to_jsonb(result) ORDER BY result.ordinal,result.rule_id)
               FROM composite_policy_rule_results result WHERE result.assessment_id=a.id
             ),'[]'::jsonb)) AS observation_snapshot
           FROM composite_policy_assessments a
           JOIN (SELECT DISTINCT unnest($1::uuid[]) AS system_id) requested
             ON requested.system_id=a.system_id
            JOIN systems s ON s.id=a.system_id AND s.management_mode='managed'
           JOIN LATERAL (
             SELECT ss.store_path FROM view_agent_current_system_states ss
             WHERE ss.hostname=s.hostname AND ss.store_path IS NOT NULL AND btrim(ss.store_path)<>''
             ORDER BY ss.timestamp DESC,ss.id DESC LIMIT 1
           ) deployed ON deployed.store_path=a.target_store_path
           ORDER BY a.system_id,a.policy_lineage_id,a.updated_at DESC,a.id DESC"#,
    )
    .bind(&system_ids)
    .fetch_all(&mut **tx)
    .await?;
    let observation_ids = observations
        .iter()
        .map(|observation| observation.assessment_id)
        .collect::<Vec<_>>();
    let assessment_rules = sqlx::query_as::<_, PersistedRuleIdentity>(
        r#"SELECT assessment_id,rule_id,ordinal,kind,phase,outcome,blocking
           FROM composite_policy_rule_results
           WHERE assessment_id=ANY($1)
           ORDER BY assessment_id,ordinal"#,
    )
    .bind(&observation_ids)
    .fetch_all(&mut **tx)
    .await?;
    let finding_ids = findings.iter().map(|row| row.0).collect::<Vec<_>>();
    let waiver_rows = sqlx::query_as::<_, (Uuid, Option<Uuid>, Uuid, Uuid, String)>(
            r#"SELECT finding_id,assessment_id,policy_version_id,id,observation_token FROM finding_waivers
               WHERE finding_id=ANY($1) AND status='accepted'
                  AND (expires_at IS NULL OR expires_at>$2)
               ORDER BY finding_id,assessment_id NULLS FIRST,accepted_at DESC FOR SHARE"#,
        )
        .bind(&finding_ids)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
    let waivers = waiver_rows
        .into_iter()
        .map(
            |(finding_id, assessment_id, policy_version_id, waiver_id, observation_token)| {
                (
                    (
                        finding_id,
                        assessment_id,
                        policy_version_id,
                        observation_token,
                    ),
                    waiver_id,
                )
            },
        )
        .collect::<HashMap<_, _>>();

    let mut items = Vec::with_capacity(findings.len());
    for (finding_id, system_id, lineage_id) in findings {
        let Some(ResolutionOutcome::Resolved(resolved)) = resolved_by_system.get(system_id) else {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "stale".into(),
                policy_version_id: None,
                assessment_id: None,
                derivation_id: None,
                target_store_path: None,
                effective_set_digest: None,
                effective_config_digest: None,
                effective_config: None,
                observed_outcome: None,
                observation_token: None,
                observation_snapshot: None,
                assessment_updated_at: None,
                bundle_ids: Vec::new(),
                bundle_version_ids: Vec::new(),
                requirement_version_ids: Vec::new(),
                waiver_id: None,
                detail: "Current policy resolution conflict".into(),
            });
            continue;
        };
        let Some(policy) = resolved
            .policies
            .iter()
            .find(|p| p.policy_lineage_id == *lineage_id)
        else {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "stale".into(),
                policy_version_id: None,
                assessment_id: None,
                derivation_id: None,
                target_store_path: None,
                effective_set_digest: None,
                effective_config_digest: None,
                effective_config: None,
                observed_outcome: None,
                observation_token: None,
                observation_snapshot: None,
                assessment_updated_at: None,
                bundle_ids: Vec::new(),
                bundle_version_ids: Vec::new(),
                requirement_version_ids: Vec::new(),
                waiver_id: None,
                detail: "Policy is no longer effective".into(),
            });
            continue;
        };
        let current_observations = observations.iter().filter(|observation| {
            observation.system_id == *system_id
                && observation.policy_lineage_id == *lineage_id
                && observation.policy_version_id == policy.policy_version_id
        });
        let compatible_ids = if policy.policy_type == "composite" {
            let mut seen_targets = BTreeSet::new();
            let mut compatible = None;
            for candidate in observations
                .iter()
                .filter(|observation| observation.system_id == *system_id)
            {
                let target = (
                    candidate.derivation_id,
                    candidate.target_store_path.as_str(),
                );
                if !seen_targets.insert(target) {
                    continue;
                }
                let identities = observations
                    .iter()
                    .filter(|observation| {
                        observation.system_id == *system_id
                            && observation.derivation_id == candidate.derivation_id
                            && observation.target_store_path == candidate.target_store_path
                    })
                    .map(AssessmentObservation::identity)
                    .collect::<Vec<_>>();
                if let Some(selected) = select_current_remediation_assessments(
                    resolved,
                    policy,
                    &identities,
                    &assessment_rules,
                )? {
                    let mut epochs_match = true;
                    for id in &selected {
                        let selected_policy = identities
                            .iter()
                            .find(|identity| identity.id == *id)
                            .and_then(|identity| {
                                resolved
                                    .policies
                                    .iter()
                                    .find(|p| p.policy_lineage_id == identity.policy_lineage_id)
                            });
                        let Some(selected_policy) = selected_policy else {
                            epochs_match = false;
                            break;
                        };
                        if !assessment_matches_current_assignment_epoch_in_tx(
                            tx,
                            selected_policy,
                            *id,
                        )
                        .await?
                        {
                            epochs_match = false;
                            break;
                        }
                    }
                    if epochs_match {
                        compatible = Some(selected);
                        break;
                    }
                }
            }
            compatible
        } else {
            None
        };
        let exact_observation = current_observations.clone().find(|observation| {
            compatible_ids
                .as_ref()
                .is_some_and(|ids| ids.contains(&observation.assessment_id))
        });
        let Some(observation) = exact_observation.or_else(|| current_observations.clone().next())
        else {
            if let Some(observation) = legacy_observations.get(&(*system_id, *lineage_id)) {
                let (bundle_ids, bundle_version_ids) = policy_bundle_context(policy);
                let waiver_id = waivers
                    .get(&(
                        *finding_id,
                        None,
                        policy.policy_version_id,
                        observation.observation_token.clone(),
                    ))
                    .copied();
                items.push(VerificationItem {
                    finding_id: *finding_id,
                    system_id: *system_id,
                    policy_lineage_id: *lineage_id,
                    result: waiver_id
                        .map(|_| "waiver".to_string())
                        .unwrap_or_else(|| observation.observed_outcome.clone()),
                    policy_version_id: Some(policy.policy_version_id),
                    assessment_id: None,
                    derivation_id: Some(observation.derivation_id),
                    target_store_path: Some(observation.target_store_path.clone()),
                    effective_set_digest: Some(observation.effective_set_digest.clone()),
                    effective_config_digest: Some(observation.effective_config_digest.clone()),
                    effective_config: Some(observation.effective_config.clone()),
                    observed_outcome: Some(observation.observed_outcome.clone()),
                    observation_token: Some(observation.observation_token.clone()),
                    observation_snapshot: Some(observation.observation_snapshot.clone()),
                    assessment_updated_at: Some(observation.observed_at),
                    bundle_ids,
                    bundle_version_ids,
                    requirement_version_ids: requirements_by_policy
                        .get(&policy.policy_version_id)
                        .cloned()
                        .unwrap_or_default(),
                    waiver_id,
                    detail: if waiver_id.is_some() {
                        "Exact current legacy finding has an accepted waiver".into()
                    } else {
                        format!(
                            "Exact current legacy observation {}",
                            observation.observed_outcome
                        )
                    },
                });
                continue;
            }
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "missing".into(),
                policy_version_id: Some(policy.policy_version_id),
                assessment_id: None,
                derivation_id: None,
                target_store_path: None,
                effective_set_digest: None,
                effective_config_digest: None,
                effective_config: Some(policy.effective_config.clone()),
                observed_outcome: None,
                observation_token: None,
                observation_snapshot: None,
                assessment_updated_at: None,
                bundle_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                bundle_version_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_version_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                requirement_version_ids: requirements_by_policy
                    .get(&policy.policy_version_id)
                    .cloned()
                    .unwrap_or_default(),
                waiver_id: None,
                detail: "No assessment for the current deployed target".into(),
            });
            continue;
        };
        let observation_token = semantic_digest(&observation.observation_snapshot);
        let exact = compatible_ids
            .as_ref()
            .is_some_and(|ids| ids.contains(&observation.assessment_id));
        if !exact {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "stale".into(),
                policy_version_id: Some(policy.policy_version_id),
                assessment_id: Some(observation.assessment_id),
                derivation_id: Some(observation.derivation_id),
                target_store_path: Some(observation.target_store_path.clone()),
                effective_set_digest: Some(observation.effective_set_digest.clone()),
                effective_config_digest: Some(observation.effective_config_digest.clone()),
                effective_config: Some(observation.effective_config.clone()),
                observed_outcome: Some(observation.overall_outcome.clone()),
                observation_token: Some(observation_token.clone()),
                observation_snapshot: Some(observation.observation_snapshot.clone()),
                assessment_updated_at: Some(observation.assessment_updated_at),
                bundle_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                bundle_version_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_version_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                requirement_version_ids: requirements_by_policy
                    .get(&policy.policy_version_id)
                    .cloned()
                    .unwrap_or_default(),
                waiver_id: None,
                detail: "Assessment effective policy context is stale".into(),
            });
            continue;
        }
        if observation.overall_outcome == "pass" {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "pass".into(),
                policy_version_id: Some(policy.policy_version_id),
                assessment_id: Some(observation.assessment_id),
                derivation_id: Some(observation.derivation_id),
                target_store_path: Some(observation.target_store_path.clone()),
                effective_set_digest: Some(observation.effective_set_digest.clone()),
                effective_config_digest: Some(observation.effective_config_digest.clone()),
                effective_config: Some(observation.effective_config.clone()),
                observed_outcome: Some(observation.overall_outcome.clone()),
                observation_token: Some(observation_token.clone()),
                observation_snapshot: Some(observation.observation_snapshot.clone()),
                assessment_updated_at: Some(observation.assessment_updated_at),
                bundle_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                bundle_version_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_version_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                requirement_version_ids: requirements_by_policy
                    .get(&policy.policy_version_id)
                    .cloned()
                    .unwrap_or_default(),
                waiver_id: None,
                detail: "Exact current assessment passed".into(),
            });
            continue;
        }
        if observation.overall_outcome == "fail"
            && let Some(waiver_id) = waivers
                .get(&(
                    *finding_id,
                    Some(observation.assessment_id),
                    policy.policy_version_id,
                    observation_token.clone(),
                ))
                .copied()
        {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: "waiver".into(),
                policy_version_id: Some(policy.policy_version_id),
                assessment_id: Some(observation.assessment_id),
                derivation_id: Some(observation.derivation_id),
                target_store_path: Some(observation.target_store_path.clone()),
                effective_set_digest: Some(observation.effective_set_digest.clone()),
                effective_config_digest: Some(observation.effective_config_digest.clone()),
                effective_config: Some(observation.effective_config.clone()),
                observed_outcome: Some(observation.overall_outcome.clone()),
                observation_token: Some(observation_token.clone()),
                observation_snapshot: Some(observation.observation_snapshot.clone()),
                assessment_updated_at: Some(observation.assessment_updated_at),
                bundle_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                bundle_version_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_version_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                requirement_version_ids: requirements_by_policy
                    .get(&policy.policy_version_id)
                    .cloned()
                    .unwrap_or_default(),
                waiver_id: Some(waiver_id),
                detail: "Exact current finding has an accepted waiver".into(),
            });
        } else {
            items.push(VerificationItem {
                finding_id: *finding_id,
                system_id: *system_id,
                policy_lineage_id: *lineage_id,
                result: observation.overall_outcome.clone(),
                policy_version_id: Some(policy.policy_version_id),
                assessment_id: Some(observation.assessment_id),
                derivation_id: Some(observation.derivation_id),
                target_store_path: Some(observation.target_store_path.clone()),
                effective_set_digest: Some(observation.effective_set_digest.clone()),
                effective_config_digest: Some(observation.effective_config_digest.clone()),
                effective_config: Some(observation.effective_config.clone()),
                observed_outcome: Some(observation.overall_outcome.clone()),
                observation_token: Some(observation_token),
                observation_snapshot: Some(observation.observation_snapshot.clone()),
                assessment_updated_at: Some(observation.assessment_updated_at),
                bundle_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                bundle_version_ids: policy
                    .provenance
                    .iter()
                    .filter(|entry| entry.authoritative)
                    .filter_map(|entry| entry.bundle_version_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                requirement_version_ids: requirements_by_policy
                    .get(&policy.policy_version_id)
                    .cloned()
                    .unwrap_or_default(),
                waiver_id: None,
                detail: format!(
                    "Current assessment outcome is {}",
                    observation.overall_outcome
                ),
            });
        }
    }
    Ok(items)
}

async fn insert_verification_items(
    tx: &mut Transaction<'_, Postgres>,
    attempt_id: Uuid,
    items: &[VerificationItem],
    now: DateTime<Utc>,
) -> Result<(), PoamError> {
    if items.is_empty() {
        return Ok(());
    }
    // INVARIANT: Verification already holds each finding advisory lock. System
    // hostname updates take the same locks, so this read and the item insert
    // capture one transactional identity before the attempt is sealed.
    let system_ids = items
        .iter()
        .map(|item| item.system_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let system_hostnames =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id,hostname FROM systems WHERE id=ANY($1)")
            .bind(&system_ids)
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect::<HashMap<_, _>>();
    let item_hostnames = items
        .iter()
        .map(|item| {
            system_hostnames.get(&item.system_id).ok_or_else(|| {
                PoamError::Database(anyhow::anyhow!(
                    "verification system {} disappeared while its finding was locked",
                    item.system_id
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    // SECURITY: The server is the sole supported persistence writer. SQL cannot
    // safely duplicate resolver precedence, so the server persists resolver
    // output outside the POA&M DML surface and the trigger requires an exact
    // attempt/finding-bound match. This rejects malformed or accidental writes
    // in the server transaction. The database owner and superusers are trusted;
    // they can disable the trigger and are outside this boundary.
    let mut attestations = HashMap::new();
    for item in items.iter().filter(|item| {
        item.assessment_id.is_none() && matches!(item.result.as_str(), "pass" | "waiver")
    }) {
        sqlx::query(
            r#"INSERT INTO compliance_resolved_effective_contexts(
                 attempt_id,finding_id,system_id,policy_lineage_id,policy_version_id,
                 derivation_id,target_store_path,effective_set_digest,
                 effective_config_digest,effective_config,observed_outcome,
                 observation_token,observation_snapshot
               ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"#,
        )
        .bind(attempt_id)
        .bind(item.finding_id)
        .bind(item.system_id)
        .bind(item.policy_lineage_id)
        .bind(item.policy_version_id)
        .bind(item.derivation_id)
        .bind(&item.target_store_path)
        .bind(&item.effective_set_digest)
        .bind(&item.effective_config_digest)
        .bind(&item.effective_config)
        .bind(&item.observed_outcome)
        .bind(&item.observation_token)
        .bind(&item.observation_snapshot)
        .execute(&mut **tx)
        .await?;
        let attestation_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO poam_effective_context_attestations(
                 attempt_id,finding_id,system_id,policy_lineage_id,policy_version_id,
                 derivation_id,target_store_path,effective_set_digest,
                 effective_config_digest,effective_config,observed_outcome,
                 observation_token,observation_snapshot
               ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
               RETURNING id"#,
        )
        .bind(attempt_id)
        .bind(item.finding_id)
        .bind(item.system_id)
        .bind(item.policy_lineage_id)
        .bind(item.policy_version_id)
        .bind(item.derivation_id)
        .bind(&item.target_store_path)
        .bind(&item.effective_set_digest)
        .bind(&item.effective_config_digest)
        .bind(&item.effective_config)
        .bind(&item.observed_outcome)
        .bind(&item.observation_token)
        .bind(&item.observation_snapshot)
        .fetch_one(&mut **tx)
        .await?;
        attestations.insert(item.finding_id, attestation_id);
    }
    let mut builder = sqlx::QueryBuilder::<Postgres>::new(
        "INSERT INTO poam_verification_items(attempt_id,finding_id,system_id,system_hostname,policy_lineage_id,result,policy_version_id,assessment_id,derivation_id,target_store_path,effective_set_digest,effective_config_digest,effective_config,observed_outcome,observation_token,observation_snapshot,assessment_updated_at,bundle_ids,bundle_version_ids,requirement_version_ids,waiver_id,observed_at,detail,effective_context_attestation_id) ",
    );
    builder.push_values(
        items.iter().zip(item_hostnames),
        |mut row, (item, hostname)| {
            row.push_bind(attempt_id)
                .push_bind(item.finding_id)
                .push_bind(item.system_id)
                .push_bind(hostname)
                .push_bind(item.policy_lineage_id)
                .push_bind(&item.result)
                .push_bind(item.policy_version_id)
                .push_bind(item.assessment_id)
                .push_bind(item.derivation_id)
                .push_bind(&item.target_store_path)
                .push_bind(&item.effective_set_digest)
                .push_bind(&item.effective_config_digest)
                .push_bind(&item.effective_config)
                .push_bind(&item.observed_outcome)
                .push_bind(&item.observation_token)
                .push_bind(&item.observation_snapshot)
                .push_bind(item.assessment_updated_at)
                .push_bind(&item.bundle_ids)
                .push_bind(&item.bundle_version_ids)
                .push_bind(&item.requirement_version_ids)
                .push_bind(item.waiver_id)
                .push_bind(now)
                .push_bind(&item.detail)
                .push_bind(attestations.get(&item.finding_id).copied());
        },
    );
    if !items.is_empty() {
        builder.build().execute(&mut **tx).await?;
    }
    Ok(())
}

fn is_serialization_failure(error: &anyhow::Error) -> bool {
    matches!(
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(|error| error.as_database_error())
            .and_then(|error| error.code())
            .as_deref(),
        Some("40001" | "40P01")
    )
}

/// Records a sealed verification attempt for an awaiting-verification POA&M.
///
/// Serialization and deadlock failures are retried twice. The response records
/// whether every current finding has acceptable exact evidence.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when verification cannot produce a sealed attempt.
pub async fn verify(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<Value, PoamError> {
    verify_with_retry(pool, actor, id, revision, clock, false).await
}

/// Records a sealed verification attempt for an access-token actor.
///
/// The checks, locks, evidence rules, retries and response match [`verify`].
/// The transaction also locks the granted environments and the POA&M subject
/// systems `FOR SHARE` before it reauthorizes the token and owner with scope
/// `poams:verify` instead of the browser refresh, never acts as Admin, and
/// requires every current and recorded POA&M subject in the effective
/// environments. The attempt, activity and audit rows record the token id;
/// the owner is the recorded actor. This function never closes a POA&M: an
/// accepted attempt leaves it awaiting verification.
///
/// # Errors
///
/// Returns [`PoamError::Forbidden`] for a browser session, a revoked, expired
/// or foreign token, a token without `poams:verify`, or an owner without
/// Operator or Admin. Returns [`PoamError::NotFound`] when the POA&M is absent
/// or any subject is outside the effective environments. Returns
/// [`PoamError::Conflict`] with `concurrent_finding_change` when a subject
/// system was linked after the subject lock was taken. Other errors are as
/// for [`verify`].
pub async fn restricted_verify(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<Value, PoamError> {
    if actor.credential.is_browser_session() {
        return Err(PoamError::Forbidden);
    }
    verify_with_retry(pool, actor, id, revision, clock, true).await
}

async fn verify_with_retry(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
    restricted: bool,
) -> Result<Value, PoamError> {
    for retry in 0..3 {
        match verify_once(pool, actor, id, revision, clock, restricted).await {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            result => return result,
        }
    }
    unreachable!()
}

/// Runs one verification transaction. `restricted` selects the in-transaction
/// actor refresh: the access-token refresh with scope `poams:verify`, or the
/// browser-session refresh.
async fn verify_once(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
    restricted: bool,
) -> Result<Value, PoamError> {
    // SECURITY: An access-token actor has no browser pre-check. The finding
    // keys below only select the advisory locks; the transaction authorizes
    // the actor before any POA&M state is returned, and a hidden POA&M ends
    // with `NotFound` without writes.
    if !restricted {
        require_mutator(actor)?;
        require_visible(pool, actor, id).await?;
    }
    let expected_findings = poam_finding_keys(pool, id).await?;
    let expected_cve_findings = poam_cve_finding_keys(pool, id).await?;
    // Acquire the shared writer locks before reading authoritative state. Under
    // READ COMMITTED, statements after a wait see the writer that just committed.
    let mut tx = pool.begin().await?;
    lock_cve_keys_tx(&mut tx, &expected_cve_findings).await?;
    // CONCURRENCY: A restricted actor adds steps 2 and 4 of the restricted
    // lock order (see `lock_restricted_scope_environments_tx`) between the
    // existing advisory keys, as a system move does. The browser path is
    // unchanged.
    if restricted {
        lock_restricted_scope_environments_tx(&mut tx, actor, "poams:verify").await?;
    }
    for system_id in expected_findings
        .iter()
        .map(|row| row.1)
        .chain(expected_cve_findings.iter().map(|row| row.system_id))
        .collect::<BTreeSet<_>>()
    {
        crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, system_id).await?;
    }
    let affected_system_ids = expected_findings
        .iter()
        .map(|row| row.1)
        .chain(expected_cve_findings.iter().map(|row| row.system_id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    lock_policy_finding_keys_for_systems_tx(&mut tx, &affected_system_ids).await?;
    lock_cve_finding_keys_tx(&mut tx, &expected_cve_findings).await?;
    let locked_systems = if restricted {
        Some(lock_poam_subject_systems_tx(&mut tx, id).await?)
    } else {
        None
    };
    let actor = if restricted {
        current_restricted_mutating_actor_tx(&mut tx, actor, "poams:verify").await?
    } else {
        current_mutating_actor_tx(&mut tx, actor).await?
    };
    let status = lock_mutable_poam(&mut tx, &actor, id, revision).await?;
    if let Some(locked_systems) = &locked_systems {
        require_locked_subject_systems_tx(&mut tx, id, locked_systems).await?;
    }
    require_verifiable_poam_tx(&mut tx, id).await?;
    if status != "awaiting_verification" {
        return Err(PoamError::Conflict(
            "invalid_transition",
            "POA&M must be awaiting verification before verification".into(),
        ));
    }
    let findings=sqlx::query_as::<_,(Uuid,Uuid,Uuid)>(r#"SELECT f.id,f.system_id,f.policy_lineage_id FROM poam_finding_links l JOIN poam_findings f ON f.id=l.finding_id
      WHERE l.poam_id=$1 AND l.retired_at IS NULL ORDER BY f.system_id,f.policy_lineage_id FOR UPDATE OF l,f"#).bind(id).fetch_all(&mut *tx).await?;
    let cve_findings = sqlx::query_as::<_, CveFindingKey>(
        r#"SELECT f.id,f.system_id,f.canonical_cve_id,f.canonical_package_name
      FROM poam_cve_finding_links l JOIN poam_cve_findings f ON f.id=l.cve_finding_id
      WHERE l.poam_id=$1 AND l.retired_at IS NULL
      ORDER BY f.system_id,f.canonical_cve_id,f.canonical_package_name,f.id FOR UPDATE OF l,f"#,
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if findings != expected_findings || cve_findings != expected_cve_findings {
        return Err(PoamError::Conflict(
            "concurrent_finding_change",
            "The active finding set changed; retry the request".into(),
        ));
    }
    if findings.is_empty() == cve_findings.is_empty() {
        return Err(PoamError::Validation(
            "finding_required",
            "POA&M must have exactly one active finding family".into(),
        ));
    }
    if !actor_can_access_systems_tx(
        &mut tx,
        &actor,
        &findings
            .iter()
            .map(|r| r.1)
            .chain(cve_findings.iter().map(|r| r.system_id))
            .collect::<Vec<_>>(),
    )
    .await?
    {
        return Err(PoamError::NotFound);
    }
    let now = clock.now();
    let items = current_verification_items_tx(&mut tx, &findings, now).await?;
    let cve_items = current_cve_verification_items_tx(&mut tx, &cve_findings, Some(id)).await?;
    let accepted = items
        .iter()
        .all(|item| closure_result_is_accepted(&item.result))
        && cve_items.iter().all(|item| item.result == "pass")
        && !uncovered_environment_cve_subject_tx(&mut tx, id).await?;
    // INVARIANT: An access-token attempt stores `via_agent` and a token name
    // snapshot (migration 0342), so attribution does not depend on the token
    // row that `access_token_id` references.
    let attempt_id:Uuid=sqlx::query_scalar("INSERT INTO poam_verification_attempts(poam_id,attempted_by,outcome,poam_revision,attempted_at,access_token_id,via_agent,access_token_name) VALUES($1,$2,$3,$4,$5,$6,$6::uuid IS NOT NULL,(SELECT name FROM api_access_tokens WHERE id=$6::uuid)) RETURNING id")
      .bind(id).bind(actor.user_id).bind(if accepted{"accepted"}else{"rejected"}).bind(revision).bind(now).bind(actor.access_token_id()).fetch_one(&mut *tx).await?;
    insert_verification_items(&mut tx, attempt_id, &items, now).await?;
    insert_cve_verification_items(&mut tx, attempt_id, &cve_items, now).await?;
    sqlx::query("UPDATE poam_verification_attempts SET sealed_at=$2 WHERE id=$1")
        .bind(attempt_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    let results=items.iter().map(|item|json!({"finding_id":item.finding_id,"result":item.result,"assessment_id":item.assessment_id,"waiver_id":item.waiver_id})).collect::<Vec<_>>();
    let cve_results=cve_items.iter().map(|item|json!({"cve_finding_id":item.cve_finding_id,"result":item.result,"scan_id":item.scan_id})).collect::<Vec<_>>();
    let new_revision=bump_and_audit(&mut tx,&actor,id,"verification_attempted",json!({"attempt_id":attempt_id,"outcome":if accepted{"accepted"}else{"rejected"},"items":results,"cve_items":cve_results})).await?;
    tx.commit().await?;
    Ok(
        json!({"attempt_id":attempt_id,"outcome":if accepted{"accepted"}else{"rejected"},"revision":new_revision,"items":results,"cve_items":cve_results}),
    )
}

/// Verifies and closes an awaiting-verification POA&M atomically.
///
/// Closure succeeds only when every current finding has an exact Pass or an
/// accepted applicable waiver. A rejected attempt is retained as evidence.
/// Successful closure retires active SCHEDULED dispositions with the exact
/// links and builds the completed detail before commit. Serialization and
/// deadlock failures are retried twice.
///
/// # Errors
///
/// Returns an authorization, validation, precondition, not-found, conflict, or
/// database error when the POA&M cannot be verified and closed.
pub async fn close(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    for retry in 0..3 {
        match close_once(pool, actor, id, revision, clock).await {
            Err(PoamError::Database(error)) if retry < 2 && is_serialization_failure(&error) => {
                continue;
            }
            result => return result,
        }
    }
    unreachable!()
}

async fn close_once(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    let expected_findings = poam_finding_keys(pool, id).await?;
    let expected_cve_findings = poam_cve_finding_keys(pool, id).await?;
    let result = async {
        // Keep a fresh post-lock snapshot; serializable/repeatable-read would
        // retain the snapshot from before an advisory-lock wait.
        let mut tx = pool.begin().await?;
        lock_cve_keys_tx(&mut tx, &expected_cve_findings).await?;
        for system_id in expected_findings
            .iter()
            .map(|row| row.1)
            .chain(expected_cve_findings.iter().map(|row| row.system_id))
            .collect::<BTreeSet<_>>()
        {
            crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, system_id)
                .await?;
        }
        let affected_system_ids = expected_findings
            .iter()
            .map(|row| row.1)
            .chain(expected_cve_findings.iter().map(|row| row.system_id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        lock_policy_finding_keys_for_systems_tx(&mut tx, &affected_system_ids).await?;
        lock_cve_finding_keys_tx(&mut tx, &expected_cve_findings).await?;
        let actor = current_mutating_actor_tx(&mut tx, actor).await?;
        let status = lock_mutable_poam(&mut tx, &actor, id, revision).await?;
        require_verifiable_poam_tx(&mut tx, id).await?;
        if status != "awaiting_verification" {
            return Err(PoamError::Conflict(
                "invalid_transition",
                "POA&M must be awaiting verification before close".into(),
            ));
        }
        let findings=sqlx::query_as::<_,(Uuid,Uuid,Uuid)>(r#"SELECT f.id,f.system_id,f.policy_lineage_id FROM poam_finding_links l JOIN poam_findings f ON f.id=l.finding_id
          WHERE l.poam_id=$1 AND l.retired_at IS NULL ORDER BY f.system_id,f.policy_lineage_id FOR UPDATE OF l,f"#).bind(id).fetch_all(&mut *tx).await?;
        let cve_findings=sqlx::query_as::<_,CveFindingKey>(r#"SELECT f.id,f.system_id,f.canonical_cve_id,f.canonical_package_name
          FROM poam_cve_finding_links l JOIN poam_cve_findings f ON f.id=l.cve_finding_id
          WHERE l.poam_id=$1 AND l.retired_at IS NULL
          ORDER BY f.system_id,f.canonical_cve_id,f.canonical_package_name,f.id FOR UPDATE OF l,f"#)
          .bind(id).fetch_all(&mut *tx).await?;
        if findings != expected_findings || cve_findings != expected_cve_findings {
            return Err(PoamError::Conflict(
                "concurrent_finding_change",
                "The active finding set changed; retry the request".into(),
            ));
        }
        if findings.is_empty() == cve_findings.is_empty() {
            return Err(PoamError::Validation(
                "finding_required",
                "POA&M must have exactly one active finding family".into(),
            ));
        }
        if !actor_can_access_systems_tx(
            &mut tx,
            &actor,
            &findings.iter().map(|r| r.1).chain(cve_findings.iter().map(|r| r.system_id)).collect::<Vec<_>>(),
        )
        .await?
        {
            return Err(PoamError::NotFound);
        }
        let now = clock.now();
        let items = current_verification_items_tx(&mut tx, &findings, now).await?;
        let cve_items =
            current_cve_verification_items_tx(&mut tx, &cve_findings, Some(id)).await?;
         let accepted = !uncovered_environment_cve_subject_tx(&mut tx, id).await?
             && items.iter().all(|item| closure_result_is_accepted(&item.result))
             && cve_items.iter().all(|item| item.result == "pass");
        let attempt_id:Uuid=sqlx::query_scalar("INSERT INTO poam_verification_attempts(poam_id,attempted_by,outcome,poam_revision,attempted_at,access_token_id,via_agent,access_token_name) VALUES($1,$2,$3,$4,$5,$6,$6::uuid IS NOT NULL,(SELECT name FROM api_access_tokens WHERE id=$6::uuid)) RETURNING id")
          .bind(id).bind(actor.user_id).bind(if accepted{"accepted"}else{"rejected"}).bind(revision).bind(now).bind(actor.access_token_id()).fetch_one(&mut *tx).await?;
        insert_verification_items(&mut tx, attempt_id, &items, now).await?;
        insert_cve_verification_items(&mut tx, attempt_id, &cve_items, now).await?;
        sqlx::query("UPDATE poam_verification_attempts SET sealed_at=$2 WHERE id=$1")
            .bind(attempt_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        let results=items.iter().map(|i|json!({"finding_id":i.finding_id,"result":i.result,"assessment_id":i.assessment_id,"waiver_id":i.waiver_id})).collect::<Vec<_>>();
        let cve_results=cve_items.iter().map(|i|json!({"cve_finding_id":i.cve_finding_id,"result":i.result,"scan_id":i.scan_id})).collect::<Vec<_>>();
        let verification_revision=bump_and_audit(&mut tx,&actor,id,"verification_attempted",json!({"attempt_id":attempt_id,"outcome":if accepted{"accepted"}else{"rejected"},"items":results,"cve_items":cve_results})).await?;
        if !accepted {
            tx.commit().await?;
            return Err(PoamError::Precondition(
                "closure_not_ready",
                "Every policy finding requires an accepted result and every exact CVE requires Pass".into(),
                Some(json!({"attempt_id":attempt_id,"revision":verification_revision,"items":results,"cve_items":cve_results})),
            ));
        }
        sqlx::query("UPDATE poam_finding_links SET retired_at=$2,retired_by=$3,retirement_reason=$4 WHERE poam_id=$1 AND retired_at IS NULL")
          .bind(id).bind(now).bind(actor.user_id).bind(format!("closed:{attempt_id}")).execute(&mut *tx).await?;
        sqlx::query("UPDATE poam_cve_finding_links SET retired_at=$2,retired_by=$3,retirement_reason=$4 WHERE poam_id=$1 AND retired_at IS NULL")
          .bind(id).bind(now).bind(actor.user_id).bind(format!("closed:{attempt_id}")).execute(&mut *tx).await?;
        sqlx::query(
            r#"UPDATE cve_environment_dispositions
               SET retired_at=$2,retired_by=$3,retirement_reason='poam_closed'
               WHERE poam_id=$1 AND state='scheduled' AND retired_at IS NULL"#,
        )
        .bind(id)
        .bind(now)
        .bind(actor.user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"UPDATE cve_system_dispositions
               SET retired_at=$2,retired_by=$3,retirement_reason='poam_closed'
               WHERE poam_id=$1 AND state='scheduled' AND retired_at IS NULL"#,
        )
        .bind(id)
        .bind(now)
        .bind(actor.user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE poams SET status='completed',closed_at=$2,closure_attempt_id=$3 WHERE id=$1",
        )
        .bind(id)
        .bind(now)
        .bind(attempt_id)
        .execute(&mut *tx)
        .await?;
        bump_and_audit(
            &mut tx,
            &actor,
            id,
            "closed",
            json!({"attempt_id":attempt_id,"closed_at":now}),
        )
        .await?;
        let detail = cve_poam_detail_tx(&mut tx, &actor, id, clock).await?;
        tx.commit().await?;
        Ok(detail)
    }
    .await;
    result
}

/// Reopens a completed POA&M and restores its closure finding set.
///
/// Reopening fails if another active POA&M has claimed a closure finding. For
/// environment-backed exact findings, every schedule retired by the closure
/// must have an exact environment/CVE/package closure subject. If a moved-out
/// schedule has none, reopening fails atomically rather than dropping it.
/// Current affected subjects must be covered by the closure set and no active
/// disposition can conflict. Findings without an environment
/// restore their links without creating an environment disposition. The
/// operation builds the reopened detail before commit.
///
/// # Errors
///
/// Returns an authorization, not-found, conflict, or database error when the
/// closure state cannot be restored at the supplied revision.
pub async fn reopen(
    pool: &PgPool,
    actor: &PoamActor,
    id: Uuid,
    revision: i64,
    clock: &dyn PoamClock,
) -> Result<PoamDetail, PoamError> {
    require_mutator(actor)?;
    require_visible(pool, actor, id).await?;
    let expected = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
        r#"SELECT finding.id,finding.system_id,finding.policy_lineage_id
           FROM poams poam
           JOIN poam_finding_links link ON link.poam_id=poam.id
             AND link.retirement_reason='closed:'||poam.closure_attempt_id::text
           JOIN poam_findings finding ON finding.id=link.finding_id
           WHERE poam.id=$1
           ORDER BY finding.system_id,finding.policy_lineage_id"#,
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let expected_cve = sqlx::query_as::<_, CveFindingKey>(
        r#"SELECT finding.id,finding.system_id,finding.canonical_cve_id,
                  finding.canonical_package_name
           FROM poams poam
           JOIN poam_cve_finding_links link ON link.poam_id=poam.id
             AND link.retirement_reason='closed:'||poam.closure_attempt_id::text
           JOIN poam_cve_findings finding ON finding.id=link.cve_finding_id
           WHERE poam.id=$1
           ORDER BY finding.system_id,finding.canonical_cve_id,
                    finding.canonical_package_name,finding.id"#,
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let mut tx = pool.begin().await?;
    lock_cve_keys_tx(&mut tx, &expected_cve).await?;
    for system_id in expected
        .iter()
        .map(|row| row.1)
        .chain(expected_cve.iter().map(|row| row.system_id))
        .collect::<BTreeSet<_>>()
    {
        crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, system_id).await?;
    }
    let affected_system_ids = expected
        .iter()
        .map(|row| row.1)
        .chain(expected_cve.iter().map(|row| row.system_id))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    lock_policy_finding_keys_for_systems_tx(&mut tx, &affected_system_ids).await?;
    lock_cve_finding_keys_tx(&mut tx, &expected_cve).await?;
    sqlx::query("SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&affected_system_ids)
        .execute(&mut *tx)
        .await?;
    let actor = current_mutating_actor_tx(&mut tx, actor).await?;
    let row = sqlx::query_as::<_, (i64, String, Option<Uuid>)>(
        "SELECT revision,status,closure_attempt_id FROM poams WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PoamError::NotFound)?;
    require_poam_contexts_tx(&mut tx, &actor, id).await?;
    if row.0 != revision {
        return Err(PoamError::Conflict(
            "stale_revision",
            "POA&M revision is stale".into(),
        ));
    }
    if row.1 != "completed" {
        return Err(PoamError::Conflict(
            "invalid_transition",
            "Only completed POA&M can be reopened".into(),
        ));
    }
    let attempt_id = row.2.ok_or_else(|| {
        PoamError::Database(anyhow::anyhow!("completed POA&M lacks closure attempt"))
    })?;
    let findings=sqlx::query_as::<_,(Uuid,Uuid)>("SELECT f.id,f.system_id FROM poam_finding_links l JOIN poam_findings f ON f.id=l.finding_id WHERE l.poam_id=$1 AND l.retirement_reason=$2 ORDER BY f.id FOR UPDATE OF l,f")
      .bind(id).bind(format!("closed:{attempt_id}")).fetch_all(&mut *tx).await?;
    let cve_findings=sqlx::query_as::<_,CveFindingKey>("SELECT f.id,f.system_id,f.canonical_cve_id,f.canonical_package_name FROM poam_cve_finding_links l JOIN poam_cve_findings f ON f.id=l.cve_finding_id WHERE l.poam_id=$1 AND l.retirement_reason=$2 ORDER BY f.system_id,f.canonical_cve_id,f.canonical_package_name,f.id FOR UPDATE OF l,f")
      .bind(id).bind(format!("closed:{attempt_id}")).fetch_all(&mut *tx).await?;
    let actual_ids = findings.iter().map(|row| row.0).collect::<BTreeSet<_>>();
    let expected_ids = expected.iter().map(|row| row.0).collect::<BTreeSet<_>>();
    if actual_ids != expected_ids || cve_findings != expected_cve {
        return Err(PoamError::Conflict(
            "concurrent_finding_change",
            "The closure finding set changed; retry the request".into(),
        ));
    }
    if !actor_can_access_systems_tx(
        &mut tx,
        &actor,
        &findings
            .iter()
            .map(|r| r.1)
            .chain(cve_findings.iter().map(|r| r.system_id))
            .collect::<Vec<_>>(),
    )
    .await?
    {
        return Err(PoamError::NotFound);
    }
    let claimed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM poam_finding_links WHERE finding_id=ANY($1) AND retired_at IS NULL)")
      .bind(&findings.iter().map(|r|r.0).collect::<Vec<_>>()).fetch_one(&mut *tx).await?;
    let cve_claimed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM poam_cve_finding_links WHERE cve_finding_id=ANY($1) AND retired_at IS NULL)")
      .bind(&cve_findings.iter().map(|r|r.id).collect::<Vec<_>>()).fetch_one(&mut *tx).await?;
    if claimed || cve_claimed {
        return Err(PoamError::Conflict(
            "finding_already_managed",
            "A finding is now managed by another active POA&M".into(),
        ));
    }
    let cve_environments = sqlx::query_as::<_, (Uuid, String, String, Vec<Uuid>)>(
        r#"SELECT disposition.environment_id,disposition.canonical_cve_id,
                   disposition.canonical_package_name,
                   array_agg(finding.system_id ORDER BY finding.system_id)
            FROM poams poam
            JOIN cve_environment_dispositions disposition
              ON disposition.poam_id=poam.id AND disposition.state='scheduled'
             AND disposition.retired_at=poam.closed_at
             AND disposition.retirement_reason='poam_closed'
            JOIN poam_cve_finding_links link ON link.poam_id=poam.id
             AND link.retirement_reason=$2
             AND link.canonical_cve_id=disposition.canonical_cve_id
             AND link.canonical_package_name=disposition.canonical_package_name
            JOIN poam_cve_findings finding ON finding.id=link.cve_finding_id
            JOIN systems system ON system.id=finding.system_id
             AND system.environment_id=disposition.environment_id
            WHERE poam.id=$1
            GROUP BY disposition.environment_id,disposition.canonical_cve_id,
                     disposition.canonical_package_name
            ORDER BY disposition.environment_id"#,
    )
    .bind(id)
    .bind(format!("closed:{attempt_id}"))
    .fetch_all(&mut *tx)
    .await?;
    // INVARIANT: Closure retires every scheduled disposition, including one
    // whose last link was retired earlier by environment_moved. The join above
    // can only restore schedules with a same-pair closure link still in their
    // environment. Refuse the entire reopen if any retired schedule is absent;
    // a different pair's link must never stand in for its history.
    let missing_environment_schedule: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
             SELECT 1 FROM cve_environment_dispositions disposition
             WHERE disposition.poam_id=$1 AND disposition.state='scheduled'
               AND disposition.retired_at=(SELECT closed_at FROM poams WHERE id=$1)
               AND disposition.retirement_reason='poam_closed'
               AND NOT EXISTS (
                 SELECT 1 FROM poam_cve_finding_links link
                 JOIN systems system ON system.id=link.system_id
                   AND system.environment_id=disposition.environment_id
                 WHERE link.poam_id=$1 AND link.retirement_reason=$2
                   AND link.canonical_cve_id=disposition.canonical_cve_id
                   AND link.canonical_package_name=disposition.canonical_package_name
               ))"#,
    )
    .bind(id)
    .bind(format!("closed:{attempt_id}"))
    .fetch_one(&mut *tx)
    .await?;
    if missing_environment_schedule {
        return Err(PoamError::Conflict(
            "cve_disposition_conflict",
            "A closure environment schedule has no exact restorable subject".into(),
        ));
    }
    let cve_hosts = sqlx::query_as::<_, (Uuid, String, String)>(
        r#"SELECT disposition.system_id,disposition.canonical_cve_id,
                  disposition.canonical_package_name
           FROM poams poam
           JOIN cve_system_dispositions disposition
             ON disposition.poam_id=poam.id AND disposition.state='scheduled'
            AND disposition.retired_at=poam.closed_at
            AND disposition.retirement_reason='poam_closed'
           WHERE poam.id=$1 ORDER BY disposition.system_id"#,
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    // COMPATIBILITY: Exact-CVE POA&Ms can manage systems without an
    // environment. Reopen restores their links but cannot create an
    // environment-scoped fleet disposition for them.
    for (environment_id, cve_id, package_name, expected_system_ids) in &cve_environments {
        let current_subjects = fleet_cve_subjects_tx(
            &mut tx,
            &actor,
            cve_id,
            package_name,
            Some(&[*environment_id]),
        )
        .await?;
        let current_system_ids = current_subjects
            .iter()
            .map(|subject| subject.system_id)
            .collect::<Vec<_>>();
        let overridden_system_ids = sqlx::query_scalar::<_, Uuid>(
            r#"SELECT system_id FROM cve_current_system_dispositions
               WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                 AND system_id=ANY($3) ORDER BY system_id"#,
        )
        .bind(cve_id)
        .bind(package_name)
        .bind(&current_system_ids)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect::<BTreeSet<_>>();
        // INVARIANT: Clean historical members remain linked on reopen. Only
        // current affected subjects without host overrides require coverage.
        let current_subjects = current_subjects
            .into_iter()
            .filter(|subject| !overridden_system_ids.contains(&subject.system_id))
            .map(|subject| subject.system_id)
            .collect::<BTreeSet<_>>();
        if !current_subjects
            .is_subset(&expected_system_ids.iter().copied().collect::<BTreeSet<_>>())
        {
            return Err(PoamError::Conflict(
                "cve_disposition_conflict",
                "Current exact subjects are not covered by the closure subject set".into(),
            ));
        }
        let disposition_exists: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM cve_environment_dispositions
               WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                 AND environment_id=$3 AND retired_at IS NULL)"#,
        )
        .bind(cve_id)
        .bind(package_name)
        .bind(environment_id)
        .fetch_one(&mut *tx)
        .await?;
        if disposition_exists {
            return Err(PoamError::Conflict(
                "cve_disposition_conflict",
                "A current accepted or scheduled disposition prevents restoration".into(),
            ));
        }
    }
    for (system_id, cve_id, package_name) in &cve_hosts {
        let environment_id: Option<Uuid> =
            sqlx::query_scalar("SELECT environment_id FROM systems WHERE id=$1 AND is_active")
                .bind(system_id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
        let Some(environment_id) = environment_id else {
            return Err(PoamError::Conflict(
                "cve_disposition_conflict",
                "A host closure subject is no longer active in an environment".into(),
            ));
        };
        let current = fleet_cve_subjects_tx(
            &mut tx,
            &actor,
            cve_id,
            package_name,
            Some(&[environment_id]),
        )
        .await?;
        if !current
            .iter()
            .any(|subject| subject.system_id == *system_id)
        {
            return Err(PoamError::Conflict(
                "cve_disposition_conflict",
                "The host no longer has the exact closure occurrence".into(),
            ));
        }
        let disposition_exists: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM cve_system_dispositions
               WHERE canonical_cve_id=$1 AND canonical_package_name=$2
                 AND system_id=$3 AND retired_at IS NULL)"#,
        )
        .bind(cve_id)
        .bind(package_name)
        .bind(system_id)
        .fetch_one(&mut *tx)
        .await?;
        if disposition_exists {
            return Err(PoamError::Conflict(
                "cve_disposition_conflict",
                "A current host disposition prevents restoration".into(),
            ));
        }
    }
    sqlx::query(
        "UPDATE poams SET status='in_progress',closed_at=NULL,closure_attempt_id=NULL WHERE id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if let Err(error) = sqlx::query("INSERT INTO poam_finding_links(poam_id,finding_id,linked_by) SELECT $1,finding_id,$3 FROM poam_finding_links WHERE poam_id=$1 AND retirement_reason=$2")
        .bind(id).bind(format!("closed:{attempt_id}")).bind(actor.user_id)
        .execute(&mut *tx)
        .await
    {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    if let Err(error) = sqlx::query("INSERT INTO poam_cve_finding_links(poam_id,cve_finding_id,system_id,canonical_cve_id,canonical_package_name,baseline_scan_id,baseline_scan_derivation_id,baseline_scan_completed_at,baseline_generation_snapshot_id,baseline_generation,baseline_target_store_path,baseline_occurrence_derivation_path,baseline_observed_package_version,linked_by) SELECT $1,cve_finding_id,system_id,canonical_cve_id,canonical_package_name,baseline_scan_id,baseline_scan_derivation_id,baseline_scan_completed_at,baseline_generation_snapshot_id,baseline_generation,baseline_target_store_path,baseline_occurrence_derivation_path,baseline_observed_package_version,$3 FROM poam_cve_finding_links WHERE poam_id=$1 AND retirement_reason=$2")
        .bind(id).bind(format!("closed:{attempt_id}")).bind(actor.user_id)
        .execute(&mut *tx).await
    {
        return Err(db_conflict(&error).unwrap_or_else(|| error.into()));
    }
    for (environment_id, cve_id, package_name, _) in &cve_environments {
        sqlx::query(
            r#"INSERT INTO cve_environment_dispositions(
                  canonical_cve_id,canonical_package_name,environment_id,state,
                  poam_id,scheduled_by,scheduled_at)
               VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
        )
        .bind(cve_id)
        .bind(package_name)
        .bind(environment_id)
        .bind(id)
        .bind(actor.user_id)
        .bind(clock.now())
        .execute(&mut *tx)
        .await?;
    }
    for (system_id, cve_id, package_name) in &cve_hosts {
        sqlx::query(
            r#"INSERT INTO cve_system_dispositions(
                  canonical_cve_id,canonical_package_name,system_id,state,
                  poam_id,scheduled_by,scheduled_at)
               VALUES($1,$2,$3,'scheduled',$4,$5,$6)"#,
        )
        .bind(cve_id)
        .bind(package_name)
        .bind(system_id)
        .bind(id)
        .bind(actor.user_id)
        .bind(clock.now())
        .execute(&mut *tx)
        .await?;
    }
    bump_and_audit(
        &mut tx,
        &actor,
        id,
        "reopened",
        json!({"previous_closure_attempt_id":attempt_id,"status":"in_progress"}),
    )
    .await?;
    let detail = cve_poam_detail_tx(&mut tx, &actor, id, clock).await?;
    tx.commit().await?;
    Ok(detail)
}

/// Returns aggregate POA&M dashboard counts visible to an actor.
///
/// # Errors
///
/// Returns a database error when visible aggregate counts cannot be loaded.
pub async fn dashboard(
    pool: &PgPool,
    actor: &PoamActor,
    clock: &dyn PoamClock,
) -> Result<DashboardSummary, PoamError> {
    require_browser_session(actor)?;
    Ok(poam::dashboard(pool, clock.today(), actor.is_admin, &actor.environment_ids).await?)
}
/// Returns the actor's paginated overdue and awaiting-verification watchlist.
///
/// # Errors
///
/// Returns a validation error for invalid page bounds or a database error when
/// the watchlist cannot be loaded.
pub async fn watchlist(
    pool: &PgPool,
    actor: &PoamActor,
    limit: i64,
    offset: i64,
    clock: &dyn PoamClock,
) -> Result<Page<PoamSummary>, PoamError> {
    require_browser_session(actor)?;
    let (limit, offset) = page_bounds(Some(limit), Some(offset))?;
    Ok(poam::watchlist(
        pool,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
        limit,
        offset,
    )
    .await?)
}
/// Returns POA&M and current-finding rollups for visible systems.
///
/// # Errors
///
/// Returns a validation error for invalid or excessively broad batches and a
/// database error when authoritative rollup evidence cannot be loaded.
pub async fn system_rollups(
    pool: &PgPool,
    actor: &PoamActor,
    ids: &[Uuid],
    clock: &dyn PoamClock,
) -> Result<Vec<Rollup>, PoamError> {
    require_browser_session(actor)?;
    if ids.is_empty() || ids.len() > 100 {
        return Err(PoamError::Validation(
            "invalid_batch_size",
            "Batch requests require between 1 and 100 unique ids".into(),
        ));
    }
    let mut rollups = poam::system_rollups(
        pool,
        ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let visible_system_ids = rollups
        .iter()
        .map(|rollup| rollup.scope_id)
        .collect::<Vec<_>>();
    if visible_system_ids.is_empty() {
        return Ok(rollups);
    }
    let findings=sqlx::query_as::<_,(Uuid,Uuid,Uuid)>("SELECT id,system_id,policy_lineage_id FROM poam_findings WHERE system_id=ANY($1) ORDER BY system_id,policy_lineage_id LIMIT $2")
      .bind(&visible_system_ids).bind(MAX_RESOLVER_FINDINGS as i64 + 1).fetch_all(pool).await?;
    if findings.len() > MAX_RESOLVER_FINDINGS {
        return Err(PoamError::Validation(
            "rollup_scope_too_large",
            "The requested rollup expands to too many findings".into(),
        ));
    }
    let mut tx = begin_serializable(pool).await?;
    let items = current_verification_items_tx(&mut tx, &findings, clock.now()).await?;
    tx.commit().await?;
    let managed = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT link.finding_id FROM poam_finding_links link
           JOIN poams poam ON poam.id=link.poam_id
           WHERE link.retired_at IS NULL
             AND link.finding_id IN (SELECT id FROM poam_findings WHERE system_id=ANY($3))
             AND ($1 OR poam_visible_to_environments(poam.id,$2))"#,
    )
    .bind(actor.is_admin)
    .bind(&actor.environment_ids)
    .bind(&visible_system_ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect::<BTreeSet<_>>();
    for rollup in &mut rollups {
        let failures = items
            .iter()
            .filter(|item| {
                item.system_id == rollup.scope_id
                    && item.observed_outcome.as_deref() == Some("fail")
                    && !matches!(item.result.as_str(), "stale" | "missing")
            })
            .collect::<Vec<_>>();
        rollup.open_findings = failures.len() as i64;
        rollup.on_poam_findings = failures
            .iter()
            .filter(|item| managed.contains(&item.finding_id))
            .count() as i64;
        rollup.no_poam_findings = rollup.open_findings - rollup.on_poam_findings;
    }
    Ok(rollups)
}
/// Returns POA&M and current-finding rollups for visible compliance bundles.
///
/// # Errors
///
/// Returns a validation error for invalid or excessively broad batches and a
/// database error when assignment or finding evidence cannot be loaded.
pub async fn bundle_rollups(
    pool: &PgPool,
    actor: &PoamActor,
    ids: &[Uuid],
    clock: &dyn PoamClock,
) -> Result<Vec<Rollup>, PoamError> {
    require_browser_session(actor)?;
    if ids.is_empty() || ids.len() > 100 {
        return Err(PoamError::Validation(
            "invalid_batch_size",
            "Batch requests require between 1 and 100 unique ids".into(),
        ));
    }
    let mut rollups = poam::bundle_rollups(
        pool,
        ids,
        clock.today(),
        actor.is_admin,
        &actor.environment_ids,
    )
    .await?;
    let findings=sqlx::query_as::<_,(Uuid,Uuid,Uuid)>(r#"SELECT DISTINCT finding.id,finding.system_id,finding.policy_lineage_id
      FROM poam_findings finding JOIN systems system ON system.id=finding.system_id
      JOIN compliance_bundle_assignments assignment ON assignment.active
        AND (assignment.system_id=system.id OR assignment.environment_id=system.environment_id)
      JOIN compliance_bundle_assignment_versions assignment_version ON assignment_version.id=assignment.current_version_id
      JOIN compliance_bundle_versions bundle_version ON bundle_version.id=assignment_version.bundle_version_id
      WHERE ($1 OR system.environment_id=ANY($2)) AND bundle_version.bundle_id=ANY($3)
        AND (EXISTS (SELECT 1 FROM compliance_assignment_additions addition
          JOIN deployment_policy_versions policy_version ON policy_version.id=addition.policy_version_id
          WHERE addition.assignment_version_id=assignment_version.id AND policy_version.policy_id=finding.policy_lineage_id)
        OR EXISTS (SELECT 1 FROM compliance_bundle_version_policies membership
          JOIN deployment_policy_versions policy_version ON policy_version.id=membership.policy_version_id
          WHERE membership.bundle_version_id=assignment_version.bundle_version_id AND membership.selected
            AND policy_version.policy_id=finding.policy_lineage_id
            AND NOT EXISTS (SELECT 1 FROM compliance_assignment_exclusions exclusion
              WHERE exclusion.assignment_version_id=assignment_version.id
                AND exclusion.policy_version_id=membership.policy_version_id)))
      ORDER BY finding.system_id,finding.policy_lineage_id LIMIT $4"#)
      .bind(actor.is_admin).bind(&actor.environment_ids).bind(ids).bind(MAX_RESOLVER_FINDINGS as i64 + 1).fetch_all(pool).await?;
    if findings.len() > MAX_RESOLVER_FINDINGS {
        return Err(PoamError::Validation(
            "rollup_scope_too_large",
            "The requested rollup expands to too many findings".into(),
        ));
    }
    let mut tx = begin_serializable(pool).await?;
    let items = current_verification_items_tx(&mut tx, &findings, clock.now()).await?;
    tx.commit().await?;
    let relevant_finding_ids = findings.iter().map(|row| row.0).collect::<Vec<_>>();
    let visible_poams = sqlx::query_as::<_, (Uuid, String, Option<NaiveDate>, Option<Uuid>)>(
        r#"SELECT poam.id,poam.status,poam.target_date,poam.closure_attempt_id FROM poams poam
           WHERE ($1 OR poam_visible_to_environments(poam.id,$2)) AND (
             EXISTS (SELECT 1 FROM poam_finding_links link WHERE link.poam_id=poam.id
               AND link.retired_at IS NULL AND link.finding_id=ANY($3))
             OR EXISTS (SELECT 1 FROM poam_verification_items item
               WHERE item.attempt_id=poam.closure_attempt_id AND item.bundle_ids&&$4)
             OR EXISTS (SELECT 1 FROM poam_assignment_references reference
               JOIN compliance_bundle_assignment_versions assignment_version ON assignment_version.id=reference.assignment_version_id
               JOIN compliance_bundle_versions bundle_version ON bundle_version.id=assignment_version.bundle_version_id
               WHERE reference.poam_id=poam.id AND bundle_version.bundle_id=ANY($4))
            ) ORDER BY poam.id LIMIT $5"#,
    )
    .bind(actor.is_admin)
    .bind(&actor.environment_ids)
    .bind(&relevant_finding_ids)
    .bind(ids)
    .bind(MAX_ROLLUP_POAMS + 1)
    .fetch_all(pool)
    .await?;
    if visible_poams.len() as i64 > MAX_ROLLUP_POAMS {
        return Err(PoamError::Validation(
            "rollup_scope_too_large",
            "The requested rollup expands to too many POA&Ms".into(),
        ));
    }
    let visible_ids = visible_poams.iter().map(|row| row.0).collect::<Vec<_>>();
    let active_links = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT poam_id,finding_id FROM poam_finding_links WHERE poam_id=ANY($1) AND retired_at IS NULL",
    )
    .bind(&visible_ids)
    .fetch_all(pool)
    .await?;
    let closure_bundles = sqlx::query_as::<_, (Uuid, Vec<Uuid>)>(
        r#"SELECT poam.id,ARRAY(
             SELECT DISTINCT unnest(item.bundle_ids)
             FROM poam_verification_items item
             WHERE item.attempt_id=poam.closure_attempt_id
             ORDER BY 1
           ) FROM poams poam WHERE poam.id=ANY($1)"#,
    )
    .bind(&visible_ids)
    .fetch_all(pool)
    .await?;
    let assignment_bundles = sqlx::query_as::<_, (Uuid, Vec<Uuid>)>(
        r#"SELECT reference.poam_id,array_agg(DISTINCT bundle_version.bundle_id ORDER BY bundle_version.bundle_id)
           FROM poam_assignment_references reference
           JOIN compliance_bundle_assignment_versions assignment_version
             ON assignment_version.id=reference.assignment_version_id
           JOIN compliance_bundle_versions bundle_version
             ON bundle_version.id=assignment_version.bundle_version_id
            WHERE reference.poam_id=ANY($1) GROUP BY reference.poam_id"#,
    )
    .bind(&visible_ids)
    .fetch_all(pool)
    .await?;
    let mut bundles_by_poam = HashMap::<Uuid, BTreeSet<Uuid>>::new();
    for (poam_id, finding_id) in active_links {
        if let Some(item) = items.iter().find(|item| item.finding_id == finding_id) {
            bundles_by_poam
                .entry(poam_id)
                .or_default()
                .extend(item.bundle_ids.iter().copied());
        }
    }
    for (poam_id, bundle_ids) in closure_bundles {
        bundles_by_poam
            .entry(poam_id)
            .or_default()
            .extend(bundle_ids);
    }
    for (poam_id, bundle_ids) in assignment_bundles {
        bundles_by_poam
            .entry(poam_id)
            .or_default()
            .extend(bundle_ids);
    }
    for rollup in &mut rollups {
        let matching = visible_poams.iter().filter(|poam| {
            bundles_by_poam
                .get(&poam.0)
                .is_some_and(|bundles| bundles.contains(&rollup.scope_id))
        });
        let matching = matching.collect::<Vec<_>>();
        rollup.total = matching.len() as i64;
        rollup.active = matching.iter().filter(|poam| poam.1 != "completed").count() as i64;
        rollup.overdue = matching
            .iter()
            .filter(|poam| poam.1 != "completed" && poam.2.is_some_and(|date| date < clock.today()))
            .count() as i64;
        rollup.awaiting_verification = matching
            .iter()
            .filter(|poam| poam.1 == "awaiting_verification")
            .count() as i64;
        rollup.completed = matching.iter().filter(|poam| poam.1 == "completed").count() as i64;
    }
    let managed = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT link.finding_id FROM poam_finding_links link
           JOIN poams poam ON poam.id=link.poam_id
           WHERE link.retired_at IS NULL
             AND link.finding_id=ANY($3)
             AND ($1 OR poam_visible_to_environments(poam.id,$2))"#,
    )
    .bind(actor.is_admin)
    .bind(&actor.environment_ids)
    .bind(&relevant_finding_ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect::<BTreeSet<_>>();
    for rollup in &mut rollups {
        let failures = items
            .iter()
            .filter(|item| {
                item.bundle_ids.contains(&rollup.scope_id)
                    && item.observed_outcome.as_deref() == Some("fail")
                    && !matches!(item.result.as_str(), "stale" | "missing")
            })
            .collect::<Vec<_>>();
        rollup.open_findings = failures.len() as i64;
        rollup.on_poam_findings = failures
            .iter()
            .filter(|item| managed.contains(&item.finding_id))
            .count() as i64;
        rollup.no_poam_findings = rollup.open_findings - rollup.on_poam_findings;
    }
    Ok(rollups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_read_refresh_keeps_each_bearer_audience_and_fails_closed() {
        use crate::auth::authorization::{
            API_AUDIENCE, CredentialIdentity, MCP_AUDIENCE, RestrictedGrant,
        };
        let environment = Uuid::new_v4();
        let grant = |audience: Option<&str>| {
            CredentialIdentity::Restricted(RestrictedGrant::new(
                Uuid::new_v4(),
                audience.map(str::to_owned),
                ["cves:read".to_owned(), "poams:read".to_owned()].into(),
                [environment].into(),
                Utc::now() + Duration::hours(1),
            ))
        };
        let scopes = &["cves:read", "poams:read"];
        for audience in [MCP_AUDIENCE, API_AUDIENCE] {
            let credential = grant(Some(audience));
            assert_eq!(restricted_read_audience(&credential), audience);
            // An Admin owner with no memberships still reads only the grant.
            assert_eq!(
                credential.reading_environments(
                    restricted_read_audience(&credential),
                    true,
                    Vec::new(),
                    scopes,
                    Utc::now(),
                ),
                Some(vec![environment])
            );
        }
        for unknown in [None, Some("cli")] {
            let credential = grant(unknown);
            assert_eq!(
                credential.reading_environments(
                    restricted_read_audience(&credential),
                    true,
                    Vec::new(),
                    scopes,
                    Utc::now(),
                ),
                None
            );
        }
        assert_eq!(
            restricted_read_audience(&CredentialIdentity::BrowserSession),
            MCP_AUDIENCE
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires isolated migration-backed PostgreSQL"]
    async fn retained_observations_lose_runtime_authority_after_mode_conversion(pool: PgPool) {
        use crate::models::deployment_policies::{
            AssignedPolicy, CompositePolicyConfig, CreateDeploymentPolicyRequest, DeploymentPolicy,
            PolicyCheckResult, policy_result_key,
        };
        use crate::models::evaluate_with_policies::{
            SuccessfulSystemResult, persist_evaluated_system,
        };
        use crate::queries::commits::{EvalStartOutcome, mark_commit_evaluation_started};
        use crate::queries::deployment_policies::create_deployment_policy;

        let flake: i32 = sqlx::query_scalar(
            "INSERT INTO flakes(name,repo_url) VALUES ('poam-mode','https://example.invalid/poam-mode') RETURNING id",
        ).fetch_one(&pool).await.unwrap();
        let commit: i32 = sqlx::query_scalar(
            "INSERT INTO commits(flake_id,git_commit_hash,commit_timestamp) VALUES ($1,$2,now()) RETURNING id",
        ).bind(flake).bind("a".repeat(40)).fetch_one(&pool).await.unwrap();
        let system: Uuid = sqlx::query_scalar(
            "INSERT INTO systems(hostname,public_key,is_active,flake_id,system_configuration_name,derivation)
             VALUES ('poam-mode','fixture-key',TRUE,$1,'poam-mode','poam-mode') RETURNING id",
        )
        .bind(flake)
        .fetch_one(&pool)
        .await
        .unwrap();
        let config: CompositePolicyConfig = serde_json::from_value(json!({
            "schema_version":1,"mode":"all",
            "rules":[{"id":Uuid::new_v4(),"kind":"eval_passed","config":{}}],
        }))
        .unwrap();
        let mut assigned = Vec::new();
        let mut lineages = Vec::new();
        for (kind, config, policy) in [
            (
                "require_packages",
                json!({"packages":["hello"],"strict":true}),
                DeploymentPolicy::RequirePackages {
                    packages: vec!["hello".into()],
                    strict: true,
                },
            ),
            (
                "composite",
                serde_json::to_value(&config).unwrap(),
                DeploymentPolicy::Composite { config },
            ),
        ] {
            let created = create_deployment_policy(
                &pool,
                &CreateDeploymentPolicyRequest {
                    name: format!("poam-mode-{kind}"),
                    policy_type: kind.into(),
                    config,
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let version: Uuid = sqlx::query_scalar(
                "SELECT current_draft_version_id FROM deployment_policies WHERE id=$1",
            )
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE deployment_policy_versions SET trust_state='trusted' WHERE id=$1")
                .bind(version)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO system_policies(system_id,policy_id) VALUES ($1,$2)")
                .bind(system)
                .bind(created.id)
                .execute(&pool)
                .await
                .unwrap();
            lineages.push(created.id);
            assigned.push(AssignedPolicy {
                policy_id: version,
                policy_name: created.name,
                enforcement_mode: Default::default(),
                policy,
            });
        }
        let EvalStartOutcome::Started { attempt } =
            mark_commit_evaluation_started(&pool, commit).await.unwrap()
        else {
            panic!("fixture attempt must start");
        };
        sqlx::query(
            "INSERT INTO evaluation_attempt_inventory(evaluation_attempt_id,commit_id,
                 attempt_number,configuration_names,selected_configuration_names,execution_mode)
             SELECT id,commit_id,attempt_number,ARRAY['poam-mode'],ARRAY['poam-mode'],'native'
             FROM evaluation_attempts WHERE commit_id=$1 AND attempt_number=$2",
        )
        .bind(commit)
        .bind(attempt)
        .execute(&pool)
        .await
        .unwrap();
        crate::services::composite_enforcement::initialize_eval_passed_attempt(
            &pool,
            commit,
            attempt,
            &BTreeMap::from([("poam-mode".into(), assigned.clone())]),
        )
        .await
        .unwrap();
        let result = SuccessfulSystemResult {
            system_name: "poam-mode".into(),
            derivation_target: "flake#nixosConfigurations.poam-mode".into(),
            drv_path: format!("/nix/store/{}-poam-mode.drv", "a".repeat(32)),
            expected_store_path: Some(format!("/nix/store/{}-poam-mode", "b".repeat(32))),
            cf_agent_enabled: Some(true),
            build_eligible: true,
        };
        let check = PolicyCheckResult::from_assigned(
            result.system_name.clone(),
            &json!({
                "cfAgentEnabled":true,
                policy_result_key(&assigned[0].policy_id):true,
            }),
            &assigned,
        )
        .unwrap();
        persist_evaluated_system(&pool, commit, attempt, &result, &check, &assigned)
            .await
            .unwrap();
        sqlx::query("INSERT INTO system_states(hostname,store_path,change_reason) VALUES ('poam-mode',$1,'startup')")
            .bind(&result.expected_store_path).execute(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        lock_assessment_finding_key_tx(&mut tx, (system, lineages[0]))
            .await
            .unwrap();
        let legacy_finding: Uuid = sqlx::query_scalar(
            "INSERT INTO poam_findings(system_id,policy_lineage_id) VALUES ($1,$2)
             ON CONFLICT(system_id,policy_lineage_id) DO UPDATE SET system_id=EXCLUDED.system_id RETURNING id",
        ).bind(system).bind(lineages[0]).fetch_one(&mut *tx).await.unwrap();
        let assessment: Uuid = sqlx::query_scalar("SELECT id FROM composite_policy_assessments WHERE system_id=$1 AND policy_lineage_id=$2")
            .bind(system).bind(lineages[1]).fetch_one(&mut *tx).await.unwrap();
        let context = assessment_context_tx(&mut tx, assessment)
            .await
            .unwrap()
            .unwrap();
        let findings = vec![
            (legacy_finding, system, lineages[0]),
            (context.finding_id, system, lineages[1]),
        ];
        let actor = PoamActor {
            credential: crate::auth::authorization::CredentialIdentity::BrowserSession,
            user_id: Uuid::new_v4(),
            identifier: "fixture".into(),
            is_admin: true,
            can_mutate: true,
            environment_ids: vec![],
            request_origin: None,
        };
        let resolved = resolve_systems_effective_policies_in_tx(&mut tx, &[system])
            .await
            .unwrap();
        let legacy = current_legacy_observations_tx(&mut tx, &findings, &resolved)
            .await
            .unwrap();
        let reference = FindingObservationReference {
            source: FindingObservationSource::NixPolicyResult,
            source_id: legacy[&(system, lineages[0])].derivation_id.to_string(),
            policy_version_id: assigned[0].policy_id,
            token: legacy[&(system, lineages[0])].observation_token.clone(),
        };
        legacy_finding_action_context_tx(&mut tx, &actor, legacy_finding, &reference)
            .await
            .unwrap();
        validate_current_assessment_tx(&mut tx, &context)
            .await
            .unwrap();
        let current = current_verification_items_tx(&mut tx, &findings, Utc::now())
            .await
            .unwrap();
        assert!(
            current
                .iter()
                .all(|item| closure_result_is_accepted(&item.result))
        );
        for mode in ["external", "reference"] {
            sqlx::query("UPDATE systems SET management_mode=$2,public_key=NULL WHERE id=$1")
                .bind(system)
                .bind(mode)
                .execute(&mut *tx)
                .await
                .unwrap();
            assert!(matches!(
                legacy_finding_action_context_tx(&mut tx, &actor, legacy_finding, &reference).await,
                Err(PoamError::Precondition("stale_finding", _, _))
            ));
            assert!(matches!(
                validate_current_assessment_tx(&mut tx, &context).await,
                Err(PoamError::Precondition("stale_finding", _, _))
            ));
            assert!(
                current_legacy_observations_tx(&mut tx, &findings, &resolved)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let items = current_verification_items_tx(&mut tx, &findings, Utc::now())
                .await
                .unwrap();
            assert!(
                items
                    .iter()
                    .all(|item| !closure_result_is_accepted(&item.result)),
                "{mode}"
            );
            assert!(
                observation_snapshot_tx(&mut tx, assessment)
                    .await
                    .unwrap()
                    .is_some(),
                "configuration assessment remains readable evidence"
            );
            sqlx::query("UPDATE systems SET management_mode='managed',public_key=$2 WHERE id=$1")
                .bind(system)
                .bind(crate::test_utils::crypto::test_public_key_base64().1)
                .execute(&mut *tx)
                .await
                .unwrap();
            assert!(matches!(
                legacy_finding_action_context_tx(&mut tx, &actor, legacy_finding, &reference).await,
                Err(PoamError::Precondition("stale_finding", _, _))
            ));
            assert!(matches!(
                validate_current_assessment_tx(&mut tx, &context).await,
                Err(PoamError::Precondition("stale_finding", _, _))
            ));
            let items = current_verification_items_tx(&mut tx, &findings, Utc::now())
                .await
                .unwrap();
            assert!(
                items
                    .iter()
                    .all(|item| !closure_result_is_accepted(&item.result)),
                "{mode} re-enrollment cannot restore retained closure authority"
            );
        }
        tx.rollback().await.unwrap();
    }

    struct FixedClock(DateTime<Utc>);
    impl PoamClock for FixedClock {
        fn now(&self) -> DateTime<Utc> {
            self.0
        }
    }
    #[test]
    fn defaults_and_overdue_boundaries_use_server_clock() {
        let clock = FixedClock(
            DateTime::parse_from_rfc3339("2026-08-26T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        assert_eq!(
            [14, 28, 35, 49, 56].map(|d| clock.today() + Duration::days(d)),
            [
                NaiveDate::from_ymd_opt(2026, 9, 9).unwrap(),
                NaiveDate::from_ymd_opt(2026, 9, 23).unwrap(),
                NaiveDate::from_ymd_opt(2026, 9, 30).unwrap(),
                NaiveDate::from_ymd_opt(2026, 10, 14).unwrap(),
                NaiveDate::from_ymd_opt(2026, 10, 21).unwrap()
            ]
        );
        assert!(!(clock.today() < clock.today()));
        assert!(clock.today() - Duration::days(1) < clock.today());
    }
    #[test]
    fn generic_transition_matrix_excludes_completion() {
        let statuses = [
            ("open", PoamStatus::Open),
            ("in_progress", PoamStatus::InProgress),
            ("blocked", PoamStatus::Blocked),
            ("awaiting_verification", PoamStatus::AwaitingVerification),
            ("completed", PoamStatus::Completed),
        ];
        let allowed = [
            ("open", "in_progress"),
            ("open", "blocked"),
            ("open", "awaiting_verification"),
            ("in_progress", "open"),
            ("in_progress", "blocked"),
            ("in_progress", "awaiting_verification"),
            ("blocked", "open"),
            ("blocked", "in_progress"),
            ("blocked", "awaiting_verification"),
            ("awaiting_verification", "in_progress"),
            ("awaiting_verification", "blocked"),
        ];
        for (from, _) in statuses {
            for (to_name, to) in statuses {
                assert_eq!(
                    transition_allowed(from, to),
                    allowed.contains(&(from, to_name)),
                    "unexpected transition result for {from} -> {to_name}"
                );
            }
        }
    }

    #[test]
    fn closure_outcome_mapping_is_explicitly_fail_closed() {
        for accepted in ["pass", "waiver"] {
            assert!(closure_result_is_accepted(accepted), "{accepted}");
        }
        for rejected in [
            "fail",
            "error",
            "not_checked",
            "missing",
            "stale",
            "unknown",
            "warn",
            "not_applicable",
            "future_outcome",
        ] {
            assert!(!closure_result_is_accepted(rejected), "{rejected}");
        }
    }
}
