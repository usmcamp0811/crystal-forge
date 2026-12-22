//! REST access with `api` audience tokens (TASK-534.10.1).
//!
//! Each SQLx test owns an isolated database with the production migrations.
//! The tests mount the real handlers on the same paths as `bin/server.rs`,
//! add `auth::api_token::admission` with `route_layer` as the server does,
//! and speak HTTP to them. Tokens are issued through the access-token service.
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
use crystal_forge::auth::api_token;
use crystal_forge::auth::session::{SESSION_COOKIE_NAME, hash_token};
use crystal_forge::handlers::{
    agent_request::CFState,
    api::{cves, poam, systems},
};
use crystal_forge::mcp;
use crystal_forge::models::auth_identity::AuthRole;
use crystal_forge::queries::{
    auth_identity::{create_user_session, insert_user_environment_membership, sync_user_role},
    users::insert_user,
};
use crystal_forge::services::access_tokens::{self as service, AccessTokenSettings};
use crystal_forge::{
    config::ServerConfig, queue::QueueNotifier, server::jobs::BackgroundJobRegistry,
};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

const CHALLENGE: &str = "Bearer realm=\"crystal-forge-api\"";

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

/// Inserts an active system in `environment_id` (`None`: unassigned).
async fn system(pool: &PgPool, environment_id: Option<Uuid>) -> Uuid {
    let suffix = Uuid::new_v4().simple().to_string();
    sqlx::query_scalar(
        "INSERT INTO systems(hostname,is_active,public_key,derivation,system_configuration_name,environment_id) \
         VALUES($1,true,$2,'test-derivation',$1,$3) RETURNING id",
    )
    .bind(format!("api-{suffix}"))
    .bind(format!("api-key-{suffix}"))
    .bind(environment_id)
    .fetch_one(pool)
    .await
    .expect("insert system")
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

/// Mounts the production handlers of the allow-listed routes used here, the
/// MCP endpoint and two stand-ins, then adds the admission layer exactly as
/// `bin/server.rs` does. `stats` replaces the `/api/v1/cves/stats` handler
/// when a test needs a handler that waits.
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
        .route("/api/v1/cves", get(cves::list_cves))
        .route(
            "/api/v1/cves/export",
            get(cves::export_cves).post(|| async { StatusCode::OK }),
        )
        .route("/api/v1/cves/:cve_id/fleet", get(poam::fleet_cve_detail))
        .route("/api/v1/not-listed", get(|| async { StatusCode::OK }))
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// AC4: a token reads the allow-listed routes like a Viewer session that
/// holds exactly the token's effective environments.
#[sqlx::test]
async fn api_token_reads_like_a_viewer_session_with_the_same_environments(pool: PgPool) {
    let granted = environment(&pool).await;
    let other = environment(&pool).await;
    let visible = system(&pool, Some(granted)).await;
    let hidden = system(&pool, Some(other)).await;
    let (owner, _) = user(&pool, AuthRole::Operator, &[granted, other]).await;
    let (_, viewer) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let token = issue(
        &pool,
        owner,
        "api",
        &["cves:read", "systems:read"],
        &[granted],
    )
    .await;
    let server = start(&pool).await;

    let by_token = server.bearer("/api/v1/systems", &token.secret).await;
    let by_session = server.session("/api/v1/systems", &viewer).await;
    assert_eq!(system_ids(&by_token), [visible.to_string()]);
    assert_eq!(system_ids(&by_token), system_ids(&by_session));
    assert_eq!(by_token.header("cache-control"), Some("no-store"));

    let detail = server
        .bearer(&format!("/api/v1/systems/{visible}"), &token.secret)
        .await;
    assert_eq!(detail.status, 200, "{}", detail.text);
    assert_eq!(detail.body["id"], visible.to_string());

    // Hidden and absent systems give the same 404 as for the session.
    for path in [
        format!("/api/v1/systems/{hidden}"),
        format!("/api/v1/systems/{}", Uuid::new_v4()),
        format!("/api/v1/systems/{hidden}/cves"),
    ] {
        let token_reply = server.bearer(&path, &token.secret).await;
        let session_reply = server.session(&path, &viewer).await;
        assert_eq!(token_reply.status, 404, "{path}: {}", token_reply.text);
        assert_eq!(token_reply.status, session_reply.status, "{path}");
        assert_eq!(token_reply.body, session_reply.body, "{path}");
    }

    for path in ["/api/v1/cves", "/api/v1/cves/stats"] {
        let token_reply = server.bearer(path, &token.secret).await;
        let session_reply = server.session(path, &viewer).await;
        assert_eq!(token_reply.status, 200, "{path}: {}", token_reply.text);
        assert_eq!(token_reply.body, session_reply.body, "{path}");
    }

    let export = server
        .bearer("/api/v1/cves/export?format=csv", &token.secret)
        .await;
    assert_eq!(export.status, 200, "{}", export.text);
    assert!(
        export
            .header("content-type")
            .is_some_and(|value| value.starts_with("text/csv")),
        "{:?}",
        export.header("content-type")
    );

    let last_used: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_access_tokens WHERE id = $1")
            .bind(token.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(last_used.is_some(), "admission records last_used_at");
}

/// AC8: an Admin owner's token is limited to its grant and never sees
/// unassigned systems or Admin-only data.
#[sqlx::test]
async fn admin_owned_token_never_acts_as_admin(pool: PgPool) {
    let granted = environment(&pool).await;
    let other = environment(&pool).await;
    let visible = system(&pool, Some(granted)).await;
    let _hidden = system(&pool, Some(other)).await;
    let unassigned = system(&pool, None).await;
    let (admin, admin_session) = user(&pool, AuthRole::Admin, &[]).await;
    let token = issue(&pool, admin, "api", &["systems:read"], &[granted]).await;
    let server = start(&pool).await;

    let by_token = server.bearer("/api/v1/systems", &token.secret).await;
    assert_eq!(system_ids(&by_token), [visible.to_string()]);
    let by_session = server.session("/api/v1/systems", &admin_session).await;
    assert_eq!(by_session.status, 200, "{}", by_session.text);
    assert!(system_ids(&by_session).contains(&unassigned.to_string()));

    let reply = server
        .bearer(&format!("/api/v1/systems/{unassigned}"), &token.secret)
        .await;
    assert_eq!(reply.status, 404, "{}", reply.text);
}

/// AC5, AC6: wrong audience, a session cookie next to the token, an
/// unlisted route and a write method are rejected before any handler runs.
#[sqlx::test]
async fn wrong_audience_cookie_unlisted_route_and_write_are_rejected(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, owner_session) = user(&pool, AuthRole::Operator, &[granted]).await;
    let api = issue(
        &pool,
        owner,
        "api",
        &["cves:read", "systems:read"],
        &[granted],
    )
    .await;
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

    // A GET route outside the allow-list and a write on a listed path.
    let reply = server.bearer("/api/v1/not-listed", &api.secret).await;
    assert_unauthorized(&reply, &api.secret);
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
    for presented in ["cfat_v1_nope", "cfat_v1_00000000000000000000000000000000_x"] {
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

/// AC9: revocation, owner deactivation and the kill switch fail closed on
/// the next request.
#[sqlx::test]
async fn revoked_deactivated_and_disabled_fail_closed(pool: PgPool) {
    let granted = environment(&pool).await;
    let (owner, _) = user(&pool, AuthRole::Viewer, &[granted]).await;
    let revoked = issue(&pool, owner, "api", &["cves:read"], &[granted]).await;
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

    release.notify_waiters();
    for request in held {
        assert_eq!(request.await.unwrap(), 200);
    }
    assert_eq!(
        server.bearer("/api/v1/cves", &token.secret).await.status,
        200
    );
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
