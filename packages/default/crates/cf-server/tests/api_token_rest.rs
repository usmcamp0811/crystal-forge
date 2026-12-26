//! REST access with `api` audience tokens (TASK-534.10.1).
//!
//! Each SQLx test owns an isolated database with the production migrations.
//! The tests mount the real handler of every route in
//! `auth::api_token::API_TOKEN_ROUTES` on the same path as `bin/server.rs`,
//! plus the token-management routes, add `auth::api_token::admission` with
//! `route_layer` as the server does, and speak HTTP to them. Fixtures seed
//! scanned hosts with sealed CVE findings and POA&Ms, so authorization
//! refreshes in the POA&M services are exercised with real data.
//!
//! Two routes use stand-in handlers on purpose: `/api/v1/not-listed` (a GET
//! route outside the allow-list) and the `POST` side of `/api/v1/cves/export`.
//! A stand-in answers 200, so a 401 proves that admission stopped the request
//! before any handler ran.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    routing::{get, post},
};
use chrono::Utc;
use crystal_forge::api::models::CreateAccessTokenRequest;
use crystal_forge::auth::api_token::{self, API_TOKEN_ROUTES};
use crystal_forge::auth::authorization::CredentialIdentity;
use crystal_forge::auth::session::{CSRF_COOKIE_NAME, SESSION_COOKIE_NAME, hash_token};
use crystal_forge::handlers::{
    agent_request::CFState,
    api::{access_tokens, cves, poam, systems},
};
use crystal_forge::mcp;
use crystal_forge::models::auth_identity::AuthRole;
use crystal_forge::models::poam::{
    AddCveFindingRequest, CreateCvePoamRequest, CveObservationReference, PoamRisk,
};
use crystal_forge::queries::{
    auth_identity::{create_user_session, insert_user_environment_membership, sync_user_role},
    users::insert_user,
};
use crystal_forge::services::access_tokens::{self as service, AccessTokenSettings};
use crystal_forge::services::poam::{self as poam_service, PoamActor, SystemClock};
use crystal_forge::{
    config::ServerConfig, queue::QueueNotifier, server::jobs::BackgroundJobRegistry,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

const CHALLENGE: &str = "Bearer realm=\"crystal-forge-api\"";
const ALL_API_SCOPES: &[&str] = &["cves:read", "poams:read", "systems:read"];
const CVE: &str = "CVE-2099-0001";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn config() -> ServerConfig {
    ServerConfig {
        mcp_enable: true,
        mcp_public_url: Some("https://forge.example.com/mcp".to_owned()),
        ..ServerConfig::default()
    }
}

fn settings(config: &ServerConfig) -> AccessTokenSettings {
    AccessTokenSettings::from_server_config(config, 86_400)
}

/// Creates a local user with one role, the given memberships and a live
/// browser session; returns the user id and the session cookie value.
async fn user(pool: &PgPool, role: AuthRole, environments: &[Uuid]) -> (Uuid, String) {
    let suffix = Uuid::new_v4().simple().to_string();
    let user = insert_user(
        pool,
        &format!("api-{suffix}@example.invalid"),
        Some("API Test"),
    )
    .await
    .expect("insert test user");
    sync_user_role(pool, user.id, role)
        .await
        .expect("assign test role");
    for environment in environments {
        insert_user_environment_membership(pool, user.id, *environment)
            .await
            .expect("assign environment membership");
    }
    let session = format!("api-session-{suffix}");
    create_user_session(
        pool,
        user.id,
        hash_token(&session),
        Utc::now() + chrono::Duration::hours(1),
        Some("api-token-test".into()),
        Some("127.0.0.1".into()),
        "local".into(),
    )
    .await
    .expect("create test session");
    (user.id, session)
}

async fn environment(pool: &PgPool) -> Uuid {
    let short = Uuid::new_v4().simple().to_string();
    sqlx::query_scalar::<_, Uuid>("INSERT INTO environments (name) VALUES ($1) RETURNING id")
        .bind(format!("api-env-{}", &short[..8]))
        .fetch_one(pool)
        .await
        .expect("insert environment")
}

/// One managed host with a consistent running report for its NixOS
/// derivation, so a sealed scan becomes Current exact CVE authority.
struct Host {
    system_id: Uuid,
    derivation_id: i32,
}

async fn host(pool: &PgPool, environment_id: Option<Uuid>) -> Host {
    let suffix = Uuid::new_v4().simple().to_string();
    let hostname = format!("api-{suffix}");
    let flake: i32 =
        sqlx::query_scalar("INSERT INTO flakes(name,repo_url) VALUES($1,$2) RETURNING id")
            .bind(format!("api-flake-{suffix}"))
            .bind(format!("https://example.invalid/{suffix}.git"))
            .fetch_one(pool)
            .await
            .expect("insert flake");
    let commit: i32 = sqlx::query_scalar(
        "INSERT INTO commits(flake_id,git_commit_hash,commit_timestamp) VALUES($1,$2,now()) RETURNING id",
    )
    .bind(flake)
    .bind(format!("{suffix}{}", &suffix[..8]))
    .fetch_one(pool)
    .await
    .expect("insert commit");
    let system_id: Uuid = sqlx::query_scalar(
        "INSERT INTO systems(hostname,is_active,public_key,derivation,flake_id,system_configuration_name,environment_id) \
         VALUES($1,true,$2,'test-derivation',$3,$1,$4) RETURNING id",
    )
    .bind(&hostname)
    .bind(format!("api-key-{suffix}"))
    .bind(flake)
    .bind(environment_id)
    .fetch_one(pool)
    .await
    .expect("insert system");
    let store_path = format!("/nix/store/{suffix}-api-system");
    let derivation_id: i32 = sqlx::query_scalar(
        "INSERT INTO derivations(commit_id,derivation_type,derivation_name,derivation_path, \
         status_id,completed_at,store_path) VALUES($1,'nixos',$2,$3,10,now(),$4) RETURNING id",
    )
    .bind(commit)
    .bind(&hostname)
    .bind(format!("{store_path}.drv"))
    .bind(&store_path)
    .fetch_one(pool)
    .await
    .expect("insert system derivation");
    sqlx::query(
        "INSERT INTO system_states(hostname,change_reason,store_path,generation, \
         generation_matches_current_store_path) VALUES($1,'startup',$2,1,true)",
    )
    .bind(&hostname)
    .bind(&store_path)
    .execute(pool)
    .await
    .expect("insert running report");
    Host {
        system_id,
        derivation_id,
    }
}

/// Seals one completed schema-1 scan with two findings on the host.
async fn seal_scan(pool: &PgPool, host: &Host) -> Vec<CveObservationReference> {
    let scan_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO cve_scans(id,derivation_id,scanner_name,status) VALUES($1,$2,'api-test','in_progress')",
    )
    .bind(scan_id)
    .bind(host.derivation_id)
    .execute(pool)
    .await
    .expect("insert scan");
    let mut references = Vec::new();
    for (cve_id, package) in [(CVE, "pkg"), ("CVE-2099-0002", "pkg2")] {
        sqlx::query(
            "INSERT INTO cves(id,cvss_v3_score,description) VALUES($1,9.8,'Parser overflow') \
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(cve_id)
        .execute(pool)
        .await
        .expect("insert CVE");
        let path = format!("/nix/store/{}-{package}.drv", Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO cve_scan_vulnerability_observations( \
             scan_id,canonical_cve_id,canonical_package_name,observed_package_name, \
             observed_package_version,observed_derivation_path,is_whitelisted,detection_method) \
             VALUES($1,$2,$3,$3,'1.0',$4,false,'api-test')",
        )
        .bind(scan_id)
        .bind(cve_id)
        .bind(package)
        .bind(&path)
        .execute(pool)
        .await
        .expect("insert observation");
        references.push(CveObservationReference {
            system_id: host.system_id,
            scan_id,
            occurrence_derivation_path: path,
            canonical_cve_id: cve_id.into(),
            canonical_package_name: package.into(),
        });
    }
    sqlx::query(
        "UPDATE cve_scans SET status='completed',completed_at=now(),evidence_schema_version=1 WHERE id=$1",
    )
    .bind(scan_id)
    .execute(pool)
    .await
    .expect("seal scan");
    references
}

/// Two environments, each with one scanned host carrying the same findings,
/// and one unassigned scanned host.
struct Fleet {
    env_a: Uuid,
    env_b: Uuid,
    host_a: Host,
    host_b: Host,
    unassigned: Host,
    observations_a: Vec<CveObservationReference>,
    observations_b: Vec<CveObservationReference>,
}

async fn fleet(pool: &PgPool) -> Fleet {
    let env_a = environment(pool).await;
    let env_b = environment(pool).await;
    let host_a = host(pool, Some(env_a)).await;
    let host_b = host(pool, Some(env_b)).await;
    let unassigned = host(pool, None).await;
    let observations_a = seal_scan(pool, &host_a).await;
    let observations_b = seal_scan(pool, &host_b).await;
    seal_scan(pool, &unassigned).await;
    Fleet {
        env_a,
        env_b,
        host_a,
        host_b,
        unassigned,
        observations_a,
        observations_b,
    }
}

fn browser_admin(user_id: Uuid) -> PoamActor {
    PoamActor {
        credential: CredentialIdentity::BrowserSession,
        user_id,
        identifier: format!("api-admin-{user_id}@example.invalid"),
        is_admin: true,
        can_mutate: true,
        environment_ids: Vec::new(),
        request_origin: None,
    }
}

async fn create_poam(
    pool: &PgPool,
    actor: &PoamActor,
    observation: &CveObservationReference,
) -> (Uuid, i64) {
    let detail = poam_service::create_cve(
        pool,
        actor,
        CreateCvePoamRequest {
            observation: observation.clone(),
            title: "Upgrade vulnerable package".into(),
            plan: "Update the nixpkgs input".into(),
            owner: "API owner".into(),
            assignee: None,
            target_date: None,
            risk: PoamRisk::High,
            default_milestones: false,
            assignment_version_ids: Vec::new(),
        },
        &SystemClock,
    )
    .await
    .expect("create CVE POA&M");
    (detail.poam.id, detail.poam.revision)
}

struct Token {
    id: Uuid,
    owner: Uuid,
    secret: String,
}

async fn issue(
    pool: &PgPool,
    owner: Uuid,
    audience: &str,
    scopes: &[&str],
    environments: &[Uuid],
) -> Token {
    let request = CreateAccessTokenRequest {
        name: Some(format!("rest {}", Uuid::new_v4().simple())),
        audience: Some(audience.to_owned()),
        expires_in_days: Some(30),
        environment_ids: Some(environments.iter().map(Uuid::to_string).collect()),
        scopes: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
        confirm_production_write: None,
    };
    let issued = service::create(pool, owner, &request, &settings(&config()))
        .await
        .expect("issue access token");
    Token {
        id: issued.metadata.id,
        owner,
        secret: issued.secret.expose().to_owned(),
    }
}

/// Fills a route pattern from `API_TOKEN_ROUTES` with fixture values.
/// `poam_id` is a POA&M whose subjects are all in environment A.
fn concrete_path(pattern: &str, fleet: &Fleet, poam_id: Uuid) -> String {
    if pattern == "/api/v1/poams/:id" {
        return format!("/api/v1/poams/{poam_id}");
    }
    let path = pattern
        .replace(":id", &fleet.host_a.system_id.to_string())
        .replace(":cve_id", CVE);
    match pattern {
        "/api/v1/cves/inventory/groups" => format!("{path}?group_by=environment"),
        "/api/v1/cves/inventory/members" => {
            format!("{path}?group_by=environment&group_id={}", fleet.env_a)
        }
        "/api/v1/cves/export" => format!("{path}?format=csv"),
        _ => path,
    }
}

// ---------------------------------------------------------------------------
// HTTP harness
// ---------------------------------------------------------------------------

struct Reply {
    status: u16,
    headers: reqwest::header::HeaderMap,
    text: String,
    body: Value,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

struct Server {
    base: String,
    client: Client,
}

/// Mounts the production handlers of every allow-listed route, the token
/// management routes, the MCP endpoint and two stand-ins, then adds the
/// admission layer exactly as `bin/server.rs` does. `stats` replaces the
/// `/api/v1/cves/stats` handler when a test needs a handler that waits.
fn router(pool: &PgPool, config: ServerConfig, stats: Option<Router<CFState>>) -> Router {
    let state = CFState::new(
        pool.clone(),
        config,
        Arc::new(QueueNotifier::new()),
        BackgroundJobRegistry::new(),
    );
    let mut app = Router::new()
        .route("/api/v1/systems", get(systems::list_systems))
        .route("/api/v1/systems/:id", get(systems::get_system))
        .route("/api/v1/systems/:id/cves", get(systems::get_system_cves))
        .route(
            "/api/v1/systems/:id/cve-inventory",
            get(systems::get_system_cve_inventory),
        )
        .route(
            "/api/v1/systems/:id/cve-inventory-page",
            get(systems::get_system_cve_inventory_page),
        )
        .route("/api/v1/cves", get(cves::list_cves))
        .route("/api/v1/cves/grouped", get(cves::list_cves_grouped))
        .route("/api/v1/cves/packages", get(cves::list_package_names))
        .route(
            "/api/v1/cves/inventory/pairs",
            get(cves::list_inventory_pairs),
        )
        .route(
            "/api/v1/cves/inventory/groups",
            get(cves::list_inventory_groups),
        )
        .route(
            "/api/v1/cves/inventory/members",
            get(cves::list_inventory_members),
        )
        .route(
            "/api/v1/cves/export",
            get(cves::export_cves).post(|| async { StatusCode::OK }),
        )
        .route("/api/v1/cves/:cve_id", get(cves::get_cve_detail))
        .route("/api/v1/cves/:cve_id/systems", get(cves::get_cve_systems))
        .route("/api/v1/poams/:id", get(poam::get))
        .route(
            "/api/v1/user/access-token-policy",
            get(access_tokens::get_policy),
        )
        .route(
            "/api/v1/user/access-tokens",
            get(access_tokens::list_access_tokens).post(access_tokens::create_access_token),
        )
        .route("/api/v1/not-listed", get(|| async { StatusCode::OK }))
        // Stand-ins for register routes outside the allow-list.
        .route("/api/v1/poams", get(|| async { StatusCode::OK }))
        .route("/api/v1/poams/export", get(|| async { StatusCode::OK }))
        .route(
            "/mcp",
            post(mcp::handle).layer(DefaultBodyLimit::max(mcp::MAX_BODY_BYTES)),
        );
    app = match stats {
        Some(stats) => app.merge(stats),
        None => app.route("/api/v1/cves/stats", get(cves::get_fleet_stats)),
    };
    app.route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        api_token::admission,
    ))
    .with_state(state)
}

