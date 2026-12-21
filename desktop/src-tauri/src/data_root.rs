//! The native picker chooses a parent. The OAuth and Local None roots
//! always remain distinct, including after a mode change or app restart.
use std::fs;
use std::path::{Component, Path, PathBuf};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSModalResponseOK, NSOpenPanel};
use objc2_foundation::NSString;
use serde::Deserialize;

use crate::config::{AppConfiguration, AuthenticationMode};
use crate::error::HostError;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Choose,
    Reset,
}

pub(crate) enum Selection {
    Cancel,
    Default,
    Custom(PathBuf),
}

pub(crate) fn report(message: &str) {
    if let Some(mtm) = MainThreadMarker::new() {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("데이터 위치 변경 실패"));
        alert.setInformativeText(&NSString::from_str(message));
        alert.addButtonWithTitle(&NSString::from_str("확인"));
        alert.runModal();
    }
}

fn bad_path() -> HostError {
    HostError::Configuration("선택한 상위 폴더를 사용할 수 없습니다. 드라이브 연결과 폴더 권한을 확인하거나 다른 폴더를 선택하세요.".into())
}
fn occupied() -> HostError {
    HostError::Configuration("기존 데이터와 섞일 수 있습니다. 전용 상위 폴더를 선택하세요. research와 public-research는 앱이 구분합니다.".into())
}

pub(crate) fn directory(parent: &Path, mode: AuthenticationMode) -> PathBuf {
    parent.join(match mode {
        AuthenticationMode::Oauth => "research",
        AuthenticationMode::None => "public-research",
    })
}

pub(crate) fn validate_path(parent: &Path) -> Result<(), HostError> {
    if !parent.is_absolute()
        || parent.parent().is_none()
        || parent
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || parent
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
        || parent == Path::new("/Volumes")
    {
        return Err(bad_path());
    }
    Ok(())
}

fn check_directory(root: &Path, mode: AuthenticationMode) -> Result<(), HostError> {
    use std::os::unix::fs::MetadataExt;
    match fs::symlink_metadata(root) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(metadata) if metadata.is_dir() => {}
        _ => return Err(occupied()),
    }
    let mut contents = fs::read_dir(root).map_err(|_| bad_path())?;
    if contents
        .next()
        .transpose()
        .map_err(|_| bad_path())?
        .is_none()
    {
        return Ok(());
    }
    let public = root.join(".public-no-auth");
    for name in [
        ".public-no-auth",
        ".lab-owner.lock",
        ".cli-endpoint.json",
        "lab.sqlite",
        "lab.sqlite-wal",
        "lab.sqlite-shm",
        "lab.sqlite-journal",
        "raw",
        "exports",
        "ledgers",
    ] {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_symlink() || (m.is_file() && m.nlink() != 1) => return Err(occupied()),
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(bad_path()),
            _ => {}
        }
    }
    // A Local None server no longer writes the marker; an old marked root keeps
    // live trading off it.
    match mode {
        AuthenticationMode::Oauth if public.exists() => Err(occupied()),
        _ if !root.join("lab.sqlite").is_file() || !root.join(".lab-owner.lock").is_file() => {
            Err(occupied())
        }
        _ => Ok(()),
    }
}

pub(crate) fn check_base(base: &Path) -> Result<(), HostError> {
    validate_path(base)?;
    if !base.is_dir() || base.canonicalize().map_err(|_| bad_path())? != base {
        return Err(bad_path());
    }
    #[cfg(unix)]
    if let Ok(path) = base.strip_prefix("/Volumes") {
        use std::os::unix::fs::MetadataExt;
        let volume = Path::new("/Volumes").join(path.iter().next().ok_or_else(bad_path)?);
        if fs::metadata(volume).map_err(|_| bad_path())?.dev()
            == fs::metadata("/Volumes").map_err(|_| bad_path())?.dev()
        {
            return Err(bad_path());
        }
    }
    // Never nest a data root inside an existing database or a backup copy.
    if base
        .ancestors()
        .any(|p| p.join("lab.sqlite").exists() || p.join(".lab-owner.lock").exists())
    {
        return Err(occupied());
    }
    for mode in [AuthenticationMode::Oauth, AuthenticationMode::None] {
        check_directory(&directory(base, mode), mode)?;
    }
    Ok(())
}

pub(crate) fn ensure(base: &Path, mode: AuthenticationMode) -> Result<(), HostError> {
    check_base(base)?;
    let root = directory(base, mode);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&root) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => check_directory(&root, mode),
        Err(_) => Err(bad_path()),
    }
}

