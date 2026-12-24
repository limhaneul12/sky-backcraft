//! Loopback-only local trading MCP endpoint descriptor (`<data-root>/.mcp-endpoint.json`).
//!
//! A running `mcp-serve --trading-mcp` owner publishes `<data-root>/.mcp-endpoint.json`
//! with mode `0600`, holding two distinct per-process 64-hex bearer tokens (`read_token`
//! and `control_token`) bound to `http://127.0.0.1:<port>/mcp`. Local agents connect via
//! `backcraft mcp-stdio --role read|control` without editing `mcp.json` on restart.

use crate::cli_endpoint::{
    endpoint_url, loopback_url_port, open_descriptor, random_hex_token, remove_if_present,
    write_private_atomically,
};
use crate::contracts::LabError;
use backcraft_interface::local_auth::{LocalTradingRole, LocalTradingTokens, is_valid_hex_token};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// File name of the local trading MCP endpoint descriptor inside the data root.
pub const MCP_ENDPOINT_FILE_NAME: &str = ".mcp-endpoint.json";
/// Wire version of the local trading MCP endpoint descriptor.
pub const MCP_ENDPOINT_SCHEMA_VERSION: &str = "backcraft-mcp-endpoint-v1";
const MAX_ENDPOINT_FILE_BYTES: u64 = 4_096;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEndpointRecord {
    schema_version: String,
    url: String,
    read_token: String,
    control_token: String,
    pid: u32,
}

/// Server-owned `.mcp-endpoint.json` descriptor. Removed explicitly by [`Self::remove`]
/// on graceful shutdown and, as a best-effort safety net, when dropped.
pub struct PublishedMcpEndpoint {
    path: PathBuf,
    removed: bool,
}

impl PublishedMcpEndpoint {
    /// Generate two distinct 64-hex tokens, construct [`LocalTradingTokens`], and
    /// atomically publish `<data_root>/.mcp-endpoint.json` with mode `0600`.
    ///
    /// # Errors
    /// Returns `INVALID_CONFIG` when `port == 0`, randomness fails, or the file cannot
    /// be created/renamed inside `data_root`.
    pub fn publish(data_root: &Path, port: u16) -> Result<(Self, LocalTradingTokens), LabError> {
        if port == 0 {
            return Err(LabError::InvalidConfig(
                "local trading MCP endpoint requires a bound listener port".into(),
            ));
        }
        let read_token = random_hex_token()?;
        let mut control_token = random_hex_token()?;
        if read_token == control_token {
            control_token = random_hex_token()?;
        }
        let tokens = LocalTradingTokens::new(read_token.clone(), control_token.clone())
            .map_err(LabError::InvalidConfig)?;
        let record = McpEndpointRecord {
            schema_version: MCP_ENDPOINT_SCHEMA_VERSION.to_owned(),
            url: endpoint_url(port),
            read_token,
            control_token,
            pid: std::process::id(),
        };
        let bytes = serde_json::to_vec(&record)?;
        let path = data_root.join(MCP_ENDPOINT_FILE_NAME);
        write_private_atomically(&path, MCP_ENDPOINT_FILE_NAME, &bytes)?;
        Ok((
            Self {
                path,
                removed: false,
            },
            tokens,
        ))
    }

    /// Remove `.mcp-endpoint.json` at graceful shutdown.
    ///
    /// # Errors
    /// Returns `INVALID_CONFIG` when an existing descriptor cannot be removed.
    pub fn remove(mut self) -> Result<(), LabError> {
        self.removed = true;
        remove_if_present(&self.path)
    }
}

impl fmt::Debug for PublishedMcpEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PublishedMcpEndpoint")
            .field("path", &self.path)
            .field("removed", &self.removed)
            .finish()
    }
}

impl Drop for PublishedMcpEndpoint {
    fn drop(&mut self) {
        if !self.removed {
            let _best_effort = remove_if_present(&self.path);
        }
    }
}

