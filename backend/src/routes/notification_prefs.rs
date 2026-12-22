//! User notification preferences. Baaton owns project subscriptions; notifyd
//! owns Telegram bots, destinations, verification and delivery.

mod email_recap;
mod summary;
mod telegram;
pub use email_recap::{get_email_recap, put_email_recap, unsubscribe_one_click, unsubscribe_page};
pub use summary::notification_summary;
pub use telegram::{create_telegram_link, delete_bot, get_bot, put_telegram_destination, register_bot, send_test_notification, telegram_webhook};

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::middleware::AuthUser;
use crate::models::{
    ApiResponse, ProjectSubscriptionDefaults, ProjectSubscriptionView, UpdateProjectSubscription,
    UpsertUserNotificationChannel, UserNotificationChannelRow, UserNotificationChannelView,
};
use crate::routes::issues::fetch_user_org_ids;

type ApiErr = (StatusCode, Json<serde_json::Value>);

fn internal(e: impl std::fmt::Display) -> ApiErr {
    tracing::error!(error = %e, "notification preferences storage failed");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "Notification settings unavailable"})))
}

fn bad_request(msg: &str, detail: &str) -> ApiErr {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": msg, "detail": detail})),
    )
}

/// Channels notifyd can actually deliver to. Anything else is rejected at the
/// edge rather than stored and silently never sent.
const SUPPORTED_CHANNELS: [&str; 4] = ["telegram", "slack", "discord", "email"];

/// An address the channel can actually reach.
///
/// This is the check that decides whether a notification will ever arrive.
/// Telegram answers "chat not found" to a server nobody is watching, so a
/// malformed chat id stored today is a silence discovered weeks later.
fn validate_address(channel: &str, address: &str) -> Result<String, String> {
    let address = address.trim();
    if address.is_empty() {
        return Err("Address is empty".to_string());
    }
    match channel {
        // A chat id is an integer, negative for groups. Anything else — a
        // username, an invite link, a copied URL — Telegram will never accept.
        "telegram" => address
            .parse::<i64>()
            .map(|id| id.to_string())
            .map_err(|_| {
                "A Telegram chat id is a number (negative for a group). Press Start on the bot, \
                 or ask @userinfobot for your id."
                    .to_string()
            }),
        "email" => {
            let ok = address.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && domain.contains('.') && !domain.starts_with('.')
            });
            if ok {
                Ok(address.to_string())
            } else {
                Err("Not an email address".to_string())
            }
        }
        // Slack accepts a member id, a channel id or an incoming webhook URL;
        // Discord takes a webhook URL. Their shapes are the connector's business,
        // so only emptiness is rejected here.
        "slack" | "discord" => Ok(address.to_string()),
        _ => Err(format!("Unsupported channel: {channel}")),
    }
}

fn require_supported_channel(channel: &str) -> Result<(), ApiErr> {
    if SUPPORTED_CHANNELS.contains(&channel) {
        Ok(())
    } else {
        Err(bad_request(
            "Unsupported channel",
            &format!("Known channels: {}", SUPPORTED_CHANNELS.join(", ")),
        ))
    }
}


/// The person these settings belong to.
///
/// An API key is not a person, but it *belongs* to one: `resolve_owner_identity`
/// maps `apikey:<uuid>` to the human who created it. So an agent holding a key
/// configures its owner's notifications, which is the only reading that makes
/// sense — the key was issued by that person, and the very same collapse already
/// decides who must not be notified of that key's actions.
///
/// A key whose creator is unknown is refused. There would be no person to
/// configure, and picking one anyway would hand somebody else's notifications to
/// a credential.
fn effective_user_id(auth: &AuthUser) -> Result<String, ApiErr> {
    if auth.actor_key_id.is_some() {
        // These settings control a human's global destinations, not a key's
        // local resources. Legacy/read-only keys must not redirect them.
        if !auth.permissions.iter().any(|p| p == crate::permissions::ADMIN_FULL) {
            return Err((StatusCode::FORBIDDEN, Json(json!({"error": "Notification settings require an explicit admin:full API key"}))));
        }
        return auth.on_behalf_of.clone().filter(|id| !id.is_empty()).ok_or_else(||
            (StatusCode::FORBIDDEN, Json(json!({"error": "This API key has no owner"}))));
    }
    Ok(auth.user_id.clone())
}

// ─────────────────────────── channels ───────────────────────────

