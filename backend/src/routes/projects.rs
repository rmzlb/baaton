use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::middleware::AuthUser;
use crate::models::{
    ApiResponse, CreateProject, Project, ProjectAutoAssignSettings, ProjectNotificationSettings,
    UpdateProjectAutoAssignSettings, UpdateProjectNotificationSettings,
};
use crate::routes::issue_scope;
use crate::routes::issues::fetch_user_org_ids;
use crate::routes::sse::{broadcast_event, EventSender};

/// Parse "owner/repo" from a GitHub URL like https://github.com/owner/repo
fn parse_github_owner_repo(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    // Handle both https://github.com/owner/repo and github.com/owner/repo
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("github.com/"))?;
    let parts: Vec<&str> = path.splitn(3, '/').collect();
    if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
        Some((parts[0].to_string(), parts[1].to_string()))
    } else {
        None
    }
}

/// Fetch public repo metadata from GitHub API (no auth needed for public repos)
async fn fetch_github_metadata(url: &str) -> Option<serde_json::Value> {
    let (owner, repo) = parse_github_owner_repo(url)?;
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("https://api.github.com/repos/{}/{}", owner, repo))
        .header("User-Agent", "Baaton/1.0")
        .header("Accept", "application/vnd.github.v3+json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::warn!(
            "GitHub API returned {} for {}/{}",
            resp.status(),
            owner,
            repo
        );
        return None;
    }
    let data: serde_json::Value = resp.json().await.ok()?;
    Some(json!({
        "full_name": data.get("full_name").and_then(|v| v.as_str()),
        "description": data.get("description").and_then(|v| v.as_str()),
        "language": data.get("language").and_then(|v| v.as_str()),
        "stars": data.get("stargazers_count").and_then(|v| v.as_u64()).unwrap_or(0),
        "forks": data.get("forks_count").and_then(|v| v.as_u64()).unwrap_or(0),
        "open_issues": data.get("open_issues_count").and_then(|v| v.as_u64()).unwrap_or(0),
        "default_branch": data.get("default_branch").and_then(|v| v.as_str()).unwrap_or("main"),
        "is_private": data.get("private").and_then(|v| v.as_bool()).unwrap_or(false),
        "topics": data.get("topics"),
        "updated_at": data.get("updated_at").and_then(|v| v.as_str()),
        "fetched_at": chrono::Utc::now().to_rfc3339(),
    }))
}

/// Refresh GitHub metadata for a project
pub async fn refresh_github(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<Project>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let row = sqlx::query_as::<_, (Option<String>,)>(
        "SELECT github_repo_url FROM projects WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    let url = match row {
        Some((Some(u),)) if !u.is_empty() => u,
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "No GitHub repo URL configured for this project"})),
            ))
        }
    };

    let metadata = fetch_github_metadata(&url).await
        .ok_or_else(|| (StatusCode::BAD_GATEWAY, Json(json!({"error": "Failed to fetch GitHub metadata — repo may be private or not found"}))))?;

    let project = sqlx::query_as::<_, Project>(
        "UPDATE projects SET github_metadata = $3 WHERE id = $1 AND org_id = $2 RETURNING *",
    )
    .bind(id)
    .bind(org_id)
    .bind(&metadata)
    .fetch_one(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    Ok(Json(ApiResponse::new(project)))
}

/// List projects — filtered by the user's current org_id if available.
/// If no org_id in token (no active org selected), return ALL projects accessible to user.
#[derive(Deserialize)]
pub struct ListProjectsQuery {
    /// When true, return projects from ALL orgs the user belongs to (cross-org, no session switch)
    pub all: Option<bool>,
}

