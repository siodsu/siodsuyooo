//! Subscription fetching: local files, `file://`, `http://` and `https://`.
//!
//! HTTPS uses `rustls` (the exact version and fork patched at the workspace
//! root, matching `Vendor/shoes`) with `webpki-roots` and `tokio-rustls`.
//! Redirects (301/302/303/307/308), `Content-Length` and chunked bodies are
//! handled; the client is intentionally tiny and has no connection pooling
//! because subscriptions are refreshed rarely and the daemon keeps a strict
//! memory budget.
//!
//! For HTTP(S) requests the device identity headers required by B2B panels
//! (`X-HWID`, `X-Device-OS`, `X-App-Version`) are sent, and profile metadata
//! headers (`Profile-Title`, `Subscription-Userinfo`,
//! `Profile-Update-Interval`, `Support-Url`, `Profile-Web-Page-Url`) are
//! parsed from the final response.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::device::{DeviceInfo, HEADER_APP_VERSION, HEADER_DEVICE_OS, HEADER_HWID};
use crate::error::{EngineError, EngineResult};
use crate::model::{ClientEmulation, ProfileMetadata, SubscriptionUserInfo};

/// Timeout for a complete subscription download (including redirects).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: u8 = 4;

/// Result of loading a subscription source: raw payload plus profile metadata
/// parsed from HTTP response headers (empty for local files).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSource {
    pub body: String,
    pub profile: ProfileMetadata,
}

/// Loads a subscription payload without exposing metadata. Uses an ephemeral
/// device identity for HTTP(S) requests; prefer [`load_source_with_device`]
/// in the daemon so the persistent HWID is sent.
pub async fn load_source(source: &str) -> EngineResult<String> {
    Ok(load_source_with_device(source, &DeviceInfo::ephemeral())
        .await?
        .body)
}

/// Loads a subscription payload and its profile metadata from a URL or path.
pub async fn load_source_with_device(
    source: &str,
    device: &DeviceInfo,
) -> EngineResult<LoadedSource> {
    load_source_with_emulation(source, device, &ClientEmulation::Native).await
}

/// Loads a subscription payload and its profile metadata, applying the
/// configured client emulation (`User-Agent` / extra headers) to HTTP(S)
/// requests.
pub async fn load_source_with_emulation(
    source: &str,
    device: &DeviceInfo,
    emulation: &ClientEmulation,
) -> EngineResult<LoadedSource> {
    let source = source.trim();
    if source.is_empty() {
        return Err(EngineError::subscription("subscription source is empty"));
    }

    if let Some(scheme) = source.split_once("://").map(|(scheme, _)| scheme) {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return fetch_subscription_with_emulation(source, DEFAULT_TIMEOUT, device, emulation)
                .await;
        }
        if scheme.eq_ignore_ascii_case("file") {
            let rest = &source[scheme.len() + 3..];
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            let path = file_url_to_path(rest);
            return read_local_file(&path).await;
        }
        return Err(EngineError::subscription(format!(
            "unsupported subscription scheme: {scheme}"
        )));
    }

    read_local_file(source).await
}

async fn read_local_file(path: &str) -> EngineResult<LoadedSource> {
    let bytes = tokio::fs::read(path).await.map_err(|error| {
        EngineError::subscription(format!("cannot read subscription file {path}: {error}"))
    })?;
    let body = String::from_utf8(bytes).map_err(|_| {
        EngineError::subscription(format!("subscription file {path} is not valid UTF-8"))
    })?;
    Ok(LoadedSource {
        body,
        profile: ProfileMetadata::default(),
    })
}

fn file_url_to_path(rest: &str) -> String {
    let decoded = decode_percent(rest);
    #[cfg(windows)]
    {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return decoded[1..].to_owned();
        }
    }
    decoded
}

fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Parsed HTTP(S) URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpUrl {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path plus optional query, always starting with `/`.
    pub request_target: String,
    host_header: String,
}

