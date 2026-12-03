mod assets;
mod cli;
mod config;
mod openapi;
mod parser;
mod server;
mod spec_watcher;
mod watcher;

use clap::Parser;

#[tokio::main]
async fn main() {
    let cli = cli::Cli::parse();
    if let Err(error) = cli::run(cli).await {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}