pub async fn list_channels(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Extension(notifyd): Extension<Option<crate::notifyd::NotifydClient>>,
) -> Result<Json<ApiResponse<Vec<UserNotificationChannelView>>>, ApiErr> {
    let user_id = effective_user_id(&auth)?;
    let rows = sqlx::query_as::<_, UserNotificationChannelRow>(
        "SELECT channel, address, verified_at, created_at \
         FROM user_notification_channels WHERE user_id = $1 AND channel <> 'telegram' ORDER BY channel",
    )
    .bind(&user_id)
    .fetch_all(&pool)
    .await
    .map_err(internal)?;

    let mut channels: Vec<_> = rows.into_iter().map(|r| r.view()).collect();
    if let Some(destination) = telegram::destination(notifyd.as_ref(), &user_id).await? {
        channels.push(destination);
    }
    Ok(Json(ApiResponse::new(channels)))
}

/// Set an address by hand — the fallback when the deep link is not an option.
///
/// Stored unverified on purpose: nothing here proves the id belongs to the
/// caller, and pretending otherwise would make a typo indistinguishable from a
/// working setup.
pub async fn upsert_channel(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(channel): Path<String>,
    Extension(notifyd): Extension<Option<crate::notifyd::NotifydClient>>,
    Json(body): Json<UpsertUserNotificationChannel>,
) -> Result<Json<ApiResponse<UserNotificationChannelView>>, ApiErr> {
    require_supported_channel(&channel)?;
    let user_id = effective_user_id(&auth)?;
    if channel == "telegram" {
        return telegram::set_destination(notifyd.as_ref(), &user_id, body).await;
    }
    let address =
        validate_address(&channel, &body.address).map_err(|e| bad_request("Invalid address", &e))?;

    let row = sqlx::query_as::<_, UserNotificationChannelRow>(
        "INSERT INTO user_notification_channels (user_id, channel, address) \
         VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, channel) DO UPDATE \
           SET address = EXCLUDED.address, \
               updated_at = now(), \
               verified_at = CASE \
                 WHEN user_notification_channels.address = EXCLUDED.address \
                 THEN user_notification_channels.verified_at ELSE NULL END \
         RETURNING channel, address, verified_at, created_at",
    )
    .bind(&user_id)
    .bind(&channel)
    .bind(&address)
    .fetch_one(&pool)
    .await
    .map_err(internal)?;

    Ok(Json(ApiResponse::new(row.view())))
}

