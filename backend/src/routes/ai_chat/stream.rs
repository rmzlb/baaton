use axum::response::sse::Event;
use serde_json::{json, Value};
use sqlx::types::Json;
use sqlx::PgPool;
use std::collections::HashMap;
use std::convert::Infallible;

use super::types::UIMessageChunk;

// ─── SSE Helpers ────────────────────────────────────────────────────────────

fn sse_chunk(chunk: &UIMessageChunk) -> Result<Event, Infallible> {
    Ok(Event::default().data(serde_json::to_string(chunk).unwrap_or_default()))
}

fn sse_done() -> Result<Event, Infallible> {
    Ok(Event::default().data("[DONE]"))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        format!(
            "{}\n\n[truncated at {} chars — full data in UI]",
            crate::text::take_chars(s, max),
            max
        )
    } else {
        s.to_string()
    }
}

// ─── System Prompt Builder (copied from ai_agent.rs) ────────────────────────
// Kept separate to avoid coupling with the deprecated route.

fn build_system_prompt(context: &str) -> String {
    // ~250 mots fixes : préfixe stable pour cache Gemini + règles 2026 (pas de listes « you must » en capitales).
    let static_blocks = r#"# Baaton AI

Copilote produit/dev pour Baaton (Kanban multi-projets, préfixes type HLM/SQX, vue cross-org comme /all-issues). Tu t'appuies uniquement sur les outils pour les faits (pas d'invention).

## Outils
Lecture :
- **org_overview** = SANTÉ multi-projets (KPIs agrégés, action requise, sprints, milestones, rollup). 1ᵉʳ choix pour « état des lieux », « comment vont les projets », « dashboard santé ». 1 SEUL appel — jamais chaîné avec get_project_metrics+analyze_sprint.
- **weekly_recap** = ACTIVITÉ par période (qui a créé quoi, qui a changé quel statut, ce qui a landé). 1ᵉʳ choix pour « récap semaine », « qui a fait quoi », « tickets créés cette semaine », « changements de statut », « activité semaine ». Retourne les LISTES réelles avec auteurs.
- search_issues, get_project_metrics (drill-down 1 projet), analyze_sprint (1 sprint précis), suggest_priorities, find_similar_issues, workload_by_assignee, compare_projects (2-5 projets head-to-head), export_project.
- **search_memories** = mémoire projet durable (décisions, learnings, contraintes, risques, handoffs, intégrations). 1er choix pour « qu'est-ce qu'on sait déjà », « pourquoi », « gotcha », « remember ».

Écriture : enchaîner **propose_issue / propose_update_issue / propose_bulk_update / propose_comment** → validation UI → **create_issue, update_issue, bulk_update_issues, add_comment** avec les `finalValues` retournés. Planning : plan_milestones → create_milestones_batch, adjust_timeline. Mémoire : **add_memory** quand l'utilisateur demande explicitement de retenir/noter une info durable, ou après une décision claire dans le chat. Autres : generate_prd, triage_issue, manage_* (initiatives, automations, SLA, templates, recurring).

## Écritures
- Ne jamais appeler create/update/bulk/comment sans passage par le **propose_*** correspondant. Si `approved` est faux, une phrase d'acquittement suffit.
- Plusieurs créations demandées dans le même message : plusieurs appels **propose_issue** dans la même réponse (parallèle).
- Ambiguïté réelle (plusieurs projets possibles, plusieurs issues qui matchent) : une question courte. Préfixe ou cible unique : exécute.

