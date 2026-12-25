//! The Baaton skill over MCP, per the Skills extension
//! (`io.modelcontextprotocol/skills`, SEP-2640): `skills/list`, `skills/get`
//! and `resources/read` serve `skill://baaton/baaton-pm/SKILL.md`, the bytes
//! of `GET /api/v1/public/skill`, which the Codex plugin ships as well.
//!
//! A host loads the skill only if those bytes match the entry's size and
//! digest and the file's frontmatter matches the entry's field by field, so
//! the entry is computed from the bytes served.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::routes::docs::SKILL_MD;

const SKILL_URI: &str = "skill://baaton/baaton-pm/SKILL.md";
/// The skill changes only with a deploy.
const TTL_MS: u64 = 300_000;
/// JSON-RPC Invalid params: the extension's answer to an unknown skill or file.
const INVALID_PARAMS: i32 = -32602;

/// The frontmatter's fields. Each line is `key: "…"`, a JSON string, which YAML
/// reads as the same string: no YAML parser needed.
fn frontmatter() -> Map<String, Value> {
    let block = SKILL_MD
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or("", |(block, _)| block);
    block
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(": ")?;
            let value: String = serde_json::from_str(value).ok()?;
            Some((key.to_string(), Value::String(value)))
        })
        .collect()
}

fn entry() -> Value {
    json!({
        "uri": SKILL_URI,
        "frontmatter": frontmatter(),
        "resources": [{
            "uri": SKILL_URI,
            "digest": format!("sha256:{:x}", Sha256::digest(SKILL_MD.as_bytes())),
            "size": SKILL_MD.len(),
        }],
    })
}

/// A result any caller may cache, fresh for `TTL_MS`.
fn complete(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["ttlMs"] = json!(TTL_MS);
    result["cacheScope"] = json!("public");
    result
}

fn requested(params: &Value) -> Result<(), (i32, String)> {
    match params.get("uri").and_then(Value::as_str) {
        Some(SKILL_URI) => Ok(()),
        uri => Err((
            INVALID_PARAMS,
            format!("Unknown skill or file: {}", uri.unwrap_or("(no uri)")),
        )),
    }
}

pub fn list() -> Value {
    complete(json!({"skills": [entry()]}))
}

pub fn get(params: &Value) -> Result<Value, (i32, String)> {
    requested(params)?;
    Ok(complete(json!({"skill": entry()})))
}

pub fn read(params: &Value) -> Result<Value, (i32, String)> {
    requested(params)?;
    Ok(complete(json!({
        "contents": [{"uri": SKILL_URI, "mimeType": "text/markdown", "text": SKILL_MD}],
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn ok(result: Result<Value, (i32, String)>) -> Value {
        result.unwrap_or_else(|(code, message)| panic!("{code}: {message}"))
    }

    /// What a host checks before loading the skill: the bytes served match the
    /// entry's size and digest, and the entry's frontmatter is the file's.
    #[test]
    fn entry_matches_the_skill_served() {
        let uri = json!({"uri": SKILL_URI});
        let served = ok(read(&uri));
        let text = served["contents"][0]["text"].as_str().expect("text");
        let entry = list()["skills"][0].clone();
        assert_eq!(entry, ok(get(&uri))["skill"]);
        assert_eq!(
            entry["resources"],
            json!([{
                "uri": SKILL_URI,
                "digest": format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes()))),
                "size": text.len(),
            }])
        );
        let (block, _) = text
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .expect("SKILL.md opens with its frontmatter");
        let mut fields = Map::new();
        for line in block.lines() {
            let field = line.split_once(": ").and_then(|(key, value)| {
                Some((key, serde_json::from_str::<String>(value).ok()?))
            });
            let (key, value) = field.unwrap_or_else(|| {
                panic!("frontmatter line is not `key: \"JSON string\"`, which YAML reads alike: {line}")
            });
            fields.insert(key.to_string(), json!(value));
        }
        assert_eq!(entry["frontmatter"], Value::Object(fields));
        // The extension requires the name to be the URI's parent directory.
        assert_eq!(entry["frontmatter"]["name"], "baaton-pm");
    }

    /// The extension requires the caching fields on every result.
    #[test]
    fn results_carry_the_cache_fields() {
        let uri = json!({"uri": SKILL_URI});
        for result in [list(), ok(get(&uri)), ok(read(&uri))] {
            assert_eq!(result["resultType"], "complete", "{result}");
            assert_eq!(result["cacheScope"], "public", "{result}");
            assert!(result["ttlMs"].is_u64(), "{result}");
        }
        assert!(list().get("nextCursor").is_none(), "no next page: the cursor is omitted, not null");
    }

    /// An unknown URI is JSON-RPC Invalid params, which stops a host from loading it.
    #[test]
    fn unknown_uris_are_invalid_params() {
        for params in [json!({"uri": "skill://baaton/other/SKILL.md"}), json!({})] {
            assert_eq!(get(&params).map_err(|(code, _)| code), Err(-32602), "{params}");
            assert_eq!(read(&params).map_err(|(code, _)| code), Err(-32602), "{params}");
        }
    }

    /// The Codex plugin ships its own copy of the skill: it must be the one served.
    #[test]
    fn plugin_ships_the_skill_served() {
        let plugin = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agent-skills/skills/baaton-pm/SKILL.md");
        let copy = std::fs::read_to_string(&plugin).expect("the plugin's SKILL.md");
        assert!(
            copy == SKILL_MD,
            "{} differs from backend/docs/SKILL.md: copy it over",
            plugin.display()
        );
    }
}