async fn serve(app: Router) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind REST test server");
    let address = listener.local_addr().expect("read test server address");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve REST test API")
    });
    Server {
        base: format!("http://{address}"),
        client: Client::new(),
    }
}

async fn start(pool: &PgPool) -> Server {
    serve(router(pool, config(), None)).await
}

async fn send(builder: RequestBuilder) -> Reply {
    let response = builder.send().await.expect("send REST request");
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let text = response.text().await.expect("read response body");
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    Reply {
        status,
        headers,
        text,
        body,
    }
}

impl Server {
    async fn bearer(&self, path: &str, token: &str) -> Reply {
        send(
            self.client
                .get(format!("{}{path}", self.base))
                .header("authorization", format!("Bearer {token}")),
        )
        .await
    }

    async fn session(&self, path: &str, session: &str) -> Reply {
        send(
            self.client
                .get(format!("{}{path}", self.base))
                .header("cookie", format!("{SESSION_COOKIE_NAME}={session}")),
        )
        .await
    }
}

fn system_ids(reply: &Reply) -> Vec<String> {
    assert_eq!(reply.status, 200, "{}", reply.text);
    let mut ids: Vec<String> = reply.body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["id"].as_str().expect("system id").to_owned())
        .collect();
    ids.sort();
    ids
}

