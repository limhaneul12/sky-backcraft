//! The WebView can request a native dialog, but it never handles a key.
//! Only this host owns the local, non-synchronizing macOS Keychain item.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{PipeReader, Read, Write};
use std::path::Path;
use std::process::Command;
use zeroize::Zeroizing;

use crate::error::HostError;
use crate::secrets::SecretToken;
use core_foundation::url::CFURL;
use security_framework::os::macos::code_signing::{
    Flags, GuestAttributes, SecCode, SecRequirement, SecStaticCode,
};
#[cfg(target_os = "macos")]
mod macos;
mod process;
pub(crate) use process::ManagedChild;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Save,
    Delete,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialState {
    #[default]
    Missing,
    Stored,
    Unavailable,
}

// One atomic item and one bounded pipe frame. Never implement Debug, Clone,
// Serialize or Display on this type. Both fields are cleared together.
pub(crate) struct Pair(Zeroizing<Vec<u8>>);

impl Pair {
    fn new(access: &str, secret: &str) -> Result<Self, HostError> {
        if !valid_key(access.as_bytes()) || !valid_key(secret.as_bytes()) || access == secret {
            return Err(invalid());
        }
        // A new save must not revive old OAuth permissions, even for the same keys.
        let generation = crate::secrets::SecretToken::generate_hex_64()?;
        let mut frame = Zeroizing::new(Vec::with_capacity(access.len() + secret.len() + 67));
        frame.extend_from_slice(access.as_bytes());
        frame.push(b'\n');
        frame.extend_from_slice(secret.as_bytes());
        frame.push(b'\n');
        frame.extend_from_slice(generation.as_str().as_bytes());
        frame.push(b'\n');
        Ok(Self(frame))
    }

    fn from_keychain(bytes: Vec<u8>) -> Result<Self, HostError> {
        let bytes = Zeroizing::new(bytes);
        let mut fields = bytes.split(|&b| b == b'\n');
        match (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) {
            (Some(a), Some(s), Some(g), Some([]), None)
                if valid_key(a)
                    && valid_key(s)
                    && a != s
                    && g.len() == 64
                    && g.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                Ok(Self(bytes))
            }
            _ => Err(invalid()),
        }
    }
}

fn valid_key(bytes: &[u8]) -> bool {
    (16..=256).contains(&bytes.len())
        && bytes
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn invalid() -> HostError {
    HostError::Configuration("Access Key와 Secret Key를 확인하세요. 두 키는 서로 달라야 하며 공백 없이 영문·숫자·하이픈·밑줄 16~256자만 사용할 수 있습니다.".into())
}

pub(crate) fn unavailable() -> HostError {
    HostError::Runtime("macOS 키체인에 접근할 수 없습니다. 잠금과 접근 권한을 확인하세요.".into())
}

pub(crate) enum Change {
    Save(Pair),
    Delete,
}

#[cfg(target_os = "macos")]
pub(crate) use macos::{apply, prompt, report};
pub(crate) fn state() -> CredentialState {
    if cfg!(test) {
        return CredentialState::Missing;
    }
    macos::state()
}

pub(crate) fn load() -> Result<Option<Pair>, HostError> {
    if cfg!(test) {
        return Ok(None);
    }
    macos::load()
}

fn untrusted() -> HostError {
    HostError::Runtime(
        "인증 정보를 전달할 서버의 무결성을 확인할 수 없습니다. 정식으로 패키징한 앱을 사용하세요."
            .into(),
    )
}

fn verify_helper(
    helper: &Path,
    executable: &Path,
    expected: Option<&str>,
) -> Result<(), HostError> {
    let expected = expected.ok_or_else(untrusted)?;
    let dir = executable.parent().ok_or_else(untrusted)?;
    if helper != dir.join("backcraft") || !dir.ends_with("Contents/MacOS") || helper.is_symlink() {
        return Err(untrusted());
    }
    let mut file = std::fs::OpenOptions::new();
    file.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = file.open(helper).map_err(|_| untrusted())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(untrusted());
    }
    let mut hash = Sha256::new();
    let mut buf = [0u8; 32_768];
    loop {
        let n = file.read(&mut buf).map_err(|_| untrusted())?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    use std::fmt::Write as _;
    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(digest, "{byte:02x}").map_err(|_| untrusted())?;
    }
    if digest != expected {
        return Err(untrusted());
    }
    Ok(())
}

