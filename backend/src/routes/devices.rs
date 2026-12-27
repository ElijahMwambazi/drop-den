use crate::{
    auth::{generate_session_token, hash_session_token, require_authenticated_device},
    db,
    models::{Device, RegisterDeviceRequest, RegisteredDevice},
    state::AppState,
};
use axum::{
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use std::{net::SocketAddr, time::Duration};
use uuid::Uuid;

pub async fn list_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Device>>, StatusCode> {
    require_authenticated_device(&state, &headers).await?;

    let devices = state.devices.read().await;
    Ok(Json(devices.values().cloned().collect()))
}

/// Why a registration was refused. `HostNotStarted` and `HostChanged` carry a
/// machine-readable `code` so the frontend can tell them apart from a wrong PIN.
pub enum RegisterError {
    Status(StatusCode),
    /// No host exists and this peer may not claim the role.
    HostNotStarted,
    /// The host state changed while the request was being processed.
    HostChanged,
}

impl From<StatusCode> for RegisterError {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl IntoResponse for RegisterError {
    fn into_response(self) -> Response {
        let (code, error) = match self {
            Self::Status(status) => return status.into_response(),
            Self::HostNotStarted => (
                "host_not_started",
                "The den has not been started by its host yet.",
            ),
            Self::HostChanged => (
                "host_changed",
                "The den changed while joining. Please try again.",
            ),
        };
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "code": code, "error": error })),
        )
            .into_response()
    }
}

/// What the request observed before committing. The commit re-checks all of it under the
/// membership lock.
enum Registration {
    /// No host existed and the peer is loopback: claim the host role.
    ClaimHost,
    /// A host existed: the PIN verified against exactly this hash while `host_id` was the host.
    /// The host's device id is its generation: a reset followed by a new claim gives a new id, so
    /// a join begun under the old host can never commit under the new one.
    JoinWithPin {
        host_id: String,
        verified_hash: String,
    },
}

pub async fn register_device(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    Json(input): Json<RegisterDeviceRequest>,
) -> Result<Json<RegisteredDevice>, RegisterError> {
    let peer_ip = peer.map(|ConnectInfo(address)| address.ip());
    let client_ip =
        crate::client_addr::effective_client_ip(peer_ip, &headers, state.trust_forwarded_for);
    let peer_key = client_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    if !state
        .rate_limiter
        .check(format!("pair:{peer_key}"), 12, Duration::from_secs(5 * 60))
        .await
    {
        return Err(StatusCode::TOO_MANY_REQUESTS.into());
    }
    let trimmed_name = input.name.trim();

    if trimmed_name.is_empty() || trimmed_name.chars().count() > 64 {
        return Err(StatusCode::BAD_REQUEST.into());
    }

    // Phase 1: decide using short-lived reads only. No lock is held across the Argon2
    // verification, because every authenticated request reads the host lock.
    let observed_host = state.host_device_id.read().await.clone();
    let registration = match observed_host {
        Some(host_id) => {
            let submitted_pin = input.join_pin.unwrap_or_default();
            let verified_hash = state.join_pin_hash.read().await.clone();
            verify_pin_off_runtime(
                &state,
                submitted_pin.trim().to_string(),
                verified_hash.clone(),
            )
            .await?;
            Registration::JoinWithPin {
                host_id,
                verified_hash,
            }
        }
        None if client_ip.map(|ip| ip.is_loopback()).unwrap_or(false) => Registration::ClaimHost,
        None => return Err(RegisterError::HostNotStarted),
    };

    // The replacement PIN is also an Argon2 hash, so compute it before committing.
    let rotated_pin = match registration {
        Registration::JoinWithPin { .. } => Some(new_join_pin().await?),
        Registration::ClaimHost => None,
    };

    let device = Device {
        id: Uuid::new_v4().to_string(),
        name: trimmed_name.to_string(),
        connected_at: Utc::now(),
    };
    let session_token = generate_session_token();
    let session_token_hash = hash_session_token(&session_token);

    state.pause_at(crate::test_hooks::Point::BeforeCommit).await;

    // Phase 2 runs in its own task. If the client disconnects and this handler is dropped, the
    // commit still finishes as a whole instead of stopping between the database and memory.
    let device = tokio::spawn(commit_registration(
        state.clone(),
        registration,
        device,
        session_token_hash,
        rotated_pin,
    ))
    .await
    .map_err(|error| {
        tracing::error!(error = %error, "registration commit task failed");
        RegisterError::Status(StatusCode::INTERNAL_SERVER_ERROR)
    })??;

    Ok(Json(RegisteredDevice {
        device,
        session_token,
    }))
}