fn assert_unauthorized(reply: &Reply, secret: &str) {
    assert_eq!(reply.status, 401, "unexpected status: {}", reply.text);
    assert_eq!(reply.header("www-authenticate"), Some(CHALLENGE));
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    assert_eq!(
        reply.body,
        json!({ "error": "unauthorized", "message": "Authentication required" })
    );
    assert!(!reply.text.contains(secret));
}

/// The per-system CVE routes that carry POA&M relationships.
fn system_cve_paths(system_id: Uuid) -> [String; 3] {
    [
        format!("/api/v1/systems/{system_id}/cves"),
        format!("/api/v1/systems/{system_id}/cve-inventory"),
        format!("/api/v1/systems/{system_id}/cve-inventory-page"),
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// AC4: every allow-listed route, with populated data, answers an Operator
/// owner's restricted token exactly as a Viewer session that holds the
/// token's environment.
#[sqlx::test]
async fn every_allow_listed_route_matches_a_viewer_session(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a, fleet.env_b]).await;
    let (_, viewer) = user(&pool, AuthRole::Viewer, &[fleet.env_a]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let (in_scope, _) = create_poam(&pool, &browser_admin(creator), &fleet.observations_a[0]).await;
    let server = start(&pool).await;

    for (pattern, _) in API_TOKEN_ROUTES {
        let path = concrete_path(pattern, &fleet, in_scope);
        let by_token = server.bearer(&path, &token.secret).await;
        let by_session = server.session(&path, &viewer).await;
        assert_eq!(by_token.status, 200, "{path}: {}", by_token.text);
        assert_eq!(by_token.status, by_session.status, "{path}");
        assert_eq!(by_token.text, by_session.text, "{path}");
        assert_eq!(by_token.header("cache-control"), Some("no-store"), "{path}");
        for hidden in [fleet.host_b.system_id, fleet.unassigned.system_id] {
            assert!(
                !by_token.text.contains(&hidden.to_string()),
                "{path} reveals a hidden system"
            );
        }
    }

    let systems = server.bearer("/api/v1/systems", &token.secret).await;
    assert_eq!(system_ids(&systems), [fleet.host_a.system_id.to_string()]);

    // Hidden and absent systems give the same 404 as for the session.
    for system_id in [
        fleet.host_b.system_id,
        fleet.unassigned.system_id,
        Uuid::new_v4(),
    ] {
        for path in std::iter::once(format!("/api/v1/systems/{system_id}"))
            .chain(system_cve_paths(system_id))
        {
            let by_token = server.bearer(&path, &token.secret).await;
            let by_session = server.session(&path, &viewer).await;
            assert_eq!(by_token.status, 404, "{path}: {}", by_token.text);
            assert_eq!(by_token.body, by_session.body, "{path}");
        }
    }

    let last_used: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_access_tokens WHERE id = $1")
            .bind(token.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(last_used.is_some(), "admission records last_used_at");
}

/// Review P0.1 regression: a restricted token never inherits the owner's
/// POA&M authority. Admin- and Operator-owned tokens limited to environment
/// A read the POA&M of a host in A, and get 404 (full or not found) once a
/// linked POA&M also covers environment B, while the owner's own session
/// still reads it.
#[sqlx::test]
async fn restricted_token_never_inherits_the_owner_poam_authority(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (admin, admin_session) = user(&pool, AuthRole::Admin, &[]).await;
    let (operator, operator_session) =
        user(&pool, AuthRole::Operator, &[fleet.env_a, fleet.env_b]).await;
    let tokens = [
        issue(&pool, admin, "api", ALL_API_SCOPES, &[fleet.env_a]).await,
        issue(&pool, operator, "api", ALL_API_SCOPES, &[fleet.env_a]).await,
    ];
    let server = start(&pool).await;

    let (in_scope, _) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    for token in &tokens {
        for path in system_cve_paths(fleet.host_a.system_id) {
            let reply = server.bearer(&path, &token.secret).await;
            assert_eq!(reply.status, 200, "{path}: {}", reply.text);
            assert!(reply.text.contains(&in_scope.to_string()), "{path}");
        }
    }

    // A plan that also covers a host in environment B.
    let (shared, revision) = create_poam(&pool, &creator, &fleet.observations_a[1]).await;
    poam_service::link_cve_finding(
        &pool,
        &creator,
        shared,
        AddCveFindingRequest {
            revision,
            observation: fleet.observations_b[1].clone(),
        },
        &SystemClock,
    )
    .await
    .expect("link hidden subject");

    for (token, session) in tokens.iter().zip([&admin_session, &operator_session]) {
        for path in system_cve_paths(fleet.host_a.system_id) {
            let reply = server.bearer(&path, &token.secret).await;
            assert_eq!(reply.status, 404, "{path}: {}", reply.text);
            assert!(!reply.text.contains(&shared.to_string()), "{path}");
            let owner = server.session(&path, session).await;
            assert_eq!(owner.status, 200, "{path}: {}", owner.text);
            assert!(owner.text.contains(&shared.to_string()), "{path}");
        }
        // The host in environment B and the unassigned host stay hidden.
        for system_id in [fleet.host_b.system_id, fleet.unassigned.system_id] {
            let reply = server
                .bearer(&format!("/api/v1/systems/{system_id}"), &token.secret)
                .await;
            assert_eq!(reply.status, 404, "{}", reply.text);
        }
    }
}

/// Second review P0.1: a granted environment that becomes inactive grants
/// nothing in the POA&M refresh either. The token is granted A and B; a
/// POA&M spans both. Once B is inactive, the plan has a subject outside the
/// effective set, so the read of host A is full or not found.
#[sqlx::test]
async fn deactivated_granted_environment_grants_no_poam_access(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a, fleet.env_b]).await;
    let token = issue(
        &pool,
        owner,
        "api",
        ALL_API_SCOPES,
        &[fleet.env_a, fleet.env_b],
    )
    .await;
    let (shared, revision) = create_poam(&pool, &creator, &fleet.observations_a[1]).await;
    poam_service::link_cve_finding(
        &pool,
        &creator,
        shared,
        AddCveFindingRequest {
            revision,
            observation: fleet.observations_b[1].clone(),
        },
        &SystemClock,
    )
    .await
    .expect("link second environment");
    let server = start(&pool).await;

    for path in system_cve_paths(fleet.host_a.system_id) {
        let reply = server.bearer(&path, &token.secret).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.text);
        assert!(reply.text.contains(&shared.to_string()), "{path}");
    }
    sqlx::query("UPDATE environments SET is_active = false WHERE id = $1")
        .bind(fleet.env_b)
        .execute(&pool)
        .await
        .unwrap();
    for path in system_cve_paths(fleet.host_a.system_id) {
        let reply = server.bearer(&path, &token.secret).await;
        assert_eq!(reply.status, 404, "{path}: {}", reply.text);
        assert!(!reply.text.contains(&shared.to_string()), "{path}");
    }
}

