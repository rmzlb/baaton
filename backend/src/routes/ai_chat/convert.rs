use std::collections::HashMap;

use serde_json::{json, Value};

use super::types::UIMessage;
use crate::routes::ai_tools::{proposal_tool_for_write, write_tool_for_proposal};

/// Extract the tool name from either AI SDK static (`type: "tool-<name>"`)
/// or dynamic (`type: "dynamic-tool", toolName: "<name>"`) tool parts.
fn tool_part_name(part: &Value) -> Option<&str> {
    let part_type = part.get("type").and_then(|t| t.as_str())?;
    if let Some(name) = part_type.strip_prefix("tool-") {
        if !name.is_empty() {
            return Some(name);
        }
    } else if part_type == "dynamic-tool" {
        if let Some(name) = part.get("toolName").and_then(|n| n.as_str()) {
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn is_part_output_available(part: &Value) -> bool {
    part.get("state").and_then(|v| v.as_str()) == Some("output-available")
}

fn is_part_approved(part: &Value) -> bool {
    part.pointer("/output/approved").and_then(|v| v.as_bool()) == Some(true)
}

/// Compute the exact write-mutation quota authorized by the client's
/// immediately preceding approval action.
///
/// A proposal-backed write tool (`create_issue`, `update_issue`,
/// `bulk_update_issues`, `add_comment`) is authorized ONLY when:
/// 1. The last message in the conversation is an `assistant` message (i.e.
///    the client just called `addToolOutput` and triggered auto-continue — NOT
///    when the user sent a fresh `user` message), AND
/// 2. That last assistant message contains `propose_*` tool part(s) with
///    `state == "output-available"` and `output.approved == true`, AND
/// 3. The matching write tool has not already been executed for that approval
///    (`approved_count > executed_count` — prevents double creation on replay).
///
/// Returns an empty map on every normal user prompt so Gemini never even sees
/// unapproved write tools in its `functionDeclarations`.
pub fn approved_write_quota(messages: &[UIMessage]) -> HashMap<&'static str, usize> {
    let Some(last) = messages.last() else {
        return HashMap::new();
    };
    if last.role != "assistant" {
        return HashMap::new();
    }

    let mut approved: HashMap<&'static str, usize> = HashMap::new();
    let mut executed: HashMap<&'static str, usize> = HashMap::new();

    for part in &last.parts {
        let Some(tool_name) = tool_part_name(part) else {
            continue;
        };
        if !is_part_output_available(part) {
            continue;
        }
        if let Some(write_tool) = write_tool_for_proposal(tool_name) {
            if is_part_approved(part) {
                *approved.entry(write_tool).or_insert(0) += 1;
            }
        } else if let Some(propose_tool) = proposal_tool_for_write(tool_name) {
            if let Some(write_tool) = write_tool_for_proposal(propose_tool) {
                *executed.entry(write_tool).or_insert(0) += 1;
            }
        }
    }

    let mut quota = HashMap::new();
    for (write_tool, approved_count) in approved {
        let already_ran = executed.get(write_tool).copied().unwrap_or(0);
        let remaining = approved_count.saturating_sub(already_ran);
        if remaining > 0 {
            quota.insert(write_tool, remaining);
        }
    }
    quota
}

/// Number of most-recent UIMessages whose tool outputs are kept verbatim.
/// Older tool outputs are replaced with a compact elision marker to keep
/// prompt tokens bounded on long threads (inspired by Anthropic's
/// "context editing" pattern from late 2025).
const KEEP_RECENT_TOOL_OUTPUTS: usize = 3;

/// Per-output truncation cap for the elided tail (safety net; the recent
/// outputs aren't touched here — `stream.rs` also caps live tool results
/// at 4000 chars before they ever enter history).
const ELIDED_OUTPUT_MAX_CHARS: usize = 400;

fn elide_output(tool_name: &str, raw: &Value) -> Value {
    // Prefer a short, deterministic summary so the KV-cache prefix stays stable
    // across turns. Full payload lives in the UI / DB, not in-context.
    let payload = raw.get("result").unwrap_or(raw);
    let as_str = match payload {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };

    let preview: String = as_str.chars().take(160).collect();
    let bytes = as_str.len();
    let msg = format!(
        "[elided older {} output — {} bytes; preview: {}]",
        tool_name, bytes, preview
    );
    let capped = if msg.len() > ELIDED_OUTPUT_MAX_CHARS {
        msg.chars().take(ELIDED_OUTPUT_MAX_CHARS).collect::<String>()
    } else {
        msg
    };
    json!({ "result": capped })
}

/// Convert AI SDK v5 UIMessage[] into Gemini's `contents[]` format.
///
/// Each UIMessage maps to one or two Gemini content entries:
/// - Text parts → single content entry with the UIMessage's role
/// - Tool parts → the model's functionCall (model role) is already in the
///   assistant message, and if state == "output-available" we also emit a
///   separate functionResponse entry (user role in Gemini).
///
/// Tool outputs from messages older than `KEEP_RECENT_TOOL_OUTPUTS` are
/// summarized to shrink the context window without breaking the
/// functionCall/functionResponse pairing that Gemini requires.
pub fn ui_messages_to_gemini_contents(messages: &[UIMessage]) -> Vec<Value> {
    normalize_contents(build_raw_contents(messages))
}

fn build_raw_contents(messages: &[UIMessage]) -> Vec<Value> {
    let mut contents = Vec::new();

    let total = messages.len();
    let keep_from = total.saturating_sub(KEEP_RECENT_TOOL_OUTPUTS);

    for (idx, msg) in messages.iter().enumerate() {
        let gemini_role = match msg.role.as_str() {
            "assistant" => "model",
            "system" => continue,
            _ => "user",
        };
        let should_elide_tool_output = idx < keep_from;
        // Only proposals sitting on the trailing assistant message (when the
        // client just submitted approval via `addToolOutput` with no newer user
        // turn after it) are live. Earlier proposals belong to past turns and
        // must never be re-executed when a new user message arrives.
        let is_active_approval_turn = idx + 1 == total && msg.role == "assistant";

        let completed_writes_in_msg: HashMap<&'static str, usize> = {
            let mut counts = HashMap::new();
            for p in &msg.parts {
                if is_part_output_available(p) {
                    if let Some(name) = tool_part_name(p) {
                        if let Some(propose_name) = proposal_tool_for_write(name) {
                            if let Some(write_name) = write_tool_for_proposal(propose_name) {
                                *counts.entry(write_name).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
            counts
        };

        let mut model_parts: Vec<Value> = Vec::new();
        let mut function_responses: Vec<Value> = Vec::new();

        for part in &msg.parts {
            let part_type = part
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("");

            if part_type == "text" {
                if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        model_parts.push(json!({ "text": text }));
                    }
                }
            } else if let Some(tool_name) = tool_part_name(part) {
                let input = part.get("input").cloned().unwrap_or(json!({}));
                let state = part
                    .get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                // AI SDK v5 stores provider metadata from the original model
                // response under `callProviderMetadata`. Gemini 2.5+ / 3.x
                // requires the opaque `thoughtSignature` to round-trip with
                // each functionCall or the API returns 400. Re-attach it here
                // as a sibling key on the part.
                let thought_signature = part
                    .pointer("/callProviderMetadata/google/thoughtSignature")
                    .cloned();

                let mut fc_part = json!({
                    "functionCall": {
                        "name": tool_name,
                        "args": input,
                    }
                });
                if let Some(sig) = thought_signature {
                    if let Some(obj) = fc_part.as_object_mut() {
                        obj.insert("thoughtSignature".to_string(), sig);
                    }
                }
                model_parts.push(fc_part);

                // Gemini requires every functionCall to be paired with a
                // functionResponse before the next user turn. If the tool
                // never produced an output (e.g. the user closed the chat
                // on a `propose_*` form without approving / cancelling, or
                // a tool stayed in `input-available` after a stream stop),
                // we MUST still emit a synthetic response. Otherwise the
                // next request fails with:
                //   400 "Please ensure that function call turn comes
                //        immediately after a user turn or after a function
                //        response turn."
                let response_payload = if let Some(write_tool) = write_tool_for_proposal(tool_name)
                {
                    let already_executed = completed_writes_in_msg
                        .get(write_tool)
                        .copied()
                        .unwrap_or(0)
                        > 0;

                    if state == "output-available" {
                        let output = part.get("output").cloned().unwrap_or(json!({}));
                        let approved = output.get("approved").and_then(|v| v.as_bool());

                        if is_active_approval_turn && approved == Some(true) && !already_executed {
                            // Live approval continuation: forward exact finalValues verbatim.
                            let output_str =
                                serde_json::to_string(&output).unwrap_or_default();
                            json!({ "result": output_str })
                        } else if already_executed {
                            json!({
                                "result": format!(
                                    "[historical {} was already executed via {} in an earlier turn — do not run it again]",
                                    tool_name, write_tool
                                )
                            })
                        } else if approved == Some(false) {
                            json!({
                                "result": format!(
                                    "[{} was cancelled by the user — do not execute {}]",
                                    tool_name, write_tool
                                )
                            })
                        } else {
                            // Stale proposal sitting before a newer user message: neuter so
                            // the model focuses strictly on the user's new request.
                            json!({
                                "result": format!(
                                    "[superseded {} from an earlier turn — user moved on to a new message. Do NOT execute {} or re-propose it unless the user explicitly asks again.]",
                                    tool_name, write_tool
                                )
                            })
                        }
                    } else {
                        json!({
                            "result": format!(
                                "[expired {} from an earlier turn — user did not approve before moving on. Do NOT execute {} or re-propose it.]",
                                tool_name, write_tool
                            )
                        })
                    }
                } else if state == "output-available" {
                    let output = part.get("output").cloned().unwrap_or(json!({}));
                    if should_elide_tool_output {
                        elide_output(tool_name, &output)
                    } else {
                        let output_str =
                            serde_json::to_string(&output).unwrap_or_default();
                        json!({ "result": output_str })
                    }
                } else {
                    // Orphan tool call — synthesize a benign placeholder so
                    // the conversation stays valid for Gemini. We use a
                    // descriptive marker so the model knows the action was
                    // never carried out and won't pretend it succeeded.
                    json!({
                        "result": format!(
                            "[no result — {} was never completed (user did not approve, or the previous turn was interrupted). Treat as if it did not run.]",
                            tool_name
                        )
                    })
                };
                function_responses.push(json!({
                    "functionResponse": {
                        "name": tool_name,
                        "response": response_payload
                    }
                }));
            }
        }

        if !model_parts.is_empty() {
            contents.push(json!({
                "role": gemini_role,
                "parts": model_parts,
            }));
        }

        if !function_responses.is_empty() {
            contents.push(json!({
                "role": "user",
                "parts": function_responses,
            }));
        }
    }

    contents
}

/// Enforce the two structural invariants Gemini validates on `contents[]`.
///
/// Gemini rejects the whole request with
/// `400 INVALID_ARGUMENT: "Please ensure that function call turn comes
/// immediately after a user turn or after a function response turn."`
/// when either invariant is broken:
///
/// 1. **The conversation must open on a `user` turn.** Capping history to the
///    last N UIMessages can slice the list so it starts on an assistant
///    message; that message's `functionCall` then has nothing before it.
/// 2. **Roles must alternate.** One UIMessage can expand into two `contents`
///    entries (`model` for the `functionCall`, `user` for the
///    `functionResponse`), so the very next UIMessage — a `user` turn, or
///    another assistant turn — lands next to an entry of the same role.
///
/// Merging adjacent same-role entries is safe for Gemini: a `model` turn may
/// hold `text` and `functionCall` parts together, and a `user` turn may hold
/// `functionResponse` and `text` parts together. Parts keep their original
/// order, so each `functionCall` keeps its `thoughtSignature` sibling.
fn normalize_contents(contents: Vec<Value>) -> Vec<Value> {
    // Invariant 1: drop leading model turns so the first turn is `user`.
    let first_user = contents
        .iter()
        .position(|c| c.get("role").and_then(|r| r.as_str()) != Some("model"));
    let mut iter = match first_user {
        Some(idx) => contents.into_iter().skip(idx),
        // No user turn at all — nothing valid to send.
        None => return Vec::new(),
    };

    // Invariant 2: fold adjacent same-role entries into one.
    let mut out: Vec<Value> = Vec::new();
    for entry in iter.by_ref() {
        let role = entry
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("user")
            .to_string();

        let merged = out
            .last_mut()
            .filter(|prev| prev.get("role").and_then(|r| r.as_str()) == Some(role.as_str()))
            .and_then(|prev| {
                let incoming = entry.get("parts").and_then(|p| p.as_array()).cloned()?;
                let prev_parts = prev.get_mut("parts")?.as_array_mut()?;
                prev_parts.extend(incoming);
                Some(())
            })
            .is_some();

        if !merged {
            out.push(entry);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, parts: Vec<Value>) -> UIMessage {
        UIMessage {
            id: format!("m_{role}_{}", parts.len()),
            role: role.to_string(),
            parts,
        }
    }

    fn text(t: &str) -> Value {
        json!({ "type": "text", "text": t })
    }

    fn tool(name: &str, state: &str) -> Value {
        json!({
            "type": format!("tool-{name}"),
            "toolCallId": format!("call_{name}"),
            "state": state,
            "input": { "title": "tête de lit" },
            "output": { "ok": true },
        })
    }

    fn roles(contents: &[Value]) -> Vec<&str> {
        contents
            .iter()
            .map(|c| c["role"].as_str().unwrap())
            .collect()
    }

    /// The invariant Gemini actually enforces, asserted directly.
    fn assert_gemini_valid(contents: &[Value]) {
        if contents.is_empty() {
            return;
        }
        assert_eq!(
            contents[0]["role"].as_str(),
            Some("user"),
            "conversation must open on a user turn, got {:?}",
            roles(contents)
        );
        for pair in contents.windows(2) {
            assert_ne!(
                pair[0]["role"], pair[1]["role"],
                "roles must alternate, got {:?}",
                roles(contents)
            );
        }
        for (i, c) in contents.iter().enumerate() {
            let has_fc = c["parts"]
                .as_array()
                .map(|ps| ps.iter().any(|p| p.get("functionCall").is_some()))
                .unwrap_or(false);
            if has_fc {
                assert!(i > 0, "a functionCall turn cannot be first");
                assert_eq!(
                    contents[i - 1]["role"].as_str(),
                    Some("user"),
                    "a functionCall turn must follow a user turn"
                );
            }
        }
    }

    // ── Invariant 2: the consecutive-user-turn regression ─────────────────────

    #[test]
    fn tool_turn_followed_by_user_message_alternates() {
        // The prod repro: ask something (tool runs), then ask for a ticket.
        // Raw conversion emitted user(functionResponse) then user(text).
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("état des lieux")]),
            msg(
                "assistant",
                vec![tool("org_overview", "output-available"), text("voici")],
            ),
            msg("user", vec![text("crée un ticket correspondance")]),
            msg("assistant", vec![tool("propose_issue", "output-available")]),
        ]);
        assert_eq!(roles(&out), vec!["user", "model", "user", "model", "user"]);
        assert_gemini_valid(&out);
    }

    #[test]
    fn merged_user_turn_keeps_response_then_text_order() {
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("q")]),
            msg("assistant", vec![tool("search", "output-available")]),
            msg("user", vec![text("suite")]),
        ]);
        let merged = out[2]["parts"].as_array().unwrap();
        assert!(merged[0].get("functionResponse").is_some());
        assert_eq!(merged[1]["text"], "suite");
        assert_gemini_valid(&out);
    }

    #[test]
    fn two_assistant_messages_in_a_row_are_merged() {
        // Text-only assistant turn followed by a tool turn used to yield
        // model(text) then model(functionCall): a functionCall after a model turn.
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("q")]),
            msg("assistant", vec![text("je regarde")]),
            msg("assistant", vec![tool("search", "output-available")]),
        ]);
        assert_eq!(roles(&out), vec!["user", "model", "user"]);
        let model_parts = out[1]["parts"].as_array().unwrap();
        assert_eq!(model_parts[0]["text"], "je regarde");
        assert!(model_parts[1].get("functionCall").is_some());
        assert_gemini_valid(&out);
    }

    // ── Invariant 1: history capped mid-conversation ─────────────────────────

    #[test]
    fn leading_assistant_tool_turn_is_dropped() {
        // What a 40-message cap can produce: the window opens on an assistant
        // message whose functionCall has nothing before it.
        let out = ui_messages_to_gemini_contents(&[
            msg("assistant", vec![tool("search", "output-available")]),
            msg("user", vec![text("et maintenant ?")]),
        ]);
        assert_eq!(out[0]["role"], "user");
        assert_gemini_valid(&out);
    }

    #[test]
    fn assistant_only_history_yields_nothing_sendable() {
        let out = ui_messages_to_gemini_contents(&[msg("assistant", vec![text("seul")])]);
        assert!(out.is_empty());
    }

    // ── Orphan tool calls (the pre-existing guard) ───────────────────────────

    #[test]
    fn every_function_call_is_paired_whatever_the_state() {
        for state in [
            "input-streaming",
            "input-available",
            "output-available",
            "output-error",
            "",
        ] {
            let out = ui_messages_to_gemini_contents(&[
                msg("user", vec![text("q")]),
                msg("assistant", vec![tool("propose_issue", state)]),
            ]);
            let calls: usize = out
                .iter()
                .flat_map(|c| c["parts"].as_array().unwrap())
                .filter(|p| p.get("functionCall").is_some())
                .count();
            let responses: usize = out
                .iter()
                .flat_map(|c| c["parts"].as_array().unwrap())
                .filter(|p| p.get("functionResponse").is_some())
                .count();
            assert_eq!(calls, responses, "state {state:?} left an orphan call");
            assert_gemini_valid(&out);
        }
    }

    #[test]
    fn parallel_proposals_pair_one_to_one() {
        // The double "Approuvé" case: two propose_* parts in one message.
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("q")]),
            msg(
                "assistant",
                vec![
                    tool("propose_issue", "output-available"),
                    tool("propose_issue", "input-available"),
                ],
            ),
        ]);
        let calls: usize = out
            .iter()
            .flat_map(|c| c["parts"].as_array().unwrap())
            .filter(|p| p.get("functionCall").is_some())
            .count();
        assert_eq!(calls, 2);
        assert_gemini_valid(&out);
    }

    #[test]
    fn thought_signature_round_trips() {
        let mut part = tool("search", "output-available");
        part["callProviderMetadata"] = json!({ "google": { "thoughtSignature": "sig-abc" } });
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("q")]),
            msg("assistant", vec![part]),
        ]);
        let fc = out[1]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p.get("functionCall").is_some())
            .unwrap();
        assert_eq!(fc["thoughtSignature"], "sig-abc");
        assert_gemini_valid(&out);
    }

    // ── Misc ─────────────────────────────────────────────────────────────────

    #[test]
    fn system_messages_are_skipped_without_breaking_alternation() {
        let out = ui_messages_to_gemini_contents(&[
            msg("user", vec![text("q")]),
            msg("system", vec![text("ignore")]),
            msg("assistant", vec![text("r")]),
        ]);
        assert_eq!(roles(&out), vec!["user", "model"]);
        assert_gemini_valid(&out);
    }

    #[test]
    fn long_alternating_thread_stays_valid() {
        let mut messages = Vec::new();
        for i in 0..30 {
            messages.push(msg("user", vec![text(&format!("q{i}"))]));
            if i % 3 == 0 {
                messages.push(msg(
                    "assistant",
                    vec![tool("search", "output-available"), text("ok")],
                ));
            } else {
                messages.push(msg("assistant", vec![text("ok")]));
            }
        }
        assert_gemini_valid(&ui_messages_to_gemini_contents(&messages));
    }

    #[test]
    fn empty_input_yields_empty_output() {
        assert!(ui_messages_to_gemini_contents(&[]).is_empty());
    }

    // ── Server-side write approval gate ──────────────────────────────────────

    fn proposal_tool(name: &str, state: &str, output: Value) -> Value {
        json!({
            "type": format!("tool-{name}"),
            "toolCallId": format!("call_{name}"),
            "state": state,
            "input": { "project_id": "HLM", "title": "ADJJ API" },
            "output": output,
        })
    }

    #[test]
    fn yacine_repro_stale_proposals_followed_by_new_user_message_block_all_writes() {
        // Prod incident 2026-12-11 (HLM-297 / HLM-298): old session reopened
        // with two earlier proposals (ADJJ & ABDA), then user sent a brand new
        // DPEC Libération request. Zero write tools may be authorized, and both
        // earlier proposals must be neutered in Gemini contents.
        let messages = vec![
            msg("user", vec![text("crée les tickets ADJJ et ABDA")]),
            msg(
                "assistant",
                vec![
                    proposal_tool(
                        "propose_issue",
                        "output-available",
                        json!({ "approved": true, "finalValues": { "title": "ADJJ" } }),
                    ),
                    proposal_tool("propose_issue", "input-available", json!({})),
                ],
            ),
            msg(
                "user",
                vec![text("dans le menu DPEC du site liberation : le suivi n'est pas cohérent")],
            ),
        ];

        assert!(
            approved_write_quota(&messages).is_empty(),
            "a new user message must NEVER authorize write mutations from earlier proposals"
        );

        let contents = ui_messages_to_gemini_contents(&messages);
        assert_gemini_valid(&contents);
        let merged_user_parts = contents[2]["parts"].as_array().unwrap();
        let fr0 = merged_user_parts[0]["functionResponse"]["response"]["result"]
            .as_str()
            .unwrap();
        let fr1 = merged_user_parts[1]["functionResponse"]["response"]["result"]
            .as_str()
            .unwrap();
        assert!(fr0.contains("superseded"), "got: {fr0}");
        assert!(fr1.contains("expired"), "got: {fr1}");
        assert!(merged_user_parts[2]["text"].as_str().unwrap().contains("DPEC"));
    }

    #[test]
    fn approved_single_proposal_on_last_assistant_turn_grants_exact_quota() {
        let messages = vec![
            msg("user", vec![text("crée le ticket DPEC")]),
            msg(
                "assistant",
                vec![proposal_tool(
                    "propose_issue",
                    "output-available",
                    json!({
                        "approved": true,
                        "finalValues": { "project_id": "HLM", "title": "DPEC Libération" }
                    }),
                )],
            ),
        ];

        let quota = approved_write_quota(&messages);
        assert_eq!(quota.len(), 1);
        assert_eq!(quota.get("create_issue"), Some(&1));

        // Live approval must forward finalValues verbatim to Gemini.
        let contents = ui_messages_to_gemini_contents(&messages);
        assert_gemini_valid(&contents);
        let fr = contents[2]["parts"][0]["functionResponse"]["response"]["result"]
            .as_str()
            .unwrap();
        assert!(fr.contains("DPEC Libération"), "got: {fr}");
    }

    #[test]
    fn batch_partial_approval_grants_quota_only_for_approved_items() {
        let messages = vec![
            msg("user", vec![text("crée 2 tickets")]),
            msg(
                "assistant",
                vec![
                    proposal_tool(
                        "propose_issue",
                        "output-available",
                        json!({ "approved": true, "finalValues": { "title": "A" } }),
                    ),
                    proposal_tool(
                        "propose_issue",
                        "output-available",
                        json!({ "approved": false }),
                    ),
                ],
            ),
        ];

        let quota = approved_write_quota(&messages);
        assert_eq!(quota.get("create_issue"), Some(&1));
    }

    #[test]
    fn cancelled_and_pending_proposals_grant_zero_quota() {
        let cancelled = vec![
            msg("user", vec![text("crée")]),
            msg(
                "assistant",
                vec![proposal_tool(
                    "propose_issue",
                    "output-available",
                    json!({ "approved": false }),
                )],
            ),
        ];
        assert!(approved_write_quota(&cancelled).is_empty());

        let pending = vec![
            msg("user", vec![text("crée")]),
            msg(
                "assistant",
                vec![proposal_tool("propose_issue", "input-available", json!({}))],
            ),
        ];
        assert!(approved_write_quota(&pending).is_empty());
    }

    #[test]
    fn already_executed_proposal_grants_zero_quota_on_replay() {
        let messages = vec![
            msg("user", vec![text("crée")]),
            msg(
                "assistant",
                vec![
                    proposal_tool(
                        "propose_issue",
                        "output-available",
                        json!({ "approved": true, "finalValues": { "title": "A" } }),
                    ),
                    tool("create_issue", "output-available"),
                ],
            ),
        ];

        assert!(
            approved_write_quota(&messages).is_empty(),
            "replay after create_issue already completed must have zero remaining quota"
        );
    }

    #[test]
    fn all_four_proposal_write_pairs_and_dynamic_tools_map_independently() {
        let messages = vec![
            msg("user", vec![text("multi")]),
            msg(
                "assistant",
                vec![
                    proposal_tool(
                        "propose_update_issue",
                        "output-available",
                        json!({ "approved": true }),
                    ),
                    proposal_tool(
                        "propose_bulk_update",
                        "output-available",
                        json!({ "approved": true }),
                    ),
                    json!({
                        "type": "dynamic-tool",
                        "toolName": "propose_comment",
                        "toolCallId": "call_dyn_comment",
                        "state": "output-available",
                        "input": { "issue_id": "HLM-1", "content": "ok" },
                        "output": { "approved": true }
                    }),
                ],
            ),
        ];

        let quota = approved_write_quota(&messages);
        assert_eq!(quota.get("create_issue"), None);
        assert_eq!(quota.get("update_issue"), Some(&1));
        assert_eq!(quota.get("bulk_update_issues"), Some(&1));
        assert_eq!(quota.get("add_comment"), Some(&1));
    }
}
