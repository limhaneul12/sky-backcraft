//! Operator approval for one trading-control command.
//!
//! A trading-control start or resume needs either the request token the
//! service was built with (tests only) or an operator approval. The approval is
//! a value, not a flag: only an [`OperatorApprovalIssuer`] makes one, and the
//! binary claims the process's only issuer at start-up and hands it to the
//! interface's verifier. That verifier issues an approval only after it has
//! checked its evidence on the request: the desktop listener's gate (Host and
//! the desktop bearer token) on the desktop exposure, or an OAuth grant with
//! `trading:control` on a server with remote trading enabled. No other code
//! holds the issuer, so no other handler can approve a command.

use crate::contracts::LabError;
#[cfg(not(any(test, feature = "test-support")))]
use std::sync::atomic::{AtomicBool, Ordering};

/// Which check the interface's verifier passed before it issued an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalEvidence {
    /// The request passed the desktop listener's Host and bearer-token gate
    /// and reached the desktop exposure.
    DesktopGate,
    /// The request carried an OAuth grant with `trading:control`, on a server
    /// with remote trading enabled.
    OAuthTradingControl,
}

/// One operator approval, consumed by the command it approves.
#[derive(Debug)]
pub struct OperatorApproval {
    evidence: ApprovalEvidence,
}

impl OperatorApproval {
    /// The check the verifier passed.
    #[must_use]
    pub const fn evidence(&self) -> ApprovalEvidence {
        self.evidence
    }
}

/// The only maker of [`OperatorApproval`]s in a production process.
#[derive(Debug)]
pub struct OperatorApprovalIssuer {
    _claimed: (),
}

#[cfg(not(any(test, feature = "test-support")))]
static ISSUER_CLAIMED: AtomicBool = AtomicBool::new(false);

impl OperatorApprovalIssuer {
    /// Claim the process's issuer. The binary claims it once at start-up,
    /// before any listener serves a request; a later claim is refused, so
    /// code that runs after start-up cannot obtain one. Test builds may claim
    /// one per test.
    ///
    /// # Errors
    ///
    /// [`LabError::Conflict`] when the issuer was already claimed.
    pub fn claim() -> Result<Self, LabError> {
        #[cfg(not(any(test, feature = "test-support")))]
        if ISSUER_CLAIMED.swap(true, Ordering::SeqCst) {
            return Err(LabError::Conflict(
                "the operator approval issuer was already claimed".into(),
            ));
        }
        Ok(Self { _claimed: () })
    }

    /// Issue one approval. Call only after the check `evidence` names passed.
    #[must_use]
    pub const fn approve(&self, evidence: ApprovalEvidence) -> OperatorApproval {
        OperatorApproval { evidence }
    }
}
