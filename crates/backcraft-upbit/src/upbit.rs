//! Upbit Exchange Integration Module.
//!
//! Submodules:
//! - [`auth`]: Secure credential management, `.env` loading, JWT generation, host allowlist.
//! - [`client`]: Typed private client for read-only accounts/orders and official test orders.
//! - [`preview`]: Order preview engine with tick rules, minimum notional, fees, and intent digests.
//! - [`risk`]: Independent risk guard with emergency stop and volume/frequency ceilings.
//! - [`execution`]: Explicit default-off live execution policy and order gate.
//! - [`reconciliation`]: Order state reconciliation.
//! - [`realtime`]: Bounded authenticated account/order observations and recovery fence.

pub mod auth;
pub mod client;
pub mod control;
pub mod execution;
pub mod live_order_control;
pub mod preview;
pub mod realtime;
pub mod reconciliation;
pub mod risk;

#[cfg(test)]
mod tests;

use auth::{UpbitCredentials, explicit_configuration_present};
use client::{ClientError, UpbitPrivateClient};
use execution::{LiveExecutionPolicy, LiveOrderSendGate};
use live_order_control::LiveOrderSendController;
use risk::{RiskConfig, RiskGuard, RiskGuardController};
use std::path::Path;
use std::sync::Arc;

/// Unified Upbit Exchange Service managing credentials, client, and risk gates.
#[derive(Clone)]
pub struct UpbitExchangeService {
    client: UpbitPrivateClient,
    risk_guard: RiskGuard,
}

/// The control capabilities of one [`UpbitExchangeService`]: the controller of
/// its risk guard and, when it was built with one, of its live-order send gate.
///
/// Every exchange constructor returns this once, next to the service, and no
/// accessor of the service produces it. Process start-up hands it to the
/// trading-control and live-order control services. Cloning shares the same
/// two controllers; it never creates another.
#[derive(Clone)]
pub struct ExchangeControllers {
    risk: Arc<RiskGuardController>,
    send: Option<Arc<LiveOrderSendController>>,
}

impl ExchangeControllers {
    /// Controller of the exchange's risk guard.
    #[must_use]
    pub fn risk(&self) -> Arc<RiskGuardController> {
        Arc::clone(&self.risk)
    }

    /// Controller of the exchange's live-order send gate, if it has one.
    #[must_use]
    pub fn send(&self) -> Option<Arc<LiveOrderSendController>> {
        self.send.clone()
    }
}

impl UpbitExchangeService {
    /// Construct the managed desktop's private exchange from one pipe frame,
    /// never consulting CLI credentials or falling back to a mock client.
    ///
    /// # Errors
    /// Rejects any failed or malformed read and HTTP client construction failure.
    pub fn init_from_desktop_pipe(
        pipe: impl std::io::Read,
        control_policy: Option<LiveExecutionPolicy>,
    ) -> Result<(Self, ExchangeControllers, auth::DesktopCredentialBinding), ClientError> {
        let (credentials, binding) =
            UpbitCredentials::read_desktop_pipe(pipe).map_err(ClientError::Auth)?;
        let (exchange, controllers) = Self::from_credentials(credentials, control_policy)?;
        Ok((exchange, controllers, binding))
    }

    fn from_credentials(
        credentials: UpbitCredentials,
        control_policy: Option<LiveExecutionPolicy>,
    ) -> Result<(Self, ExchangeControllers), ClientError> {
        let Some(policy) = control_policy else {
            return Ok(Self::from_client(
                UpbitPrivateClient::new_live(credentials)?,
                None,
            ));
        };
        let (send_gate, send_control) = LiveOrderSendGate::new_disabled();
        Ok(Self::from_client(
            UpbitPrivateClient::new_live_with_policy_and_send_gate(credentials, policy, send_gate)?,
            Some(send_control),
        ))
    }

    /// Initialize the exchange service, attempting to load credentials from the environment or `.env`.
    /// Falls back to Mock mode if credentials are not configured.
    ///
    /// # Errors
    /// Rejects malformed explicit credentials, unreadable configured files, or
    /// failure to construct the authenticated HTTP client.
    pub fn init_from_env_or_mock(
        optional_root: Option<&Path>,
    ) -> Result<(Self, ExchangeControllers), ClientError> {
        let client = match UpbitCredentials::load_from_env_or_file(optional_root) {
            Ok(credentials) => {
                let client = UpbitPrivateClient::new_live(credentials)?;
                tracing::info!("UpbitPrivateClient initialized in LIVE HTTP READ mode");
                client
            }
            Err(auth::AuthError::MissingCredentials(_)) if !explicit_configuration_present() => {
                tracing::info!("Upbit credentials are absent; using explicit MOCK read mode");
                UpbitPrivateClient::new_mock()
            }
            Err(error) => return Err(ClientError::Auth(error)),
        };

        Ok(Self::from_client(client, None))
    }

