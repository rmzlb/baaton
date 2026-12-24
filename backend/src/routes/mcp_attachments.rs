//! File attachments for the MCP server, so any LLM client can put files on a
//! ticket: in its attachment list (what the issue drawer shows, the same
//! entries the in-app agent writes) and, where the description says so, in
//! its body.
//!
//! Two arguments carry files, numbered together (`files` first):
//! - `files`: files of the ChatGPT conversation. ChatGPT fills each item with
//!   a temporary `download_url` (`openai/fileParams` on the tool); the item
//!   schema is the exact one the Apps SDK requires.
//! - `attachments`: files the client supplies itself, as a public https link
//!   (`url`), bytes (`content_base64`, base64 or a data URI), or the content
//!   of a text file (`text`: HTML, Markdown, CSV, JSON, SVG, logs) as is, so a
//!   model does not have to encode it.
//!
//! `![caption](attachment:1)` in the description becomes the first file's
//! marker; `embed_in_description` appends the files it does not place.

use base64::{engine::general_purpose, Engine as _};
use regex::Regex;
use serde_json::{json, Value};

use crate::routes::uploads::{self, MAX_DECODED_BYTES};
use crate::s3::S3State;

pub const MAX_FILES: usize = 10;
/// All files of one call, fetched links included (memory bound per request).
const MAX_TOTAL_BYTES: usize = 30 * 1024 * 1024;
/// All the links of one call share one deadline.
const FETCH_DEADLINE_SECS: u64 = 90;

/// Files of the ChatGPT conversation, listed in `_meta["openai/fileParams"]`.
/// The Apps SDK requires this exact item schema: the four properties
/// declared, `download_url` and `file_id` required, nothing else required.
pub fn files_schema() -> Value {
    json!({
        "type": "array",
        "maxItems": MAX_FILES,
        "description": "Files of this conversation to attach to the ticket (uploads, file library), any type, 10 MB each. They are numbered before `attachments` for attachment:N.",
        "items": {
            "type": "object",
            "properties": {
                "download_url": {"type": "string"},
                "file_id": {"type": "string"},
                "mime_type": {"type": "string"},
                "file_name": {"type": "string"}
            },
            "required": ["download_url", "file_id"],
            "additionalProperties": false
        }
    })
}

pub fn attachments_schema() -> Value {
    json!({
        "type": "array",
        "maxItems": MAX_FILES,
        "description": "Files you supply yourself, any type (screenshots, HTML mockups, PDF, logs, archives), 10 MB each. Each item is one of: a public https link (url), bytes (content_base64 + file_name), or the content of a text file such as HTML, Markdown, CSV, JSON or SVG (text + file_name). Attached files appear in the ticket's attachment list. To show one in the description, write ![caption](attachment:1) for the first file of the call (files first, then attachments), attachment:2 for the second, or the file name; or set embed_in_description.",
        "items": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Public https link to the file"},
                "content_base64": {"type": "string", "description": "File bytes, base64 or a data: URI"},
                "text": {"type": "string", "description": "Content of a text file, as is (HTML, Markdown, CSV, JSON, SVG, logs)"},
                "file_name": {"type": "string", "description": "Name shown on the ticket, with its extension (capture-v91.png)"},
                "mime_type": {"type": "string", "description": "MIME type; guessed from the name or the link when omitted"}
            }
        }
    })
}

pub fn embed_schema() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Also show in the description every attached file it does not already place with attachment:N: images inline, other files as links, appended at its end."
    })
}

pub struct IncomingFile {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

pub struct StoredFile {
    pub name: String,
    pub mime_type: String,
    pub size: usize,
    pub marker: String,
}

impl StoredFile {
    /// The `issues.attachments` entry, same shape as the app's own uploads.
    pub fn attachment_json(&self) -> Value {
        json!({"url": self.marker, "name": self.name, "size": self.size, "mime_type": self.mime_type})
    }

    fn markdown(&self) -> String {
        let label = self.name.replace(['[', ']'], "");
        if self.mime_type.starts_with("image/") {
            format!("![{label}]({})", self.marker)
        } else {
            format!("[{label}]({})", self.marker)
        }
    }
}

/// The array an argument holds, empty when absent.
fn file_items<'a>(args: &'a Value, key: &str) -> Result<&'a [Value], String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(raw) => raw
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| format!("'{key}' must be an array of files")),
    }
}

