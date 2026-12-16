//! Authorization endpoint, owner consent page and owner-code approval.

use super::OAuthState;
use super::grants::{
    APPROVAL_TTL, ApprovalRequest, GrantError, OWNER_AUTH_LOCKOUT_DURATION, PendingApproval,
};
use super::permissions::{OAuthConsentPolicy, OAuthPermissions};
use super::secrets::random_token;
use super::validation::is_base64url_byte;
use super::wire::{
    append_query, consent_response, consent_response_with_status, grant_error_response,
    html_escape, oauth_error, parse_form,
};
use axum::extract::{RawForm, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use std::time::Instant;

pub(super) async fn authorize(
    State(state): State<OAuthState>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(query) = query else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(&query) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let required = |name: &str| params.get(name).filter(|value| !value.is_empty());
    let (Some(client_id), Some(redirect_uri), Some(state_param), Some(resource), Some(challenge)) = (
        required("client_id"),
        required("redirect_uri"),
        required("state"),
        required("resource"),
        required("code_challenge"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if params.get("response_type").map(String::as_str) != Some("code")
        || params.get("code_challenge_method").map(String::as_str) != Some("S256")
        || resource != &state.inner.resource
        || challenge.len() != 43
        || !challenge.bytes().all(is_base64url_byte)
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(permissions) = state
        .inner
        .consent_policy
        .approved_permissions(params.get("scope").map(String::as_str))
    else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_scope");
    };
    let (client_name, redirect_registered) = {
        let Ok(grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        if grants.reserved_client_evictions.contains(client_id) {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
        match grants.clients.get(client_id) {
            Some(client) => (
                client.display_name.clone(),
                client.redirect_uris.iter().any(|uri| uri == redirect_uri),
            ),
            None => return oauth_error(StatusCode::BAD_REQUEST, "unauthorized_client"),
        }
    };
    if !redirect_registered {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Ok(flow_id) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(csrf) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let pending = PendingApproval {
        permissions,
        client_id: client_id.clone(),
        redirect_uri: redirect_uri.clone(),
        state: state_param.clone(),
        resource: resource.clone(),
        code_challenge: challenge.clone(),
        csrf: csrf.clone(),
        expires_at: Instant::now() + APPROVAL_TTL,
    };
    {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        grants.prune(Instant::now());
        if grants
            .insert_pending_bounded(flow_id.clone(), pending)
            .is_err()
        {
            return oauth_error(StatusCode::BAD_REQUEST, "unauthorized_client");
        }
    }
    let managed_send_gate_bound = state
        .inner
        .managed_live_order_control
        .lock()
        .is_ok_and(|service| service.is_some());
    consent_response(consent_page(
        &client_name,
        redirect_uri,
        &flow_id,
        &csrf,
        permissions,
        state.inner.consent_policy,
        managed_send_gate_bound,
    ))
}

pub(super) async fn approve(State(state): State<OAuthState>, RawForm(body): RawForm) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(text) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let (Some(flow_id), Some(csrf), Some(raw_owner_code)) = (
        params.get("flow_id"),
        params.get("csrf"),
        params.get("owner_code"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let owner_code = raw_owner_code.trim();
    let Ok(code) = random_token(32) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let redirect = {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        match grants.approve_pending(
            ApprovalRequest {
                flow_id,
                csrf,
                owner_code,
                expected_owner: &state.inner.owner_code,
            },
            code.clone(),
            Instant::now(),
        ) {
            Ok(redirect) => redirect,
            Err(GrantError::AccessDenied) => {
                return consent_response_with_status(
                    StatusCode::UNAUTHORIZED,
                    r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>승인 실패</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2 style="color:#d32f2f">승인 코드가 올바르지 않습니다</h2>
<p>입력하신 운영자 승인 코드가 현재 실행 중인 Sky Backcraft 앱의 코드와 일치하지 않습니다.</p>
<ol style="padding-left:20px">
<li>macOS 상단 메뉴 막대의 <strong>Sky Backcraft 아이콘</strong>을 클릭하세요.</li>
<li><strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 최신 코드를 복사하세요.</li>
<li>연결하려는 프로그램(ChatGPT, Cursor, Claude Desktop 등)에서 다시 연결을 시도하여 열리는 새 승인 창에 붙여넣으세요.</li>
</ol>
<p style="color:#888;font-size:13px">※ 앱이 재시작되면 보안을 위해 승인 코드가 새로 생성됩니다.</p>
</body></html>"#
                        .into(),
                );
            }
            Err(GrantError::LockedOut) => {
                let mut response = consent_response_with_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>승인 일시 차단</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2 style="color:#d32f2f">연속 승인 실패로 일시 차단되었습니다</h2>
<p>운영자 승인 코드가 5회 연속 일치하지 않아 보안을 위해 5분 동안 승인 요청이 차단됩니다.</p>
<p>잠시 후 Sky Backcraft 앱에서 최신 승인 코드를 확인해 다시 시도하세요.</p>
</body></html>"#
                        .into(),
                );
                if let Ok(value) = axum::http::HeaderValue::from_str(
                    &OWNER_AUTH_LOCKOUT_DURATION.as_secs().to_string(),
                ) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
                return response;
            }
            Err(error) => return grant_error_response(error),
        }
    };
    let location = append_query(
        &redirect.redirect_uri,
        &[
            ("code", &code),
            ("state", &redirect.state),
            ("iss", &state.inner.public_url),
        ],
    );
    let mut response = Redirect::to(&location).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::PRAGMA,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    headers.insert(
        header::HeaderName::from_static("referrer-policy"),
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        axum::http::HeaderValue::from_static("nosniff"),
    );
    response
}

pub(super) async fn approve_get() -> Response {
    consent_response_with_status(
        StatusCode::OK,
        r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>Sky Backcraft 승인 안내</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2>새로고침되었거나 만료된 승인 페이지입니다</h2>
<p>이 주소는 일회용 승인 처리 페이지이므로 직접 접속하거나 새로고침할 수 없습니다.</p>
<ol style="padding-left:20px">
<li>현재 브라우저 탭을 닫아주세요.</li>
<li>연결하려는 프로그램(ChatGPT, Cursor, Claude Desktop 등)에서 다시 <strong>Connect</strong>를 눌러 새로운 승인 창을 띄워주세요.</li>
<li>macOS 상단 메뉴 막대의 Sky Backcraft 아이콘 &gt; <strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 복사된 64자리 코드를 새 창에 붙여넣어 주세요.</li>
</ol>
</body></html>"#
            .into(),
    )
}

fn consent_page(
    client_name: &str,
    redirect_uri: &str,
    flow_id: &str,
    csrf: &str,
    permissions: OAuthPermissions,
    consent_policy: OAuthConsentPolicy,
    managed_send_gate_bound: bool,
) -> String {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><title>Sky Backcraft 승인</title></head>\
         <body style=\"font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6\">\
         <h2>Sky Backcraft MCP 연결 승인</h2><p><strong>{}</strong> 앱이 Sky Backcraft MCP에 접근하려고 합니다.</p>\
         <p>승인 후 부여될 권한: {}</p><p>{}</p>\
         <p style=\"word-break:break-all;color:#555\">돌아갈 주소: {}</p>\
         <form method=\"post\" action=\"/authorize/approve\">\
         <input type=\"hidden\" name=\"flow_id\" value=\"{}\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <label for=\"owner_code\" style=\"font-weight:600\">앱에 표시된 운영자 승인 코드</label>\
         <p style=\"font-size:13px;color:#666;margin:4px 0 8px 0\">macOS 상단 메뉴 막대 아이콘 &gt; <strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 복사된 64자리 코드를 붙여넣으세요.</p>\
         <input id=\"owner_code\" name=\"owner_code\" type=\"password\" autocomplete=\"one-time-code\" required style=\"display:block;width:100%;padding:10px;margin:8px 0;box-sizing:border-box\">\
         <button type=\"submit\" style=\"padding:10px 18px;cursor:pointer\">{}</button></form></body></html>",
        html_escape(client_name),
        html_escape(permissions.scope()),
        html_escape(consent_policy.consent_description(permissions, managed_send_gate_bound)),
        html_escape(redirect_uri),
        html_escape(flow_id),
        html_escape(csrf),
        html_escape(consent_policy.consent_button_label(permissions, managed_send_gate_bound))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::grants::{AuthorizationCode, CODE_TTL, MAX_CODES, MAX_PENDING_APPROVALS};
    use crate::oauth::test_fixtures::{test_client, test_pending};
    use std::time::Duration;

    #[tokio::test]
    async fn code_capacity_rejection_preserves_pending_approval() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .unwrap_or_else(|error| unreachable!("valid test state: {error}"));
        let now = Instant::now();
        {
            let mut grants = state
                .inner
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            grants
                .pending
                .insert("flow".into(), test_pending("client", now + APPROVAL_TTL));
            for index in 0..MAX_CODES {
                grants.codes.insert(
                    format!("code-{index}"),
                    AuthorizationCode {
                        permissions: OAuthPermissions::Research,
                        client_id: "other".into(),
                        redirect_uri: "http://127.0.0.1/callback".into(),
                        resource: "https://skybackcraft.store/mcp".into(),
                        code_challenge: "challenge".into(),
                        expires_at: now + CODE_TTL,
                    },
                );
            }
        }
        let response = approve(
            State(state.clone()),
            RawForm(axum::body::Bytes::from_static(
                b"flow_id=flow&csrf=csrf&owner_code=owner-code-123456",
            )),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.pending.contains_key("flow"));
    }

    #[tokio::test]
    async fn pending_capacity_replaces_oldest_unapproved_flow() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .unwrap_or_else(|error| unreachable!("valid test state: {error}"));
        let now = Instant::now();
        {
            let mut grants = state
                .inner
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            grants.clients.insert("client".into(), test_client(0));
            for index in 0..MAX_PENDING_APPROVALS {
                grants.pending.insert(
                    format!("flow-{index}"),
                    test_pending(
                        "other",
                        now + Duration::from_mins(1)
                            + Duration::from_secs(u64::try_from(index).unwrap_or(u64::MAX)),
                    ),
                );
            }
        }
        let query = concat!(
            "response_type=code&client_id=client&",
            "redirect_uri=http://127.0.0.1/callback&state=new-state&",
            "resource=https://skybackcraft.store/mcp&",
            "code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&",
            "code_challenge_method=S256"
        );
        let response = authorize(State(state.clone()), RawQuery(Some(query.into()))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(grants.pending.len(), MAX_PENDING_APPROVALS);
        assert!(!grants.pending.contains_key("flow-0"));
    }

    #[tokio::test]
    async fn owner_code_lockout_blocks_after_five_consecutive_failures_and_resets_on_success() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .expect("valid OAuthState");
        let now = Instant::now();

        // 4 failures followed by 1 valid approval must reset the consecutive counter.
        {
            let mut grants = state.inner.grants.lock().expect("lock grants");
            for attempt in 0..4 {
                let flow_id = format!("reset-fail-{attempt}");
                grants
                    .pending
                    .insert(flow_id.clone(), test_pending("client", now + APPROVAL_TTL));
                let result = grants.approve_pending(
                    ApprovalRequest {
                        flow_id: &flow_id,
                        csrf: "csrf",
                        owner_code: "wrong-code",
                        expected_owner: &state.inner.owner_code,
                    },
                    format!("unused-{attempt}"),
                    now,
                );
                assert!(matches!(result, Err(GrantError::AccessDenied)));
            }
            grants.pending.insert(
                "reset-ok".into(),
                test_pending("client", now + APPROVAL_TTL),
            );
            let ok = grants.approve_pending(
                ApprovalRequest {
                    flow_id: "reset-ok",
                    csrf: "csrf",
                    owner_code: "owner-code-123456",
                    expected_owner: &state.inner.owner_code,
                },
                "valid-code".into(),
                now,
            );
            assert!(ok.is_ok());
            assert_eq!(grants.owner_auth_consecutive_failures, 0);
            assert!(grants.owner_auth_locked_until.is_none());
        }

        // 5 consecutive failures arm the 5-minute lockout; subsequent attempts return 429 even with valid code.
        for attempt in 0..5 {
            let flow_id = format!("lock-fail-{attempt}");
            {
                let mut grants = state.inner.grants.lock().expect("lock grants");
                grants
                    .pending
                    .insert(flow_id.clone(), test_pending("client", now + APPROVAL_TTL));
            }
            let response = approve(
                State(state.clone()),
                RawForm(axum::body::Bytes::from(format!(
                    "flow_id={flow_id}&csrf=csrf&owner_code=wrong-owner-code"
                ))),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        {
            let mut grants = state.inner.grants.lock().expect("lock grants");
            grants.pending.insert(
                "locked-valid".into(),
                test_pending("client", now + APPROVAL_TTL),
            );
        }
        let locked = approve(
            State(state.clone()),
            RawForm(axum::body::Bytes::from_static(
                b"flow_id=locked-valid&csrf=csrf&owner_code=owner-code-123456",
            )),
        )
        .await;
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(locked.headers().contains_key(header::RETRY_AFTER));
    }
}