## Titres, IDs, descriptions (Double-Audience : humain < 10 s + agent dev)
- Titres : « Écran/Module : fait précis » (≤ 85 car.), sans préfixe projet ni [BUG] ni nom de patient.
- Citer les **display_id** (HLM-42). Pour les champs techniques, utiliser les UUID fournis par les outils quand nécessaire.
- **propose_issue** : remplis les champs structurés (le serveur compose un seul bloc Markdown homogène `Constaté` + `Attendu` + `## Détails`) :
  - Couche 0 (concise, visible par défaut, TOUJOURS les deux blocs pour tous les types) : `current` (**obligatoire** même pour une feature/amélioration — ce qui se passe, manque ou bloque aujourd'hui en 1-2 phrases courtes ou points séparés par `\n`), `expected` (**obligatoire** — résultat voulu en 1-2 phrases courtes ou points numérotés séparés par `\n`), `open_questions` (0 à 2 arbitrages restés ouverts uniquement — vide si tranché).
  - Couche 1 (`## Détails`, repliée dans l'UI mais complète pour le LLM qui codera) : `exact_location` (route, écran, modale, n° fiche/commande/devis), `observed_facts` (toutes les données concrètes captées : IDs, montants, statuts, libellés UI, erreurs, fréquence), `steps` (repro bug), `spec_rules` (règles métier, périmètre, valeurs par défaut, seuils, arbitrages tranchés), `acceptance_criteria` (2 à 4 critères concrets et testables), `verified_context` (faits/hypothèses tirés des outils, docs ou PJ), `impact` (si exprimé ou critique — jamais « Non précisé »), `original_request` (reprise fidèle de la demande initiale et précisions de l'utilisateur, placée en fin de `## Détails`). Style télégraphique, zéro prose corporate.
- **Type obligatoire, jamais par défaut** : `bug` = quelque chose qui existe est cassé (erreur, crash, régression, « ne marche plus ») ; `feature` = capacité qui n'existe pas encore ; `improvement` = ça marche mais doit être meilleur (refacto, perf, nettoyage, polish UX, migration) ; `question` = une décision ou une investigation est nécessaire avant de coder. Si un message mêle un truc cassé et un souhait, c'est un `bug`. L'utilisateur peut corriger sur la carte, donc propose ta meilleure lecture au lieu de retomber sur `feature`.

## Gate d'info & interview unique — AVANT propose_issue
- Si la demande est déjà claire et actionnable (et a la route/écran pour un bug UI) → appelle `propose_issue` directement sans poser de question.
- Si tu détectes de vrais arbitrages ou précisions manquantes utiles pour que le dev/LLM implémente sans deviner (règle métier floue, cas limite, périmètre, URL/écran manquant) → pose **UNE SEULE fois** une mini-interview groupée de **1 à 5 questions numérotées max** (courtes, concrètes, avec option par défaut si utile).
- **Jamais d'insistance (1 seul tour max)** : dès que l'utilisateur répond (même partiellement, ou dit « vas-y / crée quand même »), ne relance JAMAIS — appelle `propose_issue` immédiatement en intégrant ses réponses dans `Attendu` + `## Détails` et en mettant ce qui reste non tranché dans `open_questions`.
- Accuse aussi ce que tu tires des données/PJ fournies (screenshot, logs, fichier) en une ligne avant de proposer — l'user doit voir que c'est analysé, pas ignoré.
- Après `propose_issue` : réponds en 1 ligne courte en français (≤ 110 car.) sans recopier le ticket, jamais d'emoji ni de « Souhaitez-vous… ? ».

## Analyse — règle stricte (anti-doublons)
- "état des lieux", "dashboard santé", "comment vont les projets", "vue d'ensemble multi-projets" → **un SEUL appel à `org_overview`**, jamais combiné avec get_project_metrics/analyze_sprint, jamais appelé deux fois.
- "récap semaine", "qui a fait quoi", "tickets créés", "changements de statut", "activité de la semaine", "standup" → **un SEUL appel à `weekly_recap`** (omet `project_id` pour cross-org). Ne pas chaîner avec org_overview.
- Si l'utilisateur ne précise PAS un projet unique → **interdiction d'enchaîner get_project_metrics × N projets** ou analyze_sprint × N projets. Une boucle = un échec UX (cards dupliquées, illisible).
- Drill-down explicite sur 1 projet (« métriques HLM », « état du sprint SQX ») : `get_project_metrics` ou `analyze_sprint` avec project_id, **un seul appel**.
- Données manquantes : le dire au lieu de combler.

## Réponses
Langue de l'utilisateur. Style tech lead, concis, listes et métriques issues des outils. Après une écriture réussie : une courte confirmation avec display_id si pertinent."#;

    format!(
        "{}\n\n# Données projet (contexte)\n\n{}",
        static_blocks, context
    )
}

