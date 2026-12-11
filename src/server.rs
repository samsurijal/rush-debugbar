//! Standalone dashboard server for applications that do not serve HTTP
//! themselves: desktop, mobile, CLI tools and workers.
//!
//! ```no_run
//! # fn demo(debugbar: rust_debugbar::DebugState) -> std::io::Result<()> {
//! // Works without a Tokio runtime: the server gets its own thread.
//! let server = debugbar.spawn_dashboard("127.0.0.1:9900")?;
//! println!("debugbar at {}", server.url());
//! # Ok(()) }
//! ```

use crate::state::DebugState;
use axum::{Router, response::Redirect, routing::get};
use std::{
    io,
    net::{SocketAddr, TcpListener as StdListener},
    thread::JoinHandle,
};
use tokio::sync::oneshot;

/// Handle to a dashboard started with [`DebugState::spawn_dashboard`].
/// Dropping it stops the server.
pub struct DashboardServer {
    addr: SocketAddr,
    base: String,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl DashboardServer {
    /// Address the server is listening on (useful with port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Dashboard URL.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.addr, self.base)
    }

    /// Stops the server and waits for its thread to exit.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for DashboardServer {
    fn drop(&mut self) {
        self.stop();
    }
}

impl DebugState {
    fn standalone_router(&self) -> Router {
        let base = self.config.base_path.clone();
        self.routes::<()>()
            .route("/", get(move || async move { Redirect::temporary(&base) }))
    }

    /// Serves the dashboard on `addr` inside the current Tokio runtime. The
    /// future runs until the server fails or is dropped.
    pub async fn serve(&self, addr: impl tokio::net::ToSocketAddrs) -> io::Result<()> {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(
            listener,
            self.standalone_router()
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    }

    /// Starts the dashboard on a background thread with its own runtime.
    /// It works whether or not the application uses Tokio, which makes it
    /// suitable for GUI and mobile apps.
    ///
    /// Binding happens before this returns, so address errors are reported
    /// here. Bind to a loopback address unless the device must be reached
    /// from another machine, and in that case set `allowed_ips`.
    pub fn spawn_dashboard(&self, addr: &str) -> io::Result<DashboardServer> {
        let listener = StdListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let local = listener.local_addr()?;
        let router = self.standalone_router();
        let (tx, rx) = oneshot::channel::<()>();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let thread = std::thread::Builder::new()
            .name("debugbar-dashboard".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                        return;
                    };
                    let service = router.into_make_service_with_connect_info::<SocketAddr>();
                    // Not a graceful shutdown: open live streams never end on
                    // their own. Leaving block_on drops the runtime, which
                    // cancels every connection task.
                    tokio::select! {
                        _ = axum::serve(listener, service) => {}
                        _ = rx => {}
                    }
                });
            })?;

        Ok(DashboardServer {
            addr: local,
            base: self.config.base_path.clone(),
            shutdown: Some(tx),
            thread: Some(thread),
        })
    }
}
