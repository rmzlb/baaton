pub mod error_envelope;
pub mod plan_guard;
pub mod rate_limit;
pub mod security;

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Raw JWK from Clerk JWKS endpoint
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct JwkKey {
    pub kid: String,
    pub kty: String,
    pub n: String,
    pub e: String,
    #[serde(default)]
    pub alg: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JwkSet {
    pub keys: Vec<JwkKey>,
}

/// Pre-computed decoding keys indexed by kid
pub type JwksKeys = Arc<RwLock<HashMap<String, DecodingKey>>>;

const PROFILE_TTL: Duration = Duration::from_secs(3600);

#[derive(Clone)]
struct CachedProfile {
    display_name: Option<String>,
    email: Option<String>,
    fetched_at: Instant,
}

static USER_PROFILE_CACHE: OnceLock<RwLock<HashMap<String, CachedProfile>>> = OnceLock::new();

fn profile_cache() -> &'static RwLock<HashMap<String, CachedProfile>> {
    USER_PROFILE_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Parse JWKS response into a map of kid → DecodingKey
fn parse_jwks(jwks: &JwkSet) -> HashMap<String, DecodingKey> {
    let mut map = HashMap::new();
    for key in &jwks.keys {
        match DecodingKey::from_rsa_components(&key.n, &key.e) {
            Ok(dk) => {
                map.insert(key.kid.clone(), dk);
            }
            Err(e) => {
                tracing::warn!("Failed to parse JWK kid={}: {}", key.kid, e);
            }
        }
    }
    map
}

/// Fetch JWKS from Clerk and return pre-computed keys
pub async fn fetch_jwks_keys(issuer: &str) -> Result<HashMap<String, DecodingKey>, String> {
    let url = format!("{}/.well-known/jwks.json", issuer);
    let resp = reqwest::get(&url)
        .await
        .map_err(|e| format!("JWKS fetch error: {}", e))?;
    let jwks: JwkSet = resp
        .json()
        .await
        .map_err(|e| format!("JWKS parse error: {}", e))?;
    Ok(parse_jwks(&jwks))
}

/// Background task to refresh JWKS every hour
pub async fn jwks_refresh_task(keys: JwksKeys, issuer: String) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        match fetch_jwks_keys(&issuer).await {
            Ok(new_keys) => {
                let count = new_keys.len();
                *keys.write().await = new_keys;
                tracing::info!("JWKS refreshed ({} keys)", count);
            }
            Err(e) => {
                tracing::warn!("JWKS refresh failed: {}", e);
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct ClerkEmailAddress {
    pub id: String,
    pub email_address: String,
}

#[derive(Debug, Deserialize)]
struct ClerkUserResponse {
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub username: Option<String>,
    pub primary_email_address_id: Option<String>,
    pub email_addresses: Option<Vec<ClerkEmailAddress>>,
}

async fn fetch_clerk_profile(user_id: &str) -> Option<(Option<String>, Option<String>)> {
    let secret = std::env::var("CLERK_SECRET_KEY").ok()?;
    let url = format!("https://api.clerk.com/v1/users/{}", user_id);

    let response = reqwest::Client::new()
        .get(url)
        .bearer_auth(secret)
        .send()
        .await
        .ok()?;

    if !response.status().is_success() {
        return None;
    }

    let data: ClerkUserResponse = response.json().await.ok()?;

    let display_name = match (
        data.first_name.as_deref().unwrap_or("").trim(),
        data.last_name.as_deref().unwrap_or("").trim(),
    ) {
        ("", "") => data.username.clone(),
        (first, last) => {
            let name = format!("{} {}", first, last).trim().to_string();
            if name.is_empty() {
                data.username.clone()
            } else {
                Some(name)
            }
        }
    };

    let email = if let Some(primary_id) = data.primary_email_address_id.as_deref() {
        data.email_addresses
            .as_ref()
            .and_then(|emails| {
                emails
                    .iter()
                    .find(|e| e.id == primary_id)
                    .map(|e| e.email_address.clone())
            })
            .or_else(|| {
                data.email_addresses
                    .as_ref()
                    .and_then(|emails| emails.first().map(|e| e.email_address.clone()))
            })
    } else {
        data.email_addresses
            .as_ref()
            .and_then(|emails| emails.first().map(|e| e.email_address.clone()))
    };

    Some((display_name, email))
}

/// The Clerk account owning `email`, when exactly one does.
///
/// Used to recognise the requester an integration names on an issue it files
/// through its own key. The caller still has to check org membership.
pub async fn find_user_id_by_email(email: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct ClerkUserId {
        id: String,
    }

    let secret = std::env::var("CLERK_SECRET_KEY").ok()?;
    let url = reqwest::Url::parse_with_params(
        "https://api.clerk.com/v1/users",
        &[("email_address", email.trim().to_lowercase()), ("limit", "2".to_string())],
    )
    .ok()?;
    let users: Vec<ClerkUserId> = reqwest::Client::new()
        .get(url)
        .bearer_auth(secret)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    match users.as_slice() {
        [user] => Some(user.id.clone()),
        _ => None,
    }
}

/// Resolve a Clerk user's display name / email, memoised for `PROFILE_TTL`.
///
/// Public so audit views can name the human behind an API key without adding a
/// Clerk round-trip per row (the cache is shared with the auth path).
pub async fn resolve_profile_cached(user_id: &str) -> Option<(Option<String>, Option<String>)> {
    let cache = profile_cache();
    {
        let read = cache.read().await;
        if let Some(entry) = read.get(user_id) {
            if entry.fetched_at.elapsed() < PROFILE_TTL {
                return Some((entry.display_name.clone(), entry.email.clone()));
            }
        }
    }

    let fetched = fetch_clerk_profile(user_id).await;
    if let Some((display_name, email)) = fetched.clone() {
        let mut write = cache.write().await;
        write.insert(
            user_id.to_string(),
            CachedProfile {
                display_name,
                email,
                fetched_at: Instant::now(),
            },
        );
    }

    fetched
}

/// Clerk JWT v2 Organization claim
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct OrgClaim {
    pub id: String,
    #[serde(default)]
    pub slg: Option<String>,
    #[serde(default)]
    pub rol: Option<String>,
    #[serde(default)]
    pub per: Option<Vec<String>>,
}

/// Claims extracted from a Clerk JWT
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct ClerkClaims {
    pub sub: String,
    #[serde(default)]
    pub v: Option<u8>,
    #[serde(default)]
    pub o: Option<OrgClaim>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub org_slug: Option<String>,
    #[serde(default)]
    pub org_role: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    /// Authorized party (frontend origin)
    #[serde(default)]
    pub azp: Option<String>,
    /// Session status — "pending" means user hasn't joined an org yet
    #[serde(default)]
    pub sts: Option<String>,
}

/// Nature of the identity that performed a request.
///
/// Kept separate from `user_id` so audit code stops string-sniffing the
/// `apikey:` / `github:` prefixes. See migration 068_actor_attribution.sql.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    /// Clerk JWT user acting directly.
    Human,
    /// API key acting on behalf of the human who created it.
    ApiKey,
    /// GitHub webhook sender (synthetic identity, no Baaton account).
    Github,
    /// Internal automation (recurring rules, SLA sweeps, migrations).
    System,
}

impl ActorKind {
    /// Stable wire/DB representation. Must match the values used by
    /// migration 068 (`activity_log.actor_type`, `comments.actor_type`).
    pub fn as_str(&self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::ApiKey => "api_key",
            ActorKind::Github => "github",
            ActorKind::System => "system",
        }
    }

    /// Classify a raw identity string. Used for legacy call sites that only
    /// have a `user_id` and no `AuthUser` in scope (webhooks, cron jobs).
    pub fn from_identity(identity: &str) -> Self {
        if identity.starts_with("apikey:") {
            ActorKind::ApiKey
        } else if identity.starts_with("github:") {
            ActorKind::Github
        } else if identity.is_empty() || identity == "system" {
            ActorKind::System
        } else {
            ActorKind::Human
        }
    }

    /// Whether this actor earns personal XP / streaks. Only humans do:
    /// attribution is not the same thing as credit, so an agent acting for a
    /// human must never inflate that human's gamification counters.
    pub fn earns_gamification(&self) -> bool {
        matches!(self, ActorKind::Human)
    }
}

/// Extension added to the request by the auth middleware
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AuthUser {
    pub user_id: String,
    pub org_id: Option<String>,
    pub org_slug: Option<String>,
    pub org_role: Option<String>,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub scoped_org_ids: Vec<String>,
    /// API key project scoping: if non-empty, restrict access to these projects only
    pub scoped_project_ids: Vec<uuid::Uuid>,
    /// What kind of identity is acting (human, API key, GitHub, system).
    pub actor_kind: ActorKind,
    /// For API keys: the key row id, so audit rows point at a revocation target.
    pub actor_key_id: Option<uuid::Uuid>,
    /// For API keys: the human who created the key (`api_keys.created_by`).
    /// `None` for direct human callers, where `user_id` is already the human.
    pub on_behalf_of: Option<String>,
    /// Permission scopes granted to this caller.
    ///
    /// For API keys: the raw `api_keys.permissions` array. For Clerk humans:
    /// `["admin:full"]`, because human authority is governed by `org_role` and
    /// superadmin checks, not by key scopes. Scope checks therefore never lock a
    /// human out of their own org.
    pub permissions: Vec<String>,
    /// True when this API key predates scope enforcement (migration 071).
    /// Denials are logged instead of blocked so the real scope gap is measurable
    /// before any key is narrowed. Always `false` for humans and new keys.
    pub legacy_full_access: bool,
}

impl AuthUser {
    pub fn has_org_access(&self, org_id: &str) -> bool {
        self.scoped_org_ids.is_empty() || self.scoped_org_ids.iter().any(|id| id == org_id)
    }

    /// Check if this user has access to a specific project.
    /// Returns true if no project scoping is set (full org access) or if the project is in scope.
    pub fn has_project_access(&self, project_id: uuid::Uuid) -> bool {
        self.scoped_project_ids.is_empty() || self.scoped_project_ids.contains(&project_id)
    }

    /// True if the caller is an org admin/owner (Clerk JWT users). API keys are
    /// never admins (org_role is None), so they can only act on their own posts.
    pub fn is_admin(&self) -> bool {
        self.org_role
            .as_deref()
            .map(|r| r.contains("admin") || r.contains("owner"))
            .unwrap_or(false)
    }

    pub fn created_by_label(&self) -> Option<String> {
        if let Some(name) = self
            .display_name
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(name.to_string());
        }
        if let Some(email) = self
            .email
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            return Some(email.to_string());
        }
        None
    }

    /// True if the caller is a human Clerk user acting directly.
    pub fn is_human(&self) -> bool {
        self.actor_kind == ActorKind::Human
    }

    /// True if the caller is an API key.
    pub fn is_api_key(&self) -> bool {
        self.actor_kind == ActorKind::ApiKey
    }

    /// The human ultimately responsible for this request: the key owner for an
    /// API key, the caller themselves otherwise. Used for accountability
    /// queries ("everything Ramzi did, including through his agents").
    pub fn responsible_user_id(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.user_id)
    }

    /// True when this caller holds a scope satisfying `needed`.
    ///
    /// Humans carry `admin:full`, so this is always true for them; their limits
    /// come from `org_role` and superadmin checks instead.
    pub fn has_permission(&self, needed: &str) -> bool {
        crate::permissions::scopes_allow(&self.permissions, needed)
    }
}

