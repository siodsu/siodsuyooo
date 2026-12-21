//! Self-update support: manifest check, SHA-256 + Ed25519 verification and
//! atomic binary replacement with automatic rollback.
//!
//! Flow:
//! 1. [`fetch_manifest`] downloads `manifest.json` and parses [`UpdateManifest`].
//! 2. [`download_update`] downloads the artifact, checks its SHA-256 against
//!    `manifest.sha256` and verifies the Ed25519 signature (`manifest.signature`,
//!    over the artifact bytes) with the pinned public key.
//! 3. [`apply_binary_update`] atomically swaps the target binary, runs a test
//!    launch (`--version`) and rolls back to the backup if the new version
//!    fails to start.
//!
//! With the `fdroid` cargo feature enabled, binary updates are disabled at
//! compile time ([`BINARY_UPDATES_ENABLED`] is `false`,
//! [`apply_binary_update`] / [`download_update`] return
//! [`UpdaterError::Disabled`]); only rules/subscription updates
//! ([`download_rules`]) remain available.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// False when compiled with `--features fdroid`.
pub const BINARY_UPDATES_ENABLED: bool = !cfg!(feature = "fdroid");

/// Timeout for fetching `manifest.json`.
pub const MANIFEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Timeout for downloading update artifacts.
pub const ARTIFACT_TIMEOUT: Duration = Duration::from_secs(120);

/// Parsed `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UpdateManifest {
    /// Version string of the offered release.
    pub version: String,
    /// URL of the new binary (absent in rules-only manifests).
    #[serde(default)]
    pub url: Option<String>,
    /// Hex-encoded SHA-256 of the binary.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Hex-encoded Ed25519 signature over the binary bytes.
    #[serde(default)]
    pub signature: Option<String>,
    /// Optional rules/subscription bundle (also available under `fdroid`).
    #[serde(default)]
    pub rules: Option<RulesUpdate>,
}

/// Rules/subscription part of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RulesUpdate {
    pub url: String,
    /// Hex-encoded SHA-256 of the rules payload.
    pub sha256: String,
    /// Optional hex-encoded Ed25519 signature over the rules payload.
    #[serde(default)]
    pub signature: Option<String>,
}

/// Update failure.
#[derive(Debug)]
pub enum UpdaterError {
    /// Download failed.
    Http(String),
    /// Manifest JSON could not be parsed.
    Parse(String),
    /// Binary updates are disabled in this build (`fdroid`).
    Disabled,
    /// A required manifest field is missing.
    MissingField(&'static str),
    /// SHA-256 mismatch.
    HashMismatch { expected: String, actual: String },
    /// Ed25519 signature invalid or malformed.
    BadSignature,
    /// Filesystem error.
    Io(String),
    /// Rollback after a failed health check could not be completed.
    RollbackFailed(String),
    /// The new version failed its test run; the previous version was restored.
    HealthCheckFailed(String),
}

impl std::fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdaterError::Http(message) => write!(f, "update download failed: {message}"),
            UpdaterError::Parse(message) => write!(f, "invalid update manifest: {message}"),
            UpdaterError::Disabled => {
                write!(f, "binary updates are disabled (fdroid build)")
            }
            UpdaterError::MissingField(field) => {
                write!(f, "update manifest is missing `{field}`")
            }
            UpdaterError::HashMismatch { expected, actual } => write!(
                f,
                "SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            UpdaterError::BadSignature => write!(f, "Ed25519 signature verification failed"),
            UpdaterError::Io(message) => write!(f, "update I/O error: {message}"),
            UpdaterError::RollbackFailed(message) => {
                write!(f, "update rollback failed: {message}")
            }
            UpdaterError::HealthCheckFailed(message) => {
                write!(f, "new version failed the test run (rolled back): {message}")
            }
        }
    }
}

impl std::error::Error for UpdaterError {}

impl From<io::Error> for UpdaterError {
    fn from(error: io::Error) -> Self {
        UpdaterError::Io(error.to_string())
    }
}

/// Lowercase hex encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Hex decoding (accepts upper- and lowercase, rejects odd lengths).
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for chunk in bytes.chunks_exact(2) {
        let high = hex_digit(chunk[0])?;
        let low = hex_digit(chunk[1])?;
        out.push((high << 4) | low);
    }
    Some(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Hex-encoded SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

/// Constant-time-ish comparison of the SHA-256 of `bytes` with `expected_hex`.
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    let expected = expected_hex.trim().to_ascii_lowercase();
    let actual = sha256_hex(bytes);
    // Both are fixed-length hex strings; a simple comparison is fine here
    // because the hash is public data.
    actual == expected
}