/// The files of the `files` and `attachments` arguments, in that order.
/// Nothing is stored yet, so a bad item fails the call before anything is
/// written.
pub async fn read_files(args: &Value) -> Result<Vec<IncomingFile>, String> {
    let conversation = file_items(args, "files")?;
    let supplied = file_items(args, "attachments")?;
    if conversation.len() + supplied.len() > MAX_FILES {
        return Err(format!("{MAX_FILES} files at most per call"));
    }
    let items: Vec<(bool, &Value)> = conversation
        .iter()
        .map(|item| (true, item))
        .chain(supplied.iter().map(|item| (false, item)))
        .collect();
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(FETCH_DEADLINE_SECS);
    let mut out = Vec::with_capacity(items.len());
    let mut total = 0usize;
    for (i, (from_conversation, item)) in items.into_iter().enumerate() {
        let n = i + 1;
        let obj = item
            .as_object()
            .ok_or_else(|| format!("attachment {n} must be an object"))?;
        let field = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let mut name = field("file_name").or_else(|| field("name")).map(clean_file_name);
        let mut mime = field("mime_type").and_then(normalize_mime);
        let is_text = !from_conversation && obj.get("text").and_then(Value::as_str).is_some();
        if from_conversation && field("download_url").is_none() {
            return Err(format!("file {n} has no download_url"));
        }
        let budget = MAX_DECODED_BYTES.min(MAX_TOTAL_BYTES - total);

        let text = obj.get("text").and_then(Value::as_str).filter(|_| is_text);
        let bytes = if let Some(text) = text {
            text.as_bytes().to_vec()
        } else if let Some(b64) = field("content_base64").filter(|_| !from_conversation) {
            let (data_mime, bytes) =
                decode_base64(b64).map_err(|e| format!("attachment {n}: {e}"))?;
            if mime.is_none() {
                mime = data_mime;
            }
            bytes
        } else if let Some(url) = field("download_url").or_else(|| field("url")) {
            let fetched = tokio::time::timeout_at(
                deadline,
                crate::remote_file::fetch_public_file(url, budget),
            )
            .await
            .map_err(|_| format!("attachment {n}: download took too long"))?
            .map_err(|e| format!("attachment {n}: {e}"))?;
            if name.is_none() {
                name = fetched.file_name.as_deref().map(clean_file_name);
            }
            if mime.is_none() {
                mime = fetched
                    .mime_type
                    .as_deref()
                    .and_then(normalize_mime)
                    .filter(|m| !m.ends_with("/octet-stream"));
            }
            fetched.bytes
        } else {
            return Err(format!(
                "attachment {n} needs download_url, url, content_base64 or text"
            ));
        };

        if bytes.is_empty() {
            return Err(format!("attachment {n} is empty"));
        }
        if bytes.len() > MAX_DECODED_BYTES {
            return Err(format!("attachment {n} exceeds 10 MB"));
        }
        total += bytes.len();
        if total > MAX_TOTAL_BYTES {
            return Err("attachments exceed 30 MB in all".into());
        }
        let name = name
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_name(n, mime.as_deref().or(is_text.then_some("text/plain"))));
        let mime_type = mime
            .or_else(|| uploads::mime_from_name(&name).map(str::to_string))
            .unwrap_or_else(|| {
                if is_text { "text/plain" } else { "application/octet-stream" }.to_string()
            });
        out.push(IncomingFile { name, mime_type, bytes });
    }
    Ok(out)
}

/// Store the files under the ticket's org; returns them with their markers.
pub async fn store_files(
    s3: Option<&S3State>,
    scope: &str,
    files: Vec<IncomingFile>,
) -> Result<Vec<StoredFile>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let s3 = s3.ok_or("File storage is not configured on this server")?;
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let size = file.bytes.len();
        let stored = uploads::store_bytes(s3, scope, file.bytes, &file.mime_type, Some(&file.name))
            .await
            .map_err(|e| {
                tracing::error!(scope = %scope, error = %e, "mcp.attachments.store_failed");
                format!("Could not store {}", file.name)
            })?;
        out.push(StoredFile {
            name: file.name,
            mime_type: file.mime_type,
            size,
            marker: stored.marker,
        });
    }
    tracing::info!(scope = %scope, count = out.len(), "mcp.attachments.stored");
    Ok(out)
}

