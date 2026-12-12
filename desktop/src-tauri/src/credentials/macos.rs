use super::{Action, Change, CredentialState, HostError, Pair, unavailable};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSSecureTextField, NSTextField,
    NSView, NSWindowSharingType,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use security_framework::{
    item::{ItemClass, ItemSearchOptions},
    passwords::{self, PasswordOptions},
};
use security_framework_sys::base::errSecItemNotFound;
use zeroize::Zeroizing;

#[cfg(not(test))]
fn service() -> &'static str {
    "store.skygptcodex.skybackcraft.upbit"
}

// Even a broken lifecycle test cannot write to the real Keychain item.
#[cfg(test)]
fn service() -> &'static str {
    static FIXTURE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| {
        format!(
            "dev.skybackcraft.test.{}",
            crate::secrets::SecretToken::generate_hex_64()
                .expect("random fixture")
                .as_str()
        )
    })
}
const ACCOUNT: &str = "desktop-v1";

fn options() -> PasswordOptions {
    let mut query = PasswordOptions::new_generic_password(service(), ACCOUNT);
    query.set_access_synchronized(Some(false));
    query
}

// Metadata only. Do not ask Keychain for the secret on a UI status poll.
pub(crate) fn state() -> CredentialState {
    match ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service())
        .account(ACCOUNT)
        .load_attributes(true)
        .search()
    {
        Ok(items) if !items.is_empty() => CredentialState::Stored,
        Err(e) if e.code() == errSecItemNotFound => CredentialState::Missing,
        _ => CredentialState::Unavailable,
    }
}

pub(crate) fn load() -> Result<Option<Pair>, HostError> {
    match passwords::generic_password(options()) {
        Ok(bytes) => Pair::from_keychain(bytes).map(Some),
        Err(e) if e.code() == errSecItemNotFound => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

pub(crate) fn apply(change: Change) -> Result<CredentialState, HostError> {
    match change {
        Change::Save(pair) => {
            passwords::set_generic_password_options(&pair.0, options())
                .map_err(|_| unavailable())?;
            Ok(CredentialState::Stored)
        }
        Change::Delete => {
            passwords::delete_generic_password_options(options()).map_err(|_| unavailable())?;
            Ok(CredentialState::Missing)
        }
    }
}

fn rect(y: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(0., y), NSSize::new(360., height))
}

fn field(
    mtm: MainThreadMarker,
    view: &NSView,
    name: &str,
    y: f64,
) -> objc2::rc::Retained<NSSecureTextField> {
    let title = NSString::from_str(name);
    let label = NSTextField::labelWithString(&title, mtm);
    label.setFrame(rect(y + 28., 19.));
    view.addSubview(&label);
    let input = NSSecureTextField::initWithFrame(NSSecureTextField::alloc(mtm), rect(y, 25.));
    input.setPlaceholderString(Some(&title));
    input.setEditable(true);
    input.setSelectable(true);
    view.addSubview(&input);
    input
}

pub(crate) fn prompt(action: Action, stored: bool) -> Result<Option<Change>, HostError> {
    let mtm = MainThreadMarker::new().ok_or_else(unavailable)?;
    let alert = NSAlert::new(mtm);
    let ns = NSString::from_str;
    alert.window().setSharingType(NSWindowSharingType::None);
    if action == Action::Delete {
        alert.setMessageText(&ns("이 Mac에서 업비트 API 키를 삭제할까요?"));
        alert.setInformativeText(&ns("키체인에 저장된 두 키를 지웁니다. 업비트에서 키가 폐기되거나 미체결 주문이 취소되지는 않습니다. 기존 실거래 세션의 손절은 작동하지 않습니다."));
        alert.addButtonWithTitle(&ns("취소"));
        alert.addButtonWithTitle(&ns("키 삭제"));
        return Ok((alert.runModal() == NSAlertSecondButtonReturn).then_some(Change::Delete));
    }
    alert.setMessageText(&ns(if stored {
        "업비트 API 키 교체"
    } else {
        "업비트 API 키 등록"
    }));
    alert.setInformativeText(&ns(if stored {
        "기존 키를 교체합니다. 키가 바뀌면 같은 계좌도 새 계좌로 인식할 수 있습니다. 기존 세션의 손절이 이어지지 않으며 미체결 주문은 취소되지 않습니다. 교체 후 MCP 재승인이 필요합니다."
    } else {
        "두 키를 이 Mac의 키체인에 함께 저장합니다. 조회용 키에는 필요한 조회 권한만 부여하세요. 출금 권한은 필요하지 않습니다."
    }));
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 114.));
    let access = field(mtm, &view, "Access Key", 62.);
    let secret = field(mtm, &view, "Secret Key", 4.);
    alert.setAccessoryView(Some(&view));
    alert.window().setInitialFirstResponder(Some(&access));
    alert.addButtonWithTitle(&ns(if stored {
        "키 교체"
    } else {
        "키체인에 저장"
    }));
    alert.addButtonWithTitle(&ns("취소"));
    let response = alert.runModal();
    let _ = alert.window().makeFirstResponder(None);
    let result = if response == NSAlertFirstButtonReturn {
        // Bound the native strings before allocating Rust copies.
        if access.stringValue().length() > 256 || secret.stringValue().length() > 256 {
            Err(super::invalid())
        } else {
            let a = Zeroizing::new(access.stringValue().to_string());
            let s = Zeroizing::new(secret.stringValue().to_string());
            Pair::new(&a, &s).map(|pair| Some(Change::Save(pair)))
        }
    } else {
        Ok(None)
    };
    access.setStringValue(&ns(""));
    secret.setStringValue(&ns(""));
    result
}

pub(crate) fn report(message: &str) {
    if let Some(mtm) = MainThreadMarker::new() {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Sky Backcraft · 업비트 API 키"));
        alert.setInformativeText(&NSString::from_str(message));
        alert.addButtonWithTitle(&NSString::from_str("확인"));
        alert.runModal();
    }
}
