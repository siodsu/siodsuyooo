//! Persistence of [`PersistedState`] in the daemon data directory.
//!
//! The state file contains proxy credentials, so it is written atomically
//! (temp file + rename) and with mode `0600` on Unix.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{EngineError, EngineResult};
use crate::model::PersistedState;

const STATE_FILE_NAME: &str = "state.json";

/// Path of the state file inside `data_dir`.
pub fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_FILE_NAME)
}

/// Loads the state, returning [`PersistedState::default`] when no file exists.
pub fn load(data_dir: &Path) -> EngineResult<PersistedState> {
    let path = state_path(data_dir);
    match fs::read(&path) {
        Ok(bytes) => {
            let mut state: PersistedState = serde_json::from_slice(&bytes).map_err(|error| {
                EngineError::store(format!("cannot parse {}: {error}", path.display()))
            })?;
            state.normalize();
            Ok(state)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(PersistedState::default())
        }
        Err(error) => Err(EngineError::store(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

/// Atomically saves the state.
pub fn save(data_dir: &Path, state: &PersistedState) -> EngineResult<()> {
    fs::create_dir_all(data_dir).map_err(|error| {
        EngineError::store(format!(
            "cannot create data directory {}: {error}",
            data_dir.display()
        ))
    })?;

    let path = state_path(data_dir);
    let temp_path = data_dir.join(format!("{STATE_FILE_NAME}.tmp"));
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|error| EngineError::store(format!("cannot serialise state: {error}")))?;

    write_private(&temp_path, &bytes)?;
    fs::rename(&temp_path, &path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        EngineError::store(format!("cannot replace {}: {error}", path.display()))
    })
}

fn write_private(path: &Path, bytes: &[u8]) -> EngineResult<()> {
    let write_error = |error: std::io::Error| {
        EngineError::store(format!("cannot write {}: {error}", path.display()))
    };

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(write_error)?
    };

    #[cfg(not(unix))]
    let mut file = fs::File::create(path).map_err(write_error)?;

    file.write_all(bytes).map_err(write_error)?;
    file.sync_all().map_err(write_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Node, Protocol, Security, TransportOptions};

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "myproxy-engine-store-{}-{tag}",
            std::process::id()
        ))
    }

    #[test]
    fn missing_state_loads_as_default() {
        let dir = temp_dir("missing");
        let state = load(&dir).unwrap();
        assert_eq!(state, PersistedState::default());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        let _ = fs::remove_dir_all(&dir);

        let mut state = PersistedState::default();
        state.apply_subscription(
            "https://example.com/sub",
            vec![Node {
                id: 0,
                name: "Node A".into(),
                protocol: Protocol::Vless {
                    user_id: "uuid".into(),
                    vision: true,
                },
                server: "example.com".into(),
                port: 443,
                security: Security::Tls {
                    sni: Some("sni.example.com".into()),
                    insecure: false,
                },
                transport: TransportOptions::Tcp,
                fingerprint: None,
                source: None,
            }],
        );
        state.select_node(1);
        save(&dir, &state).unwrap();

        let loaded = load(&dir).unwrap();
        assert_eq!(loaded, state);
        assert!(!dir.join("state.json.tmp").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_state_file_is_reported() {
        let dir = temp_dir("corrupt");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("state.json"), b"{not json").unwrap();

        let error = load(&dir).unwrap_err();
        assert!(matches!(error, EngineError::Store(_)));
        let _ = fs::remove_dir_all(&dir);
    }
}