/// Fails when the description names a file the call does not attach.
/// Checked before storing, so a typo writes nothing.
pub fn check_placeholders(text: &str, names: &[&str]) -> Result<(), String> {
    for caps in placeholder_re().captures_iter(text) {
        resolve_ref(&caps[1], names)?;
    }
    Ok(())
}

/// The description to save once the files are stored: each `attachment:N`
/// replaced by its marker and, with `embed`, the files it does not place
/// appended. No description and nothing to append stays `None`.
pub fn place_in_description(
    description: Option<&str>,
    stored: &[StoredFile],
    embed: bool,
) -> Option<String> {
    let (mut text, placed) = match description {
        Some(d) => place_files(d, stored),
        None => (String::new(), vec![false; stored.len()]),
    };
    if embed {
        if let Some(block) = unplaced_block(stored, &placed) {
            if text.trim_end().is_empty() {
                text = block;
            } else {
                text = format!("{}\n\n{}", text.trim_end(), block);
            }
        }
    }
    (description.is_some() || !text.is_empty()).then_some(text)
}

/// Markdown for the files the description does not show, one per paragraph.
pub fn unplaced_block(stored: &[StoredFile], placed: &[bool]) -> Option<String> {
    let lines: Vec<String> = stored
        .iter()
        .zip(placed)
        .filter(|(_, placed)| !**placed)
        .map(|(file, _)| file.markdown())
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n\n"))
}

fn place_files(text: &str, stored: &[StoredFile]) -> (String, Vec<bool>) {
    let names: Vec<&str> = stored.iter().map(|f| f.name.as_str()).collect();
    let mut placed = vec![false; stored.len()];
    let replaced = placeholder_re()
        .replace_all(text, |caps: &regex::Captures| match resolve_ref(&caps[1], &names) {
            Ok(i) => {
                placed[i] = true;
                format!("({}", stored[i].marker)
            }
            Err(_) => caps[0].to_string(),
        })
        .into_owned();
    (replaced, placed)
}

/// `(attachment:N)` or `(attachment:<file name>)`, a Markdown link target.
fn placeholder_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\(attachment:([^\s)"'<>]+)"#).expect("regex"))
}

/// The file a placeholder names: its number from 1, else its name.
fn resolve_ref(reference: &str, names: &[&str]) -> Result<usize, String> {
    let found = match reference.parse::<usize>() {
        Ok(n) => n.checked_sub(1).filter(|i| *i < names.len()),
        Err(_) => names
            .iter()
            .position(|name| *name == reference)
            .or_else(|| names.iter().position(|name| name.eq_ignore_ascii_case(reference))),
    };
    found.ok_or_else(|| {
        format!(
            "The description shows attachment:{reference}, but this call attaches no such file. Number the files from 1, `files` first then `attachments` (attachment:1 is the first), or use the file name."
        )
    })
}

fn decode_base64(raw: &str) -> Result<(Option<String>, Vec<u8>), String> {
    let (mime, data) = match raw.strip_prefix("data:").and_then(|r| r.split_once(',')) {
        Some((meta, data)) if meta.ends_with(";base64") => {
            (normalize_mime(meta.trim_end_matches(";base64")), data)
        }
        _ => (None, raw),
    };
    let compact: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    [
        &general_purpose::STANDARD,
        &general_purpose::STANDARD_NO_PAD,
        &general_purpose::URL_SAFE,
        &general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| engine.decode(&compact).ok())
    .map(|bytes| (mime, bytes))
    .ok_or_else(|| "content_base64 is not valid base64".to_string())
}

/// `type/subtype` in lower case without parameters, or `None` if malformed.
fn normalize_mime(raw: &str) -> Option<String> {
    let mime = raw.split(';').next().unwrap_or(raw).trim().to_ascii_lowercase();
    let token = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&^_.+-".contains(c))
    };
    match mime.split_once('/') {
        Some((kind, sub)) if token(kind) && token(sub) => Some(mime),
        _ => None,
    }
}

