//! Subscription parsing.
//!
//! Supports the two formats used by virtually every share-link subscription:
//!
//! * plain newline-separated share links (`vless://`, `vmess://`, `trojan://`,
//!   `ss://`, `socks://`, `http://`),
//! * the same list encoded as Base64 (standard or URL-safe, padded or not).
//!
//! It also accepts a JSON array of [`Node`] objects, which is handy for local
//! and test sources. Unsupported or malformed lines are skipped instead of
//! failing the whole subscription; an error is returned only when nothing
//! usable was found.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::Value;

use crate::error::{EngineError, EngineResult};
use crate::model::{Node, Protocol, Security, TransportOptions, XhttpMode};

/// Parses a subscription payload into nodes with `id == 0` (the state store
/// assigns ids when importing).
pub fn parse_subscription(body: &str) -> EngineResult<Vec<Node>> {
    let body = body.trim_start_matches('\u{feff}').trim();
    if body.is_empty() {
        return Err(EngineError::subscription("subscription payload is empty"));
    }

    // Own JSON format.
    if body.starts_with('[') {
        if let Ok(mut nodes) = serde_json::from_str::<Vec<Node>>(body) {
            for node in &mut nodes {
                node.id = 0;
            }
            if !nodes.is_empty() {
                return Ok(nodes);
            }
        }
    }

    let mut text = body.to_owned();
    if !text.contains("://") {
        if let Some(decoded) = decode_base64_text(body) {
            text = decoded;
        }
    }

    let mut nodes = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(node) = parse_uri(line) {
            nodes.push(node);
        }
    }

    if nodes.is_empty() {
        return Err(EngineError::subscription(
            "no supported proxy nodes found in subscription",
        ));
    }
    Ok(nodes)
}

/// Parses a single share link. Returns `None` for unsupported or malformed
/// links.
pub fn parse_uri(uri: &str) -> Option<Node> {
    let uri = uri.trim();
    let (scheme, rest) = uri.split_once("://")?;
    match scheme.to_ascii_lowercase().as_str() {
        "vless" => parse_vless(rest),
        "trojan" => parse_trojan(rest),
        "ss" => parse_shadowsocks(rest),
        "socks" | "socks5" => parse_plain_proxy(rest, false),
        "http" => parse_plain_proxy(rest, true),
        "vmess" => parse_vmess(rest),
        "hy2" | "hysteria2" => parse_hysteria2(rest),
        _ => None,
    }
}

struct UriParts {
    userinfo: Option<String>,
    host: String,
    port: u16,
    params: Vec<(String, String)>,
    name: Option<String>,
}

fn split_uri(rest: &str, default_port: Option<u16>) -> Option<UriParts> {
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (rest, None),
    };
    let (before_query, query) = match before_fragment.split_once('?') {
        Some((head, query)) => (head, Some(query)),
        None => (before_fragment, None),
    };
    // The authority ends at the first '/' (path). Share links rarely carry a
    // path; transports encode it in the `path` query parameter instead.
    let authority = before_query.split('/').next().unwrap_or(before_query);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo.to_owned()), hostport),
        None => (None, authority),
    };
    let (host, port) = split_host_port(hostport, default_port)?;
    let params = query.map(parse_query).unwrap_or_default();
    let name = fragment
        .map(percent_decode)
        .filter(|name| !name.is_empty());
    Some(UriParts {
        userinfo,
        host,
        port,
        params,
        name,
    })
}

fn split_host_port(hostport: &str, default_port: Option<u16>) -> Option<(String, u16)> {
    if hostport.is_empty() {
        return None;
    }
    if let Some(rest) = hostport.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(port) => port.parse::<u16>().ok()?,
            None if tail.is_empty() => default_port?,
            None => return None,
        };
        return Some((host.to_owned(), port));
    }
    match hostport.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => Some((host.to_owned(), port.parse::<u16>().ok()?)),
        Some(_) => None,
        None => Some((hostport.to_owned(), default_port?)),
    }
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) => (percent_decode(key), percent_decode(value)),
            None => (percent_decode(pair), String::new()),
        })
        .collect()
}

fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

fn truthy(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn parse_transport(params: &[(String, String)]) -> Option<TransportOptions> {
    let network = param(params, "type")
        .unwrap_or("tcp")
        .to_ascii_lowercase();
    let path = || {
        param(params, "path")
            .filter(|path| !path.is_empty())
            .unwrap_or("/")
            .to_owned()
    };
    let host = || {
        param(params, "host")
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
    };
    match network.as_str() {
        "" | "tcp" | "raw" => Some(TransportOptions::Tcp),
        "ws" | "websocket" => Some(TransportOptions::WebSocket {
            path: path(),
            host: host(),
        }),
        "httpupgrade" | "http-upgrade" | "http_upgrade" => Some(TransportOptions::HttpUpgrade {
            path: path(),
            host: host(),
        }),
        "xhttp" | "splithttp" | "xhttp-stream" => Some(TransportOptions::Xhttp {
            path: path(),
            host: host(),
            mode: parse_xhttp_mode(param(params, "mode")),
        }),
        "grpc" | "gun" => {
            let raw_service = param(params, "serviceName")
                .or_else(|| param(params, "service_name"))
                .or_else(|| param(params, "path"))
                .unwrap_or("");
            let service_name = raw_service.trim_matches('/').to_owned();
            let authority = param(params, "authority")
                .filter(|authority| !authority.is_empty())
                .map(str::to_owned)
                .or_else(host);
            let multi_mode = param(params, "mode")
                .is_some_and(|mode| mode.eq_ignore_ascii_case("multi"));
            Some(TransportOptions::Grpc {
                service_name,
                authority,
                multi_mode,
            })
        }
        // QUIC/KCP transports without a share-link mapping are skipped.
        _ => None,
    }
}

fn parse_xhttp_mode(raw: Option<&str>) -> XhttpMode {
    match raw.unwrap_or("auto").trim().to_ascii_lowercase().as_str() {
        "packet-up" | "packetup" | "packet_up" => XhttpMode::PacketUp,
        "stream-up" | "streamup" | "stream_up" => XhttpMode::StreamUp,
        "stream-one" | "streamone" | "stream_one" => XhttpMode::StreamOne,
        _ => XhttpMode::Auto,
    }
}

fn parse_fingerprint(params: &[(String, String)]) -> Option<String> {
    param(params, "fp")
        .filter(|fp| !fp.is_empty())
        .map(str::to_owned)
}

fn parse_security(params: &[(String, String)], server: &str, default_tls: bool) -> Option<Security> {
    let sni = param(params, "sni")
        .or_else(|| param(params, "peer"))
        .or_else(|| param(params, "host"))
        .filter(|sni| !sni.is_empty())
        .unwrap_or(server)
        .to_owned();
    let insecure = truthy(
        param(params, "allowinsecure")
            .or_else(|| param(params, "insecure"))
            .unwrap_or(""),
    );
    let requested = param(params, "security").map(str::to_ascii_lowercase);
    match requested.as_deref() {
        None | Some("") if default_tls => Some(Security::Tls {
            sni: Some(sni),
            insecure,
        }),
        None | Some("") | Some("none") => Some(Security::None),
        Some("tls") => Some(Security::Tls {
            sni: Some(sni),
            insecure,
        }),
        Some("reality") => {
            let public_key = param(params, "pbk")
                .filter(|key| !key.is_empty())?
                .to_owned();
            let short_id = param(params, "sid").unwrap_or("").to_owned();
            Some(Security::Reality {
                public_key,
                short_id,
                sni: Some(sni),
            })
        }
        Some(_) => None,
    }
}

fn fallback_name(server: &str, port: u16) -> String {
    format!("{server}:{port}")
}

fn parse_vless(rest: &str) -> Option<Node> {
    let parts = split_uri(rest, Some(443))?;
    let user_id = percent_decode(parts.userinfo.as_deref()?);
    if user_id.is_empty() {
        return None;
    }
    let transport = parse_transport(&parts.params)?;
    let security = parse_security(&parts.params, &parts.host, false)?;
    let vision = param(&parts.params, "flow")
        .is_some_and(|flow| flow.to_ascii_lowercase().contains("vision"));
    let fingerprint = parse_fingerprint(&parts.params);
    let name = parts
        .name
        .unwrap_or_else(|| fallback_name(&parts.host, parts.port));
    Some(Node {
        id: 0,
        name,
        protocol: Protocol::Vless { user_id, vision },
        server: parts.host,
        port: parts.port,
        security,
        transport,
        fingerprint,
        source: None,
    })
}

fn parse_trojan(rest: &str) -> Option<Node> {
    let parts = split_uri(rest, Some(443))?;
    let password = percent_decode(parts.userinfo.as_deref()?);
    if password.is_empty() {
        return None;
    }
    let transport = parse_transport(&parts.params)?;
    let security = parse_security(&parts.params, &parts.host, true)?;
    let fingerprint = parse_fingerprint(&parts.params);
    let name = parts
        .name
        .unwrap_or_else(|| fallback_name(&parts.host, parts.port));
    Some(Node {
        id: 0,
        name,
        protocol: Protocol::Trojan { password },
        server: parts.host,
        port: parts.port,
        security,
        transport,
        fingerprint,
        source: None,
    })
}

fn parse_hysteria2(rest: &str) -> Option<Node> {
    let parts = split_uri(rest, Some(443))?;
    let password = match parts.userinfo.as_deref() {
        Some(raw) if !raw.is_empty() => percent_decode(raw),
        _ => param(&parts.params, "auth")
            .or_else(|| param(&parts.params, "password"))
            .map(percent_decode)?,
    };
    if password.is_empty() {
        return None;
    }
    let sni = param(&parts.params, "sni")
        .filter(|sni| !sni.is_empty())
        .unwrap_or(&parts.host)
        .to_owned();
    let insecure = truthy(
        param(&parts.params, "insecure")
            .or_else(|| param(&parts.params, "allowinsecure"))
            .unwrap_or(""),
    );
    let obfs_password = match param(&parts.params, "obfs").map(str::to_ascii_lowercase) {
        None => None,
        Some(obfs) if obfs.is_empty() || obfs == "none" => None,
        Some(obfs) if obfs == "salamander" => {
            let secret = param(&parts.params, "obfs-password")
                .or_else(|| param(&parts.params, "obfs_password"))
                .filter(|secret| !secret.is_empty())?;
            Some(secret.to_owned())
        }
        Some(_) => return None,
    };
    let hopping_ports = param(&parts.params, "mport")
        .filter(|ports| !ports.is_empty())
        .map(str::to_owned);
    let name = parts
        .name
        .unwrap_or_else(|| fallback_name(&parts.host, parts.port));
    Some(Node {
        id: 0,
        name,
        protocol: Protocol::Hysteria2 {
            password,
            obfs_password,
            hopping_ports,
        },
        server: parts.host,
        port: parts.port,
        security: Security::Tls {
            sni: Some(sni),
            insecure,
        },
        transport: TransportOptions::Tcp,
        fingerprint: None,
        source: None,
    })
}

fn parse_plain_proxy(rest: &str, is_http: bool) -> Option<Node> {
    let default_port = if is_http { 80 } else { 1080 };
    let parts = split_uri(rest, Some(default_port))?;
    let (username, password) = match parts.userinfo {
        Some(raw) => match raw.split_once(':') {
            Some((user, password)) => (Some(percent_decode(user)), Some(percent_decode(password))),
            None => (Some(percent_decode(&raw)), None),
        },
        None => (None, None),
    };
    let protocol = if is_http {
        Protocol::Http { username, password }
    } else {
        Protocol::Socks { username, password }
    };
    let name = parts
        .name
        .unwrap_or_else(|| fallback_name(&parts.host, parts.port));
    Some(Node {
        id: 0,
        name,
        protocol,
        server: parts.host,
        port: parts.port,
        security: Security::None,
        transport: TransportOptions::Tcp,
        fingerprint: None,
        source: None,
    })
}

fn parse_shadowsocks(rest: &str) -> Option<Node> {
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (rest, None),
    };
    let before_query = match before_fragment.split_once('?') {
        Some((head, _query)) => head,
        None => before_fragment,
    };

    // Either `ss://userinfo@host:port` (where userinfo is plain
    // `method:password` or base64 of it) or the legacy
    // `ss://base64(method:password@host:port)`.
    let working = if before_query.contains('@') {
        before_query.to_owned()
    } else {
        let decoded = decode_base64_text(before_query)?;
        if !decoded.contains('@') {
            return None;
        }
        decoded
    };

    let parts = split_uri(&working, None)?;
    let raw_userinfo = parts.userinfo.as_deref()?;
    let credentials = if raw_userinfo.contains(':') {
        percent_decode(raw_userinfo)
    } else {
        let decoded = decode_base64(raw_userinfo)?;
        String::from_utf8(decoded).ok()?
    };
    let (method, password) = credentials.split_once(':')?;
    if method.is_empty() || password.is_empty() {
        return None;
    }
    let name = fragment
        .map(percent_decode)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback_name(&parts.host, parts.port));
    Some(Node {
        id: 0,
        name,
        protocol: Protocol::Shadowsocks {
            method: method.to_owned(),
            password: password.to_owned(),
        },
        server: parts.host,
        port: parts.port,
        security: Security::None,
        transport: TransportOptions::Tcp,
        fingerprint: None,
        source: None,
    })
}