pub async fn delete_channel(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(channel): Path<String>,
    Extension(notifyd): Extension<Option<crate::notifyd::NotifydClient>>,
) -> Result<StatusCode, ApiErr> {
    let user_id = effective_user_id(&auth)?;
    if channel == "telegram" {
        return telegram::remove_destination(notifyd.as_ref(), &user_id).await;
    }
    sqlx::query("DELETE FROM user_notification_channels WHERE user_id = $1 AND channel = $2")
        .bind(&user_id)
        .bind(&channel)
        .execute(&pool)
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

// ───────────────────── project subscriptions ─────────────────────

#[derive(sqlx::FromRow)]
struct SubscriptionRow {
    project_id: Uuid,
    project_name: String,
    project_slug: String,
    org_id: String,
    org_name: String,
    enabled: Option<bool>,
    notify_statuses: Option<serde_json::Value>,
    notify_comments: Option<bool>,
    notify_issue_created: Option<bool>,
    channels: Option<Vec<String>>,
    default_statuses: serde_json::Value,
    default_comments: bool,
    default_issue_created: bool,
    statuses: Option<serde_json::Value>,
}

impl SubscriptionRow {
    fn view(self) -> ProjectSubscriptionView {
        ProjectSubscriptionView {
            project_id: self.project_id,
            project_name: self.project_name,
            project_slug: self.project_slug,
            org_id: self.org_id,
            org_name: self.org_name,
            // No row means not subscribed, which reads as disabled rather than as
            // a missing project.
            enabled: self.enabled.unwrap_or(false),
            notify_statuses: self.notify_statuses,
            notify_comments: self.notify_comments,
            notify_issue_created: self.notify_issue_created,
            channels: self.channels.unwrap_or_default(),
            project_defaults: ProjectSubscriptionDefaults {
                notify_statuses: self.default_statuses,
                notify_comments: self.default_comments,
                notify_issue_created: self.default_issue_created,
            },
            statuses: self.statuses.unwrap_or_else(|| json!([])),
        }
    }
}

const SUBSCRIPTION_PROJECTION: &str = "\
    SELECT p.id AS project_id, p.name AS project_name, p.slug AS project_slug, \
           p.org_id, o.name AS org_name, p.statuses, \
           p.notify_statuses AS default_statuses, \
           p.notify_comments AS default_comments, \
           p.notify_issue_created AS default_issue_created, \
           s.enabled, s.notify_statuses, s.notify_comments, \
           s.notify_issue_created, s.channels \
    FROM projects p JOIN organizations o ON o.id = p.org_id \
    LEFT JOIN project_notification_subscriptions s \
      ON s.project_id = p.id AND s.user_id = $1 ";

/// Every project the caller can see, subscribed or not.
///
/// A LEFT JOIN, not an inner one: a settings screen listing only existing
/// subscriptions could never be used to create the first one.
pub async fn list_subscriptions(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
) -> Result<Json<ApiResponse<Vec<ProjectSubscriptionView>>>, ApiErr> {
    let user_id = effective_user_id(&auth)?;
    let org_ids = user_org_ids(&pool, &auth, &user_id).await?;

    let rows = sqlx::query_as::<_, SubscriptionRow>(&format!(
        "{SUBSCRIPTION_PROJECTION} WHERE p.org_id = ANY($2) AND (cardinality($3::uuid[]) = 0 OR p.id = ANY($3)) ORDER BY o.name, p.name"
    ))
    .bind(&user_id)
    .bind(&org_ids)
    .bind(&auth.scoped_project_ids)
    .fetch_all(&pool)
    .await
    .map_err(internal)?;

    Ok(Json(ApiResponse::new(
        rows.into_iter().map(|r| r.view()).collect(),
    )))
}

pub async fn update_subscription(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(project_id): Path<Uuid>,
    Json(body): Json<UpdateProjectSubscription>,
) -> Result<Json<ApiResponse<ProjectSubscriptionView>>, ApiErr> {
    let user_id = effective_user_id(&auth)?;
    let org_ids = user_org_ids(&pool, &auth, &user_id).await?;

    if !auth.has_project_access(project_id) {
        return Err((StatusCode::NOT_FOUND, Json(json!({"error": "Project not found"}))));
    }

    // The project must be one the caller can see. Without this, any uuid would
    // create a subscription row — and reveal by its success that it exists.
    let project: Option<(serde_json::Value,)> =
        sqlx::query_as("SELECT statuses FROM projects WHERE id = $1 AND org_id = ANY($2)")
            .bind(project_id)
            .bind(&org_ids)
            .fetch_optional(&pool)
            .await
            .map_err(internal)?;
    let Some((statuses,)) = project else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        ));
    };

    // Validate against this project's own workflow. A silently-ignored key is the
    // worst outcome: the UI would show a notification enabled while nothing fires.
    if let Some(Some(requested)) = body.notify_statuses.as_ref() {
        let known: Vec<String> = statuses
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.get("key").and_then(|k| k.as_str()))
                    .map(str::to_string)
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
                    "valid": known,
                    "hint": "notify_statuses holds status keys from this project's workflow, not labels.",
                })),
            ));
        }
    }

    if let Some(channels) = body.channels.as_ref() {
        for c in channels {
            require_supported_channel(c)?;
        }
    }

    // `Option<Option<T>>` collapses here: the field absent leaves the stored value
    // alone, an explicit null resets to "inherit the project". The boolean flags
    // say which case applies, because a NULL bind alone cannot express it.
    let (statuses_set, statuses_val) = match body.notify_statuses {
        None => (false, None),
        Some(v) => (true, v.map(serde_json::Value::from)),
    };
    let (comments_set, comments_val) = match body.notify_comments {
        None => (false, None),
        Some(v) => (true, v),
    };
    let (created_set, created_val) = match body.notify_issue_created {
        None => (false, None),
        Some(v) => (true, v),
    };

    sqlx::query(
        "INSERT INTO project_notification_subscriptions \
           (user_id, project_id, enabled, notify_statuses, notify_comments, \
            notify_issue_created, channels) \
         VALUES ($1, $2, COALESCE($3, true), $5, $7, $9, COALESCE($10, '{}')) \
         ON CONFLICT (user_id, project_id) DO UPDATE SET \
           enabled = COALESCE($3, project_notification_subscriptions.enabled), \
           notify_statuses = CASE WHEN $4 THEN $5 \
             ELSE project_notification_subscriptions.notify_statuses END, \
           notify_comments = CASE WHEN $6 THEN $7 \
             ELSE project_notification_subscriptions.notify_comments END, \
           notify_issue_created = CASE WHEN $8 THEN $9 \
             ELSE project_notification_subscriptions.notify_issue_created END, \
           channels = COALESCE($10, project_notification_subscriptions.channels), \
           updated_at = now()",
    )
    .bind(&user_id)
    .bind(project_id)
    .bind(body.enabled)
    .bind(statuses_set)
    .bind(statuses_val)
    .bind(comments_set)
    .bind(comments_val)
    .bind(created_set)
    .bind(created_val)
    .bind(body.channels)
    .execute(&pool)
    .await
    .map_err(internal)?;

    // Read back through the same projection the list uses, so the client never
    // has to reconcile two shapes of the same object.
    let row = sqlx::query_as::<_, SubscriptionRow>(&format!(
        "{SUBSCRIPTION_PROJECTION} WHERE p.id = $2"
    ))
    .bind(&user_id)
    .bind(project_id)
    .fetch_one(&pool)
    .await
    .map_err(internal)?;

    Ok(Json(ApiResponse::new(row.view())))
}