impl HttpUrl {
    /// Parses an absolute `http://` or `https://` URL.
    pub fn parse(url: &str) -> EngineResult<Self> {
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| EngineError::http(format!("invalid URL: {url}")))?;
        let https = match scheme.to_ascii_lowercase().as_str() {
            "http" => false,
            "https" => true,
            other => return Err(EngineError::http(format!("unsupported URL scheme: {other}"))),
        };

        let (authority, target) = match rest.find(|ch| ch == '/' || ch == '?' || ch == '#') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        // Credentials in subscription URLs are ignored.
        let authority = authority
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(authority);
        if authority.is_empty() {
            return Err(EngineError::http(format!("URL has no host: {url}")));
        }

        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
            let (host, tail) = stripped.split_once(']').ok_or_else(|| {
                EngineError::http(format!("invalid IPv6 host in URL: {url}"))
            })?;
            let port = match tail.strip_prefix(':') {
                Some(port) => port
                    .parse::<u16>()
                    .map_err(|_| EngineError::http(format!("invalid port in URL: {url}")))?,
                None if tail.is_empty() => default_port,
                None => return Err(EngineError::http(format!("invalid authority in URL: {url}"))),
            };
            (host.to_owned(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) if !host.contains(':') => (
                    host.to_owned(),
                    port.parse::<u16>()
                        .map_err(|_| EngineError::http(format!("invalid port in URL: {url}")))?,
                ),
                _ => (authority.to_owned(), default_port),
            }
        };
        if host.is_empty() {
            return Err(EngineError::http(format!("URL has no host: {url}")));
        }

        let host_header = if port == default_port {
            if host.contains(':') {
                format!("[{host}]")
            } else {
                host.clone()
            }
        } else if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let target = target.split('#').next().unwrap_or("/");
        let request_target = if target.is_empty() {
            "/".to_owned()
        } else if target.starts_with('/') {
            target.to_owned()
        } else if target.starts_with('?') {
            format!("/{target}")
        } else {
            format!("/{target}")
        };

        Ok(Self {
            https,
            host,
            port,
            request_target,
            host_header,
        })
    }
}

/// Downloads `url` as UTF-8 text with a deadline. Follows redirects and parses
/// profile metadata from the response headers.
pub async fn fetch_subscription(
    url: &str,
    timeout: Duration,
    device: &DeviceInfo,
) -> EngineResult<LoadedSource> {
    fetch_subscription_with_emulation(url, timeout, device, &ClientEmulation::Native).await
}

/// Like [`fetch_subscription`], but sends the headers of `emulation`.
pub async fn fetch_subscription_with_emulation(
    url: &str,
    timeout: Duration,
    device: &DeviceInfo,
    emulation: &ClientEmulation,
) -> EngineResult<LoadedSource> {
    tokio::time::timeout(timeout, fetch_subscription_inner(url, device, emulation))
        .await
        .map_err(|_| {
            EngineError::http(format!(
                "request to {url} timed out after {}s",
                timeout.as_secs()
            ))
        })?
}

/// Downloads `url` as UTF-8 text, discarding profile metadata.
pub async fn fetch_text(url: &str, timeout: Duration) -> EngineResult<String> {
    let device = DeviceInfo::ephemeral();
    Ok(
        fetch_subscription_with_emulation(url, timeout, &device, &ClientEmulation::Native)
            .await?
            .body,
    )
}

/// Downloads raw bytes from `url` (follows redirects); used by the updater for
/// `manifest.json` and update artifacts.
pub async fn fetch_bytes(url: &str, timeout: Duration) -> EngineResult<Vec<u8>> {
    let device = DeviceInfo::ephemeral();
    tokio::time::timeout(timeout, fetch_bytes_inner(url, &device))
        .await
        .map_err(|_| {
            EngineError::http(format!(
                "request to {url} timed out after {}s",
                timeout.as_secs()
            ))
        })?
}

