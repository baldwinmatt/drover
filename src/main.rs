use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use drover::{daemon, herdr::HerdrClient, http, state};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "drover", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the hub: daemon on a Unix socket plus the loopback web UI.
    Hub {
        /// Directory holding state.json, hub.sock and auth-token.
        #[arg(long, default_value = "./drover-data")]
        state_dir: PathBuf,
        /// Unix socket path for the daemon (default: <state-dir>/hub.sock).
        /// Unix socket paths are limited to roughly 100 bytes.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Herdr session to observe. Required: Drover never guesses a session.
        #[arg(long)]
        herdr_session: String,
        /// Herdr executable.
        #[arg(long, default_value = "herdr")]
        herdr_bin: String,
        /// Loopback address for the web UI.
        #[arg(long, default_value = "127.0.0.1:7878")]
        listen: std::net::SocketAddr,
    },
    /// Run-scoped MCP server on stdio. Agent CLIs start this from the MCP
    /// config Drover writes for each run; it is not meant to be run by hand.
    Mcp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        run: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Mcp { socket, run } => drover::mcp::serve(&socket, &run).await,
        Cmd::Hub {
            state_dir,
            socket,
            herdr_session,
            herdr_bin,
            listen,
        } => {
            if !listen.ip().is_loopback() {
                bail!("--listen must be a loopback address; use an SSH tunnel for remote access");
            }
            if herdr_session.trim().is_empty() {
                bail!("--herdr-session must not be empty");
            }
            std::fs::create_dir_all(&state_dir)?;
            let token = load_or_create_token(&state_dir.join("auth-token"))?;
            let store = state::Store::open(state::state_path(&state_dir))?;
            let socket = socket.unwrap_or_else(|| state_dir.join("hub.sock"));
            let herdr = HerdrClient::new(herdr_bin, herdr_session.trim());

            // Bind both listeners up front so any failure is immediate.
            let unix = daemon::bind(&socket)?;
            let tcp = tokio::net::TcpListener::bind(listen)
                .await
                .with_context(|| format!("binding {listen}"))?;
            let mcp = daemon::McpSetup {
                exe: std::env::current_exe().context("finding the drover executable")?,
                socket: std::fs::canonicalize(&socket)?,
                dir: std::fs::canonicalize(&state_dir)?.join("mcp"),
            };
            let d = tokio::spawn(daemon::run(unix, store, herdr, mcp));
            println!("Drover hub");
            println!("  web UI:        http://{}", tcp.local_addr()?);
            println!("  daemon socket: {}", socket.display());
            println!(
                "  state:         {}",
                state::state_path(&state_dir).display()
            );
            println!("  herdr session: {herdr_session}");
            println!("  login token:   {token}");
            let app = http::router(socket, token);
            tokio::select! {
                r = axum::serve(tcp, app) => r?,
                r = d => r??,
            }
            Ok(())
        }
    }
}

fn load_or_create_token(path: &std::path::Path) -> Result<String> {
    use std::io::Write;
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
