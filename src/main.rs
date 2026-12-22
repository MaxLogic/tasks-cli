#![forbid(unsafe_code)]
// `print!` panics when the stdout reader is gone; use `output::write_stdout`.
#![deny(clippy::print_stdout)]

use clap::{error::ErrorKind, Parser};
use std::io::Read;
use std::path::{Path, PathBuf};
use tasks_cli::cli::{AttachmentCommand, Cli, Command, OutputFormat, RulesCommand, ViewerCommand};
use tasks_cli::error::AppError;
use tasks_cli::interop;
use tasks_cli::markdown;
use tasks_cli::model::{ImportProblem, ImportReport, ProblemCounts, TaskStatus, TaskUpdate};
use tasks_cli::output::{write_stdout, CommandPayload, Envelope, ImportFileReport, ShowPayload};
use tasks_cli::registry;
use tasks_cli::store::Store;

fn read_input(path: &Path) -> Result<Vec<u8>, AppError> {
    if path == Path::new("-") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|error| AppError::io_op("read the import source from stdin", error))?;
        Ok(bytes)
    } else {
        std::fs::read(path).map_err(|error| AppError::io_path("read", path, error))
    }
}

fn read_text(path: &Path) -> Result<String, AppError> {
    String::from_utf8(read_input(path)?).map_err(|error| {
        AppError::Validation(format!(
            "{} is not valid UTF-8 (first invalid byte at offset {}); convert it to UTF-8",
            path.display(),
            error.utf8_error().valid_up_to()
        ))
    })
}

