use axum::{Router, routing::{get, post, put, patch, delete}, middleware as axum_mw, extract::DefaultBodyLimit};
use sqlx::PgPool;

use crate::middleware::{auth_middleware, JwksKeys};

mod projects;
pub(crate) mod issues;
pub(crate) mod comments;
mod approvals;
pub(crate) mod issue_scope;
mod tldrs;
mod tags;
mod invites;
mod milestones;
mod sprints;
mod cycles;
mod templates;
mod ai;
pub mod ai_agent;
pub mod ai_chat;
pub mod ai_tools;
pub mod activity;
pub mod automations;
pub mod github;
mod sla;
mod views;
pub mod notifications;
mod api_keys;
mod docs;
pub mod webhooks;
mod metrics;
mod custom_fields;
pub mod relations;
pub mod recurring;
pub mod triage;
pub mod email_intake;
pub mod attachments;
pub mod uploads;
pub mod mcp_attachments;
pub mod mcp_skills;
pub mod agent_config;
pub mod agent_sessions;
pub mod og;
pub mod og_share;
pub mod badge;
pub mod share;
pub mod public_run_ssr;
pub mod public_share_ssr;
pub mod slack;
pub(crate) mod admin;
mod orgs;
mod initiatives;
mod import_export;
pub mod gamification;
pub mod sse;
pub mod event_bus;
pub mod project_context;
pub mod memory;
pub mod project_templates;
mod dashboard;
pub mod notification_prefs;
pub mod notification_roles;
pub mod mcp;