/// Verify JWT signature + standard claims, return decoded claims
fn verify_jwt(
    token: &str,
    keys: &HashMap<String, DecodingKey>,
    issuer: &str,
    authorized_parties: &[String],
) -> Result<ClerkClaims, String> {
    let header = decode_header(token).map_err(|e| format!("JWT header error: {}", e))?;
    let kid = header.kid.ok_or("JWT missing kid")?;

    let decoding_key = keys
        .get(&kid)
        .ok_or_else(|| format!("No matching JWK for kid: {}", kid))?;

    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[issuer]);
    // Clerk tokens don't always have aud
    validation.validate_aud = false;

    let token_data = decode::<ClerkClaims>(token, decoding_key, &validation)
        .map_err(|e| format!("JWT verification failed: {}", e))?;

    let claims = token_data.claims;

    // Validate azp when authorized_parties is configured
    if !authorized_parties.is_empty() {
        match claims.azp.as_ref() {
            Some(azp) if authorized_parties.iter().any(|p| p == azp) => {}
            Some(azp) => return Err(format!("Unauthorized party: {}", azp)),
            None => return Err("Missing azp claim".to_string()),
        }
    }

    // Reject pending sessions (user not in org)
    if claims.sts.as_deref() == Some("pending") {
        return Err("Session pending — user must join an organization".to_string());
    }

    Ok(claims)
}

