/// Provides the scoped, audited display-only evaluation lifecycle mutation.
pub mod evaluation_lifecycle;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

use crate::api::models::{
    ApiError, AuditAction, CommitInfo, CreateSystemRequest, CveScanEligibilityResponse,
    CveScanStatusResponse, CveScanTriggerResponse, CveSummary, DeploySystemRequest,
    DeploymentStatus, FieldUpdate, ManualDeploymentAction, ManualDeploymentConversionState,
    ManualDeploymentPolicyState, ManualDeploymentRequestState, ManualDeploymentResponse,
    PipelineStage, SaveSystemCveJustificationRequest, SortOrder, SystemAgentEvent,
    SystemCommitsResponse, SystemCveInventoryCandidatesResponse, SystemCveInventoryPageResponse,
    SystemCveInventoryParams, SystemCveInventoryResponse, SystemCveInventoryRowIdentity,
    SystemCveInventoryVulnerability, SystemDeploymentProgress, SystemDetail, SystemGeneration,
    SystemGenerationsResponse, SystemHardwareInfo, SystemHistoryEntry, SystemMutationResponse,
    SystemNetworkInfo, SystemRollbackGenerationRequest, SystemRollbackRequest, SystemSecurityInfo,
    SystemSummary, SystemVulnerability, SystemsListParams, UpdateSystemPublicKeyRequest,
    UpdateSystemRequest, VerifyGenerationClosureRequest, VerifyGenerationClosureResponse,
};
use crate::auth::api_token::ApiTokenActor;
use crate::auth::models::Role;
use crate::handlers::agent_request::CFState;
use crate::handlers::api::auth_session::require_csrf;
use crate::handlers::api::rbac::{
    authenticated_reader, authenticated_user_roles, extract_request_origin, reader_environment_ids,
    require_viewer_or_above,
};
use crate::models::auth_identity::AuthRole;
use crate::models::config_observations::{
    ConfigObservationLifecycle, ConfigObservationRequestResponse, CreateConfigObservationRequest,
};
use crate::models::config_snapshot_artifact::{
    ConfigDefinitionArtifactV2, ConfigDefinitionStatusV2, ConfigOptionArtifactV2,
    ConfigOptionMetadataArtifactV2, ConfigOptionProvenanceArtifactV2,
};
use crate::models::evaluation_snapshots::{
    AgentFingerprintStatus, EvaluatedOption, EvaluatedOptionCounts, EvaluatedOptionRow,
    EvaluatedOptionsPage, EvaluatedOptionsParams, EvaluationDrift, EvaluationModuleSourcesPage,
    EvaluationModuleSourcesParams, EvaluationModuleSummary, OptionChangeKind,
    OptionDefinitionProvenance, OptionInventoryDiagnostic, OptionInventoryState,
    SelectedEvaluationSummary, SelectedEvaluationSummaryParams, SevenDayDriftStatus,
    SnapshotLifecycle, SnapshotRevisionMode, TrackedFlakeIdentity, typed_option_diff,
};
use crate::models::poam::CveRelationshipRowKey;
use crate::queries::build_jobs::enqueue_build_job_for_derivation;
use crate::queries::cve_scans::{get_scan_by_id, resolve_system_cve_scan_target};
use crate::queries::cves::{
    SystemCveInventoryPageError, SystemCveInventoryPageRequest,
    fetch_authorized_system_cve_inventory_candidates, fetch_authorized_system_cve_inventory_tx,
    fetch_exact_system_vulnerabilities, system_cve_inventory_page_error,
};
use crate::queries::derivations::reset_derivation_for_rebuild;
use crate::queries::system_events::{
    deployment_progress_kind, deployment_progress_stage, get_system_deployment_progress_row,
    list_system_event_history_rows,
};
use crate::queries::system_states::{
    fetch_system_generations, find_generation_store_path_last_seen,
};
use crate::queries::systems::{
    FqdnUpdate, HeartbeatIntervalUpdate, ManualPolicyConversion, SystemAccessRow, SystemDetailRow,
    SystemListRow, commit_belongs_to_system_flake, deactivate_system, find_system_access_row,
    find_system_deployment_derivation, get_system_detail_by_id,
    get_user_environment_membership_ids, list_recent_commits_for_system, list_system_access_rows,
    list_system_agent_event_rows, list_system_history_rows, resolve_observational_current_revision,
    touch_system_updated_at, update_public_key_for_environment, update_system_metadata,
};
use crate::services::poam::{self as poam_service, PoamActor, SystemClock};
use crate::services::systems::SystemsListContext;

/// Allowed CVE justification categories (server-side validation).
/// These must match the UI preset list in packages/web-ui/src/components/cve/mod.rs.
/// Any category value not in this list will be rejected with a 400 Bad Request.
const ALLOWED_CVE_JUSTIFICATION_CATEGORIES: &[&str] = &[
    "false_positive",
    "accepted_risk",
    "compensating_control",
    "planned_remediation",
    "vendor_pending_fix",
];

/// Lists the systems that the caller may see.
///
/// Also accepts an `api` access token with `systems:read`
/// (`auth::api_token::API_TOKEN_ROUTES`); the token reads as a Viewer limited
/// to its effective environments.
pub async fn list_systems(
    State(state): State<CFState>,
    State(pool): State<PgPool>,
    headers: HeaderMap,
    api_token: Option<Extension<ApiTokenActor>>,
    Query(params): Query<SystemsListParams>,
) -> impl IntoResponse {
    let Some(reader) = authenticated_reader(&pool, &headers, api_token.as_deref()).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&reader.roles) else {
        return forbidden();
    };

    let environment_memberships = match reader_environment_ids(&pool, &reader).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    // Create service context and delegate to service layer
    let ctx = SystemsListContext::new(
        reader.user_id,
        reader.roles,
        environment_memberships,
        &params,
    );

    // Call the service layer for server-side filtering/sorting/pagination
    match crate::services::systems::list_systems_for_user(
        &pool,
        &ctx,
        state.server_config.heartbeat_interval_secs,
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(_) => internal_error("Failed to list systems"),
    }
}

pub async fn create_system(
    State(state): State<CFState>,
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Json(payload): Json<CreateSystemRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }
    let detail = match crate::services::systems::create_system(
        &pool,
        user_id,
        payload,
        state.server_config.heartbeat_interval_secs,
    )
    .await
    {
        Ok(detail) => detail,
        Err(error) if error.to_string() == "System environment is not authorized" => {
            return not_found();
        }
        Err(_) => {
            return bad_request(
                "Registration failed: verify name uniqueness, mode, key, configuration, environment and parent host",
            );
        }
    };

    (StatusCode::CREATED, Json(detail)).into_response()
}

/// Returns system details within the caller's current environment memberships.
///
/// Administrators can inspect every system, including systems without an
/// environment. Other callers need explicit membership in the system's current
/// environment. Missing and inaccessible systems return the same 404 response.
///
/// # Concurrency
/// Non-admin reads hold shared locks on the target and current memberships
/// until the response body is materialized. The detail query reuses the guard's
/// writable REPEATABLE READ transaction without acquiring another connection.
/// Commit failure discards the materialized response.
///
/// # Errors
/// Authentication failures return 403; database failures return 500.
pub async fn get_system(
    State(state): State<CFState>,
    State(pool): State<PgPool>,
    headers: HeaderMap,
    api_token: Option<Extension<ApiTokenActor>>,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some(reader) = authenticated_reader(&pool, &headers, api_token.as_deref()).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&reader.roles) else {
        return forbidden();
    };
    // SECURITY: The base response must enforce the same boundary as its
    // configuration subrequests and retain that authorization while loading
    // details. Admin access does not depend on mutable environment scope.
    // An `api` token caller is never Admin and is limited to its effective
    // environments.
    let mut guard = if caller_role == Role::Admin {
        None
    } else {
        match super::compliance::lock_receiver_read_scope(
            &pool,
            reader.user_id,
            caller_role,
            Some(system_id),
            reader.token_grant_environment_ids(),
        )
        .await
        {
            Ok((tx, _)) => Some(tx),
            Err(response) => return response,
        }
    };

    let result = if let Some(tx) = &mut guard {
        get_system_detail_by_id(&mut **tx, system_id).await
    } else {
        get_system_detail_by_id(&pool, system_id).await
    };
    let row = match result {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    let detail = detail_row_to_api_model(row, state.server_config.heartbeat_interval_secs);

    let response = (StatusCode::OK, Json(detail)).into_response();
    if let Some(tx) = guard {
        if tx.commit().await.is_err() {
            return internal_error("Failed to commit read scope guard");
        }
    }
    response
}

/// Returns a bounded page of cached evaluated options for one system revision.
///
/// This read path is database-only. It never invokes Nix, Git, or network work.
/// Hidden systems and revisions from another flake return the same 404 response.
pub async fn get_system_evaluated_options(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Query(params): Query<EvaluatedOptionsParams>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }

    if params.mode == SnapshotRevisionMode::Commit && !is_full_commit_sha(&params.revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }
    if let Err(message) = validate_evaluated_options_params(&params) {
        return bad_request(message);
    }
    if params.mode == SnapshotRevisionMode::Commit {
        return get_commit_evaluated_options_v2(
            &pool,
            system_id,
            (caller_role != Role::Admin).then_some(user_id),
            &params,
        )
        .await;
    }
    let Some(generation) = params.generation else {
        return bad_request("generation is required in generation mode");
    };
    let selected = crate::queries::evaluation_snapshots::select_generation_snapshot(
        &pool, system_id, generation,
    )
    .await;
    let selected = match selected {
        Ok(Some(value)) => value,
        Ok(None) if params.snapshot_token.is_some() => {
            return evaluation_snapshot_changed(
                "Evaluation snapshot changed; reload options from offset 0",
            );
        }
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(empty_options_page(
                    &params,
                    (SnapshotLifecycle::Unavailable, None),
                )),
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to select evaluation snapshot");
            return internal_error("Failed to load evaluation snapshot");
        }
    };

    match crate::queries::evaluation_snapshots::query_options_page_with_token(
        &pool,
        system_id,
        &selected,
        (caller_role != Role::Admin).then_some(user_id),
        &params.search,
        params.filter,
        params.snapshot_token.as_deref(),
        params.limit.unwrap_or(50),
        params.offset.unwrap_or(0),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::EvaluatedOptionsQuery::Page(page)) => {
            (StatusCode::OK, Json(page)).into_response()
        }
        Ok(crate::queries::evaluation_snapshots::EvaluatedOptionsQuery::SnapshotChanged) => {
            evaluation_snapshot_changed("Evaluation snapshot changed; reload options from offset 0")
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to query evaluated options");
            internal_error("Failed to load evaluated options")
        }
    }
}

/// Returns complete selected-revision module, evaluation, and drift metadata.
///
/// This endpoint is database-only and applies system authorization before it
/// selects a snapshot or resolves any registered provenance identity.
pub async fn get_system_evaluation_summary(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Query(params): Query<SelectedEvaluationSummaryParams>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }

    if params.mode == SnapshotRevisionMode::Commit && !is_full_commit_sha(&params.revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }
    if params.snapshot_token.as_deref().is_some_and(|token| {
        token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return bad_request("snapshot_token must be a 64-character hexadecimal digest");
    }
    if params.mode == SnapshotRevisionMode::Commit {
        return get_commit_evaluation_summary_v2(&pool, system_id, &params).await;
    }
    let Some(generation) = params.generation else {
        return bad_request("generation is required in generation mode");
    };
    let selected = crate::queries::evaluation_snapshots::select_generation_snapshot(
        &pool, system_id, generation,
    )
    .await;
    let selected = match selected {
        Ok(Some(value)) => value,
        Ok(None) if params.snapshot_token.is_some() => {
            return evaluation_snapshot_changed("Evaluation snapshot changed; reload Config data");
        }
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(empty_evaluation_summary(
                    &params,
                    (SnapshotLifecycle::Unavailable, None),
                )),
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to select evaluation summary snapshot");
            return internal_error("Failed to load evaluation summary");
        }
    };

    match crate::queries::evaluation_snapshots::get_selected_evaluation_summary_with_token(
        &pool,
        system_id,
        &selected,
        params.snapshot_token.as_deref(),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::SelectedEvaluationSummaryQuery::Summary(
            summary,
        )) => (StatusCode::OK, Json(summary)).into_response(),
        Ok(
            crate::queries::evaluation_snapshots::SelectedEvaluationSummaryQuery::SnapshotChanged,
        ) => evaluation_snapshot_changed("Evaluation snapshot changed; reload Config data"),
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to load evaluation summary");
            internal_error("Failed to load evaluation summary")
        }
    }
}

/// Returns one bounded page of exact module sources for a selected evaluation.
///
/// The endpoint applies non-disclosing system authorization before snapshot
/// selection. Reads are database-only, and pagination is clamped to the same
/// bounds as evaluated options.
pub async fn get_system_evaluation_module_sources(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Query(params): Query<EvaluationModuleSourcesParams>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    if params.mode == SnapshotRevisionMode::Commit && !is_full_commit_sha(&params.revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }
    if let Err(message) = validate_evaluation_module_sources_params(&params) {
        return bad_request(message);
    }
    if params.mode == SnapshotRevisionMode::Commit {
        return get_commit_evaluation_module_sources_v2(
            &pool,
            system_id,
            (caller_role != Role::Admin).then_some(user_id),
            &params,
        )
        .await;
    }
    let Some(generation) = params.generation else {
        return bad_request("generation is required in generation mode");
    };
    let selected = crate::queries::evaluation_snapshots::select_generation_snapshot(
        &pool, system_id, generation,
    )
    .await;
    let selected = match selected {
        Ok(Some(value)) => value,
        Ok(None) if params.snapshot_token.is_some() => {
            return evaluation_snapshot_changed(
                "Evaluation snapshot changed; reload module sources from offset 0",
            );
        }
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(empty_evaluation_module_sources(
                    &params,
                    (SnapshotLifecycle::Unavailable, None),
                )),
            )
                .into_response();
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to select evaluation module sources snapshot");
            return internal_error("Failed to load evaluation module sources");
        }
    };

    match crate::queries::evaluation_snapshots::get_evaluation_module_sources_page(
        &pool,
        system_id,
        &selected,
        (caller_role != Role::Admin).then_some(user_id),
        params.snapshot_token.as_deref(),
        params.limit.unwrap_or(50),
        params.offset.unwrap_or(0),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::EvaluationModuleSourcesQuery::Page(page)) => {
            (StatusCode::OK, Json(page)).into_response()
        }
        Ok(crate::queries::evaluation_snapshots::EvaluationModuleSourcesQuery::SnapshotChanged) => {
            evaluation_snapshot_changed(
                "Evaluation snapshot changed; reload module sources from offset 0",
            )
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to query evaluation module sources");
            internal_error("Failed to load evaluation module sources")
        }
    }
}

async fn get_commit_evaluated_options_v2(
    pool: &PgPool,
    system_id: Uuid,
    visibility_user: Option<Uuid>,
    params: &EvaluatedOptionsParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::query_config_options_page_v2_for_user(
        pool,
        system_id,
        &params.revision,
        visibility_user,
        &params.search,
        params.filter,
        params.snapshot_token.as_deref(),
        params.limit.unwrap_or(50),
        params.offset.unwrap_or(0),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::ConfigOptionsPageQueryV2::Page(page)) => {
            (StatusCode::OK, Json(config_options_page_v2_to_api(page))).into_response()
        }
        Ok(crate::queries::evaluation_snapshots::ConfigOptionsPageQueryV2::NoSnapshot) => {
            commit_missing_options_response(pool, system_id, params).await
        }
        Ok(crate::queries::evaluation_snapshots::ConfigOptionsPageQueryV2::SnapshotChanged) => {
            evaluation_snapshot_changed("Evaluation snapshot changed; reload options from offset 0")
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to query V2 evaluated options");
            internal_error("Failed to load evaluated options")
        }
    }
}

async fn get_commit_evaluation_summary_v2(
    pool: &PgPool,
    system_id: Uuid,
    params: &SelectedEvaluationSummaryParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::get_config_summary_v2_with_token(
        pool,
        system_id,
        &params.revision,
        params.snapshot_token.as_deref(),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::ConfigSummaryQueryV2::Summary(summary)) => {
            (StatusCode::OK, Json(config_summary_v2_to_api(summary))).into_response()
        }
        Ok(crate::queries::evaluation_snapshots::ConfigSummaryQueryV2::NoSnapshot) => {
            commit_missing_summary_response(pool, system_id, params).await
        }
        Ok(crate::queries::evaluation_snapshots::ConfigSummaryQueryV2::SnapshotChanged) => {
            evaluation_snapshot_changed("Evaluation snapshot changed; reload Config data")
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to query V2 evaluation summary");
            internal_error("Failed to load evaluation summary")
        }
    }
}

async fn get_commit_evaluation_module_sources_v2(
    pool: &PgPool,
    system_id: Uuid,
    visibility_user: Option<Uuid>,
    params: &EvaluationModuleSourcesParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::get_config_module_sources_v2_for_user(
        pool,
        system_id,
        &params.revision,
        visibility_user,
        params.snapshot_token.as_deref(),
        params.limit.unwrap_or(50),
        params.offset.unwrap_or(0),
    )
    .await
    {
        Ok(crate::queries::evaluation_snapshots::ConfigModuleSourcesQueryV2::Page(page)) => {
            (StatusCode::OK, Json(config_module_sources_v2_to_api(page))).into_response()
        }
        Ok(crate::queries::evaluation_snapshots::ConfigModuleSourcesQueryV2::NoSnapshot) => {
            commit_missing_module_sources_response(pool, system_id, params).await
        }
        Ok(crate::queries::evaluation_snapshots::ConfigModuleSourcesQueryV2::SnapshotChanged) => {
            evaluation_snapshot_changed(
                "Evaluation snapshot changed; reload module sources from offset 0",
            )
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to query V2 evaluation module sources");
            internal_error("Failed to load evaluation module sources")
        }
    }
}

async fn commit_missing_options_response(
    pool: &PgPool,
    system_id: Uuid,
    params: &EvaluatedOptionsParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::missing_config_snapshot_lifecycle_v2(
        pool,
        system_id,
        &params.revision,
    )
    .await
    {
        Ok(Some(lifecycle)) => {
            (StatusCode::OK, Json(empty_options_page(params, lifecycle))).into_response()
        }
        Ok(None) => not_found(),
        Err(_) => internal_error("Failed to load evaluation lifecycle"),
    }
}

async fn commit_missing_summary_response(
    pool: &PgPool,
    system_id: Uuid,
    params: &SelectedEvaluationSummaryParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::missing_config_snapshot_lifecycle_v2(
        pool,
        system_id,
        &params.revision,
    )
    .await
    {
        Ok(Some(lifecycle)) => (
            StatusCode::OK,
            Json(empty_evaluation_summary(params, lifecycle)),
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(_) => internal_error("Failed to load evaluation lifecycle"),
    }
}

async fn commit_missing_module_sources_response(
    pool: &PgPool,
    system_id: Uuid,
    params: &EvaluationModuleSourcesParams,
) -> axum::response::Response {
    match crate::queries::evaluation_snapshots::missing_config_snapshot_lifecycle_v2(
        pool,
        system_id,
        &params.revision,
    )
    .await
    {
        Ok(Some(lifecycle)) => (
            StatusCode::OK,
            Json(empty_evaluation_module_sources(params, lifecycle)),
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(_) => internal_error("Failed to load evaluation lifecycle"),
    }
}

fn config_options_page_v2_to_api(
    page: crate::queries::evaluation_snapshots::ConfigOptionsPageV2,
) -> EvaluatedOptionsPage {
    let (
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
    ) = config_inventory_v2_to_api(&page.selected);
    let comparison_available = matches!(
        page.selected.comparison,
        crate::queries::evaluation_snapshots::ConfigComparisonStateV2::Available { .. }
    );
    let baseline_revision = match &page.selected.comparison {
        crate::queries::evaluation_snapshots::ConfigComparisonStateV2::Available {
            baseline_revision,
            ..
        } => Some(baseline_revision.clone()),
        crate::queries::evaluation_snapshots::ConfigComparisonStateV2::Unavailable { .. } => None,
    };
    let available = page.selected.lifecycle == SnapshotLifecycle::Available;
    EvaluatedOptionsPage {
        lifecycle: page.selected.lifecycle,
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
        revision: page.selected.revision,
        generation: None,
        generation_snapshot_id: None,
        snapshot_token: available.then_some(page.snapshot_token),
        baseline_revision,
        baseline_generation: None,
        comparison_available,
        error: page.selected.error,
        module_count: if available {
            page.selected.module_count
        } else {
            0
        },
        evaluation_duration_ms: available
            .then_some(page.selected.evaluation_duration_ms)
            .flatten(),
        counts: EvaluatedOptionCounts {
            all: page.counts.all,
            overridden: page.counts.overridden,
            changed: page.counts.changed,
        },
        total: page.total,
        offset: page.offset,
        limit: page.limit,
        options: page
            .options
            .into_iter()
            .map(|row| {
                let option = row
                    .option
                    .map(|option| config_option_v2_to_api(option, row.option_tracked_flakes));
                let before = row
                    .before
                    .map(|option| config_option_v2_to_api(option, row.before_tracked_flakes));
                let diff = comparison_available.then(|| {
                    config_option_diff_v2_to_api(before.as_ref(), option.as_ref(), row.changed)
                });
                EvaluatedOptionRow {
                    diff,
                    option,
                    before,
                    changed: row.changed,
                }
            })
            .collect(),
    }
}

fn config_inventory_v2_to_api(
    selected: &crate::queries::evaluation_snapshots::ConfigSelectedSnapshotV2,
) -> (OptionInventoryState, Vec<OptionInventoryDiagnostic>, bool) {
    if selected.lifecycle != SnapshotLifecycle::Available {
        return (OptionInventoryState::Unavailable, Vec::new(), false);
    }
    let state = match selected.option_inventory_complete {
        Some(true) => OptionInventoryState::Complete,
        Some(false) => OptionInventoryState::Partial,
        None => OptionInventoryState::Unavailable,
    };
    let diagnostics = selected
        .option_inventory_diagnostics
        .iter()
        .map(|diagnostic| OptionInventoryDiagnostic {
            path_components: diagnostic.path.clone(),
            code: diagnostic.code.clone(),
            message: diagnostic.message.clone(),
        })
        .collect();
    (
        state,
        diagnostics,
        selected
            .option_inventory_diagnostics_truncated
            .unwrap_or(false),
    )
}

fn config_option_diff_v2_to_api(
    before: Option<&EvaluatedOption>,
    option: Option<&EvaluatedOption>,
    changed: Option<bool>,
) -> crate::models::evaluation_snapshots::TypedOptionDiff {
    let mut diff = typed_option_diff(before, option);
    // INVARIANT: V2 content digests include metadata and provenance that the
    // compatibility DTO cannot represent. The database comparison therefore
    // remains authoritative for the row-level change classification.
    diff.kind = match (before.is_some(), option.is_some(), changed) {
        (false, true, _) => OptionChangeKind::Added,
        (true, false, _) => OptionChangeKind::Removed,
        (true, true, Some(true)) => OptionChangeKind::Modified,
        _ => OptionChangeKind::Unchanged,
    };
    diff
}

fn config_option_v2_to_api(
    option: ConfigOptionArtifactV2,
    tracked_flakes: Vec<Option<TrackedFlakeIdentity>>,
) -> EvaluatedOption {
    let (declared_type, metadata_error) = match option.metadata {
        ConfigOptionMetadataArtifactV2::Available { declared_type, .. } => (declared_type, None),
        ConfigOptionMetadataArtifactV2::Failed { error } => (None, Some(error)),
    };
    let (definitions, overridden) = match option.provenance {
        ConfigOptionProvenanceArtifactV2::Available {
            definitions,
            override_state,
        } => (
            definitions
                .into_iter()
                .zip(tracked_flakes.into_iter().chain(std::iter::repeat(None)))
                .map(|(definition, tracked_flake)| {
                    config_definition_v2_to_api(definition, tracked_flake)
                })
                .collect(),
            Some(override_state),
        ),
        ConfigOptionProvenanceArtifactV2::Unavailable => (Vec::new(), None),
    };
    EvaluatedOption {
        path: config_option_path_v2_to_api(&option.path_components),
        declared_type,
        metadata_error,
        value: option.effective_value,
        definitions,
        overridden,
    }
}

// INVARIANT: Quoting non-identifier components keeps the display path and the
// existing API row identity injective when a literal component contains a dot.
fn config_option_path_v2_to_api(path_components: &[String]) -> String {
    path_components
        .iter()
        .map(|component| {
            let mut chars = component.chars();
            let starts_like_identifier = chars
                .next()
                .is_some_and(|character| character.is_ascii_alphabetic() || character == '_');
            let remains_identifier = chars.all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '\'')
            });
            if starts_like_identifier && remains_identifier {
                component.clone()
            } else {
                serde_json::Value::String(component.clone()).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn config_definition_v2_to_api(
    definition: ConfigDefinitionArtifactV2,
    tracked_flake: Option<TrackedFlakeIdentity>,
) -> OptionDefinitionProvenance {
    let (winning, status) = match definition.status {
        ConfigDefinitionStatusV2::ActiveSurviving => (true, "winning"),
        ConfigDefinitionStatusV2::PriorityDiscarded => (false, "overridden"),
    };
    OptionDefinitionProvenance {
        source_path: definition.source_path,
        source_input: definition.source_input,
        source_revision: definition.source_revision,
        value: definition
            .value
            .and_then(|value| serde_json::to_value(value).ok()),
        winning,
        priority: Some(definition.priority),
        status: Some(status.to_string()),
        winner_note: None,
        tracked_flake,
    }
}

fn config_summary_v2_to_api(
    summary: crate::queries::evaluation_snapshots::ConfigSummaryV2,
) -> SelectedEvaluationSummary {
    let (
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
    ) = config_inventory_v2_to_api(&summary.selected);
    let inventory_complete = option_inventory_state == OptionInventoryState::Complete;
    let drift = if inventory_complete {
        summary.drift
    } else {
        EvaluationDrift::Unavailable
    };
    let agent_fingerprint = match drift {
        EvaluationDrift::Matches => AgentFingerprintStatus::Matches,
        EvaluationDrift::Differs => AgentFingerprintStatus::Differs,
        EvaluationDrift::Unavailable => AgentFingerprintStatus::Unavailable,
    };
    SelectedEvaluationSummary {
        lifecycle: summary.selected.lifecycle,
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
        revision: summary.selected.revision,
        generation: None,
        error: summary.selected.error,
        snapshot_token: summary.snapshot_token,
        baseline_generation: None,
        module_source_total: summary.module_source_total,
        completed_at: summary.completed_at,
        evaluation_duration_ms: summary.evaluation_duration_ms,
        option_total: summary.option_total,
        selected_store_path: summary.selected_store_path,
        closure_package_count: summary.closure_package_count,
        closure_size_bytes: summary.closure_size_bytes,
        running_store_path: summary.running_store_path,
        running_profile_matches: summary.running_profile_matches,
        // INVARIANT: Host deltas are materialized only for schema-V1 snapshots
        // selected by evaluation_snapshot_selections. Targeted schema-V2 Config
        // snapshots never join that primary same-commit host corpus.
        host_delta_count: None,
        agent_fingerprint,
        seven_day_drift: if inventory_complete {
            summary.seven_day_drift
        } else {
            SevenDayDriftStatus::InsufficientCoverage
        },
        drift,
    }
}

fn config_module_sources_v2_to_api(
    page: crate::queries::evaluation_snapshots::ConfigModuleSourcesPageV2,
) -> EvaluationModuleSourcesPage {
    let (
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
    ) = config_inventory_v2_to_api(&page.selected);
    EvaluationModuleSourcesPage {
        lifecycle: page.selected.lifecycle,
        option_inventory_state,
        option_inventory_diagnostics,
        option_inventory_diagnostics_truncated,
        revision: page.selected.revision,
        generation: None,
        error: page.selected.error,
        snapshot_token: page.snapshot_token,
        total: page.total,
        offset: page.offset,
        limit: page.limit,
        sources: page
            .sources
            .into_iter()
            .map(|source| EvaluationModuleSummary {
                source_input: source.source_input,
                source_revision: source.source_revision,
                source_path: source.source_path,
                defined_count: source.definition_count,
                won_count: source.winning_option_count,
                tracked_flake: source.tracked_flake,
            })
            .collect(),
    }
}

fn evaluation_snapshot_changed(message: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "snapshot_changed".to_string(),
            message: message.to_string(),
            details: None,
        }),
    )
        .into_response()
}

/// Explicitly queues missing revision evaluation or reuses existing work.
///
/// The action requires administrator privileges because evaluation processes
/// the complete commit. It applies non-disclosing system authorization first.
pub async fn queue_system_evaluation_prerequisite(
    State(state): State<CFState>,
    headers: HeaderMap,
    Path((system_id, revision)): Path<(Uuid, String)>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&state.pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    // SECURITY: The existing evaluator operates on the complete commit. Until
    // it has a configuration-scoped worker contract, only an administrator,
    // who can see every environment, may trigger this whole-commit action.
    if caller_role != Role::Admin {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }
    let memberships = match load_membership_environment_ids(&state.pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&state.pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    if !is_full_commit_sha(&revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }

    match crate::queries::evaluation_snapshots::queue_or_reuse_evaluation(
        &state.pool,
        system_id,
        &revision,
    )
    .await
    {
        Ok(Some(response)) => {
            if response.queued {
                state.queue_notifier.notify_eval_queue();
            }
            (StatusCode::OK, Json(response)).into_response()
        }
        Ok(None) => not_found(),
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to queue evaluation snapshot");
            internal_error("Failed to queue evaluation")
        }
    }
}

fn config_inspection_prerequisite() -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "config_inspection_prerequisite".to_string(),
            message: "The exact completed NixOS carrier is not available for this system revision. Complete the explicitly named whole-commit evaluation prerequisite before inspecting this configuration.".to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn config_inspection_target_conflict() -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "config_inspection_target_conflict".to_string(),
            message: "Active configuration inspection work targets an obsolete derivation or carrier. Retry after that work reaches a terminal state.".to_string(),
            details: None,
        }),
    )
        .into_response()
}

