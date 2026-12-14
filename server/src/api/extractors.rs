//! Custom Axum extractors for authentication
//!
//! These extractors retrieve authentication info from request extensions,
//! which are populated by the authentication middleware.

use crate::{
    api::middleware::{ClientInfo, InboxAuth},
    error::AppError,
};

/// Extractor for device API key authentication
///
/// Retrieves ClientInfo (client_id + user_id) from request extensions.
/// Used for sync and inbox management endpoints that require device authentication.
pub struct AuthClient(pub ClientInfo);

impl<S> axum::extract::FromRequestParts<S> for AuthClient
where
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<ClientInfo>()
            .cloned()
            .map(AuthClient)
            .ok_or(AppError::Unauthorized)
    }
}

/// Extractor for inbox token authentication (limited scope)
///
/// Retrieves InboxAuth (user_id only) from request extensions.
/// Used for inbox submission endpoint which uses a separate, limited-scope token.
pub struct InboxAuthUser(pub InboxAuth);

impl<S> axum::extract::FromRequestParts<S> for InboxAuthUser
where
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<InboxAuth>()
            .cloned()
            .map(InboxAuthUser)
            .ok_or(AppError::Unauthorized)
    }
}

/// The address the connection came from, when there is one. A request that didn't
/// come through the listener (a test calling the router directly) has none.
pub struct PeerAddr(pub Option<std::net::IpAddr>);

impl<S> axum::extract::FromRequestParts<S> for PeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(PeerAddr(peer_ip(&parts.extensions)))
    }
}

/// The peer address the listener recorded for a request.
pub fn peer_ip(extensions: &axum::http::Extensions) -> Option<std::net::IpAddr> {
    extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(address)| address.ip())
}

/// A JSON body that may be missing. Anything that isn't a readable `T` (no body,
/// no JSON content type, the wrong shape) is `None`, never a rejection, which is
/// what `Option<Json<T>>` meant before axum 0.8.
pub struct MaybeJson<T>(pub Option<T>);

impl<S, T> axum::extract::FromRequest<S> for MaybeJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = std::convert::Infallible;

    async fn from_request(request: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let body = axum::Json::<T>::from_request(request, state).await;
        Ok(MaybeJson(body.ok().map(|axum::Json(value)| value)))
    }
}