/// True when a path is served without any authentication.
///
/// Matched on whole path *segments*, never with `contains`. Substring matching
/// here decides whether auth runs at all, so any user-controlled segment that
/// happens to spell a magic word silently disables it. Two real bypasses this
/// closes, both reproduced against a live server:
///
/// * `contains("/webhooks/")` exempted `/api/v1/webhooks/{id}` — the org-scoped
///   webhook CRUD (GET/PATCH/DELETE), not just the unauthenticated GitHub
///   receiver at `/webhooks/github`.
/// * `contains("/public/")` exempted `/api/v1/projects/by-slug/public/board` for
///   any org that named a project slug `public`.
///
/// Neither leaked data, because those handlers extract `AuthUser` and axum
/// answered 500 when it was absent. That is a crash saving us, not a control:
/// the day a handler treats a missing `AuthUser` as "anonymous" it becomes a
/// real hole. Fail closed on the middleware side instead.
///
/// `permissions::required_permission` keeps its own copy of this list and
/// `unauthenticated_surfaces_agree` asserts the two never drift.
pub fn is_unauthenticated_path(path: &str) -> bool {
    // Both mounts occur in practice: the API router is nested at `/api/v1`,
    // while the proxy also forwards bare paths.
    let rest = strip_mount(path, "/api/v1")
        .or_else(|| strip_mount(path, "/api"))
        .unwrap_or(path);
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();

    match segs.as_slice() {
        ["health"] => true,
        // Public run/share SSR at the top level: /r/{token}, /i/{token}, /p/{token}.
        ["r" | "i" | "p", _] => true,
        // Invite acceptance by code.
        ["invite", ..] => true,
        // Only the GitHub receiver is open. Everything else under `webhooks`
        // is org-scoped CRUD and must stay authenticated.
        ["webhooks", "github", ..] => true,
        // The public surface is a real prefix: the first segment must be it,
        // so a project slug named `public` can never reach this arm.
        ["public", ..] => true,
        _ => false,
    }
}