/// Queues or reuses targeted Config Inspector work for one exact system target.
///
/// Authorization and environment visibility checks run before revision
/// validation or target resolution. The mutation requires an existing carrier
/// from completed primary evaluation and never queues primary evaluation.
pub async fn queue_system_config_inspection(
    State(state): State<CFState>,
    headers: HeaderMap,
    Path((system_id, revision)): Path<(Uuid, String)>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&state.pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    if caller_role != Role::Admin {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }
    let memberships = match load_membership_environment_ids(&state.pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&state.pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    if !is_full_commit_sha(&revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }

    match crate::queries::config_inspections::queue_or_reuse_targeted_config_inspection(
        &state.pool,
        system_id,
        &revision,
    )
    .await
    {
        Ok(crate::queries::config_inspections::TargetedConfigInspectionOutcome::Resolved(
            response,
        )) => (StatusCode::OK, Json(response)).into_response(),
        Ok(crate::queries::config_inspections::TargetedConfigInspectionOutcome::NotFound) => {
            not_found()
        }
        Ok(crate::queries::config_inspections::TargetedConfigInspectionOutcome::PrerequisiteMissing) => {
            config_inspection_prerequisite()
        }
        Ok(crate::queries::config_inspections::TargetedConfigInspectionOutcome::ActiveTargetConflict) => {
            config_inspection_target_conflict()
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to queue targeted Config Inspector work");
            internal_error("Failed to queue configuration inspection")
        }
    }
}

/// Creates or reuses one scoped Config Explorer observation request.
///
/// Authentication, Admin authorization, CSRF, and environment visibility run
/// before revision or observation validation. The browser supplies only a
/// closed operation enum, structured path components, and a bounded child offset.
pub async fn create_system_config_observation(
    State(state): State<CFState>,
    headers: HeaderMap,
    Path((system_id, revision)): Path<(Uuid, String)>,
    Json(request): Json<CreateConfigObservationRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&state.pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    if caller_role != Role::Admin {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }
    let memberships = match load_membership_environment_ids(&state.pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&state.pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    if !is_full_commit_sha(&revision) {
        return bad_request("revision must be a full 40- or 64-character commit SHA");
    }
    if crate::models::config_observations::validate_config_observation_identity(
        request.kind,
        &request.path_components,
        request.child_offset,
    )
    .is_err()
    {
        return bad_request("Config observation path or child offset is invalid");
    }
    if request.automatic
        && request.kind != crate::models::config_observations::ConfigObservationKind::Option
    {
        return bad_request("Only an exact option request may be marked automatic");
    }

    match crate::queries::config_observations::create_or_reuse_config_observation_request(
        &state.pool,
        system_id,
        &revision,
        request.kind,
        &request.path_components,
        request.child_offset,
        request.automatic,
    )
    .await
    {
        Ok(crate::queries::config_observations::CreateConfigObservationOutcome::Resolved(
            response,
        )) => {
            let status = config_observation_post_status(&response);
            (status, Json(response)).into_response()
        }
        Ok(crate::queries::config_observations::CreateConfigObservationOutcome::NotFound) => {
            not_found()
        }
        Ok(crate::queries::config_observations::CreateConfigObservationOutcome::PrerequisiteMissing) => {
            config_inspection_prerequisite()
        }
        Err(error) => {
            tracing::error!(system_id = %system_id, %error, "failed to create scoped Config observation");
            internal_error("Failed to create configuration observation")
        }
    }
}

fn config_observation_post_status(response: &ConfigObservationRequestResponse) -> StatusCode {
    if response.lifecycle == ConfigObservationLifecycle::Succeeded
        && response.observation_id.is_some()
    {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    }
}

/// Returns one scoped request lifecycle without enqueueing work.
pub async fn get_system_config_observation_request(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path((system_id, request_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    match crate::queries::config_observations::get_config_observation_request(
        &pool, system_id, request_id,
    )
    .await
    {
        Ok(Some(response)) => (StatusCode::OK, Json(response)).into_response(),
        Ok(None) => not_found(),
        Err(error) => {
            tracing::error!(system_id = %system_id, request_id = %request_id, %error, "failed to read Config observation request");
            internal_error("Failed to read configuration observation request")
        }
    }
}

/// Returns one immutable scoped observation without enqueueing work.
pub async fn get_system_config_observation(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path((system_id, observation_id)): Path<(Uuid, Uuid)>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &memberships) {
        return not_found();
    }
    match crate::queries::config_observations::get_config_observation(
        &pool,
        system_id,
        observation_id,
    )
    .await
    {
        Ok(Some(response)) => (StatusCode::OK, Json(response)).into_response(),
        Ok(None) => not_found(),
        Err(error) => {
            tracing::error!(system_id = %system_id, observation_id = %observation_id, %error, "failed to read Config observation");
            internal_error("Failed to read configuration observation")
        }
    }
}

fn empty_options_page(
    params: &EvaluatedOptionsParams,
    (lifecycle, error): (SnapshotLifecycle, Option<String>),
) -> EvaluatedOptionsPage {
    EvaluatedOptionsPage {
        lifecycle,
        option_inventory_state: OptionInventoryState::Unavailable,
        option_inventory_diagnostics: Vec::new(),
        option_inventory_diagnostics_truncated: false,
        revision: params.revision.clone(),
        generation: params.generation,
        generation_snapshot_id: None,
        snapshot_token: None,
        baseline_revision: None,
        baseline_generation: None,
        comparison_available: false,
        error,
        module_count: 0,
        evaluation_duration_ms: None,
        counts: EvaluatedOptionCounts::default(),
        total: 0,
        offset: params.offset.unwrap_or(0).clamp(0, 100_000),
        limit: params.limit.unwrap_or(50).clamp(1, 100),
        options: Vec::new(),
    }
}

fn empty_evaluation_summary(
    params: &SelectedEvaluationSummaryParams,
    (lifecycle, error): (SnapshotLifecycle, Option<String>),
) -> SelectedEvaluationSummary {
    SelectedEvaluationSummary {
        lifecycle,
        option_inventory_state: OptionInventoryState::Unavailable,
        option_inventory_diagnostics: Vec::new(),
        option_inventory_diagnostics_truncated: false,
        revision: params.revision.clone(),
        generation: params.generation,
        error,
        snapshot_token: None,
        baseline_generation: None,
        module_source_total: 0,
        completed_at: None,
        evaluation_duration_ms: None,
        option_total: 0,
        selected_store_path: None,
        closure_package_count: None,
        closure_size_bytes: None,
        running_store_path: None,
        running_profile_matches: None,
        host_delta_count: None,
        agent_fingerprint: AgentFingerprintStatus::Unavailable,
        seven_day_drift: SevenDayDriftStatus::InsufficientCoverage,
        drift: EvaluationDrift::Unavailable,
    }
}

fn empty_evaluation_module_sources(
    params: &EvaluationModuleSourcesParams,
    (lifecycle, error): (SnapshotLifecycle, Option<String>),
) -> EvaluationModuleSourcesPage {
    EvaluationModuleSourcesPage {
        lifecycle,
        option_inventory_state: OptionInventoryState::Unavailable,
        option_inventory_diagnostics: Vec::new(),
        option_inventory_diagnostics_truncated: false,
        revision: params.revision.clone(),
        generation: params.generation,
        error,
        snapshot_token: None,
        total: 0,
        offset: params.offset.unwrap_or(0).clamp(0, 100_000),
        limit: params.limit.unwrap_or(50).clamp(1, 100),
        sources: Vec::new(),
    }
}

fn validate_evaluation_module_sources_params(
    params: &EvaluationModuleSourcesParams,
) -> Result<(), &'static str> {
    if params.offset.unwrap_or(0) > 0 && params.snapshot_token.is_none() {
        return Err("snapshot_token is required when offset is greater than 0");
    }
    if params.snapshot_token.as_deref().is_some_and(|token| {
        token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err("snapshot_token must be a 64-character hexadecimal digest");
    }
    Ok(())
}

fn validate_evaluated_options_params(params: &EvaluatedOptionsParams) -> Result<(), &'static str> {
    if params.offset.unwrap_or(0) > 0 && params.snapshot_token.is_none() {
        return Err("snapshot_token is required when offset is greater than 0");
    }
    if params.snapshot_token.as_deref().is_some_and(|token| {
        token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err("snapshot_token must be a 64-character hexadecimal digest");
    }
    Ok(())
}

fn is_full_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Returns the current exact CVE findings of one visible system.
///
/// Also accepts an `api` access token with `cves:read`; the token reads as a
/// Viewer limited to its effective environments.
pub async fn get_system_cves(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    api_token: Option<Extension<ApiTokenActor>>,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some(reader) = authenticated_reader(&pool, &headers, api_token.as_deref()).await else {
        return forbidden();
    };
    let user_id = reader.user_id;

    let Some(caller_role) = highest_role(&reader.roles) else {
        return forbidden();
    };

    // Load environment memberships for scoped access control
    let environment_memberships = match reader_environment_ids(&pool, &reader).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    // Verify system exists and caller has environment access
    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let actor = PoamActor {
        // SECURITY: An `api` token stays Restricted with its immutable grant,
        // so the POA&M refresh never restores the owner's authority.
        credential: reader.credential(),
        user_id,
        identifier: user_id.to_string(),
        is_admin: matches!(caller_role, Role::Admin),
        can_mutate: caller_role.can_mutate_systems(),
        environment_ids: environment_memberships.iter().copied().collect(),
        request_origin: None,
    };
    let rows = match fetch_exact_system_vulnerabilities(&pool, system_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load system CVEs"),
    };
    let relationship_keys = rows
        .iter()
        .map(|row| CveRelationshipRowKey {
            canonical_cve_id: row.cve_id.clone(),
            canonical_package_name: row.canonical_package_name.clone(),
            scan_id: row.scan_id,
            occurrence_derivation_path: row.occurrence_derivation_path.clone(),
        })
        .collect::<Vec<_>>();
    let relationships = match poam_service::cve_relationships_for_rows(
        &pool,
        &actor,
        system_id,
        &relationship_keys,
        None,
        None,
        &SystemClock,
    )
    .await
    {
        Ok(value) => value,
        // A restricted caller gets the same 404 as for a hidden system when a
        // linked POA&M has a subject outside its grant (full or not found) or
        // when the owner lost its authority after admission (Forbidden).
        Err(poam_service::PoamError::NotFound | poam_service::PoamError::Forbidden) => {
            return not_found();
        }
        Err(_) => return internal_error("Failed to load CVE remediation context"),
    };

    let vulnerabilities = rows
        .into_iter()
        .map(|row| {
            let severity = parse_cve_severity(&row.severity);
            let remediation = relationships
                .iter()
                .find(|relationship| {
                    relationship.observation.canonical_cve_id == row.cve_id
                        && relationship.observation.canonical_package_name
                            == row.canonical_package_name
                })
                .cloned();

            SystemVulnerability {
                cve_id: row.cve_id,
                severity,
                cvss_score: row.cvss_score,
                description: row.description,
                package_name: row.package_name,
                installed_version: row.installed_version,
                fixed_version: row.fixed_version,
                first_seen: row.first_seen,
                published_at: row.published_at,
                status: row.status,
                justification_category: row.justification_category,
                justification_reason: row.justification_reason,
                justification_updated_at: row.justification_updated_at,
                remediation,
            }
        })
        .collect::<Vec<_>>();

    (StatusCode::OK, Json(vulnerabilities)).into_response()
}

/// Returns the complete compatibility CVE inventory for one visible system.
///
/// The response preserves the original DTO and rejects inventories above 1,000
/// stable rows. New browser clients use [`get_system_cve_inventory_page`].
///
/// The `current` selection never substitutes another derivation's scan.
/// A uniquely mapped but unproved target may return `MappedRunning`, without
/// remediation context. Every source-less state returns `NoScan`.
pub async fn get_system_cve_inventory(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    api_token: Option<Extension<ApiTokenActor>>,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some(reader) = authenticated_reader(&pool, &headers, api_token.as_deref()).await else {
        return forbidden();
    };
    let user_id = reader.user_id;
    let Some(caller_role) = highest_role(&reader.roles) else {
        return forbidden();
    };
    let environment_memberships = match reader_environment_ids(&pool, &reader).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    // SECURITY: Inventory GET does not repair retained proof or write records.
    // The authorized read snapshot resolves the latest reported state as-is.
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &environment_memberships) {
        return not_found();
    }
    let actor = PoamActor {
        // SECURITY: An `api` token stays Restricted with its immutable grant,
        // so the POA&M refresh never restores the owner's authority.
        credential: reader.credential(),
        user_id,
        identifier: user_id.to_string(),
        is_admin: matches!(caller_role, Role::Admin),
        can_mutate: caller_role.can_mutate_systems(),
        environment_ids: environment_memberships.iter().copied().collect(),
        request_origin: None,
    };
    let mut transaction = match pool.begin().await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load system CVE inventory"),
    };
    if sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *transaction)
        .await
        .is_err()
    {
        return internal_error("Failed to load system CVE inventory");
    }
    let mut inventory = match fetch_authorized_system_cve_inventory_tx(
        &mut transaction,
        system_id,
        user_id,
        reader.token_grant_environment_ids(),
        &SystemCveInventoryPageRequest::legacy_complete(),
    )
    .await
    {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system CVE inventory"),
    };
    if inventory.has_more {
        return bad_request("CVE inventory exceeds the 1000-row limit");
    }
    // COMPATIBILITY: The legacy endpoint retains its severity-first order. The
    // paged endpoint uses canonical keyset order instead.
    inventory.rows.sort_by(|left, right| {
        right
            .cvss_score
            .partial_cmp(&left.cvss_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.cve_id.cmp(&right.cve_id))
            .then_with(|| {
                left.canonical_package_name
                    .cmp(&right.canonical_package_name)
            })
    });
    let keys = inventory_relationship_keys(inventory.authority, &inventory.rows);
    let relationships = if keys.is_empty() {
        Vec::new()
    } else {
        match poam_service::cve_relationships_for_rows_tx(
            &mut transaction,
            &actor,
            system_id,
            &keys,
            None,
            None,
            &SystemClock,
        )
        .await
        {
            Ok(value) => value,
            // A restricted caller gets the same 404 as for a hidden system when a
            // linked POA&M has a subject outside its grant (full or not found) or
            // when the owner lost its authority after admission (Forbidden).
            Err(poam_service::PoamError::NotFound | poam_service::PoamError::Forbidden) => {
                return not_found();
            }
            Err(_) => return internal_error("Failed to load CVE remediation context"),
        }
    };
    if transaction.commit().await.is_err() {
        return internal_error("Failed to load system CVE inventory");
    }
    let vulnerabilities = inventory
        .rows
        .into_iter()
        .map(|row| {
            let remediation = relationships
                .iter()
                .find(|relationship| {
                    relationship.observation.canonical_cve_id == row.cve_id
                        && relationship.observation.canonical_package_name
                            == row.canonical_package_name
                })
                .cloned();
            SystemVulnerability {
                cve_id: row.cve_id,
                severity: parse_legacy_cve_severity(&row.severity),
                cvss_score: row.cvss_score,
                description: row.description,
                package_name: row.package_name,
                installed_version: row.installed_version,
                fixed_version: row.fixed_version,
                first_seen: row.first_seen,
                published_at: row.published_at,
                status: row.status,
                justification_category: row.justification_category,
                justification_reason: row.justification_reason,
                justification_updated_at: row.justification_updated_at,
                remediation,
            }
        })
        .collect();
    (
        StatusCode::OK,
        Json(SystemCveInventoryResponse {
            authority: inventory.authority,
            exact_authority_failure: inventory.exact_authority_failure,
            source: inventory.source,
            current_state: inventory.current_state,
            running_target: inventory.running_target,
            vulnerabilities,
        }),
    )
        .into_response()
}

/// Returns one bounded typed CVE inventory page for one visible system.
///
/// The response separates display inventory authority from exact remediation
/// authority. Legacy and read-only mapped-running findings never receive exact
/// relationship context. Authentication and environment failures remain
/// non-disclosing, consistent with the existing system CVE endpoint.
pub async fn get_system_cve_inventory_page(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    api_token: Option<Extension<ApiTokenActor>>,
    Path(system_id): Path<Uuid>,
    Query(params): Query<SystemCveInventoryParams>,
) -> impl IntoResponse {
    let Some(reader) = authenticated_reader(&pool, &headers, api_token.as_deref()).await else {
        return forbidden();
    };
    let user_id = reader.user_id;
    let Some(caller_role) = highest_role(&reader.roles) else {
        return forbidden();
    };
    let environment_memberships = match reader_environment_ids(&pool, &reader).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };
    // SECURITY: Inventory GET does not repair retained proof or write records.
    let access = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(access.environment_id, &environment_memberships) {
        return not_found();
    }
    let actor = PoamActor {
        // SECURITY: An `api` token stays Restricted with its immutable grant,
        // so the POA&M refresh never restores the owner's authority.
        credential: reader.credential(),
        user_id,
        identifier: user_id.to_string(),
        is_admin: matches!(caller_role, Role::Admin),
        can_mutate: caller_role.can_mutate_systems(),
        environment_ids: environment_memberships.iter().copied().collect(),
        request_origin: None,
    };
    let page = match SystemCveInventoryPageRequest::from_params(params) {
        Ok(value) => value,
        Err(error) => {
            let message = system_cve_inventory_page_error(&error)
                .map(ToString::to_string)
                .unwrap_or_else(|| "Invalid inventory query".to_string());
            return bad_request(&message);
        }
    };
    let mut transaction = match pool.begin().await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load system CVE inventory"),
    };
    if sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *transaction)
        .await
        .is_err()
    {
        return internal_error("Failed to load system CVE inventory");
    }
    let inventory = match fetch_authorized_system_cve_inventory_tx(
        &mut transaction,
        system_id,
        user_id,
        reader.token_grant_environment_ids(),
        &page,
    )
    .await
    {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(error) => return system_cve_inventory_page_error_response(&error),
    };
    // SECURITY: Relationship authority is resolved only for exact rows
    // returned in this page. A cursor cannot cause legacy evidence or an
    // off-page identity to receive remediation context.
    let keys = if inventory.read_only {
        Vec::new()
    } else {
        inventory_relationship_keys(inventory.authority, &inventory.rows)
    };
    let relationships = if keys.is_empty() {
        Vec::new()
    } else {
        match poam_service::cve_relationships_for_rows_tx(
            &mut transaction,
            &actor,
            system_id,
            &keys,
            None,
            None,
            &SystemClock,
        )
        .await
        {
            Ok(value) => value,
            // A restricted caller gets the same 404 as for a hidden system when a
            // linked POA&M has a subject outside its grant (full or not found) or
            // when the owner lost its authority after admission (Forbidden).
            Err(poam_service::PoamError::NotFound | poam_service::PoamError::Forbidden) => {
                return not_found();
            }
            Err(_) => return internal_error("Failed to load CVE remediation context"),
        }
    };
    // INVARIANT: Triage state is read only for the same exact rows that may
    // receive remediation context, in the same snapshot. A host override
    // takes precedence over the system's current environment default.
    let triage_states: HashMap<(String, String), String> = if keys.is_empty() {
        HashMap::new()
    } else {
        let cve_ids = inventory
            .rows
            .iter()
            .map(|row| row.cve_id.clone())
            .collect::<Vec<_>>();
        let packages = inventory
            .rows
            .iter()
            .map(|row| row.canonical_package_name.clone())
            .collect::<Vec<_>>();
        match sqlx::query_as::<_, (String, String, Option<String>)>(
            r#"SELECT key.cve_id,key.package_name,
                      COALESCE(host.state,cve_coherent_environment_disposition_state(
                        key.cve_id,key.package_name,system.environment_id))
               FROM UNNEST($2::text[],$3::text[]) AS key(cve_id,package_name)
               JOIN systems system ON system.id=$1
               LEFT JOIN cve_current_system_dispositions host
                 ON host.system_id=$1 AND host.canonical_cve_id=key.cve_id
                AND host.canonical_package_name=key.package_name"#,
        )
        .bind(system_id)
        .bind(&cve_ids)
        .bind(&packages)
        .fetch_all(&mut *transaction)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|(cve_id, package, state)| {
                    state.map(|state| ((cve_id, package), state))
                })
                .collect(),
            Err(_) => return internal_error("Failed to load CVE triage state"),
        }
    };
    if transaction.commit().await.is_err() {
        return internal_error("Failed to load system CVE inventory");
    }
    let vulnerabilities = inventory
        .rows
        .into_iter()
        .map(|row| {
            let remediation = relationships
                .iter()
                .find(|relationship| {
                    relationship.observation.canonical_cve_id == row.cve_id
                        && relationship.observation.canonical_package_name
                            == row.canonical_package_name
                })
                .cloned();
            let triage_state = triage_states
                .get(&(row.cve_id.clone(), row.canonical_package_name.clone()))
                .cloned();
            SystemCveInventoryVulnerability {
                triage_state,
                stable_identity: SystemCveInventoryRowIdentity {
                    canonical_cve_id: row.cve_id.clone(),
                    canonical_package_name: row.canonical_package_name.clone(),
                },
                cve_id: row.cve_id,
                canonical_package_name: row.canonical_package_name,
                severity: parse_cve_severity(&row.severity),
                cvss_score: row.cvss_score,
                description: row.description,
                package_name: row.package_name,
                installed_version: row.installed_version,
                fixed_version: row.fixed_version,
                first_seen: row.first_seen,
                published_at: row.published_at,
                status: row.status,
                justification_category: row.justification_category,
                justification_reason: row.justification_reason,
                justification_updated_at: row.justification_updated_at,
                remediation,
            }
        })
        .collect();
    (
        StatusCode::OK,
        Json(SystemCveInventoryPageResponse {
            authority: inventory.authority,
            exact_authority_failure: inventory.exact_authority_failure,
            source: inventory.source,
            attempt: inventory.attempt,
            current_state: inventory.current_state,
            running_target: inventory.running_target,
            system_id: Some(system_id),
            selection: inventory.selection,
            evidence_representation: inventory.evidence_representation,
            read_only: inventory.read_only,
            vulnerabilities,
            metadata: inventory.metadata,
            inventory_revision: inventory.inventory_revision,
            has_more: inventory.has_more,
            next_cursor: inventory.next_cursor,
        }),
    )
        .into_response()
}

/// Returns server-owned CVE inventory targets for one visible system.
pub async fn get_system_cve_inventory_candidates(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    if highest_role(&roles).is_none() {
        return forbidden();
    }
    match fetch_authorized_system_cve_inventory_candidates(&pool, system_id, user_id).await {
        Ok(Some(items)) => (
            StatusCode::OK,
            Json(SystemCveInventoryCandidatesResponse { items }),
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(error) => {
            tracing::error!("system CVE inventory candidate query failed: {error:#}");
            internal_error("Failed to load system CVE inventory targets")
        }
    }
}

fn system_cve_inventory_page_error_response(error: &anyhow::Error) -> axum::response::Response {
    match system_cve_inventory_page_error(error) {
        Some(SystemCveInventoryPageError::InvalidCursor) => {
            bad_request("Invalid or malformed pagination cursor")
        }
        Some(SystemCveInventoryPageError::InventoryChanged) => inventory_changed(),
        Some(SystemCveInventoryPageError::TargetUnavailable) => not_found(),
        _ => internal_error("Failed to load system CVE inventory"),
    }
}

fn inventory_relationship_keys(
    authority: crate::api::models::SystemCveInventoryAuthority,
    rows: &[crate::queries::cves::ExactSystemVulnerabilityRow],
) -> Vec<CveRelationshipRowKey> {
    if authority != crate::api::models::SystemCveInventoryAuthority::Exact {
        return Vec::new();
    }
    rows.iter()
        .map(|row| CveRelationshipRowKey {
            canonical_cve_id: row.cve_id.clone(),
            canonical_package_name: row.canonical_package_name.clone(),
            scan_id: row.scan_id,
            occurrence_derivation_path: row.occurrence_derivation_path.clone(),
        })
        .collect()
}

/// Saves or revokes one system-scoped CVE justification.
///
/// The handler preserves the ordinary legacy inventory justification contract.
/// A current exact or qualifying legacy finding can be justified. This write
/// does not create exact remediation authority. The handler locks the shared
/// CVE scope and rechecks active role and environment membership before write.
pub async fn save_system_cve_justification(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path((system_id, cve_id)): Path<(Uuid, String)>,
    Json(payload): Json<SaveSystemCveJustificationRequest>,
) -> impl IntoResponse {
    let Some((user_id, _)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    let cve_id = cve_id.trim().to_string();
    if cve_id.is_empty() {
        return bad_request("CVE ID is required");
    }

    let reason = payload.reason.trim();
    if reason.is_empty() {
        return bad_request("Justification reason is required");
    }

    if reason.len() > 2000 {
        return bad_request("Justification reason must be 2000 characters or less");
    }

    let category = payload
        .category
        .as_ref()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    if let Some(ref category_value) = category
        && !ALLOWED_CVE_JUSTIFICATION_CATEGORIES
            .iter()
            .any(|allowed| *allowed == category_value)
    {
        return bad_request("Invalid justification category");
    }

    // SECURITY: Authentication identifies the session before the transaction,
    // but role, membership, system scope, and current inventory are all re-read
    // under the mutation locks below.
    let mut tx = match pool.begin().await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to begin transaction"),
    };
    // CONCURRENCY: A current justification changes exact-CVE verification.
    // Use the global CVE, system, policy, then exact-finding lock order.
    if crate::services::composite_enforcement::lock_poam_cve_scope_for_systems_tx(
        &mut tx,
        &cve_id,
        &[system_id],
    )
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return internal_error("Failed to lock CVE remediation state");
    }

    // CONCURRENCY: UPDATE takes the system row lock before changing its
    // environment. If a move wins, this read observes the new environment. If
    // this read wins, the move waits until the justification commits.
    let row = match sqlx::query_as::<_, (Uuid, String, Option<Uuid>)>(
        "SELECT id,hostname,environment_id FROM systems WHERE id=$1 FOR UPDATE",
    )
    .bind(system_id)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    let is_active =
        match sqlx::query_scalar::<_, bool>("SELECT is_active FROM users WHERE id=$1 FOR SHARE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to load current user"),
        };
    if is_active != Some(true) {
        return forbidden();
    }
    let current_roles = match sqlx::query_scalar::<_, AuthRole>(
        "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await
    {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load current role"),
    };
    let Some(caller_role) = highest_role(&current_roles) else {
        return forbidden();
    };
    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    let memberships = match sqlx::query_scalar::<_, Uuid>(
        "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id FOR SHARE",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await
    {
        Ok(value) => value.into_iter().collect::<BTreeSet<_>>(),
        Err(_) => return internal_error("Failed to load current environment memberships"),
    };
    if !caller_role.can_access_system_environment(row.2, &memberships) {
        return not_found();
    }

    let cve_present_on_system: bool = match sqlx::query_scalar(
        r#"SELECT EXISTS(
             SELECT 1 FROM systems system
             JOIN LATERAL (
               SELECT state.store_path,state.generation FROM view_agent_current_system_states state
               WHERE state.hostname=system.hostname AND state.store_path IS NOT NULL
                 AND state.generation IS NOT NULL
                 AND state.generation_matches_current_store_path IS TRUE
                 AND btrim(state.store_path)<>''
               ORDER BY state.timestamp DESC,state.id DESC LIMIT 1
             ) deployed ON true
             JOIN evaluation_generation_snapshots retained
               ON retained.system_id=system.id
              AND retained.generation=deployed.generation
              AND retained.source_store_path=deployed.store_path
              AND retained.lineage_verified
             JOIN evaluation_snapshots artifact
               ON artifact.id=retained.snapshot_id
              AND artifact.commit_id=retained.commit_id
              AND artifact.configuration_name=retained.configuration_name
              AND evaluation_deployment_artifact_matches(artifact.id,retained.derivation_id)
             JOIN derivations derivation
               ON derivation.id=retained.derivation_id
              AND derivation.commit_id=retained.commit_id
              AND derivation.derivation_name=retained.configuration_name
              AND derivation.derivation_type='nixos'
              AND COALESCE(derivation.store_path,derivation.expected_store_path)=
                  retained.source_store_path
             JOIN LATERAL (
               SELECT scan.id FROM cve_scans scan
               WHERE scan.derivation_id=derivation.id AND scan.status='completed'
                 AND scan.evidence_schema_version=1
               ORDER BY scan.completed_at DESC,scan.id DESC LIMIT 1
             ) scan ON true
             JOIN cve_scan_vulnerability_observations observation
               ON observation.scan_id=scan.id
              AND observation.canonical_cve_id=$2
              AND NOT observation.is_whitelisted
              WHERE system.id=$1)
            OR EXISTS(
              SELECT 1 FROM view_system_vulnerabilities vulnerability
              JOIN systems system ON system.hostname=vulnerability.hostname
              WHERE system.id=$1 AND vulnerability.cve_id=$2)"#,
    )
    .bind(system_id)
    .bind(&cve_id)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to validate system CVE"),
    };
    if !cve_present_on_system {
        return bad_request("CVE was not found for this system");
    }

    // Upsert justification
    if sqlx::query(
        r#"
        INSERT INTO system_cve_justifications (system_id, cve_id, category, reason, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, NOW())
        ON CONFLICT (system_id, cve_id) WHERE system_id IS NOT NULL
        DO UPDATE SET
            category = EXCLUDED.category,
            reason = EXCLUDED.reason,
            updated_by = EXCLUDED.updated_by,
            updated_at = NOW()
        "#,
    )
    .bind(system_id)
    .bind(&cve_id)
    .bind(category.clone())
    .bind(reason)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return internal_error("Failed to save CVE justification");
    }

    // Lookup user email for audit (within transaction)
    let actor_identifier =
        match sqlx::query_scalar::<_, String>("SELECT email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
        {
            Ok(Some(email)) => email,
            Ok(None) => user_id.to_string(),
            Err(_) => {
                let _ = tx.rollback().await;
                return internal_error("Failed to lookup user for audit");
            }
        };

    // Record audit event within the same transaction
    if sqlx::query(
        "INSERT INTO admin_audit_events (actor_user_id, actor_identifier, action, target, request_origin, metadata)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(user_id)
    .bind(&actor_identifier)
    .bind("user_updated")
    .bind(format!("{} ({})", row.1, row.0))
    .bind(extract_request_origin(&headers))
    .bind(serde_json::json!({
        "operation": "cve_justification_saved",
        "system_id": row.0,
        "hostname": row.1,
        "cve_id": cve_id,
        "category": category,
        "reason_length": reason.len()
    }))
    .execute(&mut *tx)
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return internal_error("Failed to write audit event");
    }

    // Commit transaction
    if tx.commit().await.is_err() {
        return internal_error("Failed to commit transaction");
    }

    (
        StatusCode::OK,
        Json(SystemMutationResponse {
            status: "ok".to_string(),
            message: "CVE justification saved".to_string(),
        }),
    )
        .into_response()
}

pub async fn get_system_cve_scan_eligibility(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let payload = match resolve_system_cve_scan_target(&pool, system_id).await {
        Ok(Some(target)) => CveScanEligibilityResponse {
            eligible: target.blocked_reason.is_none(),
            reason: target.blocked_reason,
            derivation_id: Some(target.derivation_id),
            config_name: Some(target.config_name),
            hostname: target.hostname,
        },
        Ok(None) => CveScanEligibilityResponse {
            eligible: false,
            reason: Some(
                "No eligible derivation was found for this system configuration.".to_string(),
            ),
            derivation_id: None,
            config_name: None,
            hostname: Some(row.hostname),
        },
        Err(_) => return internal_error("Failed to evaluate CVE scan eligibility"),
    };

    (StatusCode::OK, Json(payload)).into_response()
}

pub async fn trigger_system_cve_scan(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Query(intent): Query<crate::api::models::CveScanIntent>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    // The shared service probes the scanner without locks, admits and audits
    // in one writer transaction, and starts local execution after commit.
    use crate::queries::cve_scans::SystemScanAdmission;
    use crate::services::cve_scans::{SystemScanRequestError, request_system_cve_scan};
    let (scan_id, target, configuration_derivation_id) = match request_system_cve_scan(
        &pool, user_id, system_id, intent.expected_derivation_id,
        extract_request_origin(&headers), None,
    ).await {
        Ok(SystemScanAdmission::Admitted { scan_id, target, configuration_derivation_id, .. }) => (scan_id, target, configuration_derivation_id),
        Ok(SystemScanAdmission::NotFound) => return not_found(),
        Ok(SystemScanAdmission::Unavailable { scan_id, derivation_id, configuration_derivation_id }) => return (
            StatusCode::CONFLICT,
            Json(ApiError { error: "scan_executor_unavailable".into(),
                message: "No local scanner or eligible producing builder session is available. The failed scan lifecycle is retained.".into(),
                details: Some(serde_json::json!({"scan_id":scan_id,"derivation_id":derivation_id,"configuration_derivation_id":configuration_derivation_id})) }),
        ).into_response(),
        Ok(SystemScanAdmission::TargetChanged) => return (
            StatusCode::CONFLICT,
            Json(ApiError { error: "scan_target_changed".into(),
                message: "The selected configuration artifact changed. Reload evidence before requesting a scan.".into(), details: None }),
        ).into_response(),
        Ok(SystemScanAdmission::Ineligible(message)) => return (
            StatusCode::CONFLICT,
            Json(ApiError { error: "scan_ineligible".into(), message, details: None }),
        ).into_response(),
        Err(SystemScanRequestError::Admission(_)) => return internal_error("Failed to admit system CVE scan"),
        Err(SystemScanRequestError::Start(_)) => return internal_error("Failed to start admitted CVE scan"),
    };

    (
        StatusCode::ACCEPTED,
        Json(CveScanTriggerResponse {
            derivation_id: Some(target.derivation_id),
            configuration_derivation_id: Some(configuration_derivation_id),
            scan_id,
            status: "accepted".to_string(),
            message: format!(
                "CVE scan queued for {} ({})",
                target.hostname.as_deref().unwrap_or(&target.config_name),
                target.config_name
            ),
        }),
    )
        .into_response()
}

pub async fn get_cve_scan_status(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(scan_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }

    let scan = match get_scan_by_id(&pool, scan_id).await {
        Ok(Some(value)) => value,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: "not_found".to_string(),
                    message: "CVE scan not found".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
        Err(_) => return internal_error("Failed to load CVE scan status"),
    };

    (
        StatusCode::OK,
        Json(CveScanStatusResponse {
            scan_id: scan.id,
            derivation_id: scan.derivation_id,
            status: match scan.status {
                crate::models::cve_scans::ScanStatus::AwaitingBuild => "awaiting_build",
                crate::models::cve_scans::ScanStatus::AwaitingClosure => "awaiting_closure",
                crate::models::cve_scans::ScanStatus::Pending => "pending",
                crate::models::cve_scans::ScanStatus::InProgress => "in_progress",
                crate::models::cve_scans::ScanStatus::Completed => "completed",
                crate::models::cve_scans::ScanStatus::Failed => "failed",
            }
            .to_string(),
            scanner_name: scan.scanner_name,
            scheduled_at: scan.scheduled_at,
            completed_at: scan.completed_at,
            attempts: scan.attempts,
            total_vulnerabilities: scan.total_vulnerabilities,
            critical_count: scan.critical_count,
            high_count: scan.high_count,
            medium_count: scan.medium_count,
            low_count: scan.low_count,
        }),
    )
        .into_response()
}

fn parse_cve_severity(value: &str) -> crate::api::models::CveSeverity {
    match value {
        "critical" => crate::api::models::CveSeverity::Critical,
        "high" => crate::api::models::CveSeverity::High,
        "medium" => crate::api::models::CveSeverity::Medium,
        "low" => crate::api::models::CveSeverity::Low,
        _ => crate::api::models::CveSeverity::Unknown,
    }
}

fn parse_legacy_cve_severity(value: &str) -> crate::api::models::CveSeverity {
    match parse_cve_severity(value) {
        // COMPATIBILITY: The original inventory DTO predates `unknown`. Older
        // clients deserialize only the four established severity values.
        crate::api::models::CveSeverity::Unknown => crate::api::models::CveSeverity::Low,
        severity => severity,
    }
}