pub fn api_router(pool: PgPool, jwks: JwksKeys) -> Router {
    let routes = Router::new()
        // Projects
        .route("/projects", get(projects::list).post(projects::create))
        .route("/projects/{id}", get(projects::get_one).patch(projects::update).delete(projects::remove))
        .route("/projects/{id}/auto-assign", get(projects::get_auto_assign_settings).patch(projects::update_auto_assign_settings))
        .route("/projects/{id}/notifications", get(projects::get_notification_settings).patch(projects::update_notification_settings))
        .route(
            "/projects/{id}/notification-roles",
            get(notification_roles::get_roles)
                .put(notification_roles::update_roles)
                .delete(notification_roles::reset_roles),
        )
        .route(
            "/projects/{id}/notification-roles/members/{user_id}",
            put(notification_roles::assign_role).delete(notification_roles::clear_role),
        )
        .route("/projects/{id}/statuses", axum::routing::put(projects::update_statuses))
        .route("/projects/{id}/refresh-github", post(projects::refresh_github))
        .route("/projects/{id}/issues", get(issues::list_by_project))
        .route("/projects/{id}/tags", get(tags::list_by_project).post(tags::create))
        .route("/projects/{id}/public-submit", get(projects::get_public_submit_settings).patch(projects::update_public_submit_settings))
        .route("/projects/by-slug/{slug}/board", get(projects::board_by_slug))
        // Milestones
        .route("/projects/{id}/milestones", get(milestones::list_by_project).post(milestones::create))
        // Sprints
        .route("/projects/{id}/sprints", get(sprints::list_by_project).post(sprints::create))
        // Cycles
        .route("/projects/{id}/cycles", get(cycles::list).post(cycles::create))
        .route("/cycles/{id}", get(cycles::get_one).patch(cycles::update))
        .route("/cycles/{id}/complete", post(cycles::complete))
        // Issues
        .route("/issues", get(issues::list_all).post(issues::create))
        .route("/issues/mine", get(issues::list_mine))
        .route("/issues/batch", patch(issues::batch_update).delete(issues::batch_delete))
        .route("/search", get(issues::search))
        .route("/search/global", get(issues::search_global))
        .route("/issues/{id}", get(issues::get_one).patch(issues::update).delete(issues::remove))
        .route("/issues/{id}/position", patch(issues::update_position))
        .route("/issues/{id}/archive", post(issues::archive))
        // Share links. GET reports current state, POST mints (idempotent),
        // DELETE revokes by dropping the token so the old URL dies.
        .route(
            "/issues/{id}/share",
            get(share::get_issue_share)
                .post(share::share_issue)
                .delete(share::unshare_issue),
        )
        .route(
            "/projects/{id}/share",
            get(share::get_project_share)
                .post(share::share_project)
                .delete(share::unshare_project),
        )
        .route("/issues/{id}/unarchive", post(issues::unarchive))
        .route("/issues/{id}/comments", get(comments::list_by_issue).post(comments::create))
        .route("/issues/{issue_id}/comments/{comment_id}", patch(comments::update).delete(comments::remove))
        // Approval workflow
        .route("/issues/{id}/approval-request", post(approvals::create_approval_request))
        .route("/issues/{id}/approval-response", post(approvals::create_approval_response))
        .route("/issues/{id}/tldr", post(tldrs::create))
        // Sub-issues (children)
        .route("/issues/{id}/children", get(issues::list_children))
        // Relations (BAA-3)
        .route("/issues/{id}/relations", get(relations::list).post(relations::create))
        .route("/issues/{id}/relations/{relation_id}", delete(relations::remove))
        // Activity
        .route("/issues/{id}/activity", get(activity::list_by_issue))
        .route("/activity", get(activity::list_recent))
        // GitHub
        .route("/github/install/start", post(github::oauth::start_install))
        .route("/github/install/finalize", post(github::oauth::finalize_install))
        .route("/github/installation", get(github::oauth::get_installation))
        .route("/github/disconnect", post(github::oauth::disconnect))
        .route("/github/repos", get(github::repos::list_available))
        .route("/github/mappings", get(github::repos::list_mappings).post(github::repos::create_mapping))
        .route("/github/mappings/{id}", patch(github::repos::update_mapping).delete(github::repos::delete_mapping))
        .route("/issues/{id}/github", get(github::repos::get_issue_github_data))
        // AI
        .route("/ai/chat", post(ai_chat::chat_handler))
        .route("/ai/chat-legacy", post(ai::chat))
        .route("/ai/pm-full-review", post(ai::pm_full_review))
        .route("/ai/agent", post(ai_agent::agent_chat))
        // Tags
        .route("/tags/{id}", delete(tags::remove))
        // Milestones by ID
        .route("/milestones/{id}", get(milestones::get_one).put(milestones::update).delete(milestones::remove))
        // Templates (BAA-13)
        .route("/projects/{id}/templates", get(templates::list).post(templates::create))
        .route("/templates/{id}", get(templates::get_one).patch(templates::update).delete(templates::remove))
        // SLA (BAA-8)
        .route("/projects/{id}/sla-rules", get(sla::list).post(sla::create))
        .route("/sla-rules/{id}", delete(sla::remove))
        .route("/projects/{id}/sla-stats", get(sla::stats))
        // Automations (BAA-27)
        .route("/projects/{id}/automations", get(automations::list).post(automations::create))
        .route("/automations/{id}", patch(automations::update).delete(automations::remove))
        // Sprints by ID
        .route("/sprints/{id}", put(sprints::update).delete(sprints::remove))
        // Views
        .route("/views", get(views::list).post(views::create))
        .route("/views/{id}", patch(views::update).delete(views::remove))
        .route("/views/{id}/issues", get(views::get_issues))
        // Notifications
        .route("/notifications", get(notifications::list))
        .route("/notifications/count", get(notifications::count))
        .route("/notifications/{id}/read", patch(notifications::mark_read))
        .route("/notifications/read-all", post(notifications::read_all))
        .route("/notifications/preferences", get(notifications::get_preferences).patch(notifications::update_preferences))
        // Per-user notification routing (migration 074). Always the caller: no
        // user id in any path, so a settings screen can never address someone
        // else's channels and redirect their notifications.
        .route("/me/notification-channels", get(notification_prefs::list_channels))
        .route(
            "/me/notification-channels/telegram/link",
            post(notification_prefs::create_telegram_link),
        )
        .route(
            "/me/notification-channels/{channel}",
            put(notification_prefs::upsert_channel).delete(notification_prefs::delete_channel),
        )
        .route("/me/project-subscriptions", get(notification_prefs::list_subscriptions))
        .route("/me/notification-summary", get(notification_prefs::notification_summary))
        .route(
            "/me/project-subscriptions/{project_id}",
            put(notification_prefs::update_subscription)
                .delete(notification_prefs::delete_subscription),
        )
        // The email recap switch (BAA-40). The person, never a channel row:
        // a role holder without an email channel still gets the recap.
        .route(
            "/me/email-recap",
            get(notification_prefs::get_email_recap).put(notification_prefs::put_email_recap),
        )
        // The one-click link every recap carries (RFC 8058). GET only shows a
        // confirmation page; the POST unsubscribes. Public: a mail client has
        // no session, the unguessable token is the only credential.
        .route(
            "/public/email/unsubscribe/{token}",
            get(notification_prefs::unsubscribe_page)
                .post(notification_prefs::unsubscribe_one_click)
                .layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route("/me/telegram/test", post(notification_prefs::send_test_notification))
        .route("/me/telegram/destination", put(notification_prefs::put_telegram_destination))
        // The bot lives in the database (migration 075), owned by the person who
        // created it in @BotFather. Baaton registers the webhook itself, so
        // bringing a bot is one paste and no deploy configuration.
        .route(
            "/me/telegram-bot",
            get(notification_prefs::get_bot)
                .post(notification_prefs::register_bot)
                .delete(notification_prefs::delete_bot),
        )
        // Telegram cannot present a Clerk token, so this lives on the public
        // prefix. The bot id in the path says who is speaking and that bot's own
        // secret authenticates the call.
        .route(
            "/public/telegram/webhook/{bot_id}",
            post(notification_prefs::telegram_webhook),
        )
        // API Keys
        .route("/api-keys", get(api_keys::list).post(api_keys::create))
        .route("/api-keys/{id}", patch(api_keys::update).delete(api_keys::remove))
        .route("/api-keys/{id}/regenerate", post(api_keys::regenerate))
        .route("/invites", get(invites::list).post(invites::create))
        // Docs (public, auth skipped via path prefix)
        .route("/public/docs", get(docs::api_docs))
        .route("/public/skill", get(docs::agent_skill))
        // Public routes (auth skipped in middleware)
        .route("/invite/{code}", get(invites::redirect_invite))
        // Public routes (auth skipped in middleware based on path)
        .route("/public/{slug}/submit", post(issues::public_submit)
            .layer(DefaultBodyLimit::max(20 * 1024 * 1024))) // 20MB for base64 attachments
        .route("/public/resolve/{token}", get(projects::resolve_public_token))
        // Webhook (GitHub integration)
        .route("/webhooks/github", post(github::webhooks::handle))
        // Slack webhook (public, no auth)
        .route("/public/slack/command", post(slack::handle_command))
        // Baaton Webhooks (org-level event subscriptions)
        .route("/webhooks", get(webhooks::list).post(webhooks::create))
        .route("/webhooks/{id}", get(webhooks::get_one).patch(webhooks::update).delete(webhooks::remove))
        // Recurring issues (BAA-17)
        .route("/projects/{id}/recurring", get(recurring::list).post(recurring::create))
        .route("/recurring/{id}", patch(recurring::update).delete(recurring::remove))
        .route("/recurring/{id}/trigger", post(recurring::trigger))
        // Metrics & burndown
        .route("/metrics", get(metrics::get_metrics))
        .route("/projects/{id}/burndown", get(metrics::burndown))
        // Custom fields
        .route("/projects/{id}/custom-fields", get(custom_fields::list).post(custom_fields::create))
        .route("/custom-fields/{id}", patch(custom_fields::update).delete(custom_fields::remove))
        .route("/issues/{id}/custom-values", get(custom_fields::get_values).put(custom_fields::set_values))
        .route("/issues/{id}/triage", post(triage::analyze))
        .route("/triage", get(triage::list_untriaged))
        .route("/triage/batch", post(triage::batch_triage))
        .route("/public/{slug}/email-intake", post(email_intake::intake))
        .route("/issues/{id}/attachments", get(attachments::list).post(attachments::create))
        .route("/issues/{id}/attachments/{att_id}", delete(attachments::remove))
        // Image uploads (used by NotionEditor for inline images)
        .route("/uploads", post(uploads::upload)
            .layer(DefaultBodyLimit::max(20 * 1024 * 1024))) // 20MB to fit base64-encoded 10MB images
        // Org members
        .route("/orgs/{org_id}/members", get(orgs::list_members))
        .route("/orgs/{org_id}/member-access", get(orgs::member_access::list))
        .route("/orgs/{org_id}/member-access/{user_id}", patch(orgs::member_access::change))
        .route("/orgs/{org_id}/settings", patch(orgs::update_settings))
        .route(
            "/orgs/{org_id}/notification-roles",
            get(notification_roles::get_org_roles).put(notification_roles::update_org_roles),
        )
        .route(
            "/orgs/{org_id}/notification-roles/members/{user_id}",
            put(notification_roles::assign_org_role),
        )
        .route("/orgs/{org_id}", get(orgs::get_one))
        // Admin (BAA-1)
        .route("/admin/orgs/{id}/plan", patch(admin::set_plan))
        .route("/admin/superadmin/check", get(admin::check_superadmin))
        .route("/admin/overview", get(admin::platform_overview))
        .route("/admin/users", get(admin::list_users))
        .route("/admin/superadmins", get(admin::list_super_admins).post(admin::add_super_admin))
        .route("/admin/superadmins/{email}", delete(admin::remove_super_admin))
        .route("/admin/users/{user_id}/plan", patch(admin::set_user_plan))
        .route("/admin/audit-log", get(admin::get_audit_log))
        .route("/billing", get(admin::get_billing))
        .route("/billing/ai-usage", get(admin::get_ai_usage))
        .route("/agent-config", get(agent_config::get_config).patch(agent_config::update_config))
        // Initiatives (BAA-9)
        .route("/initiatives", get(initiatives::list).post(initiatives::create))
        .route("/initiatives/{id}", get(initiatives::get_one).patch(initiatives::update).delete(initiatives::remove))
        .route("/initiatives/{id}/projects", post(initiatives::add_project))
        .route("/initiatives/{id}/projects/{project_id}", delete(initiatives::remove_project))
        // Import/Export (BAA-23)
        .route("/projects/{id}/export", get(import_export::export))
        .route("/projects/{id}/import", post(import_export::import))
        // Gamification
        .route("/gamification/me", get(gamification::get_me))
        .route("/gamification/heatmap", get(gamification::get_heatmap))
        .route("/gamification/stats", get(gamification::get_stats))
        .route("/gamification/dashboard", get(gamification::get_dashboard))
        .route("/projects/{id}/gamification", get(gamification::get_project_gamification))
        // Agent Sessions (live AI tracking)
        .route("/agent-sessions", post(agent_sessions::create))
        .route("/agent-sessions/{id}", get(agent_sessions::get_one).patch(agent_sessions::update))
        .route("/agent-sessions/{id}/publish", post(agent_sessions::publish).delete(agent_sessions::unpublish))
        .route("/agent-sessions/{id}/steps", get(agent_sessions::list_steps).post(agent_sessions::create_step))
        .route("/agent-sessions/{id}/stream", get(agent_sessions::stream_steps))
        .route("/issues/{id}/agent-sessions", get(agent_sessions::list_by_issue))
        .route("/public/runs/{token}", get(agent_sessions::get_public_run))
        // Ed25519 signed agent receipt (agent-receipts protocol) for the same run.
        // Verify with the org JWKS below; both are public to enable offline auditing.
        .route("/public/runs/{token}/receipt.json", get(agent_sessions::get_public_run_receipt))
        .route("/public/orgs/{org_id}/jwks.json", get(orgs::public_jwks))
        // OG image for public runs (SVG, 1200×630, cached 1h). Lives under /public/
        // so the existing auth-middleware exemption (`path.contains("/public/")`) covers it.
        .route("/public/og/run/{token}", get(og::render_run_svg))
        // Link-preview cards for shared issues/projects. Same `/public/` prefix
        // so the auth exemption above covers them; a crawler carries no token.
        .route("/public/og/issue/{token}", get(og_share::render_issue_svg))
        .route("/public/og/project/{token}", get(og_share::render_project_svg))
        // Read-only JSON for a shared object, so an agent can consume a link
        // that a human pasted at it without needing org credentials.
        .route("/public/issues/{token}", get(share::get_public_issue))
        // README badge for a tracked GitHub repo (public, cached 5 min).
        // The `{repo}` segment may include a `.svg` suffix (handler strips it).
        .route("/public/badge/repo/{owner}/{repo}", get(badge::render))
        // Project Context + Memory Layer
        .route("/projects/{id}/context", get(project_context::get_or_create).patch(project_context::update))
        .route("/projects/{id}/context/append", post(project_context::append))
        .route("/projects/{id}/memory", get(memory::list_project_memory).post(memory::create_project_memory))
        .route("/projects/{id}/memory/{memory_id}", delete(memory::delete_project_memory))
        .route("/memory/search", post(memory::search_memory))
        // Dependency Graph
        .route("/projects/{id}/dependency-graph", get(relations::dependency_graph))
        // Project Templates
        .route("/project-templates", get(project_templates::list).post(project_templates::create))
        .route("/project-templates/{id}", delete(project_templates::remove))
        // Dashboard summary (single-call for the whole dashboard page)
        .route("/dashboard/summary", get(dashboard::summary))
        // SSE real-time events
        .route("/events", get(sse::event_stream))
        // Slack (BAA-25)
        .route("/integrations/slack", get(slack::list).post(slack::create))
        .route("/integrations/slack/{id}", delete(slack::remove))
        .route("/integrations/slack/{id}/channels", patch(slack::update_channels));

    // Apply auth middleware and inject JWKS state
    // Layer order: last added runs first (outer). Auth needs JWKS, so JWKS must be outer.
    routes
        .layer(axum_mw::from_fn(auth_middleware))
        .layer(axum::Extension(jwks))
        .with_state(pool)
}
