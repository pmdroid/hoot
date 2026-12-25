use anyhow::{Context, Result, ensure};
use axum_server::tls_rustls::RustlsConfig;
use hoot::{
    App, Config, MIGRATIONS, config, initialize, settings, slack, telemetry, web, worker, workspace,
};
use sqlx::postgres::PgPoolOptions;
use std::{env, process::ExitCode, time::Duration};
use tokio::{task::JoinSet, time::sleep};
use tracing::Instrument;

/// A long investigation keeps its worker, mostly waiting for the network.
const WORKERS: usize = 16;

const HELP: &str = concat!(
    "Hoot — ",
    env!("CARGO_PKG_DESCRIPTION"),
    "

Usage: hoot [COMMAND]

  init [--out PATH] [--answers FILE] [--team ID]
                   Set up one new installation and write hoot.env
  init --manifest HTTPS_ORIGIN
                   Print the Slack manifest as JSON without network or database access
  check-bundle FILE SHA256 | FILE PUBLIC.der SIGNATURE    Load a reviewed plugin offline
  plugins          Apply a reviewed registry change from stdin
  migrate          Apply embedded PostgreSQL migrations with MIGRATION_DATABASE_URL
  check            Validate configuration, database, Slack bot and saved credentials
  rekey            Reseal stored secrets under the current encryption key with
                   MIGRATION_DATABASE_URL. Add --dry-run to only report
  serve            Start the dashboard, Slack listener and background workers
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
        let installed = workspace(&app).await;
        if let Err(e) = &installed
            && let Some(suppressed) = telemetry::NOISE.allow("slack.listener")
        {
            let c = telemetry::cause(e);
            let reason = if c.reason == "database_row_missing" {
                "workspace_not_claimed"
            } else {
                c.reason
            };
            tracing::info!(
                event = "slack.socket",
                outcome = "waiting",
                reason,
                code = c.code.as_deref(),
                suppressed,
                "Slack listener waits for a claimed workspace at this generation"
            );
        }
        if installed.is_ok() {
            telemetry::NOISE.reset("slack.listener");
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

async fn serve(app: App, tls: Option<RustlsConfig>, schedule: bool) -> Result<()> {
    hoot::queue::history::prepare(&app).await?;
    let address = app.config.bind;
    // The peer address keys the sign-in limiter.
    let service =
        web::router(app.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let handle = axum_server::Handle::new();
    let mut tasks = JoinSet::new();
    // Spawned tasks keep the process span, so every line names this instance.
    if schedule {
        tasks.spawn(hoot::registry::scheduler(app.clone()).in_current_span());
    }
    tasks.spawn(hoot::registry::listen(app.clone()).in_current_span());
    if matches!(app.config.transport, config::SlackTransport::Socket(_)) {
        tasks.spawn(socket(app.clone()).in_current_span());
    }
    tasks.spawn(slack::invitations(app.clone()).in_current_span());
    let cleanup = app.clone();
    tasks.spawn(
        async move {
            loop {
                match hoot::queue::cleanup(&cleanup).await {
                    Ok(()) => telemetry::NOISE.reset("queue.cleanup"),
                    Err(e) => {
                        if let Some(suppressed) = telemetry::NOISE.allow("queue.cleanup") {
                            let c = telemetry::cause(&e);
                            tracing::warn!(
                                event = "queue.cleanup",
                                outcome = "failed",
                                reason = c.reason,
                                cause = c.detail,
                                code = c.code.as_deref(),
                                suppressed,
                                "queue cleanup failed"
                            );
                        }
                    }
                }
                // Reads whose attempts ran out unowned get one notice.
                worker::report_exhausted(&cleanup).await;
                sleep(Duration::from_secs(60)).await;
            }
        }
        .in_current_span(),
    );
    let (drain, _) = tokio::sync::watch::channel(());
    let mut workers = JoinSet::new();
    workers.spawn(hoot::paws_webhooks::run(app.clone(), drain.subscribe()).in_current_span());
    let mut summarizing = app.clone();
    summarizing.providers = std::sync::Arc::new(hoot::providers::new(app.http.clone()));
    workers.spawn(worker::run_recall(summarizing.clone(), drain.subscribe()).in_current_span());
    workers.spawn(worker::run_summaries(summarizing, drain.subscribe()).in_current_span());
    for _ in 0..WORKERS {
        workers.spawn(worker::run(app.clone(), drain.subscribe()).in_current_span());
    }
    // Closes Implementer jobs a crashed process left, then runs queued ones
    // once this process enables its runner.
    workers.spawn(hoot::implementer_worker(app.clone(), drain.subscribe()).in_current_span());
    // One listener wakes this process's workers when queue work is announced.
    workers.spawn(hoot::queue::events::listen(app.clone(), drain.subscribe()).in_current_span());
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
    tracing::info!(
        event = "startup",
        outcome = "listening",
        %address,
        workers = WORKERS,
        "starting Hoot dashboard, Slack listener and workers"
    );
    tokio::select! {
        result=&mut server=>result.context("Dashboard server stopped")?,
        _=workers.join_next()=>anyhow::bail!("A queue worker stopped"),
        _=tasks.join_next()=>anyhow::bail!("A background worker stopped"),
        _=stop()=>{
            tracing::info!(event = "shutdown", outcome = "draining", "stopping on signal");
            handle.graceful_shutdown(Some(Duration::from_secs(8)));
            drop(drain);
            tasks.shutdown().await;
            let finish = async {
                let _ = tokio::time::timeout(Duration::from_secs(8), async {
                    while workers.join_next().await.is_some() {}
                }).await;
                workers.shutdown().await;
            };
            let (result, ()) = tokio::join!(server, finish);
            result?;
        }
    }
    Ok(())
}

async fn run(command: &str) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(20)
        .acquire_timeout(Duration::from_secs(5));
    if command == "migrate" {
        let db = pool
            .max_connections(1)
            .connect(&config::required("MIGRATION_DATABASE_URL")?)
            .await
            .map_err(|_| anyhow::anyhow!("Cannot connect with MIGRATION_DATABASE_URL"))?;
        MIGRATIONS.run(&db).await.context("Migration failed")?;
        tracing::info!(
            event = "startup.migrate",
            outcome = "current",
            count = MIGRATIONS.iter().count(),
            "migrations applied"
        );
        println!("PostgreSQL migrations are current.");
        return Ok(());
    }
    // Rewriting sealed rows needs wider table access than the service role
    // has, so rekey connects as the migration role like migrate does.
    let rekey = command.strip_prefix("rekey");
    let config = if rekey.is_some() {
        Config::for_rekey()?
    } else {
        Config::from_env()?
    };
    let role = env::var("HOOT_ROLE").unwrap_or_else(|_| "all".into());
    let dedicated = command == "serve" && role == "scheduler";
    let tls = if dedicated || rekey.is_some() {
        None
    } else {
        tls(&config).await?
    };
    let db = pool.connect(&config.database_url).await.map_err(|_| {
        if rekey.is_some() {
            anyhow::anyhow!("Cannot connect with MIGRATION_DATABASE_URL")
        } else {
            anyhow::anyhow!("Cannot connect with DATABASE_URL")
        }
    })?;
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
    if let Some(mode) = rekey {
        let report = hoot::rekey::run(&db, &config, !mode.is_empty()).await?;
        print!("{report}");
        let unreadable = report.unreadable();
        ensure!(
            unreadable == 0,
            "{unreadable} stored values could not be opened with the configured keys. They were left unchanged"
        );
        return Ok(());
    }
    let app = App::new(db, config)?;
    if command == "plugins" {
        let input = std::io::read_to_string(std::io::stdin())?;
        println!("{}", hoot::registry::apply(&app, &input).await?);
        return Ok(());
    }
    if command == "serve" {
        hoot::check_plugin_isolation();
    }
    if dedicated {
        tokio::select! {_=hoot::registry::scheduler(app)=>anyhow::bail!("Scheduler stopped"),_=stop()=>return Ok(())}
    }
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
        if installed.is_none() && matches!(app.config.transport, config::SlackTransport::Socket(_))
        {
            app.slack
                .verify_socket()
                .await
                .context("Slack Socket Mode handshake failed")?;
        }
        // Informational: a host with fewer layers still passes.
        match tokio::task::spawn_blocking(hoot::plugin_isolation).await? {
            Ok(layers) => println!("Plugin worker isolation: {layers}."),
            Err(_) => println!("Plugin worker isolation: unavailable on this host."),
        }
        // Informational: sandbox tools stay off until every check passes, and
        // the rest of Hoot never needs them.
        let sandbox = hoot::sandbox::readiness::Settings::from_env(|name| env::var_os(name));
        print!(
            "{}",
            tokio::task::spawn_blocking(move || hoot::sandbox::readiness::check(&sandbox)).await?
        );
        // A key that was removed while rows still depend on it would only
        // surface later, one failed feature at a time.
        let unusable = hoot::rekey::unusable(&app.db, &app.config).await?;
        ensure!(
            unusable.is_empty(),
            "Encryption key check failed: {}",
            unusable.join("; ")
        );
        println!("Configuration, database and Slack bot checks passed.");
        return Ok(());
    }
    initialize(&app).await?;
    settings::check(&app).await?;
    // Saved credentials that cannot open already stop startup above. Other
    // rows under a missing key are reported and startup continues, so a
    // leftover row cannot take the service down. `hoot check` fails on them.
    match hoot::rekey::unusable(&app.db, &app.config).await {
        Ok(problems) => {
            for problem in problems {
                tracing::warn!(
                    event = "startup.keys",
                    outcome = "unusable",
                    problem,
                    "stored values cannot be opened with the configured encryption keys"
                );
            }
        }
        Err(error) => {
            let c = telemetry::cause(&error);
            tracing::warn!(
                event = "startup.keys",
                outcome = "skipped",
                reason = c.reason,
                code = c.code.as_deref(),
                "could not check stored values against the configured encryption keys"
            );
        }
    }
    let mut app = app;
    // Reaps what an earlier process left before any sandbox opens. A host
    // that is not ready for sandboxes runs without them.
    app.sandbox = hoot::sandbox::lease::prepare(&app).await;
    // The sandbox tools are offered only once this host can start VMs.
    hoot::sandbox::live::install(&app).await;
    serve(app, tls, role == "all").await
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--plugin-worker") {
        let Some(pid) = args.next().and_then(|v| v.to_str()?.parse().ok()) else {
            return ExitCode::FAILURE;
        };
        hoot::plugin_worker(pid)
    }
    service()
}