async fn fetch_bytes_inner(url: &str, device: &DeviceInfo) -> EngineResult<Vec<u8>> {
    let mut current = HttpUrl::parse(url)?;
    let mut redirects: u8 = 0;
    loop {
        let response = fetch_once(&current, device, &ClientEmulation::Native).await?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if redirects >= MAX_REDIRECTS {
                return Err(EngineError::http("too many HTTP redirects"));
            }
            let location = response.location.ok_or_else(|| {
                EngineError::http(format!(
                    "HTTP {} redirect without a Location header",
                    response.status
                ))
            })?;
            current = resolve_redirect(&current, &location)?;
            redirects += 1;
            continue;
        }
        if !(200..300).contains(&response.status) {
            return Err(EngineError::http(format!(
                "server returned HTTP {} for {}",
                response.status, current.host
            )));
        }
        return Ok(response.body);
    }
}

async fn fetch_subscription_inner(
    url: &str,
    device: &DeviceInfo,
    emulation: &ClientEmulation,
) -> EngineResult<LoadedSource> {
    let mut current = HttpUrl::parse(url)?;
    let mut redirects: u8 = 0;

    loop {
        let response = fetch_once(&current, device, emulation).await?;

        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if redirects >= MAX_REDIRECTS {
                return Err(EngineError::http("too many HTTP redirects"));
            }
            let location = response.location.ok_or_else(|| {
                EngineError::http(format!(
                    "HTTP {} redirect without a Location header",
                    response.status
                ))
            })?;
            current = resolve_redirect(&current, &location)?;
            redirects += 1;
            continue;
        }

        if !(200..300).contains(&response.status) {
            return Err(EngineError::http(format!(
                "server returned HTTP {} for {}",
                response.status,
                current.host
            )));
        }

        let body = String::from_utf8(response.body)
            .map_err(|_| EngineError::http("response body is not valid UTF-8"))?;
        return Ok(LoadedSource {
            body,
            profile: response.profile,
        });
    }
}

fn resolve_redirect(base: &HttpUrl, location: &str) -> EngineResult<HttpUrl> {
    let location = location.trim();
    if location.starts_with("http://") || location.starts_with("https://") {
        return HttpUrl::parse(location);
    }
    let scheme = if base.https { "https" } else { "http" };
    let default_port = if base.https { 443 } else { 80 };
    let host = if base.host.contains(':') {
        format!("[{}]", base.host)
    } else {
        base.host.clone()
    };
    let authority = if base.port == default_port {
        host
    } else {
        format!("{host}:{}", base.port)
    };
    let target = if location.starts_with('/') {
        location.to_owned()
    } else {
        format!("/{location}")
    };
    HttpUrl::parse(&format!("{scheme}://{authority}{target}"))
}

struct RawResponse {
    status: u16,
    location: Option<String>,
    body: Vec<u8>,
    profile: ProfileMetadata,
}

fn sanitize_header_value(value: &str) -> String {
    value
        .chars()
        .filter(|ch| *ch != '\r' && *ch != '\n' && *ch != '\0')
        .collect()
}

/// Builds the HTTP headers for a subscription request, combining the device
/// identity (`X-HWID`, `X-Device-OS`, `X-App-Version`) with the selected
/// [`ClientEmulation`] (`User-Agent` and client-specific extra headers).
pub fn subscription_headers(
    device: &DeviceInfo,
    emulation: &ClientEmulation,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = vec![
        (
            "User-Agent".to_owned(),
            sanitize_header_value(&emulation.user_agent()),
        ),
        ("Accept".to_owned(), "*/*".to_owned()),
        ("Accept-Encoding".to_owned(), "identity".to_owned()),
        ("Connection".to_owned(), "close".to_owned()),
        (
            HEADER_HWID.to_owned(),
            sanitize_header_value(&device.hwid),
        ),
        (
            HEADER_DEVICE_OS.to_owned(),
            sanitize_header_value(&device.os),
        ),
        (
            HEADER_APP_VERSION.to_owned(),
            sanitize_header_value(&device.app_version),
        ),
    ];
    for (name, value) in emulation.extra_headers() {
        set_header(&mut headers, &name, &sanitize_header_value(&value));
    }
    headers
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
    {
        existing.1 = value.to_owned();
    } else {
        headers.push((name.to_owned(), value.to_owned()));
    }
}

