use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use drover::{daemon, herdr::HerdrClient, http, state};
use std::io::Write;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "drover", version = env!("DROVER_BUILD_LABEL"))]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read an exact pending launch preview; only --launch-anyway admits it.
    LaunchConfirmation {
        confirmation_id: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Explicitly admit this one-use preview despite inconclusive auth.
        #[arg(long)]
        launch_anyway: bool,
    },
    /// Print Needs you in the browser's order, without a browser login.
    Queue {
        #[command(flatten)]
        hub: ReadOptions,
    },
    /// Print agent runs with status, host, workstream and age.
    Runs {
        #[command(flatten)]
        hub: ReadOptions,
        /// Include archived runs.
        #[arg(long)]
        all: bool,
    },
    /// Print the branches and pull requests live agent runs are working on.
    Work {
        #[command(flatten)]
        hub: ReadOptions,
    },
    /// Diagnose dependencies, integrations, checkout and MCP/SSH connections.
    Doctor(drover::doctor::Options),
    /// Dispatch exactly one registered map ticket using effective launch defaults.
    Wayfinder {
        /// Registered map ID, exact title, registered path or canonical absolute path.
        map: String,
        ticket: u32,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// The hub's socket, when it is not the one in the state directory.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Reconcile an earlier invocation using its printed ID; never starts twice.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Print a best-effort project outline using only a surviving ledger.
    Recover {
        #[arg(long)]
        ledger: PathBuf,
    },
    /// Use the same atomic Markdown claim operation as tracked dispatch.
    Tracker {
        #[command(subcommand)]
        action: TrackerAction,
    },
    /// Find/start the selected hub and open a single-use browser login.
    Open {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Print the login URL, including SSH-tunnel guidance, without launching a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Manage this selected hub as a native per-user service (never Herdr/spoke).
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Run the hub: daemon on a Unix socket plus the loopback web UI.
    Hub {
        /// Directory holding state.json, hub.sock and auth-token.
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Unix socket path for the daemon (default: <state-dir>/hub.sock).
        /// Unix socket paths are limited to roughly 100 bytes.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Herdr session override (default: the host's normal Herdr instance).
        #[arg(long)]
        herdr_session: Option<String>,
        /// Herdr executable.
        #[arg(long)]
        herdr_bin: Option<String>,
        /// Loopback address for the web UI.
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
        /// A managed remote host as NAME=SSH_TARGET (repeatable). The hub
        /// reaches its spoke through `ssh SSH_TARGET drover relay`.
        #[arg(long = "host", value_name = "NAME=SSH_TARGET")]
        hosts: Vec<String>,
        /// SSH executable used to reach remote hosts.
        #[arg(long)]
        ssh_bin: Option<String>,
        /// The `drover` executable on remote hosts.
        #[arg(long)]
        remote_drover: Option<String>,
        /// The spoke socket on remote hosts (default: the spoke's own default).
        #[arg(long)]
        spoke_socket: Option<String>,
        /// Native unit installation identity; not an owner configuration override.
        #[arg(long, hide = true)]
        service_generation: Option<String>,
    },
    /// Run a spoke on a managed remote host, beside Herdr and the agent CLI.
    Spoke {
        /// Directory holding the spoke ID, journal and socket
        /// (default: $HOME/.drover/spoke).
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Unix socket path (default: <state-dir>/spoke.sock).
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Herdr session override (default: the host's normal Herdr instance).
        #[arg(long, default_value = "default")]
        herdr_session: String,
        #[arg(long, default_value = "herdr")]
        herdr_bin: String,
    },
    /// Pipe stdin/stdout to the local spoke's socket. The hub runs this over
    /// SSH; it is not meant to be run by hand.
    Relay {
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Run-scoped MCP server on stdio. Agent CLIs start this from the MCP
    /// config Drover writes for each run, or from the standing entry that
    /// `drover doctor --fix` adds; it is not meant to be run by hand.
    Mcp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long, required_unless_present = "standing")]
        run: Option<String>,
        /// Serve whichever run Drover tracks in this CLI's Herdr pane.
        #[arg(long, conflicts_with_all = ["run", "spoke_token", "worker_context"])]
        standing: bool,
        #[arg(long)]
        spoke_token: Option<String>,
        /// Immutable map-dispatch identifiers for this run's MCP bootstrap.
        #[arg(long)]
        worker_context: Option<String>,
    },
}

