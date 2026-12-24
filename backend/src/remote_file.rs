//! Files an MCP client asks Baaton to fetch and attach to a ticket. ChatGPT
//! hands a file the user gave it as a temporary download link
//! (`openai/fileParams`); other agents may pass any public link. The link is
//! chosen by the agent, so the fetch only reaches public addresses.

use crate::routes::webhooks::is_disallowed_ip;
use reqwest::{header, Url};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

const MAX_REDIRECTS: usize = 3;

pub struct RemoteFile {
    pub bytes: Vec<u8>,
    pub mime_type: Option<String>,
    /// From `Content-Disposition`, else the last segment of the final URL.
    pub file_name: Option<String>,
}

/// GETs `url` over https: each hop's host is resolved first, every address
/// must be public, the connection is pinned to the address checked (no DNS
/// rebinding between check and connect), and redirects are followed by hand
/// (three at most) under the same rules. The body stops at `max_bytes`.
pub async fn fetch_public_file(url: &str, max_bytes: usize) -> Result<RemoteFile, String> {
    let mut current = Url::parse(url.trim()).map_err(|_| "invalid file link".to_string())?;
    for _ in 0..=MAX_REDIRECTS {
        let (host, addr) = public_target(&current).await?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(45))
            .resolve(&host, addr)
            .build()
            .map_err(|e| e.to_string())?;
        let mut resp = http
            .get(current.clone())
            .send()
            .await
            .map_err(|_| format!("file unreachable on {host}"))?;
        if resp.status().is_redirection() {
            current = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|loc| current.join(loc).ok())
                .ok_or("file link redirects without a destination")?;
            continue;
        }
        if !resp.status().is_success() {
            return Err(format!("file download failed: HTTP {}", resp.status().as_u16()));
        }
        if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
            return Err(too_big(max_bytes));
        }
        let mime_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(';').next().unwrap_or(v).trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        let file_name = resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(disposition_file_name)
            .or_else(|| last_path_segment(&current));
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| "file download interrupted".to_string())?
        {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > max_bytes {
                return Err(too_big(max_bytes));
            }
        }
        return Ok(RemoteFile { bytes, mime_type, file_name });
    }
    Err("file link redirects too many times".into())
}

fn too_big(max_bytes: usize) -> String {
    format!("file too large: {} MB at most", max_bytes / (1024 * 1024))
}

/// The host of an https URL on the default port and one of its addresses,
/// all of them public. IP literals are refused: a link handed over by a
/// client names a domain.
async fn public_target(url: &Url) -> Result<(String, SocketAddr), String> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("file link refused: https on the default port, without credentials".into());
    }
    let host = url.host_str().ok_or("file link has no host")?.to_string();
    if host.starts_with('[') || host.parse::<IpAddr>().is_ok() {
        return Err("file link refused: a domain name is required".into());
    }
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 443))
        .await
        .map_err(|_| format!("unknown domain: {host}"))?
        .collect();
    if addrs.is_empty() || addrs.iter().any(|a| is_disallowed_ip(a.ip())) {
        return Err(format!("file link refused: {host} does not point to a public address"));
    }
    Ok((host, addrs[0]))
}

/// `filename*=UTF-8''<percent-encoded>` (preferred) or `filename="..."`.
fn disposition_file_name(value: &str) -> Option<String> {
    let mut plain = None;
    for part in value.split(';').map(str::trim) {
        let Some((key, raw)) = part.split_once('=') else { continue };
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let encoded = raw.trim().trim_matches('"');
                let encoded = encoded.rsplit('\'').next().unwrap_or(encoded);
                let decoded = percent_decode(encoded);
                if !decoded.trim().is_empty() {
                    return Some(decoded);
                }
            }
            "filename" => {
                let name = raw.trim().trim_matches('"').to_string();
                if !name.trim().is_empty() {
                    plain = Some(name);
                }
            }
            _ => {}
        }
    }
    plain
}

/// The last path segment when it looks like a file name (it has an extension).
fn last_path_segment(url: &Url) -> Option<String> {
    let segment = url.path_segments()?.next_back()?;
    let name = percent_decode(segment);
    name.contains('.').then_some(name).filter(|n| !n.starts_with('.'))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn refused(url: &str) -> String {
        let parsed = Url::parse(url).expect("test URL parses");
        public_target(&parsed).await.expect_err(url)
    }

    // The link comes from the model, so every way to reach a private host
    // must be refused before any connection is made.
    #[tokio::test]
    async fn refuses_links_that_could_reach_a_private_host() {
        assert!(refused("http://example.com/a.png").await.contains("https"));
        assert!(refused("https://example.com:8443/a.png").await.contains("default port"));
        assert!(refused("https://user:pw@example.com/a.png").await.contains("credentials"));
        assert!(refused("https://127.0.0.1/a.png").await.contains("domain name"));
        assert!(refused("https://[::1]/a.png").await.contains("domain name"));
        assert!(refused("https://10.0.0.7/a.png").await.contains("domain name"));
        assert!(refused("https://localhost/a.png").await.contains("public address"));
    }

    #[test]
    fn reads_the_file_name_a_download_link_announces() {
        let cases = [
            ("attachment; filename=\"capture V91.png\"", Some("capture V91.png")),
            ("attachment; filename*=UTF-8''maquette%20%C3%A9cran.html", Some("maquette écran.html")),
            ("attachment; filename=\"a.txt\"; filename*=UTF-8''b%2Etxt", Some("b.txt")),
            ("inline", None),
        ];
        for (header, expected) in cases {
            assert_eq!(disposition_file_name(header).as_deref(), expected, "{header}");
        }
        let url = Url::parse("https://files.example.com/x/capture%20V91.png?sig=1").unwrap();
        assert_eq!(last_path_segment(&url).as_deref(), Some("capture V91.png"));
        let url = Url::parse("https://files.example.com/file-abc123").unwrap();
        assert_eq!(last_path_segment(&url), None);
    }
}