fn parse_vmess(rest: &str) -> Option<Node> {
    let payload = match rest.split_once('#') {
        Some((head, _)) => head,
        None => rest,
    };
    let decoded = decode_base64_text(payload)?;
    let value: Value = serde_json::from_str(&decoded).ok()?;
    let object = value.as_object()?;

    let server = json_string(object.get("add"))?;
    if server.is_empty() {
        return None;
    }
    let port: u16 = match object.get("port") {
        Some(Value::Number(number)) => u16::try_from(number.as_u64()?).ok()?,
        Some(Value::String(text)) => text.trim().parse().ok()?,
        _ => return None,
    };
    let user_id = json_string(object.get("id"))?;
    if user_id.is_empty() {
        return None;
    }

    // shoes expects `any`, `none`, `aes-128-gcm` or `chacha20-poly1305`;
    // v2ray-style configs use `auto` for the same meaning as `any`.
    let cipher = match json_string(object.get("scy")) {
        Some(cipher) if !cipher.is_empty() && !cipher.eq_ignore_ascii_case("auto") => cipher,
        _ => "any".to_owned(),
    };

    let host_header = json_string(object.get("host")).filter(|host| !host.is_empty());
    let tls_enabled = json_string(object.get("tls"))
        .is_some_and(|value| value.eq_ignore_ascii_case("tls"));
    let security = if tls_enabled {
        let sni = json_string(object.get("sni"))
            .filter(|sni| !sni.is_empty())
            .or_else(|| host_header.clone())
            .unwrap_or_else(|| server.clone());
        Some(Security::Tls {
            sni: Some(sni),
            insecure: vmess_insecure(object.get("allowInsecure")),
        })
    } else {
        Some(Security::None)
    }?;

    let network = json_string(object.get("net"))
        .unwrap_or_else(|| "tcp".to_owned())
        .to_ascii_lowercase();
    let transport = match network.as_str() {
        "" | "tcp" | "raw" => TransportOptions::Tcp,
        "ws" | "websocket" => TransportOptions::WebSocket {
            path: json_string(object.get("path"))
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "/".to_owned()),
            host: host_header,
        },
        _ => return None,
    };

    let name = json_string(object.get("ps"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback_name(&server, port));
    Some(Node {
        id: 0,
        name,
        protocol: Protocol::Vmess { user_id, cipher },
        server,
        port,
        security,
        transport,
        fingerprint: None,
        source: None,
    })
}