#[derive(clap::Args)]
struct ReadOptions {
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Print versioned JSON instead of a table.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum ServiceAction {
    Install {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Uninstall {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Start {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Stop {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    Status {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TrackerAction {
    Show {
        #[arg(long)]
        checkout: String,
        #[arg(long)]
        map: String,
    },
    Claim {
        #[arg(long)]
        checkout: String,
        #[arg(long)]
        map: String,
        #[arg(long)]
        ticket: u32,
        #[arg(long)]
        token: String,
    },
    Release {
        #[arg(long)]
        checkout: String,
        #[arg(long)]
        map: String,
        #[arg(long)]
        ticket: u32,
        #[arg(long)]
        token: String,
    },
}

/// The composed dispatch future outgrows the 2 MiB a runtime thread gets by
/// default, above all in debug builds, and the hub aborts on the overflow.
const RUNTIME_STACK_BYTES: usize = 8 << 20;

fn main() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(RUNTIME_STACK_BYTES)
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::LaunchConfirmation {
            confirmation_id,
            state_dir,
            socket,
            launch_anyway,
        } => {
            let socket = drover::cli_launch::socket(state_dir, socket);
            let result =
                drover::cli_launch::confirmation(&socket, &confirmation_id, launch_anyway).await?;
            drover::cli_launch::present_response(&socket, &result)?;
            Ok(())
        }
        Cmd::Queue { hub } => {
            use drover::cli_read;
            let socket = drover::cli_launch::socket(hub.state_dir, hub.socket);
            let queue = cli_read::queue(&socket).await?;
            cli_read::present(&queue, hub.json, cli_read::queue_table, &queue.warnings)
        }
        Cmd::Runs { hub, all } => {
            use drover::cli_read;
            let socket = drover::cli_launch::socket(hub.state_dir, hub.socket);
            let runs = cli_read::runs(&socket, all).await?;
            cli_read::present(&runs, hub.json, cli_read::runs_table, &runs.warnings)
        }
        Cmd::Work { hub } => {
            use drover::cli_read;
            let socket = drover::cli_launch::socket(hub.state_dir, hub.socket);
            let work = cli_read::work(&socket).await?;
            cli_read::present(&work, hub.json, cli_read::work_table, &work.warnings)
        }
        Cmd::Service { action } => {
            use drover::service::Action;
            let (action, dir) = match action {
                ServiceAction::Install { state_dir } => (Action::Install, state_dir),
                ServiceAction::Uninstall { state_dir } => (Action::Uninstall, state_dir),
                ServiceAction::Start { state_dir } => (Action::Start, state_dir),
                ServiceAction::Stop { state_dir } => (Action::Stop, state_dir),
                ServiceAction::Status { state_dir } => (Action::Status, state_dir),
            };
            let layout = drover::paths::Layout::resolve(dir, drover::paths::state_dir_env());
            println!(
                "{}",
                serde_json::to_string_pretty(&drover::service::execute(&layout, action).await?)?
            );
            Ok(())
        }
        Cmd::Wayfinder {
            map,
            ticket,
            state_dir,
            socket,
            request_id,
        } => {
            let request_id =
                request_id.unwrap_or_else(|| format!("wayfinder-{}", drover::random_hex(16)));
            drover::planning::valid_id(&request_id)?;
            // Print before I/O so an uncertain response can be reconciled exactly.
            eprintln!("Wayfinder request ID: {request_id}");
            let socket = drover::cli_launch::socket(state_dir, socket);
            let reply = daemon::call(
                &socket,
                &daemon::Request::Wayfinder {
                    map,
                    ticket,
                    request_id,
                },
            )
            .await
            .context("dispatch response unavailable; reconcile with the same --request-id")?;
            drover::cli_launch::present_response(&socket, &reply)
        }
        Cmd::Doctor(options) => {
            let checks = drover::doctor::run(
                options,
                &drover::doctor::SystemRunner,
                &mut std::io::stderr(),
            )
            .await;
            let totals = drover::doctor::Totals::of(&checks);
            println!("{}", serde_json::to_string_pretty(&checks)?);
            eprintln!(
                "Pass: {} · Fail: {} · Warn: {} · Unable to determine: {}",
                totals.pass, totals.fail, totals.warn, totals.unable_to_determine
            );
            if drover::doctor::unresolved(&checks) {
                bail!("diagnostic checks failed; see remedies above");
            }
            Ok(())
        }
        Cmd::Recover { ledger } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&drover::recovery::recover(&ledger)?)?
            );
            Ok(())
        }
        Cmd::Tracker { action } => {
            use drover::planning::{execute, SourceOperation};
            let operation = match action {
                TrackerAction::Show { checkout, map } => SourceOperation::ReadMap {
                    checkout,
                    path: map,
                },
                TrackerAction::Claim {
                    checkout,
                    map,
                    ticket,
                    token,
                } => {
                    let snapshot = execute(SourceOperation::ReadMap {
                        checkout: checkout.clone(),
                        path: map.clone(),
                    })
                    .await?
                    .snapshot
                    .context("map snapshot missing")?;
                    SourceOperation::Claim {
                        checkout,
                        path: map,
                        ticket,
                        token,
                        revision: snapshot.revision,
                    }
                }
                TrackerAction::Release {
                    checkout,
                    map,
                    ticket,
                    token,
                } => SourceOperation::Release {
                    checkout,
                    path: map,
                    ticket,
                    token,
                },
            };
            println!("{}", serde_json::to_string(&execute(operation).await?)?);
            Ok(())
        }
        Cmd::Mcp {
            socket,
            run,
            standing: _,
            spoke_token,
            worker_context,
        } => match run {
            Some(run) => {
                drover::mcp::serve_scoped_with_context(&socket, &run, spoke_token, worker_context)
                    .await
            }
            None => drover::mcp::serve_standing(&socket).await,
        },
        Cmd::Relay { socket, state_dir } => {
            let socket = match (socket, state_dir) {
                (Some(s), _) => s,
                (None, Some(d)) => d.join("spoke.sock"),
                (None, None) => drover::spoke::default_dir()?.join("spoke.sock"),
            };
            // Tokio's stdin and stdout block in calls that cannot be cancelled,
            // so exit without waiting for runtime shutdown.
            match drover::spoke::relay(&socket).await {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    // Not `eprintln!`: it panics when stderr has no reader,
                    // which would replace the exit status.
                    let _ = writeln!(std::io::stderr(), "{error:#}");
                    std::process::exit(1);
                }
            }
        }
        Cmd::Spoke {
            state_dir,
            socket,
            herdr_session,
            herdr_bin,
        } => {
            if herdr_session.trim().is_empty() {
                bail!("--herdr-session must not be empty");
            }
            let dir = match state_dir {
                Some(d) => d,
                None => drover::spoke::default_dir()?,
            };
            let state_lock = drover::spoke::Spoke::lock_state(&dir)?;
            drover::log::init_spoke(&dir);
            let socket = socket.unwrap_or_else(|| dir.join("spoke.sock"));
            let listener = daemon::bind_spoke(&socket)?;
            let herdr = HerdrClient::new(herdr_bin, herdr_session.trim());
            let spoke =
                drover::spoke::Spoke::open_with_state_lock(&dir, herdr, &socket, state_lock)?;
            println!("Drover spoke {}", spoke.spoke_id);
            println!("  socket:        {}", socket.display());
            println!("  herdr session: {herdr_session}");
            drover::spoke::serve(listener, spoke).await
        }
        Cmd::Open {
            state_dir,
            no_browser,
        } => {
            let layout = drover::paths::Layout::resolve(state_dir, drover::paths::state_dir_env());
            let url = drover::startup::open(&layout).await?;
            if no_browser || drover::startup::headless() {
                println!("{}", headless_message(&url)?);
            } else if drover::startup::browser(&url).is_err() {
                println!("Could not open the browser. Open this single-use URL within 60 seconds:\n{url}");
            }
            Ok(())
        }
        Cmd::Hub {
            state_dir,
            socket,
            herdr_session,
            herdr_bin,
            listen,
            hosts,
            ssh_bin,
            remote_drover,
            spoke_socket,
            service_generation,
        } => {
            let mut flags = drover::settings::Overrides {
                listen,
                herdr_bin,
                herdr_session,
                ssh_bin,
                remote_drover,
                spoke_socket,
                state_dir: state_dir.is_some(),
                socket: socket.is_some(),
                ..Default::default()
            };
            for value in hosts {
                let (id, target) = value
                    .split_once('=')
                    .context("--host must be NAME=SSH_TARGET")?;
                if flags
                    .hosts
                    .insert(
                        id.into(),
                        drover::settings::Host {
                            target: target.into(),
                            herdr_target: None,
                        },
                    )
                    .is_some()
                {
                    bail!("host {id} is configured twice");
                }
            }
            let (mut layout, legacy, found) =
                drover::paths::Layout::legacy_found(state_dir, drover::paths::state_dir_env());
            if !found.is_empty() {
                bail!("{}", drover::migrate::detail(&legacy, &found));
            }
            let state_dir = drover::startup::directory(&layout.state)?;
            layout.config = drover::startup::directory(&layout.config)?;
            layout.share = drover::startup::directory(&layout.share)?;
            layout.state = state_dir.clone();
            let _state_lock = drover::startup::lock_hub(&state_dir)?;
            if !layout.registry_file().exists() {
                drover::registry::create_initial(
                    &layout.registry_file(),
                    &state::state_path(&state_dir),
                )?;
            }
            let service =
                drover::service::hub_installation(&layout, service_generation.as_deref())?;
            // The CLI-selected directory is authoritative. A stored destination is
            // migration guidance, never an automatic redirect of durable state.
            let registry = drover::registry::RegistryHandle::open(&layout.registry_file())?;
            let mut settings = drover::settings::Settings::open_in(
                &layout.config,
                &state_dir,
                flags,
                registry
                    .as_ref()
                    .map(|(handle, parsed)| (handle.clone(), parsed)),
            )?;
            settings.state_dir_flag = layout.state_dir_flag();
            let config = settings.effective();
            let remotes = config
                .hosts
                .iter()
                .map(|(id, host)| config.remote(id, host))
                .collect();
            let herdr_session = config.restart.herdr_session.clone();
            let herdr_bin = service
                .as_ref()
                .map(|installation| {
                    drover::service::runtime_herdr(installation, &config.restart.herdr_bin)
                })
                .unwrap_or_else(|| config.restart.herdr_bin.clone());
            let listen = config.restart.listen;
            if !listen.ip().is_loopback() {
                bail!("--listen must be a loopback address; use an SSH tunnel for remote access");
            }
            if herdr_session.trim().is_empty() {
                bail!("--herdr-session must not be empty");
            }
            let socket = socket.unwrap_or_else(|| state::socket_path(&state_dir));
            let mut herdr = HerdrClient::new(herdr_bin, herdr_session.trim());
            if let Some(installation) = &service {
                herdr = herdr.with_path(drover::service::captured_path(installation).into());
            }

            // Bind both listeners up front so any failure is immediate.
            let unix = daemon::bind(&socket)?;
            let tcp = tokio::net::TcpListener::bind(listen)
                .await
                .with_context(|| format!("binding {listen}"))?;
            let token = load_or_create_token(&state::auth_token_path(&state_dir))?;
            // Before the store opens, so the recovery changes it saves are logged.
            drover::log::init(&state_dir);
            let store = state::Store::open_full(
                state::state_path(&state_dir),
                registry,
                Some(layout.ledger_file()),
            )?;
            let mcp = daemon::McpSetup {
                exe: std::env::current_exe().context("finding the drover executable")?,
                socket: std::fs::canonicalize(&socket)?,
                dir: std::fs::canonicalize(&state_dir)?.join("mcp"),
            };
            let address = tcp.local_addr()?;
            let tickets = std::sync::Arc::new(drover::browser_login::Tickets::default());
            let login_path = drover::browser_login::adjacent_socket(&socket)?;
            let login = drover::browser_login::bind_control(&state_dir, &login_path)?;
            let login_path = std::fs::canonicalize(login_path)?;
            drover::browser_login::publish_locator(&state_dir, &login_path)?;
            let login = drover::browser_login::serve(
                login,
                token.clone(),
                state_dir
                    .to_str()
                    .context("state directory must be UTF-8")?
                    .into(),
                address,
                tickets.clone(),
            );
            let d = tokio::spawn(daemon::run_configured(
                unix, store, herdr, mcp, remotes, settings,
            ));
            println!("Drover hub");
            println!("  web UI:        http://{address}");
            println!("  daemon socket: {}", socket.display());
            println!(
                "  state:         {}",
                state::state_path(&state_dir).display()
            );
            println!("  herdr session: {herdr_session}");
            for (id, host) in &config.hosts {
                println!("  remote host:   {id}={}", host.target);
            }
            // A service log is not an intentional manual token-display channel.
            if service.is_none() {
                println!("  login token:   {token}");
            }
            let app = http::router_with_service(
                socket,
                token,
                address.port(),
                tickets,
                layout.clone(),
                service_generation,
            );
            tokio::select! {
                r = axum::serve(tcp, app) => r?,
                r = d => r??,
                r = login => r?,
            }
            Ok(())
        }
    }
}

fn load_or_create_token(path: &std::path::Path) -> Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let token = drover::random_hex(24);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    writeln!(f, "{token}")?;
    Ok(token)
}

