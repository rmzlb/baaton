use axum::{extract::{Extension, Path, State}, http::StatusCode, Json};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::middleware::AuthUser;
use crate::routes::issue_scope;
use crate::models::ApiResponse;

// ─── Models ───────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, FromRow)]
pub struct Sprint {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub goal: Option<String>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub status: String,
    pub org_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSprint {
    pub name: String,
    pub goal: Option<String>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateSprint {
    pub name: Option<String>,
    pub goal: Option<String>,
    pub start_date: Option<Option<NaiveDate>>,
    pub end_date: Option<Option<NaiveDate>>,
    pub status: Option<String>,
}

// ─── Handlers ─────────────────────────────────────────

/// GET /projects/:project_id/sprints
pub async fn list_by_project(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<ApiResponse<Vec<Sprint>>>, (StatusCode, Json<serde_json::Value>)> {
    // Resolve the org that owns the project and check the caller's org and
    // project scope against it (BAA-34).
    let owner_org = crate::routes::issue_scope::require_project(&pool, &auth, project_id).await?;
    let org_id = owner_org.as_str();

    let sprints = sqlx::query_as::<_, Sprint>(
        r#"
        SELECT s.id, s.project_id, s.name, s.goal, s.start_date, s.end_date, s.status, s.org_id, s.created_at
        FROM sprints s
        JOIN projects p ON p.id = s.project_id
        WHERE s.project_id = $1 AND p.org_id = $2
        ORDER BY s.start_date NULLS LAST, s.created_at
        "#,
    )
    .bind(project_id)
    .bind(org_id)
    .fetch_all(&pool)
    .await
    .unwrap_or_else(|e| {
        tracing::error!(error = %e, "sprints.list query failed");
        vec![]
    });

    Ok(Json(ApiResponse::new(sprints)))
}

/// POST /projects/:project_id/sprints
pub async fn create(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(project_id): Path<Uuid>,
    Json(body): Json<CreateSprint>,
) -> Result<Json<ApiResponse<Sprint>>, (StatusCode, Json<serde_json::Value>)> {
    // The project must belong to an org the caller is entitled to, and the row
    // is filed under that owning org, not the caller's home org (BAA-34).
    let owner_org = crate::routes::issue_scope::require_project(&pool, &auth, project_id).await?;
    let org_id = owner_org.as_str();

    if body.name.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, Json(json!({"error": "Sprint name is required"}))));
    }

    let status = body.status.as_deref().unwrap_or("planning");

    let sprint = sqlx::query_as::<_, Sprint>(
        r#"
        INSERT INTO sprints (project_id, name, goal, start_date, end_date, status, org_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING id, project_id, name, goal, start_date, end_date, status, org_id, created_at
        "#,
    )
    .bind(project_id)
    .bind(&body.name)
    .bind(&body.goal)
    .bind(body.start_date)
    .bind(body.end_date)
    .bind(status)
    .bind(org_id)
    .fetch_one(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    // Webhook dispatch
    crate::routes::webhooks::dispatch_event(
        pool.clone(),
        org_id.to_string(),
        Some(sprint.project_id),
        "sprint.created",
        serde_json::to_value(&sprint).unwrap_or_default(),
    ).await;

    let hints = vec![
        crate::models::ActionHint::recommended(
            "assign_issues",
            "Sprint created. Move issues into this sprint by updating their sprint_id.",
            Some(&format!("PATCH /issues/{{id}} with sprint_id={}", sprint.id)),
        ),
    ];

    Ok(Json(ApiResponse::with_hints(sprint, hints)))
}

/// PUT /sprints/:id
pub async fn update(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateSprint>,
) -> Result<Json<ApiResponse<Sprint>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = require_sprint(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let start_date_provided = body.start_date.is_some();
    let start_date_value = body.start_date.flatten();
    let end_date_provided = body.end_date.is_some();
    let end_date_value = body.end_date.flatten();

    let sprint = sqlx::query_as::<_, Sprint>(
        r#"
        UPDATE sprints SET
            name = COALESCE($2, sprints.name),
            goal = COALESCE($3, sprints.goal),
            start_date = CASE WHEN $4::boolean THEN $5 ELSE sprints.start_date END,
            end_date = CASE WHEN $6::boolean THEN $7 ELSE sprints.end_date END,
            status = COALESCE($8, sprints.status)
        FROM projects p
        WHERE sprints.id = $1 AND sprints.project_id = p.id AND p.org_id = $9
        RETURNING sprints.id, sprints.project_id, sprints.name, sprints.goal, sprints.start_date, sprints.end_date, sprints.status, sprints.org_id, sprints.created_at
        "#,
    )
    .bind(id)
    .bind(&body.name)
    .bind(&body.goal)
    .bind(start_date_provided)
    .bind(start_date_value)
    .bind(end_date_provided)
    .bind(end_date_value)
    .bind(&body.status)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    match sprint {
        Some(s) => {
            let event = if s.status == "completed" { "sprint.completed" } else { "sprint.updated" };
            crate::routes::webhooks::dispatch_event(
                pool.clone(),
                org_id.to_string(),
                Some(s.project_id),
                event,
                serde_json::to_value(&s).unwrap_or_default(),
            ).await;

            let mut hints = vec![];
            if s.status == "completed" {
                hints.push(crate::models::ActionHint::recommended(
                    "review_sprint",
                    "Sprint completed. Review open issues and move them to the next sprint or backlog.",
                    Some(&format!("GET /projects/{{project_id}}/issues?sprint_id={}", s.id)),
                ));
            }
            Ok(Json(ApiResponse::with_hints(s, hints)))
        }
        None => Err((StatusCode::NOT_FOUND, Json(json!({"error": "Sprint not found"})))),
    }
}

/// DELETE /sprints/:id
pub async fn remove(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<()>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = require_sprint(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let result = sqlx::query(
        "DELETE FROM sprints WHERE id = $1 AND project_id IN (SELECT id FROM projects WHERE org_id = $2)"
    )
        .bind(id)
        .bind(org_id)
        .execute(&pool)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    if result.rows_affected() > 0 {
        Ok(Json(ApiResponse::new(())))
    } else {
        Err((StatusCode::NOT_FOUND, Json(json!({"error": "Sprint not found"}))))
    }
}

/// Org owning sprint `id` (through its project), or 404 when it is
/// missing or outside the caller's org/project scope.
async fn require_sprint(
    pool: &PgPool,
    auth: &AuthUser,
    id: Uuid,
) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let row: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT p.org_id, p.id FROM sprints r JOIN projects p ON p.id = r.project_id WHERE r.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        tracing::error!(error = %e, %id, "sprints scope lookup failed");
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "Database error"})))
    })?;
    match row {
        Some((org_id, project_id)) if issue_scope::entitled(pool, auth, &org_id, project_id).await => Ok(org_id),
        _ => Err((StatusCode::NOT_FOUND, Json(json!({"error": "Sprint not found"})))),
    }
}
