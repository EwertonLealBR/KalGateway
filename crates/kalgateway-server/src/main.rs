use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kalgateway_server::config::Config;
use kalgateway_server::{open_store, run};

#[derive(Debug, Parser)]
#[command(name = "kalgateway", version, about = "KalGateway AI gateway")]
struct Cli {
    /// Path to the bootstrap configuration file.
    #[arg(short, long, default_value = "kalgateway.yaml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the proxy, control and metrics listeners.
    Run,
    /// Apply pending store migrations and exit.
    Migrate,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load(&cli.config)?;
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    if let Some(count) = config.proxy.workers(cpus) {
        builder.worker_threads(count);
    }
    builder.build()?.block_on(async move {
        let telemetry = kalgateway_obs::init_tracing(
            &config.log_level,
            config
                .telemetry
                .otlp
                .as_ref()
                .map(|otlp| otlp.settings())
                .transpose()?,
        )?;

        match cli.command {
            Some(Command::Migrate) => {
                open_store(&config).await?;
                Ok(())
            }
            Some(Command::Run) | None => run(config, telemetry).await,
        }
    })
}