/// Second review P1.3: a retired (historical) subject in another environment
/// also denies the restricted read, although the history page and the
/// visibility filter would otherwise drop the plan.
#[sqlx::test]
async fn historical_subject_outside_the_grant_denies_the_read(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (owner, owner_session) = user(&pool, AuthRole::Operator, &[fleet.env_a, fleet.env_b]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let (plan, revision) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    let linked = poam_service::link_cve_finding(
        &pool,
        &creator,
        plan,
        AddCveFindingRequest {
            revision,
            observation: fleet.observations_b[0].clone(),
        },
        &SystemClock,
    )
    .await
    .expect("link second environment");
    let hidden_finding = linked
        .cve_findings
        .iter()
        .find(|finding| finding.system_id == fleet.host_b.system_id)
        .expect("linked finding in environment B")
        .id;
    poam_service::unlink_cve_finding(
        &pool,
        &creator,
        plan,
        hidden_finding,
        linked.poam.revision,
        &SystemClock,
    )
    .await
    .expect("retire the environment B link");
    let server = start(&pool).await;

    for path in system_cve_paths(fleet.host_a.system_id) {
        let reply = server.bearer(&path, &token.secret).await;
        assert_eq!(reply.status, 404, "{path}: {}", reply.text);
        assert!(!reply.text.contains(&plan.to_string()), "{path}");
        let session = server.session(&path, &owner_session).await;
        assert_eq!(session.status, 200, "{path}: {}", session.text);
    }
}

/// Review P1.1: per-system CVE routes return POA&M data and need poams:read.
#[sqlx::test]
async fn system_cve_routes_require_poams_read(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[fleet.env_a]).await;
    let token = issue(
        &pool,
        owner,
        "api",
        &["cves:read", "systems:read"],
        &[fleet.env_a],
    )
    .await;
    let server = start(&pool).await;

    for path in system_cve_paths(fleet.host_a.system_id) {
        let reply = server.bearer(&path, &token.secret).await;
        assert_eq!(reply.status, 403, "{path}: {}", reply.text);
        assert_eq!(reply.body["error"], "forbidden");
        assert_eq!(reply.header("cache-control"), Some("no-store"));
    }
    let reply = server.bearer("/api/v1/cves", &token.secret).await;
    assert_eq!(reply.status, 200, "{}", reply.text);
}