fn vmess_insecure(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => truthy(text),
        Some(Value::Number(number)) => number.as_u64() == Some(1),
        _ => false,
    }
}

fn json_string(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

pub(crate) fn decode_base64_text(input: &str) -> Option<String> {
    let bytes = decode_base64(input)?;
    String::from_utf8(bytes).ok()
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let compact: String = input.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.is_empty() {
        return None;
    }
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(bytes) = engine.decode(compact.as_bytes()) {
            return Some(bytes);
        }
    }
    None
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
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

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as B64;

    #[test]
    fn parses_vless_tls_ws() {
        let uri = "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=cdn.example.com&fp=chrome&type=ws&path=%2Fws&host=edge.example.com&flow=xtls-rprx-vision#Frankfurt%20WS";
        let node = parse_uri(uri).expect("vless parsed");
        assert_eq!(node.name, "Frankfurt WS");
        assert_eq!(node.server, "example.com");
        assert_eq!(node.port, 443);
        assert_eq!(
            node.protocol,
            Protocol::Vless {
                user_id: "11111111-2222-3333-4444-555555555555".into(),
                vision: true,
            }
        );
        assert_eq!(
            node.transport,
            TransportOptions::WebSocket {
                path: "/ws".into(),
                host: Some("edge.example.com".into()),
            }
        );
        assert_eq!(
            node.security,
            Security::Tls {
                sni: Some("cdn.example.com".into()),
                insecure: false,
            }
        );
        assert_eq!(node.fingerprint.as_deref(), Some("chrome"));
    }

    #[test]
    fn parses_vless_all_transports_and_modes() {
        // XHTTP with REALITY, fingerprint and packet-up mode (3X-UI/Remnawave style).
        let xhttp = "vless://uuid@203.0.113.10:443?security=reality&pbk=PUBKEY&sid=0123abcd&sni=www.microsoft.com&fp=chrome&type=xhttp&path=%2Fxh%3Fed%3D2048&host=cdn.example.com&mode=packet-up#XHTTP";
        let node = parse_uri(xhttp).expect("xhttp parsed");
        assert_eq!(node.fingerprint.as_deref(), Some("chrome"));
        assert_eq!(
            node.security,
            Security::Reality {
                public_key: "PUBKEY".into(),
                short_id: "0123abcd".into(),
                sni: Some("www.microsoft.com".into()),
            }
        );
        assert_eq!(
            node.transport,
            TransportOptions::Xhttp {
                path: "/xh?ed=2048".into(),
                host: Some("cdn.example.com".into()),
                mode: XhttpMode::PacketUp,
            }
        );

        // splithttp alias, stream-one mode, default path.
        let split = "vless://uuid@example.com:443?security=tls&type=splithttp&mode=stream-one#Split";
        let node = parse_uri(split).expect("splithttp parsed");
        assert_eq!(
            node.transport,
            TransportOptions::Xhttp {
                path: "/".into(),
                host: None,
                mode: XhttpMode::StreamOne,
            }
        );

        // XHTTP stream-up, auto fallback for unknown mode.
        let stream_up = "vless://uuid@example.com:443?type=xhttp&mode=stream-up&path=%2Fup#Up";
        assert_eq!(
            parse_uri(stream_up).unwrap().transport,
            TransportOptions::Xhttp {
                path: "/up".into(),
                host: None,
                mode: XhttpMode::StreamUp,
            }
        );
        let auto = "vless://uuid@example.com:443?type=xhttp&path=%2Fa#Auto";
        assert_eq!(
            parse_uri(auto).unwrap().transport,
            TransportOptions::Xhttp {
                path: "/a".into(),
                host: None,
                mode: XhttpMode::Auto,
            }
        );

        // HTTPUpgrade.
        let upgrade = "vless://uuid@example.com:443?security=tls&type=httpupgrade&path=%2Fup&host=up.example.com#Upgrade";
        let node = parse_uri(upgrade).expect("httpupgrade parsed");
        assert_eq!(
            node.transport,
            TransportOptions::HttpUpgrade {
                path: "/up".into(),
                host: Some("up.example.com".into()),
            }
        );
        assert_eq!(node.fingerprint, None);

        // gRPC with multi mode and authority.
        let grpc = "vless://uuid@example.com:443?security=tls&type=grpc&serviceName=my-svc&mode=multi&authority=auth.example.com&fp=firefox#GRPC";
        let node = parse_uri(grpc).expect("grpc parsed");
        assert_eq!(
            node.transport,
            TransportOptions::Grpc {
                service_name: "my-svc".into(),
                authority: Some("auth.example.com".into()),
                multi_mode: true,
            }
        );
        assert_eq!(node.fingerprint.as_deref(), Some("firefox"));

        // gRPC service name from the `path` alias, single mode default.
        let grpc_path = "vless://uuid@example.com:443?type=grpc&path=%2Fsvc%2F#Path";
        let node = parse_uri(grpc_path).expect("grpc path parsed");
        assert_eq!(
            node.transport,
            TransportOptions::Grpc {
                service_name: "svc".into(),
                authority: None,
                multi_mode: false,
            }
        );

        // Unsupported transports are skipped instead of producing broken nodes.
        assert!(parse_uri("vless://uuid@example.com:443?type=kcp#KCP").is_none());
    }

    #[test]
    fn parses_trojan_transports_and_fingerprint() {
        let uri = "trojan://pass@trojan.example.com:443?type=grpc&serviceName=svc&fp=ios&sni=trojan.example.com#TrojanGRPC";
        let node = parse_uri(uri).expect("trojan grpc parsed");
        assert_eq!(node.fingerprint.as_deref(), Some("ios"));
        assert_eq!(
            node.transport,
            TransportOptions::Grpc {
                service_name: "svc".into(),
                authority: None,
                multi_mode: false,
            }
        );

        let ws = "trojan://pass@trojan.example.com:443?type=ws&path=%2Fws&host=ws.example.com#TrojanWS";
        let node = parse_uri(ws).expect("trojan ws parsed");
        assert_eq!(
            node.transport,
            TransportOptions::WebSocket {
                path: "/ws".into(),
                host: Some("ws.example.com".into()),
            }
        );
    }

    #[test]
    fn parses_hysteria2_variants() {
        let uri = "hy2://secret%21@hy.example.com:8443?sni=real.example.com&obfs=salamander&obfs-password=obfspw&mport=443,20000-30000&insecure=1#HY2";
        let node = parse_uri(uri).expect("hy2 parsed");
        assert_eq!(node.name, "HY2");
        assert_eq!(node.server, "hy.example.com");
        assert_eq!(node.port, 8443);
        assert_eq!(
            node.protocol,
            Protocol::Hysteria2 {
                password: "secret!".into(),
                obfs_password: Some("obfspw".into()),
                hopping_ports: Some("443,20000-30000".into()),
            }
        );
        assert_eq!(
            node.security,
            Security::Tls {
                sni: Some("real.example.com".into()),
                insecure: true,
            }
        );
        assert_eq!(node.transport, TransportOptions::Tcp);

        // hysteria2:// alias with default port and no obfs.
        let plain = "hysteria2://auth-token@hy.example.com?sni=hy.example.com#Plain";
        let node = parse_uri(plain).expect("hysteria2 parsed");
        assert_eq!(node.port, 443);
        assert_eq!(
            node.protocol,
            Protocol::Hysteria2 {
                password: "auth-token".into(),
                obfs_password: None,
                hopping_ports: None,
            }
        );
        assert_eq!(
            node.security,
            Security::Tls {
                sni: Some("hy.example.com".into()),
                insecure: false,
            }
        );

        // Salamander without a password and unknown obfuscation are invalid.
        assert!(parse_uri("hy2://pw@hy.example.com:443?obfs=salamander#Bad").is_none());
        assert!(parse_uri("hy2://pw@hy.example.com:443?obfs=unknown#Bad").is_none());
        // `obfs=none` means no obfuscation.
        let none = parse_uri("hy2://pw@hy.example.com:443?obfs=none#None").unwrap();
        assert!(matches!(
            none.protocol,
            Protocol::Hysteria2 {
                obfs_password: None,
                ..
            }
        ));
    }

    #[test]
    fn parses_vless_reality_and_rejects_missing_key() {
        let uri = "vless://uuid@203.0.113.5:443?security=reality&pbk=PUBKEY&sid=abcd&sni=www.example.com#Reality";
        let node = parse_uri(uri).expect("reality parsed");
        assert_eq!(
            node.security,
            Security::Reality {
                public_key: "PUBKEY".into(),
                short_id: "abcd".into(),
                sni: Some("www.example.com".into()),
            }
        );

        let missing_key = "vless://uuid@203.0.113.5:443?security=reality#Bad";
        assert!(parse_uri(missing_key).is_none());
    }

    #[test]
    fn parses_trojan_with_default_tls() {
        let uri = "trojan://secret%21pass@trojan.example.com:443?sni=sni.example.com#Trojan";
        let node = parse_uri(uri).expect("trojan parsed");
        assert_eq!(
            node.protocol,
            Protocol::Trojan {
                password: "secret!pass".into()
            }
        );
        assert_eq!(
            node.security,
            Security::Tls {
                sni: Some("sni.example.com".into()),
                insecure: false,
            }
        );
    }

    #[test]
    fn parses_shadowsocks_plain_and_legacy() {
        let plain = "ss://YWVzLTI1Ni1nY206cGFzc3dvcmQ=@ss.example.com:8388#SS1";
        let node = parse_uri(plain).expect("ss parsed");
        assert_eq!(
            node.protocol,
            Protocol::Shadowsocks {
                method: "aes-256-gcm".into(),
                password: "password".into(),
            }
        );
        assert_eq!(node.server, "ss.example.com");
        assert_eq!(node.port, 8388);
        assert_eq!(node.name, "SS1");

        let legacy_inner = B64.encode("2022-blake3-aes-128-gcm:key:with:colons@ss.example.com:443");
        let legacy = format!("ss://{legacy_inner}#Legacy");
        let node = parse_uri(&legacy).expect("legacy ss parsed");
        assert_eq!(
            node.protocol,
            Protocol::Shadowsocks {
                method: "2022-blake3-aes-128-gcm".into(),
                password: "key:with:colons".into(),
            }
        );
        assert_eq!(node.port, 443);
    }

    #[test]
    fn parses_vmess_json() {
        let json = r#"{"v":"2","ps":"Tokyo VMess","add":"vmess.example.com","port":"8443","id":"11111111-2222-3333-4444-555555555555","scy":"auto","net":"ws","path":"/vm","host":"cdn.example.com","tls":"tls","sni":"cdn.example.com"}"#;
        let uri = format!("vmess://{}", B64.encode(json));
        let node = parse_uri(&uri).expect("vmess parsed");
        assert_eq!(node.name, "Tokyo VMess");
        assert_eq!(node.server, "vmess.example.com");
        assert_eq!(node.port, 8443);
        assert_eq!(
            node.protocol,
            Protocol::Vmess {
                user_id: "11111111-2222-3333-4444-555555555555".into(),
                cipher: "any".into(),
            }
        );
        assert_eq!(
            node.transport,
            TransportOptions::WebSocket {
                path: "/vm".into(),
                host: Some("cdn.example.com".into()),
            }
        );
        assert_eq!(
            node.security,
            Security::Tls {
                sni: Some("cdn.example.com".into()),
                insecure: false,
            }
        );
    }

    #[test]
    fn parses_socks_and_http_with_credentials() {
        let socks = parse_uri("socks5://user:pass@127.0.0.1:1080#Local").unwrap();
        assert_eq!(
            socks.protocol,
            Protocol::Socks {
                username: Some("user".into()),
                password: Some("pass".into()),
            }
        );
        let http = parse_uri("http://proxy.example.com:3128").unwrap();
        assert_eq!(http.port, 3128);
        assert_eq!(
            http.protocol,
            Protocol::Http {
                username: None,
                password: None,
            }
        );
    }

    #[test]
    fn parses_base64_encoded_subscription_and_skips_unknown_lines() {
        let lines = [
            "vless://uuid@one.example.com:443?security=tls#One",
            "tuic://uuid:pass@two.example.com:443#Unsupported",
            "not a link",
            "trojan://pass@three.example.com:443#Three",
        ]
        .join("\n");
        let encoded = B64.encode(lines);
        let nodes = parse_subscription(&encoded).expect("subscription parsed");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].name, "One");
        assert_eq!(nodes[1].name, "Three");
        assert!(nodes.iter().all(|node| node.id == 0));
    }

    #[test]
    fn parses_plain_subscription_and_rejects_garbage() {
        let plain = "vless://uuid@one.example.com:443#One\n\n# comment\ntrojan://pass@two.example.com:443#Two\n";
        let nodes = parse_subscription(plain).expect("plain parsed");
        assert_eq!(nodes.len(), 2);

        assert!(parse_subscription("   ").is_err());
        assert!(parse_subscription("just some garbage without links").is_err());
        assert!(parse_subscription("tuic://uuid:pass@host:443#OnlyUnsupported").is_err());
    }

    #[test]
    fn parses_json_array_of_nodes() {
        let body = r#"[{"id":0,"name":"Direct-ish","protocol":{"type":"socks"},"server":"127.0.0.1","port":9050}]"#;
        let nodes = parse_subscription(body).expect("json parsed");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "Direct-ish");
        assert_eq!(nodes[0].id, 0);
    }

    #[test]
    fn percent_decoding_handles_utf8_and_invalid_escapes() {
        assert_eq!(percent_decode("Hello%20World"), "Hello World");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%D0%9C%D0%BE%D1%81%D0%BA%D0%B2%D0%B0"), "Москва");
    }

    #[test]
    fn parses_b2b_subscription_with_all_protocols() {
        // Mixed payload as produced by 3X-UI / Marzban / Remnawave panels.
        let lines = [
            "vless://uuid@one.example.com:443?security=reality&pbk=PK&sid=ab&sni=www.example.com&fp=chrome&type=xhttp&path=%2Fx&mode=auto#One",
            "vless://uuid@two.example.com:443?security=tls&type=httpupgrade&path=%2Fup#Two",
            "vless://uuid@three.example.com:443?security=tls&type=grpc&serviceName=svc#Three",
            "trojan://pass@four.example.com:443?type=ws&path=%2Fws#Four",
            "ss://YWVzLTI1Ni1nY206cGFzcw==@five.example.com:8388#Five",
            "hy2://secret@six.example.com:8443?sni=six.example.com&obfs=salamander&obfs-password=obfs#Six",
        ]
        .join("\n");
        let nodes = parse_subscription(&lines).expect("subscription parsed");
        assert_eq!(nodes.len(), 6);
        assert_eq!(nodes[0].name, "One");
        assert_eq!(nodes[0].fingerprint.as_deref(), Some("chrome"));
        assert_eq!(nodes[1].name, "Two");
        assert_eq!(nodes[2].name, "Three");
        assert_eq!(nodes[3].name, "Four");
        assert_eq!(nodes[4].name, "Five");
        assert_eq!(nodes[5].name, "Six");
        assert_eq!(nodes[5].protocol.display_name(), "Hysteria2");
    }
}
