use axum::{
    extract::{Extension, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::middleware::AuthUser;
use crate::routes::issues::fetch_user_org_ids;

// ─── Clerk Org Cache ──────────────────────────────────

const ORG_CACHE_TTL: Duration = Duration::from_secs(300); // 5 min

#[derive(Clone)]
struct CachedOrg {
    name: String,
    slug: String,
    image_url: Option<String>,
    fetched_at: Instant,
}

static ORG_CACHE: OnceLock<RwLock<HashMap<String, CachedOrg>>> = OnceLock::new();

fn org_cache() -> &'static RwLock<HashMap<String, CachedOrg>> {
    ORG_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Deserialize)]
struct ClerkOrgResponse {
    name: String,
    slug: String,
    image_url: Option<String>,
}

async fn fetch_org_metadata(org_id: &str) -> Option<(String, String, Option<String>)> {
    // Check cache first
    {
        let cache = org_cache().read().await;
        if let Some(entry) = cache.get(org_id) {
            if entry.fetched_at.elapsed() < ORG_CACHE_TTL {
                return Some((
                    entry.name.clone(),
                    entry.slug.clone(),
                    entry.image_url.clone(),
                ));
            }
        }
    }

    let secret = std::env::var("CLERK_SECRET_KEY").ok()?;
    let url = format!("https://api.clerk.com/v1/organizations/{}", org_id);

    let resp = reqwest::Client::new()
        .get(&url)
        .bearer_auth(&secret)
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        tracing::warn!("Clerk org fetch failed for {}: {}", org_id, resp.status());
        return None;
    }

    let data: ClerkOrgResponse = resp.json().await.ok()?;
    let result = (data.name.clone(), data.slug.clone(), data.image_url.clone());

    // Update cache
    {
        let mut cache = org_cache().write().await;
        cache.insert(
            org_id.to_string(),
            CachedOrg {
                name: data.name,
                slug: data.slug,
                image_url: data.image_url,
                fetched_at: Instant::now(),
            },
        );
    }

    Some(result)
}

// ─── SQL Row Types ────────────────────────────────────

#[derive(sqlx::FromRow)]
struct ProjectStatusRow {
    id: Uuid,
    org_id: String,
    name: String,
    slug: String,
    prefix: String,
    description: Option<String>,
    backlog: i64,
    todo: i64,
    in_progress: i64,
    not_ok: i64,
    in_review: i64,
    done: i64,
    cancelled: i64,
    /// Issues whose `status` is not one of the seven core keys (legacy custom
    /// statuses). Counted so `total_issues` always equals the sum of the
    /// per-status buckets and the dashboard can never show a phantom total.
    other: i64,
    total_issues: i64,
}

/// Aggregate for the dashboard's client-wait card: how many issues sit in
/// `in_review`, the median age of that queue, and how many crossed 14 days.
#[derive(sqlx::FromRow)]
struct ClientWaitRow {
    waiting_count: i64,
    median_days: Option<f64>,
    stuck_count: i64,
}

/// Per-project flow metrics, aligned on the Kanban Guide (2025.5) definitions.
///
/// Two metrics, deliberately different in nature and *not* interchangeable:
/// - **Cycle time** (lagging): finished items only, so it needs a time window.
/// - **Work item age** (leading): live unfinished items, measured to `now()`, so a
///   window makes no sense — an item started 200 days ago is 200 days old whatever
///   window you pick. Windowing it would silently hide the worst offenders.
///
/// Percentiles, not means: cycle-time distributions in knowledge work are long-tailed
/// (one issue here sat 190 days), so a mean reads ~3x the typical case. p85 is the
/// headline because it is the Service Level Expectation — "85% of tickets land within
/// X days" — and p50 rides along as the typical case.
#[derive(sqlx::FromRow)]
struct ProjectFlowRow {
    project_id: Uuid,
    /// Cycle time p50 / p85 in days, over the selected window.
    cycle_p50: Option<f64>,
    cycle_p85: Option<f64>,
    cycle_sample: i64,
    /// Age of the live review queue, p50 / p85 in days.
    age_p50: Option<f64>,
    age_p85: Option<f64>,
    age_sample: i64,
    /// Live items already older than this project's own cycle-time p85, i.e. past the
    /// SLE they were expected to meet. Self-calibrating: no hardcoded "14 days".
    at_risk: i64,
}

#[derive(sqlx::FromRow)]
struct AssigneeRow {
    project_id: Uuid,
    assignee_id: String,
}

#[derive(sqlx::FromRow)]
struct DailyCount {
    date: NaiveDate,
    count: i64,
}

#[derive(sqlx::FromRow)]
struct DailyActivityRow {
    activity_date: NaiveDate,
    total_actions: i32,
}

#[derive(sqlx::FromRow)]
struct UserActivityRow {
    current_streak: i32,
    best_week_count: i32,
}