/// URL normalizes an explicit HTTP port 80 away, so tunnel guidance must also
/// recognize the scheme's default port rather than requiring an explicit one.
fn headless_message(url: &str) -> Result<String> {
    let parsed = url::Url::parse(url)?;
    let port = parsed
        .port_or_known_default()
        .context("hub URL missing port")?;
    let host = parsed.host_str().context("hub URL missing host")?;
    let mut local_url = parsed.clone();
    local_url.set_host(Some("127.0.0.1"))?;
    let forwarding = format!("127.0.0.1:{port}:{host}:{port}");
    // Bracketed IPv6 addresses are glob patterns in zsh. Keep the complete
    // forwarding specification one literal argument in portable shell syntax.
    let forwarding = format!("'{}'", forwarding.replace("'", "'\\''"));
    Ok(format!("Open this single-use URL within 60 seconds:\n{url}\nFor SSH access, forward the hub port from your local computer: ssh -N -L {forwarding} <hub-host>\nThen open this URL in your local browser:\n{local_url}\nKeep manual token login available as recovery."))
}

#[cfg(test)]
mod tests {
    use super::headless_message;

    #[test]
    fn launch_confirmation_defaults_to_read_only_and_requires_an_explicit_admission_flag() {
        use clap::Parser;
        let id = "0123456789abcdef0123456789abcdef";
        for (arguments, expected) in [
            (vec!["drover", "launch-confirmation", id], false),
            (
                vec!["drover", "launch-confirmation", id, "--launch-anyway"],
                true,
            ),
        ] {
            match super::Cli::try_parse_from(arguments).unwrap().cmd {
                super::Cmd::LaunchConfirmation { launch_anyway, .. } => {
                    assert_eq!(launch_anyway, expected)
                }
                _ => panic!("wrong command"),
            }
        }
    }

