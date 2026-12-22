use std::time::Duration;

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::{middleware::AuthUser, models::ApiResponse};

type ApiError = (StatusCode, Json<Value>);

fn error(status: StatusCode, message: &'static str) -> ApiError {
    (status, Json(json!({"error": message})))
}

fn db_error(err: sqlx::Error) -> ApiError {
    tracing::error!(error = %err, "member access database failure");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not update member access",
    )
}

#[derive(Deserialize)]
struct ClerkUser {
    user_id: String,
    identifier: String,
    first_name: Option<String>,
    last_name: Option<String>,
}

#[derive(Deserialize)]
struct Membership {
    role: String,
    public_user_data: ClerkUser,
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Membership>,
    total_count: usize,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct MemberAccess {
    user_id: String,
    role: String,
    display_name: String,
    identifier: String,
    suspended_at: Option<DateTime<Utc>>,
    clerk_detached: bool,
}

impl From<Membership> for MemberAccess {
    fn from(value: Membership) -> Self {
        let user = value.public_user_data;
        let display_name = [user.first_name, user.last_name]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        Self {
            user_id: user.user_id,
            role: value.role,
            display_name,
            identifier: user.identifier,
            suspended_at: None,
            clerk_detached: false,
        }
    }
}

struct Clerk {
    client: reqwest::Client,
    url: reqwest::Url,
    secret: String,
}

impl Clerk {
    fn new(org_id: &str) -> Result<Self, ApiError> {
        let secret = std::env::var("CLERK_SECRET_KEY")
            .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "Clerk is not configured"))?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "Clerk is not available"))?;
        let mut url = reqwest::Url::parse("https://api.clerk.com/v1/organizations/")
            .expect("valid Clerk URL");
        url.path_segments_mut()
            .expect("Clerk URL has path segments")
            .pop_if_empty()
            .extend([org_id, "memberships"]);
        Ok(Self {
            client,
            url,
            secret,
        })
    }

    async fn request(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, ApiError> {
        req.bearer_auth(&self.secret).send().await.map_err(|err| {
            tracing::warn!(error = %err, "Clerk member access request failed");
            error(
                StatusCode::BAD_GATEWAY,
                "Could not synchronize member access with Clerk",
            )
        })
    }

    async fn page(&self, params: &[(&str, &str)]) -> Result<Page, ApiError> {
        let resp = self
            .request(self.client.get(self.url.clone()).query(params))
            .await?;
        resp.error_for_status()
            .map_err(|_| error(StatusCode::BAD_GATEWAY, "Could not load Clerk memberships"))?
            .json()
            .await
            .map_err(|_| error(StatusCode::BAD_GATEWAY, "Invalid Clerk membership response"))
    }

    async fn member(&self, user_id: &str) -> Result<Option<Membership>, ApiError> {
        let page = self.page(&[("user_id", user_id), ("limit", "1")]).await?;
        Ok(page
            .data
            .into_iter()
            .find(|m| m.public_user_data.user_id == user_id))
    }

    async fn detach(&self, user_id: &str) -> Result<(), ApiError> {
        let mut url = self.url.clone();
        url.path_segments_mut()
            .expect("Clerk URL has path segments")
            .push(user_id);
        let resp = self.request(self.client.delete(url)).await?;
        if resp.status().is_success() || resp.status() == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(error(
                StatusCode::BAD_GATEWAY,
                "Baaton access blocked; Clerk removal has not completed",
            ))
        }
    }

    async fn restore(&self, user_id: &str, role: &str) -> Result<(), ApiError> {
        if let Some(membership) = self.member(user_id).await? {
            return if membership.role == role {
                Ok(())
            } else {
                Err(error(
                    StatusCode::CONFLICT,
                    "The user already has a different role in Clerk",
                ))
            };
        }
        let resp = self
            .request(
                self.client
                    .post(self.url.clone())
                    .json(&json!({"user_id": user_id, "role": role})),
            )
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(error(
                StatusCode::BAD_GATEWAY,
                "Clerk did not restore the membership",
            ))
        }
    }
}

fn admin_role(role: &str) -> bool {
    matches!(role, "org:admin" | "org:owner" | "admin" | "owner")
}

async fn authorized_clerk(auth: &AuthUser, org_id: &str) -> Result<Clerk, ApiError> {
    let forbidden = || {
        error(
            StatusCode::FORBIDDEN,
            "Only an organization administrator can manage member access",
        )
    };
    if !auth.is_human()
        || auth.org_id.as_deref() != Some(org_id)
        || !auth.org_role.as_deref().is_some_and(admin_role)
    {
        return Err(forbidden());
    }
    let clerk = Clerk::new(org_id)?;
    if !clerk
        .member(&auth.user_id)
        .await?
        .is_some_and(|member| admin_role(&member.role))
    {
        return Err(forbidden());
    }
    Ok(clerk)
}