pub async fn delete_subscription(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Path(project_id): Path<Uuid>,
) -> Result<StatusCode, ApiErr> {
    let user_id = effective_user_id(&auth)?;
    sqlx::query(
        "DELETE FROM project_notification_subscriptions WHERE user_id = $1 AND project_id = $2",
    )
    .bind(&user_id)
    .bind(project_id)
    .execute(&pool)
    .await
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}


/// Orgs whose projects the caller may subscribe to. A channel is the person's,
/// so their subscriptions span every org they belong to — the request's current
/// org is not the boundary here.
///
/// For an API key, the owner's memberships are the right set, but a key may also
/// carry its own org scoping; both are honoured, since a key must never reach
/// further than the org it was scoped to.
async fn user_org_ids(pool: &PgPool, auth: &AuthUser, user_id: &str) -> Result<Vec<String>, ApiErr> {
    if auth.actor_key_id.is_some() {
        return Ok(auth.scoped_org_ids.clone());
    }
    // A human JWT's scoped_org_ids mirrors only the active org. It must not
    // narrow the membership list on this cross-organization settings screen.
    fetch_user_org_ids(pool, user_id).await.map_err(|_| (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "Could not load all organizations. Please retry."})),
    ))
}

// ───────────────────── recipient resolution ─────────────────────

// The rules of every member who has a say on project `$1`, one row each. The
// single definition of "what does this person hear here", shared by the send
// path (`RECIPIENTS_SQL`), the participant default (`DEFAULT_ROUTING_EXCLUDED_SQL`)
// and the "what you receive" summary, so the screen cannot drift from the mail.
//
// Members arrive three ways: their own subscription, a role given on this
// project, or a role given for the whole organization (084).
//
// - Role held: the project's own assignment (`project_member_role_overrides`,
//   `role` NULL meaning "no role on this project") wins over the org's
//   (`org_member_roles`).
// - Role definition: the project's own roles if it was customised
//   (`projects.custom_notification_roles`), else the org's
//   (`organizations.notification_roles`), read now and never copied, so
//   editing an org role changes every project that inherits it. A role key the
//   deciding set does not define grants nothing.
// - Each preference field by field: the member's own value, else their role's,
//   else the project default. An unsubscribe (`enabled = false`) mutes a role
//   too. `"*"` in statuses means every status.
//
// `*_from` names the layer that decided each field: `own`, `role` or `project`.
macro_rules! member_rules_sql {
    () => {
        "SELECT m.user_id, \
          s.user_id IS NOT NULL AS subscribed, \
          COALESCE(s.channels, '{}') AS channels, \
          eff.role AS role_key, \
          eff.assigned_in AS role_assigned_in, \
          CASE WHEN p.custom_notification_roles IS NULL THEN 'org' ELSE 'project' END AS roles_defined_in, \
          ro.r AS role_def, \
          COALESCE(NULLIF(trim(ro.r->>'label'), ''), eff.role) AS role_label, \
          (s.enabled IS TRUE OR (s.user_id IS NULL AND ro.r IS NOT NULL)) AS active, \
          COALESCE(s.notify_statuses, ro.r->'notify_statuses', p.notify_statuses) AS statuses, \
          CASE WHEN s.notify_statuses IS NOT NULL THEN 'own' \
               WHEN ro.r->'notify_statuses' IS NOT NULL THEN 'role' ELSE 'project' END AS statuses_from, \
          COALESCE(s.notify_comments, (ro.r->>'notify_comments')::boolean, p.notify_comments) AS comments, \
          CASE WHEN s.notify_comments IS NOT NULL THEN 'own' \
               WHEN ro.r->>'notify_comments' IS NOT NULL THEN 'role' ELSE 'project' END AS comments_from, \
          COALESCE(s.notify_issue_created, (ro.r->>'notify_issue_created')::boolean, \
                   p.notify_issue_created) AS issue_created, \
          CASE WHEN s.notify_issue_created IS NOT NULL THEN 'own' \
               WHEN ro.r->>'notify_issue_created' IS NOT NULL THEN 'role' ELSE 'project' END AS issue_created_from \
        FROM ( \
          SELECT user_id FROM project_notification_subscriptions WHERE project_id = $1 \
          UNION SELECT user_id FROM project_member_role_overrides WHERE project_id = $1 \
          UNION SELECT omr.user_id FROM org_member_roles omr \
                  JOIN projects op ON op.id = $1 AND op.org_id = omr.org_id \
        ) m \
        JOIN projects p ON p.id = $1 \
        JOIN organizations o ON o.id = p.org_id \
        LEFT JOIN project_notification_subscriptions s \
          ON s.project_id = $1 AND s.user_id = m.user_id \
        LEFT JOIN project_member_role_overrides pr \
          ON pr.project_id = $1 AND pr.user_id = m.user_id \
        LEFT JOIN org_member_roles omr \
          ON omr.org_id = p.org_id AND omr.user_id = m.user_id \
        CROSS JOIN LATERAL ( \
          SELECT CASE WHEN pr.user_id IS NOT NULL THEN pr.role ELSE omr.role END AS role, \
                 CASE WHEN pr.user_id IS NOT NULL THEN 'project' \
                      WHEN omr.user_id IS NOT NULL THEN 'org' END AS assigned_in \
        ) eff \
        LEFT JOIN LATERAL ( \
          SELECT r FROM jsonb_array_elements( \
                   COALESCE(p.custom_notification_roles, o.notification_roles)) r \
           WHERE r->>'key' = eff.role LIMIT 1 \
        ) ro ON true"
    };
}