#[tokio::main]
async fn service() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let service_command = match args.as_slice() {
        [arg] => ["plugins", "migrate", "serve", "check", "rekey"]
            .into_iter()
            .find(|command| arg == command),
        [command, flag] if command == "rekey" && (flag == "--dry-run" || flag == "--check") => {
            Some("rekey --dry-run")
        }
        _ => None,
    };
    match args.as_slice() {
        [cmd, rest @ ..] if cmd == "init" => {
            let result = match hoot::init::Options::parse(rest) {
                Ok(options) => hoot::init::run(options).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                eprintln!("hoot init: {error:#}");
                return ExitCode::FAILURE;
            }
        }
        [cmd, file, key, rest @ ..] if cmd == "check-bundle" => {
            use hoot::archive::{Trust, check};
            let trust = match rest {
                [] => Trust::Digest(key.to_str().unwrap_or_default()),
                [sig] => Trust::Ed25519 {
                    public_key: key.as_ref(),
                    signature: sig.as_ref(),
                },
                _ => return ExitCode::FAILURE,
            };
            match check(file.as_ref(), trust).await {
                Ok(hash) => println!("{hash}"),
                Err(_) => {
                    eprintln!("Bundle rejected");
                    return ExitCode::FAILURE;
                }
            }
        }
        [] => println!("{HELP}"),
        [arg] if arg == "-h" || arg == "--help" => println!("{HELP}"),
        [arg] if arg == "-V" || arg == "--version" => {
            println!("hoot {}", env!("CARGO_PKG_VERSION"))
        }
        _ if service_command.is_some() => {
            // Framework diagnostics can contain model-supplied call IDs and tool
            // errors, so only Hoot targets are enabled.
            let log_filter = telemetry::init();
            let command = service_command.unwrap_or_default();
            let span = telemetry::root();
            span.in_scope(|| {
                tracing::info!(
                    event = "startup",
                    outcome = "starting",
                    command,
                    version = env!("CARGO_PKG_VERSION"),
                    %log_filter,
                    "Hoot starting"
                )
            });
            let started = std::time::Instant::now();
            if let Err(error) = run(command).instrument(span.clone()).await {
                let c = telemetry::cause(&error);
                let summary = telemetry::summary(&error);
                span.in_scope(|| {
                    tracing::error!(
                        event = "startup",
                        outcome = "failed",
                        command,
                        reason = c.reason,
                        cause = %summary,
                        code = c.code.as_deref(),
                        elapsed_ms = telemetry::ms(started.elapsed()),
                        "Hoot stopped with an error"
                    )
                });
                eprintln!("hoot: {summary}");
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
