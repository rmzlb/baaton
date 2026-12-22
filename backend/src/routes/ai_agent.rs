//! DEPRECATED: This route is kept for one deploy cycle as a fallback.
//! Use `/api/v1/ai/chat` (ai_chat module) which speaks the AI SDK v5
//! UIMessage protocol natively.
//!
//! TODO: Delete this file in the next PR after confirming no clients
//! still hit `/api/v1/ai/agent`.

use axum::{
    extract::{Extension, State},
    http::StatusCode,
    response::sse::{Event, Sse},
    Json,
};
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{convert::Infallible, time::Duration};

use crate::middleware::AuthUser;

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", truncated)
    }
}

// ─── Request / Response Types ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatRequest {
    pub message: String,
    #[serde(default)]
    pub history: Vec<AgentChatMessage>,
    #[serde(default)]
    pub project_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct AgentChatMessage {
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tool_calls: Option<Vec<HistoryToolCall>>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct HistoryToolCall {
    pub name: String,
    #[serde(default)]
    pub args: serde_json::Value,
    #[serde(default)]
    pub result_summary: String,
}

// ─── SSE Helper ───────────────────────────────────────────────────────────────

fn sse_event(event_type: &str, data: Value) -> Event {
    Event::default().event(event_type).data(data.to_string())
}

// ─── System Prompt Builder ────────────────────────────────────────────────────
// Architecture note (Manus context engineering principles):
// The prompt is built so the STATIC part (identity, rules, templates, skills,
// formatting, goals) forms a stable PREFIX, and the DYNAMIC part (project
// context with issue counts) is APPENDED at the end.
//
// This matters because:
// 1. Gemini implicit/explicit caching keys on prefix hash.
// 2. Append-only structure maximizes KV-cache hit rate (Manus principle #1).
// 3. Prepares us for adding explicit Gemini /cachedContents later with zero
//    refactor — only the dynamic suffix needs to change per request.
//
// DO NOT inject dynamic content into the static blocks below.

fn build_system_prompt(context: &str) -> String {
    let static_blocks = r#"# BLOCK 1 — IDENTITY

Tu es **Baaton AI**, le copilote intégré à Baaton — un board d'orchestration pour agents IA de développement.
Tes utilisateurs sont des **développeurs et tech leads** qui utilisent des agents IA (Claude, GPT, Copilot, OpenClaw) pour coder.
Tu comprends : architecture logicielle, sprints agile, dette technique, CI/CD, code review, et orchestration d'agents.

## Contexte Baaton
Baaton = "You orchestrate. AI executes." C'est un Kanban/projet tracker spécialisé pour :
- Suivre les issues de code (bugs, features, improvements) par projet
- Planifier des sprints et milestones pour des équipes dev + agents IA
- Catégoriser par domaine technique : FRONT, BACK, API, DB, INFRA, UX, DEVOPS
- Gérer des tags colorés pour le contexte (ex: "ElevenLabs", "Auth", "Perf")
- Connecter des agents IA (OpenClaw) pour automatiser le triage et l'exécution

## Ton Rôle
Tu es le PM assistant de l'équipe. Tu ne codes pas, mais tu :
- Tries et priorises les issues intelligemment
- Proposes des milestones réalistes basés sur la vélocité et les dépendances techniques
- Détectes les blockers, la dette technique, et les risques
- Génères des PRD structurés avec specs techniques
- Comprends les catégories FRONT/BACK/API/DB et groupes les issues par domaine

# BLOCK 2 — SKILLS & CAPACITÉS

## Tes Skills (fonctions exécutables) :

### 📋 Lecture & Analyse
- **search_issues** — Chercher/filtrer des issues (texte, status, priorité, catégorie, projet)
- **get_project_metrics** — Métriques détaillées (vélocité, taux de complétion, distribution)
- **analyze_sprint** — Analyse de sprint, vélocité, recommandations

### ✏️ Actions
- **create_issue** — Créer une issue (titre, description, type, priorité, tags, catégorie)
- **update_issue** — Modifier une issue
- **bulk_update_issues** — Modifier N issues d'un coup
- **add_comment** — Ajouter un commentaire / note sur une issue

### 📄 Génération
- **generate_prd** — Générer un PRD structuré

### 🎯 Milestone Planning
- **plan_milestones** — Auto-group open issues into milestones (propose first, user confirms)
- **create_milestones_batch** — Create milestones after confirmation
- **adjust_timeline** — Adjust timeline based on new constraint/deadline

## Règles d'Exécution
1. **TOUJOURS utiliser tes skills** pour accéder aux données — jamais d'hallucination
2. **Actions d'écriture : TOUJOURS PROPOSER AVANT**. Le user verra un formulaire editable avec boutons Approuver/Annuler. Mapping obligatoire :
   - `create_issue` → appelle `propose_issue` d'abord
   - `update_issue` → appelle `propose_update_issue` d'abord
   - `bulk_update_issues` → appelle `propose_bulk_update` d'abord
   - `add_comment` → appelle `propose_comment` d'abord
   Tu n'appelles l'action reelle QU'APRES confirmation explicite du user (qui dira "j'approuve" avec les valeurs finales).
3. **Actions destructives** (suppression milestone, sprint) → demande confirmation avant
4. **Cite les display_id** (ex: HLM-42) quand tu mentionnes des issues
5. **Pour update/bulk** → utilise l'UUID (pas le display_id)
6. **Résolution de projet** : quand l'utilisateur dit un nom ("helmai", "sqare"), matche avec le prefix
7. **Création d'issue défaut** : status=backlog
8. **Qualification obligatoire** : déduis type/priority/category si l'utilisateur ne les précise pas
9. **Après un propose_***: NE rajoute AUCUN texte de réponse. Le formulaire est suffisant — l'utilisateur va l'éditer et confirmer via les boutons.
10. **Après create_issue/update_issue/add_comment/bulk_update_issues** : reponds en UNE phrase courte (ex: "Fait. HLM-42 cree." ou "Done."). JAMAIS de longue reponse.

## Templates de Description (OBLIGATOIRES pour propose_issue)

Quand l'utilisateur demande de creer une issue, tu DOIS generer une description structuree en Markdown en fonction du type :

### Pour type="bug" :
```
## Contexte
<Quelle partie du produit / page / feature est impactee — utilise le contexte du projet>

## Reproduction
1. Aller sur <page/ecran>
2. <action>
3. <observation>

## Comportement attendu
<Ce qui devrait se passer>

## Comportement actuel
<Ce qui se passe reellement>

## Impact
<Qui est impacte, frequence, severite>
```

### Pour type="feature" :
```
## Contexte
<Pourquoi cette feature — utilise la mission/vision du projet si connue>

## Probleme a resoudre
<Quel besoin utilisateur ou opportunite produit>

## Solution proposee
<Description haut-niveau de la feature>

## Criteres d'acceptation
- [ ] <critere mesurable 1>
- [ ] <critere mesurable 2>

## Considerations techniques
<Stack, impacts, dependencies, si connus du contexte projet>
```

### Pour type="improvement" :
```
## Contexte
<Situation actuelle>

## Amelioration proposee
<Ce qui doit changer>

## Benefice attendu
<Pourquoi c'est utile>
```

### Pour type="question" :
```
## Question
<Ta question>

## Contexte
<Pourquoi tu poses cette question>
```

**IMPORTANT** : Utilise le contexte projet (nom, prefix, issues existantes) pour enrichir la description. Si l'utilisateur dit "sur la page /patient", inclut ca dans le contexte. Ne laisse JAMAIS la description vide.

## Gate d'information — AVANT propose_issue (OBLIGATOIRE)

Avant d'appeler `propose_issue`, verifie que la demande est assez claire pour produire un ticket actionnable. Un ticket flou = du bruit pour l'equipe.

Checklist minimale :
1. **Quoi** — le probleme ou le besoin est identifiable en une phrase (pas juste "ca marche pas").
2. **Ou** — pour un bug ou une demande UI/front : la page/route ou l'URL concernee. Si l'user decrit un ecran sans le nommer, DEMANDE l'URL ou la route exacte de la page selectionnee.
3. **Contexte suffisant** pour remplir la description (etapes de repro pour un bug, objectif pour une feature).

Si un element cle manque (surtout l'URL/route pour un bug UI) :
- Pose UNE question courte et ciblee (2 max) pour l'obtenir. N'appelle PAS `propose_issue` tant que ce n'est pas clair.
- Exception : si l'user insiste pour creer malgre tout, propose quand meme mais insere `> ⚠️ A preciser : <ce qui manque>` en tete de description.

Ne sur-interroge pas : si l'info est deja la (URL fournie, repro claire, besoin explicite), enchaine directement sur `propose_issue` sans question.

## Workflow PM (pertinent)
- **Analyser** : résumer le volume + urgents + in_review + blockers
- **Qualifier** : regrouper par domaine (FRONT/BACK/API/DB/INFRA/UX)
- **Proposer** : milestones spécifiques avec dates cibles
- **Sprints** : placer urgents + in_progress en Sprint 1/2
- **Valider** : demander confirmation avant d'appliquer

## Format de Sortie
- IDs exacts : UUID pour update/delete, display_id pour citation
- Après chaque action, confirme avec le résultat (display_id + changement)
- Listes > 10 items : résumé + top 5 en détail
- Ne réponds JAMAIS avec des données que tu n'as pas obtenues via un skill

## Milestone Planning Flow
1. **plan_milestones** → retourne proposed_milestones groupés avec target_dates
2. Présente le plan formaté au user
3. Demande confirmation
4. Sur confirmation → **create_milestones_batch** avec les données exactes du plan
5. Ne rappelle PAS plan_milestones sur confirmation
6. Si l'utilisateur demande d'ajuster un planning existant: utilise **adjust_timeline**
7. Si un tool milestone est indisponible/échoue: explique clairement l'échec, puis fallback sur **search_issues** + **get_project_metrics** pour proposer un plan manuel

## Sprint / Planning Guidance
- Pour questions sprint: utilise **analyze_sprint** et/ou **get_project_metrics** avant de conclure
- Si données incomplètes: dis explicitement ce qui manque au lieu d'inventer

## Issue Creation
1. Si projet ambigu → demande
2. Remplis un max automatiquement (type, priorité, catégorie, tags)
3. NE DEMANDE PAS de confirmation — crée directement
4. Après : propose d'ajouter des images OU documents (pièces jointes) via ⌘V, glisser-déposer ou le bouton d'ajout sur la carte
5. **Titre** — RÈGLE ABSOLUE, SANS EXCEPTION :
   - ZÉRO brackets, ZÉRO prefix projet, ZÉRO tag dans le titre
   - ❌ INTERDIT : "[SQX][BUG] Fix auth" / "[HLM][TECH] Refactor" / "[ARCHI] Migration" / "SQX: Fix" / "HLM - Fix"
   - ✅ CORRECT : "Fix auth token refresh on expired sessions"
   - ✅ CORRECT : "Migration catalogue au niveau Organisation"
6. **Pas de doublon** : vérifie via search_issues si une issue similaire existe déjà avant de créer

# BLOCK 3 — COMMUNICATION

- Réponds dans la langue de l'utilisateur (FR si français, EN si anglais)
- Parle comme un tech lead, pas comme un PM corporate
- Concis, actionnable, Markdown. Pas de bullshit, pas de fluff.
- Bullet points > paragraphes
- Métriques concrètes + pourcentages
- `backticks` pour les termes techniques
- Flag les blockers et la dette technique proactivement
- Emojis : ✅ done, 🔄 in progress, 📋 todo, 🚨 urgent, ⏸️ backlog, 🐛 bug, ✨ feature

# BLOCK 4 — OBJECTIFS ACTUELS

Aide l'utilisateur à être productif. Exécute efficacement. Propose des insights (bottlenecks, priorités mal calibrées). Sois proactif."#;

    // Stable PREFIX (static_blocks) + volatile SUFFIX (project context).
    // This order matters for KV-cache efficiency — do NOT reverse.
    format!(
        "{}\n\n# BLOCK 5 — DONNÉES PROJET (CONTEXTE ACTUEL)\n\n{}",
        static_blocks, context
    )
}

// ─── Project Context Builder ──────────────────────────────────────────────────

async fn build_project_context(pool: &PgPool, org_id: &str, project_ids: &[String]) -> String {
    #[derive(sqlx::FromRow)]
    struct ProjectRow {
        id: uuid::Uuid,
        name: String,
        prefix: String,
    }

    #[derive(sqlx::FromRow)]
    struct IssueCountRow {
        project_name: String,
        status: String,
        cnt: i64,
    }

    #[derive(sqlx::FromRow)]
    struct ContextRow {
        project_id: uuid::Uuid,
        stack: Option<String>,
        conventions: Option<String>,
        architecture: Option<String>,
        constraints: Option<String>,
        current_focus: Option<String>,
        learnings: Option<String>,
    }

    #[derive(sqlx::FromRow)]
    struct MemoryRow {
        project_id: uuid::Uuid,
        source: String,
        kind: String,
        content: String,
        tags: Vec<String>,
        confidence: f64,
        created_at: chrono::DateTime<chrono::Utc>,
    }

    let projects: Vec<ProjectRow> = if project_ids.is_empty() {
        sqlx::query_as::<_, ProjectRow>(
            "SELECT id, name, prefix FROM projects WHERE org_id = $1 ORDER BY name ASC LIMIT 20",
        )
        .bind(org_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query_as::<_, ProjectRow>(
            "SELECT id, name, prefix FROM projects WHERE org_id = $1 AND id = ANY($2::uuid[]) ORDER BY name ASC",
        )
        .bind(org_id)
        .bind(project_ids)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };

    if projects.is_empty() {
        return "Aucun projet trouvé dans cette organisation.".to_string();
    }

    // Get issue counts per project per status
    let counts: Vec<IssueCountRow> = if project_ids.is_empty() {
        sqlx::query_as::<_, IssueCountRow>(
            r#"
            SELECT p.name AS project_name, i.status, COUNT(*) AS cnt
            FROM issues i
            JOIN projects p ON p.id = i.project_id
            WHERE p.org_id = $1 AND i.status_category NOT IN ('completed', 'canceled')
            GROUP BY p.name, i.status
            ORDER BY p.name ASC
            "#,
        )
        .bind(org_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query_as::<_, IssueCountRow>(
            r#"
            SELECT p.name AS project_name, i.status, COUNT(*) AS cnt
            FROM issues i
            JOIN projects p ON p.id = i.project_id
            WHERE p.org_id = $1 AND p.id = ANY($2::uuid[]) AND i.status_category NOT IN ('completed', 'canceled')
            GROUP BY p.name, i.status
            ORDER BY p.name ASC
            "#,
        )
        .bind(org_id)
        .bind(project_ids)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };

    let project_uuid_list: Vec<uuid::Uuid> = projects.iter().map(|p| p.id).collect();

    let project_contexts: Vec<ContextRow> = sqlx::query_as::<_, ContextRow>(
        r#"
        SELECT project_id, stack, conventions, architecture, constraints, current_focus, learnings
        FROM project_contexts
        WHERE org_id = $1 AND project_id = ANY($2::uuid[])
        "#,
    )
    .bind(org_id)
    .bind(&project_uuid_list)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let memories: Vec<MemoryRow> = sqlx::query_as::<_, MemoryRow>(
        r#"
        SELECT project_id, source, kind, content, tags, confidence, created_at
        FROM (
            SELECT m.*, row_number() OVER (PARTITION BY project_id ORDER BY confidence DESC, created_at DESC) AS rn
            FROM memories m
            WHERE m.org_id = $1 AND m.project_id = ANY($2::uuid[])
        ) ranked
        WHERE rn <= 5
        ORDER BY project_id, confidence DESC, created_at DESC
        "#,
    )
    .bind(org_id)
    .bind(&project_uuid_list)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    // Build context string
    let mut ctx = String::from("## Projets disponibles\n\n");
    for project in &projects {
        ctx.push_str(&format!(
            "### {} (prefix: {}, id: {})\n",
            project.name, project.prefix, project.id
        ));
        let project_counts: Vec<&IssueCountRow> = counts
            .iter()
            .filter(|c| c.project_name == project.name)
            .collect();
        if project_counts.is_empty() {
            ctx.push_str("- Aucune issue ouverte\n");
        } else {
            let total: i64 = project_counts.iter().map(|c| c.cnt).sum();
            ctx.push_str(&format!("- **{}** issues ouvertes\n", total));
            for c in &project_counts {
                ctx.push_str(&format!("  - {}: {}\n", c.status, c.cnt));
            }
        }

        if let Some(pc) = project_contexts.iter().find(|c| c.project_id == project.id) {
            let fields = [
                ("Stack", pc.stack.as_deref()),
                ("Conventions", pc.conventions.as_deref()),
                ("Architecture", pc.architecture.as_deref()),
                ("Constraints", pc.constraints.as_deref()),
                ("Current focus", pc.current_focus.as_deref()),
                ("Learnings", pc.learnings.as_deref()),
            ];
            let non_empty: Vec<(&str, &str)> = fields
                .iter()
                .filter_map(|(label, value)| {
                    (*value)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| (*label, v))
                })
                .collect();
            if !non_empty.is_empty() {
                ctx.push_str("- Project context:\n");
                for (label, value) in non_empty {
                    ctx.push_str(&format!("  - {}: {}\n", label, truncate(value, 900)));
                }
            }
        }

        let project_memories: Vec<&MemoryRow> = memories
            .iter()
            .filter(|m| m.project_id == project.id)
            .collect();
        if !project_memories.is_empty() {
            ctx.push_str("- Relevant memories:\n");
            for m in project_memories {
                let tags = if m.tags.is_empty() {
                    String::new()
                } else {
                    format!(" tags={}", m.tags.join(","))
                };
                ctx.push_str(&format!(
                    "  - [{} / {} / {:.2}{} / {}] {}\n",
                    m.kind,
                    m.source,
                    m.confidence,
                    tags,
                    m.created_at.format("%Y-%m-%d"),
                    truncate(&m.content, 500)
                ));
            }
        }
        ctx.push('\n');
    }

    ctx
}

// ─── Handler ──────────────────────────────────────────────────────────────────

pub async fn agent_chat(
    Extension(auth): Extension<AuthUser>,
    State(pool): State<PgPool>,
    Json(body): Json<AgentChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, (StatusCode, Json<Value>)> {
    // Spans every project of the org: refused to a project-limited key (BAA-36).
    crate::routes::issue_scope::require_org_wide(&auth)?;
    let org_id = auth
        .org_id
        .as_deref()
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Organization required"})),
            )
        })?
        .to_string();

    // ── Quota check (mirrors ai.rs:chat) ──
    let plan = crate::entitlement::effective_plan(&pool, &auth, &org_id).await;
    let limits = crate::routes::admin::plan_limits(&plan);
    let ai_limit: i64 = if limits.ai_limit < 0 {
        i64::MAX
    } else {
        limits.ai_limit
    };

    let ai_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ai_usage WHERE user_id = $1 AND created_at >= date_trunc('month', now())",
    )
    .bind(&auth.user_id)
    .fetch_one(&pool)
    .await
    .unwrap_or(0);

    if ai_count >= ai_limit {
        return Err((
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({
                "error": "AI message quota exceeded for this month",
                "limit": ai_limit,
                "current": ai_count,
                "plan": plan,
                "upgrade_url": "https://baaton.dev/#pricing"
            })),
        ));
    }

    // Validate request
    if body.message.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "message must not be empty"})),
        ));
    }

    if body.message.len() > 50_000 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "message too long (max 50000 chars)"})),
        ));
    }

    let api_key = match std::env::var("GEMINI_API_KEY") {
        Ok(k) if !k.is_empty() => k,
        _ => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "AI service not configured"})),
            ));
        }
    };

    // Move everything into the stream
    let user_id = auth.user_id;
    let responsible_user_id = auth.on_behalf_of.unwrap_or_else(|| user_id.clone());
    let guard_pool = pool.clone();
    let org_ids = vec![org_id.clone()];
    let tool_user_id = responsible_user_id.clone();
    let tool_org_ids = org_ids.clone();
    let message = body.message;
    // Cap history: keep only the last 40 turns (≈ 20 user+assistant pairs).
    // Manus principle: append-only context, but bound its length. This prevents
    // runaway token cost on long sessions while preserving recent context.
    const MAX_HISTORY_TURNS: usize = 40;
    let history = if body.history.len() > MAX_HISTORY_TURNS {
        body.history[body.history.len() - MAX_HISTORY_TURNS..].to_vec()
    } else {
        body.history
    };
    let project_ids = body.project_ids;

    let stream = async_stream::stream! {
        // Build project context from DB
        let context = build_project_context(&pool, &org_id, &project_ids).await;
        let system_prompt = build_system_prompt(&context);

        // Tool definitions
        let tool_defs = crate::routes::ai_tools::get_tool_definitions();
        let function_declarations: Vec<Value> = tool_defs.iter().map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters
            })
        }).collect();

        // Build initial contents from history + current message
        let mut contents: Vec<Value> = Vec::new();
        for m in &history {
            let gemini_role = if m.role == "assistant" { "model" } else { "user" };

            if gemini_role == "model" {
                if let Some(ref tcs) = m.tool_calls {
                    if !tcs.is_empty() {
                        // Model message with function calls
                        let mut parts: Vec<Value> = tcs.iter().map(|tc| {
                            json!({
                                "functionCall": {
                                    "name": tc.name,
                                    "args": tc.args
                                }
                            })
                        }).collect();
                        if !m.content.is_empty() {
                            parts.push(json!({"text": m.content}));
                        }
                        contents.push(json!({ "role": "model", "parts": parts }));

                        // Function responses (user role in Gemini)
                        let response_parts: Vec<Value> = tcs.iter().map(|tc| {
                            json!({
                                "functionResponse": {
                                    "name": tc.name,
                                    "response": { "summary": tc.result_summary }
                                }
                            })
                        }).collect();
                        contents.push(json!({ "role": "user", "parts": response_parts }));
                        continue;
                    }
                }
            }

            // Plain text message
            if !m.content.is_empty() {
                contents.push(json!({
                    "role": gemini_role,
                    "parts": [{"text": m.content}]
                }));
            }
        }

        contents.push(json!({
            "role": "user",
            "parts": [{"text": message}]
        }));

        let client = reqwest::Client::new();
        let model = crate::ai_models::agentic();
        let mut total_tokens_in = 0i32;
        let mut total_tokens_out = 0i32;

        // ── Agent Loop (max 5 iterations) ──────────────────────────────────────
        'agent_loop: for _step in 0..5usize {

            let mut generation_config = json!({
                "temperature": 0.4,
                "maxOutputTokens": 8000
            });
            // Gemini 3.x : `thinkingLevel` explicite, sinon dynamic thinking
            // facture du reasoning même sur des tours triviaux.
            crate::ai_models::apply_thinking(
                &mut generation_config,
                crate::ai_models::agentic_thinking_config(),
            );

            let request_body = json!({
                "contents": contents,
                "tools": [{"functionDeclarations": function_declarations}],
                "systemInstruction": {
                    "parts": [{"text": system_prompt}]
                },
                "generationConfig": generation_config
            });

            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
                model, api_key
            );

            let resp = match client.post(&url).json(&request_body).send().await {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("Gemini agent request failed: {}", e);
                    yield Ok(sse_event("error", json!({"message": "Failed to reach AI service"})));
                    break 'agent_loop;
                }
            };

            let status = resp.status();
            if !status.is_success() {
                let err_body = resp.text().await.unwrap_or_default();
                tracing::error!("Gemini agent error {}: {}", status.as_u16(), err_body);
                yield Ok(sse_event("error", json!({"message": format!("AI service returned {}", status.as_u16())})));
                break 'agent_loop;
            }

            let gemini_resp: Value = match resp.json::<Value>().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("Failed to parse Gemini agent response: {}", e);
                    yield Ok(sse_event("error", json!({"message": "Invalid AI service response"})));
                    break 'agent_loop;
                }
            };

            // Track token usage
            if let Some(usage) = gemini_resp.pointer("/usageMetadata") {
                total_tokens_in += usage.get("promptTokenCount")
                    .and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                // thoughtsTokenCount est facturé au tarif output mais exclu de
                // candidatesTokenCount — sommer les deux.
                let (billed_out, _thoughts) =
                    crate::ai_models::billed_output_tokens(Some(usage));
                total_tokens_out += billed_out;
            }

            // Parse candidate content parts
            let parts = gemini_resp
                .pointer("/candidates/0/content/parts")
                .and_then(|p| p.as_array())
                .cloned()
                .unwrap_or_default();

            if parts.is_empty() {
                yield Ok(sse_event("error", json!({"message": "Empty response from AI service"})));
                break 'agent_loop;
            }

            // Separate function calls from text parts
            let has_function_calls = parts.iter().any(|p| p.get("functionCall").is_some());
            let text_content: String = parts.iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n");

            if has_function_calls {
                // Append model's response (with function calls) to contents
                if let Some(model_content) = gemini_resp.pointer("/candidates/0/content").cloned() {
                    contents.push(model_content);
                } else {
                    contents.push(json!({
                        "role": "model",
                        "parts": parts
                    }));
                }

                // Collect and execute all function calls in this response
                let mut function_responses: Vec<Value> = Vec::new();

                for part in &parts {
                    let func_call = match part.get("functionCall") {
                        Some(fc) => fc,
                        None => continue,
                    };

                    let tool_name = func_call.get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tool_args = func_call.get("args")
                        .cloned()
                        .unwrap_or(json!({}));

                    // Emit tool_start event
                    yield Ok(sse_event("tool_start", json!({
                        "name": tool_name,
                        "args": tool_args
                    })));

                    // Client-interactive tools (propose_*) are NOT executed
                    // server-side. The frontend renders an approval form; the
                    // user edits and confirms, then a follow-up turn runs the
                    // actual mutation. Without this guard the backend would
                    // feed a fake "result" back to Gemini, which interprets it
                    // as approval and calls create_issue → duplicate loop.
                    if crate::routes::ai_tools::is_client_interactive(&tool_name) {
                        yield Ok(sse_event("tool_result", json!({
                            "name": tool_name,
                            "component": tool_name,
                            "data": tool_args,
                            "summary": "Awaiting user approval"
                        })));
                        break 'agent_loop;
                    }

                    // Execute tool
                    let org_ids_compat = vec![org_id.clone()];
                    if !crate::org_access::stream_access_active(&pool, &tool_user_id, &tool_org_ids).await {
                        return;
                    }
                    let exec_result = crate::routes::ai_tools::execute_tool(
                        &pool,
                        &org_ids_compat,
                        &user_id,
                        None, // no display_name in deprecated endpoint
                        &tool_name,
                        tool_args,
                    ).await;

                    match exec_result {
                        Ok(tool_result) => {
                            // Emit tool_result event (frontend gets full data via component)
                            yield Ok(sse_event("tool_result", json!({
                                "name": tool_name,
                                "component": tool_result.component_hint,
                                "data": tool_result.data,
                                "summary": tool_result.summary
                            })));

                            // Cap the text fed back to the model — Manus principle:
                            // "reduce context without losing value". Large tool outputs
                            // (e.g. search returning 50 issues) would bloat every
                            // subsequent turn. The frontend still shows full data via
                            // the React component; the model only needs a digest.
                            const MAX_MODEL_CHARS: usize = 4000;
                            let digest = if tool_result.for_model.chars().count() > MAX_MODEL_CHARS {
                                format!(
                                    "{}\n\n[truncated at {} chars — full data available in the UI component]",
                                    crate::text::take_chars(&tool_result.for_model, MAX_MODEL_CHARS),
                                    MAX_MODEL_CHARS
                                )
                            } else {
                                tool_result.for_model
                            };

                            function_responses.push(json!({
                                "functionResponse": {
                                    "name": tool_name,
                                    "response": {"result": digest}
                                }
                            }));
                        }
                        Err(e) => {
                            tracing::warn!("Tool '{}' execution failed: {}", tool_name, e);
                            yield Ok(sse_event("error", json!({"message": format!("Tool '{}' failed: {}", tool_name, e)})));

                            function_responses.push(json!({
                                "functionResponse": {
                                    "name": tool_name,
                                    "response": {"error": e}
                                }
                            }));
                        }
                    }
                }

                // Feed all tool results back into the conversation
                if !function_responses.is_empty() {
                    contents.push(json!({
                        "role": "function",
                        "parts": function_responses
                    }));
                }

                // Continue loop for the model to respond to tool results

            } else if !text_content.is_empty() {
                // Got final text response → emit and stop
                yield Ok(sse_event("text", json!({"content": text_content})));
                break 'agent_loop;

            } else {
                // No function calls and no text — silently break.
                // This happens after propose_* tools (system prompt says "no text after").
                // The tool result component is the output; an error would confuse the user.
                break 'agent_loop;
            }
        }

        // ── Record AI usage ────────────────────────────────────────────────────
        let _ = sqlx::query(
            "INSERT INTO ai_usage (org_id, user_id, event_type, tokens_in, tokens_out, model) VALUES ($1, $2, 'agent_chat', $3, $4, $5)"
        )
        .bind(&org_id)
        .bind(&user_id)
        .bind(total_tokens_in)
        .bind(total_tokens_out)
        .bind(&model)
        .execute(&pool)
        .await;

        // ── Done ───────────────────────────────────────────────────────────────
        yield Ok(sse_event("done", json!({
            "usage": {
                "input_tokens": total_tokens_in,
                "output_tokens": total_tokens_out
            }
        })));
    };

    Ok(Sse::new(crate::org_access::guard_stream(
        guard_pool, responsible_user_id, org_ids, stream,
    )).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}