/// Client view of a validated `<data-root>/.mcp-endpoint.json` descriptor.
pub struct McpEndpoint {
    data_root: PathBuf,
    url: String,
    port: u16,
    read_token: String,
    control_token: String,
}

impl McpEndpoint {
    /// Read and validate `<data_root>/.mcp-endpoint.json` without touching storage.
    ///
    /// Enforces non-symlink regular file, `dev`/`ino` match after `O_NOFOLLOW`,
    /// permissions `0600` or stricter, max 4 KiB, loopback URL `http://127.0.0.1:<port>/mcp`,
    /// and two distinct 64-char lowercase hex tokens.
    ///
    /// # Errors
    /// Returns `NETWORK_UNAVAILABLE` when no descriptor exists, and `INVALID_CONFIG`
    /// when the descriptor is unsafe or malformed.
    pub fn load(data_root: &Path) -> Result<Self, LabError> {
        let path = data_root.join(MCP_ENDPOINT_FILE_NAME);
        let link = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(no_trading_server(
                    data_root,
                    &format!("{MCP_ENDPOINT_FILE_NAME} does not exist"),
                ));
            }
            Err(error) => {
                return Err(invalid_endpoint(&format!("inspect descriptor: {error}")));
            }
        };
        if link.file_type().is_symlink() {
            return Err(invalid_endpoint("descriptor must not be a symlink"));
        }
        if !link.is_file() {
            return Err(invalid_endpoint("descriptor must be a regular file"));
        }
        let file = open_descriptor(&path)
            .map_err(|error| invalid_endpoint(&format!("open descriptor: {error}")))?;
        let opened = file
            .metadata()
            .map_err(|error| invalid_endpoint(&format!("inspect opened descriptor: {error}")))?;
        if !opened.is_file() || opened.dev() != link.dev() || opened.ino() != link.ino() {
            return Err(invalid_endpoint("descriptor changed while it was opened"));
        }
        if opened.mode() & 0o177 != 0 {
            return Err(invalid_endpoint(
                "descriptor permissions must be 0600 or stricter",
            ));
        }
        if opened.len() > MAX_ENDPOINT_FILE_BYTES {
            return Err(invalid_endpoint("descriptor exceeds 4 KiB"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_ENDPOINT_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| invalid_endpoint(&format!("read descriptor: {error}")))?;
        if bytes.len() as u64 > MAX_ENDPOINT_FILE_BYTES {
            return Err(invalid_endpoint("descriptor exceeds 4 KiB"));
        }
        let record: McpEndpointRecord = serde_json::from_slice(&bytes)
            .map_err(|_| invalid_endpoint("descriptor is not a valid endpoint record"))?;
        if record.schema_version != MCP_ENDPOINT_SCHEMA_VERSION {
            return Err(invalid_endpoint("unsupported descriptor schema_version"));
        }
        let Some(port) = loopback_url_port(&record.url) else {
            return Err(invalid_endpoint(
                "descriptor url must be http://127.0.0.1:<port>/mcp",
            ));
        };
        if !is_valid_hex_token(&record.read_token) || !is_valid_hex_token(&record.control_token) {
            return Err(invalid_endpoint(
                "descriptor tokens must be 64 lowercase hexadecimal characters",
            ));
        }
        if record.read_token == record.control_token {
            return Err(invalid_endpoint(
                "read_token and control_token must be distinct",
            ));
        }
        Ok(Self {
            data_root: data_root.to_path_buf(),
            url: record.url,
            port,
            read_token: record.read_token,
            control_token: record.control_token,
        })
    }

    /// Validated loopback MCP URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Data root whose owner published this endpoint.
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// Loopback TCP port of the validated URL.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Bearer token for the requested local trading role.
    #[must_use]
    pub fn token_for_role(&self, role: LocalTradingRole) -> &str {
        match role {
            LocalTradingRole::Read => &self.read_token,
            LocalTradingRole::Control => &self.control_token,
        }
    }
}

