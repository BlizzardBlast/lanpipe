pub mod assets;
pub mod routes;
pub mod tls;
pub mod ws;

use std::any::Any;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRef};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, head, options, post};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use tokio::task::JoinHandle;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::auth::middleware::{
    apply_security_headers, enforce_read_only_middleware, require_auth_middleware,
    security_headers_middleware, validate_origin_middleware,
};
use crate::auth::{AuthMiddlewareState, OriginPolicy, ReadOnlyGuard};
use crate::error::{AppError, panic_payload_detail};
use crate::lifecycle::ShutdownReason;
use crate::state::AppState;
use crate::transfer::{recv, tus};

pub const HTTP_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

pub fn build_router(state: Arc<AppState>) -> Router {
    apply_global_layers(build_router_unwrapped(state))
}

/// Builds the workspace router without global panic/header layers (useful for composing
/// extra test routes before calling [`apply_global_layers`] once).
pub fn build_router_unwrapped(state: Arc<AppState>) -> Router {
    let read_only = ReadOnlyGuard::from_ref(&state);
    let origin_policy = OriginPolicy::from_ref(&state);
    let auth_state = AuthMiddlewareState::from_ref(&state);

    let uploads_router = Router::new()
        .route("/", options(tus::tus_options).post(tus::tus_create))
        .route(
            "/{id}",
            head(tus::tus_head)
                .patch(tus::tus_patch)
                .delete(tus::tus_delete),
        )
        .layer(DefaultBodyLimit::disable())
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static(tus::HEADER_TUS_RESUMABLE),
            HeaderValue::from_static(tus::TUS_VERSION),
        ));

    let api_router = Router::new()
        .route("/session", get(routes::get_session))
        .route("/files", get(routes::list_files))
        .route(
            "/files/{id}",
            get(routes::download_file).head(routes::download_file),
        )
        .route(
            "/receive",
            post(recv::receive_payload).layer(DefaultBodyLimit::disable()),
        )
        .nest("/uploads", uploads_router)
        .fallback(routes::api_not_found)
        .layer(middleware::from_fn_with_state(
            read_only,
            enforce_read_only_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            origin_policy.clone(),
            validate_origin_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            auth_state.clone(),
            require_auth_middleware,
        ));

    let ws_route = get(ws::ws_upgrade)
        .layer(middleware::from_fn_with_state(
            origin_policy,
            validate_origin_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            auth_state,
            require_auth_middleware,
        ));

    Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/join", get(routes::join))
        .route("/ws", ws_route)
        .nest("/api", api_router)
        .route("/", get(assets::serve_spa_asset))
        .fallback(assets::serve_spa_asset)
        .with_state(state)
}

/// Applies panic isolation (`NFR-5`) and security headers (`SEC-*`) to any workspace router.
pub fn apply_global_layers(router: Router) -> Router {
    router
        .layer(CatchPanicLayer::custom(handle_panic))
        .layer(middleware::from_fn(security_headers_middleware))
}

fn handle_panic(err: Box<dyn Any + Send + 'static>) -> Response {
    let detail = panic_payload_detail(err.as_ref());

    let mut response = AppError::Internal(format!("handler panicked: {detail}")).into_response();
    apply_security_headers(response.headers_mut());
    response
}

pub fn bind_tcp_listener(bind_ip: IpAddr, port: u16) -> io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(SocketAddr::new(bind_ip, port))?;
    let local_addr = listener.local_addr()?;
    Ok((listener, local_addr))
}

pub fn spawn_workspace_server(
    listener: TcpListener,
    router: Router,
    state: Arc<AppState>,
) -> io::Result<(SocketAddr, JoinHandle<io::Result<()>>)> {
    spawn_workspace_server_with_tls(listener, router, state, None)
}

pub fn spawn_workspace_server_with_tls(
    listener: TcpListener,
    router: Router,
    state: Arc<AppState>,
    tls: Option<RustlsConfig>,
) -> io::Result<(SocketAddr, JoinHandle<io::Result<()>>)> {
    let local_addr = listener.local_addr()?;
    state.register_bound_port(local_addr.port());

    if let Some(ref uploads) = state.uploads {
        uploads.spawn_eviction_task(&state.lifecycle);
    }

    let handle: Handle<SocketAddr> = Handle::new();
    state.lifecycle.register_server_handle(handle.clone());

    let task = match tls {
        Some(tls_config) => {
            let mut server = axum_server::from_tcp_rustls(listener, tls_config)?
                .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                .handle(handle);
            server
                .http_builder()
                .http1()
                .header_read_timeout(HTTP_HEADER_READ_TIMEOUT);
            tokio::spawn(async move {
                server
                    .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                    .await
            })
        }
        None => {
            let mut server = axum_server::from_tcp(listener)?
                .first_request_timeout(HTTP_HEADER_READ_TIMEOUT)
                .handle(handle);
            server
                .http_builder()
                .http1()
                .header_read_timeout(HTTP_HEADER_READ_TIMEOUT);
            tokio::spawn(async move {
                server
                    .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                    .await
            })
        }
    };

    Ok((local_addr, task))
}

/// Awaits the workspace server task and unconditionally cancels background tasks and runs
/// bounded drain/staging cleanup (`NFR-6`) before propagating any server failure.
pub async fn await_server_and_cleanup(
    server_task: JoinHandle<io::Result<()>>,
    state: &AppState,
) -> io::Result<()> {
    let outcome = match server_task.await {
        Ok(res) => res,
        Err(join_err) => Err(io::Error::other(format!(
            "workspace server task panicked: {join_err}"
        ))),
    };

    // Idempotent: preserves any existing shutdown reason (e.g., TtlExpired/IdleTimeout),
    // while ensuring watchdogs are cancelled if the server exited unexpectedly.
    state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    state
        .lifecycle
        .drain_and_cleanup(state.config.drop_dir.as_deref())
        .await;

    outcome
}