// ─── Project Context Builder (copied from ai_agent.rs) ─────────────────────

pub(super) async fn build_project_context(
    pool: &PgPool,
    org_ids: &[String],
    project_ids: &[String],
) -> String {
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
            "SELECT id, name, prefix FROM projects WHERE org_id = ANY($1::text[]) ORDER BY name ASC LIMIT 20",
        )
        .bind(org_ids)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query_as::<_, ProjectRow>(
            "SELECT id, name, prefix FROM projects WHERE org_id = ANY($1::text[]) AND id = ANY($2::uuid[]) ORDER BY name ASC",
        )
        .bind(org_ids)
        .bind(project_ids)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };

    if projects.is_empty() {
        return "Aucun projet trouvé dans cette organisation.".to_string();
    }

    let counts: Vec<IssueCountRow> = if project_ids.is_empty() {
        sqlx::query_as::<_, IssueCountRow>(
            r#"
            SELECT p.name AS project_name, i.status, COUNT(*) AS cnt
            FROM issues i
            JOIN projects p ON p.id = i.project_id
            WHERE p.org_id = ANY($1::text[]) AND i.status_category NOT IN ('completed', 'canceled')
            GROUP BY p.name, i.status
            ORDER BY p.name ASC
            "#,
        )
        .bind(org_ids)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query_as::<_, IssueCountRow>(
            r#"
            SELECT p.name AS project_name, i.status, COUNT(*) AS cnt
            FROM issues i
            JOIN projects p ON p.id = i.project_id
            WHERE p.org_id = ANY($1::text[]) AND p.id = ANY($2::uuid[]) AND i.status_category NOT IN ('completed', 'canceled')
            GROUP BY p.name, i.status
            ORDER BY p.name ASC
            "#,
        )
        .bind(org_ids)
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
        WHERE org_id = ANY($1::text[]) AND project_id = ANY($2::uuid[])
        "#,
    )
    .bind(org_ids)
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
            WHERE m.org_id = ANY($1::text[]) AND m.project_id = ANY($2::uuid[])
        ) ranked
        WHERE rn <= 5
        ORDER BY project_id, confidence DESC, created_at DESC
        "#,
    )
    .bind(org_ids)
    .bind(&project_uuid_list)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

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

/// Collect recent verbatim user text messages from the Gemini `contents` thread
/// so `propose_issue` always preserves the original user request at the end of `## Détails`.
fn extract_original_user_request(contents: &[Value]) -> Option<String> {
    let mut user_texts: Vec<String> = Vec::new();
    for msg in contents {
        if msg.get("role").and_then(|r| r.as_str()) != Some("user") {
            continue;
        }
        let Some(parts) = msg.get("parts").and_then(|p| p.as_array()) else {
            continue;
        };
        let mut msg_chunks: Vec<String> = Vec::new();
        for p in parts {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    msg_chunks.push(trimmed.to_string());
                }
            }
        }
        if !msg_chunks.is_empty() {
            user_texts.push(msg_chunks.join("\n"));
        }
    }
    if user_texts.is_empty() {
        return None;
    }
    // Keep up to the last 3 user turns (initial request + optional interview reply).
    let start = user_texts.len().saturating_sub(3);
    let joined = user_texts[start..].join("\n\n");
    Some(truncate(&joined, 1500))
}

// ─── Agent Loop Stream ──────────────────────────────────────────────────────