/// Splits a comma-separated label option; normalization happens in the store.
fn split_labels(value: Option<&str>) -> Vec<String> {
    value
        .map(|text| {
            text.split(',')
                .filter(|label| !label.trim().is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn resolved_root(cli: &Cli) -> Result<PathBuf, AppError> {
    let root = cli
        .data_root
        .clone()
        .unwrap_or_else(registry::default_data_root);
    tasks_cli::storage::validate_storage_root(&root)
}

fn resolved_project(cli: &Cli, data_root: &Path) -> Result<String, AppError> {
    let env_project = std::env::var("TASKS_PROJECT").ok();
    let explicit = cli.project.as_deref().or(env_project.as_deref());
    registry::resolve_project(data_root, explicit, cli.route_root.as_deref())
}

fn envelope(
    project_id: Option<String>,
    data: CommandPayload,
    format: OutputFormat,
) -> Result<(), AppError> {
    keyed_envelope(project_id, None, data, format)
}

/// Prints a payload whose text form renders task IDs with the project key.
fn keyed_envelope(
    project_id: Option<String>,
    id_key: Option<&str>,
    data: CommandPayload,
    format: OutputFormat,
) -> Result<(), AppError> {
    let value = Envelope {
        schema_version: 1,
        project_id,
        data,
        id_key: id_key.map(str::to_owned),
    };
    write_stdout(match format {
        OutputFormat::Json => value.json() + "\n",
        OutputFormat::Text => value.text(),
    })
}

fn apply_update(
    store: &mut Store,
    project_id: String,
    format: OutputFormat,
    id: u64,
    expect_version: u64,
    changes: TaskUpdate,
) -> Result<(), AppError> {
    let ((id, resulting_status, version, event_id), task_state) =
        store.update_task_with_state(id, expect_version, changes)?;
    keyed_envelope(
        Some(project_id),
        store.project_key.as_deref(),
        CommandPayload::Update {
            id,
            display_id: store.display_id(id),
            status: resulting_status.to_string(),
            version,
            event_id,
            task_state,
        },
        format,
    )
}

fn import_payload(
    files: &[PathBuf],
    reports: Vec<ImportReport>,
    problems: Vec<ImportProblem>,
    problem_counts: ProblemCounts,
    already_imported: bool,
    applied: bool,
) -> CommandPayload {
    let mut reports = reports.into_iter();
    if files.len() == 1 {
        if let Some(report) = reports.next() {
            return CommandPayload::Import {
                path: files[0].display().to_string(),
                report,
                problems,
                problem_counts,
                already_imported,
                applied,
            };
        }
    }
    let entries = files
        .iter()
        .zip(reports)
        .map(|(path, report)| ImportFileReport {
            path: path.display().to_string(),
            report,
        })
        .collect();
    CommandPayload::ImportBatch {
        files: entries,
        problems,
        problem_counts,
        already_imported,
        applied,
    }
}

/// Dispatch the additive `tasks viewer` group. Every command below requires
/// `--format json`, which `execute` enforces before reaching this function.
fn execute_viewer(cli: &Cli, command: &ViewerCommand) -> Result<(), AppError> {
    match command {
        ViewerCommand::Archive {
            unarchive,
            request_id,
        } => {
            if request_id.is_some() {
                return Err(AppError::Usage(
                    "request IDs require a remote viewer profile".into(),
                ));
            }
            let data_root = resolved_root(cli)?;
            let project_id = resolved_project(cli, &data_root)?;
            let payload = tasks_cli::viewer::archive_project(&data_root, &project_id, !unarchive)?;
            envelope(
                Some(project_id),
                CommandPayload::ViewerArchive(payload),
                cli.format,
            )?;
        }
        ViewerCommand::Info => {
            envelope(
                None,
                CommandPayload::ViewerInfo(tasks_cli::viewer::info()),
                cli.format,
            )?;
        }
        ViewerCommand::Projects { request_file } => {
            let data_root = resolved_root(cli)?;
            let payload = tasks_cli::viewer::projects(&data_root, request_file)?;
            envelope(None, CommandPayload::ViewerProjects(payload), cli.format)?;
        }
        ViewerCommand::Tasks { request_file } => {
            let data_root = resolved_root(cli)?;
            let project_id = resolved_project(cli, &data_root)?;
            let payload = tasks_cli::viewer::tasks(&data_root, &project_id, request_file)?;
            envelope(
                Some(project_id),
                CommandPayload::ViewerTasks(payload),
                cli.format,
            )?;
        }
        ViewerCommand::Show { id } => {
            let data_root = resolved_root(cli)?;
            let project_id = resolved_project(cli, &data_root)?;
            let payload = tasks_cli::viewer::show(&data_root, &project_id, id)?;
            envelope(
                Some(project_id),
                CommandPayload::ViewerShow(payload),
                cli.format,
            )?;
        }
        ViewerCommand::Update { request_file } => {
            let data_root = resolved_root(cli)?;
            let project_id = resolved_project(cli, &data_root)?;
            let payload = tasks_cli::viewer::update(&data_root, &project_id, request_file)?;
            envelope(
                Some(project_id),
                CommandPayload::ViewerUpdate(payload),
                cli.format,
            )?;
        }
        ViewerCommand::Recovery
        | ViewerCommand::Reconcile { .. }
        | ViewerCommand::Acknowledge { .. } => {
            return Err(AppError::Usage(
                "receipt recovery requires a remote viewer profile".into(),
            ));
        }
    }
    Ok(())
}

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
            | Command::Import { apply: true, .. }
            | Command::BulkImport { apply: true, .. }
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
    #[cfg(feature = "remote")]
    {
        if let Command::Remote(command) = &cli.command {
            return tasks_cli::remote::command::setup(&cli, &client_root, command);
        }
        let profile = tasks_cli::remote::config::load(&client_root)?;
        if matches!(profile, tasks_cli::remote::config::Profile::Remote { .. }) {
            return tasks_cli::remote::command::execute(&cli, &client_root, &profile);
        }
    }
    #[cfg(not(feature = "remote"))]
    if match std::fs::symlink_metadata(client_root.join("client.toml")) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    } {
        return Err(AppError::Remote {
            code: "remote_configuration",
            message: "this build lacks remote profile support; use the standard tasks build".into(),
            request_id: None,
        });
    }
    if interop::has_backend(&cli) && !interop::should_delegate(&cli) {
        return Err(AppError::Interop(
            "cannot use the Windows backend: --windows-exe or TASKS_WINDOWS_EXE is set, but this is not WSL; run the command on Windows, or run it from WSL"
                .to_string(),
        ));
    }
    if interop::should_delegate(&cli) {
        let code = interop::delegate(&cli)?;
        std::process::exit(code);
    }
    // Production never creates a private backlog when enrollment is missing.
    // Debug fixtures keep the legacy engine for migration regression tests.
    if !cfg!(any(debug_assertions, feature = "test-hooks"))
        && !matches!(&cli.command, Command::Viewer(ViewerCommand::Info))
    {
        return Err(AppError::validation(
            "an enrolled server profile is required; run tasks remote configure --help",
        ));
    }
    if let Command::Viewer(command) = &cli.command {
        // `viewer info` answers without touching a data root or a store.
        return execute_viewer(&cli, command);
    }
    if let Command::Attachment(command) = &cli.command {
        return tasks_cli::attachment::command::execute(&cli, command);
    }
    let data_root = resolved_root(&cli)?;
    match &cli.command {
        #[cfg(feature = "remote")]
        Command::Directory(_) => {
            return Err(AppError::validation("configure a hosted profile with tasks remote configure before using cross-project commands"));
        }
        Command::Init { root, key } => {
            let mut explicit_project = cli
                .project
                .as_deref()
                .map(|value| {
                    uuid::Uuid::parse_str(value).map_err(|error| {
                        AppError::Usage(format!(
                            "--project '{value}' is not a UUID ({error}); pass the UUID printed by tasks init, or omit --project to generate one"
                        ))
                    })
                })
                .transpose()?;
            if let Some(identity_project) = registry::project_identity_at_root(root)? {
                if let Some(requested) = explicit_project {
                    if requested != identity_project {
                        return Err(AppError::Validation(format!(
                            "{} already selects project {}; refusing to initialize it as {requested}",
                            root.join(".tasks.json").display(),
                            identity_project
                        )));
                    }
                } else {
                    explicit_project = Some(identity_project);
                }
            }
            let info = registry::init_root(&data_root, root, explicit_project, Some(key))?;
            registry::write_project_identity(root, &info.project_id)?;
            envelope(
                Some(info.project_id.to_string()),
                CommandPayload::Init {
                    project_id: info.project_id.to_string(),
                    project_key: info.project_key.clone(),
                    db_path: info.db_path.display().to_string(),
                },
                cli.format,
            )?;
        }
        Command::ProjectKey { set } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let payload = match set {
                None => CommandPayload::ProjectKey {
                    project_key: Store::open_readonly(&data_root, &project_id)?.project_key,
                    previous_key: None,
                },
                Some(key) => {
                    // Check and write under the registry lock, like init, so two
                    // projects can never claim one key.
                    let previous = registry::with_registry_lock(&data_root, |root| {
                        let mut store = Store::open_rw(root, &project_id)?;
                        let update =
                            tasks_cli::keys::ensure_available(root, key, Some(&store.project_id))?;
                        let previous = store.set_project_key(key)?;
                        update.store(root);
                        Ok(previous)
                    })?;
                    CommandPayload::ProjectKey {
                        project_key: Some(key.clone()),
                        previous_key: Some(previous),
                    }
                }
            };
            envelope(Some(project_id), payload, cli.format)?;
        }
        Command::Bind { root, project } => {
            let project_id = registry::bind_root(&data_root, root, Some(project.clone()))?;
            envelope(
                Some(project_id.clone()),
                CommandPayload::Bind {
                    project_id,
                    root: root.display().to_string(),
                },
                cli.format,
            )?;
        }
        Command::List {
            open,
            needs_human,
            label,
            status,
            after,
            limit,
        } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let status_text = status.as_ref().map(ToString::to_string);
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let page = store.select_tasks(
                status_text.as_deref(),
                *after,
                limit.unwrap_or(20),
                label.as_deref(),
                *open,
                *needs_human,
            )?;
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                CommandPayload::List {
                    items: page.items,
                    has_more: page.has_more,
                    next_after: page.next_after,
                },
                cli.format,
            )?;
        }
        Command::Unlocks { offset, limit } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let page = store.unlocks(*offset, limit.unwrap_or(20))?;
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                CommandPayload::Unlocks {
                    items: page.items,
                    has_more: page.has_more,
                    next_offset: page.next_after,
                },
                cli.format,
            )?;
        }
        Command::Search {
            text,
            after,
            limit,
            ranked,
            prefix,
            offset,
            label,
        } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let payload = if *ranked {
                let page = store.search_ranked(
                    text,
                    *prefix,
                    label.as_deref(),
                    offset.unwrap_or(0),
                    limit.unwrap_or(20),
                )?;
                CommandPayload::SearchRanked {
                    items: page.items,
                    has_more: page.has_more,
                    next_offset: page.next_after,
                }
            } else {
                let page = store.search_tasks_with_label(
                    text,
                    *after,
                    limit.unwrap_or(20),
                    label.as_deref(),
                )?;
                CommandPayload::Search {
                    items: page.items,
                    has_more: page.has_more,
                    next_after: page.next_after,
                }
            };
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                payload,
                cli.format,
            )?;
        }
        Command::Enrich { .. } | Command::EnrichClipboard => {
            let project_id = resolved_project(&cli, &data_root)?;
            let store = Store::open_readonly(&data_root, &project_id)?;
            let clipboard = matches!(cli.command, Command::EnrichClipboard);
            let input = if let Command::Enrich { file } = &cli.command {
                let reader: Box<dyn Read> = if file == Path::new("-") {
                    Box::new(std::io::stdin())
                } else {
                    Box::new(
                        std::fs::File::open(file)
                            .map_err(|e| AppError::io_path("read", file, e))?,
                    )
                };
                let mut bytes = Vec::new();
                reader
                    .take(tasks_cli::enrich::MAX_INPUT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                String::from_utf8(bytes).map_err(|_| {
                    AppError::Validation("enrichment input is not valid UTF-8".into())
                })?
            } else {
                tasks_cli::clipboard::read_text()?
            };
            let result = tasks_cli::enrich::enrich_with(
                &store.conn,
                &input,
                tasks_cli::enrich::EnrichContext {
                    own_key: store.project_key.as_deref(),
                    own_project: Some(&store.project_id),
                    data_root: Some(&store.data_root),
                },
            )?;
            if clipboard {
                tasks_cli::clipboard::replace_text(&input, &result.text)?;
            }
            if !result.unknown_refs.is_empty() {
                eprintln!(
                    "Unknown task IDs left unchanged: {}",
                    result.unknown_refs.join(", ")
                );
            }
            if cli.format == OutputFormat::Json {
                envelope(
                    Some(project_id),
                    CommandPayload::Enrich {
                        text: result.text,
                        replacements: result.replacements,
                        unknown_ids: result.unknown_ids,
                        unknown_refs: result.unknown_refs,
                        clipboard,
                    },
                    cli.format,
                )?;
            } else if clipboard {
                write_stdout(format!(
                    "Enriched {} task references in the clipboard.\n",
                    result.replacements
                ))?;
            } else {
                write_stdout(&result.text)?;
            }
        }
        Command::Show { ids, rules } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let (mut tasks, rules) = store.show_tasks(ids, *rules)?;
            let (rule_version, rules) = match rules {
                Some(record) => (Some(record.version), Some(record.body)),
                None => (None, None),
            };
            let payload = if tasks.len() == 1 {
                CommandPayload::Show(ShowPayload {
                    task: tasks.remove(0),
                    rule_version,
                    rules,
                })
            } else {
                CommandPayload::ShowMany {
                    items: tasks,
                    rule_version,
                    rules,
                }
            };
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                payload,
                cli.format,
            )?;
        }
        Command::Compare {
            id,
            from_event,
            to_event,
        } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let id = store.resolve_ref(id)?;
            let before = store.task_snapshot(id, *from_event)?;
            let after = store.task_snapshot(id, *to_event)?;
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                CommandPayload::Compare(before.compare(&after)),
                cli.format,
            )?;
        }
        Command::History {
            id,
            after,
            limit,
            event,
        } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_readonly(&data_root, &project_id)?;
            let id = store.resolve_ref(id)?;
            let (page, selected) = store.history(id, *after, limit.unwrap_or(20), *event)?;
            let page = if let Some(event) = selected {
                tasks_cli::model::Pagination {
                    items: vec![event],
                    has_more: false,
                    next_after: None,
                }
            } else {
                page
            };
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                CommandPayload::History {
                    id,
                    display_id: store.display_id(id),
                    items: page.items,
                    has_more: page.has_more,
                    next_after: page.next_after,
                },
                cli.format,
            )?;
        }
        Command::ContextSetup { .. } | Command::ContextHook { .. } => {}
        Command::ProjectHistory { after, limit } => {
            let project_id = resolved_project(&cli, &data_root)?;
            let store = Store::open_readonly(&data_root, &project_id)?;
            let page = store.metadata_history(*after, limit.unwrap_or(20))?;
            keyed_envelope(
                Some(project_id),
                store.project_key.as_deref(),
                CommandPayload::ProjectHistory {
                    items: page.items,
                    has_more: page.has_more,
                    next_after: page.next_after,
                },
                cli.format,
            )?;
        }
        Command::Migrate => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = Store::open_for_migration(&data_root, &project_id)?;
            let (from_version, to_version, backup_path) = store.migrate()?;
            envelope(
                Some(project_id),
                CommandPayload::Migrate {
                    from_version,
                    to_version,
                    backup_path: backup_path.map(|path| path.display().to_string()),
                },
                cli.format,
            )?;
        }
        Command::BulkImport { .. } => {
            let options = match &cli.command {
                Command::BulkImport {
                    scan_root,
                    map_file,
                    report_dir,
                    exclude,
                    apply,
                    quarantine_dir,
                    delete_quarantined,
                    allow_partial,
                    source_schema,
                    key_map,
                } => tasks_cli::bulk::BulkOptions {
                    data_root: data_root.clone(),
                    scan_root: scan_root.clone(),
                    map_file: map_file.clone(),
                    report_dir: report_dir.clone(),
                    excludes: exclude.clone(),
                    apply: *apply,
                    quarantine_dir: quarantine_dir.clone(),
                    delete_quarantined: *delete_quarantined,
                    allow_partial: *allow_partial,
                    source_schema: *source_schema,
                    key_map: key_map.clone(),
                },
                _ => unreachable!(),
            };
            if options.delete_quarantined && !options.apply {
                return Err(AppError::Usage(
                    "bulk-import: --delete-quarantined requires --apply; run with --apply --quarantine-dir <dir> --delete-quarantined to move and then delete the sources"
                        .to_string(),
                ));
            }
            if options.delete_quarantined && options.quarantine_dir.is_none() {
                return Err(AppError::Usage(
                    "bulk-import: --delete-quarantined requires --quarantine-dir; pass the directory that should hold the quarantined sources"
                        .to_string(),
                ));
            }
            let report_dir = options.report_dir.display().to_string();
            let run = tasks_cli::bulk::run(options)?;
            let failed = run.failed;
            let unrecognized = run.summary.unrecognized;
            let failed_projects = run.summary.failed_projects;
            let strict_refusal = run.strict_refusal.clone();
            envelope(None, CommandPayload::BulkImport(run), cli.format)?;
            if let Some(message) = strict_refusal {
                return Err(AppError::Validation(message));
            }
            if failed > 0 {
                return Err(AppError::Validation(format!(
                    "{failed} candidate(s) were not migrated: {unrecognized} unrecognized and {failed_projects} failed apply or verification. Nothing was written for them; see {report_dir}/unrecognized.md for the reasons"
                )));
            }
        }
        _ => {
            let project_id = resolved_project(&cli, &data_root)?;
            let mut store = match &cli.command {
                Command::Rules(RulesCommand::Show)
                | Command::Export { .. }
                | Command::Import { apply: false, .. } => {
                    Store::open_readonly(&data_root, &project_id)?
                }
                Command::Doctor => Store::open_for_diagnostics(&data_root, &project_id)?,
                _ => Store::open_rw(&data_root, &project_id)?,
            };
            match cli.command.clone() {
                #[cfg(feature = "remote")]
                Command::Remote(_) | Command::Directory(_) => unreachable!(),
                Command::Create {
                    priority,
                    labels,
                    title,
                    body_file,
                    status,
                    deps,
                    clear_deps,
                } => {
                    let body = read_text(&body_file)?;
                    let deps = deps
                        .map(|v| store.resolve_ref_list(&v))
                        .transpose()?
                        .unwrap_or_default();
                    let deps = if clear_deps { Vec::new() } else { deps };
                    let status = status.unwrap_or(TaskStatus::Backlog);
                    let (id, version, event_id) = store.create_task_with_priority_labels(
                        &title,
                        &body,
                        status.clone(),
                        deps,
                        labels
                            .as_deref()
                            .map(tasks_cli::labels::parse)
                            .transpose()?
                            .unwrap_or_default(),
                        priority,
                    )?;
                    keyed_envelope(
                        Some(project_id),
                        store.project_key.as_deref(),
                        CommandPayload::Create {
                            id,
                            display_id: store.display_id(id),
                            status: status.to_string(),
                            version,
                            event_id,
                        },
                        cli.format,
                    )?;
                }
                Command::Update(tasks_cli::cli::UpdateArgs {
                    priority,
                    labels,
                    clear_labels,
                    add_label,
                    remove_label,
                    id,
                    expect_version,
                    title,
                    body_file,
                    status,
                    deps,
                    clear_deps,
                }) => {
                    let id = store.resolve_ref(&id)?;
                    let body = body_file.as_deref().map(read_text).transpose()?;
                    let deps = deps.map(|v| store.resolve_ref_list(&v)).transpose()?;
                    apply_update(
                        &mut store,
                        project_id,
                        cli.format,
                        id,
                        expect_version,
                        TaskUpdate {
                            priority,
                            labels: if clear_labels {
                                Some(Vec::new())
                            } else {
                                labels
                                    .as_deref()
                                    .map(tasks_cli::labels::parse)
                                    .transpose()?
                            },
                            title,
                            body,
                            status,
                            deps,
                            clear_deps,
                            add_labels: split_labels(add_label.as_deref()),
                            remove_labels: split_labels(remove_label.as_deref()),
                        },
                    )?;
                }
                Command::Restore {
                    id,
                    event,
                    expect_version,
                    fields,
                } => {
                    let id = store.resolve_ref(&id)?;
                    let changes = store.task_snapshot(id, event)?.changes(&fields)?;
                    apply_update(
                        &mut store,
                        project_id,
                        cli.format,
                        id,
                        expect_version,
                        changes,
                    )?;
                }
                Command::Rules(RulesCommand::Show) => envelope(
                    Some(project_id),
                    CommandPayload::RulesShow(store.rules_show()?),
                    cli.format,
                )?,
                Command::Rules(RulesCommand::Set {
                    body_file,
                    expect_version,
                }) => {
                    let version = store.rules_set(&read_text(&body_file)?, expect_version)?;
                    envelope(
                        Some(project_id),
                        CommandPayload::RulesSet { version },
                        cli.format,
                    )?;
                }
                Command::Import {
                    file: files,
                    apply,
                    expect_sha256,
                    map_file,
                    source_schema,
                } => {
                    if !expect_sha256.is_empty() && expect_sha256.len() != files.len() {
                        return Err(AppError::Usage(format!(
                            "import: {} --file source(s) but {} --expect-sha256 value(s); pass one --expect-sha256 per --file, in the same order",
                            files.len(),
                            expect_sha256.len()
                        )));
                    }
                    if files.len() > 1 && files.iter().any(|path| path.as_path() == Path::new("-"))
                    {
                        return Err(AppError::Usage(
                            "import: --file - (stdin) can be the only source; pass real paths to import several files"
                                .to_string(),
                        ));
                    }
                    let id_key = store.project_key.clone();
                    // Keys of the other projects, so a `### OTHER-N` heading is
                    // reported while `### ISO-8601 ...` stays text.
                    let other_keys = tasks_cli::keys::scan_cached(&store.data_root)?
                        .into_iter()
                        .filter(|project| project.project_id != store.project_id)
                        .filter_map(|project| project.key)
                        .collect::<Vec<_>>();
                    let mut parsed = Vec::with_capacity(files.len());
                    for (index, path) in files.iter().enumerate() {
                        let bytes = read_input(path)?;
                        let item = markdown::parse_for_project(
                            path.display().to_string(),
                            bytes,
                            map_file.as_deref(),
                            source_schema,
                            id_key.as_deref(),
                            other_keys.clone(),
                        )?;
                        if let Some(expected) = expect_sha256.get(index) {
                            if !expected.eq_ignore_ascii_case(&item.source_hash) {
                                return Err(AppError::ShaMismatch {
                                    file: path.display().to_string(),
                                    expected: expected.clone(),
                                    actual: item.source_hash,
                                });
                            }
                        }
                        parsed.push(item);
                    }
                    markdown::resolve_create_task_deps_across(&mut parsed);
                    let mut problems = {
                        let refs: Vec<&markdown::ParsedImport> = parsed.iter().collect();
                        tasks_cli::problems::analyze(&refs)
                    };
                    let sources = parsed
                        .iter()
                        .map(|item| (item.source_name.clone(), item.source_hash.clone()))
                        .collect::<Vec<_>>();
                    let (state_problems, already_imported) =
                        store.import_state_problems(&sources)?;
                    problems.extend(state_problems);
                    let problem_counts = ProblemCounts::of(&problems);
                    if apply {
                        if expect_sha256.len() != files.len() {
                            return Err(AppError::Usage(format!(
                                "import apply: {} --file source(s) but {} --expect-sha256 value(s); pass one --expect-sha256 per --file, in the same order",
                                files.len(),
                                expect_sha256.len()
                            )));
                        }
                        if files.iter().any(|path| path.as_path() == Path::new("-")) {
                            return Err(AppError::Usage(
                                "import apply: --apply cannot re-read --file - (stdin); pass a real path so the source can be hashed and verified before import"
                                    .to_string(),
                            ));
                        }
                        if !problems.is_empty() {
                            let details = problems
                                .iter()
                                .map(|problem| format!("- {}", problem.message))
                                .collect::<Vec<_>>()
                                .join("\n");
                            return Err(AppError::Validation(format!(
                                "import blocked by {}:\n{details}",
                                problem_counts.line()
                            )));
                        }
                        let mut reparsed = Vec::with_capacity(files.len());
                        for (index, path) in files.iter().enumerate() {
                            let reread = read_input(path)?;
                            let item = markdown::parse_for_project(
                                path.display().to_string(),
                                reread,
                                map_file.as_deref(),
                                source_schema,
                                id_key.as_deref(),
                                other_keys.clone(),
                            )?;
                            if !expect_sha256[index].eq_ignore_ascii_case(&item.source_hash) {
                                return Err(AppError::ShaMismatch {
                                    file: path.display().to_string(),
                                    expected: expect_sha256[index].clone(),
                                    actual: item.source_hash,
                                });
                            }
                            reparsed.push(item);
                        }
                        markdown::resolve_create_task_deps_across(&mut reparsed);
                        let (reports, already) =
                            store.import_apply_many(reparsed, &expect_sha256)?;
                        keyed_envelope(
                            Some(project_id),
                            id_key.as_deref(),
                            import_payload(
                                &files,
                                reports,
                                problems,
                                problem_counts,
                                already,
                                true,
                            ),
                            cli.format,
                        )?;
                        return Ok(());
                    }
                    let reports = store.import_preview_many(parsed);
                    keyed_envelope(
                        Some(project_id),
                        id_key.as_deref(),
                        import_payload(
                            &files,
                            reports,
                            problems,
                            problem_counts,
                            already_imported,
                            false,
                        ),
                        cli.format,
                    )?;
                }
                Command::Export { out } => {
                    let count = store.export_markdown(&out)?;
                    envelope(
                        Some(project_id),
                        CommandPayload::Export {
                            out: out.display().to_string(),
                            task_count: count,
                        },
                        cli.format,
                    )?;
                }
                Command::Backup { out } => {
                    let bytes = tasks_cli::backup::create(&mut store, &out)?;
                    envelope(
                        Some(project_id),
                        CommandPayload::Backup {
                            out: out.display().to_string(),
                            bytes,
                        },
                        cli.format,
                    )?;
                }
                Command::Doctor => {
                    let (db_path, project_id, schema_version, sqlite_version) = store.doctor()?;
                    // Diagnostics also supports older schemas without migrating them.
                    // A schema-9 query failure must still be reported as corruption.
                    let usage = if schema_version >= 9 {
                        store.attachment_usage()?
                    } else {
                        tasks_cli::model::AttachmentUsage {
                            attachment_blobs: 0,
                            attachment_stored_bytes: 0,
                            attachment_quota_bytes: tasks_cli::attachment::Limits::PRODUCTION
                                .project_stored_bytes,
                        }
                    };
                    envelope(
                        Some(project_id.clone()),
                        CommandPayload::Doctor {
                            db_path,
                            project_id,
                            schema_version,
                            sqlite_version,
                            attachment_blobs: usage.attachment_blobs,
                            attachment_stored_bytes: usage.attachment_stored_bytes,
                            attachment_quota_bytes: usage.attachment_quota_bytes,
                        },
                        cli.format,
                    )?;
                }
                Command::Attachment(_)
                | Command::Enrich { .. }
                | Command::EnrichClipboard
                | Command::List { .. }
                | Command::Unlocks { .. }
                | Command::Search { .. }
                | Command::Show { .. }
                | Command::Compare { .. }
                | Command::History { .. }
                | Command::ProjectHistory { .. }
                | Command::ContextSetup { .. }
                | Command::ContextHook { .. }
                | Command::Init { .. }
                | Command::ProjectKey { .. }
                | Command::Bind { .. }
                | Command::BulkImport { .. }
                | Command::Viewer(_)
                | Command::Migrate => unreachable!(),
            }
        }
    }
    Ok(())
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
    let result = execute(cli.clone());
    if result.is_err() {
        exit_after_output(result, cli.format == OutputFormat::Json);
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
