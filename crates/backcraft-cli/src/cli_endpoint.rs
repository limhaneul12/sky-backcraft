//! Loopback-only local CLI endpoint and its thin MCP client.
//!
//! A running `mcp-serve` owner publishes `<data-root>/.cli-endpoint.json` with mode
//! 0600. It names one `127.0.0.1` listener and a per-process bearer token. The
//! `call`, `tools` and `tool-schema` commands read that file and reach the server's
//! existing MCP handlers; they never open the data root's database or owner lock.

pub mod client;

use crate::contracts::LabError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

/// File name of the endpoint descriptor inside the data root.
pub const ENDPOINT_FILE_NAME: &str = ".cli-endpoint.json";
/// Wire version of the endpoint descriptor.
pub const ENDPOINT_SCHEMA_VERSION: &str = "spot-lab-cli-endpoint-v1";
const MAX_ENDPOINT_FILE_BYTES: u64 = 4_096;
const TOKEN_BYTES: usize = 32;
const LOOPBACK_URL_PREFIX: &str = "http://127.0.0.1:";
const MCP_PATH: &str = "/mcp";
// Open flags without a libc dependency, as in `upbit::auth`. Linux arm64 uses a
// different fcntl ABI for O_NOFOLLOW; O_NONBLOCK is shared by generic Linux ABIs.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW_FLAG: i32 = 1 << 15;
#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
const O_NOFOLLOW_FLAG: i32 = 0o400_000;
#[cfg(not(target_os = "linux"))]
const O_NOFOLLOW_FLAG: i32 = 0x100;
#[cfg(target_os = "linux")]
const O_NONBLOCK_FLAG: i32 = 0o4_000;
#[cfg(not(target_os = "linux"))]
const O_NONBLOCK_FLAG: i32 = 0x4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointRecord {
    schema_version: String,
    url: String,
    token: String,
    pid: u32,
}

/// Server-owned endpoint descriptor. The file is removed by [`Self::remove`] on
/// graceful shutdown and, as a best-effort safety net, when the value is dropped.
pub struct PublishedEndpoint {
    path: PathBuf,
    token: String,
    removed: bool,
}

impl PublishedEndpoint {
    /// Generate a fresh 64-hex token and atomically publish the descriptor for a
    /// listener on `127.0.0.1:port`. A stale descriptor from a crashed owner is replaced.
    ///
    /// # Errors
    /// Returns `INVALID_CONFIG` when the port is zero, randomness is unavailable, or
    /// the descriptor cannot be written and renamed inside the data root.
    pub fn publish(data_root: &Path, port: u16) -> Result<Self, LabError> {
        if port == 0 {
            return Err(LabError::InvalidConfig(
                "CLI endpoint requires a bound listener port".into(),
            ));
        }
        let token = random_hex_token()?;
        let record = EndpointRecord {
            schema_version: ENDPOINT_SCHEMA_VERSION.to_owned(),
            url: endpoint_url(port),
            token,
            pid: std::process::id(),
        };
        let bytes = serde_json::to_vec(&record)?;
        let path = data_root.join(ENDPOINT_FILE_NAME);
        write_private_atomically(&path, ENDPOINT_FILE_NAME, &bytes)?;
        Ok(Self {
            path,
            token: record.token,
            removed: false,
        })
    }

    /// Bearer token the listener gate must require.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Remove the descriptor at graceful shutdown.
    ///
    /// # Errors
    /// Returns `INVALID_CONFIG` when an existing descriptor cannot be removed.
    pub fn remove(mut self) -> Result<(), LabError> {
        self.removed = true;
        remove_if_present(&self.path)
    }
}

impl fmt::Debug for PublishedEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PublishedEndpoint")
            .field("path", &self.path)
            .field("token", &"<redacted>")
            .field("removed", &self.removed)
            .finish()
    }
}

impl Drop for PublishedEndpoint {
    fn drop(&mut self) {
        if !self.removed {
            let _best_effort = remove_if_present(&self.path);
        }
    }
}

/// Client view of a validated endpoint descriptor.
pub struct CliEndpoint {
    data_root: PathBuf,
    url: String,
    port: u16,
    token: String,
}