    /// Initialize an authenticated private service for reads only. Unlike the
    /// default constructor, this path never falls back to MOCK when
    /// credentials are absent or invalid. The client has no send gate and its
    /// execution policy is fixed to `Disabled`, so it cannot submit orders.
    ///
    /// # Errors
    /// Rejects missing/malformed credentials, unreadable configured files, or
    /// failure to construct the authenticated HTTP client.
    pub fn init_from_env_read_only(
        optional_root: Option<&Path>,
    ) -> Result<(Self, ExchangeControllers), ClientError> {
        let credentials =
            UpbitCredentials::load_from_env_or_file(optional_root).map_err(ClientError::Auth)?;
        Self::from_credentials(credentials, None)
    }

    /// Initialize runtime control with required LIVE credentials, without reading
    /// a `.env` from the invoking working directory.
    ///
    /// # Errors
    /// Rejects absent or invalid credentials and HTTP client construction failures.
    pub fn init_from_env_with_policy_and_send_gate(
        optional_root: Option<&Path>,
        policy: LiveExecutionPolicy,
    ) -> Result<(Self, ExchangeControllers), ClientError> {
        let credentials = UpbitCredentials::load_from_env_or_root_file(optional_root)
            .map_err(ClientError::Auth)?;
        Self::from_credentials(credentials, Some(policy))
    }

    /// Initialize managed control as LIVE when configured, otherwise MOCK. The
    /// invoking working directory is never searched for credential files.
    ///
    /// # Errors
    /// Rejects malformed explicit credentials or HTTP client construction failures.
    pub fn init_from_env_or_mock_with_policy_and_send_gate(
        optional_root: Option<&Path>,
        policy: LiveExecutionPolicy,
    ) -> Result<(Self, ExchangeControllers), ClientError> {
        let (send_gate, send_control) = LiveOrderSendGate::new_disabled();
        let client = match UpbitCredentials::load_from_env_or_root_file(optional_root) {
            Ok(credentials) => UpbitPrivateClient::new_live_with_policy_and_send_gate(
                credentials,
                policy,
                send_gate,
            )?,
            Err(auth::AuthError::MissingCredentials(_))
                if !explicit_configuration_present()
                    && !optional_root.is_some_and(|root| root.join(".env").exists()) =>
            {
                tracing::info!("Upbit credentials are absent; using MOCK runtime-control mode");
                UpbitPrivateClient::new_mock_with_policy_and_send_gate(policy, send_gate)
            }
            Err(error) => return Err(ClientError::Auth(error)),
        };
        Ok(Self::from_client(client, Some(send_control)))
    }

    /// Construct an isolated credential-free MOCK service with its own send gate.
    #[must_use]
    pub fn new_mock_with_policy_and_send_gate(
        policy: LiveExecutionPolicy,
    ) -> (Self, ExchangeControllers) {
        let (send_gate, send_control) = LiveOrderSendGate::new_disabled();
        Self::from_client(
            UpbitPrivateClient::new_mock_with_policy_and_send_gate(policy, send_gate),
            Some(send_control),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn new_mock() -> (Self, ExchangeControllers) {
        Self::credential_free_mock()
    }

    /// Construct a credential-free mock projection: the CLI lane, Local `/mcp`, OAuth `/mcp`
    /// without remote trading, and a desktop server whose Upbit source is disabled.
    #[must_use]
    pub fn credential_free_mock() -> (Self, ExchangeControllers) {
        Self::from_client(UpbitPrivateClient::new_mock(), None)
    }

    fn from_client(
        client: UpbitPrivateClient,
        send_control: Option<LiveOrderSendController>,
    ) -> (Self, ExchangeControllers) {
        let (risk_guard, risk_control) = RiskGuard::new(RiskConfig::default());
        let controllers = ExchangeControllers {
            risk: Arc::new(risk_control),
            send: send_control.map(Arc::new),
        };
        (Self { client, risk_guard }, controllers)
    }

    /// A service around a test client; `send_control` controls the gate the
    /// client was built with, if any.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn from_fixture_client(
        client: UpbitPrivateClient,
        send_control: Option<LiveOrderSendController>,
    ) -> (Self, ExchangeControllers) {
        Self::from_client(client, send_control)
    }

    /// Access the underlying private client.
    #[must_use]
    pub fn client(&self) -> &UpbitPrivateClient {
        &self.client
    }

    /// Access the risk guard.
    #[must_use]
    pub fn risk_guard(&self) -> &RiskGuard {
        &self.risk_guard
    }

    /// Stable source classification for private read projections.
    #[must_use]
    pub fn exchange_read_mode(&self) -> control::ExchangeReadMode {
        if self.client.is_live() {
            control::ExchangeReadMode::LiveRead
        } else {
            control::ExchangeReadMode::Mock
        }
    }

    /// Return the immutable policy shared by private reads, control, and jobs.
    #[must_use]
    pub const fn live_execution_policy(&self) -> LiveExecutionPolicy {
        self.client.live_execution_policy()
    }

    #[must_use]
    pub fn live_order_send_gate(&self) -> Option<LiveOrderSendGate> {
        self.client.live_order_send_gate()
    }

    #[must_use]
    pub fn live_trading_enabled(&self) -> bool {
        self.client.live_trading_enabled()
    }
}