pub(crate) fn verify_packaged_helper(helper: &Path) -> Result<(), HostError> {
    let exe = std::env::current_exe().map_err(|_| untrusted())?;
    verify_helper(helper, &exe, option_env!("SKY_BACKCRAFT_HELPER_SHA256"))?;
    verify_static_identity(helper, option_env!("SKY_BACKCRAFT_HELPER_CDHASH"))
}

// The package self-test must reject a stale CodeDirectory pin before installation.
fn verify_static_identity(helper: &Path, pin: Option<&str>) -> Result<(), HostError> {
    let expected = requirement(pin)?;
    let url = CFURL::from_path(helper, false).ok_or_else(untrusted)?;
    SecStaticCode::from_path(&url, Flags::NONE)
        .and_then(|code| code.check_validity(Flags::NONE, &expected))
        .map_err(|_| untrusted())
}

fn requirement(pin: Option<&str>) -> Result<SecRequirement, HostError> {
    let pin = pin
        .filter(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(untrusted)?;
    // A CodeDirectory hash also identifies the Rust linker's ad-hoc signed helper.
    format!("cdhash H\"{pin}\"")
        .parse()
        .map_err(|_| untrusted())
}

pub(crate) fn prepare(command: &mut Command, pair: Option<&Pair>) -> Result<(), HostError> {
    // Even a public server needs the desktop token. Only test doubles can
    // start without both identity pins, and they receive no bootstrap bytes.
    if !cfg!(test) || pair.is_some() {
        verify_packaged_helper(Path::new(command.get_program()))?;
    }
    configure_protocol(command, pair.is_some());
    Ok(())
}

fn configure_protocol(command: &mut Command, has_pair: bool) {
    // In particular do not forward legacy exchange variables, loader injection
    // variables, tunnel tokens, or a parent process's credential source.
    command.env_clear();
    for name in ["HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TZ"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SKY_BACKCRAFT_DESKTOP_BOOTSTRAP", "stdin-v1")
        .env(
            "SKY_BACKCRAFT_UPBIT_SOURCE",
            if has_pair { "stdin" } else { "disabled" },
        );
}

pub(crate) fn launch(
    command: &Command,
    desktop_token: &SecretToken,
    owner_code: Option<&SecretToken>,
    pair: Option<Pair>,
) -> Result<(ManagedChild, PipeReader, PipeReader), HostError> {
    let child = process::spawn(command)?;
    #[cfg(test)]
    if pair.is_none() {
        let (child, _, out, err) = child.resume()?;
        return Ok((child, out, err));
    }
    deliver_to_signed_child(
        child,
        desktop_token,
        owner_code,
        pair,
        option_env!("SKY_BACKCRAFT_HELPER_CDHASH"),
    )
}

fn deliver_to_signed_child(
    child: process::Suspended,
    desktop_token: &SecretToken,
    owner_code: Option<&SecretToken>,
    pair: Option<Pair>,
    expected_cdhash: Option<&str>,
) -> Result<(ManagedChild, PipeReader, PipeReader), HostError> {
    if pair.is_some() && owner_code.is_none() {
        return Err(transfer_failed());
    }
    let expected = requirement(expected_cdhash)?;
    // The kernel loaded the image but has not run any of its user code.
    // A failed check drops the suspended child and kills/reaps it without
    // letting any unverified code fork or inherit the bootstrap channel.
    let mut attributes = GuestAttributes::new();
    attributes.set_pid(child.pid());
    let guest = SecCode::copy_guest_with_attribues(None, &attributes, Flags::NONE)
        .map_err(|_| untrusted())?;
    guest
        .check_validity(Flags::NONE, &expected)
        .map_err(|_| untrusted())?;
    // stdin-v1: 64 bytes per host token, no delimiters. The optional Upbit
    // frame starts immediately afterwards. Closing the pipe signals EOF.
    let (child, mut pipe, stdout, stderr) = child.resume()?;
    pipe.write_all(desktop_token.as_str().as_bytes())
        .map_err(|_| transfer_failed())?;
    if let Some(code) = owner_code {
        pipe.write_all(code.as_str().as_bytes())
            .map_err(|_| transfer_failed())?;
    }
    if let Some(pair) = pair {
        pipe.write_all(&pair.0).map_err(|_| transfer_failed())?;
    }
    Ok((child, stdout, stderr))
}

fn transfer_failed() -> HostError {
    HostError::Runtime("인증 정보 전달에 실패해 서버 시작을 중단했습니다.".into())
}

#[cfg(test)]
mod tests;