pub async fn list(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(org_id): Path<String>,
) -> Result<Json<ApiResponse<Vec<MemberAccess>>>, ApiError> {
    let clerk = authorized_clerk(&auth, &org_id).await?;
    let mut members = Vec::new();
    loop {
        let page = clerk
            .page(&[("limit", "100"), ("offset", &members.len().to_string())])
            .await?;
        let empty = page.data.is_empty();
        members.extend(page.data.into_iter().map(MemberAccess::from));
        if empty || members.len() >= page.total_count {
            break;
        }
    }
    let mut suspended = sqlx::query_as::<_, MemberAccess>(
        "SELECT user_id, role, display_name, identifier, suspended_at, clerk_detached
         FROM org_member_suspensions WHERE org_id = $1",
    )
    .bind(&org_id)
    .fetch_all(&pool)
    .await
    .map_err(db_error)?;
    let active_ids: std::collections::HashSet<_> =
        members.iter().map(|member| &member.user_id).collect();
    for member in &mut suspended {
        member.clerk_detached &= !active_ids.contains(&member.user_id);
    }
    let suspended_ids: std::collections::HashSet<_> =
        suspended.iter().map(|member| &member.user_id).collect();
    members.retain(|member| !suspended_ids.contains(&member.user_id));
    members.extend(suspended);
    members.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.identifier.cmp(&b.identifier))
    });
    Ok(Json(ApiResponse::new(members)))
}

#[derive(Deserialize)]
pub struct ChangeAccess {
    suspended: bool,
}

pub async fn change(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path((org_id, user_id)): Path<(String, String)>,
    Json(body): Json<ChangeAccess>,
) -> Result<StatusCode, ApiError> {
    let clerk = authorized_clerk(&auth, &org_id).await?;
    if user_id == auth.user_id {
        return Err(error(
            StatusCode::FORBIDDEN,
            "You cannot suspend or reactivate yourself",
        ));
    }

    if body.suspended
        && !crate::org_access::is_suspended(&pool, &user_id, &org_id)
            .await
            .map_err(db_error)?
    {
        let member = clerk
            .member(&user_id)
            .await?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "Member not found"))?;
        if member.role != "org:member" {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Only regular members can be suspended",
            ));
        }
        let member = MemberAccess::from(member);
        // Persist the app deny before touching Clerk. A failed Clerk call leaves
        // a visible, retryable suspension instead of restoring Baaton access.
        sqlx::query("INSERT INTO organizations (id, name, slug) VALUES ($1, $1, $1) ON CONFLICT (id) DO NOTHING")
            .bind(&org_id).execute(&pool).await.map_err(db_error)?;
        crate::routes::admin::upsert_org_background(pool.clone(), org_id.clone());
        sqlx::query(
            "INSERT INTO org_member_suspensions (org_id, user_id, role, display_name, identifier, suspended_by)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
        ).bind(&org_id).bind(&user_id).bind(&member.role).bind(&member.display_name)
            .bind(&member.identifier).bind(&auth.user_id).execute(&pool).await.map_err(db_error)?;
    }

    // Serialize the Clerk operation per member, including retries and restore.
    let mut tx = pool.begin().await.map_err(db_error)?;
    let Some(role) = sqlx::query_scalar::<_, String>(
        "SELECT role FROM org_member_suspensions WHERE org_id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(&org_id)
    .bind(&user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db_error)?
    else {
        return if body.suspended {
            Err(error(
                StatusCode::CONFLICT,
                "Member access changed; refresh and retry",
            ))
        } else {
            Ok(StatusCode::NO_CONTENT)
        };
    };
    if body.suspended {
        if let Some(membership) = clerk.member(&user_id).await? {
            if membership.role != role {
                return Err(error(
                    StatusCode::CONFLICT,
                    "The member's role changed in Clerk; review it before retrying",
                ));
            }
            clerk.detach(&user_id).await?;
        }
        sqlx::query("UPDATE org_member_suspensions SET clerk_detached = true WHERE org_id = $1 AND user_id = $2")
            .bind(&org_id).bind(&user_id).execute(&mut *tx).await.map_err(db_error)?;
    } else {
        clerk.restore(&user_id, &role).await?;
        sqlx::query("DELETE FROM org_member_suspensions WHERE org_id = $1 AND user_id = $2")
            .bind(&org_id)
            .bind(&user_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
    }
    tx.commit().await.map_err(db_error)?;
    crate::routes::issues::invalidate_user_org_ids(&user_id).await;
    Ok(StatusCode::NO_CONTENT)
}
