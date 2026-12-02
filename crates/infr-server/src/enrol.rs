//! Enrolment: how an agent comes to hold a certificate, and keeps holding one.
//!
//! The operator asks the server for a join token and gives it to the agent. The token carries
//! the fingerprint of the server's authority, so the agent can know the server before it says
//! anything to it. The agent makes a key, which never leaves the host, and sends the token
//! with a request signed by that key. The server answers with a certificate saying which
//! producer the agent is. A token is spent by its first use.
//!
//! A certificate has a short life. The agent asks for the next one over a connection the
//! current one authenticates. If it was off for longer than that life, it enrols again with a
//! new token, and is the same producer only if it still has the key it first enrolled with.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{StatusCode, request::Parts};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use infr_model::v2::Id128;
use serde::Deserialize;
use serde_json::json;

use crate::gateway::Identity;
use crate::pki::{Authority, Issued, fingerprint, random_bytes};
use crate::store::{Bound, Registry, StoreError};

const TOKEN_PREFIX: &str = "infr1";

struct Enrolment<S> {
    registry: Arc<S>,
    authority: Arc<Authority>,
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Makes a join token for one agent of this tenant, good for `life`. Only its hash is kept.
pub async fn new_token<R: Registry>(registry: &R, authority: &Authority, tenant: &str, life: Duration) -> Result<String, StoreError> {
    let secret = random_bytes::<32>().map_err(|e| StoreError::Unavailable(e.to_string()))?;
    let secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    registry.token_add(tenant, &fingerprint(secret.as_bytes()), now_s() + life.as_secs()).await?;
    Ok(format!("{TOKEN_PREFIX}-{secret}-{}", authority.fingerprint()))
}

pub fn router<S: Registry>(registry: Arc<S>, authority: Arc<Authority>) -> Router {
    let state = Arc::new(Enrolment { registry, authority });
    Router::new().route("/v1/ca", get(ca::<S>)).route("/v1/enrol", post(enrol::<S>)).route("/v1/renew", post(renew::<S>)).with_state(state)
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "error": why }))).into_response()
}

fn not_now(e: StoreError) -> Response {
    let StoreError::Unavailable(why) = e;
    refuse(StatusCode::SERVICE_UNAVAILABLE, &why)
}

fn issued(enrolment: &Enrolment<impl Registry>, issued: &Issued) -> Response {
    // The server's clock with the certificate's dates, so that an agent whose clock is off still knows how long it has.
    Json(json!({ "certificate": issued.certificate, "ca": enrolment.authority.ca_pem(), "now": now_s(), "not_before": issued.not_before_s, "not_after": issued.not_after_s })).into_response()
}

async fn ca<S: Registry>(State(enrolment): State<Arc<Enrolment<S>>>) -> Response {
    enrolment.authority.ca_pem().to_string().into_response()
}

#[derive(Deserialize)]
struct EnrolRequest {
    token: String,
    producer: String,
    request: String,
}

async fn enrol<S: Registry>(State(enrolment): State<Arc<Enrolment<S>>>, Json(asked): Json<EnrolRequest>) -> Response {
    let Some(producer) = Some(&asked.producer).filter(|p| p.len() == 32).and_then(|p| u128::from_str_radix(p, 16).ok()).map(Id128) else {
        return refuse(StatusCode::BAD_REQUEST, "the producer is not an identifier");
    };
    // Checked before the token is spent: a broken request must not cost the operator a token.
    if enrolment.authority.key_hash(&asked.request).is_err() {
        return refuse(StatusCode::BAD_REQUEST, "the request for a certificate is not one, or is not signed by its own key");
    }
    let secret = asked.token.strip_prefix(TOKEN_PREFIX).and_then(|rest| rest.strip_prefix('-')).and_then(|rest| rest.split('-').next()).unwrap_or_default();
    let tenant = match enrolment.registry.token_take(&fingerprint(secret.as_bytes()), now_s()).await {
        Ok(Some(tenant)) => tenant,
        Ok(None) => return refuse(StatusCode::UNAUTHORIZED, "the join token is not known, is spent, or is past its time"),
        Err(e) => return not_now(e),
    };
    let Ok(certificate) = enrolment.authority.issue_agent(&asked.request, &tenant, producer, SystemTime::now()) else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "the certificate could not be made");
    };
    match enrolment.registry.producer_bind(&tenant, producer, &certificate.key_hash, certificate.not_after_s).await {
        Ok(Bound::Enrolled) => issued(&enrolment, &certificate),
        Ok(Bound::OtherKey) => refuse(StatusCode::CONFLICT, "this producer is enrolled with another key. An agent that lost its key enrols as a new producer"),
        Err(e) => not_now(e),
    }
}

#[derive(Deserialize)]
struct RenewRequest {
    request: String,
}

async fn renew<S: Registry>(State(enrolment): State<Arc<Enrolment<S>>>, parts: Parts, Json(asked): Json<RenewRequest>) -> Response {
    let Some(identity) = parts.extensions.get::<Identity>().cloned() else { return refuse(StatusCode::UNAUTHORIZED, "the connection is not an enrolled agent's") };
    let Ok(key) = enrolment.authority.key_hash(&asked.request) else {
        return refuse(StatusCode::BAD_REQUEST, "the request for a certificate is not one, or is not signed by its own key");
    };
    match enrolment.registry.producer_key(&identity.tenant, identity.producer).await {
        Ok(Some(enrolled)) if enrolled == key => {}
        Ok(Some(_)) => return refuse(StatusCode::CONFLICT, "this producer is enrolled with another key"),
        // Removed from the registry: its certificate is let run out.
        Ok(None) => return refuse(StatusCode::FORBIDDEN, "this producer is not enrolled"),
        Err(e) => return not_now(e),
    }
    let Ok(certificate) = enrolment.authority.issue_agent(&asked.request, &identity.tenant, identity.producer, SystemTime::now()) else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "the certificate could not be made");
    };
    match enrolment.registry.producer_bind(&identity.tenant, identity.producer, &certificate.key_hash, certificate.not_after_s).await {
        Ok(Bound::Enrolled) => issued(&enrolment, &certificate),
        Ok(Bound::OtherKey) => refuse(StatusCode::CONFLICT, "this producer is enrolled with another key"),
        Err(e) => not_now(e),
    }
}
