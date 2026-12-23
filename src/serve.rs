//! The accept loop. `axum::serve` has no time limit on a connection that goes quiet, so a
//! few hundred idle sockets could use up every file the process may open.

use std::{net::SocketAddr, time::Duration};

use axum::{Router, body::Body, extract::ConnectInfo};
use hyper::{Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
};
use tokio::net::TcpListener;
use tower::ServiceExt;
use tower_http::normalize_path::NormalizePath;

/// To send a request's headers, and to start the next request on an open connection. Longer
/// than a proxy keeps an unused connection, so the proxy is the one to close it.
const HEADER_TIMEOUT: Duration = Duration::from_secs(75);
/// To finish the requests in progress once asked to stop. Hosts kill the process after 30.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(25);

pub async fn serve(listener: TcpListener, app: NormalizePath<Router>, stop: impl Future<Output = ()>) {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT);
    let open = GracefulShutdown::new();
    let mut stop = std::pin::pin!(stop);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(connection) => connection,
                Err(err) => {
                    // Usually out of file handles, which passes as connections close.
                    eprintln!("[server] could not accept a connection: {err}");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            },
            () = &mut stop => break,
        };
        stream.set_nodelay(true).ok();
        let app = app.clone();
        let service = service_fn(move |mut request: Request<Incoming>| {
            request.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
            app.clone().oneshot(request.map(Body::new))
        });
        let connection = open.watch(http.serve_connection(TokioIo::new(stream), service));
        // An error here is the client's: it left, or sent something that is not HTTP.
        tokio::spawn(async move { connection.await.ok() });
    }
    drop(listener);
    if tokio::time::timeout(SHUTDOWN_TIMEOUT, open.shutdown()).await.is_err() {
        eprintln!("[server] stopped with requests still in progress");
    }
}
