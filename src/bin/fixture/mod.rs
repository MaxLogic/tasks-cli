//! Shared only by the hook-enabled synthetic fixture executables.
#[path = "../../../tests/support/hosted.rs"]
mod hosted;
#[path = "../../../tests/support/https.rs"]
mod https;
#[path = "../../../tests/support/pg.rs"]
pub mod pg;
use serde_json::Value;
use std::{io::Write, path::Path};
use tasks_cli::AppError;

pub fn prepare_client(root: &Path) -> Result<(), AppError> {
    std::fs::create_dir_all(root)?;
    if std::fs::read_dir(root)?.next().is_some() {
        return Err(AppError::validation(
            "provide an empty fixture client directory",
        ));
    }
    Ok(())
}

pub fn serve(schema: pg::Schema, root: &Path, mut payload: Value) -> Result<(), AppError> {
    let host = hosted::Host::enroll(schema, root)?;
    payload["server_id"] = serde_json::json!(host.server_id);
    wait_for_parent(&payload)
}

pub fn wait_for_parent(payload: &Value) -> Result<(), AppError> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{payload}")?;
    out.flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(())
}