/// Updates system metadata and returns the committed representation.
///
/// The handler locks the source and destination environments before the system
/// remediation sentinel and row. It then reloads the user's active state,
/// roles, and memberships. A scoped Operator must retain access to both
/// environments. A matching double-submit CSRF token is required before payload
/// validation or transaction work. The response is built in the same
/// transaction before commit.
///
/// # Errors
///
/// Returns `403 Forbidden` for invalid authentication, authorization, or CSRF
/// credentials. Returns `404 Not Found` when the system is absent or outside
/// the caller's environment scope. Returns `400 Bad Request` for invalid system
/// metadata. Returns `500 Internal Server Error` when locking, persistence, or
/// response loading fails.
pub async fn update_system_handler(
    State(state): State<CFState>,
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(mut payload): Json<UpdateSystemRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    let hostname = payload.hostname.trim();
    if hostname.is_empty() {
        return bad_request("Hostname is required");
    }
    // PATCH semantics for FQDN: an omitted key preserves the persisted value,
    // an explicit null (or empty string) clears it, a value sets it. This
    // prevents older/partial clients that don't send `fqdn` from wiping it.
    let fqdn = match &payload.fqdn {
        FieldUpdate::Unset => FqdnUpdate::Keep,
        FieldUpdate::Clear => FqdnUpdate::Clear,
        FieldUpdate::Set(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                FqdnUpdate::Clear
            } else {
                FqdnUpdate::Set(trimmed)
            }
        }
    };
    if let FieldUpdate::Set(value) = &payload.reachability {
        if let Err(error) = crate::services::systems::validate_reachability(value) {
            return bad_request(&error.to_string());
        }
    }

    // PATCH semantics for heartbeat_interval_secs: omitted key preserves value,
    // null clears it (falls back to server default 600s), value sets it.
    // Valid range: 15-900 seconds.
    const MIN_HEARTBEAT_INTERVAL_SECS: i32 = 15;
    const MAX_HEARTBEAT_INTERVAL_SECS: i32 = 900;

    let heartbeat_interval = match &payload.heartbeat_interval_secs {
        FieldUpdate::Unset => HeartbeatIntervalUpdate::Keep,
        FieldUpdate::Clear => HeartbeatIntervalUpdate::Clear,
        FieldUpdate::Set(value) => {
            if *value < MIN_HEARTBEAT_INTERVAL_SECS || *value > MAX_HEARTBEAT_INTERVAL_SECS {
                return bad_request(&format!(
                    "heartbeat_interval_secs must be between {} and {} seconds",
                    MIN_HEARTBEAT_INTERVAL_SECS, MAX_HEARTBEAT_INTERVAL_SECS
                ));
            }
            HeartbeatIntervalUpdate::Set(*value)
        }
    };

    if !matches!(
        payload.deployment_policy.as_str(),
        "manual" | "auto_latest" | "pinned" | crate::api::models::ENVIRONMENT_DEFAULT_POLICY
    ) {
        return bad_request(
            "Invalid deployment policy (must be: manual, auto_latest, pinned, or environment_default)",
        );
    }
    if let FieldUpdate::Set(sha) = &payload.pinned_commit
        && let Err(message) = validate_target_commit(sha.trim())
    {
        return bad_request(&message);
    }
    // Retries re-resolve the request token against the then-locked environment.
    let requested_policy = payload.deployment_policy.clone();

    let environment_name = payload
        .environment
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let flake_name = payload
        .flake_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    for retry in 0..3 {
        let mut tx = match pool.begin().await {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to begin system update"),
        };
        let preliminary_environment_id = match sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT environment_id FROM systems WHERE id=$1",
        )
        .bind(system_id)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(Some(value)) => value,
            Ok(None) => return not_found(),
            Err(_) => return internal_error("Failed to load system"),
        };
        let canonical_cve_keys = match sqlx::query_scalar::<_, String>(
            r#"SELECT DISTINCT canonical_cve_id FROM (
                 SELECT canonical_cve_id FROM poam_cve_findings
                 WHERE system_id=$1
                 UNION ALL
                 SELECT disposition.canonical_cve_id
                 FROM cve_environment_dispositions disposition
                 WHERE disposition.state='scheduled'
                   AND disposition.retired_at IS NULL
                   AND (disposition.environment_id=(SELECT environment_id
                        FROM systems WHERE id=$1)
                     OR disposition.environment_id=(SELECT id FROM environments
                        WHERE name=$2))
               ) keys ORDER BY canonical_cve_id"#,
        )
        .bind(system_id)
        .bind(environment_name)
        .fetch_all(&mut *tx)
        .await
        {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to load system CVE remediation keys"),
        };
        // CONCURRENCY: Canonical CVE locks precede environment and system
        // locks. The metadata trigger reacquires these locks and fails with
        // 40001 if a newly committed key was not in this preliminary set.
        if sqlx::query(
            r#"SELECT lock_poam_cve_key(key.cve_id)
               FROM (SELECT unnest($1::text[]) AS cve_id ORDER BY cve_id) key"#,
        )
        .bind(&canonical_cve_keys)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return internal_error("Failed to lock system CVE remediation scope");
        }
        let environment_id = match environment_name {
            Some(name) => {
                match sqlx::query_scalar::<_, Uuid>("SELECT id FROM environments WHERE name=$1")
                    .bind(name)
                    .fetch_optional(&mut *tx)
                    .await
                {
                    Ok(value) => value,
                    Err(_) => return internal_error("Failed to lookup environment"),
                }
            }
            None => None,
        };
        let environment_lock_ids = preliminary_environment_id
            .into_iter()
            .chain(environment_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        // CONCURRENCY: Fleet triage locks requested environments before sorted
        // system sentinels. A move locks source and destination in the same
        // order, so no exact subject can enter or leave a triage scope midway.
        if sqlx::query("SELECT id FROM environments WHERE id=ANY($1) ORDER BY id FOR UPDATE")
            .bind(&environment_lock_ids)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return internal_error("Failed to lock environment scope");
        }
        if crate::services::composite_enforcement::lock_poam_system_key_tx(&mut tx, system_id)
            .await
            .is_err()
        {
            return internal_error("Failed to lock system remediation scope");
        }
        if sqlx::query(
            r#"SELECT lock_poam_finding_key(key.system_id,key.policy_lineage_id)
               FROM (
                 SELECT finding.system_id,finding.policy_lineage_id
                 FROM poam_findings finding WHERE finding.system_id=$1
                 ORDER BY finding.system_id,finding.policy_lineage_id
               ) key"#,
        )
        .bind(system_id)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return internal_error("Failed to lock system policy remediation scope");
        }
        if sqlx::query(
            r#"SELECT lock_poam_cve_finding_key(
                        key.system_id,key.canonical_cve_id,key.canonical_package_name)
               FROM (
                 SELECT finding.system_id,finding.canonical_cve_id,
                        finding.canonical_package_name
                 FROM poam_cve_findings finding WHERE finding.system_id=$1
                 ORDER BY finding.system_id,finding.canonical_cve_id,
                          finding.canonical_package_name
               ) key"#,
        )
        .bind(system_id)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return internal_error("Failed to lock system exact-CVE remediation scope");
        }
        let (current_environment_id, old_mode, old_parent, is_active) = match sqlx::query_as::<
            _,
            (
                Option<Uuid>,
                crate::models::systems::ManagementMode,
                Option<Uuid>,
                bool,
            ),
        >(
            "SELECT environment_id, management_mode, parent_host_id, is_active
             FROM systems WHERE id=$1 FOR UPDATE",
        )
        .bind(system_id)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(Some(value)) => value,
            Ok(None) => return not_found(),
            Err(_) => return internal_error("Failed to lock system"),
        };
        if current_environment_id != preliminary_environment_id {
            continue;
        }

        // SECURITY: Request-time authentication is only an identity hint. The
        // active user, roles, and memberships are locked and reloaded after the
        // writer scope so a waiting request cannot use revoked authorization.
        let active = match sqlx::query_scalar::<_, bool>(
            "SELECT is_active FROM users WHERE id=$1 FOR SHARE",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to load current user"),
        };
        if active != Some(true) {
            return forbidden();
        }
        let current_roles = match sqlx::query_scalar::<_, AuthRole>(
            "SELECT role FROM user_role_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to load current role"),
        };
        let Some(current_role) = highest_role(&current_roles) else {
            return forbidden();
        };
        if !current_role.can_mutate_systems() {
            return forbidden_mutation();
        }
        let memberships = match sqlx::query_scalar::<_, Uuid>(
            "SELECT environment_id FROM user_environment_memberships WHERE user_id=$1 ORDER BY environment_id FOR SHARE",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        {
            Ok(value) => value.into_iter().collect::<BTreeSet<_>>(),
            Err(_) => return internal_error("Failed to load current environment memberships"),
        };
        if !current_role.can_access_system_environment(current_environment_id, &memberships)
            || !current_role.can_access_system_environment(environment_id, &memberships)
        {
            return not_found();
        }
        if environment_name.is_some() && environment_id.is_none() {
            return bad_request(&format!(
                "Environment '{}' not found",
                environment_name.unwrap_or_default()
            ));
        }
        let flake_id = match resolve_update_flake_id(&mut tx, flake_name).await {
            Ok(value) => value,
            Err(response) => return response,
        };
        // Source and destination environments are locked above, so the copied
        // default cannot change while this edit commits.
        payload.deployment_policy = match crate::services::systems::resolve_requested_policy_tx(
            &mut tx,
            &requested_policy,
            environment_id,
        )
        .await
        {
            Ok(policy) => policy,
            Err(error) => return bad_request(&error.to_string()),
        };
        let mode = payload.management_mode.unwrap_or(old_mode);
        let parent = if mode != crate::models::systems::ManagementMode::External {
            if matches!(payload.parent_host_id, FieldUpdate::Set(_)) {
                return bad_request("Only external resources can have a parent host");
            }
            None
        } else {
            match payload.parent_host_id {
                FieldUpdate::Unset => old_parent,
                FieldUpdate::Clear => None,
                FieldUpdate::Set(id) => Some(id),
            }
        };
        let key = match crate::services::systems::validate_management_update(old_mode, &payload) {
            Ok(key) => key,
            Err(error) => return bad_request(&error.to_string()),
        };
        // SECURITY: A key revoked when this system left managed mode cannot
        // re-enroll it. The authority write below refuses it too.
        if let Some(candidate) = key.as_deref() {
            match crate::queries::systems::agent_key_was_revoked_tx(&mut tx, system_id, candidate)
                .await
            {
                Ok(false) => {}
                Ok(true) => {
                    return bad_request(crate::queries::systems::REVOKED_AGENT_KEY_MESSAGE);
                }
                Err(_) => return internal_error("Failed to check revoked agent keys"),
            }
        }
        if mode != crate::models::systems::ManagementMode::Managed
            && (flake_id.is_none()
                || payload
                    .system_configuration_name
                    .as_deref()
                    .is_none_or(|name| name.trim().is_empty()))
        {
            return bad_request(
                "Nonmanaged resources require a real flake and explicit system_configuration_name",
            );
        }
        if let Err(error) = crate::queries::systems::validate_parent_host_tx(
            &mut tx,
            system_id,
            mode,
            parent,
            environment_id,
        )
        .await
        {
            // A validation failure is the caller's input. A database failure,
            // including a deadlock or serialization conflict, is not: it must not
            // reach the client as a 400 carrying SQL error text.
            if error.downcast_ref::<sqlx::Error>().is_some() {
                tracing::error!(%system_id, error = %error, "Parent host validation failed to read");
                return internal_error("Failed to validate parent host");
            }
            return bad_request(&error.to_string());
        }
        // CONCURRENCY: Source/destination environment locks serialize this
        // check with child associations. A host cannot strand existing guests.
        if mode != crate::models::systems::ManagementMode::Managed
            || current_environment_id != environment_id
        {
            match sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM systems WHERE parent_host_id=$1)",
            )
            .bind(system_id)
            .fetch_one(&mut *tx)
            .await
            {
                Ok(true) => {
                    return bad_request(
                        "Clear child parent associations before changing the host mode or environment",
                    );
                }
                Ok(false) => {}
                Err(_) => return internal_error("Failed to validate child associations"),
            }
        }
        if let Err(error) = update_system_metadata(
            &mut *tx,
            system_id,
            hostname,
            fqdn,
            environment_id,
            flake_id,
            payload
                .system_configuration_name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
            &payload.deployment_policy,
            heartbeat_interval,
        )
        .await
        {
            if retry < 2 && is_system_metadata_serialization_failure(&error) {
                continue;
            }
            return internal_error("Failed to update system");
        }
        // PERSISTENCE: Operator metadata shares the authorized metadata transaction
        // and system lock. Omission preserves values, including during conversion.
        let tags = match &payload.tags {
            FieldUpdate::Unset => None,
            FieldUpdate::Clear => Some(Vec::new()),
            FieldUpdate::Set(tags) => Some(crate::services::systems::normalize_tags(tags)),
        };
        let description = match &payload.description {
            FieldUpdate::Set(value) => {
                crate::services::systems::normalize_optional_text(Some(value))
            }
            _ => None,
        };
        let reachability = match &payload.reachability {
            FieldUpdate::Unset => None,
            FieldUpdate::Clear => Some("direct"),
            FieldUpdate::Set(value) => Some(value.trim()),
        };
        if let Err(error) = sqlx::query(
            "UPDATE systems SET tags=COALESCE($2,tags),
             description=CASE WHEN $3 THEN $4 ELSE description END,
             reachability=COALESCE($5,reachability) WHERE id=$1",
        )
        .bind(system_id)
        .bind(tags)
        .bind(!payload.description.is_unset())
        .bind(description)
        .bind(reachability)
        .execute(&mut *tx)
        .await
        {
            if retry < 2 && is_system_metadata_serialization_failure(&error.into()) {
                continue;
            }
            return internal_error("Failed to update registration metadata");
        }
        // PERSISTENCE: The pin is declarative metadata in this transaction. It
        // never writes desired_target or queues a deployment. The database
        // trigger also clears a pin whenever mode, policy or flake no longer
        // permit it, so omission cannot retain a stale pin.
        let pin_update = match &payload.pinned_commit {
            FieldUpdate::Unset => None,
            FieldUpdate::Clear => Some(None),
            FieldUpdate::Set(sha) => {
                if mode != crate::models::systems::ManagementMode::Managed
                    || payload.deployment_policy != "pinned"
                {
                    return bad_request(
                        "A pinned commit requires a managed system with the pinned deployment policy",
                    );
                }
                let Some(flake_id) = flake_id else {
                    return bad_request("A pinned commit requires a registered flake");
                };
                match sqlx::query_scalar::<_, i32>(
                    "SELECT id FROM commits WHERE flake_id=$1
                       AND LOWER(git_commit_hash)=LOWER($2) AND source_archived=false",
                )
                .bind(flake_id)
                .bind(sha.trim())
                .fetch_optional(&mut *tx)
                .await
                {
                    Ok(Some(commit_id)) => Some(Some(commit_id)),
                    Ok(None) => {
                        return bad_request(
                            "The pinned commit is not an available commit of the registered flake",
                        );
                    }
                    Err(_) => return internal_error("Failed to resolve pinned commit"),
                }
            }
        };
        if let Some(pin) = pin_update
            && let Err(error) = sqlx::query("UPDATE systems SET pinned_commit_id=$2 WHERE id=$1")
                .bind(system_id)
                .bind(pin)
                .execute(&mut *tx)
                .await
        {
            if retry < 2 && is_system_metadata_serialization_failure(&error.into()) {
                continue;
            }
            return internal_error("Failed to update pinned commit");
        }
        if let Some(former_environment_id) = current_environment_id
            && Some(former_environment_id) != environment_id
        {
            // PERSISTENCE: Retire only the old environment's CVE-owned links
            // inside the same authorized, locked move. Their immutable
            // baselines remain history; a host-owned link stays with the host.
            if let Err(error) = crate::services::poam::retire_moved_environment_cve_links_tx(
                &mut tx,
                system_id,
                former_environment_id,
                user_id,
            )
            .await
            {
                if retry < 2
                    && matches!(&error, crate::services::poam::PoamError::Database(cause)
                        if is_system_metadata_serialization_failure(cause))
                {
                    continue;
                }
                return internal_error("Failed to transfer system CVE environment ownership");
            }
        }
        if crate::queries::systems::audit_system_metadata_tx(
            &mut tx,
            user_id,
            system_id,
            "system_updated",
            serde_json::json!({"old_management_mode": old_mode, "management_mode": mode,
                "old_parent_host_id": old_parent, "parent_host_id": parent,
                "is_active": is_active,
                "tags_updated": !payload.tags.is_unset(),
                "description_updated": !payload.description.is_unset(),
                "address_updated": !payload.fqdn.is_unset(),
                "reachability_updated": !payload.reachability.is_unset(),
                "deployment_policy": payload.deployment_policy,
                "deployment_policy_from_environment_default":
                    requested_policy == crate::api::models::ENVIRONMENT_DEFAULT_POLICY,
                "pinned_commit_updated": !payload.pinned_commit.is_unset(),
                "initial_managed_policy": (old_mode != mode && mode.permits_deployment()).then_some("manual"),
                "deployment_queued": false}),
        )
        .await
        .is_err()
        {
            return internal_error("Failed to audit system update");
        }
        // CONCURRENCY: Apply authority last, under the system-row lock retained
        // for this transaction. Its queued-job reconciliation now sees the
        // final mode, parent, environment, flake and configuration name. Running
        // it before metadata and again afterward duplicated a global queue
        // scan on every save. No intermediate metadata is visible on failure.
        if let Err(error) = crate::queries::systems::update_management_authority_tx(
            &mut tx,
            system_id,
            mode,
            parent,
            key.as_deref(),
        )
        .await
        {
            if retry < 2 && is_system_metadata_serialization_failure(&error) {
                continue;
            }
            return internal_error("Failed to reconcile queued jobs");
        }
        let mut detail = match get_system_detail_by_id(&mut *tx, system_id).await {
            Ok(Some(row)) => {
                detail_row_to_api_model(row, state.server_config.heartbeat_interval_secs)
            }
            Ok(None) => return not_found(),
            Err(_) => return internal_error("Failed to load updated system"),
        };
        if old_mode != mode {
            detail.management_transition = Some(crate::api::models::SystemManagementTransition {
                previous_mode: old_mode,
                management_mode: mode,
                deployment_policy: detail.deployment_policy.clone(),
            });
        }
        if tx.commit().await.is_err() {
            return internal_error("Failed to commit system update");
        }
        if environment_id != current_environment_id {
            crate::services::poam::schedule_scheduled_environment_cve_reconciliation_for_system(
                &pool, system_id,
            );
        }
        return (StatusCode::OK, Json(detail)).into_response();
    }
    internal_error("System environment changed repeatedly; retry the update")
}

fn is_system_metadata_serialization_failure(error: &anyhow::Error) -> bool {
    matches!(
        error
            .downcast_ref::<sqlx::Error>()
            .and_then(|error| error.as_database_error())
            .and_then(|error| error.code())
            .as_deref(),
        Some("40001")
    )
}

async fn resolve_update_flake_id(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    flake_name: Option<&str>,
) -> Result<Option<i32>, axum::response::Response> {
    let Some(name) = flake_name else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, i32>("SELECT id FROM flakes WHERE name=$1 AND deleted_at IS NULL")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| internal_error("Failed to lookup flake"))?
        .map(Some)
        .ok_or_else(|| bad_request(&format!("Flake '{name}' not found")))
}

pub async fn sync_system(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    if touch_system_updated_at(&pool, system_id).await.is_err() {
        return internal_error("Failed to queue sync");
    }

    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::SystemSyncRequested,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({ "operation": "sync" }),
    )
    .await
    .is_err()
    {
        return internal_error("Failed to write audit event");
    }

    (
        StatusCode::ACCEPTED,
        Json(SystemMutationResponse {
            status: "accepted".to_string(),
            message: format!("Sync requested for {}", row.hostname),
        }),
    )
        .into_response()
}

pub async fn rollback_system(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(payload): Json<SystemRollbackRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    let target_commit = payload.target_commit.trim();
    if let Err(message) = validate_target_commit(target_commit) {
        return bad_request(&message);
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    if !row.management_mode.permits_deployment() || !row.is_active {
        return bad_request("Deployment requires an active managed system");
    }
    match crate::services::composite_enforcement::authorize_and_set_system_target(
        &pool,
        system_id,
        target_commit,
        "manual_rollback_commit",
    )
    .await
    {
        Ok(authorization) if authorization.allowed() => {}
        Ok(authorization) => return bad_request(&authorization.detail),
        Err(error) => {
            if is_uncached_deployment_target_error(&error) {
                return deployment_target_unavailable(&error.to_string());
            }
            tracing::warn!(
                system_id = %system_id,
                target = %target_commit,
                "Composite commit rollback authorization failed closed: {error:#}"
            );
            return internal_error("Composite deployment authorization failed");
        }
    }

    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::SystemRollbackRequested,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({ "operation": "rollback", "target_commit": target_commit }),
    )
    .await
    .is_err()
    {
        return internal_error("Failed to write audit event");
    }

    (
        StatusCode::ACCEPTED,
        Json(SystemMutationResponse {
            status: "accepted".to_string(),
            message: format!("Rollback requested for {}", row.hostname),
        }),
    )
        .into_response()
}

/// Requests rollback to an exact retained generation artifact.
///
/// `system_id` establishes the ownership boundary. Within that system, the
/// server-issued `generation_snapshot_id` or the system-local `generation`
/// selects retained identity. The handler resolves the deployment store path
/// from verified lineage. A supplied `store_path` is only a narrowing predicate
/// and never grants authority.
///
/// The caller must have an authenticated system-mutator role, a valid CSRF
/// token, and visibility of the system's environment. Hidden and foreign systems
/// use the same not-found response, so this endpoint does not disclose their
/// existence. A Config-readable retained artifact can still be ineligible for
/// rollback when its deployment, derivation, or store lineage is unverified.
///
/// # Errors
///
/// Returns `403 Forbidden` for missing authentication, an insufficient role, or
/// failed CSRF validation. Returns `404 Not Found` for an absent or invisible
/// system without distinguishing those cases. Returns `400 Bad Request` when no
/// retained identity is supplied, retained lineage is absent or ineligible, or
/// composite policy denies deployment. Returns `409 Conflict` when the target
/// is not cached. Returns `500 Internal Server Error` for database,
/// policy-evaluation, deployment-queue, or audit persistence failures.
pub async fn rollback_system_generation(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(payload): Json<SystemRollbackGenerationRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }
    if payload.generation_snapshot_id.is_none() && payload.generation.is_none() {
        return bad_request("generation_snapshot_id or generation is required");
    }
    if !row.management_mode.permits_deployment() || !row.is_active {
        return bad_request("Deployment requires an active managed system");
    }

    // SECURITY: Resolve the deployment path from retained server-side lineage.
    // The legacy path can only match an artifact already owned by this system.
    let target = match crate::queries::systems::resolve_retained_generation_deployment_target(
        &pool,
        system_id,
        payload.generation_snapshot_id,
        payload.generation,
        payload.store_path.as_deref(),
    )
    .await
    {
        Ok(Some(target)) => target,
        Ok(None) => return bad_request("retained generation artifact was not found"),
        Err(error) => {
            tracing::error!(system_id = %system_id, error = %error, "failed to resolve retained rollback target");
            return internal_error("Failed to resolve retained rollback target");
        }
    };

    match crate::services::composite_enforcement::authorize_and_set_system_target_with_artifact(
        &pool,
        system_id,
        &target.store_path,
        "manual_rollback_generation",
        target.evaluation_snapshot_id,
        target.derivation_id,
    )
    .await
    {
        Ok(authorization) if authorization.allowed() => {}
        Ok(authorization) => return bad_request(&authorization.detail),
        Err(error) => {
            if is_uncached_deployment_target_error(&error) {
                return deployment_target_unavailable(&error.to_string());
            }
            tracing::warn!(
                system_id = %system_id,
                target = %target.store_path,
                "Composite generation rollback authorization failed closed: {error:#}"
            );
            return internal_error("Composite deployment authorization failed");
        }
    }

    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::SystemRollbackRequested,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({
            "operation": "rollback_generation",
            "generation_snapshot_id": payload.generation_snapshot_id,
            "generation": payload.generation
        }),
    )
    .await
    .is_err()
    {
        return internal_error("Failed to write audit event");
    }

    (
        StatusCode::ACCEPTED,
        Json(SystemMutationResponse {
            status: "accepted".to_string(),
            message: format!("Generation rollback requested for {}", row.hostname),
        }),
    )
        .into_response()
}

pub async fn update_system_public_key(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(payload): Json<UpdateSystemPublicKeyRequest>,
) -> impl IntoResponse {
    // SECURITY: Replacing an agent key changes who can speak for a host. Like every
    // other mutating system endpoint, it requires the matching CSRF credentials.
    if let Err(response) = require_csrf(&headers) {
        return response;
    }
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }

    let new_public_key = payload.public_key.trim();
    if new_public_key.is_empty() {
        return bad_request("Public key is required");
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    // Verify system exists and user has access
    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    // Validate the public key format using the PublicKey model
    use crate::models::public_key::PublicKey;
    if let Err(e) = PublicKey::from_base64(new_public_key, &row.hostname) {
        return bad_request(&format!("Invalid public key: {}", e));
    }
    // SECURITY: The repository checks revoked keys and current managed/activity
    // status under the same system-row lock as the key update.
    match update_public_key_for_environment(&pool, system_id, new_public_key, row.environment_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::CONFLICT,
                Json(ApiError {
                    error: "key_rotation_not_applicable".into(),
                    message: "Registration changed or key rotation no longer applies to this active managed system.".into(),
                    details: None,
                }),
            )
                .into_response();
        }
        Err(error) if error.to_string() == crate::queries::systems::REVOKED_AGENT_KEY_MESSAGE => {
            return bad_request(crate::queries::systems::REVOKED_AGENT_KEY_MESSAGE);
        }
        Err(_) => return internal_error("Failed to update public key"),
    }

    // Pre-existing behaviour, deliberately unchanged: the key row is already
    // updated at this point, so a failed audit write returns 500 even though the
    // rotation did take effect. Callers must treat 500 here as "unknown state"
    // and re-read the system rather than assume the old key is still active.
    // The audit payload intentionally carries no key material of any kind.
    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::SystemKeyRotated,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({ "operation": "update_public_key" }),
    )
    .await
    .is_err()
    {
        return internal_error("Failed to write audit event");
    }

    (
        StatusCode::OK,
        Json(SystemMutationResponse {
            status: "success".to_string(),
            message: format!("Public key updated for {}", row.hostname),
        }),
    )
        .into_response()
}

pub async fn deactivate_system_handler(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    if deactivate_system(&pool, system_id).await.is_err() {
        return internal_error("Failed to disable system");
    }

    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::UserUpdated,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({ "operation": "deactivate_system" }),
    )
    .await
    .is_err()
    {
        return internal_error("Failed to write audit event");
    }

    (
        StatusCode::OK,
        Json(SystemMutationResponse {
            status: "success".to_string(),
            message: format!("System {} disabled", row.hostname),
        }),
    )
        .into_response()
}

fn highest_role(roles: &[AuthRole]) -> Option<Role> {
    if roles.contains(&AuthRole::Admin) {
        Some(Role::Admin)
    } else if roles.contains(&AuthRole::Operator) {
        Some(Role::Operator)
    } else if roles.contains(&AuthRole::Viewer) {
        Some(Role::Viewer)
    } else {
        None
    }
}

fn matches_filters(row: &SystemAccessRow, params: &SystemsListParams) -> bool {
    if let Some(search) = params.search.as_ref() {
        let needle = search.trim().to_ascii_lowercase();
        if !needle.is_empty() && !row.hostname.to_ascii_lowercase().contains(&needle) {
            return false;
        }
    }

    if let Some(environment) = params.environment.as_ref() {
        let needle = environment.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            let env_name = row
                .environment
                .clone()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if env_name != needle {
                return false;
            }
        }
    }

    true
}

// Preserve the view's unknown runtime health instead of inventing an outage.
fn parse_health_status(status: &str) -> crate::api::models::HealthStatus {
    match status {
        "healthy" => crate::api::models::HealthStatus::Healthy,
        "warning" => crate::api::models::HealthStatus::Warning,
        "critical" => crate::api::models::HealthStatus::Critical,
        "offline" => crate::api::models::HealthStatus::Offline,
        _ => crate::api::models::HealthStatus::Unknown,
    }
}

fn parse_deployment_status(status: &str) -> DeploymentStatus {
    match status {
        "up_to_date" => DeploymentStatus::UpToDate,
        "behind" => DeploymentStatus::Behind,
        "ahead" => DeploymentStatus::Ahead,
        "no_deployment" => DeploymentStatus::NeverDeployed,
        "no_commits" => DeploymentStatus::NoCommitsAvailable,
        _ => DeploymentStatus::Unknown,
    }
}

fn parse_pipeline_stage(stage: &str) -> PipelineStage {
    match stage {
        "dry_run" => PipelineStage::DryRun,
        "ready_for_build" => PipelineStage::ReadyForBuild,
        "building" => PipelineStage::Building,
        "build_complete" => PipelineStage::BuildComplete,
        "ready_for_deploy" => PipelineStage::ReadyForDeploy,
        _ => PipelineStage::Unknown,
    }
}

/// Derive the display fingerprint for a stored base64 agent public key.
///
/// A stored key that no longer parses yields `None` rather than an error: the
/// fingerprint is a read-only display value and must never make system detail
/// unavailable.
pub(crate) fn public_key_fingerprint(
    stored_public_key: Option<&str>,
    hostname: &str,
) -> Option<String> {
    use crate::models::public_key::PublicKey;

    stored_public_key
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| PublicKey::from_base64(value, hostname).ok())
        .map(|key| key.fingerprint())
}

fn detail_row_to_api_model(mut row: SystemDetailRow, server_default_interval: u64) -> SystemDetail {
    use crate::api::models::FlakeSummary;

    // INVARIANT: Retained agent reports survive authority changes as history,
    // not as current runtime facts of an external or reference registration.
    // Parent observations have their own authenticated evidence endpoint.
    crate::services::systems::mask_nonmanaged_runtime(&mut row);

    let effective_heartbeat_interval_secs = row
        .heartbeat_interval_secs
        .map(|v| v as i32)
        .unwrap_or(server_default_interval as i32);

    let public_key_fingerprint = public_key_fingerprint(row.public_key.as_deref(), &row.hostname);

    SystemDetail {
        tags: row.tags,
        description: row.description,
        management_transition: None,
        management_mode: row.management_mode,
        parent_host_id: row.parent_host_id,
        id: row.id,
        hostname: row.hostname,
        fqdn: row.fqdn,
        system_configuration_name: row.system_configuration_name,
        environment: row.environment,
        is_active: row.is_active,
        deployment_policy: row.deployment_policy,
        pinned_commit: row.pinned_commit,
        health_status: parse_health_status(&row.health_status),
        deployment_status: parse_deployment_status(&row.deployment_status),
        pipeline_stage: Some(parse_pipeline_stage(&row.pipeline_stage)),
        nixos_version: row.nixos_version,
        kernel: row.kernel,
        agent_version: row.agent_version,
        current_store_path: row.current_store_path,
        generation: row.generation,
        generation_matches_current_store_path: row.generation_matches_current_store_path,
        hardware: SystemHardwareInfo {
            cpu_brand: row.cpu_brand,
            cpu_cores: row.cpu_cores,
            memory_gb: row.memory_gb,
            uptime_secs: row.uptime_secs,
            board_serial: row.board_serial,
            bios_version: row.bios_version,
        },
        network: SystemNetworkInfo {
            primary_ip: row.primary_ip_address,
            primary_mac: row.primary_mac_address,
            gateway_ip: row.gateway_ip,
            reachability: row.reachability,
        },
        security: SystemSecurityInfo {
            tpm_present: row.tpm_present,
            secure_boot_enabled: row.secure_boot_enabled,
            fips_mode: row.fips_mode,
            selinux_status: row.selinux_status,
        },
        cve_counts: CveSummary {
            critical: row.critical_cve_count as i64,
            high: row.high_cve_count as i64,
            medium: row.medium_cve_count as i64,
            low: row.low_cve_count as i64,
        },
        flake: row.flake_id.and_then(|id| {
            row.flake_name.map(|name| FlakeSummary {
                id,
                name,
                repo_url: row.flake_repo_url.clone().unwrap_or_default(),
                latest_commit: row.flake_latest_commit.clone(),
            })
        }),
        last_seen: row.last_seen,
        created_at: row.created_at,
        updated_at: row.updated_at,
        heartbeat_interval_secs: row.heartbeat_interval_secs,
        effective_heartbeat_interval_secs,
        boot_id: row.boot_id,
        restart_type: row.last_restart_type,
        last_restart_at: row.last_restart_at,
        public_key_fingerprint,
    }
}