#[derive(sqlx::FromRow)]
struct BreakdownRow {
    ic: i64,
    ix: i64,
    co: i64,
    sc: i64,
    up: i64,
    gh: i64,
}

#[derive(sqlx::FromRow)]
struct ProjectActivityRow {
    project_id: Uuid,
    name: String,
    prefix: String,
    actions: i64,
}

#[derive(sqlx::FromRow)]
struct ProjectTemporalRow {
    project_id: Uuid,
    created_week: i64,
    created_month: i64,
    closed_week: i64,
    closed_month: i64,
    /// Counts over the single dashboard window (see `resolve_window`). Every windowed
    /// metric on the screen shares this window so the flow ratio and the cycle time
    /// cannot describe two different periods while sitting side by side.
    created_window: i64,
    closed_window: i64,
    /// Most recent issue touch on the project. Used by the dashboard table as the
    /// tiebreaker when several projects share the same count in the sorted column,
    /// so equal rows fall in "most recently active first" order.
    last_activity_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct ContribRow {
    user_id: String,
    user_name: Option<String>,
    actions: i64,
}

#[derive(sqlx::FromRow)]
struct AssignedRow {
    id: Uuid,
    org_id: String,
    display_id: String,
    title: String,
    status: String,
    priority: Option<String>,
    project_prefix: String,
}

#[derive(sqlx::FromRow)]
#[allow(dead_code)] // org_id/project_id required by SELECT * but not surfaced in response
struct ActivityRow {
    id: Uuid,
    org_id: String,
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    user_id: String,
    user_name: Option<String>,
    action: String,
    field: Option<String>,
    old_value: Option<String>,
    new_value: Option<String>,
    metadata: serde_json::Value,
    created_at: chrono::DateTime<Utc>,
    issue_title: Option<String>,
    issue_display_id: Option<String>,
}

// ─── GET /dashboard/summary ───────────────────────────

/// Rolling window for every windowed metric on the dashboard, in days.
/// One knob for the whole screen: mixing a 14-day flow ratio with a 90-day cycle
/// time made two columns look comparable when they measured different periods.
#[derive(Deserialize)]
pub struct SummaryParams {
    window: Option<i64>,
}

/// Allowed windows. 14 = sprint, 30 = month, 90 = quarter. Anything else falls back
/// to the default so a hand-edited query string cannot produce a meaningless window.
fn resolve_window(requested: Option<i64>) -> i64 {
    match requested {
        Some(14) => 14,
        Some(90) => 90,
        _ => 30,
    }
}

pub async fn summary(
    Extension(auth): Extension<AuthUser>,
    Extension(_s3): Extension<Option<std::sync::Arc<crate::s3::S3State>>>,
    State(pool): State<PgPool>,
    Query(params): Query<SummaryParams>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // Spans every project of the org: refused to a project-limited key (BAA-36).
    crate::routes::issue_scope::require_org_wide(&auth)?;
    // TODO(s3): rewrite description here — current response surfaces only issue titles,
    // project descriptions, and activity metadata, none of which carry markdown bodies
    // with `s3://baaton-uploads/` markers today. Add a rewrite pass if that changes.
    let active_org_id = auth.org_id.clone().unwrap_or_default();

    let all_org_ids: Vec<String> = if auth.user_id.starts_with("apikey:") {
        if auth.scoped_org_ids.is_empty() {
            if active_org_id.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Organization required"})),
                ));
            }
            vec![active_org_id.clone()]
        } else {
            auth.scoped_org_ids.clone()
        }
    } else {
        match fetch_user_org_ids(&pool, &auth.user_id).await {
            Ok(mut orgs) => {
                if !orgs.contains(&active_org_id) && !active_org_id.is_empty() {
                    orgs.push(active_org_id.clone());
                }
                orgs
            }
            Err(e) => {
                tracing::warn!("fetch_user_org_ids failed: {}", e);
                if active_org_id.is_empty() {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "Organization required"})),
                    ));
                }
                vec![active_org_id.clone()]
            }
        }
    };

    let today = Utc::now().date_naive();
    let week_start = today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64);
    let thirty_days_ago = today - chrono::Duration::days(30);
    let since_30d = Utc::now() - chrono::Duration::days(30);
    let hm_since = today - chrono::Duration::days(365);
    // Single window driving every windowed metric: created, closed, ratio, cycle time.
    // Work item age is deliberately NOT windowed (see ProjectFlowRow).
    let window_days = resolve_window(params.window);
    let window_start = Utc::now() - chrono::Duration::days(window_days);
    let window_start_date = today - chrono::Duration::days(window_days);

    // 2. Run ALL queries in parallel
    let (
        projects_result,
        assignees_result,
        created_result,
        closed_result,
        avg_hours_result,
        active_issues_result,
        client_wait_result,
        personal_week_result,
        personal_today_result,
        personal_v7_result,
        personal_v30_result,
        streak_result,
        personal_bd_result,
        org_week_result,
        org_today_result,
        org_v7_result,
        org_bd_result,
        proj_activity_result,
        contribs_result,
        assigned_result,
        recent_activity_result,
        personal_heatmap_result,
        org_heatmap_result,
        project_temporal_result,
        project_flow_result,
    ) = tokio::join!(
        // a) Projects with status counts
        sqlx::query_as::<_, ProjectStatusRow>(
            r#"SELECT p.id, p.org_id, p.name, p.slug, p.prefix, p.description,
                   COUNT(*) FILTER (WHERE i.status = 'backlog')::bigint AS backlog,
                   COUNT(*) FILTER (WHERE i.status = 'todo')::bigint AS todo,
                   COUNT(*) FILTER (WHERE i.status = 'in_progress')::bigint AS in_progress,
                   COUNT(*) FILTER (WHERE i.status = 'not_ok')::bigint AS not_ok,
                   COUNT(*) FILTER (WHERE i.status = 'in_review')::bigint AS in_review,
                   COUNT(*) FILTER (WHERE i.status = 'done')::bigint AS done,
                   COUNT(*) FILTER (WHERE i.status = 'cancelled')::bigint AS cancelled,
                   COUNT(i.id) FILTER (
                       WHERE i.status NOT IN ('backlog','todo','in_progress','not_ok','in_review','done','cancelled')
                   )::bigint AS other,
                   COUNT(i.id)::bigint AS total_issues
               FROM projects p
               -- The join carries the SAME visibility predicate as the project board
               -- (`board_by_slug`, default include_archived/include_snoozed = false).
               -- Without it the dashboard advertised counts the board refuses to show:
               -- one archived `backlog` issue on sextan-assist rendered as "1 Backlog"
               -- on the dashboard and an empty Backlog column on the board.
               LEFT JOIN issues i ON i.project_id = p.id
                   AND i.archived = false
                   AND (i.snoozed_until IS NULL OR i.snoozed_until <= CURRENT_DATE)
               WHERE p.org_id = ANY($1)
               GROUP BY p.id
               ORDER BY p.created_at DESC"#
        ).bind(&all_org_ids).fetch_all(&pool),

        // b) Assignees per project
        sqlx::query_as::<_, AssigneeRow>(
            r#"SELECT DISTINCT i.project_id, a AS assignee_id
               FROM issues i, UNNEST(i.assignee_ids) AS a
               WHERE i.project_id IN (SELECT id FROM projects WHERE org_id = ANY($1))
               AND a != ''"#
        ).bind(&all_org_ids).fetch_all(&pool),

        // c) Metrics: created per day (30d, cross-org)
        sqlx::query_as::<_, DailyCount>(
            r#"SELECT i.created_at::date AS date, COUNT(*)::bigint AS count
               FROM issues i JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1) AND i.created_at >= $2
               GROUP BY i.created_at::date ORDER BY date ASC"#
        ).bind(&all_org_ids).bind(since_30d).fetch_all(&pool),

        // d) Metrics: closed per day
        sqlx::query_as::<_, DailyCount>(
            r#"SELECT i.closed_at::date AS date, COUNT(*)::bigint AS count
               FROM issues i JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1) AND i.closed_at IS NOT NULL AND i.closed_at >= $2
               GROUP BY i.closed_at::date ORDER BY date ASC"#
        ).bind(&all_org_ids).bind(since_30d).fetch_all(&pool),

        // e) Avg resolution hours
        sqlx::query_scalar::<_, Option<f64>>(
            r#"SELECT AVG(EXTRACT(EPOCH FROM (i.closed_at - i.created_at)) / 3600)
               FROM issues i JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1) AND i.closed_at IS NOT NULL AND i.closed_at >= $2"#
        ).bind(&all_org_ids).bind(since_30d).fetch_optional(&pool),

        // f) Active issues count
        sqlx::query_scalar::<_, i64>(
            r#"SELECT COUNT(*) FROM issues i JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1) AND i.status_category NOT IN ('completed', 'canceled')
                 AND i.archived = false"#
        ).bind(&all_org_ids).fetch_one(&pool),

        // f2) Client wait: how long issues have been parked in `in_review`.
        // `in_review` means "waiting on the client", so this is the single number
        // that explains the board: dev turnaround is hours, client review is weeks.
        // Age runs from the last status change into the current status (activity_log),
        // falling back to `created_at` for rows with no recorded transition.
        // Median, not mean: the distribution has a long tail (one issue sat 190 days)
        // and the mean reads ~3x the median, which would misstate the typical wait.
        sqlx::query_as::<_, ClientWaitRow>(
            r#"WITH last_change AS (
                   SELECT DISTINCT ON (al.issue_id) al.issue_id, al.created_at AS entered_at
                   FROM activity_log al
                   WHERE al.action = 'status_changed' AND al.issue_id IS NOT NULL
                     AND al.new_value IS NOT NULL
                   ORDER BY al.issue_id, al.created_at DESC
               ),
               waiting AS (
                   SELECT EXTRACT(EPOCH FROM (now() - COALESCE(lc.entered_at, i.created_at))) / 86400.0 AS age_days
                   FROM issues i
                   JOIN projects p ON p.id = i.project_id
                   LEFT JOIN last_change lc ON lc.issue_id = i.id
                   WHERE p.org_id = ANY($1)
                     AND i.status = 'in_review'
                     AND i.archived = false
                     AND (i.snoozed_until IS NULL OR i.snoozed_until <= CURRENT_DATE)
               )
               SELECT COUNT(*)::bigint                                        AS waiting_count,
                      percentile_cont(0.5) WITHIN GROUP (ORDER BY age_days)   AS median_days,
                      COUNT(*) FILTER (WHERE age_days > 14)::bigint           AS stuck_count
               FROM waiting"#
        ).bind(&all_org_ids).fetch_one(&pool),

        // g) Personal: this week
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE user_id = $1 AND activity_date >= $2"
        ).bind(&auth.user_id).bind(week_start).fetch_one(&pool),

        // h) Personal: today
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE user_id = $1 AND activity_date = $2"
        ).bind(&auth.user_id).bind(today).fetch_one(&pool),

        // i) Personal velocity 7d
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE user_id = $1 AND activity_date >= $2"
        ).bind(&auth.user_id).bind(today - chrono::Duration::days(7)).fetch_one(&pool),

        // j) Personal velocity 30d
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE user_id = $1 AND activity_date >= $2"
        ).bind(&auth.user_id).bind(thirty_days_ago).fetch_one(&pool),

        // k) Streak
        sqlx::query_as::<_, UserActivityRow>(
            "SELECT COALESCE(MAX(current_streak),0) AS current_streak, COALESCE(MAX(best_week_count),0) AS best_week_count
             FROM user_activity WHERE user_id = $1"
        ).bind(&auth.user_id).fetch_optional(&pool),

        // l) Personal breakdown
        sqlx::query_as::<_, BreakdownRow>(
            "SELECT COALESCE(SUM(issues_created),0) AS ic, COALESCE(SUM(issues_closed),0) AS ix,
                    COALESCE(SUM(comments_posted),0) AS co, COALESCE(SUM(status_changes),0) AS sc,
                    COALESCE(SUM(updates),0) AS up, COALESCE(SUM(github_actions),0) AS gh
             FROM user_daily_activity WHERE user_id = $1 AND activity_date >= $2"
        ).bind(&auth.user_id).bind(week_start).fetch_optional(&pool),

        // m) Org: this week
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE org_id = ANY($1) AND activity_date >= $2"
        ).bind(&all_org_ids).bind(week_start).fetch_one(&pool),

        // n) Org: today
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE org_id = ANY($1) AND activity_date = $2"
        ).bind(&all_org_ids).bind(today).fetch_one(&pool),

        // o) Org velocity 7d
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(SUM(total_actions), 0) FROM user_daily_activity WHERE org_id = ANY($1) AND activity_date >= $2"
        ).bind(&all_org_ids).bind(today - chrono::Duration::days(7)).fetch_one(&pool),

        // p) Org breakdown
        sqlx::query_as::<_, BreakdownRow>(
            "SELECT COALESCE(SUM(issues_created),0) AS ic, COALESCE(SUM(issues_closed),0) AS ix,
                    COALESCE(SUM(comments_posted),0) AS co, COALESCE(SUM(status_changes),0) AS sc,
                    COALESCE(SUM(updates),0) AS up, COALESCE(SUM(github_actions),0) AS gh
             FROM user_daily_activity WHERE org_id = ANY($1) AND activity_date >= $2"
        ).bind(&all_org_ids).bind(week_start).fetch_optional(&pool),

        // q) Projects activity (30d)
        sqlx::query_as::<_, ProjectActivityRow>(
            "SELECT p.id AS project_id, p.name, p.prefix, COUNT(a.id)::bigint AS actions
             FROM projects p LEFT JOIN activity_log a ON a.project_id = p.id AND a.created_at >= $2
             WHERE p.org_id = ANY($1)
             GROUP BY p.id, p.name, p.prefix ORDER BY actions DESC"
        ).bind(&all_org_ids).bind(thirty_days_ago).fetch_all(&pool),

        // r) Contributors (this week, all orgs)
        sqlx::query_as::<_, ContribRow>(
            "SELECT d.user_id, MAX(a.user_name) AS user_name, SUM(d.total_actions)::bigint AS actions
             FROM user_daily_activity d
             LEFT JOIN LATERAL (
               SELECT user_name FROM activity_log WHERE user_id = d.user_id AND org_id = ANY($1) LIMIT 1
             ) a ON true
             WHERE d.org_id = ANY($1) AND d.activity_date >= $2
             GROUP BY d.user_id ORDER BY actions DESC LIMIT 10"
        ).bind(&all_org_ids).bind(week_start).fetch_all(&pool),

        // s) Assigned to user (cross-org)
        sqlx::query_as::<_, AssignedRow>(
            r#"SELECT i.id, p.org_id, i.display_id, i.title, i.status, i.priority, p.prefix AS project_prefix
               FROM issues i JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1) AND $2 = ANY(i.assignee_ids)
                 AND i.status_category NOT IN ('completed', 'canceled')
               ORDER BY CASE i.priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2 WHEN 'low' THEN 3 ELSE 4 END,
                        i.created_at DESC
               LIMIT 20"#
        ).bind(&all_org_ids).bind(&auth.user_id).fetch_all(&pool),

        // t) Recent activity (cross-org, limit 15)
        sqlx::query_as::<_, ActivityRow>(
            r#"SELECT al.id, COALESCE(al.org_id, p.org_id) AS org_id, al.project_id, al.issue_id, al.user_id, al.user_name,
                      al.action, al.field, al.old_value, al.new_value, al.metadata, al.created_at,
                      i.title AS issue_title, i.display_id AS issue_display_id
               FROM activity_log al
               LEFT JOIN issues i ON i.id = al.issue_id
               LEFT JOIN projects p ON p.id = COALESCE(al.project_id, i.project_id)
               WHERE p.org_id = ANY($1)
               ORDER BY al.created_at DESC
               LIMIT 15"#
        ).bind(&all_org_ids).fetch_all(&pool),

        // u) Personal heatmap (365d)
        sqlx::query_as::<_, DailyActivityRow>(
            "SELECT activity_date, SUM(total_actions)::int AS total_actions
             FROM user_daily_activity WHERE user_id = $1 AND activity_date >= $2
             GROUP BY activity_date ORDER BY activity_date ASC"
        ).bind(&auth.user_id).bind(hm_since).fetch_all(&pool),

        // v) Org heatmap (365d)
        sqlx::query_as::<_, DailyActivityRow>(
            "SELECT activity_date, SUM(total_actions)::int AS total_actions
             FROM user_daily_activity WHERE org_id = ANY($1) AND activity_date >= $2
             GROUP BY activity_date ORDER BY activity_date ASC"
        ).bind(&all_org_ids).bind(hm_since).fetch_all(&pool),

        // w) Per-project temporal metrics (created this week/month, closed this week/month)
        // `closed` = reached a terminal category (done/cancelled). `in_review` used to be
        // counted as closed here, which inflated throughput: an issue parked 190 days in
        // review was reported as delivered work. Review is wait time, not output.
        // `closed_at` is only populated on part of the historical rows, so fall back to
        // `updated_at` for terminal issues that predate the column being filled.
        sqlx::query_as::<_, ProjectTemporalRow>(
            r#"SELECT i.project_id,
                   COUNT(*) FILTER (WHERE i.created_at >= $2)::bigint AS created_week,
                   COUNT(*) FILTER (WHERE i.created_at >= $3)::bigint AS created_month,
                   COUNT(*) FILTER (WHERE i.status IN ('done', 'cancelled') AND COALESCE(i.closed_at, i.updated_at) >= $2)::bigint AS closed_week,
                   COUNT(*) FILTER (WHERE i.status IN ('done', 'cancelled') AND COALESCE(i.closed_at, i.updated_at) >= $3)::bigint AS closed_month,
                   COUNT(*) FILTER (WHERE i.created_at >= $4)::bigint AS created_window,
                   COUNT(*) FILTER (WHERE i.status IN ('done', 'cancelled') AND COALESCE(i.closed_at, i.updated_at) >= $4)::bigint AS closed_window,
                   MAX(GREATEST(i.created_at, i.updated_at)) AS last_activity_at
               FROM issues i
               JOIN projects p ON p.id = i.project_id
               WHERE p.org_id = ANY($1)
                 AND i.archived = false
               GROUP BY i.project_id"#
        ).bind(&all_org_ids).bind(week_start).bind(thirty_days_ago).bind(window_start_date).fetch_all(&pool),

        // x) Per-project flow metrics, Kanban Guide (2025.5) definitions.
        //
        // Cycle time (lagging): finished items only, windowed. "Finished" = first
        // transition to a terminal-or-review status, `closed_at` as fallback for rows
        // predating the activity log. Reported as p50 + p85: p85 is the Service Level
        // Expectation ("85% of tickets land within X days"), the number Vacanti's flow
        // work uses instead of a mean, because these distributions are long-tailed and
        // a mean reads ~3x the typical case.
        //
        // Work item age (leading): live `in_review` items, measured to now(). NOT
        // windowed on purpose — an item started 200 days ago is 200 days old under any
        // window, and filtering it out would hide exactly the items that need action.
        //
        // at_risk compares each live item against this project's own cycle p85, so the
        // threshold self-calibrates per project instead of a hardcoded 14 days.
        sqlx::query_as::<_, ProjectFlowRow>(
            r#"WITH finished AS (
                   SELECT DISTINCT ON (al.issue_id) al.issue_id, al.created_at AS at
                   FROM activity_log al
                   WHERE al.action = 'status_changed' AND al.issue_id IS NOT NULL
                     AND al.new_value IN ('in_review', 'done', 'cancelled')
                   ORDER BY al.issue_id, al.created_at ASC
               ),
               cycle AS (
                   SELECT i.project_id,
                          EXTRACT(EPOCH FROM (COALESCE(f.at, i.closed_at) - i.created_at)) / 86400.0 AS days
                   FROM issues i
                   JOIN projects p ON p.id = i.project_id
                   LEFT JOIN finished f ON f.issue_id = i.id
                   WHERE p.org_id = ANY($1)
                     AND i.archived = false
                     AND COALESCE(f.at, i.closed_at) IS NOT NULL
                     AND COALESCE(f.at, i.closed_at) >= $2
                     AND COALESCE(f.at, i.closed_at) > i.created_at
               ),
               cycle_agg AS (
                   SELECT project_id,
                          percentile_cont(0.5)  WITHIN GROUP (ORDER BY days) AS cycle_p50,
                          percentile_cont(0.85) WITHIN GROUP (ORDER BY days) AS cycle_p85,
                          COUNT(*)::bigint                                   AS cycle_sample
                   FROM cycle GROUP BY project_id
               ),
               last_change AS (
                   SELECT DISTINCT ON (al.issue_id) al.issue_id, al.created_at AS entered_at
                   FROM activity_log al
                   WHERE al.action = 'status_changed' AND al.issue_id IS NOT NULL
                     AND al.new_value IS NOT NULL
                   ORDER BY al.issue_id, al.created_at DESC
               ),
               live AS (
                   SELECT i.project_id,
                          EXTRACT(EPOCH FROM (now() - COALESCE(lc.entered_at, i.created_at))) / 86400.0 AS days
                   FROM issues i
                   JOIN projects p ON p.id = i.project_id
                   LEFT JOIN last_change lc ON lc.issue_id = i.id
                   WHERE p.org_id = ANY($1)
                     AND i.status = 'in_review'
                     AND i.archived = false
                     AND (i.snoozed_until IS NULL OR i.snoozed_until <= CURRENT_DATE)
               ),
               age_agg AS (
                   SELECT project_id,
                          percentile_cont(0.5)  WITHIN GROUP (ORDER BY days) AS age_p50,
                          percentile_cont(0.85) WITHIN GROUP (ORDER BY days) AS age_p85,
                          COUNT(*)::bigint                                   AS age_sample
                   FROM live GROUP BY project_id
               ),
               risk AS (
                   SELECT l.project_id, COUNT(*)::bigint AS at_risk
                   FROM live l
                   JOIN cycle_agg c ON c.project_id = l.project_id
                   WHERE c.cycle_p85 IS NOT NULL AND l.days > c.cycle_p85
                   GROUP BY l.project_id
               )
               SELECT COALESCE(c.project_id, a.project_id)      AS project_id,
                      c.cycle_p50, c.cycle_p85,
                      COALESCE(c.cycle_sample, 0)               AS cycle_sample,
                      a.age_p50, a.age_p85,
                      COALESCE(a.age_sample, 0)                 AS age_sample,
                      COALESCE(r.at_risk, 0)                    AS at_risk
               FROM cycle_agg c
               FULL OUTER JOIN age_agg a ON a.project_id = c.project_id
               LEFT JOIN risk r ON r.project_id = COALESCE(c.project_id, a.project_id)"#
        ).bind(&all_org_ids).bind(window_start).fetch_all(&pool),
    );

    // 3. Unwrap results (with defaults on error)
    let projects = projects_result.unwrap_or_default();
    let assignees = assignees_result.unwrap_or_default();
    let created = created_result.unwrap_or_default();
    let closed = closed_result.unwrap_or_default();
    let avg_hours = avg_hours_result.ok().flatten().flatten();
    let active_issues = active_issues_result.unwrap_or(0);
    let client_wait = client_wait_result.ok();
    let personal_week = personal_week_result.unwrap_or(0);
    let personal_today = personal_today_result.unwrap_or(0);
    let pv7_total = personal_v7_result.unwrap_or(0);
    let pv30_total = personal_v30_result.unwrap_or(0);
    let streak = streak_result.ok().flatten();
    let personal_bd = personal_bd_result.ok().flatten();
    let org_week = org_week_result.unwrap_or(0);
    let org_today = org_today_result.unwrap_or(0);
    let ov7_total = org_v7_result.unwrap_or(0);
    let org_bd = org_bd_result.ok().flatten();
    let proj_activity = proj_activity_result.unwrap_or_default();
    let contribs = contribs_result.unwrap_or_default();
    let assigned = assigned_result.unwrap_or_default();
    let recent_activity = recent_activity_result.unwrap_or_default();
    let personal_heatmap = personal_heatmap_result.unwrap_or_default();
    let org_heatmap = org_heatmap_result.unwrap_or_default();
    let project_temporal = project_temporal_result.unwrap_or_default();
    let project_flow = project_flow_result.unwrap_or_default();

    let project_flow_map: HashMap<Uuid, &ProjectFlowRow> = project_flow
        .iter()
        .map(|r| (r.project_id, r))
        .collect();

    // Build project temporal map: project_id -> (created_week, created_month, closed_week)

    let project_temporal_map: HashMap<Uuid, &ProjectTemporalRow> = project_temporal
        .iter()
        .map(|r| (r.project_id, r))
        .collect();

    // 4. Build assignees map: project_id -> Vec<String>
    let mut assignees_map: HashMap<Uuid, Vec<String>> = HashMap::new();
    for a in &assignees {
        assignees_map
            .entry(a.project_id)
            .or_default()
            .push(a.assignee_id.clone());
    }

    // 5. Group projects by org_id
    let mut projects_by_org: HashMap<String, Vec<&ProjectStatusRow>> = HashMap::new();
    for p in &projects {
        projects_by_org.entry(p.org_id.clone()).or_default().push(p);
    }

    // 6. Fetch org metadata (parallel, cached)
    let org_metadata_futures: Vec<_> = all_org_ids
        .iter()
        .map(|oid| {
            let oid = oid.clone();
            async move {
                let meta = fetch_org_metadata(&oid).await;
                (oid, meta)
            }
        })
        .collect();
    let org_metadata_results = futures::future::join_all(org_metadata_futures).await;

    // 7. Build orgs array
    let orgs_json: Vec<serde_json::Value> = org_metadata_results
        .into_iter()
        .map(|(oid, meta)| {
            let (name, slug, image_url) = meta.unwrap_or_else(|| (oid.clone(), oid.clone(), None));
            let org_projects = projects_by_org.get(&oid).cloned().unwrap_or_default();
            let projects_json: Vec<serde_json::Value> = org_projects
                .iter()
                .map(|p| {
                    let proj_assignees = assignees_map.get(&p.id).cloned().unwrap_or_default();
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "slug": p.slug,
                        "prefix": p.prefix,
                        "description": p.description,
                        "status_counts": {
                            "backlog": p.backlog,
                            "todo": p.todo,
                            "in_progress": p.in_progress,
                            "not_ok": p.not_ok,
                            "in_review": p.in_review,
                            "done": p.done,
                            "cancelled": p.cancelled,
                            "other": p.other,
                        },
                        "total_issues": p.total_issues,
                        "created_this_week": project_temporal_map.get(&p.id).map(|t| t.created_week).unwrap_or(0),
                        "created_this_month": project_temporal_map.get(&p.id).map(|t| t.created_month).unwrap_or(0),
                        "closed_this_week": project_temporal_map.get(&p.id).map(|t| t.closed_week).unwrap_or(0),
                        "closed_this_month": project_temporal_map.get(&p.id).map(|t| t.closed_month).unwrap_or(0),
                        "created_window": project_temporal_map.get(&p.id).map(|t| t.created_window).unwrap_or(0),
                        "closed_window": project_temporal_map.get(&p.id).map(|t| t.closed_window).unwrap_or(0),
                        "last_activity_at": project_temporal_map.get(&p.id).and_then(|t| t.last_activity_at).map(|d| d.to_rfc3339()),
                        "cycle_p50": project_flow_map.get(&p.id).and_then(|r| r.cycle_p50),
                        "cycle_p85": project_flow_map.get(&p.id).and_then(|r| r.cycle_p85),
                        "cycle_sample": project_flow_map.get(&p.id).map(|r| r.cycle_sample).unwrap_or(0),
                        "age_p50": project_flow_map.get(&p.id).and_then(|r| r.age_p50),
                        "age_p85": project_flow_map.get(&p.id).and_then(|r| r.age_p85),
                        "age_sample": project_flow_map.get(&p.id).map(|r| r.age_sample).unwrap_or(0),
                        "at_risk": project_flow_map.get(&p.id).map(|r| r.at_risk).unwrap_or(0),
                        "assignees": proj_assignees,
                    })
                })
                .collect();

            json!({
                "id": oid,
                "name": name,
                "slug": slug,
                "image_url": image_url,
                "is_active": oid == active_org_id,
                "projects": projects_json,
            })
        })
        .collect();

    // 8. Velocities
    let pv7 = pv7_total as f64 / 7.0;
    let pv30 = pv30_total as f64 / 30.0;
    let ov7 = ov7_total as f64 / 7.0;
    let velocity_trend = if pv7 > pv30 * 1.1 {
        "up"
    } else if pv7 < pv30 * 0.9 {
        "down"
    } else {
        "stable"
    };

    let (streak_val, best_week) = match &streak {
        Some(s) => (s.current_streak, s.best_week_count),
        None => (0, 0),
    };
    let goal = if best_week > 0 && personal_week < best_week as i64 {
        Some(best_week as i64 - personal_week)
    } else {
        None
    };

    fn bd_json(b: &Option<BreakdownRow>) -> serde_json::Value {
        json!({
            "issues_created": b.as_ref().map(|x| x.ic).unwrap_or(0),
            "issues_closed": b.as_ref().map(|x| x.ix).unwrap_or(0),
            "comments": b.as_ref().map(|x| x.co).unwrap_or(0),
            "status_changes": b.as_ref().map(|x| x.sc).unwrap_or(0),
            "updates": b.as_ref().map(|x| x.up).unwrap_or(0),
            "github": b.as_ref().map(|x| x.gh).unwrap_or(0),
        })
    }

    Ok(Json(json!({
        "data": {
            "orgs": orgs_json,
            "metrics": {
                "issues_created": created.iter().map(|r| json!({"date": r.date.to_string(), "count": r.count})).collect::<Vec<_>>(),
                "issues_closed": closed.iter().map(|r| json!({"date": r.date.to_string(), "count": r.count})).collect::<Vec<_>>(),
                "avg_resolution_hours": avg_hours.map(|h| (h * 10.0).round() / 10.0),
                "active_issues": active_issues,
                // Single flow number surfaced on the board: the client-review queue.
                "client_wait": client_wait.as_ref().map(|w| json!({
                    "waiting": w.waiting_count,
                    "median_days": w.median_days.map(|d| (d * 10.0).round() / 10.0),
                    "stuck": w.stuck_count,
                })),
                "period_days": 30,
            },
            "personal": {
                "velocity_7d": (pv7 * 100.0).round() / 100.0,
                "velocity_30d": (pv30 * 100.0).round() / 100.0,
                "velocity_trend": velocity_trend,
                "this_week": personal_week,
                "today": personal_today,
                "streak": streak_val,
                "best_week": best_week,
                "goal": goal,
                "breakdown": bd_json(&personal_bd),
                "heatmap": personal_heatmap.iter().map(|r| json!({"date": r.activity_date.to_string(), "count": r.total_actions})).collect::<Vec<_>>(),
            },
            "org_activity": {
                "velocity_7d": (ov7 * 100.0).round() / 100.0,
                "this_week": org_week,
                "today": org_today,
                "breakdown": bd_json(&org_bd),
                "heatmap": org_heatmap.iter().map(|r| json!({"date": r.activity_date.to_string(), "count": r.total_actions})).collect::<Vec<_>>(),
            },
            "projects_activity": proj_activity.iter().map(|p| json!({
                "id": p.project_id,
                "name": p.name,
                "prefix": p.prefix,
                "actions_30d": p.actions,
            })).collect::<Vec<_>>(),
            "contributors": contribs.iter().map(|c| json!({
                "user_id": c.user_id,
                "name": c.user_name.as_deref().unwrap_or("Agent"),
                "actions": c.actions,
                "is_agent": c.user_id.starts_with("apikey:") || c.user_id.starts_with("github:"),
            })).collect::<Vec<_>>(),
            "assigned": assigned.iter().map(|i| json!({
                "id": i.id,
                "org_id": i.org_id,
                "display_id": i.display_id,
                "title": i.title,
                "status": i.status,
                "priority": i.priority,
                "project_prefix": i.project_prefix,
            })).collect::<Vec<_>>(),
            "recent_activity": recent_activity.iter().map(|a| json!({
                "id": a.id,
                "action": a.action,
                "user_id": a.user_id,
                "user_name": a.user_name,
                "issue_id": a.issue_id,
                "issue_title": a.issue_title,
                "issue_display_id": a.issue_display_id,
                "field": a.field,
                "old_value": a.old_value,
                "new_value": a.new_value,
                "metadata": a.metadata,
                "created_at": a.created_at,
            })).collect::<Vec<_>>(),
        }
    })))
}