async fn fetch_once(
    url: &HttpUrl,
    device: &DeviceInfo,
    emulation: &ClientEmulation,
) -> EngineResult<RawResponse> {
    let tcp = TcpStream::connect((url.host.as_str(), url.port))
        .await
        .map_err(|error| {
            EngineError::http(format!(
                "cannot connect to {}:{}: {error}",
                url.host, url.port
            ))
        })?;

    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\n",
        url.request_target, url.host_header,
    );
    for (name, value) in subscription_headers(device, emulation) {
        request.push_str(&name);
        request.push_str(": ");
        request.push_str(&value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");

    let raw = if url.https {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // ring is used instead of aws-lc-rs to keep the daemon dependency
        // footprint small; the only ring provider constructor is flagged
        // deprecated upstream solely because it lacks post-quantum KEMs.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| {
                EngineError::http(format!("TLS protocol configuration error: {error}"))
            })?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let server_name = rustls::pki_types::ServerName::try_from(url.host.clone())
            .map_err(|error| {
                EngineError::http(format!("invalid TLS server name `{}`: {error}", url.host))
            })?;
        let mut tls = connector.connect(server_name, tcp).await.map_err(|error| {
            EngineError::http(format!("TLS handshake with {} failed: {error}", url.host))
        })?;
        exchange(&mut tls, &request).await?
    } else {
        let mut tcp = tcp;
        exchange(&mut tcp, &request).await?
    };

    parse_response(&raw)
}

async fn exchange<S>(stream: &mut S, request: &str) -> EngineResult<Vec<u8>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|error| EngineError::http(format!("failed to send request: {error}")))?;
    stream
        .flush()
        .await
        .map_err(|error| EngineError::http(format!("failed to flush request: {error}")))?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| EngineError::http(format!("failed to read response: {error}")))?;
        if read == 0 {
            break;
        }
        if raw.len() + read > MAX_RESPONSE_BYTES {
            return Err(EngineError::http("HTTP response exceeds the size limit"));
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    Ok(raw)
}

fn parse_response(raw: &[u8]) -> EngineResult<RawResponse> {
    let header_end = find_bytes(raw, b"\r\n\r\n")
        .ok_or_else(|| EngineError::http("malformed HTTP response: missing header terminator"))?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| EngineError::http("malformed HTTP response: non-UTF-8 headers"))?;
    let body_raw = &raw[header_end + 4..];

    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| EngineError::http("malformed HTTP response: missing status line"))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(EngineError::http(format!(
            "malformed HTTP status line: {status_line}"
        )));
    }
    let status: u16 = parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| EngineError::http(format!("malformed HTTP status code: {status_line}")))?;

    let mut location = None;
    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            continue;
        }
        headers.push((name.to_owned(), value.to_owned()));
        if name.eq_ignore_ascii_case("location") {
            location = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse::<usize>().ok();
        }
    }

    let body = if chunked {
        decode_chunked(body_raw)?
    } else if let Some(length) = content_length {
        if body_raw.len() < length {
            return Err(EngineError::http("truncated HTTP response body"));
        }
        body_raw[..length].to_vec()
    } else {
        body_raw.to_vec()
    };

    Ok(RawResponse {
        status,
        location,
        body,
        profile: metadata_from_headers(&headers),
    })
}

// ---------------------------------------------------------------------------
// Subscription profile metadata headers
// ---------------------------------------------------------------------------

/// Decodes a `Profile-Title` header value: strips a `base64:` prefix (when
/// present and valid) and applies URL percent-decoding.
pub fn parse_profile_title(raw: &str) -> String {
    ProfileMetadata::decode_title(raw)
}