/// AC9: membership removal and environment deactivation take effect on the
/// next request.
#[sqlx::test]
async fn membership_removal_and_environment_deactivation_fail_closed(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let server = start(&pool).await;
    let detail = format!("/api/v1/systems/{}", fleet.host_a.system_id);

    let assert_hidden = |label: &'static str| {
        let server = &server;
        let token = &token;
        let detail = &detail;
        let host = fleet.host_a.system_id;
        async move {
            let list = server.bearer("/api/v1/systems", &token.secret).await;
            assert!(system_ids(&list).is_empty(), "{label}");
            for path in std::iter::once(detail.clone()).chain(system_cve_paths(host)) {
                let reply = server.bearer(&path, &token.secret).await;
                assert_eq!(reply.status, 404, "{label} {path}: {}", reply.text);
            }
        }
    };

    assert_eq!(server.bearer(&detail, &token.secret).await.status, 200);
    sqlx::query("DELETE FROM user_environment_memberships WHERE user_id = $1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert_hidden("membership removed").await;

    insert_user_environment_membership(&pool, owner, fleet.env_a)
        .await
        .unwrap();
    assert_eq!(server.bearer(&detail, &token.secret).await.status, 200);
    sqlx::query("UPDATE environments SET is_active = false WHERE id = $1")
        .bind(fleet.env_a)
        .execute(&pool)
        .await
        .unwrap();
    assert_hidden("environment deactivated").await;
}

/// AC5, AC6: wrong audience, a session cookie next to the token, an
/// unlisted route, the excluded fleet route and a write method are rejected
/// before any handler runs.
#[sqlx::test]
async fn wrong_audience_cookie_unlisted_route_and_write_are_rejected(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, owner_session) = user(&pool, AuthRole::Operator, &[granted]).await;
    let api = issue(&pool, owner, "api", ALL_API_SCOPES, &[granted]).await;
    let mcp_token = issue(&pool, owner, "mcp", &["cves:read"], &[granted]).await;
    let server = start(&pool).await;

    // An `mcp` token never reads REST data.
    let reply = server.bearer("/api/v1/cves", &mcp_token.secret).await;
    assert_unauthorized(&reply, &mcp_token.secret);

    // An `api` token never calls MCP tools.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    let reply = send(
        server
            .client
            .post(format!("{}/mcp", server.base))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", api.secret))
            .body(ping.to_string()),
    )
    .await;
    assert_eq!(reply.status, 401, "{}", reply.text);
    assert_eq!(reply.body["error"]["code"], -32001, "{}", reply.text);

    // A session cookie next to the token makes the request ambiguous.
    let reply = send(
        server
            .client
            .get(format!("{}/api/v1/cves", server.base))
            .header("authorization", format!("Bearer {}", api.secret))
            .header("cookie", format!("{SESSION_COOKIE_NAME}={owner_session}")),
    )
    .await;
    assert_unauthorized(&reply, &api.secret);

    // A GET route outside the allow-list, token management, and a write on a
    // listed path.
    for path in ["/api/v1/not-listed", "/api/v1/user/access-tokens"] {
        let reply = server.bearer(path, &api.secret).await;
        assert_unauthorized(&reply, &api.secret);
    }
    let reply = send(
        server
            .client
            .post(format!("{}/api/v1/cves/export", server.base))
            .header("authorization", format!("Bearer {}", api.secret))
            .header("content-type", "application/json")
            .body("{}"),
    )
    .await;
    assert_unauthorized(&reply, &api.secret);

    // A malformed or unknown token gets the same response.
    for presented in [
        "cfat_v1_nope",
        "cfat_v1_00000000000000000000000000000000_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    ] {
        let reply = server.bearer("/api/v1/cves", presented).await;
        assert_unauthorized(&reply, presented);
    }

    // Requests without a token are unchanged: the session still works.
    let reply = server.session("/api/v1/not-listed", &owner_session).await;
    assert_eq!(reply.status, 200, "{}", reply.text);
    let reply = server.session("/api/v1/cves", &owner_session).await;
    assert_eq!(reply.status, 200, "{}", reply.text);
}

/// AC7: a listed route without the token's scope is forbidden.
#[sqlx::test]
async fn listed_route_without_scope_is_forbidden(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let token = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    let server = start(&pool).await;

    let reply = server.bearer("/api/v1/systems", &token.secret).await;
    assert_eq!(reply.status, 403, "{}", reply.text);
    assert_eq!(reply.body["error"], "forbidden");
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    let reply = server.bearer("/api/v1/cves", &token.secret).await;
    assert_eq!(reply.status, 200, "{}", reply.text);
}

/// AC9: revocation, expiry, owner deactivation and the kill switch fail
/// closed on the next request.
#[sqlx::test]
async fn revoked_expired_deactivated_and_disabled_fail_closed(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let revoked = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    let expired = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    let kept = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    let server = start(&pool).await;

    assert_eq!(
        server.bearer("/api/v1/cves", &revoked.secret).await.status,
        200
    );
    service::revoke(&pool, revoked.owner, revoked.id)
        .await
        .expect("revoke token");
    let reply = server.bearer("/api/v1/cves", &revoked.secret).await;
    assert_unauthorized(&reply, &revoked.secret);

    sqlx::query(
        "UPDATE api_access_tokens
         SET created_at = now() - interval '2 days', expires_at = now() - interval '1 second'
         WHERE id = $1",
    )
    .bind(expired.id)
    .execute(&pool)
    .await
    .unwrap();
    let reply = server.bearer("/api/v1/cves", &expired.secret).await;
    assert_unauthorized(&reply, &expired.secret);

    let disabled = serve(router(
        &pool,
        ServerConfig {
            access_tokens_enable: false,
            ..config()
        },
        None,
    ))
    .await;
    let reply = disabled.bearer("/api/v1/cves", &kept.secret).await;
    assert_unauthorized(&reply, &kept.secret);

    sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let reply = server.bearer("/api/v1/cves", &kept.secret).await;
    assert_unauthorized(&reply, &kept.secret);
}

