//! Desktop-only operator commands: clear the emergency latch, and release a
//! stopped LIVE session's position claim after a sale outside the app.
//!
//! They are routes of the desktop UI router only, not MCP tools, so no MCP
//! exposure (OAuth, bearer, local, CLI) lists or serves them. Each one issues
//! an operator approval only for a request the desktop gate attested.

use super::{DesktopApiState, error_response, json_response, lab_error_response};
use crate::contracts::{AutomationPositionReleaseRequest, LabError};
use crate::mcp::DesktopGateAttestation;
use axum::{Extension, body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_runtime::control_services::OperatorApproval;
use backcraft_upbit::upbit::control::EmergencyStopClearRequest;

fn approval(
    state: &DesktopApiState,
    gate: Option<Extension<DesktopGateAttestation>>,
) -> Option<OperatorApproval> {
    gate.and(state.approval.as_ref())
        .map(|issuer| issuer.approve())
}

fn invalid_payload(route: &str, error: &serde_json::Error) -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        "INVALID_REQUEST",
        &format!("invalid {route} payload: {error}"),
    )
}

fn approval_required() -> Response {
    error_response(
        StatusCode::FORBIDDEN,
        "OPERATOR_APPROVAL_REQUIRED",
        "this operator command is accepted only from the desktop app",
    )
}

fn unavailable() -> Response {
    error_response(
        StatusCode::CONFLICT,
        "CONFLICT",
        "the trading runtime is not attached to this desktop router",
    )
}

/// A refusal keeps its stable reason code so the desktop can name the cause.
fn command_error(error: &LabError) -> Response {
    let Some(reason_code) = error.actionable_hint().reason_code else {
        return lab_error_response(error);
    };
    let status = lab_error_response(error).status();
    json_response(
        status,
        &serde_json::json!({
            "error": {
                "category": "REFUSED",
                "message": error.to_string(),
                "reason_code": reason_code,
            }
        }),
    )
}

pub(super) async fn emergency_stop_clear(
    State(state): State<DesktopApiState>,
    gate: Option<Extension<DesktopGateAttestation>>,
    body: Bytes,
) -> Response {
    let Some(approval) = approval(&state, gate) else {
        return approval_required();
    };
    let request: EmergencyStopClearRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return invalid_payload("emergency-stop-clear", &error),
    };
    let Some(trading_control) = &state.trading_control else {
        return unavailable();
    };
    match trading_control
        .clear_emergency_stop(request, approval)
        .await
    {
        Ok(response) => json_response(StatusCode::OK, &response),
        Err(error) => command_error(&error),
    }
}

pub(super) async fn position_release(
    State(state): State<DesktopApiState>,
    gate: Option<Extension<DesktopGateAttestation>>,
    body: Bytes,
) -> Response {
    let Some(approval) = approval(&state, gate) else {
        return approval_required();
    };
    let request: AutomationPositionReleaseRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(error) => return invalid_payload("position-release", &error),
    };
    let Some(jobs) = &state.jobs else {
        return unavailable();
    };
    match jobs.release_session_position(request, approval).await {
        Ok(release) => json_response(StatusCode::OK, &release),
        Err(error) => command_error(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::super::build_router;
    use super::DesktopApiState;
    use crate::contracts::AutomationSessionWrite;
    use crate::mcp::DesktopGateAttestation;
    use axum::http::StatusCode;
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::control::TradingControlRequest;

    const ROUTES: [&str; 2] = [
        "/desktop/ui/emergency-stop-clear",
        "/desktop/ui/position-release",
    ];

    async fn post_status(app: axum::Router, route: &str) -> StatusCode {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let response = reqwest::Client::new()
            .post(format!("http://{address}{route}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("send");
        server.abort();
        StatusCode::from_u16(response.status().as_u16()).expect("status")
    }

    #[tokio::test]
    async fn only_a_gate_attested_desktop_request_reaches_the_operator_commands() {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-desktop-operator-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("root");
        let owner = DatabaseOwner::open(root.clone()).expect("owner");
        let issuer =
            backcraft_runtime::control_services::OperatorApprovalIssuer::claim().expect("issuer");
        let app = build_router(DesktopApiState {
            database: owner.handle(),
            oauth: None,
            jobs: None,
            trading_control: None,
            live_order_control: None,
            exchange: None,
            approval: Some(std::sync::Arc::new(issuer)),
        });
        let attested = app.clone().layer(axum::middleware::from_fn(
            |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
                request
                    .extensions_mut()
                    .insert(DesktopGateAttestation::after_gate_checks());
                next.run(request).await
            },
        ));
        for route in ROUTES {
            // Without the desktop gate's attestation no approval is issued.
            assert_eq!(post_status(app.clone(), route).await, StatusCode::FORBIDDEN);
            // With it the command passes approval; the empty payload is then refused.
            assert_eq!(
                post_status(attested.clone(), route).await,
                StatusCode::BAD_REQUEST
            );
        }
        // No MCP tool accepts either command: neither is an MCP action.
        assert!(
            serde_json::from_value::<TradingControlRequest>(serde_json::json!({
                "action": "clear_emergency_stop", "request_id": "r", "expected_sequence": 1
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AutomationSessionWrite>(serde_json::json!({
                "action": "release_position", "request_id": "r", "session_id": "s"
            }))
            .is_err()
        );
        drop(owner);
        let _ignored = std::fs::remove_dir_all(root);
    }
}