pub(crate) fn prompt(
    action: Action,
    config: &AppConfiguration,
    default_base: &Path,
) -> Result<Selection, HostError> {
    let mtm = MainThreadMarker::new().ok_or_else(bad_path)?;
    let ns = NSString::from_str;
    let selected = match action {
        Action::Reset => default_base.to_owned(),
        Action::Choose => {
            let panel = NSOpenPanel::openPanel(mtm);
            panel.setCanChooseFiles(false);
            panel.setCanChooseDirectories(true);
            panel.setAllowsMultipleSelection(false);
            panel.setResolvesAliases(true);
            panel.setCanCreateDirectories(true);
            panel.setTitle(Some(&ns("데이터 상위 폴더 선택")));
            panel.setMessage(Some(&ns(
                "전용 폴더를 선택하세요. 기존 데이터는 이동하지 않습니다.",
            )));
            panel.setPrompt(Some(&ns("선택")));
            if panel.runModal() != NSModalResponseOK {
                return Ok(Selection::Cancel);
            }
            let url = panel
                .URL()
                .filter(|url| url.isFileURL())
                .ok_or_else(bad_path)?;
            let path = PathBuf::from(url.path().ok_or_else(bad_path)?.to_string());
            path.canonicalize().map_err(|_| bad_path())?
        }
    };
    let is_default = selected == default_base;
    if config.data_root_base.as_deref().unwrap_or(default_base) == selected {
        return Ok(Selection::Cancel);
    }
    let target = directory(&selected, config.authentication_mode);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&ns(if is_default {
        "기본 데이터 위치로 돌아갈까요?"
    } else {
        "데이터 위치를 변경할까요?"
    }));
    alert.setInformativeText(&ns(&format!("다음 서버 시작부터 사용할 위치\n{}\n\n기존 데이터는 이동하거나 삭제하지 않습니다. 빈 위치에서는 새 DB로 시작합니다. 이전 위치에 있던 세션과 손절은 이어지지 않습니다. 신뢰할 수 있는 개인 폴더만 사용하세요.",target.display())));
    alert.addButtonWithTitle(&ns("취소"));
    alert.addButtonWithTitle(&ns("위치 변경"));
    if alert.runModal() != NSAlertSecondButtonReturn {
        return Ok(Selection::Cancel);
    }
    Ok(if is_default {
        Selection::Default
    } else {
        Selection::Custom(selected)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[test]
    fn shared_database_with_independent_locks_is_never_accepted() {
        let tmp = tempdir().expect("fixture");
        let parent = tmp.path().canonicalize().expect("parent");
        let private = parent.join("research");
        let public = parent.join("public-research");
        for folder in [&private, &public] {
            fs::create_dir(folder).expect("slot");
            fs::write(folder.join(".lab-owner.lock"), b"").expect("lock");
        }
        fs::write(
            public.join(".public-no-auth"),
            b"PUBLIC_UPBIT_RESEARCH_ONLY\n",
        )
        .expect("marker");
        fs::write(private.join("lab.sqlite"), b"private").expect("database");
        fs::hard_link(private.join("lab.sqlite"), public.join("lab.sqlite")).expect("linked DB");
        assert!(ensure(&parent, AuthenticationMode::None).is_err());
        assert!(ensure(&parent, AuthenticationMode::Oauth).is_err());
    }

    #[test]
    fn disconnected_or_redirected_root_never_falls_back_to_local_storage() {
        let tmp = tempdir().expect("fixture");
        let parent = tmp.path().canonicalize().expect("parent");
        let missing = parent.join("unmounted");
        assert!(ensure(&missing, AuthenticationMode::Oauth).is_err());
        assert!(!missing.exists());
        assert!(validate_path(Path::new("../research")).is_err());
        let target = parent.join("another-account");
        fs::create_dir(&target).expect("other data");
        symlink(&target, parent.join("research")).expect("redirect");
        assert!(ensure(&parent, AuthenticationMode::Oauth).is_err());
        assert!(fs::read_dir(&target).expect("target").next().is_none());
    }

    #[test]
    fn reject_unrelated_data_and_cross_mode_reuse() {
        let tmp = tempdir().expect("fixture");
        let parent = tmp.path().canonicalize().expect("parent");
        let root = parent.join("research");
        ensure(&parent, AuthenticationMode::Oauth).expect("initialize");
        fs::write(root.join("keep"), b"unrelated").expect("file");
        assert!(check_base(&parent).is_err());
        fs::write(root.join(".lab-owner.lock"), b"").expect("lock");
        fs::write(root.join("lab.sqlite"), b"fixture").expect("DB");
        assert!(check_base(&root).is_err());
        fs::write(
            root.join(".public-no-auth"),
            b"PUBLIC_UPBIT_RESEARCH_ONLY\n",
        )
        .expect("public marker");
        assert!(ensure(&parent, AuthenticationMode::Oauth).is_err());
        assert_eq!(
            fs::read(root.join("keep")).expect("preserved"),
            b"unrelated"
        );
    }

    #[test]
    fn local_none_root_without_marker_restarts_and_old_marker_is_kept() {
        let tmp = tempdir().expect("fixture");
        let parent = tmp.path().canonicalize().expect("parent");
        let root = parent.join("public-research");
        ensure(&parent, AuthenticationMode::None).expect("initialize");
        fs::write(root.join(".lab-owner.lock"), b"").expect("lock");
        fs::write(root.join("lab.sqlite"), b"fixture").expect("DB");
        ensure(&parent, AuthenticationMode::None).expect("second start without marker");
        fs::write(
            root.join(".public-no-auth"),
            b"PUBLIC_UPBIT_RESEARCH_ONLY\n",
        )
        .expect("old marker");
        ensure(&parent, AuthenticationMode::None).expect("old marked root still starts");
        assert!(root.join(".public-no-auth").is_file());
    }
}
