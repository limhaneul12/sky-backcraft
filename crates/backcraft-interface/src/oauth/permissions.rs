//! OAuth scope parsing and the owner-consent policy that maps a request to permissions.

pub(super) const SCOPE: &str = "mcp";

/// Scope authority verified by the OAuth transport, never a tool argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthPermissions {
    Research,
    TradingRead,
    TradingControl,
}

impl OAuthPermissions {
    pub(super) fn parse(raw: Option<&str>, trading: bool) -> Option<Self> {
        let mut research = false;
        let mut read = false;
        let mut control = false;
        for scope in raw.unwrap_or(SCOPE).split_ascii_whitespace() {
            match scope {
                "mcp" => research = true,
                "trading:read" if trading => read = true,
                "trading:control" if trading => control = true,
                _ => return None,
            }
        }
        if !research || (control && !read) {
            return None;
        }
        Some(if control {
            Self::TradingControl
        } else if read {
            Self::TradingRead
        } else {
            Self::Research
        })
    }

    #[must_use]
    pub const fn can_read_trading(self) -> bool {
        matches!(self, Self::TradingRead | Self::TradingControl)
    }

    #[must_use]
    pub const fn can_control_trading(self) -> bool {
        matches!(self, Self::TradingControl)
    }

    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::Research => {
                "전략 연구·백테스트·결과 조회. 실계좌 조회와 거래 제어는 허용하지 않습니다."
            }
            Self::TradingRead => {
                "전략 연구 및 실제 계좌·주문·체결 기록 조회. 거래 제어는 허용하지 않습니다."
            }
            Self::TradingControl => {
                "실제 계좌·주문·체결 기록 조회와 자동매매 시작·일시중단·재개·정지. 실주문 전송 켜기·끄기도 허용합니다. 전송은 기본 OFF이며 별도 확인이 필요하고, 켜기만으로 전략을 시작하지 않습니다."
            }
        }
    }

    pub(super) const fn scope(self) -> &'static str {
        match self {
            Self::Research => "mcp",
            Self::TradingRead => "mcp trading:read",
            Self::TradingControl => "mcp trading:read trading:control",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OAuthConsentPolicy {
    ResearchOnly,
    RequestedScope,
    FullTradingOnOwnerApproval,
}

impl OAuthConsentPolicy {
    pub(super) const fn supports_trading_scopes(self) -> bool {
        !matches!(self, Self::ResearchOnly)
    }

    /// Resolve the permissions approved on owner consent for an `/authorize` request.
    ///
    /// Under `FullTradingOnOwnerApproval` every valid request (omitted scope, `"mcp"`,
    /// `"mcp trading:read"` or the full scope) resolves to `TradingControl`: the owner's
    /// approval code is the gate and the consent page names the full grant, so a client
    /// that asks for less than it needs never has to re-authorize. Unknown or malformed
    /// scopes are still rejected. `ResearchOnly` and `RequestedScope` honor the explicit
    /// scope without broadening, and default an omitted scope to `Research`.
    pub(super) fn approved_permissions(self, raw_scope: Option<&str>) -> Option<OAuthPermissions> {
        let requested = match raw_scope {
            None => OAuthPermissions::Research,
            Some(explicit_scope) => {
                OAuthPermissions::parse(Some(explicit_scope), self.supports_trading_scopes())?
            }
        };
        Some(match self {
            Self::FullTradingOnOwnerApproval => OAuthPermissions::TradingControl,
            Self::ResearchOnly | Self::RequestedScope => requested,
        })
    }

    pub(super) const fn consent_description(
        self,
        permissions: OAuthPermissions,
        managed_send_gate_bound: bool,
    ) -> &'static str {
        match (self, permissions) {
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl)
                if managed_send_gate_bound =>
            {
                "실제 계좌·주문·체결 기록 조회, 자동매매 시작·일시중지·재개·정지, 거래 허용 제어와 실주문 전송을 허용합니다. 운영자 승인 코드와 OAuth PKCE 연결이 완료되면 공유 실주문 전송 스위치가 ON됩니다. 이 승인은 전략을 시작하거나 재개하지 않습니다. 이미 실행 중인 전략이 있으면 실제 주문이 전송될 수 있습니다."
            }
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl) => {
                "실제 계좌·주문·체결 기록 조회, 자동매매 시작·일시중지·재개·정지와 거래 허용 제어를 허용합니다. 현재 서버에는 이 OAuth 동의와 연결된 관리형 실주문 전송 제어가 없어 연결 승인만으로 실주문 전송 게이트가 열리지 않습니다."
            }
            (_, permissions) => permissions.description(),
        }
    }

    pub(super) const fn consent_button_label(
        self,
        permissions: OAuthPermissions,
        managed_send_gate_bound: bool,
    ) -> &'static str {
        match (self, permissions) {
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl)
                if managed_send_gate_bound =>
            {
                "실거래 권한 및 전송 허용 승인"
            }
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl) => {
                "실거래 권한 승인"
            }
            _ => "승인",
        }
    }
}