/// `member_rules_sql!` on its own, for the migration equivalence test.
#[cfg(test)]
pub(crate) const MEMBER_RULES_SQL: &str = member_rules_sql!();

// The channel rows one member of `rules u` can be reached on, before their own
// channel filter. A role holder with no email row at all gets an email row with
// an empty address: `resolve_recipients` fills it from the account's primary
// email, so nobody has to configure a channel to hear what their role asks
// for. Plain subscribers keep exactly the channels they set up themselves.
// Telegram's address comes from notifyd.
macro_rules! member_channels_sql {
    () => {
        "SELECT channel, address FROM user_notification_channels \
           WHERE user_id = u.user_id AND channel <> 'telegram' \
             AND (channel <> 'email' OR verified_at IS NOT NULL) \
          UNION ALL SELECT 'email'::text, ''::text \
           WHERE u.role_def IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM user_notification_channels \
                              WHERE user_id = u.user_id AND channel = 'email') \
          UNION ALL SELECT 'telegram'::text, ''::text"
    };
}

// Who hears event `$2` (status `$3`) on project `$1`, `$4` being the actor.
//
// `reason` names the layer that decided, for the email footer: the member's
// role (`role:<label>`) when the role's value for this event decided, else
// `subscription` (their own value, or the project default they subscribed to).
const RECIPIENTS_SQL: &str = concat!(
    "WITH rules AS (",
    member_rules_sql!(),
    ") \
     SELECT u.user_id, c.channel, c.address, \
       CASE WHEN CASE $2 WHEN 'status_changed' THEN u.statuses_from \
                         WHEN 'comment_added' THEN u.comments_from \
                         WHEN 'issue_created' THEN u.issue_created_from END = 'role' \
            THEN 'role:' || u.role_label ELSE 'subscription' END AS reason \
     FROM rules u \
     CROSS JOIN LATERAL (",
    member_channels_sql!(),
    ") c \
     WHERE u.active \
       AND ($2 <> 'comment_added' OR u.user_id <> $4) \
       AND (cardinality(u.channels) = 0 OR c.channel = ANY(u.channels)) \
       AND CASE $2 \
             WHEN 'status_changed' THEN \
               u.statuses @> to_jsonb($3::text) OR u.statuses @> '\"*\"'::jsonb \
             WHEN 'comment_added' THEN u.comments \
             WHEN 'issue_created' THEN u.issue_created \
             ELSE false \
           END"
);

/// Ticket participants the opt-out default must leave alone, among `$2`.
///
/// Default-on is opt-out: an explicit unsubscribe from the project mutes it.
/// A member holding a role the project defines, given on the project or for
/// the whole org, is routed by that role on every ticket, their own included
/// (`RECIPIENTS_SQL`): adding them again here would send what the role leaves
/// out, such as every transition of a reviewer's tickets when the role asks
/// only for `in_review`.
const DEFAULT_ROUTING_EXCLUDED_SQL: &str = concat!(
    "SELECT user_id FROM project_notification_subscriptions \
      WHERE project_id = $1 AND NOT enabled AND user_id = ANY($2) \
     UNION \
     SELECT u.user_id FROM (",
    member_rules_sql!(),
    ") u WHERE u.role_def IS NOT NULL AND u.user_id = ANY($2)"
);

