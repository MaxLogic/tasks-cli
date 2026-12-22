use crate::model::{ListCursor, Priority, SourceSchema, TaskStatus};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Shared SQLite task backlog for one project, independent of Git branches.
#[derive(Parser, Debug, Clone)]
#[command(
    name = "tasks",
    version = env!("TASKS_BUILD_VERSION"),
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Directory holding project databases (default: per-user data directory).
    #[arg(long, global = true)]
    pub data_root: Option<PathBuf>,
    /// Project UUID; default is the project bound to the current directory.
    #[arg(long, global = true)]
    pub project: Option<String>,
    /// Output format: compact text or one-line JSON.
    #[arg(long, global = true, value_enum, default_value = "text")]
    pub format: OutputFormat,
    /// From WSL: delegate to this Windows tasks.exe for the Windows store.
    #[arg(long, global = true)]
    pub windows_exe: Option<PathBuf>,
    #[arg(long, global = true, hide = true)]
    pub route_root: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    /// Line-oriented text for reading.
    Text,
    /// One compact JSON object for parsing.
    Json,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Attach files, inspect metadata, retrieve content or detach references.
    #[command(subcommand)]
    Attachment(AttachmentCommand),
    /// Configure remote access and recover pending write receipts.
    #[cfg(feature = "remote")]
    #[command(subcommand)]
    Remote(RemoteCommand),
    #[cfg(feature = "remote")]
    #[command(flatten)]
    Directory(DirectoryCommand),
    /// Preview silent context hook configuration; never edits harness settings.
    ContextSetup {
        /// Harness to configure: codex or claude-code.
        #[arg(long, value_parser = ["codex", "claude-code"])]
        harness: String,
    },
    /// Record allow-listed hook metadata from stdin without conversation output.
    #[command(hide = true)]
    ContextHook {
        /// Harness supplying the context: codex or claude-code.
        #[arg(long, value_parser = ["codex", "claude-code"])]
        harness: String,
        /// Private client configuration directory; defaults to the user profile.
        #[arg(long)]
        client_dir: Option<PathBuf>,
    },
    /// Create a project database and bind a root directory to it.
    Init {
        /// Directory to bind; receives a .tasks.json identity file.
        #[arg(long)]
        root: PathBuf,
        /// Project key for task IDs (KEY-N): 2-6 letters/digits, starting with a letter.
        #[arg(long, value_parser = project_key_arg)]
        key: String,
    },
    /// Print the project key, or change it with --set.
    ProjectKey {
        /// New key (2-6 letters/digits, starting with a letter); must be unused in the data root.
        #[arg(long, value_parser = project_key_arg)]
        set: Option<String>,
    },
    /// Bind another root directory to an existing project.
    Bind {
        /// Directory to bind.
        #[arg(long)]
        root: PathBuf,
        /// Project UUID to bind the directory to.
        #[arg(long)]
        project: String,
    },
    /// List runnable tasks (todo/in-progress, dependencies done or to-verify), priority then ID.
    List {
        /// Include every nonterminal task, regardless of readiness.
        #[arg(long, conflicts_with = "needs_human")]
        open: bool,
        /// Include nonterminal tasks labelled needs-human.
        #[arg(long)]
        needs_human: bool,
        /// Only tasks carrying this label.
        #[arg(long)]
        label: Option<String>,
        /// Only tasks in this status; bypasses readiness filtering.
        #[arg(long)]
        status: Option<TaskStatus>,
        /// Resume after this cursor (next_after, e.g. P2:T-123).
        #[arg(long)]
        after: Option<ListCursor>,
        /// Page size, 1-100 (default 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Rank open prerequisites by the work completing them would unlock.
    Unlocks {
        /// Skip this many ranked rows (next_offset).
        #[arg(long, default_value_t = 0)]
        offset: u64,
        /// Page size, 1-100 (default 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Search task titles and bodies; substring by default.
    Search {
        /// Text to find (case-insensitive).
        text: String,
        /// Full-text search ranked by relevance.
        #[arg(long)]
        ranked: bool,
        /// Match word prefixes (with --ranked).
        #[arg(long, requires = "ranked")]
        prefix: bool,
        /// Skip this many ranked rows (with --ranked).
        #[arg(long, requires = "ranked")]
        offset: Option<u64>,
        /// Only tasks carrying this label.
        #[arg(long)]
        label: Option<String>,
        /// Resume after this numeric task ID.
        #[arg(long, conflicts_with = "ranked")]
        after: Option<u64>,
        /// Page size, 1-100 (default 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Insert task titles after references in UTF-8 input; default input is stdin.
    Enrich {
        /// Input file, or - for stdin.
        #[arg(long, default_value = "-")]
        file: PathBuf,
    },
    /// Enrich clipboard text and put the result back on the clipboard.
    EnrichClipboard,
    /// Show one or more tasks in full; rules only with --rules.
    Show {
        /// Task IDs (KEY-N, T-N or N), shown in the given order.
        #[arg(required = true, num_args = 1..)]
        ids: Vec<String>,
        /// Also print the shared project rules, once.
        #[arg(long)]
        rules: bool,
    },
    /// Create a task; prints its ID, status, version and event ID.
    Create {
        /// P0 (highest) to P3.
        #[arg(long, value_enum, default_value = "P2")]
        priority: Priority,
        /// Comma-separated labels.
        #[arg(long)]
        labels: Option<String>,
        /// Task title.
        #[arg(long)]
        title: String,
        /// UTF-8 body file, or - for stdin.
        #[arg(long = "body-file")]
        body_file: PathBuf,
        /// Initial status (default draft).
        #[arg(long)]
        status: Option<TaskStatus>,
        /// Comma-separated prerequisite IDs (KEY-1,T-2,3).
        #[arg(long)]
        deps: Option<String>,
        /// Create with no dependencies.
        #[arg(long = "clear-deps", default_value_t = false, conflicts_with = "deps")]
        clear_deps: bool,
    },
    /// Change a task if its version still matches; exit 4 on a stale version.
    Update(UpdateArgs),
    /// Compare two history events of the same task.
    Compare {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// First event ID from history.
        #[arg(long)]
        from_event: u64,
        /// Second event ID from history.
        #[arg(long)]
        to_event: u64,
    },
    /// Apply a snapshot as a version-checked update. Attachments stay unchanged.
    Restore {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Source event ID from history.
        #[arg(long)]
        event: u64,
        /// Current task version, not the historical version.
        #[arg(long)]
        expect_version: u64,
        /// Comma-separated fields (default: all six editable fields).
        #[arg(long, value_enum, value_delimiter = ',')]
        fields: Vec<crate::history::Field>,
    },
    /// Page through a task's change events, with changed fields per event.
    History {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Resume after this event ID (next_after).
        #[arg(long)]
        after: Option<u64>,
        /// Page size, 1-100 (default 20).
        #[arg(long)]
        limit: Option<usize>,
        /// Show one event with its full snapshot.
        #[arg(long = "event")]
        event: Option<u64>,
    },
    /// Read the bounded project creation, key and import audit history.
    ProjectHistory {
        /// Resume after this metadata event ID.
        #[arg(long)]
        after: Option<u64>,
        /// Page size, 1-100 (default 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Read or replace the shared project rules.
    #[command(subcommand)]
    Rules(RulesCommand),
    /// Preview a Markdown ledger import; --apply commits it to an empty project.
    Import {
        /// Markdown source; repeat for several files.
        #[arg(long, required = true)]
        file: Vec<PathBuf>,
        /// Commit the import instead of previewing it.
        #[arg(long, default_value_t = false)]
        apply: bool,
        /// Source SHA-256 from the preview, once per file.
        #[arg(long = "expect-sha256")]
        expect_sha256: Vec<String>,
        /// Section-to-status map file.
        #[arg(long = "map-file")]
        map_file: Option<PathBuf>,
        /// Source ledger dialect.
        #[arg(long = "source-schema", value_enum, default_value = "canonical")]
        source_schema: SourceSchema,
    },
    /// Write a deterministic Markdown snapshot of the project.
    Export {
        /// Destination file; must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Scan a directory tree for Markdown ledgers and migrate them (dry run by default).
    BulkImport {
        /// Directory tree to scan.
        #[arg(long = "scan-root")]
        scan_root: PathBuf,
        /// Section-to-status map file.
        #[arg(long = "map-file")]
        map_file: PathBuf,
        /// Directory for run reports.
        #[arg(long = "report-dir")]
        report_dir: PathBuf,
        /// Glob to skip; repeatable.
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Initialize projects, import and verify.
        #[arg(long, default_value_t = false)]
        apply: bool,
        /// Move imported sources here after verification.
        #[arg(long = "quarantine-dir")]
        quarantine_dir: Option<PathBuf>,
        /// Delete sources after quarantine.
        #[arg(long = "delete-quarantined", default_value_t = false)]
        delete_quarantined: bool,
        /// Apply only the clean candidates when others have problems.
        #[arg(long = "allow-partial", default_value_t = false)]
        allow_partial: bool,
        /// Source ledger dialect.
        #[arg(long = "source-schema", value_enum, default_value = "canonical")]
        source_schema: SourceSchema,
        /// JSON object mapping each new project root to its key; required by --apply.
        #[arg(long = "key-map")]
        key_map: Option<PathBuf>,
    },
    /// Write a consistent SQLite backup.
    Backup {
        /// Destination file; must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Upgrade the database schema after a verified backup.
    Migrate,
    /// Print the database path, project ID and schema, and check integrity.
    Doctor,
    /// Additive JSON protocol for the tasks viewer; requires --format json.
    #[command(subcommand)]
    Viewer(ViewerCommand),
}

// Keep the large option group out of the parent clap builder's debug
// stack frame on Windows.
#[derive(Debug, Clone, clap::Args)]
pub struct UpdateArgs {
    /// P0 (highest) to P3.
    #[arg(long, value_enum)]
    pub priority: Option<Priority>,
    /// Replace all labels with this comma-separated set.
    #[arg(long, conflicts_with_all = ["clear_labels", "add_label", "remove_label"])]
    pub labels: Option<String>,
    /// Remove every label.
    #[arg(long, conflicts_with_all = ["add_label", "remove_label"])]
    pub clear_labels: bool,
    /// Add these comma-separated labels, keeping the others.
    #[arg(long)]
    pub add_label: Option<String>,
    /// Remove these comma-separated labels, keeping the others.
    #[arg(long)]
    pub remove_label: Option<String>,
    /// Task ID (KEY-N, T-N or N).
    pub id: String,
    /// Version from list/show; the update fails if it changed.
    #[arg(long = "expect-version")]
    pub expect_version: u64,
    /// New title.
    #[arg(long)]
    pub title: Option<String>,
    /// Replacement body file, or - for stdin.
    #[arg(long = "body-file")]
    pub body_file: Option<PathBuf>,
    /// New status.
    #[arg(long)]
    pub status: Option<TaskStatus>,
    /// Replace dependencies with these comma-separated IDs.
    #[arg(long, conflicts_with = "clear_deps")]
    pub deps: Option<String>,
    /// Remove every dependency.
    #[arg(long = "clear-deps", default_value_t = false)]
    pub clear_deps: bool,
}
impl Command {
    /// Static subcommand label for diagnostics; never includes arguments or task text.
    pub fn telemetry_name(&self) -> &'static str {
        match self {
            Self::Attachment(_) => "attachment",
            #[cfg(feature = "remote")]
            Self::Remote(_) => "remote",
            #[cfg(feature = "remote")]
            Self::Directory(command) => match command {
                DirectoryCommand::Projects { .. } => "projects",
                DirectoryCommand::Report { .. } => "report",
                DirectoryCommand::Links { .. } => "links",
                DirectoryCommand::Link { .. } => "link",
                DirectoryCommand::Unlink { .. } => "unlink",
                DirectoryCommand::OpenLink { .. } => "open-link",
            },
            Self::ContextSetup { .. } => "context-setup",
            Self::ContextHook { .. } => "context-hook",
            Self::Init { .. } => "init",
            Self::ProjectKey { .. } => "project-key",
            Self::Bind { .. } => "bind",
            Self::List { .. } => "list",
            Self::Unlocks { .. } => "unlocks",
            Self::Search { .. } => "search",
            Self::Enrich { .. } => "enrich",
            Self::EnrichClipboard => "enrich-clipboard",
            Self::Show { .. } => "show",
            Self::Create { .. } => "create",
            Self::Update(_) => "update",
            Self::Restore { .. } => "restore",
            Self::Compare { .. } => "compare",
            Self::History { .. } => "history",
            Self::ProjectHistory { .. } => "project-history",
            Self::Rules(_) => "rules",
            Self::Import { .. } => "import",
            Self::Export { .. } => "export",
            Self::BulkImport { .. } => "bulk-import",
            Self::Backup { .. } => "backup",
            Self::Migrate => "migrate",
            Self::Doctor => "doctor",
            Self::Viewer(_) => "viewer",
        }
    }
}

#[cfg(feature = "remote")]
#[derive(Subcommand, Debug, Clone)]
pub enum DirectoryCommand {
    /// List all hosted projects, including archived projects, or resolve one project code.
    Projects {
        /// Project code, for example APP.
        #[arg(value_parser = project_key_arg)]
        code: Option<String>,
    },
    /// Show recent changes and outstanding human decisions across projects.
    Report {
        /// Look back this many hours for changes. Decisions have no time limit.
        #[arg(long, default_value_t = 24, value_parser = clap::value_parser!(u32).range(1..=8760))]
        hours: u32,
        /// Rows per section, from 1 to 200.
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=200))]
        limit: u32,
        /// Skip this many changes.
        #[arg(long, default_value_t = 0)]
        changes_offset: u32,
        /// Skip this many pending decisions.
        #[arg(long, default_value_t = 0)]
        decisions_offset: u32,
    },
    /// List a task's relationships, external issues and evidence.
    Links {
        /// Project-qualified task ID, for example APP-12.
        #[arg(value_parser = qualified_task)]
        source: String,
    },
    /// Relate two tasks without blocking them, or record an external URL.
    Link {
        /// Project-qualified source task ID.
        #[arg(value_parser = qualified_task)]
        source: String,
        /// Project-qualified target task ID, or an HTTP(S) URL for an issue or evidence.
        target: String,
        /// Link type. Defaults to relates for a task or issue for a URL.
        #[arg(long, value_parser = ["relates", "issue", "evidence"])]
        kind: Option<String>,
    },
    /// Remove one link by its numeric ID.
    Unlink {
        /// Project-qualified source task ID.
        #[arg(value_parser = qualified_task)]
        source: String,
        /// Numeric ID from tasks links.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        link_id: i64,
    },
    /// Open an issue or evidence URL in a specific local browser profile.
    OpenLink {
        /// Project-qualified source task ID.
        #[arg(value_parser = qualified_task)]
        source: String,
        /// Numeric ID from tasks links.
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        link_id: i64,
        /// Browser to launch. Firefox containers require the ext+container handler.
        #[arg(long, value_enum)]
        browser: Browser,
        /// Edge/Chrome profile directory (e.g. "Profile 1"), Firefox profile or container name.
        #[arg(long)]
        profile: String,
    },
}

#[cfg(feature = "remote")]
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Browser {
    Edge,
    Chrome,
    Firefox,
    FirefoxContainer,
}

#[cfg(feature = "remote")]
pub(crate) fn qualified_task(value: &str) -> Result<String, String> {
    let task = crate::model::parse_task_ref(value)?;
    if task.key.is_none() || task.id == 0 || task.id > i64::MAX as u64 {
        return Err("use a project-qualified task ID such as APP-12".into());
    }
    Ok(crate::model::render_keyed_task_id(
        task.key.as_deref(),
        task.id,
    ))
}

#[cfg(feature = "remote")]
#[derive(Subcommand, Debug, Clone)]
pub enum RemoteCommand {
    /// Generate a fresh protected installation key; print public enrollment only.
    Keygen {
        /// New private directory for this installation's signing key.
        #[arg(long)]
        directory: PathBuf,
    },
    /// Verify an enrolled HTTPS server and save this data root's remote profile.
    Configure {
        /// Final HTTPS origin for the LAN or public route.
        #[arg(long)]
        server_url: String,
        /// Server UUID from server administration.
        #[arg(long)]
        server_id: uuid::Uuid,
        /// Credential UUID from public-key enrollment.
        #[arg(long)]
        credential_id: uuid::Uuid,
        /// Absolute protected Ed25519 PKCS#8 key file.
        #[arg(long)]
        credential_file: PathBuf,
        /// Optional absolute trusted private CA PEM bundle.
        #[arg(long)]
        private_ca: Option<PathBuf>,
        /// Connection deadline in seconds, 1-60.
        #[arg(long, default_value_t = 3)]
        connect_timeout_seconds: u64,
        /// Whole-request deadline in seconds, 1-300.
        #[arg(long, default_value_t = 15)]
        request_timeout_seconds: u64,
    },
    /// List outstanding request IDs without printing their task content.
    Pending,
    /// Resend an exact stored request/key to recover its original outcome.
    Reconcile {
        /// Pending request UUID reported by the failed invocation.
        request_id: uuid::Uuid,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ViewerCommand {
    /// Archive a project, or restore it with --unarchive.
    Archive {
        /// Restore an archived project.
        #[arg(long)]
        unarchive: bool,
        /// Frontend recovery identity for a remote archive mutation.
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
    },
    /// List retained remote changes without exposing task content.
    Recovery,
    /// Check the exact original remote change; never rebase its payload.
    Reconcile {
        /// UUID of the original pending mutation to check.
        request_id: uuid::Uuid,
    },
    /// Clear a confirmed change after the frontend has received its result.
    Acknowledge {
        /// UUID of the confirmed mutation whose local receipt may be cleared.
        request_id: uuid::Uuid,
    },
    /// Report the protocol version, operations and editable-field limits without opening a store.
    Info,
    /// Page through registry projects with per-project availability and statistics.
    Projects {
        /// JSON request file, or - for stdin.
        #[arg(long = "request-file")]
        request_file: PathBuf,
    },
    /// Page through one project's tasks with combined filters.
    Tasks {
        /// JSON request file, or - for stdin.
        #[arg(long = "request-file")]
        request_file: PathBuf,
    },
    /// Return the full task detail plus created_ms and updated_ms.
    Show {
        /// Task ID (KEY-N, T-N or N).
        id: String,
    },
    /// Apply one version-checked update over the six editable fields.
    Update {
        /// JSON request file, or - for stdin.
        #[arg(long = "request-file")]
        request_file: PathBuf,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum RulesCommand {
    /// Print the shared rules and their version.
    Show,
    /// Replace the shared rules if their version still matches.
    Set {
        /// UTF-8 rules file, or - for stdin.
        #[arg(long = "body-file")]
        body_file: PathBuf,
        /// Current rules version from rules show.
        #[arg(long = "expect-version")]
        expect_version: u64,
    },
}

fn project_key_arg(value: &str) -> Result<String, String> {
    crate::model::parse_project_key(value)
}

/// Attachment content never goes to stdout; get prints local paths only.
#[derive(Subcommand, Debug, Clone)]
pub enum AttachmentCommand {
    /// Attach files, stdin with a name, or clipboard image/files atomically.
    Add {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Current task version; refuses a stale write.
        #[arg(long)]
        expect_version: u64,
        /// Source file; repeat for a batch, or use - for stdin with --name.
        #[arg(
            long,
            required_unless_present = "clipboard",
            conflicts_with = "clipboard"
        )]
        file: Vec<PathBuf>,
        /// Display name, only with exactly one --file; required for stdin.
        #[arg(long, requires = "file", conflicts_with = "clipboard")]
        name: Option<String>,
        /// Capture an image or files from the clipboard.
        #[arg(long, conflicts_with_all = ["file", "name"])]
        clipboard: bool,
        /// Token from attachment clipboard; refuses if the clipboard changed.
        #[arg(long, requires = "clipboard", conflicts_with_all = ["file", "name"])]
        clipboard_token: Option<String>,
        /// Remote recovery UUID; requires a remote profile.
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
    },
    /// Page through retained attachment metadata in attachment ID order.
    List {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Also include detached references.
        #[arg(long)]
        all: bool,
        /// Resume after this attachment ID (A12, a12 or 12).
        #[arg(long)]
        after: Option<String>,
        /// Page size, 1-100 (default 100).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Verify attachments and write local files; stdout contains paths only.
    Get {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Attachment IDs (A12, a12 or 12); omitted means all retained.
        attachment: Vec<String>,
        /// Destination file or existing directory; - is refused.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Replace different existing content at an explicit destination.
        #[arg(long)]
        overwrite: bool,
    },
    /// Detach references while retaining their content and audit history.
    Detach {
        /// Task ID (KEY-N, T-N or N).
        id: String,
        /// Attachment IDs (A12, a12 or 12) to detach.
        #[arg(required = true, num_args = 1..)]
        attachment: Vec<String>,
        /// Current task version; refuses a stale write.
        #[arg(long)]
        expect_version: u64,
        /// Remote recovery UUID; requires a remote profile.
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
    },
    /// Inspect attachable clipboard image/files without opening a project.
    Clipboard,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn attachment_commands_parse_and_document_every_option() {
        use clap::CommandFactory;
        for (subcommand, options) in [
            (
                "add",
                vec![
                    "--expect-version",
                    "--file",
                    "--name",
                    "--clipboard",
                    "--clipboard-token",
                    "--request-id",
                ],
            ),
            ("list", vec!["--all", "--after", "--limit"]),
            ("get", vec!["--out", "--overwrite"]),
            ("detach", vec!["--expect-version", "--request-id"]),
            ("clipboard", vec![]),
        ] {
            let mut root = Cli::command();
            let group = root
                .find_subcommand_mut("attachment")
                .expect("attachment group");
            let command = group
                .find_subcommand_mut(subcommand)
                .expect("attachment command");
            let help = command.render_long_help().to_string();
            for option in options {
                assert!(help.contains(option), "{subcommand}: missing {option}");
            }
        }
        for tail in [
            vec![
                "add",
                "T-1",
                "--expect-version",
                "1",
                "--file",
                "a",
                "--file",
                "b",
            ],
            vec![
                "add",
                "1",
                "--expect-version",
                "1",
                "--file",
                "-",
                "--name",
                "stdin.txt",
            ],
            vec![
                "add",
                "1",
                "--expect-version",
                "1",
                "--clipboard",
                "--clipboard-token",
                "abcd",
            ],
            vec!["list", "1", "--all", "--after", "a12", "--limit", "100"],
            vec!["get", "1", "A1", "2", "--out", "dest", "--overwrite"],
            vec![
                "detach",
                "1",
                "A1",
                "a2",
                "--expect-version",
                "2",
                "--request-id",
                "00000000-0000-4000-8000-000000000001",
            ],
            vec!["clipboard"],
        ] {
            let args: Vec<_> = ["tasks", "attachment"].into_iter().chain(tail).collect();
            assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
        }
        for tail in [
            vec!["add", "1", "--expect-version", "1"],
            vec![
                "add",
                "1",
                "--expect-version",
                "1",
                "--clipboard",
                "--file",
                "a",
            ],
            vec![
                "add",
                "1",
                "--expect-version",
                "1",
                "--clipboard",
                "--name",
                "a",
            ],
            vec![
                "add",
                "1",
                "--expect-version",
                "1",
                "--file",
                "a",
                "--clipboard-token",
                "abcd",
            ],
            vec!["detach", "1", "--expect-version", "1"],
        ] {
            let args: Vec<_> = ["tasks", "attachment"].into_iter().chain(tail).collect();
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn init_requires_a_valid_key_and_uppercases_it() {
        assert!(Cli::try_parse_from(["tasks", "init", "--root", "x"]).is_err());
        assert!(Cli::try_parse_from(["tasks", "init", "--root", "x", "--key", "1AB"]).is_err());
        assert!(Cli::try_parse_from(["tasks", "init", "--root", "x", "--key", "T"]).is_err());
        let cli = Cli::try_parse_from(["tasks", "init", "--root", "x", "--key", "dak"]).unwrap();
        match cli.command {
            Command::Init { key, .. } => assert_eq!(key, "DAK"),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn global_options_are_available_before_commands() {
        let cli = Cli::try_parse_from(["tasks", "--format", "json", "list"]).unwrap();
        assert_eq!(cli.format, OutputFormat::Json);
    }

    #[test]
    fn every_command_and_visible_option_has_help() {
        use clap::CommandFactory;
        fn walk(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for arg in command.get_arguments() {
                let builtin = matches!(arg.get_id().as_str(), "help" | "version");
                if !arg.is_hide_set() && !builtin && arg.get_help().is_none() {
                    missing.push(format!("{path} {}", arg.get_id()));
                }
            }
            for sub in command.get_subcommands() {
                let name = format!("{path} {}", sub.get_name());
                if sub.get_about().is_none() {
                    missing.push(name.clone());
                }
                walk(sub, &name, missing);
            }
        }
        let mut missing = Vec::new();
        walk(&Cli::command(), "tasks", &mut missing);
        assert!(missing.is_empty(), "missing help: {missing:?}");
    }

    #[test]
    fn show_accepts_several_ids_and_rules_flag() {
        let cli = Cli::try_parse_from(["tasks", "show", "T-1", "T-2", "--rules"]).unwrap();
        match cli.command {
            Command::Show { ids, rules } => {
                assert_eq!(ids, ["T-1", "T-2"]);
                assert!(rules);
            }
            other => panic!("unexpected command {other:?}"),
        }
        assert!(Cli::try_parse_from(["tasks", "show"]).is_err());
    }

    #[test]
    fn global_options_are_available_after_commands() {
        let cli = Cli::try_parse_from(["tasks", "list", "--format", "json"]).unwrap();
        assert_eq!(cli.format, OutputFormat::Json);
    }
}