/// Parses `Subscription-Userinfo`:
/// `upload=123; download=456; total=789; expire=1700000000`.
///
/// Unknown keys are ignored; `expire=0` is treated as "no expiry".
pub fn parse_subscription_userinfo(raw: &str) -> Option<SubscriptionUserInfo> {
    let mut upload: Option<u64> = None;
    let mut download: Option<u64> = None;
    let mut total: Option<u64> = None;
    let mut expire: Option<u64> = None;

    for part in raw.split(|ch| ch == ';' || ch == ',') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let Ok(number) = value.trim().parse::<u64>() else {
            continue;
        };
        match key.as_str() {
            "upload" => upload = Some(number),
            "download" => download = Some(number),
            "total" => total = Some(number),
            "expire" => expire = Some(number),
            _ => {}
        }
    }

    if upload.is_none() && download.is_none() && total.is_none() {
        return None;
    }
    Some(SubscriptionUserInfo {
        upload: upload.unwrap_or(0),
        download: download.unwrap_or(0),
        total: total.unwrap_or(0),
        expire_unix: expire.filter(|value| *value != 0),
    })
}

/// Parses `Profile-Update-Interval` (hours). Accepts plain numbers with an
/// optional alphabetic suffix (`24`, `24h`); zero and invalid values are
/// ignored.
pub fn parse_update_interval_hours(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let trimmed = trimmed.trim_end_matches(|ch: char| ch.is_ascii_alphabetic());
    let hours = trimmed.trim().parse::<u32>().ok()?;
    if hours == 0 { None } else { Some(hours) }
}

/// Extracts all supported profile metadata from response headers.
pub fn metadata_from_headers(headers: &[(String, String)]) -> ProfileMetadata {
    let mut profile = ProfileMetadata::default();
    for (name, value) in headers {
        match name.to_ascii_lowercase().as_str() {
            "profile-title" => {
                let title = parse_profile_title(value);
                if !title.is_empty() {
                    profile.title = Some(title);
                }
            }
            "subscription-userinfo" => {
                if let Some(info) = parse_subscription_userinfo(value) {
                    profile.userinfo = Some(info);
                }
            }
            "profile-update-interval" => {
                if let Some(hours) = parse_update_interval_hours(value) {
                    profile.update_interval_hours = Some(hours);
                }
            }
            "support-url" | "profile-support-url" => {
                let url = value.trim();
                if !url.is_empty() {
                    profile.support_url = Some(url.to_owned());
                }
            }
            "profile-web-page-url" => {
                let url = value.trim();
                if !url.is_empty() {
                    profile.web_page_url = Some(url.to_owned());
                }
            }
            _ => {}
        }
    }
    profile
}