/// AC11: a fifth concurrent request of one token gets 429.
#[sqlx::test]
async fn fifth_concurrent_request_is_rate_limited(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let token = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;

    // A stand-in handler on a listed path holds each request until released.
    let entered = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let stats = {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        Router::new().route(
            "/api/v1/cves/stats",
            get(move || {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                async move {
                    let released = release.notified();
                    entered.fetch_add(1, Ordering::SeqCst);
                    released.await;
                    StatusCode::OK
                }
            }),
        )
    };
    let server = Arc::new(serve(router(&pool, config(), Some(stats))).await);

    let mut held = Vec::new();
    for _ in 0..4 {
        let server = Arc::clone(&server);
        let secret = token.secret.clone();
        held.push(tokio::spawn(async move {
            server.bearer("/api/v1/cves/stats", &secret).await.status
        }));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while entered.load(Ordering::SeqCst) < 4 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "four requests did not reach the handler"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let reply = server.bearer("/api/v1/cves/stats", &token.secret).await;
    assert_eq!(reply.status, 429, "{}", reply.text);
    assert_eq!(reply.body["error"], "rate_limited");
    assert!(
        mcp::concurrency_entry_exists(token.id),
        "held requests keep the entry"
    );

    release.notify_waiters();
    for request in held {
        assert_eq!(request.await.unwrap(), 200);
    }
    assert_eq!(
        server.bearer("/api/v1/cves", &token.secret).await.status,
        200
    );
    assert!(
        !mcp::concurrency_entry_exists(token.id),
        "the entry is removed after the last request"
    );
}

/// Second review P1.1: rejected credentials leave no per-token concurrency
/// state, so unauthenticated requests cannot grow it. Well-formed tokens with
/// unknown ids, a revoked token and an `mcp` token are rejected without an
/// entry, and an admitted token's entry is removed when its request ends, so
/// expired, rotated and revoked tokens cannot accumulate state.
#[sqlx::test]
async fn rejected_credentials_leave_no_concurrency_state(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let revoked = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    service::revoke(&pool, owner, revoked.id)
        .await
        .expect("revoke token");
    let wrong_audience = issue(&pool, owner, "mcp", &["cves:read"], &[granted]).await;
    let admitted = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
    let server = start(&pool).await;

    let mut rejected = Vec::new();
    for _ in 0..50 {
        let id = Uuid::new_v4();
        let presented = format!("cfat_v1_{}_{}", id.simple(), "A".repeat(43));
        assert_unauthorized(&server.bearer("/api/v1/cves", &presented).await, &presented);
        rejected.push(id);
    }
    for token in [&revoked, &wrong_audience] {
        assert_unauthorized(
            &server.bearer("/api/v1/cves", &token.secret).await,
            &token.secret,
        );
        rejected.push(token.id);
    }
    for id in rejected {
        assert!(
            !mcp::concurrency_entry_exists(id),
            "a rejected credential created concurrency state"
        );
    }

    assert_eq!(
        server.bearer("/api/v1/cves", &admitted.secret).await.status,
        200
    );
    assert!(
        !mcp::concurrency_entry_exists(admitted.id),
        "a completed request removes its token's concurrency state"
    );
}

/// AC2: issuing over HTTP needs the browser session and the CSRF pair; the
/// issued token then reads REST data.
#[sqlx::test]
async fn http_issuance_requires_session_and_csrf(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (owner, session) = user(&pool, AuthRole::Viewer, &[fleet.env_a]).await;
    let server = start(&pool).await;
    let body = json!({
        "name": "dashboard",
        "audience": "api",
        "expires_in_days": 30,
        "environment_ids": [fleet.env_a],
        "scopes": ["cves:read", "systems:read"],
    })
    .to_string();
    let post = |csrf: Option<&str>| {
        let mut cookie = format!("{SESSION_COOKIE_NAME}={session}");
        let mut builder = server
            .client
            .post(format!("{}/api/v1/user/access-tokens", server.base))
            .header("content-type", "application/json")
            .body(body.clone());
        if let Some(csrf) = csrf {
            cookie.push_str(&format!("; {CSRF_COOKIE_NAME}={csrf}"));
            builder = builder.header("x-csrf-token", csrf);
        }
        builder.header("cookie", cookie)
    };

    let rejected = send(post(None)).await;
    assert_eq!(rejected.status, 403, "{}", rejected.text);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM api_access_tokens WHERE user_id=$1")
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "a rejected request creates nothing");

    let created = send(post(Some("csrf-value"))).await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(created.body["audience"], "api", "{}", created.text);
    let secret = created.body["token"].as_str().expect("one-time secret");
    let systems = server.bearer("/api/v1/systems", secret).await;
    assert_eq!(system_ids(&systems), [fleet.host_a.system_id.to_string()]);
}

/// AC2, AC3: issue rules per audience; rotation keeps the audience and the
/// audit events record it.
#[sqlx::test]
async fn audience_rules_hold_through_issue_and_rotation(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Operator, &[granted]).await;
    let config = config();

    let mut request = CreateAccessTokenRequest {
        name: Some("rest rules".to_owned()),
        audience: Some("api".to_owned()),
        expires_in_days: Some(30),
        environment_ids: Some(vec![granted.to_string()]),
        scopes: Some(vec!["scans:request".to_owned()]),
        confirm_production_write: None,
    };
    let rejected = service::create(&pool, owner, &request, &settings(&config)).await;
    assert!(
        matches!(rejected, Err(service::AccessTokenError::Validation(ref fields)) if fields.contains_key("scopes")),
        "{rejected:?}"
    );
    request.audience = Some("mcp".to_owned());
    request.scopes = Some(vec!["systems:read".to_owned()]);
    let rejected = service::create(&pool, owner, &request, &settings(&config)).await;
    assert!(
        matches!(rejected, Err(service::AccessTokenError::Validation(ref fields)) if fields.contains_key("scopes")),
        "{rejected:?}"
    );

    let token = issue(&pool, owner, "api", &["systems:read"], &[granted]).await;
    let rotated = service::rotate(&pool, owner, token.id, &settings(&config))
        .await
        .expect("rotate api token");
    assert_eq!(rotated.metadata.audience, "api");
    assert_eq!(rotated.metadata.scopes, ["systems:read"]);

    let audiences: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT action, metadata->>'audience' FROM admin_audit_events
         WHERE action IN ('access_token_created', 'access_token_rotated')
           AND target IN ($1, $2)
         ORDER BY created_at",
    )
    .bind(token.id.simple().to_string())
    .bind(rotated.metadata.id.simple().to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        audiences,
        [
            ("access_token_created".to_owned(), Some("api".to_owned())),
            ("access_token_rotated".to_owned(), Some("api".to_owned())),
        ]
    );
}

