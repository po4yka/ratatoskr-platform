//! Turning a presented credential into a principal.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::response::Response;
use http::request::Parts;
use platform_core::FailureKind;
use platform_identity::{DeviceKind, SecretDigest, SessionKind};
use uuid::Uuid;

use crate::ApiState;

/// Who is making the request.
///
/// Carries the identifiers a handler needs and nothing else. In particular it carries no credential:
/// once authentication is done the credential has no further use, and a handler that cannot reach it
/// cannot log it.
#[derive(Debug, Clone, Copy)]
pub struct Principal {
    /// The internal user.
    pub user_id: Uuid,
    /// The session that authenticated.
    pub session_id: Uuid,
    /// The registered device, present only for a device credential.
    pub device_id: Option<Uuid>,
    /// How that session was established.
    pub kind: SessionKind,
}

/// Marks a request of a `deploy` route (workspace spec `site-route-classes`). The site dispatcher
/// inserts it before it authenticates the caller, and a `site_deployer` session authenticates only
/// on a request that carries it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DeployRoute;

/// The one site of the authenticated `site_deployer` device. The extractor inserts it on a
/// `deploy` route, the guard compares it with the site of the path, and the proxy mints it into
/// the claims.
#[derive(Debug, Clone)]
pub(crate) struct DeployerSite(pub(crate) String);

impl FromRequestParts<Arc<ApiState>> for Principal {
    type Rejection = Response;

    /// Authenticate, or refuse.
    ///
    /// Every refusal is the same [`FailureKind::Unauthenticated`]: a missing header, a malformed
    /// one, an unknown credential, a revoked session, an expired session and a session for another
    /// audience must be indistinguishable from outside, or the difference is an oracle
    /// (`ARCHITECTURE.md` S15). The one other refusal is a forged unsafe request with the browser
    /// cookie, which is forbidden before the credential is looked at (ADR-0018).
    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ApiState>,
    ) -> Result<Self, Self::Rejection> {
        let refuse = || platform_http::reject(FailureKind::Unauthenticated);

        // A bearer client sends the header and a browser the cookie. The audiences differ, so
        // neither credential authenticates in the place of the other.
        let (presented, audience) = match crate::browser_sessions::credential(state, parts)? {
            Some(cookie) => (
                cookie,
                platform_identity::browser::browser_audience(&state.audience),
            ),
            None => match platform_identity::bearer(&parts.headers) {
                Some(bearer) => (bearer, state.audience.clone()),
                None => return Err(refuse()),
            },
        };

        let session = platform_identity::session::authenticate(
            state.database.pool(),
            presented,
            &audience,
            jiff::Timestamp::now(),
        )
        .await
        .map_err(|error| {
            // A database failure is not an authentication failure, and must not be reported as one:
            // telling a caller "unauthenticated" when the database is down sends them to rotate a
            // credential that was never the problem.
            tracing::error!(%error, "authentication could not be completed");
            platform_http::reject(FailureKind::RequestTimeout)
        })?;

        let Some(session) = session else {
            return Err(refuse());
        };
        if let Some(device_id) = session.device_id {
            deployer_site(state, parts, device_id, session.user_id).await?;
        }

        // After authentication, because until then there is no actor to charge. Behind a tunnel
        // that adds its own headers there is no client identity a process may trust
        // (`ARCHITECTURE.md` S15), so a limit applied earlier would be a limit on the tunnel.
        //
        // Here rather than in each handler: this extractor runs on every authenticated route, so one
        // check covers the surface and the next route added is covered by construction.
        if !state
            .actor_limit
            .admit(session.user_id, jiff::Timestamp::now())
        {
            return Err(platform_http::reject(FailureKind::RateLimited));
        }

        // Liveness, best-effort and throttled to one write per interval per session (ADR-0016).
        // It runs AFTER admission because it exists to make admitted traffic visible; a failure
        // here is logged and never fails a request authentication already allowed.
        let touched = platform_identity::session::touch_last_seen(
            state.database.pool(),
            session.session_id,
            session.device_id,
            jiff::Timestamp::now(),
            LAST_SEEN_INTERVAL,
        )
        .await;
        if let Err(error) = touched {
            tracing::debug!(%error, "the liveness touch could not be written");
        }

        Ok(Self {
            user_id: session.user_id,
            session_id: session.session_id,
            device_id: session.device_id,
            kind: session.kind,
        })
    }
}

/// The rule of a `site_deployer` session: it authenticates only on a `deploy` route, and there
/// the site of its device goes into the request as [`DeployerSite`]. A session of any other device
/// passes unchanged.
async fn deployer_site(
    state: &ApiState,
    parts: &mut Parts,
    device_id: Uuid,
    user_id: Uuid,
) -> Result<(), Response> {
    let device = platform_identity::device::find_device(state.database.pool(), device_id)
        .await
        .map_err(|error| {
            tracing::error!(%error, "the device of a session could not be read");
            platform_http::reject(FailureKind::RequestTimeout)
        })?;
    // A session whose device cannot be read is not a principal.
    let Some(device) = device else {
        return Err(platform_http::reject(FailureKind::Unauthenticated));
    };
    if device.kind != DeviceKind::SiteDeployer {
        return Ok(());
    }
    match device.site_id {
        Some(site)
            if device.user_id == user_id
                && device.is_active()
                && parts.extensions.get::<DeployRoute>().is_some() =>
        {
            parts.extensions.insert(DeployerSite(site));
            Ok(())
        }
        _ => Err(platform_http::reject(FailureKind::Forbidden)),
    }
}

/// How often an authenticated session's last-seen instant may move. One write per minute per
/// active session is the worst case on the single host, and no settings page reads it finer.
const LAST_SEEN_INTERVAL: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

/// Hash a credential the same way authentication does.
///
/// Public so a session can be minted with a digest that will later match. It is
/// [`SecretDigest::of`] under a name that says what it is for at the call site; there is still one
/// implementation.
#[must_use]
pub fn credential_digest(credential: &str) -> SecretDigest {
    SecretDigest::of(credential)
}
