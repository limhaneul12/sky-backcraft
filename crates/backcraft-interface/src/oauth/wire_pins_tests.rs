//! A digest pin of what OAuth clients discover; it names no crate path, so it
//! holds across a crate move. A change here is a client-visible change.

use super::OAuthState;
use sha2::{Digest as _, Sha256};
use std::fmt::Write as _;
use std::future::IntoFuture as _;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ISSUER: &str = "https://skybackcraft.store";
const OWNER_CODE: &str = "owner-code-1234567890";

/// The three metadata documents (issuer, endpoints, scopes, grant types) of
/// a research-only, a trading and a full-trading issuer.
const METADATA_DIGEST: &str = "5920a976c785df682906626d053ebf062c281a126d84cdbb403fdb203054db3f";

#[tokio::test]
async fn oauth_metadata_documents_are_pinned() -> TestResult {
    let mut documents = String::new();
    for state in [
        OAuthState::new(ISSUER, OWNER_CODE.into())?,
        OAuthState::new_with_trading_scopes(ISSUER, OWNER_CODE.into())?,
        OAuthState::new_with_full_trading_on_consent(ISSUER, OWNER_CODE.into())?,
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let stop = tokio_util::sync::CancellationToken::new();
        let server = tokio::spawn(
            axum::serve(listener, state.router())
                .with_graceful_shutdown(stop.clone().cancelled_owned())
                .into_future(),
        );
        let client = reqwest::Client::builder().no_proxy().build()?;
        for path in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
        ] {
            let response = client.get(format!("http://{address}{path}")).send().await?;
            let status = response.status().as_u16();
            writeln!(documents, "{path} {status} {}", response.text().await?)?;
        }
        stop.cancel();
        server.await??;
    }
    assert_eq!(
        format!("{:x}", Sha256::digest(documents.as_bytes())),
        METADATA_DIGEST,
        "{documents}"
    );
    Ok(())
}