pub async fn list(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Query(params): Query<ListProjectsQuery>,
) -> Json<ApiResponse<Vec<Project>>> {
    let cross_org = auth.user_id.starts_with("apikey:") || params.all.unwrap_or(false);

    let projects = if cross_org {
        let org_ids = if auth.user_id.starts_with("apikey:") {
            auth.scoped_org_ids.clone()
        } else {
            match fetch_user_org_ids(&pool, &auth.user_id).await {
                Ok(ids) => ids,
                Err(e) => {
                    tracing::warn!("fetch_user_org_ids failed in projects.list: {}", e);
                    auth.org_id
                        .as_ref()
                        .map(|id| vec![id.clone()])
                        .unwrap_or_default()
                }
            }
        };
        if org_ids.is_empty() {
            vec![]
        } else {
            sqlx::query_as::<_, Project>(
                "SELECT * FROM projects WHERE org_id = ANY($1) \
                 AND (cardinality($2::uuid[]) = 0 OR id = ANY($2)) \
                 ORDER BY org_id, created_at DESC",
            )
            .bind(&org_ids)
            .bind(&auth.scoped_project_ids) // a project-limited key lists only its projects
            .fetch_all(&pool)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "projects.list cross-org query failed");
                vec![]
            })
        }
    } else if let Some(ref org_id) = auth.org_id {
        sqlx::query_as::<_, Project>(
            "SELECT * FROM projects WHERE org_id = $1 \
             AND (cardinality($2::uuid[]) = 0 OR id = ANY($2)) \
             ORDER BY created_at DESC",
        )
        .bind(org_id)
        .bind(&auth.scoped_project_ids)
        .fetch_all(&pool)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(
                user_id = %auth.user_id,
                org_id = ?auth.org_id,
                error = %e,
                "projects.list query failed"
            );
            vec![]
        })
    } else {
        vec![]
    };

    tracing::info!(
        user_id = %auth.user_id,
        org_id = ?auth.org_id,
        cross_org,
        project_count = projects.len(),
        "projects.list"
    );

    Json(ApiResponse::new(projects))
}

/// Create a project — assigns to the user's current org.
pub async fn create(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Json(body): Json<CreateProject>,
) -> Result<Json<ApiResponse<Project>>, (StatusCode, Json<serde_json::Value>)> {
    // A key limited to some projects cannot add projects to the org (BAA-36).
    issue_scope::require_org_wide(&auth)?;
    let effective_org = match &auth.org_id {
        Some(id) => id.clone(),
        None => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Must have active organization"})),
            ))
        }
    };

    // Input validation
    if body.name.trim().is_empty() || body.name.len() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Project name is required and must be under 200 characters"})),
        ));
    }
    // Slug: non-empty, max 100 chars, alphanumeric + dash only
    if body.slug.trim().is_empty()
        || body.slug.len() > 100
        || !body
            .slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid slug format"})),
        ));
    }
    if body.prefix.trim().is_empty() || body.prefix.len() > 10 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Prefix is required and must be under 10 characters"})),
        ));
    }

    // Ensure the org exists + resolve name from Clerk in background
    crate::routes::admin::upsert_org_background(pool.clone(), effective_org.clone());

    // ── Project limit guard: counted inside the organization ─────────
    crate::middleware::plan_guard::enforce_quota(
        &pool,
        &auth,
        &effective_org,
        crate::middleware::plan_guard::QuotaKind::Projects,
    )
    .await?;

    let auto_assign_mode = body.auto_assign_mode.as_deref().unwrap_or("off");
    if !matches!(auto_assign_mode, "off" | "default_assignee" | "round_robin") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid auto_assign_mode"})),
        ));
    }

    // Fetch GitHub metadata if repo URL provided
    let github_metadata = if let Some(ref url) = body.github_repo_url {
        fetch_github_metadata(url).await
    } else {
        None
    };

    let project = sqlx::query_as::<_, Project>(
        r#"
        INSERT INTO projects (org_id, name, slug, description, prefix, auto_assign_mode, default_assignee_id, github_repo_url, github_metadata)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING *
        "#,
    )
    .bind(&effective_org)
    .bind(&body.name)
    .bind(&body.slug)
    .bind(&body.description)
    .bind(&body.prefix)
    .bind(auto_assign_mode)
    .bind(&body.default_assignee_id)
    .bind(&body.github_repo_url)
    .bind(&github_metadata)
    .fetch_one(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    // ── Apply template if provided ────────────────────
    if let Some(template_id) = body.template_id {
        let tmpl_context: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT default_context FROM project_templates WHERE id = $1 AND (is_system = true OR org_id = $2)"
        )
        .bind(template_id)
        .bind(&effective_org)
        .fetch_optional(&pool)
        .await
        .ok()
        .flatten();

        if let Some(ctx) = tmpl_context {
            let stack = ctx
                .get("stack")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let conventions = ctx
                .get("conventions")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let architecture = ctx
                .get("architecture")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let constraints = ctx
                .get("constraints")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let current_focus = ctx
                .get("current_focus")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let learnings = ctx
                .get("learnings")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());

            let _ = sqlx::query(
                r#"
                INSERT INTO project_contexts (project_id, org_id, stack, conventions, architecture, constraints, current_focus, learnings)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                ON CONFLICT (project_id) DO NOTHING
                "#,
            )
            .bind(project.id)
            .bind(&effective_org)
            .bind(stack)
            .bind(conventions)
            .bind(architecture)
            .bind(constraints)
            .bind(current_focus)
            .bind(learnings)
            .execute(&pool)
            .await;
        }
    }

    // Webhook dispatch
    crate::routes::webhooks::dispatch_event(
        pool.clone(),
        effective_org.clone(),
        Some(project.id),
        "project.created",
        serde_json::to_value(&project).unwrap_or_default(),
    )
    .await;

    let hints = vec![
        crate::models::ActionHint::recommended(
            "create_api_key",
            "Project created. Generate an API key to let agents interact with this project.",
            Some("POST /api-keys"),
        ),
        crate::models::ActionHint::recommended(
            "create_first_issue",
            "Create your first issue to start tracking work.",
            Some(&format!("POST /issues with project_id={}", project.id)),
        ),
        crate::models::ActionHint::optional(
            "configure_webhooks",
            "Set up webhooks to receive real-time notifications about issue changes.",
            Some("POST /webhooks"),
        ),
    ];

    Ok(Json(ApiResponse::with_hints(project, hints)))
}

