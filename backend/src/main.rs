//! Baaton API.
//!
//! `clippy::string_slice` is denied crate-wide: `&s[..n]` panics when `n` lands
//! inside a multibyte UTF-8 scalar, and effectively every string here can carry
//! accents or emoji. Use `crate::text::{take_chars, truncate_chars,
//! truncate_ascii_ellipsis}` instead. Provably-safe slices (ASCII-only hex, a
//! byte offset just proven by `find`) carry a local `#[allow]` plus a reason.
#![deny(clippy::string_slice)]

use axum::{middleware as axum_mw, routing::get, Router};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

mod ai_models;
mod email_digest;
mod email_templates;
mod entitlement;
mod filter;
mod github;
mod middleware;
mod org_access;
mod models;
mod notifyd;
mod novu;
mod pending_notif;
mod permissions;
mod receipts;
mod remote_file;
mod review_mail;
mod routes;
mod s3;
mod text;

use middleware::{fetch_jwks_keys, jwks_refresh_task, JwksKeys};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    // Tracing
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "baaton_api=debug,tower_http=info".into()),
        ))
        .with(tracing_subscriber::fmt::layer())
        .init();

    // Database
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let max_conns: u32 = std::env::var("DB_MAX_CONNECTIONS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let connect_opts = database_url
        .parse::<sqlx::postgres::PgConnectOptions>()?
        .statement_cache_capacity(0);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_conns)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(connect_opts)
        .await?;

    tracing::info!("Connected to database");

    // ── Migration tracking ─────────────────────────────
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS _migrations (version INT PRIMARY KEY, applied_at TIMESTAMPTZ DEFAULT now())")
        .execute(&pool)
        .await?;

    let migrations: &[(i32, &str)] = &[
        (1, include_str!("../migrations/001_init.sql")),
        (2, include_str!("../migrations/002_sprints.sql")),
        (3, include_str!("../migrations/003_project_tags.sql")),
        (4, include_str!("../migrations/004_issue_category.sql")),
        (5, include_str!("../migrations/005_org_upsert.sql")),
        (6, include_str!("../migrations/006_github_integration.sql")),
        (
            7,
            include_str!("../migrations/007_issue_creator_duedate.sql"),
        ),
        (8, include_str!("../migrations/008_activity_log.sql")),
        (
            9,
            include_str!("../migrations/009_openclaw_integration.sql"),
        ),
        (
            10,
            include_str!("../migrations/010_milestone_enhancements.sql"),
        ),
        (11, include_str!("../migrations/011_saved_views.sql")),
        (
            12,
            include_str!("../migrations/012_templates_estimates.sql"),
        ),
        (
            13,
            include_str!("../migrations/013_project_auto_assign.sql"),
        ),
        (15, include_str!("../migrations/015_public_submit.sql")),
        (16, include_str!("../migrations/016_issue_timestamps.sql")),
        (
            17,
            include_str!("../migrations/017_api_key_project_scope.sql"),
        ),
        (18, include_str!("../migrations/018_webhooks.sql")),
        (
            19,
            include_str!("../migrations/019_project_github_metadata.sql"),
        ),
        (20, include_str!("../migrations/020_label_colors.sql")),
        (21, include_str!("../migrations/021_search_vector.sql")),
        (22, include_str!("../migrations/022_snooze.sql")),
        (23, include_str!("../migrations/023_activity_log.sql")),
        (24, include_str!("../migrations/024_auto_archive.sql")),
        (25, include_str!("../migrations/025_issue_relations.sql")),
        (26, include_str!("../migrations/026_recurring_issues.sql")),
        (27, include_str!("../migrations/027_cycles.sql")),
        (28, include_str!("../migrations/028_notifications.sql")),
        (29, include_str!("../migrations/029_custom_views.sql")),
        (30, include_str!("../migrations/030_sla.sql")),
        (31, include_str!("../migrations/031_templates.sql")),
        (32, include_str!("../migrations/032_automations.sql")),
        (33, include_str!("../migrations/033_pricing.sql")),
        (34, include_str!("../migrations/034_initiatives.sql")),
        (35, include_str!("../migrations/035_attachments.sql")),
        (36, include_str!("../migrations/036_slack.sql")),
        (37, include_str!("../migrations/037_ai_usage.sql")),
        (371, include_str!("../migrations/037_agent_config.sql")), // was duplicate v37, re-indexed as 371
        (38, include_str!("../migrations/038_superadmin.sql")),
        (39, include_str!("../migrations/039_admin_audit_log.sql")),
        (40, include_str!("../migrations/040_user_plans.sql")),
        (41, include_str!("../migrations/041_gamification.sql")),
        (42, include_str!("../migrations/042_gamification_v2.sql")),
        (
            43,
            include_str!("../migrations/043_backfill_gamification.sql"),
        ),
        (
            44,
            include_str!("../migrations/044_custom_fields_estimates.sql"),
        ),
        (45, include_str!("../migrations/045_plans_per_user.sql")),
        (46, include_str!("../migrations/046_approval_workflow.sql")),
        (47, include_str!("../migrations/047_advanced_api.sql")),
        (48, include_str!("../migrations/048_agent_sessions.sql")),
        (49, include_str!("../migrations/049_project_context.sql")),
        (
            50,
            include_str!("../migrations/050_api_keys_created_by.sql"),
        ),
        (51, include_str!("../migrations/051_api_key_org_scopes.sql")),
        (52, include_str!("../migrations/052_api_key_org_scope_mode.sql")),
        (53, include_str!("../migrations/053_source_ai.sql")),
        (54, include_str!("../migrations/054_public_agent_runs.sql")),
        (55, include_str!("../migrations/055_agent_run_guardrails.sql")),
        (56, include_str!("../migrations/056_pr_comment_job_type.sql")),
        (57, include_str!("../migrations/057_org_signing_keys.sql")),
        (58, include_str!("../migrations/058_gh_install_states.sql")),
        (59, include_str!("../migrations/059_source_slack.sql")),
        (60, include_str!("../migrations/060_memories.sql")),
        (61, include_str!("../migrations/061_custom_statuses.sql")),
        (62, include_str!("../migrations/062_status_label_color.sql")),
        (63, include_str!("../migrations/063_issue_fractional_rank.sql")),
        // DEFERRED — enable only after running backend/scripts/backfill-ranks.mjs
        // and verifying zero NULL ranks. See migrations/064_issue_rank_not_null.sql.
        // (64, include_str!("../migrations/064_issue_rank_not_null.sql")),
        (
            65,
            include_str!("../migrations/065_repair_attachment_urls.sql"),
        ),
        (
            66,
            include_str!("../migrations/066_normalize_workflow_statuses.sql"),
        ),
        (
            67,
            include_str!("../migrations/067_restore_in_review_status.sql"),
        ),
        (68, include_str!("../migrations/068_actor_attribution.sql")),
        (69, include_str!("../migrations/069_sla_clock.sql")),
        (70, include_str!("../migrations/070_declared_requester.sql")),
        (
            71,
            include_str!("../migrations/071_enforce_api_key_scopes.sql"),
        ),
        (72, include_str!("../migrations/072_share_links.sql")),
        (
            73,
            include_str!("../migrations/073_project_notification_settings.sql"),
        ),
        (
            74,
            include_str!("../migrations/074_user_notification_routing.sql"),
        ),
        (
            75,
            include_str!("../migrations/075_telegram_bots_in_db.sql"),
        ),
        (
            76,
            include_str!("../migrations/076_email_status_notifications.sql"),
        ),
        (
            77,
            include_str!("../migrations/077_grant_comments_delete.sql"),
        ),
        (
            78,
            include_str!("../migrations/078_pending_notifications.sql"),
        ),
        (
            79,
            include_str!("../migrations/079_plan_belongs_to_org.sql"),
        ),
        (
            80,
            include_str!("../migrations/080_project_notification_roles.sql"),
        ),
        (81, include_str!("../migrations/081_source_recurring.sql")),
        (
            82,
            include_str!("../migrations/082_webhook_project_filter.sql"),
        ),
        (83, include_str!("../migrations/083_email_digests.sql")),
        (
            84,
            include_str!("../migrations/084_org_notification_roles.sql"),
        ),
        (
            85,
            include_str!("../migrations/085_email_recap_unsubscribe.sql"),
        ),
        (86, include_str!("../migrations/086_org_member_suspensions.sql")),
    ];

    for &(version, sql) in migrations {
        let applied: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = $1)")
                .bind(version)
                .fetch_one(&pool)
                .await
                .unwrap_or(false);
        if !applied {
            match sqlx::raw_sql(sql).execute(&pool).await {
                Ok(_) => {
                    let _ = sqlx::query("INSERT INTO _migrations (version) VALUES ($1)")
                        .bind(version)
                        .execute(&pool)
                        .await;
                    tracing::info!("Applied migration {}", version);
                }
                Err(e) if version == 86 => return Err(e.into()),
                Err(e) => {
                    tracing::warn!(
                        "Migration {} failed (will retry on next restart): {}",
                        version,
                        e
                    );
                }
            }
        }
    }
    tracing::info!("Migrations applied");

    // ── JWKS setup ─────────────────────────────────────
    let clerk_issuer =
        std::env::var("CLERK_ISSUER").unwrap_or_else(|_| "https://clerk.baaton.dev".to_string());

    let jwks_keys = match fetch_jwks_keys(&clerk_issuer).await {
        Ok(keys) => {
            tracing::info!("Fetched {} JWKS keys from Clerk", keys.len());
            keys
        }
        Err(e) => {
            tracing::warn!(
                "Failed to fetch initial JWKS (will retry on first request): {}",
                e
            );
            std::collections::HashMap::new()
        }
    };
    let jwks_state: JwksKeys = Arc::new(RwLock::new(jwks_keys));

    // Background JWKS refresh
    let jwks_bg = jwks_state.clone();
    let issuer_bg = clerk_issuer.clone();
    tokio::spawn(async move {
        jwks_refresh_task(jwks_bg, issuer_bg).await;
    });

    // Resolve org owners from Clerk for orgs that predate migration 079: the
    // owner's plan raises the org plan (entitlement.rs), so this backfill is
    // what turns an existing owner's plan into their orgs' entitlement.
    let owners_pool = pool.clone();
    tokio::spawn(async move {
        routes::admin::backfill_org_owners(owners_pool).await;
    });

    // Names stored as "Anonymous" (or left empty) before the server named
    // every human write itself.
    let names_pool = pool.clone();
    tokio::spawn(async move {
        routes::admin::backfill_placeholder_names(names_pool).await;
    });

    // Start GitHub sync job runner
    let job_pool = pool.clone();
    tokio::spawn(async move {
        github::jobs::start_job_runner(job_pool).await;
    });

    // GC expired GitHub install state tokens every 5 minutes.
    let gc_pool = pool.clone();
    tokio::spawn(async move {
        gh_install_states_gc(gc_pool).await;
    });

    // Start webhook retry worker
    let webhook_pool = pool.clone();
    tokio::spawn(async move {
        routes::webhooks::retry_worker(webhook_pool).await;
    });

    // ── SSE broadcast channel ───────────────────────────
    // Buffer 256 events — slow clients get a Lagged notification
    let (sse_tx, _) = tokio::sync::broadcast::channel::<routes::sse::SseEvent>(256);

    // Novu notifications (None if NOVU_SECRET_KEY unset)
    let novu_client = novu::NovuClient::from_env();

    // Chat notifications for the room (None if NOTIFYD_URL/KEY/CHAT unset)
    let notifyd_client = notifyd::NotifydClient::from_env();

    // Email delivery: @mentions within 2 minutes (`pending_notif`), every
    // other notification in one recap per person at 08:00, 12:00, 16:00 and
    // 20:00 Paris (`email_digest`). Both need the public URL for ticket links.
    if let Some(ref notifyd_cl) = notifyd_client {
        let public_url = std::env::var("NOTIFYD_PUBLIC_URL")
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        let pool_digest = pool.clone();
        let notifyd_digest = notifyd_cl.clone();
        let mention_url = public_url.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                interval.tick().await;
                pending_notif::flush_digests(&pool_digest, &notifyd_digest, &mention_url).await;
            }
        });
        if public_url.is_empty() {
            // Without it every ticket link in a recap would be relative and
            // dead. Events stay queued and leave once the URL is configured.
            tracing::error!("NOTIFYD_PUBLIC_URL is unset: the email recap worker is not started");
        } else {
            // The unsubscribe link is served by this API, at the same origin
            // the share and run cards already use.
            let api_url = std::env::var("API_URL")
                .unwrap_or_else(|_| "https://api.baaton.dev".into())
                .trim_end_matches('/')
                .to_string();
            tokio::spawn(email_digest::run(
                pool.clone(),
                notifyd_cl.clone(),
                public_url,
                api_url,
            ));
        }
    }

    // CORS — restrict origins in production, permissive in dev
    let cors = {
        let allowed_origins = std::env::var("CORS_ORIGINS").unwrap_or_default();
        if allowed_origins.is_empty() || allowed_origins == "*" {
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any)
        } else {
            let origins: Vec<axum::http::HeaderValue> = allowed_origins
                .split(',')
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(origins))
                .allow_methods(Any)
                .allow_headers(Any)
                .allow_credentials(true)
        }
    };

    // Static file serving for uploaded images (NotionEditor inline images).
    // Path overridable via UPLOAD_DIR env var; matches uploads.rs default.
    let upload_dir = std::env::var("UPLOAD_DIR").unwrap_or_else(|_| "/app/data/uploads".to_string());
    if let Err(e) = tokio::fs::create_dir_all(&upload_dir).await {
        tracing::warn!("Could not pre-create upload dir {}: {}", upload_dir, e);
    }

    // S3 (uploads bucket). None if S3_UPLOADS_BUCKET unset → /uploads endpoint
    // will return 503 instead of writing to disk.
    let s3_state = s3::S3State::from_env().await;
    if s3_state.is_none() {
        tracing::warn!("S3_UPLOADS_BUCKET not set — image uploads will return 503");
    }

    // Router
    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        // ── MCP Streamable HTTP (ChatGPT/Codex plugin) ────────────────────
        // Mounted outside /api/v1 auth middleware; the MCP handler validates
        // Clerk JWT or baa_ API keys internally.
        .route(
            "/mcp",
            axum::routing::post(routes::mcp::handle_mcp)
                .with_state(pool.clone())
                .layer(axum::Extension(jwks_state.clone())),
        )
        // ── OAuth 2.1 / OpenAI well-known endpoints ────────────────────────
        .route(
            "/.well-known/oauth-protected-resource",
            get(routes::mcp::oauth_protected_resource),
        )
        // Path-suffixed form per RFC 9728 §2.2 for resource https://api.baaton.dev/mcp
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(routes::mcp::oauth_protected_resource),
        )
        .route(
            "/.well-known/openai-apps-challenge",
            get(routes::mcp::openai_apps_challenge),
        )
        // Static file serving for legacy uploaded images (pre-S3 migration).
        // Kept so existing markdown URLs (`/uploads/<file>`) still resolve.
        .nest_service("/uploads", ServeDir::new(&upload_dir))
        // Public Run Card SSR — short shareable URL for crawlers + humans.
        // Mounted at top level (NOT under /api/v1) so r.baaton.dev/:token works.
        //
        // `/i/` and `/p/` do the same job for shared issues and projects. They
        // must be server-rendered for the same reason as `/r/`: Telegram,
        // Slack, WhatsApp and Discord crawlers do not run JavaScript, so an SPA
        // route unfurls with the marketing meta tags of index.html no matter
        // which ticket it points at.
        .merge(
            Router::new()
                .route(
                    "/r/{token}",
                    get(routes::public_run_ssr::render),
                )
                .route(
                    "/i/{token}",
                    get(routes::public_share_ssr::render_issue),
                )
                .route(
                    "/p/{token}",
                    get(routes::public_share_ssr::render_project),
                )
                .with_state(pool.clone()),
        )
        .nest(
            "/api/v1",
            routes::api_router(pool.clone(), jwks_state.clone()),
        )
        .layer(axum::Extension(s3_state))
        .layer(axum::Extension(novu_client))
        .layer(axum::Extension(notifyd_client))
        .layer(axum::Extension(sse_tx))
        .layer(axum::Extension(pool.clone()))
        .layer(axum_mw::from_fn(middleware::security::security_headers))
        // Error normalization. Deliberately the outermost app layer so it also
        // catches failures that never reach route code: axum extractor
        // rejections (bad `Content-Type`, malformed JSON), 404s on unknown
        // paths, 405s, and body-limit rejections. Those used to return
        // `text/plain` bodies, so a caller parsing JSON hit a parse error on top
        // of the real error. See `middleware::error_envelope`.
        .layer(axum_mw::from_fn(middleware::error_envelope::error_envelope))
        .layer(cors);
    let app = with_request_body_limit(app).layer(TraceLayer::new_for_http());

    // Serve
    let port: u16 = std::env::var("PORT")
        .unwrap_or_else(|_| "4000".into())
        .parse()?;
    let addr = SocketAddr::from(([0, 0, 0, 0], port));

    tracing::info!("Baaton API listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("Baaton API shut down gracefully");
    Ok(())
}

