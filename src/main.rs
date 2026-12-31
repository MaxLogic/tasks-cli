#![forbid(unsafe_code)]
// `print!` panics when the stdout reader is gone; use `output::write_stdout`.
#![deny(clippy::print_stdout)]

use clap::{error::ErrorKind, Parser};
use std::io::Read;
use tasks_cli::cli::{AttachmentCommand, Cli, Command, OutputFormat, RulesCommand, ViewerCommand};
use tasks_cli::error::AppError;
use tasks_cli::output::write_stdout;
use tasks_cli::registry;

fn execute(cli: Cli) -> Result<(), AppError> {
    if let Command::ContextHook {
        harness,
        client_dir,
    } = &cli.command
    {
        let root = client_dir
            .clone()
            .or_else(tasks_cli::attribution::client_dir);
        let mut input = Vec::new();
        if std::io::stdin()
            .take(16_385)
            .read_to_end(&mut input)
            .is_ok()
        {
            if let Some(root) = root {
                // Metadata is optional: malformed input or unavailable profile
                // storage must not block the harness's actual tool call.
                if let Ok(path) = tasks_cli::attribution::write_hook(&root, harness, &input) {
                    if harness == "claude-code" {
                        let _ = tasks_cli::attribution::publish_claude_environment(&input, &path);
                    }
                }
            }
        }
        return Ok(());
    }
    if let Command::ContextSetup { harness } = &cli.command {
        write_stdout(format!(
            "{}\n",
            tasks_cli::attribution::setup_preview(harness)
        ))?;
        return Ok(());
    }
    let mutation = matches!(
        &cli.command,
        Command::Init { .. }
            | Command::Create { .. }
            | Command::Update(_)
            | Command::Restore { .. }
            | Command::ProjectKey { set: Some(_) }
            | Command::Rules(RulesCommand::Set { .. })
            | Command::Viewer(ViewerCommand::Update { .. })
            | Command::Viewer(ViewerCommand::Archive { .. })
            | Command::Attachment(AttachmentCommand::Add { .. } | AttachmentCommand::Detach { .. })
    );
    if mutation {
        tasks_cli::attribution::initialize(matches!(&cli.command, Command::Viewer(_)));
    }
    if matches!(cli.command, Command::Viewer(_)) && cli.format != OutputFormat::Json {
        return Err(AppError::Usage(
            "viewer commands are JSON-only; add --format json to the command line".to_string(),
        ));
    }
    let client_root = cli
        .data_root
        .clone()
        .unwrap_or_else(registry::default_data_root);
    if let Command::Remote(command) = &cli.command {
        return tasks_cli::remote::command::setup(&cli, &client_root, command);
    }
    let profile = tasks_cli::remote::config::load(&client_root)?;
    tasks_cli::remote::command::execute(&cli, &client_root, &profile)
}

fn json_requested(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--format=json")
        || args
            .windows(2)
            .any(|pair| pair[0] == "--format" && pair[1] == "json")
}

fn main() {
    let _telemetry = tasks_cli::telemetry::init_cli();
    let args = std::env::args().collect::<Vec<_>>();
    let json = json_requested(&args);
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            exit_after_output(write_stdout(error.to_string()), json);
        }
        Err(error) => {
            let error = AppError::Usage(error.to_string());
            if json {
                eprintln!("{}", error.json());
            } else {
                eprintln!("{}", error);
            }
            std::process::exit(error.exit_code());
        }
    };
    tasks_cli::telemetry::set_command_tag(cli.command.telemetry_name());
    let json = cli.format == OutputFormat::Json;
    let result = execute(cli);
    if result.is_err() {
        exit_after_output(result, json);
    }
}

/// Reports a command failure on stderr and exits with its code. A reader that
/// closed stdout early (`tasks show 1 | head`) is not a failure: the command
/// already finished, so exit 0 silently; a nonzero code would invite a retry
/// that duplicates a committed write.
fn exit_after_output(result: Result<(), AppError>, json: bool) -> ! {
    match result {
        Ok(()) | Err(AppError::OutputClosed) => std::process::exit(0),
        Err(error) => {
            if json {
                eprintln!("{}", error.json());
            } else {
                eprintln!("{}", error);
            }
            std::process::exit(error.exit_code());
        }
    }
}