/// Get one project — must belong to user's active org.
pub async fn get_one(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<Project>>, (StatusCode, Json<serde_json::Value>)> {
    let org_id = issue_scope::require_project(&pool, &auth, id).await?;

    let project =
        sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(&org_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string()})),
                )
            })?;

    match project {
        Some(p) => Ok(Json(ApiResponse::new(p))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

/// Update a project — must belong to user's active org.
pub async fn update(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<ApiResponse<Project>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let auto_assign_mode = body.get("auto_assign_mode").and_then(|v| v.as_str());
    let agent_runs_public_default = body
        .get("agent_runs_public_default")
        .and_then(|v| v.as_bool());
    if let Some(mode) = auto_assign_mode {
        if !matches!(mode, "off" | "default_assignee" | "round_robin") {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Invalid auto_assign_mode"})),
            ));
        }
    }

    // If github_repo_url changed, re-fetch metadata
    let new_github_url = body.get("github_repo_url").and_then(|v| v.as_str());
    let github_metadata = if let Some(url) = new_github_url {
        if url.is_empty() {
            None
        } else {
            fetch_github_metadata(url).await
        }
    } else {
        None
    };

    let project = sqlx::query_as::<_, Project>(
        r#"UPDATE projects
           SET name = COALESCE($3, name),
               description = COALESCE($4, description),
               auto_assign_mode = COALESCE($5, auto_assign_mode),
               default_assignee_id = CASE WHEN $6::boolean THEN $7 ELSE default_assignee_id END,
               github_repo_url = CASE WHEN $8::boolean THEN $9 ELSE github_repo_url END,
               github_metadata = CASE WHEN $10::jsonb IS NOT NULL THEN $10 ELSE github_metadata END,
               agent_runs_public_default = COALESCE($11, agent_runs_public_default)
           WHERE id = $1 AND org_id = $2
           RETURNING *"#,
    )
    .bind(id)
    .bind(org_id)
    .bind(body.get("name").and_then(|v| v.as_str()))
    .bind(body.get("description").and_then(|v| v.as_str()))
    .bind(auto_assign_mode)
    .bind(body.get("default_assignee_id").is_some())
    .bind(body.get("default_assignee_id").and_then(|v| v.as_str()))
    .bind(new_github_url.is_some())
    .bind(new_github_url)
    .bind(&github_metadata)
    .bind(agent_runs_public_default)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    match project {
        Some(p) => {
            // Webhook dispatch
            crate::routes::webhooks::dispatch_event(
                pool.clone(),
                org_id.to_string(),
                Some(p.id),
                "project.updated",
                serde_json::to_value(&p).unwrap_or_default(),
            )
            .await;
            Ok(Json(ApiResponse::new(p)))
        }
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

#[derive(Debug, Serialize)]
pub struct PublicSubmitSettings {
    pub enabled: bool,
    pub token: Option<String>,
    pub slug: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePublicSubmitSettings {
    pub enabled: Option<bool>,
    pub rotate_token: Option<bool>,
}

/// Get public submit settings for a project
pub async fn get_public_submit_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<PublicSubmitSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let row = sqlx::query_as::<_, (bool, Option<String>, String)>(
        "SELECT public_submit_enabled, public_submit_token, slug FROM projects WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    match row {
        Some((enabled, token, slug)) => Ok(Json(ApiResponse::new(PublicSubmitSettings {
            enabled,
            token,
            slug,
        }))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

/// Update public submit settings (enable/disable + rotate token)
pub async fn update_public_submit_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdatePublicSubmitSettings>,
) -> Result<Json<ApiResponse<PublicSubmitSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let current = sqlx::query_as::<_, (bool, Option<String>, String)>(
        "SELECT public_submit_enabled, public_submit_token, slug FROM projects WHERE id = $1 AND org_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    let (current_enabled, current_token, _slug) = match current {
        Some(row) => row,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Project not found"})),
            ))
        }
    };

    let enabled = body.enabled.unwrap_or(current_enabled);
    let rotate = body.rotate_token.unwrap_or(false);

    let token = if rotate || (enabled && current_token.is_none()) {
        Some(Uuid::new_v4().to_string())
    } else {
        current_token
    };

    let updated = sqlx::query_as::<_, (bool, Option<String>, String)>(
        "UPDATE projects SET public_submit_enabled = $3, public_submit_token = $4 WHERE id = $1 AND org_id = $2 RETURNING public_submit_enabled, public_submit_token, slug",
    )
    .bind(id)
    .bind(org_id)
    .bind(enabled)
    .bind(&token)
    .fetch_one(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    Ok(Json(ApiResponse::new(PublicSubmitSettings {
        enabled: updated.0,
        token: updated.1,
        slug: updated.2,
    })))
}

#[derive(Debug, serde::Deserialize)]
pub struct BoardParams {
    pub include_archived: Option<bool>,
    pub include_snoozed: Option<bool>,
    pub exclude_done: Option<bool>,
}

/// Composite board endpoint: project + issues + tags in one request
pub async fn board_by_slug(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(slug): Path<String>,
    Query(params): Query<BoardParams>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let start = std::time::Instant::now();
    let home_org_id = auth.org_id.as_deref().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Organization required"})),
        )
    })?;

    // A slug is unique per org only, so several orgs may hold it. Candidates
    // are tried home org first, and the first one the caller is entitled to
    // (org and project scope, as `require_project`) is the board.
    let candidates = sqlx::query_as::<_, Project>(
        "SELECT * FROM projects WHERE slug = $1 ORDER BY (org_id = $2) DESC, id",
    )
    .bind(&slug)
    .bind(home_org_id)
    .fetch_all(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    let mut project = None;
    for candidate in candidates {
        match issue_scope::require_project(&pool, &auth, candidate.id).await {
            Ok(_) => {
                project = Some(candidate);
                break;
            }
            Err((StatusCode::NOT_FOUND, _)) => continue,
            Err(e) => return Err(e),
        }
    }
    let project = project.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )
    })?;

    let include_archived = params.include_archived.unwrap_or(false);
    let include_snoozed = params.include_snoozed.unwrap_or(false);
    let exclude_done = params.exclude_done.unwrap_or(false);

    // Fetch issues and tags in parallel
    let issues_sql = format!(
        r#"
            SELECT {cols} FROM issues i
            WHERE i.project_id = $1
              AND (i.archived = false OR $2::boolean)
              AND (i.snoozed_until IS NULL OR i.snoozed_until <= CURRENT_DATE OR $3::boolean)
              AND (NOT $4::boolean OR COALESCE(i.status_category, '') NOT IN ('completed', 'canceled'))
            ORDER BY i.rank ASC NULLS LAST, i.position ASC, i.id ASC
            "#,
        cols = crate::models::issue_list_columns("i"),
    );

    let (issues, tags) = tokio::join!(
        sqlx::query_as::<_, crate::models::Issue>(&issues_sql)
            .bind(project.id)
            .bind(include_archived)
            .bind(include_snoozed)
            .bind(exclude_done)
            .fetch_all(&pool),
        sqlx::query_as::<_, crate::models::ProjectTag>(
            "SELECT * FROM project_tags WHERE project_id = $1 ORDER BY name ASC"
        )
        .bind(project.id)
        .fetch_all(&pool),
    );

    // A failing issues query must NOT degrade into an empty board: the UI would
    // render "no issues" and hide a real outage (see migration 069, where two
    // missing columns silently emptied every board). Tags are cosmetic, so they
    // stay best-effort.
    let issues = issues.map_err(|e| {
        tracing::error!(error = %e, slug = %slug, "board_by_slug issues query failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to load issues"})),
        )
    })?;
    let tags = tags.unwrap_or_else(|e| {
        tracing::error!(error = %e, slug = %slug, "board_by_slug tags query failed");
        vec![]
    });
    let elapsed = start.elapsed();

    tracing::info!(
        slug = %slug,
        issue_count = issues.len(),
        tag_count = tags.len(),
        exclude_done,
        elapsed_ms = elapsed.as_millis() as u64,
        "board_by_slug"
    );

    Ok(Json(json!({
        "data": {
            "project": project,
            "issues": issues,
            "tags": tags,
        }
    })))
}