/// One member's rules on project `$1` (`$2` = user), for the "what you
/// receive" summary: the same rows the send path reads, plus the channels
/// those rules route to. `direct_channels` holds rows with an address of their
/// own; `email_fallback` says the primary account email stands in.
const MEMBER_SUMMARY_SQL: &str = concat!(
    "WITH rules AS (",
    member_rules_sql!(),
    ") \
     SELECT u.subscribed, u.role_key, u.role_assigned_in, u.roles_defined_in, \
            u.role_def IS NOT NULL AS role_defined, u.role_label, u.active, \
            u.statuses, u.statuses_from, u.comments, u.comments_from, \
            u.issue_created, u.issue_created_from, \
            ARRAY(SELECT DISTINCT c.channel FROM (",
    member_channels_sql!(),
    ") c WHERE (cardinality(u.channels) = 0 OR c.channel = ANY(u.channels)) \
              AND c.address <> '') AS direct_channels, \
            EXISTS (SELECT 1 FROM (",
    member_channels_sql!(),
    ") c WHERE (cardinality(u.channels) = 0 OR c.channel = ANY(u.channels)) \
              AND c.channel = 'email' AND c.address = '') AS email_fallback, \
            (cardinality(u.channels) = 0 OR 'telegram' = ANY(u.channels)) AS telegram_allowed \
     FROM rules u WHERE u.user_id = $2"
);

/// One delivery: a person, a channel, an address.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Recipient {
    pub user_id: String,
    pub channel: String,
    pub address: String,
    #[sqlx(default)]
    pub telegram_route_id: Option<Uuid>,
    /// Why this person hears it: `role:<label>`, `subscription` or
    /// `participant` (their own ticket). Shown in the email footer.
    #[sqlx(default)]
    pub reason: String,
}

#[derive(serde::Deserialize)]
struct TelegramRoute {
    owner: String,
    route_id: Uuid,
    address: String,
}

/// The Telegram route (bot + chat) of each owner that has one, from notifyd.
/// Bounded batches: notifyd is the sole source of current bots/destinations.
async fn telegram_routes(
    notifyd: &crate::notifyd::NotifydClient,
    owners: &[String],
) -> std::collections::HashMap<String, TelegramRoute> {
    let mut routes = std::collections::HashMap::new();
    for owners in owners.chunks(100) {
        match notifyd
            .integration_request(
                reqwest::Method::POST,
                "/v1/telegram/lookup",
                Some(json!({"owners": owners})),
                None,
            )
            .await
        {
            Ok(data) => match serde_json::from_value::<Vec<TelegramRoute>>(
                data.get("data").cloned().unwrap_or_default(),
            ) {
                Ok(found) => {
                    for route in found {
                        routes.insert(route.owner.clone(), route);
                    }
                }
                Err(_) => tracing::error!("notification.telegram.invalid_lookup_response"),
            },
            Err(_) => tracing::error!("notification.telegram.lookup_failed"),
        }
    }
    routes
}

/// Who must hear about this event on this project.
///
/// The whole per-user model reduces to this query, and it runs on the send path,
/// so the filtering happens in Postgres rather than by fetching every
/// subscription and sifting in Rust.
///
/// `COALESCE(s.x, p.x)` is the inheritance rule: a subscriber who expressed no
/// opinion follows the project's setting as it evolves, and only an explicit
/// value pins the behaviour.
///
/// Status transitions and issue creation include the actor (Telegram keeps
/// them, 6c86f14); comments exclude their author, resolving API-key identities
/// to their human owner. Email drops the actor in every case, in
/// `email_digest::split_email`.
pub async fn resolve_recipients(
    pool: &PgPool,
    notifyd: &crate::notifyd::NotifydClient,
    project_id: Uuid,
    event: &str,
    status_key: Option<&str>,
    actor_identity: Option<&str>,
) -> Vec<Recipient> {
    // Empty string rather than NULL: `<>` against NULL is NULL, which would
    // silently drop every row and look exactly like "nobody subscribed".
    let actor = match actor_identity {
        Some(id) => crate::routes::comments::resolve_owner_identity(pool, id).await,
        None => String::new(),
    };

    let mut recipients = match sqlx::query_as::<_, Recipient>(RECIPIENTS_SQL)
        .bind(project_id)
        .bind(event)
        .bind(status_key.unwrap_or_default())
        .bind(&actor)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            // A notification is never worth failing a write, but a silent empty
            // result would look exactly like "nobody subscribed".
            tracing::error!(error = %e, project_id = %project_id, event = %event,
                "notification.resolve_recipients.failed");
            Vec::new()
        }
    };

    // Subscriptions survive org removal. Revalidate membership before exporting
    // project content; a stored subscription alone is not an access grant.
    let org: Option<String> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id = $1")
        .bind(project_id).fetch_optional(pool).await.ok().flatten();
    let Some(org) = org else { return Vec::new(); };
    let owners: std::collections::HashSet<_> = recipients.iter().map(|r| r.user_id.clone()).collect();
    let mut authorized = std::collections::HashSet::new();
    for owner in owners {
        if fetch_user_org_ids(pool, &owner).await.is_ok_and(|ids| ids.contains(&org)) {
            authorized.insert(owner);
        }
    }
    recipients.retain(|r| authorized.contains(&r.user_id));

    // Email rows the SQL left without an address: the member has no email
    // channel, so their primary account email stands in.
    let mut filled = Vec::with_capacity(recipients.len());
    for mut r in recipients {
        if r.channel == "email" && r.address.is_empty() {
            match crate::middleware::resolve_profile_cached(&r.user_id).await {
                Some((_, Some(email))) => r.address = email,
                _ => continue,
            }
        }
        filled.push(r);
    }
    let mut recipients = filled;

    let owners: Vec<_> = recipients.iter().filter(|r| r.channel == "telegram")
        .map(|r| r.user_id.clone()).collect();
    if owners.is_empty() { return recipients; }
    let mut routes = telegram_routes(notifyd, &owners).await;
    recipients.retain_mut(|r| {
        if r.channel != "telegram" { return true; }
        match routes.remove(&r.user_id) {
            Some(route) => { r.address = route.address; r.telegram_route_id = Some(route.route_id); true },
            None => false,
        }
    });
    recipients
}

