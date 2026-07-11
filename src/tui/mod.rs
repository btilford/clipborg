use anyhow::{Result, bail};
use rusqlite::Connection;

use crate::config::Config;

pub fn run(_conn: &Connection, _config: &Config) -> Result<()> {
    bail!("TUI not implemented yet");
}
