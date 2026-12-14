use anyhow::{Context, Result, ensure};
use axum_server::tls_rustls::RustlsConfig;
use hoot::{App, Config, MIGRATIONS, config, initialize, settings, slack, web, worker, workspace};
use sqlx::postgres::PgPoolOptions;
use std::{env, process::ExitCode, time::Duration};
use tokio::{task::JoinSet, time::sleep};

const HELP: &str = concat!(
    "Hoot — ",
    env!("CARGO_PKG_DESCRIPTION"),
    "

Usage: hoot [COMMAND]

  migrate          Apply embedded PostgreSQL migrations with MIGRATION_DATABASE_URL
  check            Validate configuration, database, Slack bot and saved credentials
  serve            Start the dashboard, Slack Socket Mode and background workers
  -h, --help       Show this help
  -V, --version    Show the version"
);

async fn tls(cfg: &Config) -> Result<Option<RustlsConfig>> {
    match (env::var_os("HOOT_TLS_CERT"), env::var_os("HOOT_TLS_KEY")) {
        (Some(cert), Some(key)) => Ok(Some(
            RustlsConfig::from_pem_file(cert, key)
                .await
                .context("Cannot load TLS certificate or private key")?,
        )),
        (None, None) if cfg.bind.ip().is_loopback() => Ok(None),
        _ => anyhow::bail!(
            "Set both HOOT_TLS_CERT and HOOT_TLS_KEY, or bind to loopback behind HTTPS"
        ),
    }
}

async fn socket(app: App) {
    loop {
        if workspace(&app).await.is_ok() {
            let stream = slack::run(app.clone());
            tokio::pin!(stream);
            loop {
                tokio::select! {
                    _=&mut stream=>break,
                    _=sleep(Duration::from_secs(1))=>{
                        if workspace(&app).await.is_err(){ break }
                    }
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn stop() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {_ = term.recv()=>{}, _ = tokio::signal::ctrl_c()=>{}}
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn serve(app: App, tls: Option<RustlsConfig>) -> Result<()> {
    let address = app.config.bind;
    let service = web::router(app.clone()).into_make_service();
    let handle = axum_server::Handle::new();
    let mut tasks = JoinSet::new();
    tasks.spawn(socket(app.clone()));
    tasks.spawn(slack::invitations(app.clone()));
    let cleanup = app.clone();
    tasks.spawn(async move {
        loop {
            if hoot::queue::cleanup(&cleanup).await.is_err() {
                tracing::warn!("queue cleanup failed");
            }
            sleep(Duration::from_secs(60)).await;
        }
    });
    for _ in 0..4 {
        tasks.spawn(worker::run(app.clone()));
    }
    let server_handle = handle.clone();
    let server = async move {
        if let Some(tls) = tls {
            axum_server::bind_rustls(address, tls)
                .handle(server_handle)
                .serve(service)
                .await
        } else {
            axum_server::bind(address)
                .handle(server_handle)
                .serve(service)
                .await
        }
    };
    tokio::pin!(server);
    tracing::info!(%address,"starting Hoot dashboard");
    tokio::select! {
        result=&mut server=>result.context("Dashboard server stopped")?,
        _=tasks.join_next()=>anyhow::bail!("A background worker stopped"),
        _=stop()=>{
            handle.graceful_shutdown(Some(Duration::from_secs(8)));
            tasks.shutdown().await;
            server.await?;
        }
    }
    Ok(())
}

async fn run(command: &str) -> Result<()> {
    use tracing_subscriber::prelude::*;
    // Framework diagnostics can contain model-supplied call IDs and tool errors.
    tracing_subscriber::registry()
        .with(tracing_subscriber::filter::Targets::new().with_target("hoot", tracing::Level::INFO))
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .init();
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(5));
    if command == "migrate" {
        let db = pool
            .max_connections(1)
            .connect(&config::required("MIGRATION_DATABASE_URL")?)
            .await
            .map_err(|_| anyhow::anyhow!("Cannot connect with MIGRATION_DATABASE_URL"))?;
        MIGRATIONS.run(&db).await.context("Migration failed")?;
        println!("PostgreSQL migrations are current.");
        return Ok(());
    }
    let config = Config::from_env()?;
    let tls = tls(&config).await?;
    let db = pool
        .connect(&config.database_url)
        .await
        .map_err(|_| anyhow::anyhow!("Cannot connect with DATABASE_URL"))?;
    // Do not grant DDL privileges to the service role. Compare recorded checksums.
    let applied: Vec<(i64, bool, Vec<u8>)> =
        sqlx::query_as("SELECT version,success,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&db)
            .await
            .context("Cannot read migrations. Run hoot migrate and check runtime grants")?;
    ensure!(
        applied.len() == MIGRATIONS.iter().count()
            && MIGRATIONS
                .iter()
                .zip(applied)
                .all(|(m, (v, ok, sum))| v == m.version && ok && sum == *m.checksum),
        "Migration mismatch. Check the deployment version and run hoot migrate"
    );
    let app = App::new(db, config)?;
    app.slack
        .verify()
        .await
        .context("Slack bot verification failed")?;
    if command == "check" {
        let installed: Option<i64> =
            sqlx::query_scalar("SELECT generation FROM workspace WHERE team_id=$1")
                .bind(&app.config.team_id)
                .fetch_optional(&app.db)
                .await?;
        if let Some(generation) = installed {
            ensure!(
                generation <= app.config.generation,
                "installation generation is stale"
            );
            if generation == app.config.generation {
                settings::check(&app).await?;
                let channels: Vec<String> = sqlx::query_scalar("SELECT channel FROM channel_workspace WHERE team_id=$1 AND generation=$2 AND active")
                    .bind(&app.config.team_id).bind(generation).fetch_all(&app.db).await?;
                for channel in channels {
                    app.slack.channel(&channel, None).await?;
                }
            }
        }
        // A second socket on a live installation would compete for events.
        if installed.is_none() {
            app.slack
                .verify_socket()
                .await
                .context("Slack Socket Mode handshake failed")?;
        }
        println!("Configuration, database and Slack bot checks passed.");
        return Ok(());
    }
    initialize(&app).await?;
    settings::check(&app).await?;
    serve(app, tls).await
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => println!("{HELP}"),
        [arg] if arg == "-h" || arg == "--help" => println!("{HELP}"),
        [arg] if arg == "-V" || arg == "--version" => {
            println!("hoot {}", env!("CARGO_PKG_VERSION"))
        }
        [arg] if arg == "migrate" || arg == "serve" || arg == "check" => {
            if let Err(error) = run(arg.to_str().unwrap()).await {
                eprintln!("hoot: {error}");
                return ExitCode::FAILURE;
            }
        }
        _ => {
            eprintln!("Unsupported arguments. Run 'hoot --help' for usage.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