    #[test]
    fn headless_guidance_matches_explicit_local_bind_and_remote_target() {
        for (url, forward, local_url) in [
            (
                "http://127.0.0.1:80/login?ticket=synthetic",
                "127.0.0.1:80:127.0.0.1:80",
                "http://127.0.0.1/login?ticket=synthetic",
            ),
            (
                "http://127.0.0.1/login?ticket=synthetic",
                "127.0.0.1:80:127.0.0.1:80",
                "http://127.0.0.1/login?ticket=synthetic",
            ),
            (
                "http://127.0.0.2:7878/login?ticket=synthetic",
                "127.0.0.1:7878:127.0.0.2:7878",
                "http://127.0.0.1:7878/login?ticket=synthetic",
            ),
            (
                "http://[::1]:7878/login?ticket=synthetic",
                "127.0.0.1:7878:[::1]:7878",
                "http://127.0.0.1:7878/login?ticket=synthetic",
            ),
            (
                "http://[::1]:80/login?ticket=synthetic",
                "127.0.0.1:80:[::1]:80",
                "http://127.0.0.1/login?ticket=synthetic",
            ),
        ] {
            let message = headless_message(url).unwrap();
            assert_eq!(
                message.lines().nth(1),
                Some(url),
                "direct URL remains usable"
            );
            assert!(message.contains(&format!("ssh -N -L '{forward}' <hub-host>")));
            assert!(message.contains(&format!(
                "Then open this URL in your local browser:\n{local_url}\n"
            )));
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn printed_ipv6_tunnel_command_preserves_argv_in_zsh() {
        let message = headless_message("http://[::1]:7878/login?ticket=synthetic").unwrap();
        let command = message
            .lines()
            .find_map(|line| line.split_once("computer: ssh "))
            .map(|(_, command)| format!("ssh {}", command.replace("<hub-host>", "fixture-host")))
            .unwrap();
        // Execute the printed command through the user's real default shell,
        // intercepting ssh itself so the regression never opens a connection.
        let script = format!("ssh() {{ printf '%s\\n' \"$@\"; }}\n{command}");
        let result = std::process::Command::new("/bin/zsh")
            .args(["-f", "-c", &script])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            ["-N", "-L", "127.0.0.1:7878:[::1]:7878", "fixture-host"]
        );
    }
}