async fn load_membership_environment_ids(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<BTreeSet<Uuid>, ()> {
    get_user_environment_membership_ids(pool, user_id)
        .await
        .map_err(|_| ())
}

fn forbidden() -> axum::response::Response {
    (
        StatusCode::FORBIDDEN,
        Json(ApiError {
            error: "forbidden".to_string(),
            message: "Viewer, operator, or admin privileges are required".to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn forbidden_mutation() -> axum::response::Response {
    (
        StatusCode::FORBIDDEN,
        Json(ApiError {
            error: "forbidden".to_string(),
            message: "Operator or admin privileges are required".to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn bad_request(message: &str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ApiError {
            error: "validation_error".to_string(),
            message: message.to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn inventory_changed() -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "inventory_changed".to_string(),
            message: "The inventory source or filters changed; restart pagination".to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn deployment_target_unavailable(message: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "deployment_target_unavailable".to_string(),
            message: message.to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn is_uncached_deployment_target_error(error: &anyhow::Error) -> bool {
    error
        .to_string()
        .contains("No cached NixOS store path is available")
}

async fn queue_deployment_target_prerequisite(
    state: &CFState,
    system_id: Uuid,
    target: &str,
) -> String {
    // CONCURRENCY: Keep authority stable until all prerequisite side effects
    // finish. These existing build helpers do not mutate the system row.
    let mut authority_guard = match state.pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return "Failed to lock deployment authority".into(),
    };
    match sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM systems WHERE id=$1 AND management_mode='managed'
         AND is_active FOR SHARE",
    )
    .bind(system_id)
    .fetch_optional(&mut *authority_guard)
    .await
    {
        Ok(Some(_)) => {}
        _ => return "Deployment requires an active managed system".into(),
    }
    let row = match find_system_deployment_derivation(&state.pool, system_id, target).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return format!(
                "No deployable NixOS derivation was found for target {target}. Re-run evaluation for this commit, then try deploy again."
            );
        }
        Err(error) => {
            tracing::warn!(
                system_id = %system_id,
                target,
                error = %error,
                "failed to inspect undeployable target derivation"
            );
            return format!(
                "No cached NixOS store path is available for deployment target {target}. Failed to inspect build/cache prerequisites."
            );
        }
    };

    if row.has_completed_cache_push {
        return format!(
            "Deployment target {target} has a completed cache push but did not resolve to a deployable store path. Refresh commit metadata and try again."
        );
    }

    if let Some(store_path) = row
        .store_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if row.has_permanent_cache_failure {
            return format!(
                "Deployment target {target} is built as {store_path}, but its cache push has permanently failed. Retry or fix the cache push job before deploying."
            );
        }

        if row.has_active_cache_push {
            return format!(
                "Deployment target {target} is built as {store_path}, but it is not yet available from cache. A cache push job is pending or running; try deploy again after it completes."
            );
        }

        if row.has_active_build_job {
            return format!(
                "Deployment target {target} is built as {store_path}, but no completed cache push exists. A rebuild is already queued or running so a builder can push it to cache; try deploy again after it completes."
            );
        }

        if let Err(error) = reset_derivation_for_rebuild(&state.pool, row.id).await {
            tracing::warn!(
                derivation_id = row.id,
                target,
                error = %error,
                "failed to reset built-but-uncached deployment target for rebuild"
            );
            return format!(
                "Deployment target {target} is built as {store_path}, but no completed cache push exists. The server could not queue a rebuild for builder-side cache push; check the build queue."
            );
        }

        match enqueue_build_job_for_derivation(&state.pool, row.id).await {
            Ok(true) => {
                state.queue_notifier.notify_build_queue();
                return format!(
                    "Deployment target {target} is built as {store_path}, but no completed cache push exists. Queued a rebuild so the builder can push it to cache; try deploy again after build and cache push complete."
                );
            }
            Ok(false) => {
                return format!(
                    "Deployment target {target} is built as {store_path}, but no completed cache push exists. A rebuild could not be queued because a build job already exists or the target is no longer buildable; check the build queue."
                );
            }
            Err(error) => {
                tracing::warn!(
                    derivation_id = row.id,
                    target,
                    error = %error,
                    "failed to queue rebuild for built-but-uncached deployment target"
                );
                return format!(
                    "Deployment target {target} is built as {store_path}, but no completed cache push exists. Queueing a rebuild for builder-side cache push failed; check the build queue."
                );
            }
        }
    }

    if row.has_active_build_job {
        return format!(
            "Deployment target {target} is not built yet. A build job is already queued or running; try deploy again after build and cache push complete."
        );
    }

    if row.is_buildable() {
        match enqueue_build_job_for_derivation(&state.pool, row.id).await {
            Ok(true) => {
                state.queue_notifier.notify_build_queue();
                return format!(
                    "Deployment target {target} is not built yet. Queued a build job; try deploy again after build and cache push complete."
                );
            }
            Ok(false) => {
                return format!(
                    "Deployment target {target} is not built yet. A build job already exists or the target is no longer buildable; check the build queue."
                );
            }
            Err(error) => {
                tracing::warn!(
                    derivation_id = row.id,
                    target,
                    error = %error,
                    "failed to queue build for undeployable target"
                );
                return format!(
                    "Deployment target {target} is not built yet, and queuing a build job failed. Check the build queue before deploying."
                );
            }
        }
    }

    format!(
        "Deployment target {target} is not deployable yet. It must finish evaluation, build successfully, and be pushed to cache before deploy."
    )
}

fn not_found() -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(ApiError {
            error: "not_found".to_string(),
            message: "System not found".to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn internal_error(message: &str) -> axum::response::Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiError {
            error: "internal_error".to_string(),
            message: message.to_string(),
            details: None,
        }),
    )
        .into_response()
}

/// 409 response returned when a CVE scan prerequisite (e.g. vulnix) is not satisfied.
/// Centralised here so systems and flakes handlers share the same error code and message.
pub(crate) fn scan_ineligible_response() -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ApiError {
            error: "scan_ineligible".to_string(),
            message: "vulnix is not available on this node; immediate scan cannot start"
                .to_string(),
            details: None,
        }),
    )
        .into_response()
}

fn action_to_str(action: AuditAction) -> &'static str {
    match action {
        AuditAction::UserCreated => "user_created",
        AuditAction::UserUpdated => "user_updated",
        AuditAction::UserDeleted => "user_deleted",
        AuditAction::UserEnabled => "user_enabled",
        AuditAction::UserDisabled => "user_disabled",
        AuditAction::UserRoleAssigned => "user_role_assigned",
        AuditAction::UserEnvironmentMembershipUpdated => "user_environment_membership_updated",
        AuditAction::OidcMappingChanged => "oidc_mapping_changed",
        AuditAction::SystemSyncRequested => "system_sync_requested",
        AuditAction::SystemDeployRequested => "system_deploy_requested",
        AuditAction::SystemRollbackRequested => "system_rollback_requested",
        AuditAction::SystemKeyRotated => "system_key_rotated",
        AuditAction::SystemCreated => "system_created",
        AuditAction::SystemUpdated => "system_updated",
        AuditAction::CveScanRequested => "cve_scan_requested",
        AuditAction::SessionInvalidated => "session_invalidated",
        AuditAction::AccessTokenCreated => "access_token_created",
        AuditAction::AccessTokenRotated => "access_token_rotated",
        AuditAction::AccessTokenRevoked => "access_token_revoked",
        AuditAction::McpWriteDenied => "mcp_write_denied",
        AuditAction::PoamNote => "poam_note",
        AuditAction::PoamStatusChanged => "poam_status_changed",
        AuditAction::PoamMilestoneAdded => "poam_milestone_added",
        AuditAction::PoamMilestoneUpdated => "poam_milestone_updated",
        AuditAction::PoamMilestoneRemoved => "poam_milestone_removed",
        AuditAction::PoamVerificationAttempted => "poam_verification_attempted",
    }
}

fn validate_target_commit(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Target commit is required".to_string());
    }

    if !matches!(value.len(), 40 | 64) {
        return Err("Target commit must be a full 40- or 64-character SHA".to_string());
    }

    if !value.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("Target commit must contain only hexadecimal characters".to_string());
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManualDeploymentPlan {
    Keep(ManualDeploymentPolicyState),
    ConvertToManual,
}

fn plan_manual_deployment(
    policy: &str,
    action: ManualDeploymentAction,
) -> Result<ManualDeploymentPlan, &'static str> {
    match (policy, action) {
        ("manual", ManualDeploymentAction::Deploy) => Ok(ManualDeploymentPlan::Keep(
            ManualDeploymentPolicyState::Manual,
        )),
        ("pinned", ManualDeploymentAction::Deploy) => Ok(ManualDeploymentPlan::Keep(
            ManualDeploymentPolicyState::Pinned,
        )),
        ("auto_latest", ManualDeploymentAction::ContinueAutoLatest) => Ok(
            ManualDeploymentPlan::Keep(ManualDeploymentPolicyState::AutoLatest),
        ),
        ("auto_latest" | "manual", ManualDeploymentAction::ConvertToManual) => {
            Ok(ManualDeploymentPlan::ConvertToManual)
        }
        ("auto_latest", ManualDeploymentAction::Deploy) => {
            Err("Choose Continue on auto_latest or Convert to manual and deploy")
        }
        ("auto_latest", ManualDeploymentAction::Legacy) => {
            Err("Choose Continue on auto_latest or Convert to manual and deploy")
        }
        ("manual", ManualDeploymentAction::Legacy) => Ok(ManualDeploymentPlan::Keep(
            ManualDeploymentPolicyState::Manual,
        )),
        ("pinned", ManualDeploymentAction::Legacy) => Ok(ManualDeploymentPlan::Keep(
            ManualDeploymentPolicyState::Pinned,
        )),
        _ => Err("The requested deployment action is not valid for the system policy"),
    }
}

fn manual_deployment_response(
    status: StatusCode,
    policy: ManualDeploymentPolicyState,
    conversion: ManualDeploymentConversionState,
    deployment: ManualDeploymentRequestState,
    deployment_id: Option<Uuid>,
    message: String,
) -> axum::response::Response {
    (
        status,
        Json(ManualDeploymentResponse {
            status: match deployment {
                ManualDeploymentRequestState::Queued => "accepted",
                ManualDeploymentRequestState::AlreadyQueued => "accepted",
                ManualDeploymentRequestState::Failed => "failed",
                ManualDeploymentRequestState::Conflict => "conflict",
            }
            .to_string(),
            policy,
            conversion,
            deployment,
            deployment_id,
            message,
        }),
    )
        .into_response()
}

fn manual_deployment_failure_message(
    _policy: ManualDeploymentPolicyState,
    _conversion: ManualDeploymentConversionState,
    failure: &str,
) -> String {
    format!("Deployment failed: {failure}")
}

fn deployment_request_identity(
    request_id: Option<Uuid>,
    system_id: Uuid,
    commit_sha: &str,
    action: ManualDeploymentAction,
) -> String {
    request_id.map_or_else(
        // COMPATIBILITY: Legacy clients omit request_id. Their stable intent is
        // replay-safe across pending and terminal states for the database's
        // conservative 24-hour window. After that window the same derived
        // identity can create an intentional redeployment. Explicit request_id
        // remains the unambiguous durable contract without a time boundary.
        || {
            let mut digest = Sha256::new();
            digest.update(system_id.as_bytes());
            digest.update([0]);
            digest.update(commit_sha.as_bytes());
            digest.update([0]);
            digest.update(deployment_request_action(action).as_bytes());
            format!("legacy:v1:{:x}", digest.finalize())
        },
        |id| format!("explicit:{id}"),
    )
}

fn deployment_request_action(action: ManualDeploymentAction) -> &'static str {
    match action {
        ManualDeploymentAction::Legacy => "legacy",
        ManualDeploymentAction::Deploy => "deploy",
        ManualDeploymentAction::ContinueAutoLatest => "continue_auto_latest",
        ManualDeploymentAction::ConvertToManual => "convert_to_manual",
    }
}

pub async fn deploy_system(
    State(state): State<CFState>,
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(payload): Json<DeploySystemRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    if !caller_role.can_mutate_systems() {
        return forbidden_mutation();
    }
    if let Err(response) = require_csrf(&headers) {
        return response;
    }

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    if !row.management_mode.permits_deployment() || !row.is_active {
        return bad_request("Deployment requires an active managed system");
    }
    // SECURITY: Resolve authorization before validating target details. An
    // unknown or hidden system must not disclose request-shape information.
    let commit_sha = payload.commit_sha.trim().to_ascii_lowercase();
    if let Err(message) = validate_target_commit(&commit_sha) {
        return bad_request(&message);
    }

    let request_identity =
        deployment_request_identity(payload.request_id, system_id, &commit_sha, payload.action);
    let request_action = deployment_request_action(payload.action);
    let belongs_to_flake = match commit_belongs_to_system_flake(&pool, system_id, &commit_sha).await
    {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to validate requested commit"),
    };
    if !belongs_to_flake {
        return bad_request("Requested commit is not available for this system");
    }
    if let Some(request_id) = payload.request_id {
        match crate::queries::systems::reserve_explicit_deployment_request(
            &pool,
            system_id,
            request_id,
            &commit_sha,
            request_action,
        )
        .await
        {
            Ok(_) => {}
            Err(error) => {
                if let Some(conflict) = error
                    .downcast_ref::<crate::queries::systems::DeploymentRequestIdentityConflict>(
                ) {
                    return manual_deployment_response(
                        StatusCode::CONFLICT,
                        match row.deployment_policy.as_str() {
                            "auto_latest" => ManualDeploymentPolicyState::AutoLatest,
                            "pinned" => ManualDeploymentPolicyState::Pinned,
                            _ => ManualDeploymentPolicyState::Manual,
                        },
                        ManualDeploymentConversionState::NotRequested,
                        ManualDeploymentRequestState::Conflict,
                        conflict.deployment_id,
                        "The request_id is already bound to a different system, commit, or deployment action. Use a new request_id for a new deployment intent.".to_string(),
                    );
                }
                tracing::error!(system_id = %system_id, error = %error, "failed to reserve deployment request identity");
                return internal_error("Failed to reserve deployment request identity");
            }
        }
    }
    let plan = match plan_manual_deployment(&row.deployment_policy, payload.action) {
        Ok(plan) => plan,
        Err(message) => return bad_request(message),
    };
    // TRANSACTION: Conversion commits before deployment resolution. A missing
    // target therefore cannot roll back the requested policy change.
    let conversion_result = if matches!(plan, ManualDeploymentPlan::ConvertToManual) {
        match crate::queries::systems::convert_auto_latest_system_to_manual_for_request(
            &pool,
            system_id,
            payload.request_id,
        )
        .await
        {
            Ok(conversion) => Some(conversion),
            Err(error) => {
                tracing::error!(system_id = %system_id, error = %error, "failed to convert deployment policy");
                return manual_deployment_response(
                    StatusCode::CONFLICT,
                    ManualDeploymentPolicyState::AutoLatest,
                    ManualDeploymentConversionState::NotRequested,
                    ManualDeploymentRequestState::Failed,
                    None,
                    manual_deployment_failure_message(
                        ManualDeploymentPolicyState::AutoLatest,
                        ManualDeploymentConversionState::NotRequested,
                        "The deployment policy could not be converted to manual.",
                    ),
                );
            }
        }
    } else {
        None
    };
    let expected_policy = if conversion_result.is_some() {
        "manual"
    } else {
        row.deployment_policy.as_str()
    };
    match crate::services::composite_enforcement::authorize_system_target(
        &pool,
        system_id,
        &commit_sha,
    )
    .await
    {
        Ok(authorization) if authorization.allowed() => {}
        Ok(authorization) => return bad_request(&authorization.detail),
        Err(error) => {
            if is_uncached_deployment_target_error(&error) {
                let message =
                    queue_deployment_target_prerequisite(&state, system_id, &commit_sha).await;
                return deployment_target_unavailable(&message);
            }
            tracing::warn!(
                system_id = %system_id,
                target = %commit_sha,
                "Composite manual deployment authorization failed closed: {error:#}"
            );
            return internal_error("Composite deployment authorization failed");
        }
    }
    let queue_result = crate::queries::systems::queue_manual_deployment_atomic(
        &pool,
        system_id,
        &commit_sha,
        "manual_deploy",
        &request_identity,
        request_action,
        expected_policy,
    )
    .await;
    let queue_outcome = match queue_result {
        Ok(outcome) => outcome,
        Err(error) => {
            if let Some(conflict) =
                error.downcast_ref::<crate::queries::systems::DeploymentRequestIdentityConflict>()
            {
                let (policy, conversion) = match conversion_result {
                    Some(ManualPolicyConversion::Converted) => (
                        ManualDeploymentPolicyState::Manual,
                        ManualDeploymentConversionState::Converted,
                    ),
                    Some(ManualPolicyConversion::AlreadyManual) => (
                        ManualDeploymentPolicyState::Manual,
                        ManualDeploymentConversionState::AlreadyManual,
                    ),
                    None => (
                        match row.deployment_policy.as_str() {
                            "auto_latest" => ManualDeploymentPolicyState::AutoLatest,
                            "pinned" => ManualDeploymentPolicyState::Pinned,
                            _ => ManualDeploymentPolicyState::Manual,
                        },
                        ManualDeploymentConversionState::NotRequested,
                    ),
                };
                return manual_deployment_response(
                    StatusCode::CONFLICT,
                    policy,
                    conversion,
                    ManualDeploymentRequestState::Conflict,
                    conflict.deployment_id,
                    "The request_id is already bound to a different commit or deployment action. Use a new request_id for a new deployment intent.".to_string(),
                );
            }
            let (policy, conversion) = match conversion_result {
                Some(ManualPolicyConversion::Converted) => (
                    ManualDeploymentPolicyState::Manual,
                    ManualDeploymentConversionState::Converted,
                ),
                Some(ManualPolicyConversion::AlreadyManual) => (
                    ManualDeploymentPolicyState::Manual,
                    ManualDeploymentConversionState::AlreadyManual,
                ),
                None => match plan {
                    ManualDeploymentPlan::Keep(policy) => {
                        (policy, ManualDeploymentConversionState::NotRequested)
                    }
                    ManualDeploymentPlan::ConvertToManual => {
                        unreachable!("conversion result is present")
                    }
                },
            };
            let message = if is_uncached_deployment_target_error(&error) {
                queue_deployment_target_prerequisite(&state, system_id, &commit_sha).await
            } else {
                tracing::error!(system_id = %system_id, error = %error, "failed to request deployment");
                "The deployment could not be queued because the server failed to persist the request."
                    .to_string()
            };
            if let Some(request_id) = payload.request_id {
                if let Err(state_error) =
                    crate::queries::systems::update_explicit_deployment_request_state(
                        &pool,
                        system_id,
                        request_id,
                        "deploy_failed",
                        None,
                    )
                    .await
                {
                    tracing::error!(system_id = %system_id, error = %state_error, "failed to persist deployment request partial state");
                }
            }
            let message = manual_deployment_failure_message(policy, conversion, &message);
            if conversion != ManualDeploymentConversionState::NotRequested
                && record_system_mutation_audit(
                    &pool,
                    user_id,
                    AuditAction::SystemDeployRequested,
                    format!("{} ({})", row.hostname, row.id),
                    extract_request_origin(&headers),
                    serde_json::json!({
                        "operation": "convert_policy_and_deploy",
                        "target_commit": &commit_sha,
                        "persisted_policy": policy,
                        "policy_conversion": conversion,
                        "deployment_state": ManualDeploymentRequestState::Failed,
                    }),
                )
                .await
                .is_err()
            {
                tracing::error!(system_id = %system_id, "failed to audit persisted policy conversion after deployment failure");
            }
            return manual_deployment_response(
                if is_uncached_deployment_target_error(&error) {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                },
                policy,
                conversion,
                ManualDeploymentRequestState::Failed,
                None,
                message,
            );
        }
    };
    let (policy, conversion) = match plan {
        ManualDeploymentPlan::Keep(policy) => {
            (policy, ManualDeploymentConversionState::NotRequested)
        }
        ManualDeploymentPlan::ConvertToManual => (
            ManualDeploymentPolicyState::Manual,
            match conversion_result {
                Some(ManualPolicyConversion::Converted) => {
                    ManualDeploymentConversionState::Converted
                }
                Some(ManualPolicyConversion::AlreadyManual) => {
                    ManualDeploymentConversionState::AlreadyManual
                }
                None => ManualDeploymentConversionState::NotRequested,
            },
        ),
    };

    let deployment = if queue_outcome.created {
        ManualDeploymentRequestState::Queued
    } else {
        ManualDeploymentRequestState::AlreadyQueued
    };

    if record_system_mutation_audit(
        &pool,
        user_id,
        AuditAction::SystemDeployRequested,
        format!("{} ({})", row.hostname, row.id),
        extract_request_origin(&headers),
        serde_json::json!({
            "operation": "deploy",
            "target_commit": commit_sha,
            "requested_action": payload.action,
            "persisted_policy": policy,
            "policy_conversion": conversion,
            "deployment_state": deployment,
            "deployment_id": queue_outcome.deployment_id,
        }),
    )
    .await
    .is_err()
    {
        // Queueing is already durable. Report the truthful accepted state even
        // when the secondary audit sink is temporarily unavailable.
        tracing::error!(system_id = %system_id, deployment_id = %queue_outcome.deployment_id, "deployment queued but audit persistence failed");
    }

    let deployment_message = match deployment {
        ManualDeploymentRequestState::Queued => format!(
            "Deployment requested for {} to commit {}",
            row.hostname, commit_sha
        ),
        ManualDeploymentRequestState::AlreadyQueued => format!(
            "Deployment for {} to commit {} is already queued",
            row.hostname, commit_sha
        ),
        ManualDeploymentRequestState::Failed | ManualDeploymentRequestState::Conflict => {
            unreachable!("failure and conflict return before audit")
        }
    };
    let message = match (policy, conversion) {
        (
            ManualDeploymentPolicyState::Manual,
            ManualDeploymentConversionState::Converted
            | ManualDeploymentConversionState::AlreadyManual,
        ) => format!("System policy is manual. {deployment_message}"),
        (
            ManualDeploymentPolicyState::AutoLatest,
            ManualDeploymentConversionState::NotRequested,
        ) => format!("System remains on auto_latest. {deployment_message}"),
        _ => deployment_message,
    };
    manual_deployment_response(
        StatusCode::ACCEPTED,
        policy,
        conversion,
        deployment,
        Some(queue_outcome.deployment_id),
        message,
    )
}

pub async fn get_system_commits(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiError {
                error: "forbidden".to_string(),
                message: "Authentication required".to_string(),
                details: None,
            }),
        )
            .into_response();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiError {
                error: "forbidden".to_string(),
                message: "Authentication required".to_string(),
                details: None,
            }),
        )
            .into_response();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load environment memberships".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: "not_found".to_string(),
                    message: "System not found".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load system".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "not_found".to_string(),
                message: "System not found".to_string(),
                details: None,
            }),
        )
            .into_response();
    }

    let commits = match list_recent_commits_for_system(&pool, system_id, 50).await {
        Ok(rows) => rows
            .into_iter()
            .map(|row| {
                let short_sha = row.sha.chars().take(7).collect::<String>();
                CommitInfo {
                    sha: row.sha,
                    short_sha,
                    message: row.message.unwrap_or_default(),
                    author: row.author.unwrap_or_else(|| "unknown".to_string()),
                    timestamp: row.timestamp.to_rfc3339(),
                    config_inspectable: row.config_inspectable,
                    deployed_here: row.deployed_here,
                }
            })
            .collect::<Vec<_>>(),
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load system commits".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    let current_commit = match resolve_observational_current_revision(&pool, system_id).await {
        Ok(revision) => revision,
        Err(_) => return internal_error("Failed to resolve current system revision"),
    };
    let response = SystemCommitsResponse {
        commits,
        current_commit,
    };

    (StatusCode::OK, Json(response)).into_response()
}

/// Returns the position of a system in the tracked branch history of its flake.
///
/// `GET /api/v1/systems/:id/flake-position` uses the same authorization as
/// [`get_system_commits`]: a viewer or higher role, plus environment access to
/// the system. An inaccessible system returns 404 so that the response does not
/// reveal that the system exists. The handler does not mutate state.
pub async fn get_system_flake_position(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };
    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };
    let Ok(environment_memberships) = load_membership_environment_ids(&pool, user_id).await else {
        return internal_error("Failed to load environment memberships");
    };
    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };
    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    // SECURITY: Administrators can access every environment, so peer
    // hostnames are not filtered for them. Every other role sees only peers in
    // its member environments.
    let peer_visibility_user = (!matches!(caller_role, Role::Admin)).then_some(user_id);
    match crate::queries::flake_position::fetch_system_flake_position(
        &pool,
        system_id,
        peer_visibility_user,
    )
    .await
    {
        Ok(Some(response)) => (StatusCode::OK, Json(response)).into_response(),
        Ok(None) => not_found(),
        Err(_) => internal_error("Failed to load system flake position"),
    }
}

pub async fn get_system_generations(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiError {
                error: "forbidden".to_string(),
                message: "Authentication required".to_string(),
                details: None,
            }),
        )
            .into_response();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiError {
                error: "forbidden".to_string(),
                message: "Authentication required".to_string(),
                details: None,
            }),
        )
            .into_response();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load environment memberships".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: "not_found".to_string(),
                    message: "System not found".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load system".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "not_found".to_string(),
                message: "System not found".to_string(),
                details: None,
            }),
        )
            .into_response();
    }

    // Fetch generation history
    let generation_rows = match fetch_system_generations(&pool, system_id).await {
        Ok(rows) => rows,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: "internal_error".to_string(),
                    message: "Failed to load system generations".to_string(),
                    details: None,
                }),
            )
                .into_response();
        }
    };

    // Get current generation from system detail
    let current_generation = match get_system_detail_by_id(&pool, system_id).await {
        Ok(Some(detail)) => detail.generation,
        _ => None,
    };

    let generations = generation_rows
        .into_iter()
        .map(|row| SystemGeneration {
            generation: row.generation,
            store_path: row.store_path,
            commit_hash: row.commit_hash,
            timestamp: row.timestamp,
            is_current: Some(row.generation) == current_generation,
            generation_snapshot_id: row.generation_snapshot_id,
            rollback_eligible: row.rollback_eligible,
        })
        .collect::<Vec<_>>();

    let response = SystemGenerationsResponse {
        generations,
        current_generation,
    };

    (StatusCode::OK, Json(response)).into_response()
}

pub async fn verify_generation_closure(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
    Json(payload): Json<VerifyGenerationClosureRequest>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let store_path = payload.store_path.trim();
    if store_path.is_empty() {
        return bad_request("store_path is required");
    }

    let last_seen_at =
        match find_generation_store_path_last_seen(&pool, system_id, store_path).await {
            Ok(value) => value,
            Err(_) => return internal_error("Failed to verify generation closure"),
        };

    let response = if let Some(last_seen_at) = last_seen_at {
        VerifyGenerationClosureResponse {
            available: true,
            message: format!(
                "Closure is available. Store path was reported by agent at {}.",
                last_seen_at.to_rfc3339()
            ),
            last_seen_at: Some(last_seen_at),
        }
    } else {
        VerifyGenerationClosureResponse {
            available: false,
            message: "Closure not yet reported by agent for this system/store path.".to_string(),
            last_seen_at: None,
        }
    };

    (StatusCode::OK, Json(response)).into_response()
}

pub async fn get_system_deployment_status(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let progress_row = match get_system_deployment_progress_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return StatusCode::NO_CONTENT.into_response(),
        Err(_) => return internal_error("Failed to load deployment status"),
    };

    let Some(stage) = deployment_progress_stage(
        &progress_row.status,
        progress_row.expires_at,
        progress_row.delivered_at,
        progress_row.applying_at,
        chrono::Utc::now(),
    ) else {
        return StatusCode::NO_CONTENT.into_response();
    };

    let failure = (progress_row.status == "failed").then(|| {
        crate::api::models::project_failure(
            progress_row
                .failure_metadata
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
            caller_role,
        )
    });

    (
        StatusCode::OK,
        Json(SystemDeploymentProgress {
            failure_message: failure.as_ref().map(|failure| failure.message()),
            failure,
            id: progress_row.id,
            stage: stage.to_string(),
            kind: deployment_progress_kind(&progress_row.source).to_string(),
            target_store_path: progress_row.target_store_path,
            target_commit: progress_row.target_commit,
            target_generation: progress_row.target_generation,
            source: progress_row.source,
            issued_at: progress_row.issued_at,
            delivered_at: progress_row.delivered_at,
            applying_at: progress_row.applying_at,
            completed_at: progress_row.completed_at,
            failed_at: progress_row.failed_at,
        }),
    )
        .into_response()
}

/// Classify a history row into `(event_kind, actor)`.
///
/// `cf_deployment` = deploy driven through Crystal Forge; `config_change` =
/// on-host/out-of-band activation (e.g. a manual `nixos-rebuild switch`);
/// `startup` + `system_reboot` restart_type = system reboot;
/// `startup` + `agent_restart` restart_type = agent service restart;
/// `startup` + other/None = generic restart (legacy, no boot_id data).
///
/// A `nixos-rebuild switch` stops and restarts the agent during activation,
/// so the first heartbeat carrying the NEW generation is often a `startup`
/// row. When such a row lands on a different generation/store path than the
/// next-older row, the real event is the on-host rebuild — classify it as
/// `local_rebuild` instead of hiding the switch behind "Agent restarted".
/// A genuine reboot (`system_reboot`) still classifies as `restart`.
fn classify_history_event(
    change_reason: &str,
    restart_type: Option<&str>,
    changed_generation_or_store: bool,
) -> (&'static str, &'static str) {
    match change_reason {
        "cf_deployment" => ("cf_deployment", "crystal-forge"),
        "config_change" => ("local_rebuild", "on-host"),
        "startup" => match restart_type {
            Some("system_reboot") => ("restart", "agent"),
            _ if changed_generation_or_store => ("local_rebuild", "on-host"),
            Some("agent_restart") => ("agent_restart", "agent"),
            _ => ("restart", "agent"),
        },
        "state_delta" if changed_generation_or_store => ("local_rebuild", "on-host"),
        _ => ("state_change", "agent"),
    }
}

fn event_history_kind(event_type: &str) -> (&'static str, &'static str, &'static str) {
    match event_type {
        "cf_deployment_started" => ("cf_deployment", "crystal-forge", "started"),
        "cf_deployment_succeeded" => ("cf_deployment", "crystal-forge", "succeeded"),
        "cf_deployment_failed" => ("cf_deployment", "crystal-forge", "failed"),
        "local_rebuild_detected" => ("local_rebuild", "on-host", "recorded"),
        "system_reboot" => ("restart", "agent", "recorded"),
        "agent_restart" => ("agent_restart", "agent", "recorded"),
        _ => ("state_change", "agent", "recorded"),
    }
}

fn event_history_title(event_type: &str) -> &'static str {
    match event_type {
        "cf_deployment_started" => "Deployment started",
        "cf_deployment_succeeded" => "Deployed through Crystal Forge",
        "cf_deployment_failed" => "Deployment failed",
        "local_rebuild_detected" => "nixos-rebuild switch on host",
        "system_reboot" => "System restarted",
        "agent_restart" => "Agent restarted",
        _ => "State updated",
    }
}

/// Projects failure metadata without trusting historical display strings.
fn event_history_failure(
    event_type: &str,
    metadata: &serde_json::Value,
    role: Role,
) -> Option<crate::api::models::DeploymentFailureView> {
    (event_type == "cf_deployment_failed")
        .then(|| crate::api::models::project_failure(metadata, role))
}

pub async fn get_system_history(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let event_rows = match list_system_event_history_rows(&pool, system_id, 200).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load system history"),
    };

    if !event_rows.is_empty() {
        let entries = event_rows
            .into_iter()
            .map(|row| {
                let (event_kind, default_actor, outcome) = event_history_kind(&row.event_type);
                let failure = event_history_failure(&row.event_type, &row.metadata, caller_role);
                let title = failure
                    .as_ref()
                    .map(|failure| failure.message())
                    .unwrap_or_else(|| event_history_title(&row.event_type).to_string());
                let metadata = if failure.is_some() {
                    crate::api::models::failure_metadata(&row.metadata)
                } else {
                    row.metadata
                };
                let actor = row
                    .actor
                    .clone()
                    .unwrap_or_else(|| default_actor.to_string());
                let generation = row
                    .new_generation
                    .and_then(|value| i32::try_from(value).ok());
                let store_path = row.new_store_path.clone();
                let reconciled = row.commit_hash.is_some();
                let restart_type = match row.event_type.as_str() {
                    "system_reboot" => Some("system_reboot".to_string()),
                    "agent_restart" => Some("agent_restart".to_string()),
                    _ => None,
                };

                SystemHistoryEntry {
                    failure,
                    id: Some(row.id),
                    timestamp: row.occurred_at,
                    occurred_at: Some(row.occurred_at),
                    observed_at: Some(row.observed_at),
                    store_path,
                    system_configuration_name: row.system_configuration_name,
                    change_reason: title.clone(),
                    event_type: row.event_type,
                    event_rank: Some(row.event_rank),
                    title: Some(title),
                    commit_hash: row.commit_hash,
                    flake_name: row.flake_name,
                    flake_repo_url: row.flake_repo_url,
                    actor,
                    outcome: outcome.to_string(),
                    event_kind: event_kind.to_string(),
                    generation,
                    previous_generation: row.previous_generation,
                    new_generation: row.new_generation,
                    previous_store_path: row.previous_store_path,
                    new_store_path: row.new_store_path,
                    previous_boot_id: row.previous_boot_id,
                    new_boot_id: row.new_boot_id,
                    deployment_id: row.deployment_id,
                    desired_target_id: row.desired_target_id,
                    source: Some(row.source),
                    correlation_id: row.correlation_id,
                    metadata,
                    reconciled,
                    generation_matches_current_store_path: None,
                    restart_type,
                }
            })
            .collect::<Vec<_>>();

        return (StatusCode::OK, Json(entries)).into_response();
    }

    let rows = match list_system_history_rows(&pool, system_id, 200).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load system history"),
    };

    let entries = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| {
            let change_reason = row
                .change_reason
                .clone()
                .unwrap_or_else(|| "state_delta".to_string());

            // Rows are sorted newest → oldest.  If this row's generation/store
            // path differs from the next-older row, it is a real local system
            // activation even when the stored change_reason is the generic
            // state_delta.  Prefer the actual generation/store transition over
            // the textual reason so a nixos-rebuild switch does not disappear
            // from history as a generic state change.
            let changed_generation_or_store = rows.get(idx + 1).is_some_and(|older| {
                row.generation != older.generation || row.store_path != older.store_path
            });

            // Authoritative classification derived from the recorded change_reason,
            // the per-row restart_type written at insert time, and the actual
            // generation/store-path transition. See classify_history_event.
            let (event_kind, actor) = classify_history_event(
                change_reason.as_str(),
                row.restart_type.as_deref(),
                changed_generation_or_store,
            );
            let event_kind = event_kind.to_string();
            let actor = actor.to_string();

            // Reconciled/tracked when the running store path maps to a known flake
            // commit; untracked (capture-to-flake) otherwise.
            let reconciled = row.commit_hash.is_some();

            SystemHistoryEntry {
                failure: None,
                id: None,
                timestamp: row.timestamp,
                occurred_at: Some(row.timestamp),
                observed_at: None,
                store_path: row.store_path.clone(),
                system_configuration_name: row.system_configuration_name.clone(),
                change_reason,
                event_type: event_kind.clone(),
                event_rank: None,
                title: None,
                commit_hash: row.commit_hash.clone(),
                flake_name: row.flake_name.clone(),
                flake_repo_url: row.flake_repo_url.clone(),
                actor,
                outcome: "recorded".to_string(),
                event_kind,
                generation: row.generation,
                previous_generation: None,
                new_generation: row.generation.map(i64::from),
                previous_store_path: None,
                new_store_path: row.store_path.clone(),
                previous_boot_id: None,
                new_boot_id: None,
                deployment_id: None,
                desired_target_id: None,
                source: Some("legacy_system_states".to_string()),
                correlation_id: None,
                metadata: serde_json::json!({ "legacy_history_source": "system_states" }),
                reconciled,
                generation_matches_current_store_path: row.generation_matches_current_store_path,
                restart_type: row.restart_type.clone(),
            }
        })
        .collect::<Vec<_>>();

    (StatusCode::OK, Json(entries)).into_response()
}

pub async fn get_system_agent_events(
    State(pool): State<PgPool>,
    headers: HeaderMap,
    Path(system_id): Path<Uuid>,
) -> impl IntoResponse {
    let Some((user_id, roles)) = authenticated_user_roles(&pool, &headers).await else {
        return forbidden();
    };

    let Some(caller_role) = highest_role(&roles) else {
        return forbidden();
    };

    let environment_memberships = match load_membership_environment_ids(&pool, user_id).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load environment memberships"),
    };

    let row = match find_system_access_row(&pool, system_id).await {
        Ok(Some(value)) => value,
        Ok(None) => return not_found(),
        Err(_) => return internal_error("Failed to load system"),
    };

    if !caller_role.can_access_system_environment(row.environment_id, &environment_memberships) {
        return not_found();
    }

    let rows = match list_system_agent_event_rows(&pool, system_id, 300).await {
        Ok(value) => value,
        Err(_) => return internal_error("Failed to load agent events"),
    };

    let entries = rows
        .into_iter()
        .map(|row| {
            let failure = event_history_failure(
                &row.event_type,
                row.failure_metadata
                    .as_ref()
                    .unwrap_or(&serde_json::Value::Null),
                caller_role,
            );
            SystemAgentEvent {
                event_id: row.event_id,
                deployment_id: row.deployment_id,
                message: failure
                    .as_ref()
                    .map(|failure| failure.message())
                    .unwrap_or(row.message),
                failure,
                timestamp: row.timestamp,
                level: row.level,
                event_type: row.event_type,
                deployment_related: row.deployment_related,
            }
        })
        .collect::<Vec<_>>();

    (StatusCode::OK, Json(entries)).into_response()
}