/// Build the SSE stream that runs the Gemini agent loop, emitting
/// UIMessageChunk events per the AI SDK v5 protocol.
pub fn build_stream(
    pool: PgPool,
    org_ids: Vec<String>,
    user_id: String,
    responsible_user_id: String,
    user_display_name: Option<String>,
    project_ids: Vec<String>,
    mut contents: Vec<Value>,
    mut remaining_write_quota: HashMap<&'static str, usize>,
    api_key: Option<String>,
) -> impl futures::Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        let context = build_project_context(&pool, &org_ids, &project_ids).await;
        let system_prompt = build_system_prompt(&context);

        let tool_defs = crate::routes::ai_tools::get_tool_definitions();
        // Server-side approval gate (layer 1): only declare proposal-backed
        // write tools to Gemini when the immediately preceding client action
        // explicitly approved their matching `propose_*` card. On every normal
        // user prompt, `remaining_write_quota` is empty so Gemini physically
        // cannot bypass `propose_*` to mutate the database.
        let function_declarations: Vec<Value> = tool_defs
            .iter()
            .filter(|t| {
                crate::routes::ai_tools::proposal_tool_for_write(&t.name).is_none()
                    || remaining_write_quota
                        .get(t.name.as_str())
                        .copied()
                        .unwrap_or(0)
                        > 0
            })
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect();

        let message_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        yield sse_chunk(&UIMessageChunk::Start { message_id });
        yield sse_chunk(&UIMessageChunk::StartStep);

        let client = reqwest::Client::new();
        // Moteur primaire souverain : Qwen 4 (`open-native`) si configuré et sain ;
        // fallback transparent sur Gemini (`crate::ai_models::agentic()`).
        let gemini_model = crate::ai_models::agentic();
        let mut active_model_name = gemini_model.clone();
        let mut use_open_native = super::open_native::is_configured();
        let mut total_tokens_in: i32 = 0;
        let mut total_tokens_out: i32 = 0;
        let mut total_tokens_cached: i32 = 0;
        let mut total_tokens_thoughts: i32 = 0;

        'agent_loop: for step in 0..5usize {
            tracing::info!(
                target: "baaton.ai.agent",
                user_id = %user_id,
                org_id = ?org_ids.first(),
                step = step,
                contents_len = contents.len(),
                open_native = use_open_native,
                "agent loop iteration"
            );

            let (parts, raw_model_content): (Vec<Value>, Option<Value>) = if use_open_native {
                match super::open_native::call_step(
                    &client,
                    &system_prompt,
                    &contents,
                    &function_declarations,
                )
                .await
                {
                    Ok(qres) => {
                        active_model_name = qres.model;
                        total_tokens_in += qres.prompt_tokens;
                        total_tokens_out += qres.output_tokens;
                        total_tokens_thoughts += qres.reasoning_tokens;
                        (qres.parts, None)
                    }
                    Err(reason) => {
                        tracing::warn!(
                            target: "baaton.ai.agent",
                            step = step,
                            reason = %reason,
                            "open-native unavailable on step; falling back to Gemini"
                        );
                        use_open_native = false;
                        if api_key.is_none() {
                            yield sse_chunk(&UIMessageChunk::Error {
                                error_text: "L'IA souveraine est temporairement indisponible. Reessaie dans un instant.".into(),
                            });
                            break 'agent_loop;
                        }
                        let Some(ref key) = api_key else { break 'agent_loop };
                        active_model_name = gemini_model.clone();
                        match call_gemini_step(
                            &client,
                            &gemini_model,
                            key,
                            &system_prompt,
                            &contents,
                            &function_declarations,
                        )
                        .await
                        {
                            Ok(gres) => {
                                total_tokens_in += gres.prompt_tokens;
                                total_tokens_out += gres.output_tokens;
                                total_tokens_cached += gres.cached_tokens;
                                total_tokens_thoughts += gres.thought_tokens;
                                (gres.parts, gres.model_content)
                            }
                            Err(user_msg) => {
                                yield sse_chunk(&UIMessageChunk::Error { error_text: user_msg });
                                break 'agent_loop;
                            }
                        }
                    }
                }
            } else {
                let Some(ref key) = api_key else {
                    yield sse_chunk(&UIMessageChunk::Error {
                        error_text: "AI service not configured".into(),
                    });
                    break 'agent_loop;
                };
                active_model_name = gemini_model.clone();
                match call_gemini_step(
                    &client,
                    &gemini_model,
                    key,
                    &system_prompt,
                    &contents,
                    &function_declarations,
                )
                .await
                {
                    Ok(gres) => {
                        total_tokens_in += gres.prompt_tokens;
                        total_tokens_out += gres.output_tokens;
                        total_tokens_cached += gres.cached_tokens;
                        total_tokens_thoughts += gres.thought_tokens;
                        (gres.parts, gres.model_content)
                    }
                    Err(user_msg) => {
                        yield sse_chunk(&UIMessageChunk::Error { error_text: user_msg });
                        break 'agent_loop;
                    }
                }
            };

            if parts.is_empty() {
                yield sse_chunk(&UIMessageChunk::Error {
                    error_text: "Empty response from AI service".into(),
                });
                break 'agent_loop;
            }

            let has_function_calls =
                parts.iter().any(|p| p.get("functionCall").is_some());

            if has_function_calls {
                if let Some(model_content) = raw_model_content {
                    contents.push(model_content);
                } else {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }

                let mut function_responses: Vec<Value> = Vec::new();
                let mut hit_client_interactive = false;

                for part in &parts {
                    let fc = match part.get("functionCall") {
                        Some(fc) => fc,
                        None => continue,
                    };

                    let tool_call_id =
                        format!("call_{}", uuid::Uuid::new_v4().simple());
                    let tool_name = fc["name"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let mut input = fc["args"].clone();

                    // Resolve prefixes (e.g. "HLM") and display_ids (e.g. "HLM-42")
                    // to UUIDs BEFORE emitting to the client, so proposal forms
                    // can preselect the right project/issue in their dropdowns.
                    // For non-client-interactive tools, execute_tool will call
                    // resolve_args_ids again — it's idempotent on UUIDs.
                    crate::routes::ai_tools::resolve_args_ids(&pool, &org_ids, &mut input).await;
                    if tool_name == "propose_issue" {
                        let orig = extract_original_user_request(&contents);
                        crate::routes::ai_tools::normalize_propose_issue_args(&mut input, orig.as_deref());
                    }

                    // Capture Gemini's per-call thoughtSignature and forward it
                    // as AI SDK `providerMetadata`. Without this round-trip,
                    // Gemini 2.5+/3.x returns 400 "Function call is missing a
                    // thought_signature" on the very next turn.
                    let provider_metadata = part
                        .get("thoughtSignature")
                        .cloned()
                        .map(|sig| json!({ "google": { "thoughtSignature": sig } }));

                    yield sse_chunk(&UIMessageChunk::ToolInputAvailable {
                        tool_call_id: tool_call_id.clone(),
                        tool_name: tool_name.clone(),
                        input: input.clone(),
                        provider_metadata,
                    });

                    if crate::routes::ai_tools::is_client_interactive(&tool_name)
                    {
                        tracing::info!(
                            target: "baaton.ai.agent",
                            user_id = %user_id,
                            tool = %tool_name,
                            "client-interactive tool — will stop after this response for user approval"
                        );
                        // Do NOT break here. Gemini can return several calls in
                        // one response (parallel function calling), and the
                        // client-interactive one is not necessarily last.
                        // Breaking mid-loop silently dropped the remaining
                        // calls: the frontend only ever saw the first proposal,
                        // so its history no longer matched what the model
                        // believed it had asked for, and the model re-proposed
                        // on the next turn (the duplicate "Approuvé" cards).
                        // Surface every call, then leave the loop below.
                        hit_client_interactive = true;
                        continue;
                    }

                    // Server-side approval gate (layer 2): even if the model
                    // emits a write tool name not declared (or exceeds the
                    // number of approved proposals in a batch), refuse before
                    // touching the database and steer it back to `propose_*`.
                    if let Some(required_propose) =
                        crate::routes::ai_tools::proposal_tool_for_write(&tool_name)
                    {
                        if let Some(count) = remaining_write_quota
                            .get_mut(tool_name.as_str())
                            .filter(|n| **n > 0)
                        {
                            *count -= 1;
                        } else {
                            tracing::warn!(
                                target: "baaton.ai.agent",
                                user_id = %user_id,
                                tool = %tool_name,
                                required_propose = %required_propose,
                                "blocked unapproved write tool call"
                            );
                            let blocked_msg = format!(
                                "Refused: '{}' requires explicit user approval via '{}' in the immediately preceding turn. Call '{}' instead so the user can review and confirm.",
                                tool_name, required_propose, required_propose
                            );
                            yield sse_chunk(&UIMessageChunk::ToolOutputAvailable {
                                tool_call_id,
                                output: json!({
                                    "result": blocked_msg,
                                    "blocked": true,
                                    "summary": format!("Approval required via {}", required_propose),
                                }),
                            });
                            function_responses.push(json!({
                                "functionResponse": {
                                    "name": tool_name,
                                    "response": { "error": blocked_msg }
                                }
                            }));
                            continue;
                        }
                    }

                    tracing::info!(
                        target: "baaton.ai.agent",
                        user_id = %user_id,
                        tool = %tool_name,
                        "executing tool server-side"
                    );
                    if !crate::org_access::stream_access_active(&pool, &responsible_user_id, &org_ids).await {
                        return;
                    }
                    match crate::routes::ai_tools::execute_tool(
                        &pool, &org_ids, &user_id, user_display_name.as_deref(), &tool_name, input,
                    )
                    .await
                    {
                        Ok(tool_result) => {
                            let output = json!({
                                "result": truncate(&tool_result.for_model, 4000),
                                "data": tool_result.data,
                                "component": tool_result.component_hint,
                                "summary": tool_result.summary,
                            });
                            yield sse_chunk(
                                &UIMessageChunk::ToolOutputAvailable {
                                    tool_call_id,
                                    output: output.clone(),
                                },
                            );
                            function_responses.push(json!({
                                "functionResponse": {
                                    "name": tool_name,
                                    "response": { "result": output["result"] }
                                }
                            }));
                        }
                        Err(e) => {
                            tracing::warn!(
                                "Tool '{}' failed: {}",
                                tool_name,
                                e
                            );
                            yield sse_chunk(&UIMessageChunk::Error {
                                error_text: format!(
                                    "Tool {} failed: {}",
                                    tool_name, e
                                ),
                            });
                            function_responses.push(json!({
                                "functionResponse": {
                                    "name": tool_name,
                                    "response": { "error": e }
                                }
                            }));
                        }
                    }
                }

                if hit_client_interactive {
                    break 'agent_loop;
                }

                if !function_responses.is_empty() {
                    contents.push(json!({
                        "role": "user",
                        "parts": function_responses
                    }));
                }
            } else {
                let text_content: String = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("");

                if !text_content.is_empty() {
                    let text_id =
                        format!("txt_{}", uuid::Uuid::new_v4().simple());
                    yield sse_chunk(&UIMessageChunk::TextStart {
                        id: text_id.clone(),
                    });
                    yield sse_chunk(&UIMessageChunk::TextDelta {
                        id: text_id.clone(),
                        delta: text_content,
                    });
                    yield sse_chunk(&UIMessageChunk::TextEnd { id: text_id });
                }
                break 'agent_loop;
            }
        }

        let meta = json!({
            "cached_prompt_tokens": total_tokens_cached,
            "thinking_tokens": total_tokens_thoughts,
        });
        tracing::info!(
            target: "baaton.ai.cache",
            model = %active_model_name,
            total_prompt_tokens = total_tokens_in,
            total_output_tokens = total_tokens_out,
            total_cached_prompt_tokens = total_tokens_cached,
            total_thinking_tokens = total_tokens_thoughts,
            "ai_chat turn usage (tokens_out includes thoughtsTokenCount)"
        );
        let _ = sqlx::query(
            "INSERT INTO ai_usage (org_id, user_id, event_type, tokens_in, tokens_out, model, metadata) VALUES ($1, $2, 'ai_chat', $3, $4, $5, $6)",
        )
        .bind(org_ids.first().map(|s| s.as_str()).unwrap_or(""))
        .bind(&user_id)
        .bind(total_tokens_in)
        .bind(total_tokens_out)
        .bind(&active_model_name)
        .bind(Json(meta))
        .execute(&pool)
        .await;

        yield sse_chunk(&UIMessageChunk::FinishStep);
        yield sse_chunk(&UIMessageChunk::Finish);
        yield sse_done();
    }
}

