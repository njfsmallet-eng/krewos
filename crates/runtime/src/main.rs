use clap::Parser;
use krewos_runtime::{
    RuntimeEventBus, RuntimeSettings, app_router, runtime_api_state_with_settings,
    spawn_dream_worker,
};
use leptos::config::get_configuration;
use leptos::logging::log;

#[derive(Parser)]
#[command(name = "krewos", about = "KrewOS local-first agent runtime")]
struct Args {
    /// Prompt for a password and print its Argon2id hash; no runtime or database is started.
    #[arg(long)]
    hash_password: bool,
}

fn main() {
    let mut raw_args = std::env::args().skip(1);
    if let Some(first) = raw_args.next() {
        if first == "--brew-proxy" {
            let mut forwarded: Vec<String> = raw_args.collect();
            if forwarded.first().map(String::as_str) == Some("--") {
                forwarded.remove(0);
            }
            std::process::exit(krewos_runtime::shell_exec::run_brew_proxy_client(forwarded));
        }
        if first == "--browser-stream" {
            std::process::exit(krewos_runtime::browser_stream::run_browser_stream_daemon());
        }
        if first == "--browser-mcp" {
            let mut forwarded: Vec<String> = raw_args.collect();
            if forwarded.first().map(String::as_str) == Some("--") {
                forwarded.remove(0);
            }
            std::process::exit(krewos_runtime::browser_mcp_bridge::run_browser_mcp_client(
                forwarded,
            ));
        }
    }

    // Optional gitignored `.env` for local LLM (`KREWOS_LLM_*`); never required in CI/tests.
    // Loaded once before building the Tokio runtime so env overrides stay single-threaded.
    let _ = dotenvy::dotenv_override();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to start tokio runtime: {err}");
            std::process::exit(1);
        }
    };
    rt.block_on(async_main());
}

async fn async_main() {
    let args = Args::parse();
    if args.hash_password {
        let result = rpassword::prompt_password("Password: ")
            .map_err(|error| error.to_string())
            .and_then(|password| {
                let mut salt = [0; 16];
                getrandom::getrandom(&mut salt).map_err(|error| error.to_string())?;
                krewos_runtime::auth::hash_password(&password, &salt)
                    .map_err(|error| error.to_string())
            });
        match result {
            Ok(hash) => println!("{hash}"),
            Err(error) => {
                eprintln!("password hash failed: {error}");
                std::process::exit(2);
            }
        }
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(krewos_runtime::turn_trace::subscriber_env_filter())
        .init();

    let auth_config = match krewos_runtime::auth::AuthConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("invalid configuration: {error}");
            std::process::exit(2);
        }
    };

    let store = match krewos_runtime::validate_startup_config() {
        Ok(store) => store,
        Err(err) => {
            eprintln!("invalid configuration: {err}");
            std::process::exit(2);
        }
    };

    match store
        .purge_orphan_attachments(krewos_runtime::attachments::ORPHAN_ATTACHMENT_MAX_AGE_SECS)
    {
        Ok(report) if report.rows + report.stray_files > 0 => log!(
            "purged {} orphan attachment(s) and {} stray file(s)",
            report.rows,
            report.stray_files
        ),
        Ok(_) => {}
        Err(err) => eprintln!("orphan attachment purge failed: {err}"),
    }

    let conf = match get_configuration(None) {
        Ok(conf) => conf,
        Err(error) => {
            eprintln!("invalid Leptos configuration: {error}");
            std::process::exit(2);
        }
    };
    let leptos_options = conf.leptos_options;
    let addr = leptos_options.site_addr;

    if let Ok(Some(cfg)) = krewos_runtime::shell_exec_config_from_env()
        && let Some(gid) = cfg.workspace_gid()
    {
        krewos_runtime::shell_exec::ensure_runtime_in_workspace_group(gid);
    }
    let mut container_supervisor =
        match krewos_runtime::container_supervisor::start_container_supervisor_if_enabled().await {
            Ok(supervisor) => supervisor,
            Err(error) => {
                eprintln!("container supervisor startup failed: {error}");
                std::process::exit(1);
            }
        };

    let event_bus = RuntimeEventBus::new();
    let settings = match RuntimeSettings::from_env() {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("invalid runtime configuration: {error}");
            container_supervisor.shutdown();
            std::process::exit(2);
        }
    };
    let api_state = runtime_api_state_with_settings(event_bus, store, settings)
        .with_routine_tools(true)
        .with_vault_tools(true)
        .with_context_tools(true);
    if let Some(cfg) = api_state.shell_exec_config() {
        if let Some(gid) = cfg.workspace_gid() {
            krewos_runtime::shell_exec::ensure_runtime_in_workspace_group(gid);
        }
        krewos_runtime::shell_exec::spawn_brew_proxy_server();
    }
    #[cfg(unix)]
    krewos_runtime::browser_mcp_bridge::spawn_browser_mcp_bridge_server(api_state.clone());
    let sqlite_service = match api_state.sqlite_service() {
        Ok(service) => service,
        Err(error) => {
            eprintln!("failed to start SQLite service: {error}");
            std::process::exit(2);
        }
    };
    let auth = std::sync::Arc::new(krewos_runtime::auth::AuthService::with_sqlite_service(
        auth_config,
        sqlite_service,
        api_state.clock().clone(),
    ));
    let _presence_registry = krewos_runtime::spawn_presence_registry(&api_state);
    let _dream_worker = spawn_dream_worker(api_state.clone());
    let _routine_worker = krewos_runtime::spawn_routine_worker(api_state.clone());
    let _attachment_purger = krewos_runtime::attachments::spawn_orphan_attachment_purger(
        api_state.clone(),
        krewos_runtime::attachments::ORPHAN_ATTACHMENT_SWEEP_PERIOD,
    );
    let shutdown_state = api_state.clone();
    let app =
        krewos_runtime::auth::secure_router(app_router(leptos_options.clone(), api_state), auth);

    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("failed to bind http://{addr}: {err}");
            let _ = shutdown_state.shutdown().await;
            container_supervisor.shutdown();
            std::process::exit(1);
        }
    };
    if let Err(error) = container_supervisor.start_nginx() {
        eprintln!("container nginx startup failed: {error}");
        let _ = shutdown_state.shutdown().await;
        container_supervisor.shutdown();
        std::process::exit(1);
    }
    log!("KrewOS listening on http://{addr}");
    let signal_state = shutdown_state.clone();
    if let Err(error) = axum::serve(listener, app.into_make_service())
        .with_graceful_shutdown(krewos_runtime::wait_for_shutdown_signal(signal_state))
        .await
    {
        eprintln!("HTTP server failed: {error}");
        let _ = shutdown_state.shutdown().await;
        container_supervisor.shutdown();
        std::process::exit(1);
    }
    let report = shutdown_state.shutdown().await;
    container_supervisor.shutdown();
    tracing::info!(
        drained_in_time = report.drained_in_time,
        aborted_in_flight_tasks = report.aborted_in_flight_tasks,
        interrupted_turns_recovered = report.interrupted_turns_recovered,
        reset_dream_jobs = report.reset_dream_jobs,
        "runtime shutdown complete"
    );
}