/// TASK-534.10.2: GET /poams/:id reads through the restricted detail. Admin-
/// and Operator-owned tokens limited to environment A read a plan whose
/// subjects are all in A, and get the hidden-plan 404 for a plan in B, a plan
/// spanning A and B, and a plan with a retired subject in B, while the
/// owners' sessions read every plan they can see. Without poams:read the
/// route is forbidden; the register list and export stay outside the
/// allow-list.
#[sqlx::test]
async fn poam_detail_is_full_or_not_found_for_restricted_tokens(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (admin, admin_session) = user(&pool, AuthRole::Admin, &[]).await;
    let (operator, operator_session) =
        user(&pool, AuthRole::Operator, &[fleet.env_a, fleet.env_b]).await;
    let tokens = [
        issue(&pool, admin, "api", ALL_API_SCOPES, &[fleet.env_a]).await,
        issue(&pool, operator, "api", ALL_API_SCOPES, &[fleet.env_a]).await,
    ];

    let (in_scope, _) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    let (hidden, _) = create_poam(&pool, &creator, &fleet.observations_b[0]).await;
    let (shared, revision) = create_poam(&pool, &creator, &fleet.observations_a[1]).await;
    poam_service::link_cve_finding(
        &pool,
        &creator,
        shared,
        AddCveFindingRequest {
            revision,
            observation: fleet.observations_b[1].clone(),
        },
        &SystemClock,
    )
    .await
    .expect("link second environment");
    let server = start(&pool).await;

    for (token, session) in tokens.iter().zip([&admin_session, &operator_session]) {
        let path = format!("/api/v1/poams/{in_scope}");
        let reply = server.bearer(&path, &token.secret).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.text);
        // `PoamDetail` flattens its summary, so the id is top-level.
        assert_eq!(reply.body["id"], json!(in_scope));
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        for poam_id in [hidden, shared, Uuid::new_v4()] {
            let path = format!("/api/v1/poams/{poam_id}");
            let reply = server.bearer(&path, &token.secret).await;
            assert_eq!(reply.status, 404, "{path}: {}", reply.text);
            assert!(!reply.text.contains(&poam_id.to_string()), "{path}");
        }
        for poam_id in [hidden, shared] {
            let owner = server
                .session(&format!("/api/v1/poams/{poam_id}"), session)
                .await;
            assert_eq!(owner.status, 200, "owner session: {}", owner.text);
        }
    }

    // A recorded (retired) subject in B also hides the plan from the token.
    // Fresh hosts keep these findings unmanaged by the plans above.
    let host_a2 = host(&pool, Some(fleet.env_a)).await;
    let host_b2 = host(&pool, Some(fleet.env_b)).await;
    let observations_a2 = seal_scan(&pool, &host_a2).await;
    let observations_b2 = seal_scan(&pool, &host_b2).await;
    let (historical, revision) = create_poam(&pool, &creator, &observations_a2[0]).await;
    let linked = poam_service::link_cve_finding(
        &pool,
        &creator,
        historical,
        AddCveFindingRequest {
            revision,
            observation: observations_b2[0].clone(),
        },
        &SystemClock,
    )
    .await
    .expect("link second environment");
    let finding = linked
        .cve_findings
        .iter()
        .find(|finding| finding.system_id == host_b2.system_id)
        .expect("linked finding in environment B")
        .id;
    poam_service::unlink_cve_finding(
        &pool,
        &creator,
        historical,
        finding,
        linked.poam.revision,
        &SystemClock,
    )
    .await
    .expect("retire the environment B link");
    for token in &tokens {
        let reply = server
            .bearer(&format!("/api/v1/poams/{historical}"), &token.secret)
            .await;
        assert_eq!(reply.status, 404, "{}", reply.text);
    }

    // Missing scope and routes outside the allow-list.
    let no_poams = issue(
        &pool,
        operator,
        "api",
        &["cves:read", "systems:read"],
        &[fleet.env_a],
    )
    .await;
    let reply = server
        .bearer(&format!("/api/v1/poams/{in_scope}"), &no_poams.secret)
        .await;
    assert_eq!(reply.status, 403, "{}", reply.text);
    for path in ["/api/v1/poams", "/api/v1/poams/export?format=csv"] {
        let reply = server.bearer(path, &tokens[1].secret).await;
        assert_unauthorized(&reply, &tokens[1].secret);
    }
}

// ---------------------------------------------------------------------------
// Restricted POA&M detail under concurrent scope changes (TASK-534.10.2 P0)
// ---------------------------------------------------------------------------
//
// `restricted_detail` locks grant environments, every subject system, the
// owner state and then the POA&M row `FOR SHARE` before it decides and loads.
// Each test fixes the interleaving with a holder transaction on the POA&M row
// and waits on the exact lock statement, so the outcome does not depend on
// timing.

/// Bounds each race so that a locking defect fails the test instead of
/// hanging it.
const RACE_TIMEOUT: Duration = Duration::from_secs(30);
/// The read's POA&M row lock; `pg_stat_activity.query` shows it while it waits.
const READ_POAM_LOCK_SQL: &str = "SELECT id FROM poams WHERE id=$1 FOR SHARE";
/// The subject system lock that reads and writes share.
const SYSTEM_LOCK_SQL: &str = "SELECT id FROM systems WHERE id=ANY($1) ORDER BY id FOR SHARE";
/// The POA&M row lock of every finding-link writer (`lock_mutable_poam`).
const WRITE_POAM_LOCK_SQL: &str = "SELECT revision,status FROM poams WHERE id=$1 FOR UPDATE";

