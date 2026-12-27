mod auth;
mod cleanup;
mod client_addr;
mod db;
mod models;
mod rate_limit;
mod routes;
mod settings;
mod state;
mod storage;
mod test_hooks;
mod transfer_policy;
mod ws;

use axum::{
    extract::DefaultBodyLimit,
    http::{request::Parts, HeaderValue, Method},
    routing::get,
    Router,
};
use routes::{config, devices, health, messages, transfers};
use state::{AppState, AppStateInit};
use std::{net::SocketAddr, path::PathBuf};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::{ServeDir, ServeFile},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(std::env::var("DROP_DEN_MODE").ok().as_deref() != Some("desktop"))
        .with_env_filter("drop_den_backend=debug,tower_http=info")
        .init();

    if is_development_mode() {
        tracing::warn!(
            "Development mode trusts X-Forwarded-For from loopback peers and is not for production. Set DROP_DEN_MODE=packaged or desktop."
        );
    }

    let data_dir = configured_data_dir();
    tokio::fs::create_dir_all(&data_dir).await?;

    let storage_dir = configured_storage_dir(&data_dir);

    let database_path = configured_database_path(&data_dir);
    let db = db::connect_database(database_path.clone()).await?;
    warn_about_legacy_inbox(&data_dir).await;

    if should_reset_host() {
        db::reset_host_device(&db).await?;
        tracing::warn!(
        "DROP_DEN_RESET_HOST=1 was set. Persisted host device was cleared. The host role can be claimed again only from this machine (loopback)."
    );
    }

    // Verify ownership of the storage directory before anything in it can be deleted, and before
    // loading state prunes expired rows, so the full inventory is still available to recognise
    // a legacy directory. A directory that is not ours stops the server here, unmodified.
    let transfer_inventory = db::transfer_inventory(&db).await?;
    let storage = storage::StorageRoot::open(
        &storage_dir,
        &[data_dir.as_path(), database_path.as_path()],
        &transfer_inventory,
    )
    .await?;
    let persisted_state = db::load_persisted_runtime_state(&db).await?;
    storage.reconcile(&persisted_state.transfers).await;

    let state = AppState::new(AppStateInit {
        desktop_mode: std::env::var("DROP_DEN_MODE").ok().as_deref() == Some("desktop"),
        trust_forwarded_for: is_development_mode(),
        limits: settings::ResourceLimits::from_environment(),
        storage,
        db,
        join_pin: persisted_state.join_pin,
        join_pin_hash: persisted_state.join_pin_hash,
        host_device_id: persisted_state.host_device_id,
        devices: persisted_state.devices,
        sessions: persisted_state.sessions,
        messages: persisted_state.messages,
        transfers: persisted_state.transfers,
        transfer_ttl_seconds: persisted_state.transfer_ttl_seconds,
    });

    cleanup::spawn_expired_transfer_cleanup(state.clone());

    let app = build_app(state, configured_frontend_dist_dir());

    let port = configured_port();
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("Drop Den backend listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|error| {
        if port == 80 && error.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow::anyhow!(
                "Port 80 requires elevated bind permissions. For testing, use DROP_DEN_PORT=8080. For packaged mode, install Drop Den as a systemd service with CAP_NET_BIND_SERVICE."
            )
        } else if error.kind() == std::io::ErrorKind::AddrInUse {
            anyhow::anyhow!(
                "Port {port} is already in use. Stop the existing Drop Den/backend process or choose another DROP_DEN_PORT."
            )
        } else {
            anyhow::anyhow!("Could not bind to {addr}: {error}")
        }
    })?;

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

fn build_app(state: AppState, frontend_dist: PathBuf) -> Router {
    let maximum_body_size = state
        .limits
        .max_file_bytes
        .saturating_add(1024 * 1024)
        .min(usize::MAX as u64) as usize;
    let static_files = ServeDir::new(&frontend_dist)
        .not_found_service(ServeFile::new(frontend_dist.join("index.html")));

    Router::new()
        .route("/api/health", get(health::health))
        .route("/api/config", get(config::config))
        .route(
            "/api/host/settings",
            axum::routing::patch(config::update_host_settings)
                .layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/api/devices",
            get(devices::list_devices)
                .post(devices::register_device)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/api/devices/:id",
            axum::routing::delete(devices::remove_device),
        )
        .route(
            "/api/desktop/reset-host",
            axum::routing::post(devices::reset_host_identity),
        )
        .route(
            "/api/host/reset",
            axum::routing::post(devices::reset_host_identity),
        )
        .route(
            "/api/desktop/reset-all",
            axum::routing::post(devices::reset_desktop_data),
        )
        .route(
            "/api/transfers",
            get(transfers::list_transfers).delete(transfers::delete_all_transfers),
        )
        .route(
            "/api/transfers/upload",
            axum::routing::post(transfers::upload_transfer),
        )
        .route(
            "/api/transfers/upload-local-paths",
            axum::routing::post(transfers::upload_local_paths)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/api/transfers/download-all",
            get(transfers::download_all_transfers),
        )
        .route(
            "/api/transfers/download-all-ticket",
            axum::routing::post(transfers::create_all_download_ticket),
        )
        .route(
            "/api/transfers/:id/download-ticket",
            axum::routing::post(transfers::create_transfer_download_ticket),
        )
        .route(
            "/api/transfers/:id/download",
            get(transfers::download_transfer),
        )
        .route(
            "/api/transfers/:id/accept",
            axum::routing::patch(transfers::accept_transfer),
        )
        .route(
            "/api/transfers/:id/reject",
            axum::routing::patch(transfers::reject_transfer),
        )
        .route(
            "/api/transfers/:id",
            axum::routing::delete(transfers::delete_transfer),
        )
        .route(
            "/api/messages",
            get(messages::list_messages)
                .post(messages::create_message)
                .delete(messages::delete_all_messages)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/ws", get(ws::ws_handler))
        .fallback_service(static_files)
        .layer(DefaultBodyLimit::max(maximum_body_size))
        .layer(local_cors_layer())
        .with_state(state)
}

/// Older versions kept shared files in `<data dir>/inbox`. Nothing proves that a directory with
/// that name is ours, so it is reported and never removed.
async fn warn_about_legacy_inbox(data_dir: &std::path::Path) {
    if tokio::fs::symlink_metadata(data_dir.join("inbox"))
        .await
        .is_ok()
    {
        tracing::warn!(
            "found a legacy 'inbox' directory in the data directory. It is not removed automatically; review it and delete it yourself if it is no longer needed."
        );
    }
}

fn should_reset_host() -> bool {
    matches!(
        std::env::var("DROP_DEN_RESET_HOST").ok().as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

fn local_cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(
            |origin: &HeaderValue, _request_parts: &Parts| is_allowed_local_origin(origin),
        ))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
            axum::http::header::AUTHORIZATION,
        ])
}