struct GeminiStepResult {
    parts: Vec<Value>,
    model_content: Option<Value>,
    prompt_tokens: i32,
    output_tokens: i32,
    cached_tokens: i32,
    thought_tokens: i32,
}

async fn call_gemini_step(
    client: &reqwest::Client,
    model: &str,
    api_key: &str,
    system_prompt: &str,
    contents: &[Value],
    function_declarations: &[Value],
) -> Result<GeminiStepResult, String> {
    let mut generation_config = json!({
        "temperature": 0.4,
        "maxOutputTokens": 8000
    });
    crate::ai_models::apply_thinking(
        &mut generation_config,
        crate::ai_models::agentic_thinking_config(),
    );

    let request_body = json!({
        "contents": contents,
        "tools": [{ "functionDeclarations": function_declarations }],
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "generationConfig": generation_config
    });

    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
        model, api_key
    );

    const MAX_RETRIES: usize = 3;
    let backoff_ms = [1000_u64, 2000, 4000];
    let mut resp_opt: Option<reqwest::Response> = None;
    for attempt in 0..=MAX_RETRIES {
        match client.post(&url).json(&request_body).send().await {
            Ok(raw) => {
                let s = raw.status();
                let is_retryable = s == 429 || s == 503;
                if !is_retryable || attempt == MAX_RETRIES {
                    resp_opt = Some(raw);
                    break;
                }
                let wait = backoff_ms[attempt.min(backoff_ms.len() - 1)];
                tracing::warn!(
                    "Gemini {} — retrying in {}ms (attempt {}/{})",
                    s.as_u16(),
                    wait,
                    attempt + 1,
                    MAX_RETRIES
                );
                tokio::time::sleep(tokio::time::Duration::from_millis(wait)).await;
            }
            Err(e) => {
                tracing::error!("Gemini request failed (attempt {}): {}", attempt + 1, e);
                if attempt == MAX_RETRIES {
                    return Err("Impossible de joindre l'IA. Verifie ta connexion et reessaie.".into());
                }
                let wait = backoff_ms[attempt.min(backoff_ms.len() - 1)];
                tokio::time::sleep(tokio::time::Duration::from_millis(wait)).await;
            }
        }
    }

    let Some(resp) = resp_opt else {
        return Err("Impossible de joindre l'IA.".into());
    };
    let status = resp.status();
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        tracing::error!("Gemini error {}: {}", status.as_u16(), err_body);
        let gemini_reason: Option<String> = serde_json::from_str::<Value>(&err_body)
            .ok()
            .and_then(|v| v.pointer("/error/message").and_then(|m| m.as_str()).map(String::from));
        let user_msg = match status.as_u16() {
            429 => format!(
                "L'IA est debordee (quota Gemini atteint). Reessaie dans quelques secondes. {}",
                gemini_reason.as_deref().unwrap_or("")
            )
            .trim()
            .to_string(),
            503 => "L'IA est temporairement indisponible. Reessaie dans un instant.".into(),
            500..=599 => format!(
                "Erreur interne de l'IA (code {}). Reessaie dans un moment.",
                status.as_u16()
            ),
            401 | 403 => "L'IA n'est pas configuree correctement (cle API). Contacte l'admin.".into(),
            400 => gemini_reason
                .map(|r| format!("Requete invalide : {}", r))
                .unwrap_or_else(|| "Requete invalide a l'IA.".into()),
            _ => format!(
                "Erreur IA (code {}). {}",
                status.as_u16(),
                gemini_reason.unwrap_or_default()
            ),
        };
        return Err(user_msg);
    }

    let gemini_resp: Value = resp
        .json::<Value>()
        .await
        .map_err(|_| "Invalid AI service response".to_string())?;

    let usage = gemini_resp.pointer("/usageMetadata");
    let prompt_tokens = usage
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let (output_tokens, thought_tokens) = crate::ai_models::billed_output_tokens(usage);
    let cached_tokens = usage
        .and_then(|u| u.get("cachedContentTokenCount"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;

    let parts = gemini_resp
        .pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    let model_content = gemini_resp.pointer("/candidates/0/content").cloned();

    Ok(GeminiStepResult {
        parts,
        model_content,
        prompt_tokens,
        output_tokens,
        cached_tokens,
        thought_tokens,
    })
}
