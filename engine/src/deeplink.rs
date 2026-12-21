//! Deep Link parsing.
//!
//! Supported links use the application URI scheme from `branding.toml`
//! (`URI_SCHEME`, e.g. `myproxy`):
//!
//! ```text
//! myproxy://import?url=https%3A%2F%2Fpanel.example.com%2Fsub%3Ftoken%3Dabc
//! myproxy://connect?url=https%3A%2F%2Fpanel.example.com%2Fsub%3Ftoken%3Dabc
//! ```
//!
//! * `import` — import/refresh the subscription located at `url`.
//! * `connect` — refresh the subscription and bring the tunnel up.
//!
//! The `url` parameter is normally percent-encoded (it may contain its own
//! query string); a raw URL is also accepted as long as it does not contain
//! an `&` parameter separator. Scheme and action are matched
//! case-insensitively.

use crate::error::{EngineError, EngineResult};

/// Parsed application deep link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLink {
    /// `<scheme>://import?url=...` — import/refresh a subscription.
    Import { url: String },
    /// `<scheme>://connect?url=...` — refresh the subscription and connect.
    Connect { url: String },
}

impl DeepLink {
    /// Target URL carried by the `url` parameter.
    pub fn url(&self) -> &str {
        match self {
            DeepLink::Import { url } | DeepLink::Connect { url } => url,
        }
    }

    /// Canonical action name (`import` or `connect`).
    pub fn action(&self) -> &'static str {
        match self {
            DeepLink::Import { .. } => "import",
            DeepLink::Connect { .. } => "connect",
        }
    }
}

/// Parses a deep link using the application URI scheme from `branding.toml`.
pub fn parse_deep_link(input: &str) -> EngineResult<DeepLink> {
    parse_deep_link_with_scheme(input, crate::branding::URI_SCHEME)
}

/// Parses a deep link with an explicit scheme (without `://`).
pub fn parse_deep_link_with_scheme(input: &str, scheme: &str) -> EngineResult<DeepLink> {
    let input = input.trim();
    let (found_scheme, rest) = input
        .split_once("://")
        .ok_or_else(|| EngineError::parse("deep link must start with `<scheme>://`"))?;
    let expected = scheme
        .trim()
        .trim_end_matches(':')
        .trim_end_matches('/')
        .trim_end_matches(':');
    if expected.is_empty() {
        return Err(EngineError::parse("deep link scheme must not be empty"));
    }
    if !found_scheme.eq_ignore_ascii_case(expected) {
        return Err(EngineError::parse(format!(
            "unexpected deep link scheme `{found_scheme}` (expected `{expected}`)"
        )));
    }

    // Fragments are not part of the deep link payload.
    let rest = rest.split('#').next().unwrap_or(rest);
    let (action_part, query) = rest
        .split_once('?')
        .ok_or_else(|| EngineError::parse("deep link is missing the `url` parameter"))?;
    let action = action_part.trim().trim_matches('/').to_ascii_lowercase();
    let url = deep_link_url_param(query)
        .ok_or_else(|| EngineError::parse("deep link is missing the `url` parameter"))?;
    let url = url.trim().to_owned();
    if url.is_empty() {
        return Err(EngineError::parse("deep link `url` parameter is empty"));
    }

    match action.as_str() {
        "import" => Ok(DeepLink::Import { url }),
        "connect" => Ok(DeepLink::Connect { url }),
        other => Err(EngineError::parse(format!(
            "unsupported deep link action `{other}` (expected `import` or `connect`)"
        ))),
    }
}

fn deep_link_url_param(query: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let key = crate::subscription::percent_decode(key);
        if key.eq_ignore_ascii_case("url") {
            return Some(crate::subscription::percent_decode(value));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::branding::URI_SCHEME;

    #[test]
    fn parses_import_with_encoded_subscription_url() {
        let link = format!(
            "{URI_SCHEME}://import?url=https%3A%2F%2Fpanel.example.com%2Fapi%2Fv1%2Fsub%3Ftoken%3Dabc%26limit%3D10"
        );
        let parsed = parse_deep_link(&link).expect("import parsed");
        assert_eq!(parsed.action(), "import");
        assert_eq!(
            parsed.url(),
            "https://panel.example.com/api/v1/sub?token=abc&limit=10"
        );
        assert_eq!(
            parsed,
            DeepLink::Import {
                url: "https://panel.example.com/api/v1/sub?token=abc&limit=10".into()
            }
        );
    }

    #[test]
    fn parses_connect_with_raw_url() {
        let link = format!("{URI_SCHEME}://connect?url=https://panel.example.com/sub?token=abc");
        let parsed = parse_deep_link(&link).expect("connect parsed");
        assert_eq!(parsed.action(), "connect");
        assert_eq!(parsed.url(), "https://panel.example.com/sub?token=abc");
        assert_eq!(
            parsed,
            DeepLink::Connect {
                url: "https://panel.example.com/sub?token=abc".into()
            }
        );
    }

    #[test]
    fn parses_extra_query_params_and_trailing_slash() {
        let link = format!(
            "  {}://Import/?foo=1&url=https%3A%2F%2Fexample.com%2Fsub&bar=2#frag  ",
            URI_SCHEME.to_ascii_uppercase()
        );
        let parsed = parse_deep_link(&link).expect("link parsed");
        assert_eq!(
            parsed,
            DeepLink::Import {
                url: "https://example.com/sub".into()
            }
        );
    }

    #[test]
    fn exposes_url_and_action_helpers() {
        assert_eq!(DeepLink::Import { url: "a".into() }.url(), "a");
        assert_eq!(DeepLink::Connect { url: "b".into() }.url(), "b");
        assert_eq!(DeepLink::Import { url: "a".into() }.action(), "import");
        assert_eq!(DeepLink::Connect { url: "b".into() }.action(), "connect");
    }

    #[test]
    fn rejects_invalid_deep_links() {
        assert!(parse_deep_link("").is_err());
        assert!(parse_deep_link("myproxy").is_err());
        assert!(parse_deep_link("https://example.com/import?url=x").is_err());
        assert!(parse_deep_link(&format!("{URI_SCHEME}://delete?url=https%3A%2F%2Fexample.com")).is_err());
        assert!(parse_deep_link(&format!("{URI_SCHEME}://import")).is_err());
        assert!(parse_deep_link(&format!("{URI_SCHEME}://import?other=1")).is_err());
        assert!(parse_deep_link(&format!("{URI_SCHEME}://connect?url=")).is_err());
        assert!(parse_deep_link(&format!("{URI_SCHEME}://connect?url=%20%20")).is_err());
        assert!(parse_deep_link_with_scheme(&format!("{URI_SCHEME}://import?url=x"), "").is_err());
    }

    #[test]
    fn custom_scheme_is_supported() {
        let parsed = parse_deep_link_with_scheme("vpnclient://connect?url=vless%3A%2F%2Fuuid%40host%3A443", "vpnclient")
            .expect("custom scheme parsed");
        assert_eq!(
            parsed,
            DeepLink::Connect {
                url: "vless://uuid@host:443".into()
            }
        );
        // A scheme given with a trailing `://` is normalized.
        assert!(parse_deep_link_with_scheme("vpnclient://import?url=x", "vpnclient://").is_ok());
    }
}