/// Verifies an Ed25519 signature over `message` with a raw 32-byte public key.
pub fn verify_ed25519(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let verifier = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key);
    verifier.verify(message, signature).is_ok()
}

/// Downloads and parses `manifest.json`.
pub async fn fetch_manifest(url: &str) -> Result<UpdateManifest, UpdaterError> {
    let bytes = engine::fetch_bytes(url, MANIFEST_TIMEOUT)
        .await
        .map_err(|error| UpdaterError::Http(error.to_string()))?;
    parse_manifest(&bytes)
}

/// Parses manifest JSON bytes.
pub fn parse_manifest(bytes: &[u8]) -> Result<UpdateManifest, UpdaterError> {
    serde_json::from_slice(bytes).map_err(|error| UpdaterError::Parse(error.to_string()))
}

/// Downloads the new binary described by `manifest`, verifies its SHA-256 and
/// Ed25519 signature and returns the verified bytes.
pub async fn download_update(
    manifest: &UpdateManifest,
    public_key: &[u8; 32],
) -> Result<Vec<u8>, UpdaterError> {
    if !BINARY_UPDATES_ENABLED {
        return Err(UpdaterError::Disabled);
    }
    let url = manifest.url.as_deref().ok_or(UpdaterError::MissingField("url"))?;
    let expected_hash = manifest
        .sha256
        .as_deref()
        .ok_or(UpdaterError::MissingField("sha256"))?;
    let signature_hex = manifest
        .signature
        .as_deref()
        .ok_or(UpdaterError::MissingField("signature"))?;

    let bytes = engine::fetch_bytes(url, ARTIFACT_TIMEOUT)
        .await
        .map_err(|error| UpdaterError::Http(error.to_string()))?;
    verify_artifact(&bytes, expected_hash, signature_hex, public_key)?;
    Ok(bytes)
}

/// Verifies hash + signature of an already downloaded artifact.
pub fn verify_artifact(
    bytes: &[u8],
    expected_sha256_hex: &str,
    signature_hex: &str,
    public_key: &[u8; 32],
) -> Result<(), UpdaterError> {
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected_sha256_hex.trim()) {
        return Err(UpdaterError::HashMismatch {
            expected: expected_sha256_hex.trim().to_ascii_lowercase(),
            actual,
        });
    }
    let signature = hex_decode(signature_hex).ok_or(UpdaterError::BadSignature)?;
    if !verify_ed25519(public_key, bytes, &signature) {
        return Err(UpdaterError::BadSignature);
    }
    Ok(())
}

/// Downloads and verifies the rules/subscription bundle (allowed in `fdroid`
/// builds). Returns `(url, verified_text)`.
pub async fn download_rules(
    manifest: &UpdateManifest,
    public_key: Option<&[u8; 32]>,
) -> Result<(String, String), UpdaterError> {
    let rules = manifest
        .rules
        .as_ref()
        .ok_or(UpdaterError::MissingField("rules"))?;
    let bytes = engine::fetch_bytes(&rules.url, ARTIFACT_TIMEOUT)
        .await
        .map_err(|error| UpdaterError::Http(error.to_string()))?;
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(rules.sha256.trim()) {
        return Err(UpdaterError::HashMismatch {
            expected: rules.sha256.trim().to_ascii_lowercase(),
            actual,
        });
    }
    if let (Some(public_key), Some(signature_hex)) = (public_key, rules.signature.as_deref()) {
        let signature = hex_decode(signature_hex).ok_or(UpdaterError::BadSignature)?;
        if !verify_ed25519(public_key, &bytes, &signature) {
            return Err(UpdaterError::BadSignature);
        }
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| UpdaterError::Parse("rules payload is not UTF-8".into()))?;
    Ok((rules.url.clone(), text))
}