/// `strip_prefix`, but only when the prefix ends the string or is followed by
/// `/`, so `/api` never matches inside `/api-keys`.
fn strip_mount<'a>(path: &'a str, mount: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(mount)?;
    if rest.is_empty() || rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

/// Auth middleware — verifies Clerk JWT signature via JWKS and extracts AuthUser
pub async fn auth_middleware(mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if is_unauthenticated_path(&path) {
        return next.run(req).await;
    }

    let auth_header = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Fallback: accept ?token= query param ONLY for SSE events endpoint
    // (EventSource cannot send custom Authorization headers).
    let is_sse_events = path == "/api/v1/events" || path == "/events";
    let query_token: Option<String> = if auth_header.is_none() && is_sse_events {
        req.uri().query().and_then(|q| {
            q.split('&')
                .find_map(|p| p.strip_prefix("token="))
                .map(|t| t.to_string())
        })
    } else {
        None
    };

    // Owned string to extend lifetime
    let bearer_owned: Option<String> = auth_header
        .as_deref()
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(|t| t.to_string());

    let token: &str = if let Some(ref t) = bearer_owned {
        t
    } else if let Some(ref t) = query_token {
        t
    } else {
        return (
            StatusCode::UNAUTHORIZED,
            r#"{"error":"Missing or invalid Authorization header"}"#,
        )
            .into_response();
    };

    // ── API Key auth path ────────────────────────────────
    if token.starts_with("baa_") {
        let pool = match req.extensions().get::<PgPool>().cloned() {
            Some(p) => p,
            None => {
                tracing::error!("PgPool not found in request extensions for API key auth");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    r#"{"error":"Auth not configured"}"#,
                )
                    .into_response();
            }
        };

        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));

        #[derive(sqlx::FromRow)]
        struct ApiKeyLookup {
            id: uuid::Uuid,
            created_by: Option<String>,
            name: String,
            org_scope_mode: String,
            permissions: Vec<String>,
            legacy_full_access: bool,
            expires_at: Option<chrono::DateTime<chrono::Utc>>,
            project_ids: Vec<uuid::Uuid>,
            scoped_org_ids: Vec<String>,
        }

        let key_row = match sqlx::query_as::<_, ApiKeyLookup>(
            "SELECT \
                k.id, \
                k.created_by, \
                k.name, \
                k.org_scope_mode, \
                k.permissions, \
                COALESCE(k.legacy_full_access, false) as legacy_full_access, \
                k.expires_at, \
                COALESCE(k.project_ids, '{}') as project_ids, \
                COALESCE((SELECT array_agg(s.org_id ORDER BY s.org_id) FROM api_key_org_scopes s WHERE s.api_key_id = k.id), ARRAY[k.org_id]) as scoped_org_ids \
             FROM api_keys k \
             WHERE k.key_hash = $1"
        )
        .bind(&hash)
        .fetch_optional(&pool)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => {
                return (StatusCode::UNAUTHORIZED, r#"{"error":"Invalid API key"}"#).into_response();
            }
            Err(e) => {
                tracing::error!(error = %e, "API key lookup failed");
                return (StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"Auth error"}"#).into_response();
            }
        };

        // Check expiry
        if let Some(expires) = key_row.expires_at {
            if expires < chrono::Utc::now() {
                return (StatusCode::UNAUTHORIZED, r#"{"error":"API key expired"}"#)
                    .into_response();
            }
        }

        let mut effective_org_ids = key_row.scoped_org_ids.clone();
        if let Some(owner_user_id) = key_row.created_by.as_deref() {
            match crate::routes::issues::fetch_clerk_user_org_ids(owner_user_id).await {
                Ok(owner_org_ids) if !owner_org_ids.is_empty() => {
                    if key_row.org_scope_mode == "all_dynamic" {
                        effective_org_ids = owner_org_ids;
                    } else {
                        effective_org_ids.retain(|org_id| {
                            owner_org_ids
                                .iter()
                                .any(|owner_org_id| owner_org_id == org_id)
                        });
                    }
                }
                Ok(_) => {
                    effective_org_ids.clear();
                }
                Err(e) => {
                    tracing::warn!(api_key_id = %key_row.id, error = %e, "Failed to refresh owner org memberships for API key auth");
                }
            }
        }

        if let Some(owner) = key_row.created_by.as_deref() {
            if let Err(e) = crate::org_access::retain_active_orgs(&pool, owner, &mut effective_org_ids).await {
                tracing::error!(error = %e, "API key suspension lookup failed");
                return (StatusCode::SERVICE_UNAVAILABLE, "Access check unavailable").into_response();
            }
        }

        if effective_org_ids.is_empty() {
            return (
                StatusCode::FORBIDDEN,
                r#"{"error":"API key no longer has access to any organization"}"#,
            )
                .into_response();
        }

        // Fire-and-forget: update last_used_at
        let update_pool = pool.clone();
        let key_id = key_row.id;
        tokio::spawn(async move {
            let _ = sqlx::query("UPDATE api_keys SET last_used_at = now() WHERE id = $1")
                .bind(key_id)
                .execute(&update_pool)
                .await;
        });

        let auth_user = AuthUser {
            user_id: format!("apikey:{}", key_row.id),
            org_id: Some(effective_org_ids[0].clone()),
            org_slug: None,
            org_role: None,
            email: None,
            display_name: Some(key_row.name.clone()),
            scoped_org_ids: effective_org_ids,
            scoped_project_ids: key_row.project_ids,
            actor_kind: ActorKind::ApiKey,
            actor_key_id: Some(key_row.id),
            // The human who created the key stays attached to every request it
            // makes, so audit rows can name a responsible person without
            // losing which key acted.
            on_behalf_of: key_row.created_by.clone(),
            permissions: key_row.permissions.clone(),
            legacy_full_access: key_row.legacy_full_access,
        };

        // ── Scope enforcement ────────────────────────
        // Before migration 071 these scopes were validated at key creation and
        // then ignored, so every key was effectively `admin:full`. Keys issued
        // before the migration are grandfathered and only logged, because a
        // security fix that breaks live integrations gets reverted, and a
        // reverted fix protects nobody.
        if let crate::permissions::Requirement::Scope(needed) =
            crate::permissions::required_permission(req.method(), &path)
        {
            if !auth_user.has_permission(needed) {
                // The grandfather clause never covers key management. Every key
                // predating migration 071 carries `legacy_full_access`, and
                // `api-keys:*` was hard-blocked for keys until now, so no key
                // can have a legitimate legacy dependency on it. Letting the
                // bypass through here would hand credential minting to all of
                // them at once.
                if auth_user.legacy_full_access && !crate::permissions::is_key_management_scope(needed)
                {
                    tracing::warn!(
                        api_key_id = %key_row.id,
                        api_key_name = %key_row.name,
                        method = %req.method(),
                        path = %path,
                        required_scope = %needed,
                        granted = ?auth_user.permissions,
                        "api_key_scope_denied_legacy: allowed only because this key predates scope enforcement"
                    );
                } else {
                    tracing::info!(
                        api_key_id = %key_row.id,
                        method = %req.method(),
                        path = %path,
                        required_scope = %needed,
                        "api_key_scope_denied"
                    );
                    return (
                        StatusCode::FORBIDDEN,
                        [("content-type", "application/json")],
                        // Shape is fixed by the published contract in
                        // `frontend/public/llms-full.txt` ("Permission Denied (403)"),
                        // which agents were told to parse long before anything
                        // could actually emit it. `required_permission` is added
                        // as a machine-readable field so agents do not have to
                        // regex the prose, but the `error` string stays verbatim.
                        format!(
                            r#"{{"error":"Insufficient permissions. Required: {needed}","required_permission":"{needed}"}}"#
                        ),
                    )
                        .into_response();
                }
            }
        }

        tracing::debug!(
            api_key_id = %key_row.id,
            api_key_name = %key_row.name,
            org_scope_mode = %key_row.org_scope_mode,
            org_id = ?auth_user.org_id,
            "Authenticated via API key"
        );

        req.extensions_mut().insert(auth_user);

        // ── Hourly rate limit for API key ────────────
        let rate_key = format!("apikey:{}", key_row.id);
        if let Ok(rl) =
            rate_limit::check_hourly(&pool, &rate_key, rate_limit::HOURLY_LIMIT_API_KEY).await
        {
            if !rl.allowed {
                let headers = rate_limit::hourly_rate_limit_headers(&rl);
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    headers,
                    r#"{"error":"Rate limit exceeded. See X-RateLimit-Requests-* headers."}"#,
                )
                    .into_response();
            }
            // Inject rate limit headers directly into response
            let mut response = next.run(req).await;
            let hdrs = response.headers_mut();
            if let Ok(v) = axum::http::HeaderValue::from_str(&rl.limit.to_string()) {
                hdrs.insert("x-ratelimit-requests-limit", v);
            }
            if let Ok(v) = axum::http::HeaderValue::from_str(&rl.remaining.to_string()) {
                hdrs.insert("x-ratelimit-requests-remaining", v);
            }
            if let Ok(v) = axum::http::HeaderValue::from_str(&rl.reset_epoch_ms.to_string()) {
                hdrs.insert("x-ratelimit-requests-reset", v);
            }
            return response;
        }

        return next.run(req).await;
    }

    // ── Clerk JWT auth path ──────────────────────────────
    // Get JWKS keys from extensions
    let keys = match req.extensions().get::<JwksKeys>() {
        Some(k) => k.clone(),
        None => {
            tracing::error!("JWKS keys not found in request extensions");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"error":"Auth not configured"}"#,
            )
                .into_response();
        }
    };

    let issuer =
        std::env::var("CLERK_ISSUER").unwrap_or_else(|_| "https://clerk.baaton.dev".to_string());
    let authorized_parties: Vec<String> = std::env::var("CLERK_AUTHORIZED_PARTIES")
        .unwrap_or_else(|_| "https://app.baaton.dev,https://baaton.dev".to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // Try verification with current keys
    let keys_read = keys.read().await;
    let claims = match verify_jwt(token, &keys_read, &issuer, &authorized_parties) {
        Ok(c) => c,
        Err(first_err) => {
            drop(keys_read);
            // Key rotation fallback: refresh JWKS once and retry
            match fetch_jwks_keys(&issuer).await {
                Ok(new_keys) => {
                    let result = verify_jwt(token, &new_keys, &issuer, &authorized_parties);
                    *keys.write().await = new_keys;
                    match result {
                        Ok(c) => c,
                        Err(e) => {
                            tracing::warn!("JWT verification failed after JWKS refresh: {}", e);
                            return (
                                StatusCode::UNAUTHORIZED,
                                format!(r#"{{"error":"Invalid token: {}"}}"#, e),
                            )
                                .into_response();
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("JWKS refresh failed: {}; original error: {}", e, first_err);
                    return (
                        StatusCode::UNAUTHORIZED,
                        format!(r#"{{"error":"Invalid token: {}"}}"#, first_err),
                    )
                        .into_response();
                }
            }
        }
    };

    let (org_id, org_slug, org_role) = if let Some(ref o) = claims.o {
        (
            Some(o.id.clone()),
            o.slg.clone(),
            o.rol.as_ref().map(|r| format!("org:{}", r)),
        )
    } else {
        (
            claims.org_id.clone(),
            claims.org_slug.clone(),
            claims.org_role.clone(),
        )
    };

    if let Some(org_id) = org_id.as_deref() {
        let Some(pool) = req.extensions().get::<PgPool>() else {
            return (StatusCode::SERVICE_UNAVAILABLE, "Access check unavailable").into_response();
        };
        match crate::org_access::is_suspended(pool, &claims.sub, org_id).await {
            Ok(false) => {}
            Ok(true) => return (StatusCode::FORBIDDEN, axum::Json(serde_json::json!({"error": {
                "code": "ORG_ACCESS_SUSPENDED", "message": "Your access to this organization is suspended"
            }}))).into_response(),
            Err(e) => {
                tracing::error!(error = %e, "Session suspension lookup failed");
                return (StatusCode::SERVICE_UNAVAILABLE, "Access check unavailable").into_response();
            }
        }
    }

    let mut display_name = {
        let first = claims.first_name.as_deref().unwrap_or("").trim();
        let last = claims.last_name.as_deref().unwrap_or("").trim();
        let full = format!("{} {}", first, last).trim().to_string();
        if !full.is_empty() {
            Some(full)
        } else {
            claims.username.clone()
        }
    };

    let mut email = claims.email;

    // Always try to resolve email (needed for super_admin lookup by email)
    if display_name.is_none() || email.is_none() {
        if let Some((fetched_name, fetched_email)) = resolve_profile_cached(&claims.sub).await {
            if display_name.is_none() {
                display_name = fetched_name;
            }
            if email.is_none() {
                email = fetched_email;
            }
        }
    }

    // One naming rule for every write a human makes: first + last name, else
    // username, else email. A profile holding only an email used to leave the
    // name empty, and each path filled the gap differently ("Anonymous", the
    // email, nothing).
    let display_name = display_name.or_else(|| email.clone());

    let auth_user = AuthUser {
        user_id: claims.sub,
        scoped_org_ids: org_id.iter().cloned().collect(),
        org_id,
        org_slug,
        org_role,
        email,
        display_name,
        scoped_project_ids: vec![], // JWT users have full org access
        actor_kind: ActorKind::Human,
        actor_key_id: None,
        // Direct human caller: `user_id` is already the responsible identity.
        on_behalf_of: None,
        // Humans are governed by `org_role` / superadmin checks, not key scopes.
        permissions: vec![crate::permissions::ADMIN_FULL.to_string()],
        legacy_full_access: false,
    };

    tracing::debug!(
        user_id = %auth_user.user_id,
        org_id = ?auth_user.org_id,
        jwt_version = ?claims.v,
        "Authenticated request"
    );

    req.extensions_mut().insert(auth_user.clone());

    // ── Hourly rate limit for JWT users ────────────
    if let Some(pool) = req.extensions().get::<PgPool>().cloned() {
        let rate_key = format!("user:{}", auth_user.user_id);
        if let Ok(rl) =
            rate_limit::check_hourly(&pool, &rate_key, rate_limit::HOURLY_LIMIT_JWT).await
        {
            if !rl.allowed {
                let headers = rate_limit::hourly_rate_limit_headers(&rl);
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    headers,
                    r#"{"error":"Rate limit exceeded. See X-RateLimit-Requests-* headers."}"#,
                )
                    .into_response();
            }
            req.extensions_mut().insert(rate_limit::RateLimitExtension {
                limit: rl.limit,
                remaining: rl.remaining,
                reset_epoch_ms: rl.reset_epoch_ms,
            });
        }
    }

    // Extract rate limit info before passing request to next handler
    let rl_ext = req
        .extensions()
        .get::<rate_limit::RateLimitExtension>()
        .cloned();

    let mut response = next.run(req).await;

    // Inject rate limit headers into response
    if let Some(rl) = rl_ext {
        let headers = response.headers_mut();
        if let Ok(v) = axum::http::HeaderValue::from_str(&rl.limit.to_string()) {
            headers.insert("x-ratelimit-requests-limit", v);
        }
        if let Ok(v) = axum::http::HeaderValue::from_str(&rl.remaining.to_string()) {
            headers.insert("x-ratelimit-requests-remaining", v);
        }
        if let Ok(v) = axum::http::HeaderValue::from_str(&rl.reset_epoch_ms.to_string()) {
            headers.insert("x-ratelimit-requests-reset", v);
        }
    }

    response
}