/// Resolve a public submit token to project info (no auth — public endpoint)
pub async fn resolve_public_token(
    State(pool): State<PgPool>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT slug, name FROM projects WHERE public_submit_token = $1 AND public_submit_enabled = true",
    )
    .bind(&token)
    .fetch_optional(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))))?;

    match row {
        Some((slug, name)) => Ok(Json(json!({ "slug": slug, "name": name, "token": token }))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Invalid or disabled public link"})),
        )),
    }
}

/// Delete a project — must belong to user's active org.
pub async fn remove(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<()>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let result = sqlx::query("DELETE FROM projects WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org_id)
        .execute(&pool)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?;

    if result.rows_affected() > 0 {
        crate::routes::webhooks::dispatch_event(
            pool.clone(),
            org_id.to_string(),
            Some(id),
            "project.deleted",
            serde_json::json!({"id": id.to_string()}),
        )
        .await;
        Ok(Json(ApiResponse::new(())))
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        ))
    }
}

pub async fn get_auto_assign_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<ProjectAutoAssignSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let settings = sqlx::query_as::<_, ProjectAutoAssignSettings>(
        r#"
        SELECT id AS project_id, auto_assign_mode, default_assignee_id
        FROM projects
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    match settings {
        Some(s) => Ok(Json(ApiResponse::new(s))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

pub async fn update_auto_assign_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateProjectAutoAssignSettings>,
) -> Result<Json<ApiResponse<ProjectAutoAssignSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    if !matches!(
        body.auto_assign_mode.as_str(),
        "off" | "default_assignee" | "round_robin"
    ) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid auto_assign_mode"})),
        ));
    }

    let settings = sqlx::query_as::<_, ProjectAutoAssignSettings>(
        r#"
        UPDATE projects
        SET auto_assign_mode = $3,
            default_assignee_id = $4
        WHERE id = $1 AND org_id = $2
        RETURNING id AS project_id, auto_assign_mode, default_assignee_id
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(&body.auto_assign_mode)
    .bind(&body.default_assignee_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    match settings {
        Some(s) => Ok(Json(ApiResponse::new(s))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

// ─── Chat notification settings ───────────────────────

/// Read what this project announces in chat.
pub async fn get_notification_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<ProjectNotificationSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    let settings = sqlx::query_as::<_, ProjectNotificationSettings>(
        r#"
        SELECT id AS project_id, notify_statuses, notify_comments, notify_issue_created
        FROM projects
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    match settings {
        Some(s) => Ok(Json(ApiResponse::new(s))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

/// Change what this project announces in chat.
///
/// Every field is optional and absent means "unchanged", so the settings screen
/// can toggle one switch without resending the rest and racing another tab.
pub async fn update_notification_settings(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<UpdateProjectNotificationSettings>,
) -> Result<Json<ApiResponse<ProjectNotificationSettings>>, (StatusCode, Json<serde_json::Value>)> {
    let owner_org = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org.as_str();

    // Validate requested status keys against *this project's* statuses, not the
    // core list: projects may define custom statuses, and a silently-ignored key
    // is the worst outcome here — the UI would show a notification enabled while
    // nothing ever fires.
    let normalized: Option<Vec<String>> = match body.notify_statuses {
        Some(ref requested) => {
            let project_statuses: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT statuses FROM projects WHERE id = $1 AND org_id = $2")
                    .bind(id)
                    .bind(org_id)
                    .fetch_optional(&pool)
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": e.to_string()})),
                        )
                    })?
                    .flatten();

            let known: Vec<String> = project_statuses
                .as_ref()
                .and_then(|s| s.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.get("key").and_then(|k| k.as_str()))
                        .map(|k| k.to_string())
                        .collect()
                })
                .unwrap_or_default();

            let unknown: Vec<&String> = requested.iter().filter(|k| !known.contains(k)).collect();
            if !unknown.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "Unknown status keys",
                        "unknown": unknown,
                        "hint": "notify_statuses holds status keys from this project's workflow, not labels.",
                        "valid": known,
                    })),
                ));
            }

            // De-duplicate: the same key twice would notify twice per transition.
            let mut seen: Vec<String> = Vec::with_capacity(requested.len());
            for key in requested {
                if !seen.contains(key) {
                    seen.push(key.clone());
                }
            }
            Some(seen)
        }
        None => None,
    };

    let settings = sqlx::query_as::<_, ProjectNotificationSettings>(
        r#"
        UPDATE projects
        SET notify_statuses = COALESCE($3, notify_statuses),
            notify_comments = COALESCE($4, notify_comments),
            notify_issue_created = COALESCE($5, notify_issue_created)
        WHERE id = $1 AND org_id = $2
        RETURNING id AS project_id, notify_statuses, notify_comments, notify_issue_created
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(normalized.map(serde_json::Value::from))
    .bind(body.notify_comments)
    .bind(body.notify_issue_created)
    .fetch_optional(&pool)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;

    match settings {
        Some(s) => Ok(Json(ApiResponse::new(s))),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        )),
    }
}

