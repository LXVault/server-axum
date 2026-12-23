mod app;
mod config;
mod db;
mod http;
mod routes;
mod serve;
mod services;

use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    process::ExitCode,
    sync::Arc,
};

use app::App;
use config::Config;

#[tokio::main]
async fn main() -> ExitCode {
    // The server runs itself with this argument to read one PDF. See services::pdf.
    if std::env::args().nth(1).as_deref() == Some(services::pdf::CHILD_ARG) {
        return services::pdf::run_child();
    }
    match start().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("[server] {message}");
            ExitCode::FAILURE
        }
    }
}

async fn start() -> Result<(), String> {
    // A bad line hides every line after it, so it stops the start and is not skipped over.
    if let Err(err) = dotenvy::dotenv()
        && !err.not_found()
    {
        return Err(format!(".env: {err}"));
    }
    let config = Config::from_env(|key| std::env::var(key).ok())?;
    let (port, node_env) = (config.port, config.node_env.clone());
    let app = Arc::new(App::new(config)?);

    // `::` takes IPv4 as well, except on Windows. The second is for a host with no IPv6.
    let any = [SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)), (Ipv4Addr::UNSPECIFIED, port).into()];
    let listener = tokio::net::TcpListener::bind(if cfg!(windows) { &any[1..] } else { &any[..] })
        .await
        .map_err(|err| format!("cannot listen on port {port}: {err}"))?;
    println!("[server] listening on port {port} ({node_env})");

    // Not fatal, and not awaited: the server answers /health while the database is
    // unreachable, and routes that need it answer 500.
    tokio::spawn(prepare_database(app.clone()));

    serve::serve(listener, app::service(app), shutdown_signal()).await;
    Ok(())
}

async fn prepare_database(app: Arc<App>) {
    match db::health_check(&app.db).await {
        Ok(()) => println!("[db] connection OK"),
        Err(err) => eprintln!("[db] connection check failed: {err}"),
    }
    if !app.config.auto_migrate {
        println!("[migrate] skipped (AUTO_MIGRATE=false)");
        return;
    }
    match db::apply_schema(&app.db).await {
        Ok(()) => println!("[migrate] schema applied (db/init.sql)"),
        Err(err) => eprintln!("[migrate] failed to apply schema: {err}"),
    }
}

async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut stream) = signal(SignalKind::terminate()) {
            stream.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    println!("[server] shutting down...");
}
