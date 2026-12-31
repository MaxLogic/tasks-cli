//! Loopback viewer and packaging harness. The fixture lives until stdin closes.
#![forbid(unsafe_code)]
mod fixture;
use clap::Parser;
use fixture::{pg, serve, wait_for_parent};
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
    /// Enroll an empty client directory against the in-process HTTPS fixture.
    #[arg(long, required_unless_present = "database_only")]
    data_root: Option<PathBuf>,
    /// Emit a private connection file for a separate, real server binary.
    #[arg(long, conflicts_with = "data_root")]
    database_only: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let scratch = tempfile::tempdir()?;
    if let Some(client) = args.data_root {
        fixture::prepare_client(&client)?;
        let schema = pg::Schema::new(scratch.path());
        serve(schema, &client, serde_json::json!({}))?;
    } else {
        let (_schema, config) = pg::test_schema(scratch.path());
        wait_for_parent(&serde_json::json!({"config":config}))?;
    }
    scratch.close()?;
    Ok(())
}