/// Largest request body the API accepts on any route.
const MAX_REQUEST_BODY_BYTES: usize = 20 * 1024 * 1024;

/// Issue create/update requests carry attachments and inline images as base64
/// data URLs, so they need the same ceiling as upload payloads.
///
/// `RequestBodyLimitLayer` alone does not lift axum's own 2 MB default applied
/// by body extractors (`Json`, `Bytes`), so that default is disabled here and
/// this layer stays the single global ceiling.
fn with_request_body_limit(app: Router) -> Router {
    app.layer(axum::extract::DefaultBodyLimit::disable())
        .layer(RequestBodyLimitLayer::new(MAX_REQUEST_BODY_BYTES))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => { tracing::info!("Received Ctrl+C, shutting down..."); },
        _ = terminate => { tracing::info!("Received SIGTERM, shutting down..."); },
    }
}

/// Background task: every 5 minutes, delete `gh_install_states` rows that have
/// passed their TTL. Cheap insurance even though `finalize_install` already
/// rejects expired rows via `expires_at > now()`.
async fn gh_install_states_gc(pool: sqlx::PgPool) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(5 * 60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match sqlx::query("DELETE FROM gh_install_states WHERE expires_at < now()")
            .execute(&pool)
            .await
        {
            Ok(res) if res.rows_affected() > 0 => {
                tracing::debug!(
                    "gh_install_states_gc: deleted {} expired tokens",
                    res.rows_affected()
                );
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("gh_install_states_gc: delete failed: {}", e);
            }
        }
    }
}

#[cfg(test)]
mod body_limit_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::post;
    use tower::ServiceExt;

    async fn status_for_json_body(bytes: usize) -> StatusCode {
        let app = with_request_body_limit(Router::new().route(
            "/issues",
            post(|_: axum::Json<serde_json::Value>| async { StatusCode::OK }),
        ));
        let body = format!("{{\"data\":\"{}\"}}", "a".repeat(bytes));
        let request = Request::post("/issues")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        app.oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn accepts_json_bodies_above_axum_default_two_megabytes() {
        assert_eq!(status_for_json_body(5 * 1024 * 1024).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn rejects_json_bodies_above_twenty_megabytes() {
        assert_eq!(
            status_for_json_body(MAX_REQUEST_BODY_BYTES + 1).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