/// Polls for up to five seconds for a backend that waits for a lock while it
/// runs `statement`.
async fn lock_waiter_seen(pool: &PgPool, statement: &str) -> bool {
    for _ in 0..200 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
             WHERE datname=current_database() AND wait_event_type='Lock' AND query=$1)",
        )
        .bind(statement)
        .fetch_one(pool)
        .await
        .expect("pg_stat_activity");
        if waiting {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// Runs `statement` with a 300 ms lock timeout in a transaction that always
/// rolls back, and reports whether a lock blocked it (SQLSTATE 55P03).
async fn blocked_by_lock(pool: &PgPool, statement: &str) -> bool {
    let mut tx = pool.begin().await.expect("begin probe");
    sqlx::query("SET LOCAL lock_timeout = '300ms'")
        .execute(&mut *tx)
        .await
        .expect("set lock_timeout");
    let result = sqlx::query(statement).execute(&mut *tx).await;
    tx.rollback().await.expect("roll back probe");
    match result {
        Ok(_) => false,
        Err(error) => {
            let code = error
                .as_database_error()
                .and_then(|database| database.code())
                .map(|code| code.into_owned());
            assert_eq!(
                code.as_deref(),
                Some("55P03"),
                "unexpected probe error: {error}"
            );
            true
        }
    }
}

/// Takes the POA&M row `FOR UPDATE`, as a writer does at its last lock.
async fn hold_poam(pool: &PgPool, poam_id: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut holder = pool.begin().await.expect("begin holder");
    sqlx::query("SELECT id FROM poams WHERE id=$1 FOR UPDATE")
        .bind(poam_id)
        .execute(&mut *holder)
        .await
        .expect("hold POA&M row");
    holder
}

/// While a read waits after its authorization locks, a system move and an
/// environment deactivation cannot commit; the read then returns the full
/// plan as it was, and the move proceeds only afterwards.
#[sqlx::test]
async fn poam_detail_read_blocks_scope_changes_until_it_commits(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let (poam_id, _) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    let server = start(&pool).await;
    let move_system = format!(
        "UPDATE systems SET environment_id='{}' WHERE id='{}'",
        fleet.env_b, fleet.host_a.system_id
    );
    let deactivate = format!(
        "UPDATE environments SET is_active=false WHERE id='{}'",
        fleet.env_a
    );

    let holder = hold_poam(&pool, poam_id).await;
    let path = format!("/api/v1/poams/{poam_id}");
    let probe = async {
        let waited = lock_waiter_seen(&pool, READ_POAM_LOCK_SQL).await;
        let move_blocked = blocked_by_lock(&pool, &move_system).await;
        let deactivation_blocked = blocked_by_lock(&pool, &deactivate).await;
        holder.rollback().await.expect("release holder");
        (waited, move_blocked, deactivation_blocked)
    };
    let (reply, (waited, move_blocked, deactivation_blocked)) = tokio::time::timeout(
        RACE_TIMEOUT,
        futures::future::join(server.bearer(&path, &token.secret), probe),
    )
    .await
    .expect("race finishes");

    assert!(waited, "the read must wait for the POA&M row lock");
    assert!(move_blocked, "a subject system move must wait for the read");
    assert!(
        deactivation_blocked,
        "a grant environment deactivation must wait for the read"
    );
    assert_eq!(reply.status, 200, "{}", reply.text);
    assert_eq!(reply.body["id"], json!(poam_id));
    // The read has committed, so the move no longer waits.
    assert!(!blocked_by_lock(&pool, &move_system).await);
}

/// A subject system move that commits while the read waits for that system's
/// lock is observed: the plan is then outside the grant and reads as 404.
#[sqlx::test]
async fn poam_detail_observes_a_system_move_committed_during_the_lock_wait(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let (poam_id, _) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    let server = start(&pool).await;

    let mut move_system = pool.begin().await.expect("begin move");
    sqlx::query("UPDATE systems SET environment_id=$2 WHERE id=$1")
        .bind(fleet.host_a.system_id)
        .bind(fleet.env_b)
        .execute(&mut *move_system)
        .await
        .expect("move system to B");
    let path = format!("/api/v1/poams/{poam_id}");
    let release = async {
        let waited = lock_waiter_seen(&pool, SYSTEM_LOCK_SQL).await;
        move_system.commit().await.expect("commit move");
        waited
    };
    let (reply, waited) = tokio::time::timeout(
        RACE_TIMEOUT,
        futures::future::join(server.bearer(&path, &token.secret), release),
    )
    .await
    .expect("race finishes");

    assert!(waited, "the read must wait for the subject system lock");
    assert_eq!(reply.status, 404, "{}", reply.text);
    assert!(!reply.text.contains(&poam_id.to_string()));
}

/// An out-of-scope finding link that commits before the read takes the
/// POA&M row is observed (404). One queued behind the read's share lock
/// commits only after the read, which returns the plan without it.
#[sqlx::test]
async fn poam_detail_and_a_concurrent_out_of_scope_link_never_mix(pool: PgPool) {
    let fleet = fleet(&pool).await;
    let (creator, _) = user(&pool, AuthRole::Admin, &[]).await;
    let creator = browser_admin(creator);
    let (owner, _) = user(&pool, AuthRole::Operator, &[fleet.env_a]).await;
    let token = issue(&pool, owner, "api", ALL_API_SCOPES, &[fleet.env_a]).await;
    let server = start(&pool).await;
    let link = |poam_id, revision, observation: &CveObservationReference| {
        poam_service::link_cve_finding(
            &pool,
            &creator,
            poam_id,
            AddCveFindingRequest {
                revision,
                observation: observation.clone(),
            },
            &SystemClock,
        )
    };

    // Link first: the writer queues on the row before the read does, so it
    // commits the environment B subject before the read decides.
    let (first, revision) = create_poam(&pool, &creator, &fleet.observations_a[0]).await;
    let holder = hold_poam(&pool, first).await;
    let path = format!("/api/v1/poams/{first}");
    let read_after_link = async {
        assert!(lock_waiter_seen(&pool, WRITE_POAM_LOCK_SQL).await);
        server.bearer(&path, &token.secret).await
    };
    let release = async {
        assert!(lock_waiter_seen(&pool, READ_POAM_LOCK_SQL).await);
        holder.rollback().await.expect("release holder");
    };
    let (linked, reply, ()) = tokio::time::timeout(
        RACE_TIMEOUT,
        futures::future::join3(
            link(first, revision, &fleet.observations_b[0]),
            read_after_link,
            release,
        ),
    )
    .await
    .expect("race finishes");
    linked.expect("link environment B");
    assert_eq!(reply.status, 404, "link committed first: {}", reply.text);

    // Read first: the writer queues behind the read's share lock, so the read
    // returns the plan with only its environment A subject.
    let (second, revision) = create_poam(&pool, &creator, &fleet.observations_a[1]).await;
    let holder = hold_poam(&pool, second).await;
    let path = format!("/api/v1/poams/{second}");
    let link_after_read = async {
        assert!(lock_waiter_seen(&pool, READ_POAM_LOCK_SQL).await);
        link(second, revision, &fleet.observations_b[1]).await
    };
    let release = async {
        assert!(lock_waiter_seen(&pool, WRITE_POAM_LOCK_SQL).await);
        holder.rollback().await.expect("release holder");
    };
    let (reply, linked, ()) = tokio::time::timeout(
        RACE_TIMEOUT,
        futures::future::join3(
            server.bearer(&path, &token.secret),
            link_after_read,
            release,
        ),
    )
    .await
    .expect("race finishes");
    assert_eq!(reply.status, 200, "read committed first: {}", reply.text);
    let systems: Vec<&Value> = reply.body["cve_findings"]
        .as_array()
        .expect("cve_findings")
        .iter()
        .map(|finding| &finding["system_id"])
        .collect();
    assert_eq!(systems, [&json!(fleet.host_a.system_id)]);
    linked.expect("link environment B after the read");
    // The plan now spans both environments and is hidden from the token.
    assert_eq!(server.bearer(&path, &token.secret).await.status, 404);
}
