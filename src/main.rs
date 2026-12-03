mod actions;
mod categorize;
mod cli;
mod config;
mod copyback;
mod daemon;
mod db;
mod editing;
mod highlight;
mod imagepreview;
mod init;
mod insert;
mod ipc;
mod llm;
mod logging;
mod metaedit;
mod platform;
mod registers;
mod remote;
mod secrets;
mod secure_fs;
mod sites;
mod theme;
mod tui;
mod uri;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "clipborg=info".into()),
        )
        .with_writer(|| logging::Writer)
        .init();
    cli::run()
}