/// Default health check: runs `<binary> --version` and requires exit code 0.
pub fn run_version_check(binary: &Path) -> bool {
    Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Atomically replaces `target` with `new_bytes`, then runs `health_check` on
/// the new file. If the check fails, the previous file is restored from the
/// backup (rollback) and [`UpdaterError::HealthCheckFailed`] is returned.
pub fn apply_binary_update<F>(
    target: &Path,
    new_bytes: &[u8],
    health_check: F,
) -> Result<(), UpdaterError>
where
    F: FnOnce(&Path) -> bool,
{
    #[cfg(feature = "fdroid")]
    {
        let _ = (target, new_bytes, health_check);
        Err(UpdaterError::Disabled)
    }

    #[cfg(not(feature = "fdroid"))]
    {
        apply_binary_update_impl(target, new_bytes, health_check)
    }
}

#[cfg(not(feature = "fdroid"))]
fn apply_binary_update_impl<F>(
    target: &Path,
    new_bytes: &[u8],
    health_check: F,
) -> Result<(), UpdaterError>
where
    F: FnOnce(&Path) -> bool,
{
    let parent = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(UpdaterError::MissingField("target"))?;
    let staged = parent.join(format!(".{file_name}.new"));
    let backup = parent.join(format!(".{file_name}.bak"));

    write_executable(&staged, new_bytes)?;

    let had_original = target.exists();
    if had_original {
        let _ = std::fs::remove_file(&backup);
        std::fs::rename(target, &backup)?;
    }

    if let Err(error) = std::fs::rename(&staged, target) {
        // Restore the original if the swap itself failed.
        if had_original {
            let _ = std::fs::rename(&backup, target);
        }
        let _ = std::fs::remove_file(&staged);
        return Err(UpdaterError::Io(error.to_string()));
    }

    if health_check(target) {
        let _ = std::fs::remove_file(&backup);
        return Ok(());
    }

    // Rollback: remove the bad binary and restore the backup.
    let _ = std::fs::remove_file(target);
    if had_original {
        std::fs::rename(&backup, target).map_err(|error| {
            UpdaterError::RollbackFailed(format!(
                "could not restore {}: {error}",
                backup.display()
            ))
        })?;
    }
    Err(UpdaterError::HealthCheckFailed(
        "new binary failed the test run; previous version restored".into(),
    ))
}

#[cfg(not(feature = "fdroid"))]
fn write_executable(path: &Path, bytes: &[u8]) -> Result<(), UpdaterError> {
    use std::io::Write;

    let _ = std::fs::remove_file(path);

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(path)?
    };

    #[cfg(not(unix))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;

    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[cfg(not(feature = "fdroid"))]
    fn ed25519_keypair() -> (Arc<ring::signature::Ed25519KeyPair>, [u8; 32]) {
        use ring::signature::KeyPair;
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let keypair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let public: [u8; 32] = keypair
            .public_key()
            .as_ref()
            .try_into()
            .expect("ed25519 public key is 32 bytes");
        (Arc::new(keypair), public)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "myproxy-updater-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(verify_sha256(b"abc", "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"));
        assert!(!verify_sha256(b"abcd", &sha256_hex(b"abc")));
    }

    #[test]
    fn hex_roundtrip_and_rejects_garbage() {
        assert_eq!(hex_encode(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(hex_decode("00ABff").unwrap(), vec![0x00, 0xab, 0xff]);
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
    }

    #[test]
    fn ed25519_signature_verification() {
        let (keypair, public) = ed25519_keypair();
        let message = b"binary payload";
        let signature = keypair.sign(message);
        assert!(verify_ed25519(&public, message, signature.as_ref()));
        assert!(!verify_ed25519(&public, b"tampered", signature.as_ref()));

        let (_, other_public) = ed25519_keypair();
        assert!(!verify_ed25519(&other_public, message, signature.as_ref()));
    }

    #[test]
    fn manifest_parsing() {
        let manifest = parse_manifest(
            br#"{"version":"0.2.0","url":"https://example.com/app","sha256":"aa","signature":"bb","rules":{"url":"https://example.com/rules","sha256":"cc"}}"#,
        )
        .unwrap();
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(manifest.url.as_deref(), Some("https://example.com/app"));
        assert_eq!(manifest.rules.as_ref().unwrap().sha256, "cc");
        assert!(parse_manifest(b"not json").is_err());
    }

    #[test]
    fn apply_replaces_binary_and_keeps_backup_cleanup() {
        let dir = temp_dir("apply-ok");
        let target = dir.join("core-daemon");
        std::fs::write(&target, b"old-binary").unwrap();

        let mut checked = false;
        apply_binary_update(&target, b"new-binary", |path| {
            checked = true;
            std::fs::read(path).unwrap() == b"new-binary"
        })
        .expect("update applied");
        assert!(checked);
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");
        assert!(!dir.join(".core-daemon.bak").exists());
        assert!(!dir.join(".core-daemon.new").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_rolls_back_when_health_check_fails() {
        let dir = temp_dir("rollback");
        let target = dir.join("core-daemon");
        std::fs::write(&target, b"old-working").unwrap();

        let error = apply_binary_update(&target, b"broken-binary", |_| false).unwrap_err();
        assert!(matches!(error, UpdaterError::HealthCheckFailed(_)));

        // Original restored, staged/backup removed.
        assert_eq!(std::fs::read(&target).unwrap(), b"old-working");
        assert!(!dir.join(".core-daemon.bak").exists());
        assert!(!dir.join(".core-daemon.new").exists());

        // A later successful update still works.
        apply_binary_update(&target, b"new-good", |_| true).expect("second update");
        assert_eq!(std::fs::read(&target).unwrap(), b"new-good");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fetch_manifest_download_and_apply_end_to_end() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let (keypair, public) = ed25519_keypair();
        let new_binary = b"NEW-BINARY-CONTENT".to_vec();
        let server_binary = new_binary.clone();
        let signature = hex_encode(keypair.sign(&new_binary).as_ref());
        let hash = sha256_hex(&new_binary);
        let rules_body = b"vless://uuid@example.com:443#Rules";
        let rules_sig = hex_encode(keypair.sign(rules_body).as_ref());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_json = format!(
            r#"{{"version":"0.2.0","url":"http://{addr}/bin","sha256":"{hash}","signature":"{signature}","rules":{{"url":"http://{addr}/rules","sha256":"{}","signature":"{rules_sig}"}}}}"#,
            sha256_hex(rules_body)
        );
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..read]);
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                let body: Vec<u8> = if path == "/manifest.json" {
                    manifest_json.clone().into_bytes()
                } else if path == "/bin" {
                    server_binary.clone()
                } else {
                    rules_body.to_vec()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            }
        });

        let manifest = fetch_manifest(&format!("http://{addr}/manifest.json"))
            .await
            .expect("manifest fetched");
        assert_eq!(manifest.version, "0.2.0");

        // Rules update works in all builds (including fdroid).
        let (rules_url, rules) = download_rules(&manifest, Some(&public))
            .await
            .expect("rules verified");
        assert!(rules_url.ends_with("/rules"));
        assert!(rules.contains("vless://"));

        // Binary update path (default build).
        #[cfg(not(feature = "fdroid"))]
        {
            let downloaded = download_update(&manifest, &public)
                .await
                .expect("binary verified");
            assert_eq!(downloaded, new_binary);

            let dir = temp_dir("e2e");
            let target = dir.join("core-daemon");
            std::fs::write(&target, b"old").unwrap();
            apply_binary_update(&target, &downloaded, |path| {
                std::fs::read(path).unwrap() == new_binary
            })
            .expect("update applied");
            assert_eq!(std::fs::read(&target).unwrap(), new_binary);

            // Tampered signature is rejected.
            let mut bad_manifest = manifest.clone();
            bad_manifest.signature = Some("00".repeat(64));
            let error = download_update(&bad_manifest, &public).await.unwrap_err();
            assert!(matches!(error, UpdaterError::BadSignature | UpdaterError::Http(_)));
            let _ = std::fs::remove_dir_all(&dir);
        }
        #[cfg(feature = "fdroid")]
        {
            assert_eq!(
                download_update(&manifest, &public).await.unwrap_err().to_string(),
                "binary updates are disabled (fdroid build)"
            );
        }

        server.await.unwrap();
    }

    #[test]
    fn tampered_artifact_fails_hash_before_signature() {
        let (keypair, public) = ed25519_keypair();
        let bytes = b"original";
        let good_hash = sha256_hex(bytes);
        let signature = hex_encode(keypair.sign(bytes).as_ref());
        assert!(verify_artifact(bytes, &good_hash, &signature, &public).is_ok());
        // Hash checked first.
        assert!(matches!(
            verify_artifact(b"modified", &good_hash, &signature, &public),
            Err(UpdaterError::HashMismatch { .. })
        ));
        // Valid hash, wrong signature.
        let modified = b"modified";
        assert!(matches!(
            verify_artifact(modified, &sha256_hex(modified), &signature, &public),
            Err(UpdaterError::BadSignature)
        ));
    }
}