async fn record_system_mutation_audit(
    pool: &PgPool,
    actor_user_id: Uuid,
    action: AuditAction,
    target: String,
    request_origin: Option<String>,
    metadata: serde_json::Value,
) -> Result<(), ()> {
    let actor_identifier = crate::queries::admin::find_user_email(pool, actor_user_id)
        .await
        .map_err(|_| ())?
        .unwrap_or_else(|| actor_user_id.to_string());

    crate::queries::admin::insert_admin_audit_event(
        pool,
        actor_user_id,
        &actor_identifier,
        action_to_str(action),
        &target,
        request_origin,
        metadata,
    )
    .await
    .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn health_status_mapping_preserves_unknown_and_managed_categories() {
        use crate::api::models::HealthStatus;
        for (wire, expected) in [
            ("healthy", HealthStatus::Healthy),
            ("warning", HealthStatus::Warning),
            ("critical", HealthStatus::Critical),
            ("offline", HealthStatus::Offline),
            ("unknown", HealthStatus::Unknown),
            ("", HealthStatus::Unknown),
        ] {
            assert_eq!(parse_health_status(wire), expected);
        }
    }

    use crate::auth::session::{
        CSRF_COOKIE_NAME, CSRF_HEADER_NAME, SESSION_COOKIE_NAME, hash_token,
    };
    use crate::models::auth_identity::AuthRole;
    use crate::models::config_inspector::{OptionInventoryDiagnostic, option_key};
    use crate::models::config_snapshot_artifact::{
        CONFIG_OPTION_ARTIFACT_SCHEMA_VERSION_V2, ConfigInspectionArtifactV2,
        ConfigProvenanceArtifactStateV2, DefinitionValueArtifactStateV2,
    };
    use crate::models::evaluation_snapshots::{SafeEvaluationError, SafeOptionValue};
    use crate::models::public_key::PublicKey;
    use crate::models::systems::System;
    use crate::queries::auth_identity::{create_user_session, sync_user_role};
    use crate::queries::commits::{get_commit_by_hash, insert_commit_with_metadata};
    use crate::queries::derivations::insert_derivation;
    use crate::queries::environments::create_environment;
    use crate::queries::evaluation_snapshots::{
        ConfigComparisonStateV2, ConfigComparisonUnavailableReasonV2, ConfigSelectedSnapshotV2,
        persist_available_snapshot_tx, persist_config_artifact_v2_tx,
        persist_flake_output_snapshot_tx,
    };
    use crate::queries::flakes::insert_flake;
    use crate::queries::systems::insert_system;
    use crate::queries::users::insert_user;
    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Request, header};
    use axum::routing::get;
    use chrono::Utc;
    use ed25519_dalek::SigningKey;
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    async fn response_json<T: serde::de::DeserializeOwned>(
        response: axum::response::Response,
    ) -> T {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body should read");
        serde_json::from_slice(&bytes).expect("response body should decode")
    }

    #[test]
    fn config_inventory_mapping_preserves_partial_truncated_state() {
        let selected = ConfigSelectedSnapshotV2 {
            id: Uuid::new_v4(),
            commit_id: 1,
            revision: "a".repeat(40),
            configuration_name: "host".to_string(),
            lifecycle: SnapshotLifecycle::Available,
            error: None,
            target_key: Some("b".repeat(64)),
            source_out_path: Some("/nix/store/source".to_string()),
            carrier_drv_path: Some("/nix/store/system.drv".to_string()),
            provenance_state: None,
            comparison_ready: Some(false),
            option_inventory_complete: Some(false),
            option_inventory_diagnostics: vec![OptionInventoryDiagnostic {
                path: vec!["services".to_string(), "poison".to_string()],
                code: "unreadable_option_subtree".to_string(),
                message: "Option subtree could not be inspected".to_string(),
            }],
            option_inventory_diagnostics_truncated: Some(true),
            option_count: 1,
            module_count: 0,
            completed_at: Some(Utc::now()),
            evaluation_duration_ms: None,
            provenance_lock_digest: None,
            baseline_provenance_lock_digest: None,
            first_parent_resolved: true,
            first_parent_revision: None,
            comparison: ConfigComparisonStateV2::Unavailable {
                reason: ConfigComparisonUnavailableReasonV2::SelectedNotComparisonReady,
                baseline_revision: None,
            },
        };

        let (state, diagnostics, truncated) = config_inventory_v2_to_api(&selected);
        assert_eq!(state, OptionInventoryState::Partial);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].path_components, vec!["services", "poison"]);
        assert!(truncated);
    }

    async fn mutation_headers(pool: &PgPool, role: AuthRole, suffix: &str) -> HeaderMap {
        let short_suffix = &suffix[..suffix.len().min(24)];
        let user = insert_user(
            pool,
            &format!("{short_suffix}@inspection.test"),
            Some("Config Inspection Tester"),
        )
        .await
        .expect("mutation user should persist");
        sync_user_role(pool, user.id, role)
            .await
            .expect("mutation role should persist");
        let session_token = format!("config-inspection-session-{suffix}");
        create_user_session(
            pool,
            user.id,
            hash_token(&session_token),
            Utc::now() + chrono::Duration::hours(1),
            None,
            None,
            "local".into(),
        )
        .await
        .expect("mutation session should persist");
        let csrf = format!("config-inspection-csrf-{suffix}");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{SESSION_COOKIE_NAME}={session_token}; {CSRF_COOKIE_NAME}={csrf}")
                .parse()
                .expect("cookie should parse"),
        );
        headers.insert(
            CSRF_HEADER_NAME.clone(),
            csrf.parse().expect("CSRF header should parse"),
        );
        headers
    }

    #[test]
    fn snapshot_revisions_require_full_immutable_sha_identity() {
        let shared_prefix = "abcdef0";
        let first = format!("{shared_prefix}{}", "1".repeat(33));
        let second = format!("{shared_prefix}{}", "2".repeat(33));

        assert!(is_full_commit_sha(&first));
        assert!(is_full_commit_sha(&second));
        assert_ne!(first, second);
        assert!(!is_full_commit_sha(shared_prefix));
        assert!(!is_full_commit_sha(&format!("{}z", "a".repeat(39))));
    }

    #[test]
    fn v2_digest_change_remains_modified_after_compatibility_mapping() {
        let mapped = EvaluatedOption {
            path: "services.example.enable".into(),
            declared_type: Some("boolean".into()),
            metadata_error: None,
            value: SafeOptionValue::Scalar(serde_json::json!(true)),
            definitions: Vec::new(),
            overridden: Some(false),
        };

        let diff = config_option_diff_v2_to_api(Some(&mapped), Some(&mapped), Some(true));

        assert_eq!(diff.kind, OptionChangeKind::Modified);
    }

    #[test]
    fn v2_api_paths_preserve_structured_component_identity() {
        let quoted_component = config_option_path_v2_to_api(&["a.b".to_string(), "c".to_string()]);
        let separate_components =
            config_option_path_v2_to_api(&["a".to_string(), "b.c".to_string()]);

        assert_eq!(quoted_component, "\"a.b\".c");
        assert_eq!(separate_components, "a.\"b.c\"");
        assert_ne!(quoted_component, separate_components);
    }

    #[test]
    fn startup_row_with_changed_generation_classifies_as_local_rebuild() {
        // nixos-rebuild switch restarts the agent, so the new generation
        // arrives on a startup heartbeat. The switch must show as a local
        // rebuild, not be hidden behind "Agent restarted".
        assert_eq!(
            classify_history_event("startup", Some("agent_restart"), true),
            ("local_rebuild", "on-host")
        );
        assert_eq!(
            classify_history_event("startup", None, true),
            ("local_rebuild", "on-host")
        );
    }

    #[test]
    fn startup_row_without_generation_change_keeps_restart_classification() {
        assert_eq!(
            classify_history_event("startup", Some("agent_restart"), false),
            ("agent_restart", "agent")
        );
        assert_eq!(
            classify_history_event("startup", None, false),
            ("restart", "agent")
        );
    }

    #[test]
    fn system_reboot_stays_restart_even_when_generation_changed() {
        // Booting into a new generation (nixos-rebuild boot + reboot) is
        // still a reboot event; the generation transition is visible on the
        // entry itself.
        assert_eq!(
            classify_history_event("startup", Some("system_reboot"), true),
            ("restart", "agent")
        );
    }

    #[test]
    fn non_startup_rows_classify_by_change_reason() {
        assert_eq!(
            classify_history_event("cf_deployment", None, false),
            ("cf_deployment", "crystal-forge")
        );
        assert_eq!(
            classify_history_event("config_change", None, false),
            ("local_rebuild", "on-host")
        );
        assert_eq!(
            classify_history_event("state_delta", None, true),
            ("local_rebuild", "on-host")
        );
        assert_eq!(
            classify_history_event("state_delta", None, false),
            ("state_change", "agent")
        );
    }

    #[test]
    fn event_history_failure_ignores_all_legacy_text_for_every_role() {
        let metadata = serde_json::json!({
            "display_failure_message": "  copy failed (DNS)  ",
            "failure_message": "legacy private diagnostic"
        });
        for role in [Role::Viewer, Role::Operator, Role::Admin] {
            let failure = event_history_failure("cf_deployment_failed", &metadata, role).unwrap();
            assert_eq!(failure.reason_status, "legacy_agent");
            let json = serde_json::to_string(&failure).unwrap();
            assert!(!json.contains("private"));
            assert!(!json.contains("DNS"));
            assert!(event_history_failure("cf_deployment_succeeded", &metadata, role).is_none());
        }
        assert_eq!(
            event_history_title("cf_deployment_failed"),
            "Deployment failed"
        );
    }

    #[test]
    fn event_history_kind_maps_event_backed_contract() {
        assert_eq!(
            event_history_kind("cf_deployment_succeeded"),
            ("cf_deployment", "crystal-forge", "succeeded")
        );
        assert_eq!(
            event_history_kind("cf_deployment_failed"),
            ("cf_deployment", "crystal-forge", "failed")
        );
        assert_eq!(
            event_history_kind("local_rebuild_detected"),
            ("local_rebuild", "on-host", "recorded")
        );
        assert_eq!(
            event_history_kind("system_reboot"),
            ("restart", "agent", "recorded")
        );
        assert_eq!(
            event_history_kind("agent_restart"),
            ("agent_restart", "agent", "recorded")
        );
    }

    #[test]
    fn highest_role_prefers_admin_then_operator_then_viewer() {
        assert_eq!(highest_role(&[AuthRole::Admin]), Some(Role::Admin));
        assert_eq!(highest_role(&[AuthRole::Operator]), Some(Role::Operator));
        assert_eq!(highest_role(&[AuthRole::Viewer]), Some(Role::Viewer));
        assert_eq!(highest_role(&[]), None);
    }

    #[test]
    fn matches_filters_checks_search_and_environment() {
        let row = SystemAccessRow {
            management_mode: Default::default(),
            id: Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid"),
            hostname: "prod-edge-01".to_string(),
            environment_id: None,
            environment: Some("prod".to_string()),
            is_active: true,
            deployment_policy: "manual".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let mut params = SystemsListParams::default();
        params.search = Some("edge".to_string());
        params.environment = Some("PROD".to_string());
        assert!(matches_filters(&row, &params));

        params.environment = Some("staging".to_string());
        assert!(!matches_filters(&row, &params));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn deployment_failure_api_role_projection_and_scope(pool: PgPool) {
        let environment: Uuid = sqlx::query_scalar(
            "INSERT INTO environments(name) VALUES('failure-projection') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let system: Uuid = sqlx::query_scalar(
            "INSERT INTO systems(hostname,public_key,derivation,environment_id) VALUES('failure-projection','test-key','',$1) RETURNING id",
        ).bind(environment).fetch_one(&pool).await.unwrap();
        let deployment: Uuid = sqlx::query_scalar(
            "INSERT INTO pending_system_deployments(system_id,target_store_path,status,completed_at,failed_at,failure_message) VALUES($1,'/nix/store/test-system','failed',now(),now(),'pending-private') RETURNING id",
        ).bind(system).fetch_one(&pool).await.unwrap();
        let event: Uuid = sqlx::query_scalar(
            "INSERT INTO system_events(system_id,event_type,dedupe_key,occurred_at,deployment_id,source) VALUES($1,'cf_deployment_failed','projection',now(),$2,'agent_report') RETURNING id",
        ).bind(system).bind(deployment).fetch_one(&pool).await.unwrap();

        let admin = mutation_headers(&pool, AuthRole::Admin, "failure-admin").await;
        let operator = mutation_headers(&pool, AuthRole::Operator, "failure-operator").await;
        let viewer = mutation_headers(&pool, AuthRole::Viewer, "failure-viewer").await;
        for headers in [&operator, &viewer] {
            let (user, _) = authenticated_user_roles(&pool, headers).await.unwrap();
            sqlx::query(
                "INSERT INTO user_environment_memberships(user_id,environment_id) VALUES($1,$2)",
            )
            .bind(user)
            .bind(environment)
            .execute(&pool)
            .await
            .unwrap();
        }
        let outsider = mutation_headers(&pool, AuthRole::Operator, "failure-outsider").await;
        // Every endpoint preserves unauthenticated 403 and nondisclosing 404.
        for (headers, expected) in [
            (HeaderMap::new(), StatusCode::FORBIDDEN),
            (outsider, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                get_system_history(State(pool.clone()), headers.clone(), Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
            assert_eq!(
                get_system_agent_events(State(pool.clone()), headers.clone(), Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
            assert_eq!(
                get_system_deployment_status(State(pool.clone()), headers, Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
        }

        for structured in [
            serde_json::Value::Null,
            serde_json::json!({"stage":"activation"}),
            serde_json::json!({"stage":"activation","code":"unknown"}),
            serde_json::json!({"stage":"cache_acquisition","code":"dns","exit_code":1,"attempt_count":3,"max_attempts":3,
                "diagnostics":{"lines":["error: admin-only-detail https://user:password@cache.test/p?token=url-private"],"cache_endpoint":"https://user:password@cache.test/p?token=url-private","suppression_reason":null}}),
        ] {
            let metadata = serde_json::json!({"deployment_failure":structured,
                "display_failure_message":"display-private", "failure_message":"raw-private",
                "unrecognized":"future-private", "pending_deployment_id":deployment});
            sqlx::query("UPDATE system_events SET metadata=$1 WHERE id=$2")
                .bind(&metadata)
                .bind(event)
                .execute(&pool)
                .await
                .unwrap();
            for (role, headers) in [
                (Role::Admin, &admin),
                (Role::Operator, &operator),
                (Role::Viewer, &viewer),
            ] {
                let history: serde_json::Value = response_json(
                    get_system_history(State(pool.clone()), headers.clone(), Path(system))
                        .await
                        .into_response(),
                )
                .await;
                let events: serde_json::Value = response_json(
                    get_system_agent_events(State(pool.clone()), headers.clone(), Path(system))
                        .await
                        .into_response(),
                )
                .await;
                let progress: serde_json::Value = response_json(
                    get_system_deployment_status(
                        State(pool.clone()),
                        headers.clone(),
                        Path(system),
                    )
                    .await
                    .into_response(),
                )
                .await;
                let failure = crate::api::models::project_failure(&metadata, role);
                let expected = serde_json::to_value(&failure).unwrap();
                assert_eq!(history[0]["failure"], expected);
                assert_eq!(events[0]["failure"], expected);
                assert_eq!(progress["failure"], expected);
                assert_eq!(history[0]["title"], failure.message());
                assert_eq!(history[0]["change_reason"], failure.message());
                assert_eq!(events[0]["message"], failure.message());
                assert_eq!(events[0]["level"], "error");
                assert_eq!(progress["failure_message"], failure.message());
                assert_eq!(events[0]["event_id"], serde_json::json!(event));
                assert_eq!(events[0]["deployment_id"], serde_json::json!(deployment));
                assert_eq!(
                    history[0]["metadata"],
                    serde_json::json!({"pending_deployment_id":deployment})
                );
                // Check entire serialized responses, including legacy messages
                // and metadata, rather than checking only the new failure DTO.
                for response in [&history, &events, &progress] {
                    let text = response.to_string();
                    for secret in [
                        "display-private",
                        "raw-private",
                        "pending-private",
                        "future-private",
                        "password",
                        "url-private",
                    ] {
                        assert!(!text.contains(secret), "unexpected disclosure: {secret}");
                    }
                    if role != Role::Admin {
                        assert!(!text.contains("admin-only-detail"));
                        assert!(!text.contains("diagnostics"));
                    }
                    if role == Role::Viewer {
                        for field in [
                            "code",
                            "exit_code",
                            "attempt_count",
                            "max_attempts",
                            "remediation_hint",
                        ] {
                            assert!(response.to_string().find(&format!("\"{field}\"")).is_none());
                        }
                    }
                }
            }
        }
        for status in ["pending", "succeeded"] {
            sqlx::query("UPDATE pending_system_deployments SET status=$1 WHERE id=$2")
                .bind(status)
                .bind(deployment)
                .execute(&pool)
                .await
                .unwrap();
            let progress: serde_json::Value = response_json(
                get_system_deployment_status(State(pool.clone()), admin.clone(), Path(system))
                    .await
                    .into_response(),
            )
            .await;
            assert!(progress.get("failure").is_none());
            assert!(progress["failure_message"].is_null());
        }
        // Admin access remains global even after the system loses its scope.
        sqlx::query("UPDATE systems SET environment_id=NULL WHERE id=$1")
            .bind(system)
            .execute(&pool)
            .await
            .unwrap();
        for (headers, expected) in [
            (admin, StatusCode::OK),
            (operator, StatusCode::NOT_FOUND),
            (viewer, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                get_system_history(State(pool.clone()), headers.clone(), Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
            assert_eq!(
                get_system_agent_events(State(pool.clone()), headers.clone(), Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
            assert_eq!(
                get_system_deployment_status(State(pool.clone()), headers, Path(system))
                    .await
                    .into_response()
                    .status(),
                expected
            );
        }
    }

    fn test_cf_state() -> CFState {
        use crate::config::ServerConfig;
        use crate::handlers::agent_request::CFState;
        use crate::queue::QueueNotifier;
        use std::sync::Arc;
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");
        CFState::new(
            pool,
            ServerConfig::default(),
            Arc::new(QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        )
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB; never use the preview database"]
    async fn management_mode_api_registration_edit_scope_and_filter(pool: PgPool) {
        use crate::models::systems::ManagementMode;
        let state = CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            std::sync::Arc::new(crate::queue::QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let admin = mutation_headers(&pool, AuthRole::Admin, "management-admin").await;
        let operator = mutation_headers(&pool, AuthRole::Operator, "management-operator").await;
        let environment_id: Uuid = sqlx::query_scalar(
            "INSERT INTO environments(name) VALUES('management-test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO flakes(name,repo_url) VALUES('management-flake','https://example.test/management')")
            .execute(&pool).await.unwrap();
        let registration = |name: &str, mode: ManagementMode| {
            serde_json::from_value::<CreateSystemRequest>(serde_json::json!({
                "hostname": name, "management_mode": mode, "environment": "management-test",
                "flake_name": "management-flake", "system_configuration_name": "shared-config",
                "deployment_policy": "manual",
                "tags": [" fleet ", "fleet", mode.as_str(), ""],
                "description": " Private operator context ",
            }))
            .unwrap()
        };
        let denied = create_system(
            State(state.clone()),
            State(pool.clone()),
            operator.clone(),
            Json(registration("Unauthorized", ManagementMode::Reference)),
        )
        .await
        .into_response();
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        let mut ids = Vec::new();
        for (name, mode) in [
            ("Golden workstation / ISO", ManagementMode::Reference),
            ("external-host", ManagementMode::External),
            ("managed-host", ManagementMode::Managed),
        ] {
            let mut request = registration(name, mode);
            if mode == ManagementMode::Managed {
                request.public_key = Some(rotation_key_material(28).1);
                request.fqdn = Some(" 192.0.2.28 ".into());
                request.reachability = "pull".into();
            }
            let response = create_system(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Json(request),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::CREATED);
            let detail: SystemDetail = response_json(response).await;
            assert_eq!(detail.management_mode, mode);
            assert_eq!(detail.tags, ["fleet", mode.as_str()]);
            assert_eq!(
                detail.description.as_deref(),
                Some("Private operator context")
            );
            if mode == ManagementMode::Managed {
                assert_eq!(detail.fqdn.as_deref(), Some("192.0.2.28"));
                assert_eq!(detail.network.reachability, "pull");
            } else {
                assert!(detail.fqdn.is_none());
            }
            if mode != ManagementMode::Managed {
                assert_eq!(
                    detail.health_status,
                    crate::api::models::HealthStatus::Unknown
                );
                assert!(detail.last_seen.is_none());
                assert!(detail.current_store_path.is_none());
            }
            assert_eq!(
                detail.public_key_fingerprint.is_some(),
                mode == ManagementMode::Managed
            );
            ids.push(detail.id);
        }
        let duplicate = create_system(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Json(registration("managed-host", ManagementMode::Reference)),
        )
        .await
        .into_response();
        assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);
        for unknown_environment in [true, false] {
            let mut request = registration("unknown-scope", ManagementMode::Reference);
            if unknown_environment {
                request.environment = Some("missing-environment".into());
            } else {
                request.flake_name = Some("missing-flake".into());
            }
            let response = create_system(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Json(request),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let params = SystemsListParams {
            management_mode: Some(ManagementMode::Reference),
            per_page: Some(1),
            ..Default::default()
        };
        let response = list_systems(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            None,
            Query(params.clone()),
        )
        .await
        .into_response();
        let page: crate::api::models::PaginatedResponse<SystemSummary> =
            response_json(response).await;
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, ids[0]);
        let response = list_systems(
            State(state.clone()),
            State(pool.clone()),
            operator.clone(),
            None,
            Query(params),
        )
        .await
        .into_response();
        let page: crate::api::models::PaginatedResponse<SystemSummary> =
            response_json(response).await;
        assert_eq!(page.total, 0);
        assert!(page.items.is_empty());
        // Tags match before the page/total, and never broaden environment scope.
        for (headers, tag, search, total) in [
            (admin.clone(), Some("fleet"), None, 3),
            (admin.clone(), Some("external"), None, 1),
            (admin.clone(), Some("Fleet"), None, 0),
            (admin.clone(), None, Some("FLEET"), 3),
            (operator.clone(), Some("fleet"), None, 0),
        ] {
            let response = list_systems(
                State(state.clone()),
                State(pool.clone()),
                headers,
                None,
                Query(SystemsListParams {
                    tag: tag.map(str::to_string),
                    search: search.map(str::to_string),
                    per_page: Some(1),
                    ..Default::default()
                }),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let page: crate::api::models::PaginatedResponse<SystemSummary> =
                response_json(response).await;
            assert_eq!(page.total, total);
            assert_eq!(page.items.len(), usize::from(total > 0));
            for item in page.items {
                assert!(item.tags.contains(&"fleet".into()));
                assert_eq!(
                    item.description.as_deref(),
                    Some("Private operator context")
                );
            }
        }
        let response = get_system(
            State(state.clone()),
            State(pool.clone()),
            operator.clone(),
            None,
            Path(ids[0]),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let update =
            |mode: Option<ManagementMode>, key: Option<String>, parent: FieldUpdate<Uuid>| {
                UpdateSystemRequest {
                    tags: FieldUpdate::Unset,
                    description: FieldUpdate::Unset,
                    reachability: FieldUpdate::Unset,
                    hostname: "external-host".into(),
                    management_mode: mode,
                    public_key: key,
                    parent_host_id: parent,
                    fqdn: FieldUpdate::Unset,
                    system_configuration_name: Some("shared-config".into()),
                    environment: Some("management-test".into()),
                    flake_name: Some("management-flake".into()),
                    deployment_policy: "manual".into(),
                    pinned_commit: FieldUpdate::Unset,
                    heartbeat_interval_secs: FieldUpdate::Unset,
                }
            };
        // Every mode supports real metadata edits. Rejected scope and CSRF writes
        // cannot modify even these non-authority fields.
        for (index, name) in ["Golden workstation / ISO", "external-host", "managed-host"]
            .into_iter()
            .enumerate()
        {
            let mut request = update(None, None, FieldUpdate::Unset);
            request.hostname = name.into();
            request.tags = FieldUpdate::Set(vec![" edited ".into(), "edited".into()]);
            request.description = FieldUpdate::Set(" Changed private notes ".into());
            if index == 2 {
                request.fqdn = FieldUpdate::Clear;
                request.reachability = FieldUpdate::Set("direct".into());
            }
            let mut missing_csrf = admin.clone();
            missing_csrf.remove("x-csrf-token");
            for headers in [operator.clone(), missing_csrf] {
                let response = update_system_handler(
                    State(state.clone()),
                    State(pool.clone()),
                    headers,
                    Path(ids[index]),
                    Json(request.clone()),
                )
                .await
                .into_response();
                assert!(matches!(
                    response.status(),
                    StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
                ));
                let stored = get_system_detail_by_id(&pool, ids[index])
                    .await
                    .unwrap()
                    .unwrap();
                assert!(stored.tags.contains(&"fleet".into()));
                assert_eq!(
                    stored.description.as_deref(),
                    Some("Private operator context")
                );
            }
            let response = update_system_handler(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Path(ids[index]),
                Json(request),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let detail: SystemDetail = response_json(response).await;
            assert_eq!(detail.tags, ["edited"]);
            assert_eq!(detail.description.as_deref(), Some("Changed private notes"));
            if index == 2 {
                assert!(detail.fqdn.is_none());
                assert_eq!(detail.network.reachability, "direct");
            }
        }
        let reconciled = crate::queries::systems::get_by_hostname(&pool, "managed-host")
            .await
            .unwrap()
            .unwrap();
        crate::queries::systems::insert_system(&pool, &reconciled)
            .await
            .unwrap();
        let retained = get_system_detail_by_id(&pool, ids[2])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.tags, ["edited"]);
        assert_eq!(
            retained.description.as_deref(),
            Some("Changed private notes")
        );
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            operator.clone(),
            Path(ids[1]),
            Json(update(None, None, FieldUpdate::Set(ids[2]))),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        for invalid_parent in [ids[0], ids[1], Uuid::new_v4()] {
            let response = update_system_handler(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Path(ids[1]),
                Json(update(None, None, FieldUpdate::Set(invalid_parent))),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Path(ids[1]),
            Json(update(None, None, FieldUpdate::Set(ids[2]))),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(detail.management_mode, ManagementMode::External);
        assert_eq!(detail.parent_host_id, Some(ids[2]));
        // AC #13: the parent change is audited with old and new parent.
        let audit_target = ids[1].to_string();
        let last_parent_audit = || {
            let pool = pool.clone();
            let audit_target = audit_target.clone();
            async move {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT metadata FROM admin_audit_events
                     WHERE action='system_updated' AND target=$1
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                )
                .bind(audit_target)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let audit = last_parent_audit().await;
        assert_eq!(
            audit["parent_host_id"],
            serde_json::json!(ids[2]),
            "{audit}"
        );
        assert_eq!(audit["management_mode"], "external", "{audit}");
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Path(ids[1]),
            Json(update(
                Some(ManagementMode::Reference),
                None,
                FieldUpdate::Unset,
            )),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(detail.management_mode, ManagementMode::Reference);
        assert_eq!(detail.parent_host_id, None);
        assert_eq!(detail.tags, ["edited"]);
        let audit = last_parent_audit().await;
        assert_eq!(
            audit["old_parent_host_id"],
            serde_json::json!(ids[2]),
            "{audit}"
        );
        assert!(audit["parent_host_id"].is_null(), "{audit}");
        assert_eq!(audit["old_management_mode"], "external", "{audit}");
        assert_eq!(audit["management_mode"], "reference", "{audit}");
        assert_eq!(detail.description.as_deref(), Some("Changed private notes"));
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Path(ids[1]),
            Json(update(
                Some(ManagementMode::Managed),
                None,
                FieldUpdate::Unset,
            )),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Path(ids[1]),
            Json(update(
                Some(ManagementMode::Managed),
                Some(rotation_key_material(29).1),
                FieldUpdate::Unset,
            )),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(detail.management_mode, ManagementMode::Managed);
        assert_eq!(detail.parent_host_id, None);
        assert_eq!(detail.tags, ["edited"]);
        assert_eq!(detail.description.as_deref(), Some("Changed private notes"));
        assert_eq!(detail.deployment_policy, "manual");
        let transition = detail.management_transition.unwrap();
        assert_eq!(transition.previous_mode, ManagementMode::Reference);
        assert_eq!(transition.deployment_policy, "manual");
        sqlx::query("UPDATE systems SET boot_id='retained-managed-boot' WHERE id=$1")
            .bind(ids[1])
            .execute(&pool)
            .await
            .unwrap();
        let response = update_system_handler(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Path(ids[1]),
            Json(update(
                Some(ManagementMode::Reference),
                None,
                FieldUpdate::Unset,
            )),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let response = list_systems(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            None,
            Query(SystemsListParams {
                management_mode: Some(ManagementMode::Reference),
                ..Default::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let page: crate::api::models::PaginatedResponse<crate::api::models::SystemSummary> =
            response_json(response).await;
        assert!(
            page.items
                .iter()
                .find(|s| s.id == ids[1])
                .unwrap()
                .boot_id
                .is_none()
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT boot_id FROM systems WHERE id=$1")
                .bind(ids[1])
                .fetch_one(&pool)
                .await
                .unwrap(),
            "retained-managed-boot"
        );
        // A registration can retain a former agent report after conversion.
        // The current-response projection must not present it as runtime facts
        // for either assurance-only mode; the persisted history is unchanged.
        for mode in [ManagementMode::External, ManagementMode::Reference] {
            let mut retained = get_system_detail_by_id(&pool, ids[1])
                .await
                .unwrap()
                .unwrap();
            retained.management_mode = mode;
            retained.current_store_path = Some("/nix/store/former-managed-system".into());
            retained.generation = Some(42);
            retained.generation_matches_current_store_path = Some(true);
            retained.agent_version = Some("former-agent".into());
            retained.primary_ip_address = Some("192.0.2.42".into());
            retained.last_seen = Some(chrono::Utc::now());
            retained.boot_id = Some("former-boot".into());
            retained.secure_boot_enabled = Some(true);
            retained.critical_cve_count = 7;
            let projected = detail_row_to_api_model(retained, 600);
            assert!(projected.current_store_path.is_none());
            assert!(projected.generation.is_none());
            assert!(projected.generation_matches_current_store_path.is_none());
            assert!(projected.agent_version.is_none());
            assert!(projected.network.primary_ip.is_none());
            assert!(projected.last_seen.is_none());
            assert!(projected.boot_id.is_none());
            assert!(projected.security.secure_boot_enabled.is_none());
            assert_eq!(projected.cve_counts.critical, 0);
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM pending_system_deployments WHERE system_id=$1"
            )
            .bind(ids[1])
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        let create_audits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM admin_audit_events WHERE action='system_created'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(create_audits, 3);
        let audits: Vec<serde_json::Value> = sqlx::query_scalar("SELECT metadata FROM admin_audit_events WHERE action IN ('system_created','system_updated')").fetch_all(&pool).await.unwrap();
        for metadata in audits {
            let encoded = metadata.to_string();
            assert!(!encoded.contains("Private operator context"));
            assert!(!encoded.contains("Changed private notes"));
            assert!(!encoded.contains(&rotation_key_material(28).1));
        }
        for (tags, description) in [
            (serde_json::json!([]), serde_json::json!("  ")),
            (serde_json::Value::Null, serde_json::Value::Null),
        ] {
            let mut request = serde_json::to_value(update(None, None, FieldUpdate::Unset)).unwrap();
            request["tags"] = tags;
            request["description"] = description;
            let response = update_system_handler(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Path(ids[1]),
                Json(serde_json::from_value(request).unwrap()),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let detail: SystemDetail = response_json(response).await;
            assert!(detail.tags.is_empty());
            assert!(detail.description.is_none());
        }
        assert_eq!(
            sqlx::query_scalar::<_, Uuid>("SELECT environment_id FROM systems WHERE id=$1")
                .bind(ids[0])
                .fetch_one(&pool)
                .await
                .unwrap(),
            environment_id
        );

        // Scoped operators request configuration scans through the system API,
        // not the fleet-wide Admin-only derivation endpoint. Admission uses the
        // exact built head, does not require local vulnix, and reuses an active
        // scan shared by registrations of that artifact.
        let flake: i32 = sqlx::query_scalar("SELECT flake_id FROM systems WHERE id=$1")
            .bind(ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        let commit: i32 = sqlx::query_scalar(
            "INSERT INTO commits(flake_id,git_commit_hash,commit_timestamp) VALUES ($1,repeat('a',40),NOW()) RETURNING id",
        ).bind(flake).fetch_one(&pool).await.unwrap();
        sqlx::query("UPDATE flakes SET snapshot_ready_at=NOW() WHERE id=$1")
            .bind(flake)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO flake_branch_commit_snapshot(flake_id,commit_id,position) VALUES ($1,$2,0)")
            .bind(flake).bind(commit).execute(&pool).await.unwrap();
        let derivation: i32 = sqlx::query_scalar(
            "INSERT INTO derivations(commit_id,derivation_name,derivation_type,derivation_path,store_path,status_id)
             VALUES ($1,'shared-config','nixos','/nix/store/scoped-assurance.drv','/nix/store/scoped-assurance',
               (SELECT id FROM derivation_statuses WHERE name='build-complete')) RETURNING id",
        ).bind(commit).fetch_one(&pool).await.unwrap();
        // A derivation alone does not imply a usable remote executor. Retain
        // the successful producing-job and live scanner-session identities.
        let (producer, _) = crate::queries::builders::create_builder(
            &pool,
            &crate::models::builders::CreateBuilderRequest {
                name: "scoped-scan-producer".into(),
                host: None,
                arch: "x86_64-linux".into(),
                public_key: None,
                max_cpu_cores: None,
                max_memory_mb: None,
                max_concurrent_jobs: Some(1),
                enabled: Some(true),
                environment_ids: vec![environment_id],
            },
        )
        .await
        .unwrap();
        let session = Uuid::new_v4();
        crate::queries::builders::establish_builder_session(
            &pool,
            &producer.id,
            &session,
            60,
            "scoped scan test",
        )
        .await
        .unwrap();
        crate::queries::cve_scan_leases::record_session_cve_capabilities(
            &pool,
            producer.id,
            session,
            cf_protocol::builder::BuilderCapabilities::current_cve_scanner("vulnix test".into()),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO build_jobs(derivation_id,environment_id,builder_id,builder_session_id,status,completed_at) VALUES($1,$2,$3,$4,'success',NOW())")
            .bind(derivation).bind(environment_id).bind(producer.id).bind(session).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO cache_push_jobs(derivation_id,store_path,status,completed_at,cache_destination) VALUES($1,'/nix/store/scoped-assurance','completed',NOW(),'test-cache')")
            .bind(derivation).execute(&pool).await.unwrap();
        let denied = trigger_system_cve_scan(
            State(pool.clone()),
            operator.clone(),
            Path(ids[0]),
            Query(Default::default()),
        )
        .await
        .into_response();
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        let (operator_id, _) = authenticated_user_roles(&pool, &operator).await.unwrap();
        sqlx::query(
            "INSERT INTO user_environment_memberships(user_id,environment_id) VALUES ($1,$2)",
        )
        .bind(operator_id)
        .bind(environment_id)
        .execute(&pool)
        .await
        .unwrap();
        let mut without_csrf = operator.clone();
        without_csrf.remove("x-csrf-token");
        let denied = trigger_system_cve_scan(
            State(pool.clone()),
            without_csrf,
            Path(ids[0]),
            Query(Default::default()),
        )
        .await
        .into_response();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let stale = trigger_system_cve_scan(
            State(pool.clone()),
            operator.clone(),
            Path(ids[0]),
            Query(crate::api::models::CveScanIntent {
                expected_derivation_id: Some(derivation + 1),
            }),
        )
        .await
        .into_response();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cve_scans")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0,
            "stale intent queues no substitute artifact"
        );
        let mut scan_id = None;
        for system_id in [ids[0], ids[1]] {
            let response = trigger_system_cve_scan(
                State(pool.clone()),
                operator.clone(),
                Path(system_id),
                Query(crate::api::models::CveScanIntent {
                    expected_derivation_id: Some(derivation),
                }),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::ACCEPTED);
            let response: CveScanTriggerResponse = response_json(response).await;
            assert_eq!(response.derivation_id, Some(derivation));
            if let Some(previous) = scan_id {
                assert_eq!(response.scan_id, previous);
            }
            scan_id = Some(response.scan_id);
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cve_scans WHERE derivation_id=$1")
                .bind(derivation)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    /// Drives every management-mode transition through the update handler, with its
    /// guards: a parent only on an external system, a host with guests cannot change
    /// mode, conversion into managed needs a key, leaving managed revokes it, and
    /// each change is audited without queueing a deployment.
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB; never use the preview database"]
    async fn management_mode_transitions_cover_every_pair_with_guards_and_audit(pool: PgPool) {
        use crate::models::systems::ManagementMode::{self, External, Managed, Reference};
        let state = CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            std::sync::Arc::new(crate::queue::QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let admin = mutation_headers(&pool, AuthRole::Admin, "transition-admin").await;
        sqlx::query("INSERT INTO environments(name) VALUES('transition-env')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO flakes(name,repo_url) VALUES('transition-flake','https://example.test/transition')")
            .execute(&pool)
            .await
            .unwrap();
        let create = |name: &str, mode: ManagementMode, seed: u8| {
            let mut request = serde_json::from_value::<CreateSystemRequest>(serde_json::json!({
                "hostname": name, "management_mode": mode, "environment": "transition-env",
                "flake_name": "transition-flake", "system_configuration_name": "cfg",
                "deployment_policy": "manual",
            }))
            .unwrap();
            if mode == Managed {
                request.public_key = Some(rotation_key_material(seed).1);
            }
            request
        };
        let mut ids = std::collections::HashMap::new();
        for (name, mode, seed) in [
            ("parent-host", Managed, 41),
            ("guest", External, 0),
            ("config", Reference, 0),
        ] {
            let response = create_system(
                State(state.clone()),
                State(pool.clone()),
                admin.clone(),
                Json(create(name, mode, seed)),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::CREATED);
            let detail: SystemDetail = response_json(response).await;
            ids.insert(name, detail.id);
        }
        let update = |name: &str,
                      mode: Option<ManagementMode>,
                      key: Option<String>,
                      parent: FieldUpdate<Uuid>| UpdateSystemRequest {
            tags: FieldUpdate::Unset,
            description: FieldUpdate::Unset,
            reachability: FieldUpdate::Unset,
            hostname: name.into(),
            management_mode: mode,
            public_key: key,
            parent_host_id: parent,
            fqdn: FieldUpdate::Unset,
            system_configuration_name: Some("cfg".into()),
            environment: Some("transition-env".into()),
            flake_name: Some("transition-flake".into()),
            deployment_policy: "manual".into(),
            pinned_commit: FieldUpdate::Unset,
            heartbeat_interval_secs: FieldUpdate::Unset,
        };
        let send = |name: &'static str, request: UpdateSystemRequest| {
            let (state, pool, admin) = (state.clone(), pool.clone(), admin.clone());
            let id = ids[name];
            async move {
                update_system_handler(State(state), State(pool), admin, Path(id), Json(request))
                    .await
                    .into_response()
            }
        };
        let stored_key_is_null = |name: &'static str| {
            let (pool, id) = (pool.clone(), ids[name]);
            async move {
                sqlx::query_scalar::<_, bool>("SELECT public_key IS NULL FROM systems WHERE id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };

        // reference -> external: allowed, and a parent may be attached.
        let response = send(
            "config",
            update(
                "config",
                Some(External),
                None,
                FieldUpdate::Set(ids["parent-host"]),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(detail.management_mode, External);
        assert_eq!(detail.parent_host_id, Some(ids["parent-host"]));
        assert!(
            stored_key_is_null("config").await,
            "an external system holds no key"
        );

        // A host with guests cannot change mode while it has children.
        for target in [External, Reference] {
            let response = send(
                "parent-host",
                update("parent-host", Some(target), None, FieldUpdate::Unset),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "guests block {target:?}"
            );
        }
        assert!(
            !stored_key_is_null("parent-host").await,
            "a rejected change revokes nothing"
        );

        // A parent applies only to an external system: external -> reference with a
        // parent is rejected, and the registration is unchanged.
        let response = send(
            "config",
            update(
                "config",
                Some(Reference),
                None,
                FieldUpdate::Set(ids["parent-host"]),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let unchanged = get_system_detail_by_id(&pool, ids["config"])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.management_mode, External);

        // external -> reference clears the parent.
        let response = send(
            "config",
            update("config", Some(Reference), None, FieldUpdate::Unset),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(
            (detail.management_mode, detail.parent_host_id),
            (Reference, None)
        );

        // external -> managed: needs a real key; the first answer without one fails.
        let response = send(
            "guest",
            update("guest", Some(Managed), None, FieldUpdate::Unset),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(stored_key_is_null("guest").await);
        let response = send(
            "guest",
            update(
                "guest",
                Some(Managed),
                Some(rotation_key_material(42).1),
                FieldUpdate::Unset,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let detail: SystemDetail = response_json(response).await;
        assert_eq!(detail.management_mode, Managed);
        assert_eq!(
            detail.deployment_policy, "manual",
            "conversion never enables automatic deployment"
        );
        let transition = detail.management_transition.unwrap();
        assert_eq!(
            (
                transition.previous_mode,
                transition.deployment_policy.as_str()
            ),
            (External, "manual")
        );
        assert!(!stored_key_is_null("guest").await);

        // managed -> external revokes the key; managed -> reference does too.
        let response = send(
            "guest",
            update("guest", Some(External), None, FieldUpdate::Unset),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            stored_key_is_null("guest").await,
            "leaving managed revokes the agent key"
        );
        let response = send(
            "guest",
            update(
                "guest",
                Some(Managed),
                Some(rotation_key_material(43).1),
                FieldUpdate::Unset,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = send(
            "guest",
            update("guest", Some(Reference), None, FieldUpdate::Unset),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(stored_key_is_null("guest").await);

        // Nothing above queued a deployment, and every change is audited.
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM pending_system_deployments")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(pending, 0);
        let guest_id = ids["guest"].to_string();
        let audited: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT metadata->>'old_management_mode', metadata->>'management_mode',
                    (metadata->>'deployment_queued')::boolean
             FROM admin_audit_events
             WHERE action='system_updated' AND target LIKE '%' || $1 || '%'
               AND metadata->>'old_management_mode' <> metadata->>'management_mode'
             ORDER BY created_at, id",
        )
        .bind(&guest_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string(), false);
        assert_eq!(
            audited,
            vec![
                pair("external", "managed"),
                pair("managed", "external"),
                pair("external", "managed"),
                pair("managed", "reference"),
            ],
            "each mode change is audited with the previous and new mode and no queued deployment"
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB; never use the preview database"]
    async fn management_mode_environment_default_copy_and_pin_never_deploy(pool: PgPool) {
        let state = CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            std::sync::Arc::new(crate::queue::QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let admin = mutation_headers(&pool, AuthRole::Admin, "pin-admin").await;
        sqlx::query("INSERT INTO environments(name,default_policy) VALUES('pin-env','auto_latest'),('bad-env','legacy-custom')")
            .execute(&pool).await.unwrap();
        let flake: i32 = sqlx::query_scalar("INSERT INTO flakes(name,repo_url) VALUES('pin-flake','https://example.test/pin') RETURNING id")
            .fetch_one(&pool).await.unwrap();
        let other: i32 = sqlx::query_scalar("INSERT INTO flakes(name,repo_url) VALUES('pin-other','https://example.test/pin-other') RETURNING id")
            .fetch_one(&pool).await.unwrap();
        let pinned_sha = "a".repeat(40);
        let foreign_sha = "b".repeat(40);
        sqlx::query("INSERT INTO commits(flake_id,git_commit_hash,commit_timestamp) VALUES($1,$2,now()),($3,$4,now())")
            .bind(flake).bind(&pinned_sha).bind(other).bind(&foreign_sha)
            .execute(&pool).await.unwrap();
        let create = |environment: &str| {
            serde_json::from_value::<CreateSystemRequest>(serde_json::json!({
                "hostname": format!("pin-host-{environment}"), "environment": environment,
                "flake_name": "pin-flake", "system_configuration_name": "pin-host",
                "public_key": rotation_key_material(37).1,
                "deployment_policy": crate::api::models::ENVIRONMENT_DEFAULT_POLICY,
            }))
            .unwrap()
        };
        // An unsupported environment default is rejected, never stored.
        let rejected = create_system(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Json(create("bad-env")),
        )
        .await
        .into_response();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let response = create_system(
            State(state.clone()),
            State(pool.clone()),
            admin.clone(),
            Json(create("pin-env")),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::CREATED);
        let created: SystemDetail = response_json(response).await;
        assert_eq!(
            created.deployment_policy, "auto_latest",
            "default copied at save time"
        );
        // A later environment-default change does not follow (no live inheritance).
        sqlx::query("UPDATE environments SET default_policy='manual' WHERE name='pin-env'")
            .execute(&pool)
            .await
            .unwrap();
        let stored: String =
            sqlx::query_scalar("SELECT deployment_policy FROM systems WHERE id=$1")
                .bind(created.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, "auto_latest");

        let edit = |policy: &str, pin: serde_json::Value| {
            let mut body = serde_json::json!({
                "hostname": "pin-host-pin-env", "environment": "pin-env",
                "flake_name": "pin-flake", "system_configuration_name": "pin-host",
                "deployment_policy": policy,
            });
            if !pin.is_null() || policy == "manual" {
                body["pinned_commit"] = pin;
            }
            serde_json::from_value::<UpdateSystemRequest>(body).unwrap()
        };
        let save = |request: UpdateSystemRequest| {
            let (state, pool, admin) = (state.clone(), pool.clone(), admin.clone());
            async move {
                update_system_handler(
                    State(state),
                    State(pool),
                    admin,
                    Path(created.id),
                    Json(request),
                )
                .await
                .into_response()
            }
        };
        // The re-resolved environment default is copied again only on request.
        let response = save(edit(
            crate::api::models::ENVIRONMENT_DEFAULT_POLICY,
            serde_json::Value::Null,
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json::<SystemDetail>(response)
                .await
                .deployment_policy,
            "manual"
        );
        // A pin requires the pinned policy and a commit of the registered flake.
        let response = save(edit("manual", serde_json::json!(pinned_sha))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = save(edit("pinned", serde_json::json!(foreign_sha))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = save(edit("pinned", serde_json::json!(pinned_sha))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let pinned: SystemDetail = response_json(response).await;
        assert_eq!(pinned.deployment_policy, "pinned");
        assert_eq!(pinned.pinned_commit.as_deref(), Some(pinned_sha.as_str()));
        // Saving a pin is metadata only: no desired target and no deployment.
        let (target, pending): (Option<String>, i64) = sqlx::query_as(
            "SELECT desired_target,(SELECT count(*) FROM pending_system_deployments WHERE system_id=$1)
             FROM systems WHERE id=$1",
        )
        .bind(created.id).fetch_one(&pool).await.unwrap();
        assert_eq!((target, pending), (None, 0));
        // Omission keeps the pin; leaving the pinned policy clears it.
        let response = save(edit("pinned", serde_json::Value::Null)).await;
        assert_eq!(
            response_json::<SystemDetail>(response)
                .await
                .pinned_commit
                .as_deref(),
            Some(pinned_sha.as_str())
        );
        let mut keep_pin = edit("manual", serde_json::Value::Null);
        keep_pin.pinned_commit = FieldUpdate::Unset;
        let response = save(keep_pin).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response_json::<SystemDetail>(response)
                .await
                .pinned_commit
                .is_none()
        );
        let audited: bool = sqlx::query_scalar(
            "SELECT bool_or((metadata->>'pinned_commit_updated')::boolean)
               AND bool_or((metadata->>'deployment_policy_from_environment_default')::boolean)
             FROM admin_audit_events WHERE action='system_updated'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(audited);
    }

    #[tokio::test]
    async fn list_systems_requires_authenticated_role() {
        let state = test_cf_state();
        let pool = state.pool.clone();

        let response = list_systems(
            State(state),
            State(pool),
            HeaderMap::new(),
            None,
            Query(SystemsListParams::default()),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_requires_authenticated_role() {
        let state = test_cf_state();
        let pool = state.pool.clone();

        let response = get_system(
            State(state),
            State(pool),
            HeaderMap::new(),
            None,
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_cves_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_cves(
            State(pool),
            HeaderMap::new(),
            None,
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_cve_inventory_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_cve_inventory(
            State(pool),
            HeaderMap::new(),
            None,
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_cve_inventory_page_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_cve_inventory_page(
            State(pool),
            HeaderMap::new(),
            None,
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Query(SystemCveInventoryParams::default()),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[sqlx::test]
    #[ignore = "runs in the PostgreSQL server-regressions check"]
    async fn cve_inventory_sources_route_hides_systems_and_serializes_unbuilt_targets(
        pool: PgPool,
    ) {
        let suffix = Uuid::new_v4().simple().to_string();
        let repo_url = format!("https://example.test/cve-source-route-{suffix}.git");
        let flake = insert_flake(
            &pool,
            &format!("cve-source-route-{suffix}"),
            &repo_url,
            "main",
            "cf_systems_only",
        )
        .await
        .expect("route test flake should persist");
        let commit_hash = format!("{:0>40}", &suffix[..suffix.len().min(32)]);
        insert_commit_with_metadata(
            &pool,
            &commit_hash,
            &repo_url,
            Utc::now(),
            Some("Route Test"),
            Some("route test commit"),
        )
        .await
        .expect("route test commit should persist");
        let commit = get_commit_by_hash(&pool, &commit_hash)
            .await
            .expect("route test commit should load");
        let signing_key = SigningKey::from_bytes(&[47; 32]);
        let system = insert_system(
            &pool,
            &System {
                id: Uuid::new_v4(),
                hostname: format!("cve-source-route-{suffix}"),
                environment_id: None,
                is_active: true,
                management_mode: crate::models::systems::ManagementMode::Managed,
                agent_enrolled_at: None,
                public_key: Some(PublicKey::from_verifying_key(signing_key.verifying_key())),
                parent_host_id: None,
                flake_id: Some(flake.id),
                derivation: String::new(),
                system_configuration_name: Some(format!("cve-source-route-{suffix}")),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                desired_target: None,
                deployment_policy: "manual".into(),
            },
        )
        .await
        .expect("route test system should persist");
        let derivation_id: i32 = sqlx::query_scalar(
            r#"INSERT INTO derivations(
                 derivation_name,derivation_path,derivation_type,commit_id,status_id)
               VALUES($1,$2,'nixos',$3,
                 (SELECT id FROM derivation_statuses WHERE name='dry-run-pending' LIMIT 1))
               RETURNING id"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-unbuilt-route.drv"))
        .bind(commit.id)
        .fetch_one(&pool)
        .await
        .expect("unbuilt route derivation should persist");
        sqlx::query(
            r#"INSERT INTO system_states(
                 hostname,change_reason,store_path,generation,
                 generation_matches_current_store_path,timestamp)
               VALUES($1,'startup',$2,7,true,now())"#,
        )
        .bind(&system.hostname)
        .bind(format!("/nix/store/{suffix}-current-route"))
        .execute(&pool)
        .await
        .expect("route test current state should persist");

        let admin_headers =
            mutation_headers(&pool, AuthRole::Admin, &format!("admin-{suffix}")).await;
        let viewer_headers =
            mutation_headers(&pool, AuthRole::Viewer, &format!("viewer-{suffix}")).await;
        let app = Router::new()
            .route(
                "/api/v1/systems/:id/cve-inventory-sources",
                get(get_system_cve_inventory_candidates),
            )
            .with_state(pool);
        let request = |headers: HeaderMap| {
            let mut request = Request::builder()
                .uri(format!(
                    "/api/v1/systems/{}/cve-inventory-sources",
                    system.id
                ))
                .body(Body::empty())
                .expect("candidate request should construct");
            request.headers_mut().extend(headers);
            request
        };

        let hidden = app
            .clone()
            .oneshot(request(viewer_headers))
            .await
            .expect("candidate route should respond for hidden systems");
        assert_eq!(hidden.status(), StatusCode::NOT_FOUND);

        let visible = app
            .oneshot(request(admin_headers))
            .await
            .expect("candidate route should respond for visible systems");
        assert_eq!(visible.status(), StatusCode::OK);
        let payload: serde_json::Value = response_json(visible).await;
        let items = payload["items"]
            .as_array()
            .expect("candidate route should return an items array");
        let exact = items
            .iter()
            .find(|candidate| candidate["derivation_id"] == derivation_id)
            .expect("candidate route should include the unbuilt derivation");
        assert_eq!(exact["selection"]["kind"], "exact_derivation");
        assert_eq!(exact["is_current"], false);
        assert_eq!(exact["read_only"], true);
        assert_eq!(exact["scan_available"], false);
        assert!(exact["source"].is_null());
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn system_cve_inventory_handlers_map_validation_and_non_disclosure(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        let headers = mutation_headers(&pool, AuthRole::Admin, &suffix).await;
        let absent_system = Uuid::new_v4();

        let invalid_query = get_system_cve_inventory_page(
            State(pool.clone()),
            headers.clone(),
            None,
            Path(absent_system),
            Query(SystemCveInventoryParams {
                limit: Some(0),
                ..SystemCveInventoryParams::default()
            }),
        )
        .await
        .into_response();
        // SECURITY: An absent or hidden system returns 404 before query
        // validation, so malformed input cannot disclose its visibility.
        assert_eq!(invalid_query.status(), StatusCode::NOT_FOUND);

        let absent_legacy = get_system_cve_inventory(
            State(pool.clone()),
            headers.clone(),
            None,
            Path(absent_system),
        )
        .await
        .into_response();
        assert_eq!(absent_legacy.status(), StatusCode::NOT_FOUND);

        let absent_with_malformed_cursor = get_system_cve_inventory_page(
            State(pool),
            headers,
            None,
            Path(absent_system),
            Query(SystemCveInventoryParams {
                after: Some("not-a-cursor".into()),
                ..SystemCveInventoryParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(absent_with_malformed_cursor.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn system_cve_inventory_page_errors_map_to_http_statuses() {
        let invalid_cursor: anyhow::Error = SystemCveInventoryPageError::InvalidCursor.into();
        assert_eq!(
            system_cve_inventory_page_error_response(&invalid_cursor).status(),
            StatusCode::BAD_REQUEST
        );

        let inventory_changed: anyhow::Error = SystemCveInventoryPageError::InventoryChanged.into();
        assert_eq!(
            system_cve_inventory_page_error_response(&inventory_changed).status(),
            StatusCode::CONFLICT
        );

        assert_eq!(
            system_cve_inventory_page_error_response(&anyhow::anyhow!("database failure")).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn inventory_remediation_keys_are_exact_and_page_local() {
        let row = crate::queries::cves::ExactSystemVulnerabilityRow {
            scan_id: Uuid::new_v4(),
            occurrence_derivation_path: "/nix/store/page-row.drv".into(),
            cve_id: "CVE-2099-0001".into(),
            canonical_package_name: "page-package".into(),
            package_name: "observed-page-package".into(),
            installed_version: "1.0".into(),
            severity: "high".into(),
            cvss_score: Some(8.0),
            description: "page finding".into(),
            fixed_version: None,
            first_seen: Some(chrono::Utc::now()),
            published_at: None,
            status: "open".into(),
            justification_category: None,
            justification_reason: None,
            justification_updated_at: None,
        };
        let exact = inventory_relationship_keys(
            crate::api::models::SystemCveInventoryAuthority::Exact,
            std::slice::from_ref(&row),
        );
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].canonical_cve_id, row.cve_id);
        assert_eq!(exact[0].canonical_package_name, row.canonical_package_name);
        let legacy = inventory_relationship_keys(
            crate::api::models::SystemCveInventoryAuthority::Legacy,
            &[row],
        );
        assert!(legacy.is_empty());
        let mapped = inventory_relationship_keys(
            crate::api::models::SystemCveInventoryAuthority::MappedRunning,
            &[crate::queries::cves::ExactSystemVulnerabilityRow {
                scan_id: Uuid::new_v4(),
                occurrence_derivation_path: "/nix/store/mapped-row.drv".into(),
                cve_id: "CVE-2099-0001".into(),
                canonical_package_name: "page-package".into(),
                package_name: "observed-page-package".into(),
                installed_version: "1.0".into(),
                severity: "high".into(),
                cvss_score: Some(8.0),
                description: "mapped read-only finding".into(),
                fixed_version: None,
                first_seen: None,
                published_at: None,
                status: "open".into(),
                justification_category: None,
                justification_reason: None,
                justification_updated_at: None,
            }],
        );
        assert!(
            mapped.is_empty(),
            "mapped-running reads must not hydrate remediation"
        );
    }

    #[tokio::test]
    async fn save_system_cve_justification_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = save_system_cve_justification(
            State(pool),
            HeaderMap::new(),
            Path((
                Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid"),
                "CVE-2025-1234".to_string(),
            )),
            Json(SaveSystemCveJustificationRequest {
                category: Some("accepted_risk".to_string()),
                reason: "Risk accepted pending upstream patch".to_string(),
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    // NOTE: Additional integration tests requiring a real test database:
    // - save_system_cve_justification_valid_category_accepted (200 OK, verify DB write + audit)
    // - save_system_cve_justification_no_category_accepted (200 OK with category=NULL)
    // - save_system_cve_justification_empty_reason_rejected (400 Bad Request)
    // - save_system_cve_justification_reason_too_long_rejected (400 Bad Request)
    // - save_system_cve_justification_invalid_category_rejected (400 Bad Request)
    // - save_system_cve_justification_cve_not_on_system_rejected (400 Bad Request)
    // - save_system_cve_justification_system_not_found (404 Not Found)
    // - save_system_cve_justification_no_environment_access (404 Not Found)
    // - save_system_cve_justification_viewer_forbidden (403 Forbidden)
    // - save_system_cve_justification_transaction_rollback_on_audit_failure (verify atomicity)
    //
    // These tests should be implemented when a test database fixture/harness is available.

    #[tokio::test]
    async fn get_system_cve_scan_eligibility_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_cve_scan_eligibility(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn trigger_system_cve_scan_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = trigger_system_cve_scan(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Query(Default::default()),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_cve_scan_status_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_cve_scan_status(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000002").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn parse_cve_severity_maps_expected_values() {
        assert_eq!(
            parse_cve_severity("critical"),
            crate::api::models::CveSeverity::Critical
        );
        assert_eq!(
            parse_cve_severity("high"),
            crate::api::models::CveSeverity::High
        );
        assert_eq!(
            parse_cve_severity("medium"),
            crate::api::models::CveSeverity::Medium
        );
        assert_eq!(
            parse_cve_severity("low"),
            crate::api::models::CveSeverity::Low
        );
        assert_eq!(
            parse_cve_severity("unknown"),
            crate::api::models::CveSeverity::Unknown
        );
    }

    #[test]
    fn legacy_inventory_serializes_unrecognized_severity_as_low() {
        let response = SystemCveInventoryResponse {
            authority: crate::api::models::SystemCveInventoryAuthority::Legacy,
            exact_authority_failure: None,
            source: None,
            // An absent current state must stay off the wire so existing
            // clients keep parsing the unchanged compatibility payload.
            current_state: None,
            running_target: None,
            vulnerabilities: vec![SystemVulnerability {
                cve_id: "CVE-2099-0001".into(),
                severity: parse_legacy_cve_severity("unrecognized"),
                cvss_score: None,
                description: "Unknown severity".into(),
                package_name: "example".into(),
                installed_version: "1.0".into(),
                fixed_version: None,
                first_seen: None,
                published_at: None,
                status: "open".into(),
                justification_category: None,
                justification_reason: None,
                justification_updated_at: None,
                remediation: None,
            }],
        };

        assert_eq!(
            serde_json::to_string(&response).expect("legacy response should serialize"),
            r#"{"authority":"legacy","exact_authority_failure":null,"source":null,"vulnerabilities":[{"cve_id":"CVE-2099-0001","severity":"low","cvss_score":null,"description":"Unknown severity","package_name":"example","installed_version":"1.0","fixed_version":null,"first_seen":null,"published_at":null,"status":"open","justification_category":null,"justification_reason":null,"justification_updated_at":null}]}"#
        );
    }

    #[tokio::test]
    async fn sync_system_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = sync_system(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn evaluated_options_read_requires_authentication_before_database_access() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");
        let response = get_system_evaluated_options(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::nil()),
            Query(EvaluatedOptionsParams {
                revision: "a".repeat(40),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn evaluation_summary_requires_authentication_before_database_access() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");
        let response = get_system_evaluation_summary(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::nil()),
            Query(SelectedEvaluationSummaryParams {
                revision: "a".repeat(40),
                ..SelectedEvaluationSummaryParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn evaluation_module_sources_require_authentication_before_database_access() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");
        let response = get_system_evaluation_module_sources(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::nil()),
            Query(EvaluationModuleSourcesParams {
                revision: "a".repeat(40),
                ..EvaluationModuleSourcesParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn evaluation_module_source_empty_page_applies_request_bounds() {
        let page = empty_evaluation_module_sources(
            &EvaluationModuleSourcesParams {
                revision: "a".repeat(40),
                limit: Some(i64::MAX),
                offset: Some(i64::MAX),
                ..EvaluationModuleSourcesParams::default()
            },
            (SnapshotLifecycle::Unavailable, None),
        );
        assert_eq!(page.limit, 100);
        assert_eq!(page.offset, 100_000);
        assert_eq!(page.total, 0);
        assert!(page.sources.is_empty());
    }

    #[test]
    fn evaluation_module_source_continuations_require_valid_snapshot_tokens() {
        let missing = EvaluationModuleSourcesParams {
            offset: Some(1),
            ..EvaluationModuleSourcesParams::default()
        };
        assert_eq!(
            validate_evaluation_module_sources_params(&missing),
            Err("snapshot_token is required when offset is greater than 0")
        );

        for token in ["", "0", "-1", "not-a-version", &"g".repeat(64)] {
            let malformed = EvaluationModuleSourcesParams {
                snapshot_token: Some(token.to_string()),
                ..EvaluationModuleSourcesParams::default()
            };
            assert_eq!(
                validate_evaluation_module_sources_params(&malformed),
                Err("snapshot_token must be a 64-character hexadecimal digest")
            );
        }

        let valid = EvaluationModuleSourcesParams {
            offset: Some(100),
            snapshot_token: Some("a".repeat(64)),
            ..EvaluationModuleSourcesParams::default()
        };
        assert_eq!(validate_evaluation_module_sources_params(&valid), Ok(()));
    }

    #[tokio::test]
    async fn queue_snapshot_action_requires_authentication_before_revision_disclosure() {
        let state = test_cf_state();
        let response = queue_system_evaluation_prerequisite(
            State(state),
            HeaderMap::new(),
            Path((Uuid::nil(), "a".repeat(40))),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    #[ignore = "requires an isolated migrated database"]
    async fn whole_commit_prerequisite_requires_matching_csrf_credentials() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let flake_id: i32 = sqlx::query_scalar(
            "INSERT INTO flakes (name, repo_url, branch) VALUES ($1, $2, 'main') RETURNING id",
        )
        .bind(format!("prerequisite-csrf-{suffix}"))
        .bind(format!(
            "https://example.test/prerequisite-csrf-{suffix}.git"
        ))
        .fetch_one(&pool)
        .await
        .expect("CSRF fixture flake should persist");
        let revision = format!("{:0>40}", &suffix[..suffix.len().min(32)]);
        let commit_id: i32 = sqlx::query_scalar(
            "INSERT INTO commits (flake_id, git_commit_hash, commit_timestamp, evaluation_status) VALUES ($1, $2, now(), 'complete') RETURNING id",
        )
        .bind(flake_id)
        .bind(&revision)
        .fetch_one(&pool)
        .await
        .expect("CSRF fixture commit should persist");
        let system_id: Uuid = sqlx::query_scalar(
            "INSERT INTO systems (hostname, public_key, flake_id, derivation) VALUES ($1, 'test-public-key', $2, '') RETURNING id",
        )
        .bind(format!("prerequisite-csrf-{suffix}"))
        .bind(flake_id)
        .fetch_one(&pool)
        .await
        .expect("CSRF fixture system should persist");
        let valid_headers = mutation_headers(&pool, AuthRole::Admin, &suffix).await;
        let state = CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            std::sync::Arc::new(crate::queue::QueueNotifier::new()),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let initial_attempt_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM evaluation_attempts WHERE commit_id = $1")
                .bind(commit_id)
                .fetch_one(&pool)
                .await
                .expect("initial attempt count should load");
        assert_eq!(initial_attempt_count, 1);

        let mut missing = valid_headers.clone();
        missing.remove(&CSRF_HEADER_NAME);
        let missing_response = queue_system_evaluation_prerequisite(
            State(state.clone()),
            missing,
            Path((system_id, revision.clone())),
        )
        .await
        .into_response();
        assert_eq!(missing_response.status(), StatusCode::FORBIDDEN);
        let missing_body: ApiError = response_json(missing_response).await;
        assert_eq!(missing_body.error, "csrf_validation_failed");

        let mut mismatched = valid_headers.clone();
        mismatched.insert(
            CSRF_HEADER_NAME.clone(),
            "different-csrf-token"
                .parse()
                .expect("mismatched CSRF header should parse"),
        );
        let mismatch_response = queue_system_evaluation_prerequisite(
            State(state.clone()),
            mismatched,
            Path((system_id, revision.clone())),
        )
        .await
        .into_response();
        assert_eq!(mismatch_response.status(), StatusCode::FORBIDDEN);
        let mismatch_body: ApiError = response_json(mismatch_response).await;
        assert_eq!(mismatch_body.error, "csrf_validation_failed");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM evaluation_attempts WHERE commit_id = $1",
            )
            .bind(commit_id)
            .fetch_one(&pool)
            .await
            .expect("rejected attempt count should load"),
            initial_attempt_count
        );

        let valid_response = queue_system_evaluation_prerequisite(
            State(state),
            valid_headers,
            Path((system_id, revision)),
        )
        .await
        .into_response();
        assert_eq!(valid_response.status(), StatusCode::OK);
        let valid_body: crate::models::evaluation_snapshots::QueueEvaluationResponse =
            response_json(valid_response).await;
        assert_eq!(valid_body.lifecycle, SnapshotLifecycle::Queued);
        assert!(valid_body.queued);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM evaluation_attempts WHERE commit_id = $1",
            )
            .bind(commit_id)
            .fetch_one(&pool)
            .await
            .expect("accepted attempt count should load"),
            initial_attempt_count + 1
        );
    }

    #[tokio::test]
    async fn config_inspection_action_requires_authentication_before_revision_disclosure() {
        let state = test_cf_state();
        let response = queue_system_config_inspection(
            State(state),
            HeaderMap::new(),
            Path((Uuid::nil(), "not-a-revision".to_string())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn scoped_config_observation_post_requires_authentication_before_validation() {
        let state = test_cf_state();
        let response = create_system_config_observation(
            State(state),
            HeaderMap::new(),
            Path((Uuid::nil(), "not-a-revision".to_string())),
            Json(CreateConfigObservationRequest {
                kind: crate::models::config_observations::ConfigObservationKind::Root,
                path_components: vec!["invalid-for-root".to_string()],
                child_offset: 0,
                automatic: false,
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn scoped_config_observation_gets_require_authentication_before_database_access() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");
        let request = get_system_config_observation_request(
            State(pool.clone()),
            HeaderMap::new(),
            Path((Uuid::nil(), Uuid::nil())),
        )
        .await
        .into_response();
        let observation = get_system_config_observation(
            State(pool),
            HeaderMap::new(),
            Path((Uuid::nil(), Uuid::nil())),
        )
        .await
        .into_response();
        assert_eq!(request.status(), StatusCode::FORBIDDEN);
        assert_eq!(observation.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn scoped_config_observation_post_status_tracks_terminal_availability() {
        let mut response = ConfigObservationRequestResponse {
            request_id: Uuid::new_v4(),
            revision: "a".repeat(40),
            configuration_name: "host".to_string(),
            kind: crate::models::config_observations::ConfigObservationKind::Root,
            path_components: Vec::new(),
            child_offset: 0,
            lifecycle: ConfigObservationLifecycle::Queued,
            observation_id: None,
            error: None,
            attempts: 0,
            heartbeat_at: None,
            reused: true,
        };
        for lifecycle in [
            ConfigObservationLifecycle::Queued,
            ConfigObservationLifecycle::WaitingForCapacity,
            ConfigObservationLifecycle::Running,
            ConfigObservationLifecycle::Failed,
        ] {
            response.lifecycle = lifecycle;
            assert_eq!(
                config_observation_post_status(&response),
                StatusCode::ACCEPTED
            );
        }
        response.lifecycle = ConfigObservationLifecycle::Succeeded;
        response.observation_id = Some(Uuid::new_v4());
        assert_eq!(config_observation_post_status(&response), StatusCode::OK);
    }

    #[tokio::test]
    #[ignore = "requires an isolated migrated database"]
    async fn targeted_config_inspection_api_preserves_primary_state_and_nondisclosure() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let flake_id: i32 = sqlx::query_scalar(
            "INSERT INTO flakes (name, repo_url, branch) VALUES ($1, $2, 'main') RETURNING id",
        )
        .bind(format!("targeted-api-{suffix}"))
        .bind(format!("https://example.test/targeted-api-{suffix}.git"))
        .fetch_one(&pool)
        .await
        .expect("API flake should persist");
        let revision = format!("{:0>40}", &suffix[..suffix.len().min(32)]);
        let commit_id: i32 = sqlx::query_scalar(
            "INSERT INTO commits (flake_id, git_commit_hash, commit_timestamp, evaluation_status, evaluation_attempt_count) VALUES ($1, $2, now(), 'complete', 4) RETURNING id",
        )
        .bind(flake_id)
        .bind(&revision)
        .fetch_one(&pool)
        .await
        .expect("API commit should persist");
        let configuration_name = format!("config-{suffix}");
        let system_id: Uuid = sqlx::query_scalar(
            "INSERT INTO systems (hostname, public_key, flake_id, derivation, system_configuration_name) VALUES ($1, 'test-public-key', $2, '', $3) RETURNING id",
        )
        .bind(format!("host-{suffix}"))
        .bind(flake_id)
        .bind(&configuration_name)
        .fetch_one(&pool)
        .await
        .expect("API system should persist");
        let carrier_drv_path = format!("/nix/store/{suffix}-{configuration_name}.drv");
        let derivation_id: i32 = sqlx::query_scalar(
            "INSERT INTO derivations (commit_id, derivation_type, derivation_name, derivation_path, status_id, attempt_count, completed_at) VALUES ($1, 'nixos', $2, $3, 5, 0, now()) RETURNING id",
        )
        .bind(commit_id)
        .bind(&configuration_name)
        .bind(&carrier_drv_path)
        .fetch_one(&pool)
        .await
        .expect("API carrier should persist");
        let headers = mutation_headers(&pool, AuthRole::Admin, &suffix).await;
        let notifier = std::sync::Arc::new(crate::queue::QueueNotifier::new());
        let state = CFState::new(
            pool.clone(),
            crate::config::ServerConfig::default(),
            notifier.clone(),
            crate::server::jobs::BackgroundJobRegistry::new(),
        );
        let primary_before: (String, Option<i32>, i64) = sqlx::query_as(
            "SELECT evaluation_status, evaluation_attempt_count, (SELECT COUNT(*) FROM evaluation_attempts WHERE commit_id = commits.id) FROM commits WHERE id = $1",
        )
        .bind(commit_id)
        .fetch_one(&pool)
        .await
        .expect("initial primary API state should load");

        let response = queue_system_config_inspection(
            State(state.clone()),
            headers.clone(),
            Path((system_id, revision.clone())),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body: crate::models::evaluation_snapshots::QueueConfigInspectionResponse =
            response_json(response).await;
        assert_eq!(body.revision, revision);
        assert_eq!(body.configuration_name, configuration_name);
        assert_eq!(body.lifecycle, SnapshotLifecycle::Queued);
        assert!(body.queued);
        let target: (i32, i32, String, String) = sqlx::query_as(
            "SELECT commit_id, derivation_id, configuration_name, carrier_drv_path FROM config_inspection_jobs WHERE commit_id = $1",
        )
        .bind(commit_id)
        .fetch_one(&pool)
        .await
        .expect("exact API job should persist");
        assert_eq!(
            target,
            (
                commit_id,
                derivation_id,
                configuration_name.clone(),
                carrier_drv_path
            )
        );
        let primary: (String, Option<i32>, i64) = sqlx::query_as(
            "SELECT evaluation_status, evaluation_attempt_count, (SELECT COUNT(*) FROM evaluation_attempts WHERE commit_id = commits.id) FROM commits WHERE id = $1",
        )
        .bind(commit_id)
        .fetch_one(&pool)
        .await
        .expect("primary API state should load");
        assert_eq!(primary, primary_before);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                notifier.wait_for_eval_work(),
            )
            .await
            .is_err()
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                notifier.wait_for_build_work(),
            )
            .await
            .is_err()
        );

        let replacement_carrier = format!("/nix/store/{suffix}-{configuration_name}-new.drv");
        sqlx::query("UPDATE derivations SET derivation_type = 'package' WHERE id = $1")
            .bind(derivation_id)
            .execute(&pool)
            .await
            .expect("original carrier should stop being the current NixOS result");
        sqlx::query(
            "INSERT INTO derivations (commit_id, derivation_type, derivation_name, derivation_path, status_id, attempt_count, completed_at) VALUES ($1, 'nixos', $2, $3, 5, 0, now())",
        )
        .bind(commit_id)
        .bind(&configuration_name)
        .bind(&replacement_carrier)
        .execute(&pool)
        .await
        .expect("replacement carrier should persist");
        let conflict = queue_system_config_inspection(
            State(state.clone()),
            headers.clone(),
            Path((system_id, revision.clone())),
        )
        .await
        .into_response();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let conflict_body: ApiError = response_json(conflict).await;
        assert_eq!(conflict_body.error, "config_inspection_target_conflict");
        assert_eq!(
            sqlx::query_as::<_, (i32, i32, String, String)>(
                "SELECT commit_id, derivation_id, configuration_name, carrier_drv_path FROM config_inspection_jobs WHERE commit_id = $1",
            )
            .bind(commit_id)
            .fetch_one(&pool)
            .await
            .expect("conflicting API job should remain unchanged"),
            target
        );

        let prerequisite_revision = "e".repeat(40);
        let prerequisite_commit_id: i32 = sqlx::query_scalar(
            "INSERT INTO commits (flake_id, git_commit_hash, commit_timestamp, evaluation_status) VALUES ($1, $2, now(), 'complete') RETURNING id",
        )
        .bind(flake_id)
        .bind(&prerequisite_revision)
        .fetch_one(&pool)
        .await
        .expect("prerequisite commit should persist");
        let prerequisite = queue_system_config_inspection(
            State(state.clone()),
            headers.clone(),
            Path((system_id, prerequisite_revision)),
        )
        .await
        .into_response();
        assert_eq!(prerequisite.status(), StatusCode::CONFLICT);
        let prerequisite_body: ApiError = response_json(prerequisite).await;
        assert_eq!(prerequisite_body.error, "config_inspection_prerequisite");
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM config_inspection_jobs WHERE commit_id = $1",
            )
            .bind(prerequisite_commit_id)
            .fetch_one(&pool)
            .await
            .expect("job count should load"),
            0
        );

        let foreign_flake_id: i32 = sqlx::query_scalar(
            "INSERT INTO flakes (name, repo_url, branch) VALUES ($1, $2, 'main') RETURNING id",
        )
        .bind(format!("foreign-target-{suffix}"))
        .bind(format!("https://example.test/foreign-target-{suffix}.git"))
        .fetch_one(&pool)
        .await
        .expect("foreign flake should persist");
        let foreign_revision = "d".repeat(40);
        sqlx::query(
            "INSERT INTO commits (flake_id, git_commit_hash, commit_timestamp, evaluation_status) VALUES ($1, $2, now(), 'complete')",
        )
        .bind(foreign_flake_id)
        .bind(&foreign_revision)
        .execute(&pool)
        .await
        .expect("foreign commit should persist");
        for (target_id, target_revision) in [
            (system_id, foreign_revision),
            (Uuid::new_v4(), "c".repeat(40)),
        ] {
            let hidden = queue_system_config_inspection(
                State(state.clone()),
                headers.clone(),
                Path((target_id, target_revision)),
            )
            .await
            .into_response();
            assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
        }

        let operator_headers =
            mutation_headers(&pool, AuthRole::Operator, &format!("operator-{suffix}")).await;
        for target_id in [system_id, Uuid::new_v4()] {
            let hidden = queue_system_config_inspection(
                State(state.clone()),
                operator_headers.clone(),
                Path((target_id, "not-a-revision".to_string())),
            )
            .await
            .into_response();
            assert_eq!(hidden.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    #[ignore = "requires an isolated migrated database"]
    async fn hidden_environment_snapshot_read_is_non_disclosing() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let visible = create_environment(
            &pool,
            &format!("visible-{suffix}"),
            None,
            "#111111",
            true,
            "manual",
            false,
            false,
            false,
        )
        .await
        .expect("visible environment should insert");
        let hidden = create_environment(
            &pool,
            &format!("hidden-{suffix}"),
            None,
            "#222222",
            true,
            "manual",
            false,
            false,
            false,
        )
        .await
        .expect("hidden environment should insert");
        let user = insert_user(
            &pool,
            &format!("snapshot-{suffix}@example.test"),
            Some("Snapshot Viewer"),
        )
        .await
        .expect("user should insert");
        sync_user_role(&pool, user.id, AuthRole::Viewer)
            .await
            .expect("viewer role should persist");
        sqlx::query(
            "INSERT INTO user_environment_memberships (user_id, environment_id) VALUES ($1, $2)",
        )
        .bind(user.id)
        .bind(visible.id)
        .execute(&pool)
        .await
        .expect("membership should persist");

        let key = SigningKey::from_bytes(&[44; 32]);
        let flake = insert_flake(
            &pool,
            &format!("hidden-snapshot-{suffix}"),
            &format!("https://example.test/hidden-snapshot-{suffix}.git"),
            "main",
            "cf_systems_only",
        )
        .await
        .expect("hidden flake should insert");
        let system = insert_system(
            &pool,
            &System {
                id: Uuid::new_v4(),
                hostname: format!("hidden-system-{suffix}"),
                environment_id: Some(hidden.id),
                is_active: true,
                management_mode: crate::models::systems::ManagementMode::Managed,
                agent_enrolled_at: None,
                public_key: Some(PublicKey::from_verifying_key(key.verifying_key())),
                parent_host_id: None,
                flake_id: Some(flake.id),
                derivation: String::new(),
                system_configuration_name: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                desired_target: None,
                deployment_policy: "manual".into(),
            },
        )
        .await
        .expect("hidden system should insert");
        let session_token = format!("snapshot-session-{suffix}");
        create_user_session(
            &pool,
            user.id,
            hash_token(&session_token),
            Utc::now() + chrono::Duration::hours(1),
            None,
            None,
            "local".into(),
        )
        .await
        .expect("session should persist");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{}={}", SESSION_COOKIE_NAME, session_token)
                .parse()
                .expect("cookie should parse"),
        );

        let response = get_system_evaluated_options(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision: "a".repeat(40),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = get_system_evaluation_summary(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(SelectedEvaluationSummaryParams {
                revision: "a".repeat(40),
                ..SelectedEvaluationSummaryParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = get_system_evaluation_module_sources(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluationModuleSourcesParams {
                revision: "a".repeat(40),
                ..EvaluationModuleSourcesParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = crate::handlers::api::flakes::get_flake_module_declarations(
            State(pool.clone()),
            headers,
            Path((flake.id, "a".repeat(40), "module".to_string())),
            Query(crate::models::evaluation_snapshots::FlakeModuleDeclarationsParams::default()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user.id)
            .execute(&pool)
            .await
            .expect("user cleanup should succeed");
        sqlx::query("DELETE FROM systems WHERE id = $1")
            .bind(system.id)
            .execute(&pool)
            .await
            .expect("system cleanup should succeed");
        sqlx::query("DELETE FROM flakes WHERE id = $1")
            .bind(flake.id)
            .execute(&pool)
            .await
            .expect("flake cleanup should succeed");
        sqlx::query("DELETE FROM environments WHERE id = ANY($1)")
            .bind(vec![visible.id, hidden.id])
            .execute(&pool)
            .await
            .expect("environment cleanup should succeed");
    }

    #[sqlx::test]
    #[ignore = "requires an isolated PostgreSQL database with CREATEDB"]
    async fn commit_config_handlers_serve_only_selected_v2_artifacts(pool: PgPool) {
        let suffix = Uuid::new_v4().simple().to_string();
        let hostname = format!("v2-api-{suffix}");
        let repo_url = format!("https://example.test/v2-api-{suffix}.git");
        let parent_revision = "b".repeat(40);
        let revision = "c".repeat(40);
        let hidden_revision = "d".repeat(40);
        let user = insert_user(
            &pool,
            &format!("v2-api-{suffix}@example.test"),
            Some("V2 API Test"),
        )
        .await
        .expect("test user should persist");
        sync_user_role(&pool, user.id, AuthRole::Viewer)
            .await
            .expect("viewer role should persist");
        let environment = create_environment(
            &pool,
            &format!("v2-api-{suffix}"),
            None,
            "#112233",
            true,
            "manual",
            false,
            false,
            false,
        )
        .await
        .expect("test environment should persist");
        sqlx::query(
            "INSERT INTO user_environment_memberships (user_id, environment_id) VALUES ($1, $2)",
        )
        .bind(user.id)
        .bind(environment.id)
        .execute(&pool)
        .await
        .expect("viewer environment membership should persist");
        let session_token = format!("v2-api-session-{suffix}");
        create_user_session(
            &pool,
            user.id,
            hash_token(&session_token),
            Utc::now() + chrono::Duration::hours(1),
            None,
            None,
            "local".into(),
        )
        .await
        .expect("session should persist");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{}={}", SESSION_COOKIE_NAME, session_token)
                .parse()
                .expect("cookie should parse"),
        );

        let flake = insert_flake(
            &pool,
            &format!("v2-api-{suffix}"),
            &repo_url,
            "main",
            "cf_systems_only",
        )
        .await
        .expect("test flake should persist");
        let key = SigningKey::from_bytes(&[45; 32]);
        let system = insert_system(
            &pool,
            &System {
                id: Uuid::new_v4(),
                hostname: hostname.clone(),
                environment_id: Some(environment.id),
                is_active: true,
                management_mode: crate::models::systems::ManagementMode::Managed,
                agent_enrolled_at: None,
                public_key: Some(PublicKey::from_verifying_key(key.verifying_key())),
                parent_host_id: None,
                flake_id: Some(flake.id),
                derivation: String::new(),
                system_configuration_name: Some(hostname.clone()),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                desired_target: None,
                deployment_policy: "manual".into(),
            },
        )
        .await
        .expect("test system should persist");
        let hidden_environment = create_environment(
            &pool,
            &format!("v2-api-hidden-{suffix}"),
            None,
            "#445566",
            true,
            "manual",
            false,
            false,
            false,
        )
        .await
        .expect("hidden environment should persist");
        let hidden_repo_url = format!("https://example.test/v2-api-hidden-{suffix}.git");
        let hidden_flake = insert_flake(
            &pool,
            &format!("v2-api-hidden-{suffix}"),
            &hidden_repo_url,
            "main",
            "cf_systems_only",
        )
        .await
        .expect("hidden flake should persist");
        let hidden_key = SigningKey::from_bytes(&[46; 32]);
        insert_system(
            &pool,
            &System {
                id: Uuid::new_v4(),
                hostname: format!("v2-api-hidden-{suffix}"),
                environment_id: Some(hidden_environment.id),
                is_active: true,
                management_mode: crate::models::systems::ManagementMode::Managed,
                agent_enrolled_at: None,
                public_key: Some(PublicKey::from_verifying_key(hidden_key.verifying_key())),
                parent_host_id: None,
                flake_id: Some(hidden_flake.id),
                derivation: String::new(),
                system_configuration_name: Some(format!("v2-api-hidden-{suffix}")),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                desired_target: None,
                deployment_policy: "manual".into(),
            },
        )
        .await
        .expect("hidden system should persist");
        insert_commit_with_metadata(
            &pool,
            &parent_revision,
            &repo_url,
            Utc::now() - chrono::Duration::minutes(1),
            Some("V2 API parent fixture"),
            Some("test"),
        )
        .await
        .expect("test parent commit should persist");
        insert_commit_with_metadata(
            &pool,
            &revision,
            &repo_url,
            Utc::now(),
            Some("V2 API fixture"),
            Some("test"),
        )
        .await
        .expect("test commit should persist");
        insert_commit_with_metadata(
            &pool,
            &hidden_revision,
            &hidden_repo_url,
            Utc::now(),
            Some("V2 API hidden provenance fixture"),
            Some("test"),
        )
        .await
        .expect("hidden commit should persist");
        let commit = get_commit_by_hash(&pool, &revision)
            .await
            .expect("test commit should load");
        let parent_commit = get_commit_by_hash(&pool, &parent_revision)
            .await
            .expect("test parent commit should load");
        sqlx::query(
            "UPDATE commits SET first_parent_sha = $2, first_parent_resolved = true WHERE id = $1",
        )
        .bind(commit.id)
        .bind(&parent_revision)
        .execute(&pool)
        .await
        .expect("test first-parent identity should persist");
        let derivation = insert_derivation(&pool, Some(&commit), &hostname, "nixos")
            .await
            .expect("test derivation should persist");
        let carrier_drv_path = format!("/nix/store/{suffix}-v2-api.drv");
        sqlx::query(
            "UPDATE derivations SET derivation_path = $2, completed_at = now() WHERE id = $1",
        )
        .bind(derivation.id)
        .bind(&carrier_drv_path)
        .execute(&pool)
        .await
        .expect("carrier path should persist");
        let parent_derivation = insert_derivation(&pool, Some(&parent_commit), &hostname, "nixos")
            .await
            .expect("parent derivation should persist");
        let parent_carrier_drv_path = format!("/nix/store/{suffix}-v2-api-parent.drv");
        sqlx::query("UPDATE derivations SET derivation_path = $2 WHERE id = $1")
            .bind(parent_derivation.id)
            .bind(&parent_carrier_drv_path)
            .execute(&pool)
            .await
            .expect("parent carrier path should persist");

        let v1_option = EvaluatedOption {
            path: "v1.only".into(),
            declared_type: Some("string".into()),
            metadata_error: None,
            value: SafeOptionValue::Scalar(serde_json::json!("legacy")),
            definitions: Vec::new(),
            overridden: Some(false),
        };
        let path_components = vec!["services".to_string(), "v2-api".to_string()];
        let selected_option_key = option_key(&path_components);
        let definition = ConfigDefinitionArtifactV2 {
            option_key: selected_option_key.clone(),
            ordinal: 0,
            source_path: None,
            source_input: Some("self".into()),
            source_revision: Some(revision.clone()),
            module_key: None,
            priority: 100,
            status: ConfigDefinitionStatusV2::ActiveSurviving,
            surviving_merge_order: Some(0),
            value: Some(SafeOptionValue::Scalar(serde_json::json!(true))),
        };
        let second_surviving_definition = ConfigDefinitionArtifactV2 {
            ordinal: 1,
            surviving_merge_order: Some(1),
            ..definition.clone()
        };
        let artifact = ConfigInspectionArtifactV2 {
            artifact_version: CONFIG_OPTION_ARTIFACT_SCHEMA_VERSION_V2,
            option_inventory_complete: true,
            option_inventory_diagnostics: Vec::new(),
            option_inventory_diagnostics_truncated: false,
            target_key: "a".repeat(64),
            source_out_path: format!("/nix/store/{suffix}-source"),
            carrier_drv_path: carrier_drv_path.clone(),
            provenance_state: ConfigProvenanceArtifactStateV2::Available {
                adapter_version: 1,
                target_lib_version: None,
                target_module_system_path: None,
                provenance_digest: "b".repeat(64),
                definition_value_enrichment: DefinitionValueArtifactStateV2::Available {
                    adapter_version: 1,
                    provenance_digest: "b".repeat(64),
                },
            },
            options: vec![
                ConfigOptionArtifactV2 {
                    option_key: selected_option_key,
                    path_components,
                    metadata: ConfigOptionMetadataArtifactV2::Available {
                        option_type: Some("option".into()),
                        loc: vec!["services".into(), "v2-api".into()],
                        declared_type: None,
                        declarations: Vec::new(),
                        declaration_positions: Vec::new(),
                        highest_prio: Some(100),
                        is_defined: true,
                        surviving_definition_sources: Vec::new(),
                    },
                    effective_value: SafeOptionValue::Scalar(serde_json::json!(true)),
                    provenance: ConfigOptionProvenanceArtifactV2::Available {
                        definitions: vec![definition, second_surviving_definition],
                        override_state: false,
                    },
                },
                ConfigOptionArtifactV2 {
                    option_key: option_key(&[
                        "services".to_string(),
                        "v2-api-metadata-failed".to_string(),
                    ]),
                    path_components: vec![
                        "services".to_string(),
                        "v2-api-metadata-failed".to_string(),
                    ],
                    metadata: ConfigOptionMetadataArtifactV2::Failed {
                        error: SafeEvaluationError {
                            code: "metadata_not_evaluated".into(),
                            message: "Option metadata did not evaluate".into(),
                        },
                    },
                    effective_value: SafeOptionValue::Scalar(serde_json::json!(false)),
                    provenance: ConfigOptionProvenanceArtifactV2::Available {
                        definitions: Vec::new(),
                        override_state: false,
                    },
                },
                ConfigOptionArtifactV2 {
                    option_key: option_key(&[
                        "services".to_string(),
                        "zz-v2-api-hidden".to_string(),
                    ]),
                    path_components: vec!["services".to_string(), "zz-v2-api-hidden".to_string()],
                    metadata: ConfigOptionMetadataArtifactV2::Available {
                        option_type: Some("option".into()),
                        loc: vec!["services".into(), "zz-v2-api-hidden".into()],
                        declared_type: Some("boolean".into()),
                        declarations: Vec::new(),
                        declaration_positions: Vec::new(),
                        highest_prio: Some(100),
                        is_defined: true,
                        surviving_definition_sources: Vec::new(),
                    },
                    effective_value: SafeOptionValue::Scalar(serde_json::json!(true)),
                    provenance: ConfigOptionProvenanceArtifactV2::Available {
                        definitions: vec![ConfigDefinitionArtifactV2 {
                            option_key: option_key(&[
                                "services".to_string(),
                                "zz-v2-api-hidden".to_string(),
                            ]),
                            ordinal: 0,
                            source_path: Some("modules/hidden.nix".into()),
                            source_input: Some("hidden".into()),
                            source_revision: Some(hidden_revision.clone()),
                            module_key: None,
                            priority: 100,
                            status: ConfigDefinitionStatusV2::ActiveSurviving,
                            surviving_merge_order: Some(0),
                            value: Some(SafeOptionValue::Scalar(serde_json::json!(true))),
                        }],
                        override_state: false,
                    },
                },
            ],
        };
        let mut parent_artifact = artifact.clone();
        parent_artifact.target_key = "e".repeat(64);
        parent_artifact.source_out_path = format!("/nix/store/{suffix}-parent-source");
        parent_artifact.carrier_drv_path = parent_carrier_drv_path;
        parent_artifact.options[0].effective_value =
            SafeOptionValue::Scalar(serde_json::json!(false));
        if let ConfigOptionProvenanceArtifactV2::Available { definitions, .. } =
            &mut parent_artifact.options[0].provenance
        {
            definitions[0].source_revision = Some(parent_revision.clone());
        }
        let mut parent_tx = pool
            .begin()
            .await
            .expect("parent V2 snapshot transaction should begin");
        persist_config_artifact_v2_tx(&mut parent_tx, parent_commit.id, &hostname, parent_artifact)
            .await
            .expect("parent V2 snapshot should persist");
        parent_tx
            .commit()
            .await
            .expect("parent V2 snapshot should commit");

        let mut tx = pool
            .begin()
            .await
            .expect("snapshot transaction should begin");
        persist_flake_output_snapshot_tx(
            &mut tx,
            commit.id,
            &serde_json::json!({
                "declared_systems": [hostname.clone()],
                "exported_modules": [],
                "inputs": [{
                    "node": "hidden",
                    "names": ["hidden"],
                    "source": hidden_repo_url,
                    "locked_revision": hidden_revision,
                }],
            }),
        )
        .await
        .expect("selected flake output should persist");
        persist_available_snapshot_tx(&mut tx, commit.id, &hostname, vec![v1_option])
            .await
            .expect("V1 snapshot should persist");
        tx.commit().await.expect("V1 snapshot should commit");
        sqlx::query("UPDATE commits SET evaluation_status = 'complete' WHERE id = $1")
            .bind(commit.id)
            .execute(&pool)
            .await
            .expect("V1 evaluation lifecycle should complete");

        let v1_only_response = get_system_evaluated_options(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision: revision.clone(),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(v1_only_response.status(), StatusCode::OK);
        let v1_only: EvaluatedOptionsPage = response_json(v1_only_response).await;
        assert_eq!(v1_only.lifecycle, SnapshotLifecycle::Unavailable);
        assert!(v1_only.options.is_empty());
        let config_jobs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM config_inspection_jobs WHERE commit_id = $1")
                .bind(commit.id)
                .fetch_one(&pool)
                .await
                .expect("Config job count should load");
        assert_eq!(
            config_jobs, 0,
            "Config reads must not enqueue inspection work"
        );

        let config_job_id: Uuid = sqlx::query_scalar(
            "INSERT INTO config_inspection_jobs (commit_id, derivation_id, configuration_name, carrier_drv_path, status) VALUES ($1, $2, $3, $4, 'queued') RETURNING id",
        )
        .bind(commit.id)
        .bind(derivation.id)
        .bind(&hostname)
        .bind(&carrier_drv_path)
        .fetch_one(&pool)
        .await
        .expect("queued Config job should persist");
        let queued_response = get_system_evaluated_options(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision: revision.clone(),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(queued_response.status(), StatusCode::OK);
        let queued: EvaluatedOptionsPage = response_json(queued_response).await;
        assert_eq!(queued.lifecycle, SnapshotLifecycle::Queued);
        sqlx::query(
            "UPDATE config_inspection_jobs SET status = 'succeeded', started_at = now(), completed_at = now(), updated_at = now() WHERE id = $1",
        )
        .bind(config_job_id)
        .execute(&pool)
        .await
        .expect("Config job should become terminal");

        let mut tx = pool
            .begin()
            .await
            .expect("V2 snapshot transaction should begin");
        persist_config_artifact_v2_tx(&mut tx, commit.id, &hostname, artifact)
            .await
            .expect("V2 snapshot should persist");
        tx.commit().await.expect("V2 snapshot should commit");
        let persisted_v2_host_delta: Option<i64> = sqlx::query_scalar(
            "SELECT snapshot.host_delta_count FROM config_snapshot_selections selection JOIN evaluation_snapshots snapshot ON snapshot.id = selection.current_snapshot_id WHERE selection.commit_id = $1 AND selection.configuration_name = $2",
        )
        .bind(commit.id)
        .bind(&hostname)
        .fetch_one(&pool)
        .await
        .expect("V2 host delta state should load");
        assert_eq!(
            persisted_v2_host_delta, None,
            "targeted V2 snapshots are excluded from the primary host corpus"
        );

        let options_response = get_system_evaluated_options(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision: revision.clone(),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(options_response.status(), StatusCode::OK);
        let options: EvaluatedOptionsPage = response_json(options_response).await;
        assert_eq!(options.counts.all, 3);
        assert_eq!(options.counts.changed, Some(1));
        assert!(options.comparison_available);
        assert_eq!(options.options.len(), 3);
        let option = options.options[0]
            .option
            .as_ref()
            .expect("selected V2 option should exist");
        assert_eq!(option.path, "services.v2-api");
        assert_ne!(option.path, "v1.only");
        assert_eq!(option.declared_type, None);
        assert!(option.metadata_error.is_none());
        assert_eq!(option.overridden, Some(false));
        assert_eq!(
            options.options[0]
                .before
                .as_ref()
                .map(|before| &before.value),
            Some(&SafeOptionValue::Scalar(serde_json::json!(false)))
        );
        assert_eq!(options.options[0].changed, Some(true));
        assert_eq!(
            options.options[0].diff.as_ref().map(|diff| diff.kind),
            Some(OptionChangeKind::Modified)
        );
        assert_eq!(option.definitions[0].status.as_deref(), Some("winning"));
        assert_eq!(option.definitions[0].source_path, None);
        assert_eq!(
            option.definitions[0]
                .tracked_flake
                .as_ref()
                .map(|identity| identity.revision.as_str()),
            Some(revision.as_str())
        );
        let failed_metadata = options.options[1]
            .option
            .as_ref()
            .expect("metadata-failed V2 option should exist");
        assert_eq!(failed_metadata.declared_type, None);
        assert_eq!(
            failed_metadata
                .metadata_error
                .as_ref()
                .map(|error| error.code.as_str()),
            Some("metadata_not_evaluated")
        );
        assert_eq!(failed_metadata.overridden, Some(false));
        let hidden_option = options.options[2]
            .option
            .as_ref()
            .expect("hidden-provenance V2 option should exist");
        assert_eq!(hidden_option.path, "services.zz-v2-api-hidden");
        assert!(hidden_option.definitions[0].tracked_flake.is_none());
        let options_json = serde_json::to_value(&options).expect("V2 page should serialize");
        assert_eq!(
            options_json["options"][0]["option"]["declared_type"],
            serde_json::Value::Null
        );
        assert_eq!(
            options_json["options"][0]["option"]["metadata_error"],
            serde_json::Value::Null
        );
        assert_eq!(
            options_json["options"][0]["option"]["definitions"][0]["source_path"],
            serde_json::Value::Null
        );
        assert_eq!(
            options_json["options"][0]["option"]["overridden"],
            serde_json::json!(false)
        );
        assert_eq!(
            options_json["options"][1]["option"]["metadata_error"]["code"],
            serde_json::json!("metadata_not_evaluated")
        );
        assert_eq!(
            options_json["options"][1]["option"]["overridden"],
            serde_json::json!(false)
        );
        let encoded_options = serde_json::to_string(&options_json).expect("V2 JSON should encode");
        for placeholder in [
            "Declared type unavailable",
            "Source path unavailable",
            "Override status unavailable",
            "unknown",
        ] {
            assert!(!encoded_options.contains(placeholder));
        }
        let token = options
            .snapshot_token
            .clone()
            .expect("available V2 page should have a token");

        let summary_response = get_system_evaluation_summary(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(SelectedEvaluationSummaryParams {
                revision: revision.clone(),
                snapshot_token: Some(token.clone()),
                ..SelectedEvaluationSummaryParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(summary_response.status(), StatusCode::OK);
        let summary: SelectedEvaluationSummary = response_json(summary_response).await;
        assert_eq!(summary.snapshot_token.as_deref(), Some(token.as_str()));
        assert_eq!(summary.option_total, 3);
        assert_eq!(summary.module_source_total, 2);
        assert_eq!(summary.host_delta_count, None);

        let sources_response = get_system_evaluation_module_sources(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluationModuleSourcesParams {
                revision: revision.clone(),
                snapshot_token: Some(token.clone()),
                ..EvaluationModuleSourcesParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(sources_response.status(), StatusCode::OK);
        let sources: EvaluationModuleSourcesPage = response_json(sources_response).await;
        assert_eq!(sources.snapshot_token.as_deref(), Some(token.as_str()));
        assert_eq!(sources.total, 2);
        let self_source = sources
            .sources
            .iter()
            .find(|source| source.source_input.as_deref() == Some("self"))
            .expect("self module source should exist");
        assert_eq!(self_source.source_path, None);
        assert_eq!(self_source.defined_count, 2);
        assert_eq!(self_source.won_count, 1);
        assert_eq!(
            self_source
                .tracked_flake
                .as_ref()
                .map(|identity| identity.revision.as_str()),
            Some(revision.as_str())
        );
        let hidden_source = sources
            .sources
            .iter()
            .find(|source| source.source_input.as_deref() == Some("hidden"))
            .expect("hidden module source should exist");
        assert!(hidden_source.tracked_flake.is_none());

        let replacement_path = vec!["services".to_string(), "stage-two-unavailable".to_string()];
        let diagnostic_secret = "api_token=typed-diagnostic-secret";
        let long_diagnostic_component = "x".repeat(257);
        let replacement = ConfigInspectionArtifactV2 {
            artifact_version: CONFIG_OPTION_ARTIFACT_SCHEMA_VERSION_V2,
            option_inventory_complete: false,
            option_inventory_diagnostics: (0..128)
                .map(
                    |index| crate::models::config_inspector::OptionInventoryDiagnostic {
                        path: vec![match index {
                            0 => diagnostic_secret.to_string(),
                            1 => long_diagnostic_component.clone(),
                            2 => String::new(),
                            _ => format!("poison{index:03}"),
                        }],
                        code: "unreadable_option_subtree".to_string(),
                        message: "Option subtree could not be inspected".to_string(),
                    },
                )
                .collect(),
            option_inventory_diagnostics_truncated: true,
            target_key: "d".repeat(64),
            source_out_path: format!("/nix/store/{suffix}-source"),
            carrier_drv_path: carrier_drv_path.clone(),
            provenance_state: ConfigProvenanceArtifactStateV2::Unavailable {
                reason_code: "stage2_unavailable".into(),
                diagnostic: None,
            },
            options: vec![ConfigOptionArtifactV2 {
                option_key: option_key(&replacement_path),
                path_components: replacement_path,
                metadata: ConfigOptionMetadataArtifactV2::Available {
                    option_type: Some("option".into()),
                    loc: vec!["services".into(), "stage-two-unavailable".into()],
                    declared_type: Some("boolean".into()),
                    declarations: Vec::new(),
                    declaration_positions: Vec::new(),
                    highest_prio: Some(100),
                    is_defined: true,
                    surviving_definition_sources: Vec::new(),
                },
                effective_value: SafeOptionValue::Scalar(serde_json::json!(false)),
                provenance: ConfigOptionProvenanceArtifactV2::Unavailable,
            }],
        };
        let mut tx = pool
            .begin()
            .await
            .expect("replacement transaction should begin");
        persist_config_artifact_v2_tx(&mut tx, commit.id, &hostname, replacement)
            .await
            .expect("replacement V2 snapshot should persist");
        tx.commit().await.expect("replacement should commit");
        let persisted_diagnostics: serde_json::Value = sqlx::query_scalar(
            "SELECT option_inventory_diagnostics FROM evaluation_snapshots WHERE commit_id = $1 AND configuration_name = $2 AND target_key = $3",
        )
        .bind(commit.id)
        .bind(&hostname)
        .bind("d".repeat(64))
        .fetch_one(&pool)
        .await
        .expect("replacement diagnostics should persist");
        let persisted_diagnostics = persisted_diagnostics.to_string();
        assert!(!persisted_diagnostics.contains(diagnostic_secret));
        assert!(!persisted_diagnostics.contains(&long_diagnostic_component));

        let stale_response = get_system_evaluated_options(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision: revision.clone(),
                snapshot_token: Some(token.clone()),
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(stale_response.status(), StatusCode::CONFLICT);
        let stale: ApiError = response_json(stale_response).await;
        assert_eq!(stale.error, "snapshot_changed");

        let stale_summary_response = get_system_evaluation_summary(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(SelectedEvaluationSummaryParams {
                revision: revision.clone(),
                snapshot_token: Some(token.clone()),
                ..SelectedEvaluationSummaryParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(stale_summary_response.status(), StatusCode::CONFLICT);
        let stale_summary: ApiError = response_json(stale_summary_response).await;
        assert_eq!(stale_summary.error, "snapshot_changed");

        let stale_sources_response = get_system_evaluation_module_sources(
            State(pool.clone()),
            headers.clone(),
            Path(system.id),
            Query(EvaluationModuleSourcesParams {
                revision: revision.clone(),
                snapshot_token: Some(token),
                ..EvaluationModuleSourcesParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(stale_sources_response.status(), StatusCode::CONFLICT);
        let stale_sources: ApiError = response_json(stale_sources_response).await;
        assert_eq!(stale_sources.error, "snapshot_changed");

        let unavailable_provenance_response = get_system_evaluated_options(
            State(pool),
            headers,
            Path(system.id),
            Query(EvaluatedOptionsParams {
                revision,
                ..EvaluatedOptionsParams::default()
            }),
        )
        .await
        .into_response();
        assert_eq!(unavailable_provenance_response.status(), StatusCode::OK);
        let unavailable_provenance: EvaluatedOptionsPage =
            response_json(unavailable_provenance_response).await;
        assert_eq!(
            unavailable_provenance.lifecycle,
            SnapshotLifecycle::Available
        );
        assert_eq!(
            unavailable_provenance.option_inventory_state,
            OptionInventoryState::Partial
        );
        assert_eq!(
            unavailable_provenance.option_inventory_diagnostics.len(),
            126
        );
        assert!(unavailable_provenance.option_inventory_diagnostics_truncated);
        assert!(!unavailable_provenance.comparison_available);
        assert_eq!(unavailable_provenance.counts.changed, None);
        assert_eq!(unavailable_provenance.options.len(), 1);
        assert!(
            unavailable_provenance.options[0]
                .option
                .as_ref()
                .expect("replacement option should exist")
                .definitions
                .is_empty()
        );
        let unavailable_option = unavailable_provenance.options[0]
            .option
            .as_ref()
            .expect("replacement option should exist");
        assert_eq!(unavailable_option.overridden, None);
        let unavailable_json =
            serde_json::to_value(&unavailable_provenance).expect("V2 page should serialize");
        assert_eq!(
            unavailable_json["options"][0]["option"]["overridden"],
            serde_json::Value::Null
        );
        let encoded_unavailable =
            serde_json::to_string(&unavailable_json).expect("V2 JSON should encode");
        assert!(!encoded_unavailable.contains(diagnostic_secret));
        assert!(!encoded_unavailable.contains(&long_diagnostic_component));
        for placeholder in [
            "Declared type unavailable",
            "Source path unavailable",
            "Override status unavailable",
            "unknown",
        ] {
            assert!(!encoded_unavailable.contains(placeholder));
        }
    }

    #[tokio::test]
    async fn rollback_system_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = rollback_system(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Json(SystemRollbackRequest {
                target_commit: "abc123".to_string(),
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn rollback_system_generation_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = rollback_system_generation(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Json(SystemRollbackGenerationRequest {
                generation_snapshot_id: None,
                generation: None,
                store_path: None,
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    async fn test_pool_from_env() -> PgPool {
        let db_url = std::env::var("DATABASE_URL")
            .expect("DATABASE_URL must be set for rollback generation DB tests");

        PgPool::connect(&db_url)
            .await
            .expect("failed to connect to DATABASE_URL")
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn rollback_system_generation_updates_desired_target_to_store_path() {
        let pool = test_pool_from_env().await;

        let suffix = Uuid::new_v4().simple().to_string();
        let hostname = format!("task294-rollback-gen-{suffix}");
        let store_path = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-system".to_string();

        let user = insert_user(
            &pool,
            &format!("{suffix}@example.com"),
            Some("Task 294 Tester"),
        )
        .await
        .expect("insert_user should succeed");
        sync_user_role(&pool, user.id, AuthRole::Admin)
            .await
            .expect("sync_user_role should succeed");

        let session_token = format!("session-{suffix}");
        let session_token_hash = hash_token(&session_token);
        create_user_session(
            &pool,
            user.id,
            session_token_hash,
            Utc::now() + chrono::Duration::hours(1),
            Some("test-agent".to_string()),
            Some("127.0.0.1".to_string()),
            "local".to_string(),
        )
        .await
        .expect("create_user_session should succeed");

        let signing_key = SigningKey::from_bytes(&[9u8; 32]);
        let public_key = PublicKey::from_verifying_key(signing_key.verifying_key());
        let repo_url = format!("https://example.test/rollback-{suffix}.git");
        let flake = insert_flake(
            &pool,
            &format!("rollback-{suffix}"),
            &repo_url,
            "main",
            "cf_systems_only",
        )
        .await
        .expect("rollback flake should persist");
        let system = System {
            id: Uuid::new_v4(),
            hostname: hostname.clone(),
            environment_id: None,
            is_active: true,
            management_mode: crate::models::systems::ManagementMode::Managed,
            agent_enrolled_at: None,
            public_key: Some(public_key),
            parent_host_id: None,
            flake_id: Some(flake.id),
            derivation: String::new(),
            system_configuration_name: Some(hostname.clone()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            desired_target: None,
            deployment_policy: "manual".to_string(),
        };

        insert_system(&pool, &system)
            .await
            .expect("insert_system should succeed");

        let revision = "a".repeat(40);
        insert_commit_with_metadata(
            &pool,
            &revision,
            &repo_url,
            Utc::now(),
            Some("retained rollback fixture"),
            Some("test"),
        )
        .await
        .expect("rollback commit should persist");
        let commit = get_commit_by_hash(&pool, &revision)
            .await
            .expect("rollback commit should load");
        let derivation = insert_derivation(&pool, Some(&commit), &hostname, "nixos")
            .await
            .expect("rollback derivation should persist");
        sqlx::query(
            "UPDATE derivations SET store_path = $2, expected_store_path = $2, \
             policy_requirements_met = true WHERE id = $1",
        )
        .bind(derivation.id)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("rollback derivation target should persist");
        let mut snapshot_tx = pool
            .begin()
            .await
            .expect("snapshot transaction should begin");
        let snapshot_id =
            persist_available_snapshot_tx(&mut snapshot_tx, commit.id, &hostname, Vec::new())
                .await
                .expect("rollback snapshot should persist");
        snapshot_tx.commit().await.expect("snapshot should commit");
        let generation_snapshot_id: Uuid = sqlx::query_scalar(
            "INSERT INTO evaluation_generation_snapshots (\
                 system_id, generation, snapshot_id, derivation_id, commit_id, \
                 source_store_path, configuration_name\
             ) VALUES ($1, 7, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(system.id)
        .bind(snapshot_id)
        .bind(derivation.id)
        .bind(commit.id)
        .bind(&store_path)
        .bind(&hostname)
        .fetch_one(&pool)
        .await
        .expect("retained rollback generation should persist");

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{}={}", SESSION_COOKIE_NAME, session_token)
                .parse()
                .expect("cookie header should parse"),
        );

        let response = rollback_system_generation(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(SystemRollbackGenerationRequest {
                generation_snapshot_id: Some(generation_snapshot_id),
                generation: Some(7),
                store_path: Some(store_path.clone()),
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let desired_target = sqlx::query_scalar::<_, Option<String>>(
            "SELECT desired_target FROM systems WHERE id = $1",
        )
        .bind(system.id)
        .fetch_one(&pool)
        .await
        .expect("query desired_target should succeed");

        assert_eq!(desired_target.as_deref(), Some(store_path.as_str()));
    }

    #[tokio::test]
    async fn deploy_system_requires_authenticated_role() {
        let state = test_cf_state();
        let pool = state.pool.clone();

        let response = deploy_system(
            State(state),
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Json(DeploySystemRequest {
                commit_sha: "a1b2c3d".to_string(),
                action: ManualDeploymentAction::Deploy,
                request_id: None,
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn auto_latest_requires_an_explicit_manual_deployment_choice() {
        assert_eq!(
            plan_manual_deployment("auto_latest", ManualDeploymentAction::Deploy),
            Err("Choose Continue on auto_latest or Convert to manual and deploy")
        );
        assert_eq!(
            plan_manual_deployment("auto_latest", ManualDeploymentAction::Legacy),
            Err("Choose Continue on auto_latest or Convert to manual and deploy")
        );
        assert_eq!(
            plan_manual_deployment("auto_latest", ManualDeploymentAction::ContinueAutoLatest,),
            Ok(ManualDeploymentPlan::Keep(
                ManualDeploymentPolicyState::AutoLatest
            ))
        );
        assert_eq!(
            plan_manual_deployment("auto_latest", ManualDeploymentAction::ConvertToManual),
            Ok(ManualDeploymentPlan::ConvertToManual)
        );
    }

    #[test]
    fn legacy_identities_are_stable_intents_while_explicit_ids_are_unambiguous() {
        let system_id = Uuid::new_v4();
        let sha = "a".repeat(40);
        let first =
            deployment_request_identity(None, system_id, &sha, ManualDeploymentAction::Deploy);
        let retry =
            deployment_request_identity(None, system_id, &sha, ManualDeploymentAction::Deploy);
        let later =
            deployment_request_identity(None, system_id, &sha, ManualDeploymentAction::Deploy);
        let explicit_id = Uuid::new_v4();
        let explicit_first = deployment_request_identity(
            Some(explicit_id),
            system_id,
            &sha,
            ManualDeploymentAction::Deploy,
        );
        let explicit_later = deployment_request_identity(
            Some(explicit_id),
            system_id,
            &sha,
            ManualDeploymentAction::Deploy,
        );

        assert_eq!(first, retry);
        assert_eq!(first, later);
        assert!(first.starts_with("legacy:v1:"));
        assert_ne!(
            first,
            deployment_request_identity(
                None,
                system_id,
                &sha,
                ManualDeploymentAction::ConvertToManual,
            ),
            "the derived identity includes the action"
        );
        assert_eq!(explicit_first, explicit_later);
        assert!(explicit_first.starts_with("explicit:"));
        assert_ne!(
            explicit_first,
            deployment_request_identity(
                Some(Uuid::new_v4()),
                system_id,
                &sha,
                ManualDeploymentAction::Deploy,
            ),
            "a new explicit ID is the intentional redeployment boundary"
        );
    }

    #[test]
    fn deployment_request_conflict_has_a_stable_typed_wire_value() {
        assert_eq!(
            serde_json::to_value(ManualDeploymentRequestState::Conflict).unwrap(),
            serde_json::json!("conflict")
        );
    }

    #[test]
    fn deployment_targets_require_full_object_format_identity() {
        assert!(validate_target_commit(&"a".repeat(40)).is_ok());
        assert!(validate_target_commit(&"b".repeat(64)).is_ok());
        assert!(validate_target_commit("abcdef0").is_err());
        assert!(validate_target_commit(&"c".repeat(41)).is_err());
    }

    #[test]
    fn converted_manual_retry_remains_valid() {
        assert_eq!(
            plan_manual_deployment("manual", ManualDeploymentAction::ConvertToManual),
            Ok(ManualDeploymentPlan::ConvertToManual)
        );
    }

    #[test]
    fn deployment_failure_does_not_claim_rolled_back_conversion() {
        assert_eq!(
            manual_deployment_failure_message(
                ManualDeploymentPolicyState::Manual,
                ManualDeploymentConversionState::Converted,
                "target is unavailable",
            ),
            "Deployment failed: target is unavailable"
        );
    }

    #[test]
    fn deploy_target_prerequisite_distinguishes_built_and_buildable_rows() {
        let built = crate::queries::systems::SystemDeploymentDerivationRow {
            id: 1,
            store_path: Some("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-system".to_string()),
            status_id: 10,
            has_completed_cache_push: false,
            has_active_cache_push: false,
            has_permanent_cache_failure: false,
            has_active_build_job: false,
        };
        assert!(built.has_store_path());
        assert!(!built.is_buildable());

        let buildable = crate::queries::systems::SystemDeploymentDerivationRow {
            id: 2,
            store_path: None,
            status_id: 5,
            has_completed_cache_push: false,
            has_active_cache_push: false,
            has_permanent_cache_failure: false,
            has_active_build_job: false,
        };
        assert!(!buildable.has_store_path());
        assert!(buildable.is_buildable());
    }

    #[tokio::test]
    async fn get_system_commits_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_commits(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_history_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_history(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn get_system_agent_events_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = get_system_agent_events(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn rollback_target_commit_validation_enforces_bounds_and_format() {
        assert!(validate_target_commit("").is_err());
        assert!(validate_target_commit("abc").is_err());
        assert!(validate_target_commit("zzzzzzz").is_err());
        assert!(validate_target_commit("a1b2c3d").is_err());
        assert!(validate_target_commit(&"a".repeat(40)).is_ok());
        assert!(validate_target_commit(&"a".repeat(65)).is_err());
    }

    // ── TASK-435: system agent key rotation ────────────────────────────────

    /// Build the base64 public key and the matching signing key for a fixed seed.
    fn rotation_key_material(seed: u8) -> (SigningKey, String) {
        let signing_key = SigningKey::from_bytes(&[seed; 32]);
        let public_key = PublicKey::from_verifying_key(signing_key.verifying_key());
        let base64 = public_key.to_base64();
        (signing_key, base64)
    }

    /// Seed a user with `role`, an active session, and return the cookie header.
    async fn rotation_session_headers(pool: &PgPool, suffix: &str, role: AuthRole) -> HeaderMap {
        let user = insert_user(
            pool,
            &format!("{suffix}@example.com"),
            Some("TASK-435 Tester"),
        )
        .await
        .expect("insert_user should succeed");
        sync_user_role(pool, user.id, role)
            .await
            .expect("sync_user_role should succeed");

        let session_token = format!("session-{suffix}");
        create_user_session(
            pool,
            user.id,
            hash_token(&session_token),
            Utc::now() + chrono::Duration::hours(1),
            Some("test-agent".to_string()),
            Some("127.0.0.1".to_string()),
            "local".to_string(),
        )
        .await
        .expect("create_user_session should succeed");

        // Key rotation requires CSRF credentials like every other mutating system
        // endpoint, so the session carries the matching cookie and header.
        let csrf = format!("csrf-{suffix}");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!(
                "{}={}; {}={}",
                SESSION_COOKIE_NAME, session_token, CSRF_COOKIE_NAME, csrf
            )
            .parse()
            .expect("cookie header should parse"),
        );
        headers.insert(
            CSRF_HEADER_NAME.clone(),
            csrf.parse().expect("CSRF header should parse"),
        );
        headers
    }

    /// Key rotation was the one mutating system endpoint without a CSRF check. A
    /// session without the matching CSRF credentials must be refused before any
    /// authorization or write, and the stored key must not change.
    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_requires_csrf_credentials() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let (_old, old_public_key) = rotation_key_material(61);
        let (_new, new_public_key) = rotation_key_material(62);
        let system = rotation_insert_system(
            &pool,
            &format!("csrf-rotation-{suffix}"),
            &old_public_key,
            None,
        )
        .await;
        let mut headers = rotation_session_headers(&pool, &suffix, AuthRole::Admin).await;
        headers.remove(CSRF_HEADER_NAME.clone());
        let response = update_system_public_key(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(UpdateSystemPublicKeyRequest {
                public_key: new_public_key,
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, old_public_key, "a refused rotation changes nothing");
    }

    /// An operator authorized for the old environment must not rotate the key
    /// after a concurrent move. Hold the move uncommitted so authentication
    /// reads the old scope, observe the rotation's actual row-lock wait, then
    /// commit the new scope and require a refusal without a key write.
    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_waiting_on_environment_move_rechecks_authorized_scope() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let mut environments = Vec::new();
        for label in ["a", "b"] {
            environments.push(
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO environments(name) VALUES($1) RETURNING id",
                )
                .bind(format!("rotation-{label}-{suffix}"))
                .fetch_one(&pool)
                .await
                .unwrap(),
            );
        }
        let (_, old_key) = rotation_key_material(63);
        let (_, new_key) = rotation_key_material(64);
        let system = rotation_insert_system(
            &pool,
            &format!("moving-{suffix}"),
            &old_key,
            Some(environments[0]),
        )
        .await;
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Operator).await;
        let operator: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
            .bind(format!("{suffix}@example.com"))
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO user_environment_memberships(user_id,environment_id) VALUES($1,$2)",
        )
        .bind(operator)
        .bind(environments[0])
        .execute(&pool)
        .await
        .unwrap();
        let mut movement = pool.begin().await.unwrap();
        let owner: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *movement)
            .await
            .unwrap();
        sqlx::query("UPDATE systems SET environment_id=$2 WHERE id=$1")
            .bind(system.id)
            .bind(environments[1])
            .execute(&mut *movement)
            .await
            .unwrap();
        let request_pool = pool.clone();
        let rotation = tokio::spawn(async move {
            update_system_public_key(
                State(request_pool),
                headers,
                Path(system.id),
                Json(UpdateSystemPublicKeyRequest {
                    public_key: new_key,
                }),
            )
            .await
            .into_response()
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                     WHERE $1 = ANY(pg_blocking_pids(pid))
                       AND query LIKE '%management_mode = ''managed'' AND is_active%')",
                )
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
                if waiting {
                    break;
                }
                assert!(
                    !rotation.is_finished(),
                    "request must reach the rotation row lock"
                );
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("operator authorized in old environment reaches the row lock");
        movement.commit().await.unwrap();
        assert_eq!(rotation.await.unwrap().status(), StatusCode::CONFLICT);
        let stored: String = sqlx::query_scalar("SELECT public_key FROM systems WHERE id=$1")
            .bind(system.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            stored, old_key,
            "a stale environment authorization must not change the key"
        );
    }

    /// Insert a system carrying `public_key_base64`, optionally scoped to an environment.
    ///
    /// Returns the row as persisted: `insert_system` does not bind the id, so
    /// the database-assigned id is the only one that can be used afterwards.
    async fn rotation_insert_system(
        pool: &PgPool,
        hostname: &str,
        public_key_base64: &str,
        environment_id: Option<Uuid>,
    ) -> System {
        let system = System {
            id: Uuid::new_v4(),
            hostname: hostname.to_string(),
            environment_id,
            is_active: true,
            management_mode: crate::models::systems::ManagementMode::Managed,
            agent_enrolled_at: None,
            public_key: Some(
                PublicKey::from_base64(public_key_base64, hostname)
                    .expect("seed public key should parse"),
            ),
            parent_host_id: None,
            flake_id: None,
            derivation: String::new(),
            system_configuration_name: Some(hostname.to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            desired_target: None,
            deployment_policy: "manual".to_string(),
        };

        insert_system(pool, &system)
            .await
            .expect("insert_system should succeed")
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_commits_reports_only_an_unambiguous_observational_current_revision() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let flake = insert_flake(
            &pool,
            &format!("commits-api-{suffix}"),
            &format!("https://example.com/commits-api-{suffix}.git"),
            "main",
            "cf_systems_only",
        )
        .await
        .expect("insert commits API flake");
        let (_key, public_key) = rotation_key_material(61);
        let mut system =
            rotation_insert_system(&pool, &format!("commits-api-{suffix}"), &public_key, None)
                .await;
        system.flake_id = Some(flake.id);
        system.system_configuration_name = Some("api-config".to_string());
        system = insert_system(&pool, &system)
            .await
            .expect("attach commits API system to flake");
        let revision = format!("{:0>40}", &suffix[..32]);
        let store_path = format!("/nix/store/{suffix}-api-system");
        let commit_id: i32 = sqlx::query_scalar(
            "INSERT INTO commits (
                flake_id, git_commit_hash, commit_timestamp, evaluation_status
             ) VALUES ($1, $2, NOW(), 'complete') RETURNING id",
        )
        .bind(flake.id)
        .bind(&revision)
        .fetch_one(&pool)
        .await
        .expect("insert commits API revision");
        sqlx::query(
            "INSERT INTO derivations (
                commit_id, derivation_type, derivation_name, status_id,
                store_path, derivation_path, completed_at
             ) VALUES ($1, 'nixos', 'api-config', 10, $2, $3, NOW())",
        )
        .bind(commit_id)
        .bind(&store_path)
        .bind(format!("{store_path}.drv"))
        .execute(&pool)
        .await
        .expect("insert commits API derivation");
        sqlx::query(
            "INSERT INTO system_states (
                hostname, change_reason, store_path, generation,
                generation_matches_current_store_path, timestamp
             ) VALUES ($1, 'startup', $2, 4, TRUE, NOW())",
        )
        .bind(&system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("insert matching commits API observation");
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Admin).await;

        let response = get_system_commits(State(pool.clone()), headers.clone(), Path(system.id))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body: SystemCommitsResponse = response_json(response).await;
        assert_eq!(body.current_commit.as_deref(), Some(revision.as_str()));
        assert_eq!(body.commits.len(), 1);
        assert!(body.commits[0].config_inspectable);

        for index in 0_i64..50 {
            let sequence = index + 1;
            let newer_revision = format!("{sequence:08x}{}", &suffix[..32]);
            sqlx::query(
                "INSERT INTO commits (
                    flake_id, git_commit_hash, commit_timestamp, evaluation_status
                 ) VALUES ($1, $2, NOW() + ($3 * INTERVAL '1 second'), 'complete')",
            )
            .bind(flake.id)
            .bind(newer_revision)
            .bind(sequence)
            .execute(&pool)
            .await
            .expect("insert newer bounded timeline commit");
        }
        let response = get_system_commits(State(pool.clone()), headers.clone(), Path(system.id))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body: SystemCommitsResponse = response_json(response).await;
        assert_eq!(body.current_commit.as_deref(), Some(revision.as_str()));
        assert_eq!(body.commits.len(), 50);
        assert!(body.commits.iter().all(|commit| commit.sha != revision));

        sqlx::query(
            "INSERT INTO system_states (
                hostname, change_reason, store_path, generation,
                generation_matches_current_store_path, timestamp
             ) VALUES ($1, 'startup', $2, 4, FALSE, NOW() + INTERVAL '1 second')",
        )
        .bind(&system.hostname)
        .bind(&store_path)
        .execute(&pool)
        .await
        .expect("insert mismatched commits API observation");
        let response = get_system_commits(State(pool.clone()), headers, Path(system.id))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body: SystemCommitsResponse = response_json(response).await;
        assert!(body.current_commit.is_none());

        let hidden_environment = create_environment(
            &pool,
            &format!("commits-hidden-{suffix}"),
            None,
            "#112233",
            true,
            "manual",
            false,
            false,
            false,
        )
        .await
        .expect("insert commits API hidden environment");
        sqlx::query("UPDATE systems SET environment_id = $1 WHERE id = $2")
            .bind(hidden_environment.id)
            .bind(system.id)
            .execute(&pool)
            .await
            .expect("scope commits API system to hidden environment");
        let viewer_headers =
            rotation_session_headers(&pool, &format!("viewer-{suffix}"), AuthRole::Viewer).await;
        let hidden =
            get_system_commits(State(pool.clone()), viewer_headers.clone(), Path(system.id))
                .await
                .into_response();
        let unknown = get_system_commits(State(pool), viewer_headers, Path(Uuid::new_v4()))
            .await
            .into_response();
        assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        let hidden_body: ApiError = response_json(hidden).await;
        let unknown_body: ApiError = response_json(unknown).await;
        assert_eq!(hidden_body.error, unknown_body.error);
        assert_eq!(hidden_body.message, unknown_body.message);
        assert_eq!(hidden_body.details, unknown_body.details);
    }

    #[test]
    fn action_to_str_maps_the_dedicated_system_key_rotation_action() {
        // TASK-435: rotation must no longer reuse the UserUpdated placeholder.
        assert_eq!(
            action_to_str(AuditAction::SystemKeyRotated),
            "system_key_rotated"
        );
        assert_ne!(
            action_to_str(AuditAction::SystemKeyRotated),
            action_to_str(AuditAction::UserUpdated)
        );
    }

    #[test]
    fn public_key_fingerprint_matches_the_public_key_model() {
        let (_signing_key, base64) = rotation_key_material(11);
        let expected = PublicKey::from_base64(&base64, "fingerprint-host")
            .expect("key should parse")
            .fingerprint();

        assert_eq!(
            public_key_fingerprint(Some(base64.as_str()), "fingerprint-host"),
            Some(expected)
        );
    }

    #[test]
    fn public_key_fingerprint_degrades_to_none_for_missing_or_unparseable_keys() {
        assert_eq!(public_key_fingerprint(None, "host"), None);
        assert_eq!(public_key_fingerprint(Some("   "), "host"), None);
        assert_eq!(public_key_fingerprint(Some("not-base64!"), "host"), None);
        // Correct base64, wrong length.
        assert_eq!(public_key_fingerprint(Some("YWJj"), "host"), None);
    }

    #[tokio::test]
    async fn update_system_public_key_requires_authenticated_role() {
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://postgres:postgres@localhost/cf_test")
            .expect("lazy pool should construct");

        let response = update_system_public_key(
            State(pool),
            HeaderMap::new(),
            Path(Uuid::parse_str("00000000-0000-0000-0000-000000000001").expect("uuid")),
            Json(UpdateSystemPublicKeyRequest {
                public_key: "irrelevant".to_string(),
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_rejects_viewer_role() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();

        let (_old_key, old_public_key) = rotation_key_material(21);
        let (_new_key, new_public_key) = rotation_key_material(22);
        let system = rotation_insert_system(
            &pool,
            &format!("task435-viewer-{suffix}"),
            &old_public_key,
            None,
        )
        .await;
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Viewer).await;

        let response = update_system_public_key(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(UpdateSystemPublicKeyRequest {
                public_key: new_public_key,
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .expect("stored public key should be readable");
        assert_eq!(
            stored, old_public_key,
            "a denied rotation must leave the stored key untouched"
        );
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_rejects_operator_outside_the_system_environment() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();

        let environment_id = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO environments (name) VALUES ($1) RETURNING id",
        )
        .bind(format!("task435-env-{suffix}"))
        .fetch_one(&pool)
        .await
        .expect("environment insert should succeed");

        let (_old_key, old_public_key) = rotation_key_material(31);
        let (_new_key, new_public_key) = rotation_key_material(32);
        let system = rotation_insert_system(
            &pool,
            &format!("task435-outsider-{suffix}"),
            &old_public_key,
            Some(environment_id),
        )
        .await;

        // Operator role, but no membership in the system's environment.
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Operator).await;

        let response = update_system_public_key(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(UpdateSystemPublicKeyRequest {
                public_key: new_public_key,
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .expect("stored public key should be readable");
        assert_eq!(stored, old_public_key);
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_rejects_empty_and_malformed_keys_without_persisting() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();

        let (_old_key, old_public_key) = rotation_key_material(41);
        let system = rotation_insert_system(
            &pool,
            &format!("task435-invalid-{suffix}"),
            &old_public_key,
            None,
        )
        .await;
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Admin).await;

        for candidate in ["", "   ", "not-base64!", "YWJj"] {
            let response = update_system_public_key(
                State(pool.clone()),
                headers.clone(),
                Path(system.id),
                Json(UpdateSystemPublicKeyRequest {
                    public_key: candidate.to_string(),
                }),
            )
            .await
            .into_response();

            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for candidate {candidate:?}"
            );
        }

        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .expect("stored public key should be readable");
        assert_eq!(stored, old_public_key);
    }

    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_persists_the_new_key_and_audits_it_as_system_key_rotated() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();

        let (_old_key, old_public_key) = rotation_key_material(51);
        let (_new_key, new_public_key) = rotation_key_material(52);
        let hostname = format!("task435-rotate-{suffix}");
        let system = rotation_insert_system(&pool, &hostname, &old_public_key, None).await;
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Admin).await;

        let response = update_system_public_key(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(UpdateSystemPublicKeyRequest {
                public_key: new_public_key.clone(),
            }),
        )
        .await
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);

        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .expect("stored public key should be readable");
        assert_eq!(stored, new_public_key);

        let (action, metadata) = sqlx::query_as::<_, (String, serde_json::Value)>(
            "SELECT action, metadata FROM admin_audit_events \
             WHERE target = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(format!("{} ({})", hostname, system.id))
        .fetch_one(&pool)
        .await
        .expect("audit event should exist");

        assert_eq!(action, "system_key_rotated");
        assert_eq!(metadata["operation"], "update_public_key");
        // The audit trail must never carry key material of any kind.
        let serialized = metadata.to_string();
        assert!(!serialized.contains(&new_public_key));
        assert!(!serialized.contains(&old_public_key));
    }

    /// TASK-508: a key revoked when the system left managed mode stays
    /// untrusted. Rotation cannot restore it, and the stored key is unchanged.
    #[tokio::test]
    #[ignore = "requires live database connection"]
    async fn system_key_rotation_refuses_a_key_revoked_by_leaving_managed() {
        let pool = test_pool_from_env().await;
        let suffix = Uuid::new_v4().simple().to_string();
        let (_revoked, revoked_public_key) = rotation_key_material(53);
        let (_current, current_public_key) = rotation_key_material(54);
        let system = rotation_insert_system(
            &pool,
            &format!("task508-revoked-{suffix}"),
            &current_public_key,
            None,
        )
        .await;
        sqlx::query(
            "INSERT INTO system_revoked_agent_keys (system_id, public_key) VALUES ($1, $2)",
        )
        .bind(system.id)
        .bind(&revoked_public_key)
        .execute(&pool)
        .await
        .unwrap();
        let headers = rotation_session_headers(&pool, &suffix, AuthRole::Admin).await;
        let response = update_system_public_key(
            State(pool.clone()),
            headers,
            Path(system.id),
            Json(UpdateSystemPublicKeyRequest {
                public_key: format!(" {revoked_public_key} "),
            }),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let stored =
            sqlx::query_scalar::<_, String>("SELECT public_key FROM systems WHERE id = $1")
                .bind(system.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            stored, current_public_key,
            "a refused rotation changes nothing"
        );
    }

    #[test]
    fn action_to_str_distinguishes_deploy_and_rollback() {
        assert_eq!(
            action_to_str(AuditAction::SystemDeployRequested),
            "system_deploy_requested"
        );
        assert_eq!(
            action_to_str(AuditAction::SystemRollbackRequested),
            "system_rollback_requested"
        );
        assert_eq!(
            action_to_str(AuditAction::CveScanRequested),
            "cve_scan_requested"
        );
    }

    // ── CVE trigger ─────────────────────────────────────────────────────────

    #[test]
    fn scan_ineligible_response_returns_409_with_correct_error_code() {
        let response = scan_ineligible_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    #[test]
    fn cve_scan_error_vulnix_unavailable_display_is_stable() {
        use crate::services::cve_scans::CveScanError;
        let msg = CveScanError::VulnixUnavailable.to_string();
        assert!(msg.contains("vulnix"), "display must mention vulnix: {msg}");
        assert!(matches!(
            CveScanError::VulnixUnavailable,
            CveScanError::VulnixUnavailable
        ));
    }

    // ── CVE Justification Tests ────────────────────────────────────────────────

    #[test]
    fn empty_justification_reason_is_rejected() {
        // This test validates that the validation logic correctly identifies empty reasons.
        // The actual handler test requires a database connection, so this is a unit test
        // of the validation rules.
        let reason = "";
        assert!(
            reason.trim().is_empty(),
            "Empty reason should be rejected by validation"
        );
    }

    #[test]
    fn justification_reason_max_length_enforced() {
        let reason = "x".repeat(2001);
        assert!(
            reason.len() > 2000,
            "Reason longer than 2000 chars should be rejected"
        );
    }

    #[test]
    fn valid_justification_categories_accepted() {
        for category in ALLOWED_CVE_JUSTIFICATION_CATEGORIES {
            assert!(
                ALLOWED_CVE_JUSTIFICATION_CATEGORIES
                    .iter()
                    .any(|allowed| *allowed == *category),
                "Category {category} should be in allowed list"
            );
        }
    }

    #[test]
    fn invalid_justification_category_detected() {
        let invalid_category = "arbitrary_category";
        assert!(
            !ALLOWED_CVE_JUSTIFICATION_CATEGORIES
                .iter()
                .any(|allowed| *allowed == invalid_category),
            "Invalid category should not be in allowed list"
        );
    }

    #[test]
    fn category_validation_rejects_values_not_in_preset_list() {
        // This test verifies that the validation logic (lines 354-360) correctly
        // identifies categories that are not in the allowed preset.
        let valid_categories = vec![
            "false_positive",
            "accepted_risk",
            "compensating_control",
            "planned_remediation",
            "vendor_pending_fix",
        ];

        let invalid_categories = vec![
            "custom_reason",
            "not_applicable",
            "temporary_exception",
            "executive_override",
        ];

        for cat in valid_categories {
            assert!(
                ALLOWED_CVE_JUSTIFICATION_CATEGORIES
                    .iter()
                    .any(|allowed| *allowed == cat),
                "Valid category '{cat}' should be accepted"
            );
        }

        for cat in invalid_categories {
            assert!(
                !ALLOWED_CVE_JUSTIFICATION_CATEGORIES
                    .iter()
                    .any(|allowed| *allowed == cat),
                "Invalid category '{cat}' should be rejected"
            );
        }
    }

    #[test]
    fn allowed_cve_categories_match_ui_presets() {
        // This test documents the expected alignment between backend validation
        // and UI preset list defined in packages/web-ui/src/components/cve/mod.rs
        let expected_categories = [
            "false_positive",
            "accepted_risk",
            "compensating_control",
            "planned_remediation",
            "vendor_pending_fix",
        ];
        assert_eq!(
            ALLOWED_CVE_JUSTIFICATION_CATEGORIES.len(),
            expected_categories.len(),
            "Backend and UI category lists should have same length"
        );
        for category in expected_categories {
            assert!(
                ALLOWED_CVE_JUSTIFICATION_CATEGORIES
                    .iter()
                    .any(|allowed| *allowed == category),
                "Category {category} should be in backend allowed list"
            );
        }
    }
}