/// The last path component, without control characters, 120 chars at most.
fn clean_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    base.chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect::<String>()
        .trim()
        .trim_start_matches('.')
        .to_string()
}

fn default_name(n: usize, mime: Option<&str>) -> String {
    let ext = match mime {
        Some("text/plain") => "txt",
        Some("text/markdown") => "md",
        Some("image/jpeg") => "jpg",
        Some(m) => m
            .split('/')
            .nth(1)
            .map(|sub| sub.split('+').next().unwrap_or(sub))
            .filter(|sub| sub.len() <= 8 && sub.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("bin"),
        None => "bin",
    };
    format!("attachment-{n}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(files: &[(&str, &str)]) -> Vec<StoredFile> {
        files
            .iter()
            .enumerate()
            .map(|(i, (name, mime))| StoredFile {
                name: name.to_string(),
                mime_type: mime.to_string(),
                size: 1,
                marker: format!("s3://baaton-uploads/org/{i}.bin"),
            })
            .collect()
    }

    // A wrong file in a ticket, a broken image or a file shown twice are the
    // ways this can fail; each row pins one of them.
    #[test]
    fn places_each_file_where_the_description_names_it() {
        let files = stored(&[("v91.png", "image/png"), ("maquette.html", "text/html")]);
        let names = ["v91.png", "maquette.html"];

        assert!(check_placeholders("![a](attachment:1) [b](attachment:maquette.html)", &names).is_ok());
        assert!(check_placeholders("[b](attachment:MAQUETTE.html)", &names).is_ok());
        for bad in ["![x](attachment:3)", "![x](attachment:0)", "![x](attachment:autre.png)"] {
            let err = check_placeholders(bad, &names).expect_err(bad);
            assert!(err.contains("attachment:1 is the first"), "{bad}: {err}");
        }

        let placed = place_in_description(Some("Avant\n\n![écran](attachment:1)\n\nAprès"), &files, true);
        assert_eq!(
            placed.as_deref(),
            Some("Avant\n\n![écran](s3://baaton-uploads/org/0.bin)\n\nAprès\n\n[maquette.html](s3://baaton-uploads/org/1.bin)")
        );
        assert_eq!(
            place_in_description(None, &files, true).as_deref(),
            Some("![v91.png](s3://baaton-uploads/org/0.bin)\n\n[maquette.html](s3://baaton-uploads/org/1.bin)")
        );
        assert_eq!(place_in_description(None, &files, false), None);
        assert_eq!(place_in_description(Some("Texte"), &files, false).as_deref(), Some("Texte"));
        assert_eq!(
            place_in_description(Some("[b](attachment:2) et [b](attachment:2)"), &files, false).as_deref(),
            Some("[b](s3://baaton-uploads/org/1.bin) et [b](s3://baaton-uploads/org/1.bin)")
        );
    }

    #[tokio::test]
    async fn reads_inline_files_the_way_models_send_them() {
        let args = json!({"attachments": [
            {"text": "<h1>V91</h1>", "file_name": "maquettes/v91.html"},
            {"content_base64": "data:image/png;base64,iVBO\nRw0K", "file_name": "../../etc/capture.png"},
            {"content_base64": "aGVsbG8"},
            {"text": "plain log"}
        ]});
        let files = read_files(&args).await.expect("inline files read");
        let summary: Vec<(String, String, usize)> = files
            .iter()
            .map(|f| (f.name.clone(), f.mime_type.clone(), f.bytes.len()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("v91.html".into(), "text/html".into(), 12),
                ("capture.png".into(), "image/png".into(), 6),
                ("attachment-3.bin".into(), "application/octet-stream".into(), 5),
                ("attachment-4.txt".into(), "text/plain".into(), 9),
            ]
        );

        for (bad, why) in [
            (json!({"attachments": [{"file_name": "x.png"}]}), "needs download_url"),
            (json!({"attachments": [{"text": ""}]}), "is empty"),
            (json!({"attachments": [{"content_base64": "%%%"}]}), "not valid base64"),
            (json!({"attachments": "x"}), "must be an array"),
            (json!({"files": [{"file_id": "file_1", "text": "x"}]}), "has no download_url"),
        ] {
            let err = read_files(&bad).await.err().unwrap_or_default();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }
}