fn decode_chunked(mut data: &[u8]) -> EngineResult<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_bytes(data, b"\r\n")
            .ok_or_else(|| EngineError::http("malformed chunked body: missing size line"))?;
        let size_line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| EngineError::http("malformed chunked body: non-UTF-8 size line"))?;
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| EngineError::http(format!("malformed chunk size: {size_text}")))?;
        data = &data[line_end + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 {
            return Err(EngineError::http("truncated chunked body"));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(out)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use tokio::net::TcpListener;

    async fn read_request(stream: &mut TcpStream) -> String {
        let mut buf = [0u8; 2048];
        let mut request = Vec::new();
        loop {
            let read = stream.read(&mut buf).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buf[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    #[test]
    fn parses_http_urls() {
        let url = HttpUrl::parse("https://example.com/sub?token=abc").unwrap();
        assert!(url.https);
        assert_eq!(url.host, "example.com");
        assert_eq!(url.port, 443);
        assert_eq!(url.request_target, "/sub?token=abc");
        assert_eq!(url.host_header, "example.com");

        let url = HttpUrl::parse("http://user:pass@127.0.0.1:8080").unwrap();
        assert!(!url.https);
        assert_eq!(url.host, "127.0.0.1");
        assert_eq!(url.port, 8080);
        assert_eq!(url.request_target, "/");
        assert_eq!(url.host_header, "127.0.0.1:8080");

        let url = HttpUrl::parse("https://[::1]:8443/x#frag").unwrap();
        assert_eq!(url.host, "::1");
        assert_eq!(url.port, 8443);
        assert_eq!(url.request_target, "/x");
        assert_eq!(url.host_header, "[::1]:8443");

        assert!(HttpUrl::parse("ftp://example.com").is_err());
        assert!(HttpUrl::parse("https://example.com:notaport").is_err());
    }

    #[test]
    fn parses_content_length_and_chunked_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhelloEXTRA";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"hello");

        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.body, b"hello world");

        let raw = b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(response.location.as_deref(), Some("/next"));

        assert!(parse_response(b"garbage").is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhi").is_err());
    }

    #[test]
    fn resolves_relative_redirects() {
        let base = HttpUrl::parse("https://example.com/a/b?x=1").unwrap();
        let next = resolve_redirect(&base, "/final").unwrap();
        assert_eq!(next.host, "example.com");
        assert_eq!(next.port, 443);
        assert_eq!(next.request_target, "/final");
        let absolute = resolve_redirect(&base, "http://other.example:8080/z").unwrap();
        assert!(!absolute.https);
        assert_eq!(absolute.host, "other.example");
        assert_eq!(absolute.port, 8080);
    }

    #[test]
    fn decodes_profile_title_variants() {
        assert_eq!(parse_profile_title("Plain Title"), "Plain Title");
        assert_eq!(parse_profile_title("  Plain%20Title  "), "Plain Title");
        let encoded = format!("base64:{}", B64.encode("My VPN %D0%9C%D0%B8%D1%80"));
        assert_eq!(parse_profile_title(&encoded), "My VPN Мир");
        // Invalid base64 is kept verbatim rather than losing the title.
        assert_eq!(
            parse_profile_title("base64:!!!not-base64!!!"),
            "base64:!!!not-base64!!!"
        );
    }

    #[test]
    fn parses_subscription_userinfo_header() {
        assert_eq!(
            parse_subscription_userinfo(
                "upload=10; download=20; total=100; expire=1700000000"
            ),
            Some(SubscriptionUserInfo {
                upload: 10,
                download: 20,
                total: 100,
                expire_unix: Some(1_700_000_000),
            })
        );
        assert_eq!(
            parse_subscription_userinfo("upload=10;download=20;total=0;expire=0"),
            Some(SubscriptionUserInfo {
                upload: 10,
                download: 20,
                total: 0,
                expire_unix: None,
            })
        );
        assert_eq!(
            parse_subscription_userinfo("total=500"),
            Some(SubscriptionUserInfo {
                upload: 0,
                download: 0,
                total: 500,
                expire_unix: None,
            })
        );
        assert_eq!(parse_subscription_userinfo("garbage"), None);
        assert_eq!(parse_subscription_userinfo(""), None);
    }

    #[test]
    fn parses_update_interval_header() {
        assert_eq!(parse_update_interval_hours("24"), Some(24));
        assert_eq!(parse_update_interval_hours(" 12h "), Some(12));
        assert_eq!(parse_update_interval_hours("0"), None);
        assert_eq!(parse_update_interval_hours("never"), None);
        assert_eq!(parse_update_interval_hours(""), None);
    }

    #[test]
    fn extracts_all_metadata_from_headers_case_insensitively() {
        let title = format!("base64:{}", B64.encode("B2B Panel"));
        let headers = vec![
            ("PROFILE-TITLE".to_owned(), title),
            (
                "subscription-userinfo".to_owned(),
                "upload=1; download=2; total=10; expire=99".to_owned(),
            ),
            ("Profile-Update-Interval".to_owned(), "6".to_owned()),
            ("Support-Url".to_owned(), "https://t.me/support".to_owned()),
            (
                "Profile-Web-Page-Url".to_owned(),
                "https://panel.example.com".to_owned(),
            ),
            ("X-Unrelated".to_owned(), "ignored".to_owned()),
        ];
        let profile = metadata_from_headers(&headers);
        assert_eq!(profile.title.as_deref(), Some("B2B Panel"));
        assert_eq!(profile.userinfo.unwrap().total, 10);
        assert_eq!(profile.userinfo.unwrap().expire_unix, Some(99));
        assert_eq!(profile.update_interval_hours, Some(6));
        assert_eq!(profile.support_url.as_deref(), Some("https://t.me/support"));
        assert_eq!(
            profile.web_page_url.as_deref(),
            Some("https://panel.example.com")
        );
        assert_eq!(profile.source, None);
        assert_eq!(profile.updated_at_unix, 0);
    }

    #[tokio::test]
    async fn fetch_sends_device_headers_and_returns_profile_metadata() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let title = format!("base64:{}", B64.encode("Premium%20VPN"));

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert!(request.contains("X-HWID: hwid-test-1234\r\n"), "request: {request}");
            assert!(request.contains("X-Device-OS: Windows\r\n"), "request: {request}");
            assert!(request.contains("X-App-Version: 9.9.9\r\n"), "request: {request}");
            let response = format!(
                "HTTP/1.1 200 OK\r\nProfile-Title: {title}\r\nSubscription-Userinfo: upload=100; download=200; total=1000; expire=1800000000\r\nProfile-Update-Interval: 24\r\nSupport-Url: https://t.me/help\r\nProfile-Web-Page-Url: https://example.com/me\r\n\r\nvless://uuid@a.example.com:443#Node"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let device = DeviceInfo::new("hwid-test-1234", "Windows", "9.9.9");
        let loaded = fetch_subscription(&format!("http://{addr}/sub"), Duration::from_secs(5), &device)
            .await
            .unwrap();
        assert!(loaded.body.contains("vless://uuid@a.example.com:443#Node"));
        let profile = loaded.profile;
        assert_eq!(profile.title.as_deref(), Some("Premium VPN"));
        assert_eq!(
            profile.userinfo,
            Some(SubscriptionUserInfo {
                upload: 100,
                download: 200,
                total: 1000,
                expire_unix: Some(1_800_000_000),
            })
        );
        assert_eq!(profile.update_interval_hours, Some(24));
        assert_eq!(profile.support_url.as_deref(), Some("https://t.me/help"));
        assert_eq!(profile.web_page_url.as_deref(), Some("https://example.com/me"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn device_header_values_cannot_inject_crlf() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            let lines: Vec<&str> = request.lines().collect();
            // CR/LF are stripped, so the crafted value stays inside the
            // `X-HWID`/`X-Device-OS` lines and never starts a new header.
            assert!(lines.contains(&"X-HWID: hwidX-Injected: yes"), "request: {request}");
            assert!(lines.contains(&"X-Device-OS: LinuxX-Injected: yes"), "request: {request}");
            assert!(!lines.iter().any(|line| line.starts_with("X-Injected")), "request: {request}");
            assert!(lines.contains(&"X-App-Version: 1.0"), "request: {request}");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });

        let device = DeviceInfo::new("hwid\r\nX-Injected: yes", "Linux\r\nX-Injected: yes", "1.0");
        let loaded = fetch_subscription(&format!("http://{addr}/sub"), Duration::from_secs(5), &device)
            .await
            .unwrap();
        assert_eq!(loaded.body, "ok");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_plain_http_with_chunked_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert!(request.starts_with("GET /sub HTTP/1.1\r\n"), "request: {request}");
            assert!(request.contains("Host: 127.0.0.1:"), "request: {request}");
            assert!(request.contains("User-Agent: "), "request: {request}");
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
                )
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });

        let body = fetch_text(&format!("http://{addr}/sub"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(body, "hello world");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_follows_relative_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                if index == 0 {
                    assert!(request.starts_with("GET /start HTTP/1.1\r\n"));
                    stream
                        .write_all(b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .unwrap();
                } else {
                    assert!(request.starts_with("GET /final HTTP/1.1\r\n"));
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone")
                        .await
                        .unwrap();
                }
                stream.shutdown().await.unwrap();
            }
        });

        let body = fetch_text(&format!("http://{addr}/start"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(body, "done");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fetch_reports_non_success_status() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });

        let error = fetch_text(&format!("http://{addr}/missing"), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(error, EngineError::Http(_)));
        assert!(error.to_string().contains("404"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn load_source_reads_local_files() {
        let path = std::env::temp_dir().join(format!(
            "myproxy-engine-fetch-test-{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, "vless://uuid@example.com:443#Local").unwrap();
        let text = load_source(path.to_str().unwrap()).await.unwrap();
        assert!(text.contains("vless://"));
        let loaded = load_source_with_device(
            path.to_str().unwrap(),
            &DeviceInfo::new("hwid-local-test", "Linux", "0.1.0"),
        )
        .await
        .unwrap();
        assert_eq!(loaded.profile, ProfileMetadata::default());
        let _ = std::fs::remove_file(&path);

        assert!(load_source("").await.is_err());
        assert!(load_source("ftp://example.com/sub").await.is_err());
    }

    #[test]
    fn subscription_headers_apply_client_emulation() {
        let device = DeviceInfo::new("hwid-1", "Linux", "0.1.0");

        let native = subscription_headers(&device, &ClientEmulation::Native);
        assert!(native
            .iter()
            .any(|(name, value)| name == "User-Agent" && value.starts_with(crate::branding::APP_NAME)));
        assert!(native.iter().any(|(name, value)| name == "X-HWID" && value == "hwid-1"));
        assert!(native.iter().any(|(name, value)| name == "X-Device-OS" && value == "Linux"));
        assert!(native.iter().any(|(name, value)| name == "X-App-Version" && value == "0.1.0"));

        let happ = subscription_headers(&device, &ClientEmulation::Happ);
        assert!(happ
            .iter()
            .any(|(name, value)| name == "User-Agent" && value == "Happ/2.5.0"));
        assert!(happ
            .iter()
            .any(|(name, value)| name == "X-App-Version" && value == "2.5.0"));
        assert!(happ.iter().any(|(name, value)| name == "X-HWID" && value == "hwid-1"));
        // Preset overrides must not duplicate header names.
        let mut names: Vec<String> = happ.iter().map(|(name, _)| name.to_lowercase()).collect();
        let total = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), total);

        let v2 = subscription_headers(&device, &ClientEmulation::V2RayTun);
        assert!(v2
            .iter()
            .any(|(name, value)| name == "User-Agent" && value.contains("v2rayTun")));

        let hiddify = subscription_headers(&device, &ClientEmulation::Hiddify);
        assert!(hiddify
            .iter()
            .any(|(name, value)| name == "User-Agent" && value.contains("Hiddify")));

        let custom = subscription_headers(
            &device,
            &ClientEmulation::Custom {
                user_agent: "MyApp/7.0".into(),
            },
        );
        assert!(custom
            .iter()
            .any(|(name, value)| name == "User-Agent" && value == "MyApp/7.0"));
    }

    #[tokio::test]
    async fn fetch_applies_emulation_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            assert!(request.contains("User-Agent: Happ/2.5.0\r\n"), "request: {request}");
            assert!(request.contains("X-App-Version: 2.5.0\r\n"), "request: {request}");
            assert!(request.contains("X-HWID: hwid-emu\r\n"), "request: {request}");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
        });

        let device = DeviceInfo::new("hwid-emu", "Android", "0.1.0");
        let loaded = fetch_subscription_with_emulation(
            &format!("http://{addr}/sub"),
            Duration::from_secs(5),
            &device,
            &ClientEmulation::Happ,
        )
        .await
        .unwrap();
        assert_eq!(loaded.body, "ok");
        server.await.unwrap();
    }
}