/// The member a key-filed issue was reported for.
///
/// An integration files through its own key and names the requester in
/// `reporter_email`. When that address is a Baaton account, the requester
/// follows the issue as its creator would; `add_creator_to_recipients` still
/// checks their membership of the project's org.
pub async fn reporter_member(
    created_by_id: Option<&str>,
    reporter_email: Option<&str>,
) -> Option<String> {
    if !created_by_id.is_some_and(|id| id.starts_with("apikey:")) {
        return None;
    }
    let email = reporter_email.map(str::trim).filter(|e| !e.is_empty())?;
    crate::middleware::find_user_id_by_email(email).await
}

/// Add the issue creator and assignees to the recipient list by default
/// (opt-out model). Each identity is resolved to its human owner via
/// `resolve_owner_identity` so API-key actors collapse to their creator.
///
/// Skips:
/// - the actor (no self-notification),
/// - identities already present in `recipients`,
/// - users who are no longer org members.
///
/// Looks up verified non-telegram channels from `user_notification_channels`
/// and Telegram routes from notifyd, matching the same contract as
/// `resolve_recipients`.
pub async fn add_creator_to_recipients(
    pool: &PgPool,
    notifyd: &crate::notifyd::NotifydClient,
    project_id: Uuid,
    recipients: &mut Vec<Recipient>,
    participant_identities: &[&str],
    actor_identity: Option<&str>,
) {
    let actor = match actor_identity {
        Some(id) => crate::routes::comments::resolve_owner_identity(pool, id).await,
        None => String::new(),
    };

    // Resolve the project's org for membership validation (same gate as
    // resolve_recipients — a stored creator_id from a deleted membership must
    // not receive project content).
    let org_id: Option<String> =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id = $1")
            .bind(project_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let Some(org_id) = org_id else { return; };

    // Resolve each participant to their human owner and deduplicate.
    let mut candidates: Vec<String> = Vec::new();
    for identity in participant_identities {
        let resolved = crate::routes::comments::resolve_owner_identity(pool, identity).await;
        if resolved == actor { continue; }
        if recipients.iter().any(|r| r.user_id == resolved) { continue; }
        if candidates.contains(&resolved) { continue; }
        candidates.push(resolved);
    }
    if candidates.is_empty() { return; }

    // Revalidate org membership before adding anyone.
    let mut authorized: Vec<String> = Vec::new();
    for user_id in &candidates {
        if fetch_user_org_ids(pool, user_id)
            .await
            .is_ok_and(|ids| ids.contains(&org_id))
        {
            authorized.push(user_id.clone());
        }
    }
    let muted: Vec<String> = sqlx::query_scalar(DEFAULT_ROUTING_EXCLUDED_SQL)
        .bind(project_id)
        .bind(&authorized)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    authorized.retain(|u| !muted.contains(u));
    if authorized.is_empty() { return; }

    // Non-telegram channels: look up directly from user_notification_channels.
    for user_id in &authorized {
        let channels: Vec<(String, String)> = sqlx::query_as(
            "SELECT channel, address FROM user_notification_channels \
             WHERE user_id = $1 \
               AND channel <> 'telegram' \
               AND (channel <> 'email' OR verified_at IS NOT NULL) \
             ORDER BY channel",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default();

        for (channel, address) in channels {
            // Skip if this user+channel is already covered (e.g. the user is
            // also a subscriber and resolve_recipients already added them).
            if recipients
                .iter()
                .any(|r| r.user_id == *user_id && r.channel == channel)
            {
                continue;
            }
            recipients.push(Recipient {
                user_id: user_id.clone(),
                channel,
                address,
                telegram_route_id: None,
                reason: "participant".to_string(),
            });
        }

        // Nobody configures an email channel to be told about their own
        // tickets, so without one the account's primary email (verified by
        // Clerk) is used. Any email row, even unconfirmed, is the user's choice
        // and wins.
        let has_email_row: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_notification_channels \
             WHERE user_id = $1 AND channel = 'email')",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap_or(true);
        let covered = recipients
            .iter()
            .any(|r| r.user_id == *user_id && r.channel == "email");
        if !has_email_row && !covered {
            if let Some((_, Some(address))) =
                crate::middleware::resolve_profile_cached(user_id).await
            {
                recipients.push(Recipient {
                    user_id: user_id.clone(),
                    channel: "email".to_string(),
                    address,
                    telegram_route_id: None,
                    reason: "participant".to_string(),
                });
            }
        }
    }

    // Telegram: resolve routes from notifyd for participants not yet covered.
    let telegram_lookup: Vec<&str> = authorized
        .iter()
        .filter(|u| {
            !recipients
                .iter()
                .any(|r| r.user_id == **u && r.channel == "telegram")
        })
        .map(String::as_str)
        .collect();

    if telegram_lookup.is_empty() { return; }

    for chunk in telegram_lookup.chunks(100) {
        match notifyd
            .integration_request(
                reqwest::Method::POST,
                "/v1/telegram/lookup",
                Some(json!({"owners": chunk})),
                None,
            )
            .await
        {
            Ok(data) => {
                match serde_json::from_value::<Vec<TelegramRoute>>(
                    data.get("data").cloned().unwrap_or_default(),
                ) {
                    Ok(routes) => {
                        for route in routes {
                            if recipients.iter().any(|r| {
                                r.user_id == route.owner && r.channel == "telegram"
                            }) {
                                continue;
                            }
                            recipients.push(Recipient {
                                user_id: route.owner,
                                channel: "telegram".to_string(),
                                address: route.address,
                                telegram_route_id: Some(route.route_id),
                                reason: "participant".to_string(),
                            });
                        }
                    }
                    Err(_) => tracing::error!(
                        "creator_notification.telegram.invalid_lookup_response"
                    ),
                }
            }
            Err(_) => tracing::error!("creator_notification.telegram.lookup_failed"),
        }
    }
}


#[cfg(test)]
#[path = "notification_prefs/tests.rs"]
mod regression_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_address_must_be_a_chat_id() {
        assert_eq!(validate_address("telegram", " 123456 ").unwrap(), "123456");
        // Groups are negative, and that minus sign has been the bug before.
        assert_eq!(
            validate_address("telegram", "-1003803857627").unwrap(),
            "-1003803857627"
        );
        // The three things people paste instead of a chat id.
        assert!(validate_address("telegram", "@rmzlb").is_err());
        assert!(validate_address("telegram", "https://t.me/rmzlb").is_err());
        assert!(validate_address("telegram", "").is_err());
    }

    #[test]
    fn email_needs_a_real_domain() {
        assert!(validate_address("email", "a@b.co").is_ok());
        assert!(validate_address("email", "a@localhost").is_err());
        assert!(validate_address("email", "nope").is_err());
    }

    #[test]
    fn unknown_channel_is_refused() {
        assert!(validate_address("carrier-pigeon", "x").is_err());
        assert!(require_supported_channel("carrier-pigeon").is_err());
        assert!(require_supported_channel("telegram").is_ok());
    }

    #[test]
    fn masking_never_reveals_a_usable_address() {
        // A chat id must not be reconstructable from what the API returns.
        let masked = crate::models::mask_address("telegram", "-1003803857627");
        assert_eq!(masked, "•••7627");
        assert!(!masked.contains("100380385"));
        // Too short to mask is replaced outright rather than "masked" in name only.
        assert_eq!(crate::models::mask_address("telegram", "123"), "•••");
        // Email keeps the domain: that is how you tell your own addresses apart.
        assert_eq!(
            crate::models::mask_address("email", "ramzi@baaton.dev"),
            "ra•••@baaton.dev"
        );
    }

}