impl CliEndpoint {
    /// Read and validate `<data_root>/.cli-endpoint.json` without touching storage.
    ///
    /// The descriptor must be a regular non-symlink file of at most 4 KiB with no
    /// permissions beyond 0600, and its URL must be `http://127.0.0.1:<port>/mcp`.
    ///
    /// # Errors
    /// Returns `NETWORK_UNAVAILABLE` naming the data root when no descriptor exists,
    /// and `INVALID_CONFIG` when the descriptor is unsafe or malformed.
    pub fn load(data_root: &Path) -> Result<Self, LabError> {
        let path = data_root.join(ENDPOINT_FILE_NAME);
        let link = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(no_server(
                    data_root,
                    &format!("{ENDPOINT_FILE_NAME} does not exist"),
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
        let record: EndpointRecord = serde_json::from_slice(&bytes)
            .map_err(|_| invalid_endpoint("descriptor is not a valid endpoint record"))?;
        if record.schema_version != ENDPOINT_SCHEMA_VERSION {
            return Err(invalid_endpoint("unsupported descriptor schema_version"));
        }
        let Some(port) = loopback_url_port(&record.url) else {
            return Err(invalid_endpoint(
                "descriptor url must be http://127.0.0.1:<port>/mcp",
            ));
        };
        if !is_hex_token(&record.token) {
            return Err(invalid_endpoint(
                "descriptor token must be 64 hexadecimal characters",
            ));
        }
        Ok(Self {
            data_root: data_root.to_path_buf(),
            url: record.url,
            port,
            token: record.token,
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

    fn token(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for CliEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CliEndpoint")
            .field("data_root", &self.data_root)
            .field("url", &self.url)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// One clear line for a data root that no reachable server owns.
fn no_server(data_root: &Path, reason: &str) -> LabError {
    let root = data_root.display();
    LabError::NetworkUnavailable(format!(
        "no running backcraft server owns data root {root} ({reason}); the Sky Backcraft desktop app (or an already-running server) must own this data root, so start the desktop app and do not start a second server on it; only for an isolated, separate data root, run `backcraft mcp-serve --data-root <that separate directory>`"
    ))
}

fn invalid_endpoint(reason: &str) -> LabError {
    LabError::InvalidConfig(format!("refusing {ENDPOINT_FILE_NAME}: {reason}"))
}

pub(crate) fn endpoint_url(port: u16) -> String {
    format!("{LOOPBACK_URL_PREFIX}{port}{MCP_PATH}")
}

/// Accept exactly the URL shape the server writes; anything else is refused.
pub(crate) fn loopback_url_port(url: &str) -> Option<u16> {
    let digits = url
        .strip_prefix(LOOPBACK_URL_PREFIX)?
        .strip_suffix(MCP_PATH)?;
    let port = digits.parse::<u16>().ok().filter(|port| *port != 0)?;
    (port.to_string() == digits).then_some(port)
}

fn is_hex_token(token: &str) -> bool {
    token.len() == TOKEN_BYTES * 2 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn random_hex_token() -> Result<String, LabError> {
    use std::fmt::Write as _;
    let mut bytes = [0_u8; TOKEN_BYTES];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| {
            LabError::InvalidConfig(format!("loopback endpoint token randomness: {error}"))
        })?;
    let mut token = String::with_capacity(TOKEN_BYTES * 2);
    for byte in bytes {
        let _infallible = write!(token, "{byte:02x}");
    }
    Ok(token)
}

/// Write a 0600 file through a 0600 temporary file and an atomic rename.
pub(crate) fn write_private_atomically(
    path: &Path,
    file_name: &str,
    bytes: &[u8],
) -> Result<(), LabError> {
    let temporary = path.with_file_name(format!("{file_name}.{}.tmp", std::process::id()));
    remove_if_present(&temporary)?;
    let written = create_private(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        let _best_effort = remove_if_present(&temporary);
        return Err(LabError::InvalidConfig(format!(
            "publish {file_name}: {error}"
        )));
    }
    Ok(())
}

/// Create a new file that is 0600 from its first instant; never follows an existing path.
/// Open without following a final symlink and without blocking on a FIFO swapped
/// in after the type check; the caller still requires a regular file.
pub(crate) fn open_descriptor(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_FLAG | O_NONBLOCK_FLAG)
        .open(path)
}

fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

pub(crate) fn remove_if_present(path: &Path) -> Result<(), LabError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(LabError::InvalidConfig(format!(
            "remove {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests;
