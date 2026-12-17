pub mod routes;

use std::any::Any;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::Arc;

use axum::Router;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum_server::Handle;
use tokio::task::JoinHandle;
use tower_http::catch_panic::CatchPanicLayer;

use crate::auth::middleware::{
    apply_security_headers, enforce_read_only_middleware, require_auth_middleware,
    security_headers_middleware, validate_origin_middleware,
};
use crate::error::AppError;
use crate::state::AppState;

pub fn build_router(state: Arc<AppState>) -> Router {
    let api_router = Router::new()
        .route("/session", get(routes::get_session))
        .fallback(routes::api_not_found)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            enforce_read_only_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            validate_origin_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth_middleware,
        ));

    let app = Router::new()
        .route("/healthz", get(routes::healthz))
        .route("/join", get(routes::join))
        .route("/", get(routes::root_placeholder))
        .nest("/api", api_router)
        .with_state(state);

    apply_global_layers(app)
}

/// Applies panic isolation (`NFR-5`) and security headers (`SEC-*`) to any workspace router.
pub fn apply_global_layers(router: Router) -> Router {
    router
        .layer(CatchPanicLayer::custom(handle_panic))
        .layer(middleware::from_fn(security_headers_middleware))
}

fn handle_panic(err: Box<dyn Any + Send + 'static>) -> Response {
    let detail = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    };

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
    let local_addr = listener.local_addr()?;
    state.register_bound_port(local_addr.port());

    let handle: Handle<SocketAddr> = Handle::new();
    state.lifecycle.register_server_handle(handle.clone());

    let server = axum_server::from_tcp(listener)?.handle(handle);
    let task = tokio::spawn(async move { server.serve(router.into_make_service()).await });

    Ok((local_addr, task))
}