fn is_allowed_local_origin(origin: &HeaderValue) -> bool {
    let Ok(origin) = origin.to_str() else {
        return false;
    };

    if origin == "tauri://localhost" || origin == "http://tauri.localhost" {
        return true;
    }

    if let Some(host) = origin.strip_prefix("http://") {
        return is_allowed_local_http_origin(host);
    }

    false
}

fn is_allowed_local_http_origin(host: &str) -> bool {
    let Some((address, port)) = host.rsplit_once(':') else {
        return false;
    };

    let allowed_port = matches!(port, "5173" | "8080" | "18080");

    if !allowed_port {
        return false;
    }

    address == "localhost" || address == "127.0.0.1" || is_private_ipv4(address)
}

fn is_private_ipv4(address: &str) -> bool {
    let octets = address
        .split('.')
        .map(str::parse::<u8>)
        .collect::<Result<Vec<_>, _>>();

    let Ok(octets) = octets else {
        return false;
    };

    if octets.len() != 4 {
        return false;
    }

    let first = octets[0];
    let second = octets[1];

    first == 10 || (first == 172 && (16..=31).contains(&second)) || (first == 192 && second == 168)
}

fn configured_data_dir() -> PathBuf {
    std::env::var("DROP_DEN_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../storage"))
}

fn configured_storage_dir(data_dir: &std::path::Path) -> PathBuf {
    std::env::var("DROP_DEN_STORAGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.join("transfers"))
}

fn configured_database_path(data_dir: &std::path::Path) -> PathBuf {
    std::env::var("DROP_DEN_DATABASE_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.join("drop-den.sqlite"))
}

/// Development mode is the default when `DROP_DEN_MODE` is unset. Any other
/// value, including typos, is treated as production for trust decisions.
fn is_development_mode() -> bool {
    matches!(
        std::env::var("DROP_DEN_MODE").ok().as_deref(),
        None | Some("development")
    )
}

fn configured_port() -> u16 {
    let mode = std::env::var("DROP_DEN_MODE").unwrap_or_else(|_| "development".to_string());

    std::env::var("DROP_DEN_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or_else(|| if mode == "packaged" { 80 } else { 8080 })
}

fn configured_frontend_dist_dir() -> PathBuf {
    std::env::var("DROP_DEN_FRONTEND_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../frontend/dist"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{RegisteredDevice, Transfer, TransferStatus};
    use axum::{
        body::Body,
        http::{HeaderMap, Request, StatusCode},
    };
    use chrono::{Duration, Utc};
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use tower::ServiceExt;
    use uuid::Uuid;

    struct TestApp {
        app: Router,
        state: AppState,
        root: PathBuf,
    }

    async fn test_app() -> TestApp {
        test_app_with_desktop(false).await
    }

    async fn test_app_with_desktop(desktop_mode: bool) -> TestApp {
        test_app_with_limits(desktop_mode, settings::ResourceLimits::default()).await
    }

    async fn test_app_with_limits(desktop_mode: bool, limits: settings::ResourceLimits) -> TestApp {
        test_app_with_options(desktop_mode, limits, false).await
    }

    async fn test_app_with_options(
        desktop_mode: bool,
        limits: settings::ResourceLimits,
        trust_forwarded_for: bool,
    ) -> TestApp {
        let root = std::env::temp_dir().join(format!("drop-den-test-{}", Uuid::new_v4()));
        let storage_dir = root.join("transfers");
        let storage = storage::StorageRoot::for_tests(&storage_dir).await;

        let pool = db::connect_database(root.join("drop-den.sqlite"))
            .await
            .unwrap();
        let persisted = db::load_persisted_runtime_state(&pool).await.unwrap();
        let state = AppState::new(AppStateInit {
            desktop_mode,
            trust_forwarded_for,
            limits,
            storage,
            db: pool,
            join_pin: persisted.join_pin,
            join_pin_hash: persisted.join_pin_hash,
            host_device_id: persisted.host_device_id,
            devices: HashMap::new(),
            sessions: HashMap::new(),
            messages: Vec::new(),
            transfers: HashMap::new(),
            transfer_ttl_seconds: persisted.transfer_ttl_seconds,
        });
        let app = build_app(state.clone(), root.join("missing-frontend"));

        TestApp { app, state, root }
    }

    fn json_request(method: &str, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn authorized_request(method: &str, uri: &str, token: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    fn authorized_json_request(method: &str, uri: &str, token: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn with_peer(mut request: Request<Body>, address: &str) -> Request<Body> {
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            address.parse::<SocketAddr>().unwrap(),
        ));
        request
    }

    fn multipart_upload_request(token: &str, payload: &[u8]) -> Request<Body> {
        const BOUNDARY: &str = "drop-den-test-boundary";
        let mut body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(payload);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        Request::post("/api/transfers/upload")
            .header("authorization", format!("Bearer {token}"))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    const LOOPBACK_PEER: &str = "127.0.0.1:40000";
    const LAN_PEER: &str = "192.168.1.20:40000";

    /// Registers from the host machine (loopback) by default.
    async fn register(
        app: &Router,
        name: &str,
        pin: Option<&str>,
    ) -> (StatusCode, Option<RegisteredDevice>) {
        register_from(app, LOOPBACK_PEER, name, pin).await
    }

    async fn register_response(
        app: &Router,
        peer: &str,
        name: &str,
        pin: Option<&str>,
    ) -> axum::response::Response {
        app.clone()
            .oneshot(with_peer(
                json_request(
                    "POST",
                    "/api/devices",
                    json!({ "name": name, "join_pin": pin }),
                ),
                peer,
            ))
            .await
            .unwrap()
    }

    async fn register_from(
        app: &Router,
        peer: &str,
        name: &str,
        pin: Option<&str>,
    ) -> (StatusCode, Option<RegisteredDevice>) {
        let response = register_response(app, peer, name, pin).await;
        let status = response.status();
        let device = if status.is_success() {
            Some(serde_json::from_value(response_json(response).await).unwrap())
        } else {
            None
        };
        (status, device)
    }

    async fn seed_transfer(
        test: &TestApp,
        id: &str,
        sender_id: &str,
        target_id: Option<&str>,
        status: TransferStatus,
        payload: &[u8],
    ) -> Transfer {
        let transfer_dir = test.state.storage.create_transfer_dir(id).await.unwrap();
        test.state
            .storage
            .register_payload(&transfer_dir, "private.txt")
            .await
            .unwrap();
        let stored_path = transfer_dir.join("private.txt");
        tokio::fs::write(&stored_path, payload).await.unwrap();
        let transfer = Transfer {
            id: id.to_string(),
            filename: "private.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: payload.len() as u64,
            sender_device_id: Some(sender_id.to_string()),
            target_device_id: target_id.map(str::to_string),
            status,
            stored_path: stored_path.to_string_lossy().to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::hours(1),
        };
        db::insert_transfer(&test.state.db, &transfer)
            .await
            .unwrap();
        test.state
            .transfers
            .write()
            .await
            .insert(transfer.id.clone(), transfer.clone());
        transfer
    }

    #[tokio::test]
    async fn join_flow_requires_the_current_pin_and_rotates_it() {
        let test = test_app().await;

        let (status, host) = register(&test.app, "Host laptop", None).await;
        assert_eq!(status, StatusCode::OK);
        let host = host.unwrap();
        assert_eq!(
            test.state.host_device_id.read().await.as_deref(),
            Some(host.id.as_str())
        );

        let first_pin = test.state.join_pin.read().await.clone();
        let (status, _) = register(&test.app, "Unknown phone", Some("000000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, joined) = register(&test.app, "Joined phone", Some(&first_pin)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(joined.is_some());

        let second_pin = test.state.join_pin.read().await.clone();
        assert_ne!(first_pin, second_pin);
        let (status, _) = register(&test.app, "Replay attempt", Some(&first_pin)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn host_identity_can_be_reset_from_any_runtime_by_the_host_only() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Joined", Some(&pin)).await;
        let joined = joined.unwrap();

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "POST",
                "/api/host/reset",
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "POST",
                "/api/host/reset",
                &host.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(test.state.host_device_id.read().await.is_none());
        assert!(!test.state.devices.read().await.contains_key(&host.id));
        assert!(test.state.devices.read().await.contains_key(&joined.id));

        let (status, _) = register_from(&test.app, LAN_PEER, "Remote claimant", None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(test.state.host_device_id.read().await.is_none());

        let (status, replacement_host) = register(&test.app, "Replacement host", None).await;
        assert_eq!(status, StatusCode::OK);
        let replacement_host = replacement_host.unwrap();
        assert_eq!(
            test.state.host_device_id.read().await.as_deref(),
            Some(replacement_host.id.as_str())
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn remote_first_registration_is_rejected_with_a_distinguishable_error() {
        let test = test_app().await;

        let response = register_response(&test.app, LAN_PEER, "Remote phone", None).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response_json(response).await["code"], "host_not_started");
        assert!(test.state.host_device_id.read().await.is_none());
        assert!(test.state.devices.read().await.is_empty());

        // A PIN does not help while no host exists.
        let pin = test.state.join_pin.read().await.clone();
        let (status, _) = register_from(&test.app, LAN_PEER, "Remote phone", Some(&pin)).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // A request without any peer address counts as non-loopback.
        let response = test
            .app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/devices",
                json!({ "name": "Unknown peer" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(test.state.host_device_id.read().await.is_none());

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn loopback_first_registration_becomes_host() {
        for peer in ["127.0.0.1:40000", "[::1]:40000"] {
            let test = test_app().await;
            let (status, host) = register_from(&test.app, peer, "Host", None).await;
            assert_eq!(status, StatusCode::OK);
            let host = host.unwrap();
            assert_eq!(
                test.state.host_device_id.read().await.as_deref(),
                Some(host.id.as_str())
            );

            test.state.db.close().await;
            tokio::fs::remove_dir_all(test.root).await.unwrap();
        }
    }

    #[tokio::test]
    async fn remote_registration_needs_the_pin_once_a_host_exists() {
        let test = test_app().await;
        register(&test.app, "Host", None).await;
        let pin = test.state.join_pin.read().await.clone();

        let (status, _) = register_from(&test.app, LAN_PEER, "Phone", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = register_from(&test.app, LAN_PEER, "Phone", Some("000000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, joined) = register_from(&test.app, LAN_PEER, "Phone", Some(&pin)).await;
        assert_eq!(status, StatusCode::OK);
        let joined = joined.unwrap();
        assert_ne!(
            test.state.host_device_id.read().await.as_deref(),
            Some(joined.id.as_str())
        );

        // Loopback devices are not exempt from the PIN once a host exists.
        let (status, _) = register(&test.app, "Second local browser", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn host_reset_is_claimable_only_from_loopback_and_keeps_other_sessions() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, phone) = register_from(&test.app, LAN_PEER, "Phone", Some(&pin)).await;
        let phone = phone.unwrap();

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "POST",
                "/api/host/reset",
                &host.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let response = register_response(&test.app, LAN_PEER, "Remote claimant", None).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response_json(response).await["code"], "host_not_started");
        assert!(test.state.host_device_id.read().await.is_none());

        // The paired phone keeps its session while there is no host.
        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/devices",
                &phone.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let (status, new_host) = register(&test.app, "New host", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            test.state.host_device_id.read().await.as_deref(),
            Some(new_host.unwrap().id.as_str())
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn forwarded_for_is_trusted_only_in_development_mode() {
        fn proxied(peer: &str, forwarded: &str) -> Request<Body> {
            let mut request = json_request("POST", "/api/devices", json!({ "name": "Proxied" }));
            request
                .headers_mut()
                .insert("x-forwarded-for", forwarded.parse().unwrap());
            with_peer(request, peer)
        }

        // Development: the Vite proxy peer is loopback, the forwarded client is a phone.
        let dev = test_app_with_options(false, settings::ResourceLimits::default(), true).await;
        let response = dev
            .app
            .clone()
            .oneshot(proxied("127.0.0.1:50000", "192.168.1.20"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = dev
            .app
            .clone()
            .oneshot(proxied("127.0.0.1:50000", "127.0.0.1"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Packaged/desktop: the header is never consulted, so a proxied LAN
        // client is indistinguishable from loopback and a spoofed header is inert.
        let packaged = test_app().await;
        let response = packaged
            .app
            .clone()
            .oneshot(proxied("192.168.1.20:50000", "127.0.0.1"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = packaged
            .app
            .clone()
            .oneshot(proxied("127.0.0.1:50000", "192.168.1.20"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        for test in [dev, packaged] {
            test.state.db.close().await;
            tokio::fs::remove_dir_all(test.root).await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn simultaneous_first_registrations_produce_exactly_one_host() {
        for _ in 0..5 {
            let test = test_app().await;
            let attempts = (0..6)
                .map(|index| {
                    let app = test.app.clone();
                    tokio::spawn(async move {
                        register_from(&app, LOOPBACK_PEER, &format!("Claimant {index}"), None).await
                    })
                })
                .collect::<Vec<_>>();

            let mut hosts = Vec::new();
            for attempt in attempts {
                let (status, device) = attempt.await.unwrap();
                if status == StatusCode::OK {
                    hosts.push(device.unwrap());
                } else {
                    assert!(
                        status == StatusCode::CONFLICT || status == StatusCode::UNAUTHORIZED,
                        "unexpected status {status}"
                    );
                }
            }

            assert_eq!(hosts.len(), 1);
            assert_eq!(test.state.devices.read().await.len(), 1);
            assert_eq!(
                test.state.host_device_id.read().await.as_deref(),
                Some(hosts[0].id.as_str())
            );

            test.state.db.close().await;
            tokio::fs::remove_dir_all(test.root).await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pin_can_be_spent_only_once_under_concurrent_joins() {
        let test = test_app().await;
        register(&test.app, "Host", None).await;
        let pin = test.state.join_pin.read().await.clone();

        let attempts = (0..4)
            .map(|index| {
                let app = test.app.clone();
                let pin = pin.clone();
                tokio::spawn(async move {
                    register_from(&app, LAN_PEER, &format!("Phone {index}"), Some(&pin)).await
                })
            })
            .collect::<Vec<_>>();

        let mut successes = 0;
        for attempt in attempts {
            if attempt.await.unwrap().0 == StatusCode::OK {
                successes += 1;
            }
        }
        assert_eq!(successes, 1);
        assert_eq!(test.state.devices.read().await.len(), 2);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    use crate::test_hooks::Point;

    /// Only a deadlock guard. No test asserts that something happens within a time bound.
    const DEADLOCK_GUARD: std::time::Duration = std::time::Duration::from_secs(30);

    async fn guarded<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(DEADLOCK_GUARD, future)
            .await
            .expect("timed out: a lock is probably held across a paused step")
    }

    async fn stored_device_count(test: &TestApp) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM devices")
            .fetch_one(&test.state.db)
            .await
            .unwrap()
    }

    async fn stored_setting(test: &TestApp, key: &str) -> Option<String> {
        sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&test.state.db)
            .await
            .unwrap()
    }

    /// Makes every write of one `app_settings` key fail inside SQLite, so a test can force the
    /// setting half of a registration to fail after the device row was written.
    async fn force_setting_write_failure(test: &TestApp, key: &str) {
        for operation in ["INSERT", "UPDATE"] {
            sqlx::query(&format!(
                "CREATE TRIGGER fail_{operation}_{key} BEFORE {operation} ON app_settings \
                 WHEN NEW.key = '{key}' BEGIN SELECT RAISE(ABORT, 'forced setting write failure'); END"
            ))
            .execute(&test.state.db)
            .await
            .unwrap();
        }
    }

    async fn allow_setting_writes(test: &TestApp, key: &str) {
        for operation in ["INSERT", "UPDATE"] {
            sqlx::query(&format!("DROP TRIGGER fail_{operation}_{key}"))
                .execute(&test.state.db)
                .await
                .unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn authenticated_requests_complete_while_a_pin_is_being_verified() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();

        let gate = test.state.hooks.install(Point::PinVerification);
        let app = test.app.clone();
        let registration =
            tokio::spawn(async move { register_from(&app, LAN_PEER, "Phone", Some(&pin)).await });
        guarded(gate.wait_reached()).await;

        // The registration is paused inside PIN verification. Nothing may be locked against it.
        assert!(test.state.host_device_id.try_write().is_ok());
        assert!(test.state.join_pin_hash.try_write().is_ok());
        assert!(test.state.devices.try_write().is_ok());
        assert!(test.state.sessions.try_write().is_ok());
        let response = guarded(test.app.clone().oneshot(authorized_request(
            "GET",
            "/api/devices",
            &host.session_token,
        )))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!registration.is_finished());

        gate.release(1);
        let (status, joined) = guarded(registration).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert!(joined.is_some());

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_host_claim_leaves_no_registration_behind() {
        let test = test_app().await;
        let mut events = test.state.events.subscribe();
        force_setting_write_failure(&test, "host_device_id").await;

        let (status, device) = register(&test.app, "Host", None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(device.is_none());

        assert_eq!(stored_device_count(&test).await, 0);
        assert!(test.state.devices.read().await.is_empty());
        assert!(test.state.sessions.read().await.is_empty());
        assert!(test.state.host_device_id.read().await.is_none());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        // What a restart would load.
        let reloaded = db::load_persisted_runtime_state(&test.state.db)
            .await
            .unwrap();
        assert!(reloaded.host_device_id.is_none());
        assert!(reloaded.devices.is_empty());
        assert!(reloaded.sessions.is_empty());

        // The den can still be claimed once writes work again.
        allow_setting_writes(&test, "host_device_id").await;
        let (status, host) = register(&test.app, "Host", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored_device_count(&test).await, 1);
        assert_eq!(
            test.state.host_device_id.read().await.as_deref(),
            Some(host.unwrap().id.as_str())
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_join_leaves_no_device_and_does_not_spend_the_pin() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let hash_before = test.state.join_pin_hash.read().await.clone();
        let mut events = test.state.events.subscribe();
        force_setting_write_failure(&test, "join_pin_hash").await;

        let (status, device) = register_from(&test.app, LAN_PEER, "Phone", Some(&pin)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(device.is_none());

        assert_eq!(stored_device_count(&test).await, 1);
        assert_eq!(test.state.devices.read().await.len(), 1);
        assert_eq!(test.state.sessions.read().await.len(), 1);
        assert_eq!(*test.state.join_pin.read().await, pin);
        assert_eq!(*test.state.join_pin_hash.read().await, hash_before);
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        // What is stored, which is what a restart would build its state from.
        assert_eq!(
            stored_setting(&test, "join_pin_hash").await.as_deref(),
            Some(hash_before.as_str())
        );
        assert_eq!(
            stored_setting(&test, "host_device_id").await.as_deref(),
            Some(host.id.as_str())
        );

        // The PIN was not spent: the same PIN works once writes work again.
        allow_setting_writes(&test, "join_pin_hash").await;
        let (status, _) = register_from(&test.app, LAN_PEER, "Phone", Some(&pin)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored_device_count(&test).await, 2);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_join_begun_under_a_previous_host_cannot_commit_under_a_new_one() {
        let test = test_app().await;
        let (_, host_a) = register(&test.app, "Host A", None).await;
        let host_a = host_a.unwrap();
        let pin = test.state.join_pin.read().await.clone();

        // A join verifies its PIN while host A is the host, then stops before committing.
        let gate = test.state.hooks.install(Point::BeforeCommit);
        let app = test.app.clone();
        let late_join = tokio::spawn(async move {
            register_response(&app, LAN_PEER, "Late phone", Some(&pin)).await
        });
        guarded(gate.wait_reached()).await;
        test.state.hooks.remove(Point::BeforeCommit);

        // The host resets, and this machine claims the den again. The PIN itself is unchanged.
        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "POST",
                "/api/host/reset",
                &host_a.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let (status, host_b) = register(&test.app, "Host B", None).await;
        assert_eq!(status, StatusCode::OK);
        let host_b = host_b.unwrap();

        gate.release(1);
        let response = guarded(late_join).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(response_json(response).await["code"], "host_changed");

        assert_eq!(stored_device_count(&test).await, 1);
        assert_eq!(test.state.devices.read().await.len(), 1);
        assert_eq!(test.state.sessions.read().await.len(), 1);
        assert_eq!(
            test.state.host_device_id.read().await.as_deref(),
            Some(host_b.id.as_str())
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_joins_verified_with_the_same_pin_commit_only_once() {
        let test = test_app().await;
        register(&test.app, "Host", None).await;
        let pin = test.state.join_pin.read().await.clone();

        // Both joins verify the PIN, then both stop before committing.
        let gate = test.state.hooks.install(Point::BeforeCommit);
        let attempts = (0..2)
            .map(|index| {
                let app = test.app.clone();
                let pin = pin.clone();
                tokio::spawn(async move {
                    register_from(&app, LAN_PEER, &format!("Phone {index}"), Some(&pin))
                        .await
                        .0
                })
            })
            .collect::<Vec<_>>();
        guarded(gate.wait_reached()).await;
        guarded(gate.wait_reached()).await;
        test.state.hooks.remove(Point::BeforeCommit);
        gate.release(2);

        let mut statuses = Vec::new();
        for attempt in attempts {
            statuses.push(guarded(attempt).await.unwrap());
        }
        statuses.sort();
        assert_eq!(statuses, vec![StatusCode::OK, StatusCode::UNAUTHORIZED]);
        assert_eq!(stored_device_count(&test).await, 2);
        assert_eq!(test.state.devices.read().await.len(), 2);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_desktop_reset_leaves_no_late_device_or_session() {
        let test = test_app_with_desktop(true).await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();

        // A join is inside its commit: PIN verified, membership lock held, nothing written yet.
        let gate = test.state.hooks.install(Point::InsideCommit);
        let app = test.app.clone();
        let join = tokio::spawn(async move {
            register_response(&app, LAN_PEER, "Late phone", Some(&pin)).await
        });
        guarded(gate.wait_reached()).await;
        test.state.hooks.remove(Point::InsideCommit);

        // The paused commit holds the lock that keeps a reset out of the middle of it.
        assert!(test.state.membership_lock.try_lock().is_err());

        let hashed = test.state.hooks.install(Point::ResetHashed);
        let reset_request = with_peer(
            authorized_request("POST", "/api/desktop/reset-all", &host.session_token),
            LOOPBACK_PEER,
        );
        let app = test.app.clone();
        let mut reset =
            tokio::spawn(async move { app.oneshot(reset_request).await.unwrap().status() });
        // Hashing the replacement PIN is slow in a debug build, so wait until the reset has
        // finished it. Only a few quick database writes are left after that.
        guarded(hashed.wait_reached()).await;
        hashed.release(1);
        // Give the reset every chance to finish before the commit does. With the membership lock
        // it cannot, so this only decides which order is exercised; the assertions below hold
        // for the correct order, and without the lock they fail.
        let early = tokio::time::timeout(std::time::Duration::from_millis(500), &mut reset)
            .await
            .ok();

        gate.release(1);
        let join_response = guarded(join).await.unwrap();
        let reset_status = match early {
            Some(status) => status.unwrap(),
            None => guarded(reset).await.unwrap(),
        };
        let joined = if join_response.status() == StatusCode::OK {
            Some(
                serde_json::from_value::<RegisteredDevice>(response_json(join_response).await)
                    .unwrap(),
            )
        } else {
            None
        };

        assert_eq!(reset_status, StatusCode::NO_CONTENT);
        assert_eq!(stored_device_count(&test).await, 0);
        assert!(test.state.devices.read().await.is_empty());
        assert!(test.state.sessions.read().await.is_empty());
        assert!(test.state.host_device_id.read().await.is_none());
        if let Some(joined) = joined {
            let response = test
                .app
                .clone()
                .oneshot(authorized_request(
                    "GET",
                    "/api/devices",
                    &joined.session_token,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dropped_request_cannot_split_a_commit_between_the_database_and_memory() {
        let test = test_app().await;
        register(&test.app, "Host", None).await;
        let pin = test.state.join_pin.read().await.clone();

        let gate = test.state.hooks.install(Point::AfterDbCommit);
        let app = test.app.clone();
        let client = tokio::spawn({
            let pin = pin.clone();
            async move { register_response(&app, LAN_PEER, "Phone", Some(&pin)).await }
        });
        guarded(gate.wait_reached()).await;
        test.state.hooks.remove(Point::AfterDbCommit);

        // The client disconnects after the database committed and before memory changed.
        client.abort();
        let _ = client.await;
        gate.release(1);
        // The commit holds the membership lock until it has finished, so this waits for it.
        drop(guarded(test.state.membership_lock.lock()).await);

        assert_eq!(stored_device_count(&test).await, 2);
        assert_eq!(test.state.devices.read().await.len(), 2);
        assert_eq!(test.state.sessions.read().await.len(), 2);
        assert_ne!(*test.state.join_pin.read().await, pin);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn joined_device_can_remove_itself_but_not_another_device() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Joined", Some(&pin)).await;
        let joined = joined.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, other) = register(&test.app, "Other", Some(&pin)).await;
        let other = other.unwrap();
        seed_transfer(
            &test,
            "00000000-0000-4000-8000-000000000001",
            &host.id,
            Some(&joined.id),
            TransferStatus::Pending,
            b"private",
        )
        .await;

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "DELETE",
                &format!("/api/devices/{}", other.id),
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "DELETE",
                &format!("/api/devices/{}", joined.id),
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(!test.state.devices.read().await.contains_key(&joined.id));
        assert!(!test
            .state
            .transfers
            .read()
            .await
            .contains_key("00000000-0000-4000-8000-000000000001"));
        assert!(test.state.devices.read().await.contains_key(&host.id));
        assert!(test.state.devices.read().await.contains_key(&other.id));

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn only_the_target_can_review_and_access_a_targeted_transfer() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, target) = register(&test.app, "Target", Some(&pin)).await;
        let target = target.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, other) = register(&test.app, "Other", Some(&pin)).await;
        let other = other.unwrap();

        let transfer_dir = test
            .state
            .storage
            .create_transfer_dir("00000000-0000-4000-8000-000000000003")
            .await
            .unwrap();
        test.state
            .storage
            .register_payload(&transfer_dir, "private.txt")
            .await
            .unwrap();
        let stored_path = transfer_dir.join("private.txt");
        tokio::fs::write(&stored_path, b"private payload")
            .await
            .unwrap();
        let transfer = Transfer {
            id: "00000000-0000-4000-8000-000000000003".to_string(),
            filename: "private.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: 15,
            sender_device_id: Some(host.id.clone()),
            target_device_id: Some(target.id.clone()),
            status: TransferStatus::Pending,
            stored_path: stored_path.to_string_lossy().to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::hours(1),
        };
        db::insert_transfer(&test.state.db, &transfer)
            .await
            .unwrap();
        test.state
            .transfers
            .write()
            .await
            .insert(transfer.id.clone(), transfer);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "PATCH",
                "/api/transfers/00000000-0000-4000-8000-000000000003/accept",
                &other.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "PATCH",
                "/api/transfers/00000000-0000-4000-8000-000000000003/accept",
                &target.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        for allowed_device in [&host, &target] {
            let response = test
                .app
                .clone()
                .oneshot(authorized_request(
                    "GET",
                    "/api/transfers/00000000-0000-4000-8000-000000000003/download",
                    &allowed_device.session_token,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/transfers/00000000-0000-4000-8000-000000000003/download",
                &other.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn delete_all_transfers_is_host_only() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Joined", Some(&pin)).await;
        let joined = joined.unwrap();

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "DELETE",
                "/api/transfers",
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "DELETE",
                "/api/transfers",
                &host.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn only_the_host_can_change_transfer_expiry() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Joined", Some(&pin)).await;
        let joined = joined.unwrap();

        let response = test
            .app
            .clone()
            .oneshot(authorized_json_request(
                "PATCH",
                "/api/host/settings",
                &joined.session_token,
                json!({ "transfer_ttl_seconds": 6 * 60 * 60 }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(authorized_json_request(
                "PATCH",
                "/api/host/settings",
                &host.session_token,
                json!({ "transfer_ttl_seconds": 59 * 60 }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = test
            .app
            .clone()
            .oneshot(authorized_json_request(
                "PATCH",
                "/api/host/settings",
                &host.session_token,
                json!({ "transfer_ttl_seconds": 3 * 24 * 60 * 60 }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(*test.state.transfer_ttl_seconds.read().await, 259_200);
        assert_eq!(
            db::get_setting(&test.state.db, settings::TRANSFER_TTL_SETTING_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some("259200")
        );

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/config",
                &host.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response_json(response).await["default_transfer_ttl_seconds"],
            259_200
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn session_tokens_are_required_hashed_and_revoked() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Phone", Some(&pin)).await;
        let joined = joined.unwrap();

        let stored_hash: String =
            sqlx::query_scalar("SELECT session_token_hash FROM devices WHERE id = ?")
                .bind(&joined.id)
                .fetch_one(&test.state.db)
                .await
                .unwrap();
        assert_ne!(stored_hash, joined.session_token);
        assert_eq!(stored_hash, auth::hash_session_token(&joined.session_token));

        let impersonation = Request::get("/api/devices")
            .header("X-Drop-Den-Device-Id", &joined.id)
            .body(Body::empty())
            .unwrap();
        let response = test.app.clone().oneshot(impersonation).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request("GET", "/api/devices", "invalid-token"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/devices",
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let devices = response_json(response).await;
        assert!(!devices.to_string().contains("session_token"));
        assert!(!devices.to_string().contains(&joined.session_token));

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "DELETE",
                &format!("/api/devices/{}", joined.id),
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/devices",
                &joined.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        drop(host);
        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn targeted_transfer_policy_hides_metadata_paths_download_and_delete() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, target) = register(&test.app, "Target", Some(&pin)).await;
        let target = target.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, other) = register(&test.app, "Other", Some(&pin)).await;
        let other = other.unwrap();
        seed_transfer(
            &test,
            "00000000-0000-4000-8000-000000000002",
            &host.id,
            Some(&target.id),
            TransferStatus::Accepted,
            &vec![7_u8; 2 * 1024 * 1024],
        )
        .await;

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/transfers",
                &other.session_token,
            ))
            .await
            .unwrap();
        assert_eq!(response_json(response).await, json!([]));

        let response = test
            .app
            .clone()
            .oneshot(authorized_request(
                "GET",
                "/api/transfers",
                &target.session_token,
            ))
            .await
            .unwrap();
        let visible = response_json(response).await;
        assert_eq!(visible.as_array().unwrap().len(), 1);
        assert!(visible[0].get("stored_path").is_none());
        assert!(!visible
            .to_string()
            .contains(test.root.to_string_lossy().as_ref()));

        for (method, path) in [
            (
                "GET",
                "/api/transfers/00000000-0000-4000-8000-000000000002/download",
            ),
            (
                "DELETE",
                "/api/transfers/00000000-0000-4000-8000-000000000002",
            ),
        ] {
            let response = test
                .app
                .clone()
                .oneshot(authorized_request(method, path, &other.session_token))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }

        let grant_response = test
            .app
            .clone()
            .oneshot(authorized_json_request(
                "POST",
                "/api/transfers/00000000-0000-4000-8000-000000000002/download-ticket",
                &target.session_token,
                json!({}),
            ))
            .await
            .unwrap();
        let grant = response_json(grant_response).await;
        let ticket = grant["ticket"].as_str().unwrap();
        assert_ne!(ticket, target.session_token);
        let response = test
            .app
            .clone()
            .oneshot(
                Request::get(format!(
                    "/api/transfers/00000000-0000-4000-8000-000000000002/download?ticket={ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .len(),
            2 * 1024 * 1024
        );

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn oversized_device_and_message_metadata_is_rejected() {
        let test = test_app().await;
        let (status, _) = register(&test.app, &"x".repeat(65), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let response = test
            .app
            .clone()
            .oneshot(authorized_json_request(
                "POST",
                "/api/messages",
                &host.session_token,
                json!({ "body": "x".repeat(2_001) }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn desktop_local_paths_require_loopback_host_and_regular_files() {
        let test = test_app_with_desktop(true).await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let pin = test.state.join_pin.read().await.clone();
        let (_, joined) = register(&test.app, "Phone", Some(&pin)).await;
        let joined = joined.unwrap();
        let source = test.root.join("source.txt");
        tokio::fs::write(&source, b"trusted local file")
            .await
            .unwrap();
        let body = json!({
            "sender_device_id": host.id,
            "paths": [source.to_string_lossy()]
        });

        let response = test
            .app
            .clone()
            .oneshot(with_peer(
                authorized_json_request(
                    "POST",
                    "/api/transfers/upload-local-paths",
                    &host.session_token,
                    body.clone(),
                ),
                "192.168.1.50:50000",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(with_peer(
                authorized_json_request(
                    "POST",
                    "/api/transfers/upload-local-paths",
                    &joined.session_token,
                    body.clone(),
                ),
                "127.0.0.1:50000",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = test
            .app
            .clone()
            .oneshot(with_peer(
                authorized_json_request(
                    "POST",
                    "/api/transfers/upload-local-paths",
                    &host.session_token,
                    body,
                ),
                "127.0.0.1:50000",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = test
            .app
            .clone()
            .oneshot(with_peer(
                authorized_json_request(
                    "POST",
                    "/api/transfers/upload-local-paths",
                    &host.session_token,
                    json!({
                        "sender_device_id": host.id,
                        "paths": [test.root.join("missing/../secret").to_string_lossy()]
                    }),
                ),
                "127.0.0.1:50000",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn websocket_authentication_accepts_only_an_active_session() {
        let test = test_app().await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();

        let missing = HeaderMap::new();
        assert_eq!(
            ws::authenticate_websocket(&test.state, &missing).await,
            Err(StatusCode::UNAUTHORIZED)
        );

        let mut invalid = HeaderMap::new();
        invalid.insert(
            "sec-websocket-protocol",
            "drop-den-v1, drop-den-auth.invalid".parse().unwrap(),
        );
        assert_eq!(
            ws::authenticate_websocket(&test.state, &invalid).await,
            Err(StatusCode::UNAUTHORIZED)
        );

        let mut valid = HeaderMap::new();
        valid.insert(
            "sec-websocket-protocol",
            format!("drop-den-v1, drop-den-auth.{}", host.session_token)
                .parse()
                .unwrap(),
        );
        let authenticated = ws::authenticate_websocket(&test.state, &valid)
            .await
            .unwrap();
        assert_eq!(authenticated.id, host.id);
        assert!(authenticated.is_host);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn oversized_and_storage_exhausting_uploads_fail_cleanly() {
        let limits = settings::ResourceLimits {
            max_file_bytes: 1,
            ..settings::ResourceLimits::default()
        };
        let test = test_app_with_limits(false, limits).await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let response = test
            .app
            .clone()
            .oneshot(multipart_upload_request(&host.session_token, b"AB"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();

        let limits = settings::ResourceLimits {
            max_file_bytes: 10,
            max_storage_bytes: 1,
            ..settings::ResourceLimits::default()
        };
        let test = test_app_with_limits(false, limits).await;
        let (_, host) = register(&test.app, "Host", None).await;
        let host = host.unwrap();
        let response = test
            .app
            .clone()
            .oneshot(multipart_upload_request(&host.session_token, b"AB"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);

        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_inbox_directory_is_never_deleted() {
        let test = test_app().await;
        let inbox = test.root.join("inbox");
        tokio::fs::create_dir_all(&inbox).await.unwrap();
        tokio::fs::write(inbox.join("unrelated.txt"), b"mine")
            .await
            .unwrap();

        warn_about_legacy_inbox(&test.root).await;

        assert!(inbox.join("unrelated.txt").exists());
        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn regular_removal_and_expiry_preserve_unowned_directories() {
        let test = test_app().await;
        let unowned = test.state.storage.path().join(Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&unowned).await.unwrap();
        tokio::fs::write(unowned.join("unrelated.txt"), b"mine")
            .await
            .unwrap();
        let outside = test.root.join("outside");
        tokio::fs::create_dir_all(&outside).await.unwrap();
        tokio::fs::write(outside.join("unrelated.txt"), b"mine")
            .await
            .unwrap();

        for directory in [&unowned, &outside] {
            let transfer = Transfer {
                id: Uuid::new_v4().to_string(),
                filename: "unrelated.txt".to_string(),
                mime_type: "text/plain".to_string(),
                size: 4,
                sender_device_id: None,
                target_device_id: None,
                status: TransferStatus::Available,
                stored_path: directory
                    .join("unrelated.txt")
                    .to_string_lossy()
                    .to_string(),
                created_at: Utc::now(),
                expires_at: Utc::now() - Duration::hours(1),
            };
            test.state
                .transfers
                .write()
                .await
                .insert(transfer.id.clone(), transfer);
        }

        cleanup::run_expired_transfer_cleanup(test.state.clone()).await;

        assert!(test.state.transfers.read().await.is_empty());
        assert!(unowned.join("unrelated.txt").exists());
        assert!(outside.join("unrelated.txt").exists());
        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }

    #[tokio::test]
    async fn transfer_inventory_keeps_rows_that_loading_prunes() {
        let test = test_app().await;
        let id = Uuid::new_v4().to_string();
        let expired = Transfer {
            id: id.clone(),
            filename: "a.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: 1,
            sender_device_id: None,
            target_device_id: None,
            status: TransferStatus::Available,
            stored_path: test
                .state
                .storage
                .path()
                .join(&id)
                .join("a.txt")
                .to_string_lossy()
                .to_string(),
            created_at: Utc::now() - Duration::hours(2),
            expires_at: Utc::now() - Duration::hours(1),
        };
        db::insert_transfer(&test.state.db, &expired).await.unwrap();

        let inventory = db::transfer_inventory(&test.state.db).await.unwrap();
        assert!(inventory.contains_key(&id));
        let loaded = db::load_persisted_runtime_state(&test.state.db)
            .await
            .unwrap();
        assert!(loaded.transfers.is_empty());
        test.state.db.close().await;
        tokio::fs::remove_dir_all(test.root).await.unwrap();
    }
}
