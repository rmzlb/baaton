use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database on loopback"]
async fn suspension_is_enforced_by_reused_api_key() {
    let options: PgConnectOptions = std::env::var("DATABASE_URL_TEST").unwrap().parse().unwrap();
    assert!(matches!(options.get_host(), "127.0.0.1" | "::1"));
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::raw_sql(r#"
        CREATE TEMP TABLE organizations (id text PRIMARY KEY, agent_runs_public_enabled bool);
        CREATE TEMP TABLE api_keys (id uuid PRIMARY KEY, org_id text, created_by text, name text,
            org_scope_mode text, permissions text[], legacy_full_access bool, expires_at timestamptz,
            project_ids uuid[], key_hash text, last_used_at timestamptz);
        CREATE TEMP TABLE api_key_org_scopes (api_key_id uuid, org_id text);
        CREATE TEMP TABLE pending_notifications (id uuid PRIMARY KEY);
        SET search_path = pg_temp;
        INSERT INTO organizations VALUES ('org_suspended', false), ('org_other', false);
    "#).execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../../migrations/086_org_member_suspensions.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let owner = "user_suspension_test";
    crate::routes::issues::seed_test_clerk_orgs(
        owner,
        vec!["org_suspended".into(), "org_other".into()],
    )
    .await;
    let key_id = uuid::Uuid::new_v4();
    let key = format!("baa_test_{key_id}");
    let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
    sqlx::query(
        "INSERT INTO api_keys (id, org_id, created_by, name, org_scope_mode, permissions, key_hash)
        VALUES ($1, 'org_suspended', $2, 'test', 'all_dynamic', ARRAY['admin:full'], $3)",
    )
    .bind(key_id)
    .bind(owner)
    .bind(hash)
    .execute(&pool)
    .await
    .unwrap();
    let app = crate::routes::api_router(pool.clone(), Default::default())
        .layer(axum::Extension(pool.clone()));
    let get = |org| {
        app.clone().oneshot(
            Request::builder()
                .uri(format!("/orgs/{org}"))
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(get("org_suspended").await.unwrap().status(), StatusCode::OK);
    let try_admin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/orgs/org_suspended/member-access/user_target")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"suspended":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(try_admin.status(), StatusCode::FORBIDDEN);
    sqlx::query("INSERT INTO org_member_suspensions (org_id, user_id, role, display_name, identifier, suspended_by) VALUES ('org_suspended', $1, 'org:member', 'Member', 'member@example.invalid', 'user_admin')")
        .bind(owner).execute(&pool).await.unwrap();
    assert_eq!(
        get("org_suspended").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(get("org_other").await.unwrap().status(), StatusCode::OK);
    sqlx::query("DELETE FROM org_member_suspensions WHERE user_id = $1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(get("org_suspended").await.unwrap().status(), StatusCode::OK);
}