// ─── Custom workflow statuses ─────────────────────────

const CORE_STATUS_KEYS: &[&str] = &[
    "backlog",
    "todo",
    "in_progress",
    "not_ok",
    "in_review",
    "done",
    "cancelled",
];

#[allow(dead_code)]
const VALID_CATEGORIES: &[&str] = &[
    "backlog",
    "unstarted",
    "started",
    "completed",
    "canceled",
];

/// Categories a user-created (custom) status may use. Terminal (completed/canceled)
/// and backlog remain reserved for the immutable core anchors.
const CUSTOM_ALLOWED_CATEGORIES: &[&str] = &["unstarted", "started"];

/// Canonical (immutable) category for the core statuses.
fn core_category(key: &str) -> Option<&'static str> {
    match key {
        "backlog" => Some("backlog"),
        "todo" => Some("unstarted"),
        "in_progress" => Some("started"),
        "not_ok" => Some("started"),
        "in_review" => Some("started"),
        "done" => Some("completed"),
        "cancelled" => Some("canceled"),
        _ => None,
    }
}

fn is_valid_status_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 40
        && key
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .unwrap_or(false)
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn bad_request(msg: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
}

/// PUT /projects/{id}/statuses
///
/// Full-array replacement of a project's workflow statuses. Supports add, rename
/// (label), recolor, hide, reorder, and delete (with issue reassignment).
///
/// Rules:
///   * The core statuses must all be present; their key + category are immutable.
///   * Custom statuses can be added/removed; category must be a valid semantic group.
///   * Deleting a custom status reassigns its issues to `reassign[key]` if provided,
///     else the status immediately before it in the previous ordering, else the first.
pub async fn update_statuses(
    Extension(auth): Extension<AuthUser>,
    Extension(sse_tx): Extension<EventSender>,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<ApiResponse<Project>>, (StatusCode, Json<serde_json::Value>)> {
    // Owning org, checked against the caller's org and project scope.
    let owner_org_id = issue_scope::require_project(&pool, &auth, id).await?;
    let org_id = owner_org_id.as_str();

    // ── Load existing project (org-scoped) ───────────────
    let existing: Option<(serde_json::Value,)> =
        sqlx::query_as("SELECT statuses FROM projects WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(org_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": e.to_string() })),
                )
            })?;

    let (old_statuses,) = existing.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Project not found" })),
        )
    })?;

    let old_keys: Vec<String> = old_statuses
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("key").and_then(|k| k.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default();

    // ── Parse + validate incoming statuses ───────────────
    let incoming = body
        .get("statuses")
        .and_then(|v| v.as_array())
        .ok_or_else(|| bad_request("Body must contain a 'statuses' array"))?;

    if incoming.is_empty() {
        return Err(bad_request("statuses cannot be empty"));
    }

    let mut normalized: Vec<serde_json::Value> = Vec::with_capacity(incoming.len());
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for s in incoming {
        let key = s
            .get("key")
            .and_then(|v| v.as_str())
            .map(|k| k.trim().to_string())
            .ok_or_else(|| bad_request("Each status needs a 'key'"))?;

        if !is_valid_status_key(&key) {
            return Err(bad_request(format!(
                "Invalid status key '{}'. Use lowercase letters, digits, '_' or '-'.",
                key
            )));
        }
        if !seen.insert(key.clone()) {
            return Err(bad_request(format!("Duplicate status key '{}'", key)));
        }

        let label = s
            .get("label")
            .and_then(|v| v.as_str())
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .ok_or_else(|| bad_request(format!("Status '{}' needs a non-empty label", key)))?;

        let color = s
            .get("color")
            .and_then(|v| v.as_str())
            .filter(|c| !c.is_empty())
            .unwrap_or("#6b7280")
            .to_string();

        let hidden = s.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false);

        // Category: core statuses are forced to canonical; custom must be valid.
        let is_core = CORE_STATUS_KEYS.contains(&key.as_str());
        let category = if let Some(canon) = core_category(&key) {
            canon.to_string()
        } else {
            let cat = s
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("started");
            // Custom statuses are mid-flow only (non-terminal, non-backlog) so the
            // backlog/done/cancelled anchors stay the single source of truth for
            // terminal + triage logic. backlog/completed/canceled stay core-only.
            if !CUSTOM_ALLOWED_CATEGORIES.contains(&cat) {
                return Err(bad_request(format!(
                    "Invalid category '{}' for custom status '{}'. Custom statuses must be one of: {}",
                    cat,
                    key,
                    CUSTOM_ALLOWED_CATEGORIES.join(", ")
                )));
            }
            cat.to_string()
        };

        normalized.push(json!({
            "key": key,
            "label": label,
            "color": color,
            "hidden": hidden,
            "category": category,
            "core": is_core,
        }));
    }

    // ── All core statuses must be present ─────────────────
    for core in CORE_STATUS_KEYS {
        if !seen.contains(*core) {
            return Err(bad_request(format!(
                "Core status '{}' cannot be removed",
                core
            )));
        }
    }

    let new_keys: std::collections::HashSet<&str> =
        normalized.iter().filter_map(|s| s["key"].as_str()).collect();

    // ── Determine removed statuses + reassignment targets ─
    let reassign = body.get("reassign").and_then(|v| v.as_object());

    let mut tx = pool.begin().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    for (idx, old_key) in old_keys.iter().enumerate() {
        if new_keys.contains(old_key.as_str()) {
            continue;
        }
        // Resolve reassignment target for this removed status.
        let target: String = reassign
            .and_then(|m| m.get(old_key))
            .and_then(|v| v.as_str())
            .filter(|t| new_keys.contains(*t))
            .map(String::from)
            .or_else(|| {
                // previous status in old ordering that still exists
                old_keys[..idx]
                    .iter()
                    .rev()
                    .find(|k| new_keys.contains(k.as_str()))
                    .cloned()
            })
            .or_else(|| {
                // next status in old ordering that still exists
                old_keys[idx + 1..]
                    .iter()
                    .find(|k| new_keys.contains(k.as_str()))
                    .cloned()
            })
            .or_else(|| normalized.first().and_then(|s| s["key"].as_str().map(String::from)))
            .ok_or_else(|| bad_request("No valid status to reassign issues to"))?;

        sqlx::query("UPDATE issues SET status = $1, updated_at = now() WHERE project_id = $2 AND status = $3")
            .bind(&target)
            .bind(id)
            .bind(old_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": e.to_string() })),
                )
            })?;
    }

    // ── Persist new statuses ──────────────────────────────
    let new_statuses = serde_json::Value::Array(normalized);
    let project = sqlx::query_as::<_, Project>(
        "UPDATE projects SET statuses = $3 WHERE id = $1 AND org_id = $2 RETURNING *",
    )
    .bind(id)
    .bind(org_id)
    .bind(&new_statuses)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    // ── Re-sync denormalized status_category / status_label / status_color for
    //    all issues. Kept keys may have been renamed/recolored/re-categorized,
    //    and the BEFORE-UPDATE-OF-status trigger doesn't fire on a project edit. ──
    sqlx::query(
        r#"UPDATE issues i SET
             status_category = COALESCE(
               (SELECT s->>'category' FROM projects p, jsonb_array_elements(p.statuses) AS s
                  WHERE p.id = i.project_id AND s->>'key' = i.status LIMIT 1),
               i.status_category),
             status_label = COALESCE(
               (SELECT s->>'label' FROM projects p, jsonb_array_elements(p.statuses) AS s
                  WHERE p.id = i.project_id AND s->>'key' = i.status LIMIT 1),
               i.status_label),
             status_color = COALESCE(
               (SELECT s->>'color' FROM projects p, jsonb_array_elements(p.statuses) AS s
                  WHERE p.id = i.project_id AND s->>'key' = i.status LIMIT 1),
               i.status_color)
           WHERE i.project_id = $1"#,
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    tx.commit().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    // ── SSE broadcast: workflow statuses are project-level config, so every
    //    connected member in the org must refresh their board immediately.
    //    Payload carries id + slug so clients can target the exact board cache. ──
    broadcast_event(
        &sse_tx,
        org_id,
        Some(project.id),
        "project.updated",
        &json!({
            "id": project.id,
            "project_id": project.id,
            "slug": project.slug,
            "statuses": project.statuses,
        })
        .to_string(),
    );

    Ok(Json(ApiResponse::new(project)))
}