impl fmt::Debug for McpEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpEndpoint")
            .field("data_root", &self.data_root)
            .field("url", &self.url)
            .field("port", &self.port)
            .field("read_token", &"<redacted>")
            .field("control_token", &"<redacted>")
            .finish()
    }
}

fn no_trading_server(data_root: &Path, reason: &str) -> LabError {
    let root = data_root.display();
    LabError::NetworkUnavailable(format!(
        "no running backcraft trading MCP server owns data root {root} ({reason}); enable local trading MCP in the Sky Backcraft desktop app (or run `backcraft mcp-serve --trading-mcp --data-root <separate dir>`)"
    ))
}

fn invalid_endpoint(reason: &str) -> LabError {
    LabError::InvalidConfig(format!("refusing {MCP_ENDPOINT_FILE_NAME}: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue, header};
    use std::os::unix::fs::PermissionsExt as _;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Result<Self, std::io::Error> {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "backcraft-mcp-endpoint-{label}-{}-{nonce}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn publish_load_authenticate_and_cleanup_enforces_0600_and_distinct_tokens()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("roundtrip")?;
        let (published, tokens) = PublishedMcpEndpoint::publish(&dir.0, 8130)?;
        let path = dir.0.join(MCP_ENDPOINT_FILE_NAME);
        let mode = std::fs::symlink_metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let loaded = McpEndpoint::load(&dir.0)?;
        assert_eq!(loaded.url(), "http://127.0.0.1:8130/mcp");
        assert_eq!(loaded.port(), 8130);
        assert_ne!(
            loaded.token_for_role(LocalTradingRole::Read),
            loaded.token_for_role(LocalTradingRole::Control)
        );
        let debug_text = format!("{loaded:?}");
        assert!(!debug_text.contains(loaded.token_for_role(LocalTradingRole::Read)));
        assert!(!debug_text.contains(loaded.token_for_role(LocalTradingRole::Control)));

        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!(
                "Bearer {}",
                loaded.token_for_role(LocalTradingRole::Read)
            ))?,
        );
        assert_eq!(
            tokens.authenticate_headers(&headers),
            Some(LocalTradingRole::Read)
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!(
                "Bearer {}",
                loaded.token_for_role(LocalTradingRole::Control)
            ))?,
        );
        assert_eq!(
            tokens.authenticate_headers(&headers),
            Some(LocalTradingRole::Control)
        );

        // Relaxing permissions beyond 0600 must fail closed.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
        assert!(McpEndpoint::load(&dir.0).is_err());

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        published.remove()?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn load_rejects_symlinks_non_loopback_urls_and_duplicate_tokens()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("reject")?;
        let target = dir.0.join("real.json");
        std::fs::write(&target, b"{}")?;
        let link = dir.0.join(MCP_ENDPOINT_FILE_NAME);
        std::os::unix::fs::symlink(&target, &link)?;
        assert!(McpEndpoint::load(&dir.0).is_err());
        std::fs::remove_file(&link)?;

        let duplicate = serde_json::json!({
            "schema_version": MCP_ENDPOINT_SCHEMA_VERSION,
            "url": "http://127.0.0.1:8130/mcp",
            "read_token": "a".repeat(64),
            "control_token": "a".repeat(64),
            "pid": 1
        });
        write_private_atomically(
            &link,
            MCP_ENDPOINT_FILE_NAME,
            duplicate.to_string().as_bytes(),
        )?;
        assert!(McpEndpoint::load(&dir.0).is_err());

        let remote_url = serde_json::json!({
            "schema_version": MCP_ENDPOINT_SCHEMA_VERSION,
            "url": "https://skybackcraft.store/mcp",
            "read_token": "a".repeat(64),
            "control_token": "b".repeat(64),
            "pid": 1
        });
        write_private_atomically(
            &link,
            MCP_ENDPOINT_FILE_NAME,
            remote_url.to_string().as_bytes(),
        )?;
        assert!(McpEndpoint::load(&dir.0).is_err());
        Ok(())
    }
}