/// Re-checks what phase 1 observed and commits the registration.
///
/// The membership lock keeps registration and the two resets from interleaving, so two first
/// registrations cannot both become host, a PIN cannot be spent twice, and a reset cannot leave a
/// late device or session behind. The device row and its host or PIN setting go to the database in
/// one transaction; memory and events change only after it commits.
async fn commit_registration(
    state: AppState,
    registration: Registration,
    device: Device,
    session_token_hash: String,
    rotated_pin: Option<(String, String)>,
) -> Result<Device, RegisterError> {
    let _membership = state.membership_lock.lock().await;

    let current_host = state.host_device_id.read().await.clone();
    match (&registration, &current_host) {
        (Registration::ClaimHost, None) => {}
        (Registration::ClaimHost, Some(_)) => return Err(RegisterError::HostChanged),
        (Registration::JoinWithPin { .. }, None) => return Err(RegisterError::HostNotStarted),
        (Registration::JoinWithPin { host_id, .. }, Some(current)) if host_id != current => {
            return Err(RegisterError::HostChanged);
        }
        (Registration::JoinWithPin { verified_hash, .. }, Some(_)) => {
            if *state.join_pin_hash.read().await != *verified_hash {
                // Another device used (and rotated) the PIN since it was verified.
                return Err(StatusCode::UNAUTHORIZED.into());
            }
        }
    }

    state.pause_at(crate::test_hooks::Point::InsideCommit).await;

    let (setting_key, setting_value) = match &rotated_pin {
        None => ("host_device_id", device.id.as_str()),
        Some((_, new_hash)) => ("join_pin_hash", new_hash.as_str()),
    };
    db::insert_device_with_setting(
        &state.db,
        &device,
        &session_token_hash,
        setting_key,
        setting_value,
    )
    .await
    .map_err(|error| {
        tracing::error!(error = %error, "failed to persist registered device");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    state
        .pause_at(crate::test_hooks::Point::AfterDbCommit)
        .await;

    // Memory changes only after the database committed, and nothing below can fail.
    state
        .devices
        .write()
        .await
        .insert(device.id.clone(), device.clone());
    state
        .sessions
        .write()
        .await
        .insert(session_token_hash, device.id.clone());
    match rotated_pin {
        None => *state.host_device_id.write().await = Some(device.id.clone()),
        Some((new_pin, new_hash)) => {
            *state.join_pin.write().await = new_pin;
            *state.join_pin_hash.write().await = new_hash;
        }
    }

    state.broadcast_all("device_registered", &device);
    Ok(device)
}

async fn verify_pin_off_runtime(
    state: &AppState,
    pin: String,
    hash: String,
) -> Result<(), RegisterError> {
    state
        .pause_at(crate::test_hooks::Point::PinVerification)
        .await;

    let is_valid = tokio::task::spawn_blocking(move || db::verify_join_pin(&pin, &hash))
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "join pin verification task failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .map_err(|error| {
            tracing::error!(error = %error, "failed to verify join pin");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    if is_valid {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED.into())
    }
}

async fn new_join_pin() -> Result<(String, String), StatusCode> {
    tokio::task::spawn_blocking(|| {
        let pin = db::generate_join_pin();
        db::hash_join_pin(&pin).map(|hash| (pin, hash))
    })
    .await
    .map_err(|error| {
        tracing::error!(error = %error, "join pin hashing task failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .map_err(|error| {
        tracing::error!(error = %error, "failed to hash rotated join pin");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

pub async fn remove_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    let requester = require_authenticated_device(&state, &headers).await?;
    let host_device_id = state.host_device_id.read().await.clone();
    let requester_is_host = requester.is_host;
    let removing_self = requester.id == device_id;

    if !requester_is_host && !removing_self {
        return Err(StatusCode::FORBIDDEN);
    }

    if host_device_id.as_deref() == Some(device_id.as_str()) {
        return Err(StatusCode::BAD_REQUEST);
    }

    remove_transfers_targeted_to(&state, &device_id).await?;

    db::delete_device(&state.db, &device_id)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, device_id = %device_id, "failed to delete device from sqlite");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    detach_sender_metadata(&state, &device_id).await;

    let removed = state.devices.write().await.remove(&device_id);

    if let Some(device) = removed {
        state
            .sessions
            .write()
            .await
            .retain(|_, active_device_id| active_device_id != &device_id);
        state
            .download_tickets
            .write()
            .await
            .retain(|_, ticket| ticket.device_id != device_id);
        state.broadcast_and_disconnect("device_removed", &device, [device_id]);

        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub async fn reset_host_identity(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    let requester = require_authenticated_device(&state, &headers).await?;
    let requesting_device_id = requester.id;

    // A registration commit and a reset never run at the same time. Re-check the host under the
    // lock: it may have been replaced since the request was authenticated.
    let _membership = state.membership_lock.lock().await;
    let host_device_id = state.host_device_id.read().await.clone();

    if host_device_id.as_deref() != Some(requesting_device_id.as_str()) {
        return Err(StatusCode::FORBIDDEN);
    }

    remove_transfers_targeted_to(&state, &requesting_device_id).await?;

    db::release_host_device(&state.db, &requesting_device_id)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "failed to reset host device");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    detach_sender_metadata(&state, &requesting_device_id).await;

    *state.host_device_id.write().await = None;
    state.devices.write().await.remove(&requesting_device_id);
    state
        .sessions
        .write()
        .await
        .retain(|_, device_id| device_id != &requesting_device_id);
    state
        .download_tickets
        .write()
        .await
        .retain(|_, ticket| ticket.device_id != requesting_device_id);
    state.broadcast_to_and_disconnect(
        "session_revoked",
        &serde_json::json!({}),
        [requesting_device_id],
    );
    state.broadcast_all("host_reset", &serde_json::json!({}));

    Ok(StatusCode::NO_CONTENT)
}

pub async fn reset_desktop_data(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    if !state.desktop_mode || !peer.ip().is_loopback() {
        return Err(StatusCode::FORBIDDEN);
    }

    let requester = require_authenticated_device(&state, &headers).await?;
    if !requester.is_host {
        return Err(StatusCode::FORBIDDEN);
    }

    let new_pin = db::generate_join_pin();
    let new_pin_hash = db::hash_join_pin(&new_pin).map_err(|error| {
        tracing::error!(error = %error, "failed to hash join pin during desktop reset");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    state.pause_at(crate::test_hooks::Point::ResetHashed).await;

    // Same exclusion as a host reset: no registration may commit between the database wipe and
    // the memory wipe. Re-check the requester under the lock.
    let _membership = state.membership_lock.lock().await;
    if state.host_device_id.read().await.as_deref() != Some(requester.id.as_str()) {
        return Err(StatusCode::FORBIDDEN);
    }

    db::reset_all_data(&state.db, &new_pin_hash)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "failed to reset desktop data");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let removed_transfers = state
        .transfers
        .write()
        .await
        .drain()
        .map(|(_, transfer)| transfer)
        .collect::<Vec<_>>();

    state.messages.write().await.clear();
    state.devices.write().await.clear();
    state.sessions.write().await.clear();
    state.download_tickets.write().await.clear();
    *state.host_device_id.write().await = None;
    *state.join_pin.write().await = new_pin;
    *state.join_pin_hash.write().await = new_pin_hash;

    for transfer in removed_transfers {
        super::transfers::remove_transfer_files(&state.storage, &transfer).await;
    }

    state.broadcast_and_disconnect("desktop_reset", &serde_json::json!({}), std::iter::empty());

    Ok(StatusCode::NO_CONTENT)
}

async fn remove_transfers_targeted_to(state: &AppState, device_id: &str) -> Result<(), StatusCode> {
    let targeted = state
        .transfers
        .read()
        .await
        .values()
        .filter(|transfer| transfer.target_device_id.as_deref() == Some(device_id))
        .cloned()
        .collect::<Vec<_>>();

    for transfer in targeted {
        db::delete_transfer(&state.db, &transfer.id)
            .await
            .map_err(|error| {
                tracing::error!(
                    error = %error,
                    transfer_id = %transfer.id,
                    "failed to remove transfer for a revoked recipient"
                );
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        state.transfers.write().await.remove(&transfer.id);
        super::transfers::remove_transfer_files(&state.storage, &transfer).await;

        let host_id = state.host_device_id.read().await.clone();
        let audience = [
            host_id,
            transfer.sender_device_id.clone(),
            transfer.target_device_id.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<std::collections::HashSet<_>>();
        state.broadcast_to("transfer_deleted", &transfer, audience);
    }

    Ok(())
}

async fn detach_sender_metadata(state: &AppState, device_id: &str) {
    for transfer in state.transfers.write().await.values_mut() {
        if transfer.sender_device_id.as_deref() == Some(device_id) {
            transfer.sender_device_id = None;
        }
    }
    for message in state.messages.write().await.iter_mut() {
        if message.sender_device_id.as_deref() == Some(device_id) {
            message.sender_device_id = None;
        }
    }
}
