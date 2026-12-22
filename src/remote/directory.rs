//! Hosted operations that do not depend on the caller's working directory.
use super::{
    client::{api_output, RemoteClient},
    protocol::ApiOutput,
};
use crate::{
    cli::{qualified_task, Browser, DirectoryCommand},
    AppError,
};
use http::Method;
use reqwest::Url;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) fn execute(
    command: &DirectoryCommand,
    root: &Path,
    client: &RemoteClient,
) -> Result<ApiOutput, AppError> {
    let read = |target: &str| api_output(client.read(Method::GET, target, b"")?);
    let write = |payload| {
        // An older server returns a plain 404 for this route, with no receipt
        // to resolve a pending write. Check before creating the recovery file.
        if !client.info()?["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == "task-links-v1"))
        {
            return Err(AppError::ServerUpgradeRequired(
                "update tasks-server to a version with task links".into(),
            ));
        }
        client.write(root, Method::POST, "/v1/links", payload)
    };
    match command {
        DirectoryCommand::Projects { code: None } => read("/v1/directory"),
        DirectoryCommand::Projects { code: Some(code) } => read(&format!("/v1/directory?key={code}")),
        DirectoryCommand::Report { hours, limit, changes_offset, decisions_offset } => read(&format!(
            "/v1/report?hours={hours}&limit={limit}&changes_offset={changes_offset}&decisions_offset={decisions_offset}"
        )),
        DirectoryCommand::Links { source } => read(&format!("/v1/links/{source}")),
        DirectoryCommand::Link { source, target, kind } => {
            write(link_payload(source, target, kind.as_deref())?)
        }
        DirectoryCommand::Unlink { source, link_id } => write(json!({"source": source, "remove": link_id})),
        DirectoryCommand::OpenLink { source, link_id, browser, profile } => {
            let reply = read(&format!("/v1/links/{source}"))?;
            let url = selected_url(&reply.output["data"], source, *link_id)?;
            let args = browser_args(*browser, profile, url)?;
            // Launch independently. Waiting for the browser to exit would hold
            // the CLI open for the entire browsing session.
            let _browser = Command::new(browser_program(*browser)?)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| AppError::io_op("launch the selected browser", e))?;
            Ok(ApiOutput {
                output: json!({"schema_version":1,"project_id":null,
                    "data":{"command":"open_link","source":source,"id":link_id,"launched":true}}),
                text: format!("Launched browser for link {link_id} on {source}.\n"),
                catalog_name: None,
            })
        }
    }
}

fn link_payload(source: &str, target: &str, kind: Option<&str>) -> Result<Value, AppError> {
    let kind = kind.unwrap_or(if target.contains("://") {
        "issue"
    } else {
        "relates"
    });
    let target = match kind {
        "relates" => {
            let other = qualified_task(target).map_err(|_| {
                AppError::validation(
                    "a relationship requires a project-qualified task ID such as APP-12",
                )
            })?;
            if source == other {
                return Err(AppError::validation("a task cannot relate to itself"));
            }
            other
        }
        "issue" | "evidence" => {
            validate_url(target)?;
            target.to_owned()
        }
        _ => return Err(AppError::validation("unknown link kind")),
    };
    Ok(json!({"source":source,"kind":kind,"target":target}))
}

fn selected_url<'a>(data: &'a Value, source: &str, id: i64) -> Result<&'a str, AppError> {
    let invalid = || AppError::validation("invalid task link response");
    if data["command"] != "links" || data["source"] != source {
        return Err(invalid());
    }
    let mut matching = data["items"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|item| item["id"] == id);
    let item = matching
        .next()
        .ok_or_else(|| AppError::NotFound(format!("link {id} not found on {source}")))?;
    if matching.next().is_some() {
        return Err(invalid());
    }
    if !matches!(item["kind"].as_str(), Some("issue" | "evidence")) {
        return Err(AppError::validation(
            "only issue and evidence links open in a browser",
        ));
    }
    item["target"].as_str().ok_or_else(invalid)
}

pub(crate) fn validate_url(value: &str) -> Result<(), AppError> {
    if value.len() > 2048
        || value.contains(['"', '\\'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
        || !value.split_once("://").is_some_and(|(scheme, rest)| {
            (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
                && !rest.starts_with('/')
        })
        || !Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
    {
        return Err(AppError::validation(
            "use an absolute HTTP(S) URL without credentials or spaces (maximum 2048 bytes)",
        ));
    }
    Ok(())
}

fn browser_args(browser: Browser, profile: &str, target: &str) -> Result<Vec<String>, AppError> {
    // Validate again on read. Never treat a stored URL or a browser profile
    // as a shell command, executable, path or switch.
    validate_url(target)?;
    if profile.trim().is_empty()
        || profile.trim() != profile
        || profile.starts_with(['-', '.'])
        || profile.contains(['/', '\\', '"', ':'])
        || profile.chars().any(char::is_control)
    {
        return Err(AppError::validation(
            "select a browser profile by name, without paths or options",
        ));
    }
    Ok(match browser {
        Browser::Chrome | Browser::Edge => vec![
            format!("--profile-directory={profile}"),
            "--new-window".into(),
            target.into(),
        ],
        Browser::Firefox => vec![
            "-P".into(),
            profile.into(),
            "-new-tab".into(),
            target.into(),
        ],
        Browser::FirefoxContainer => {
            // Match ToDoApp's Open URL in Container handler. Encode each
            // parameter separately, including the target's own query.
            let encode = |s: &str| {
                let mut out = String::new();
                for byte in s.bytes() {
                    if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                        out.push(char::from(byte));
                    } else {
                        out.push_str(&format!("%{byte:02X}"));
                    }
                }
                out
            };
            vec![format!(
                "ext+container:name={}&url={}",
                encode(profile),
                encode(target)
            )]
        }
    })
}

fn browser_program(browser: Browser) -> Result<PathBuf, AppError> {
    let (windows, linux) = match browser {
        Browser::Edge => ("Microsoft/Edge/Application/msedge.exe", "microsoft-edge"),
        Browser::Chrome => ("Google/Chrome/Application/chrome.exe", "google-chrome"),
        Browser::Firefox | Browser::FirefoxContainer => ("Mozilla Firefox/firefox.exe", "firefox"),
    };
    let roots: Vec<PathBuf> = if cfg!(windows) {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect()
    } else if std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::env::var_os("WSL_INTEROP").is_some()
    {
        vec![
            "/mnt/c/Program Files".into(),
            "/mnt/c/Program Files (x86)".into(),
        ]
    } else {
        return Ok(PathBuf::from(linux));
    };
    roots
        .into_iter()
        .filter(|root| root.is_absolute())
        .map(|root| root.join(windows))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            AppError::NotFound(
                "selected browser not found in the standard Windows installation folders".into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command as TaskCommand};
    use clap::Parser;

    #[test]
    fn commands_require_qualified_ids_and_bounded_options() {
        let cli = Cli::try_parse_from(["tasks", "links", "app-12", "--format", "json"]).unwrap();
        assert!(
            matches!(cli.command, TaskCommand::Directory(DirectoryCommand::Links { source }) if source == "APP-012")
        );
        for args in [
            &["projects", "AB?key=XYZ"][..],
            &["links", "1"],
            &["link", "T-1", "APP-12"],
            &["link", "APP-0", "UI-1"],
            &["link", "APP-1", "UI-1", "--kind", "blocks"],
            &["unlink", "APP-1", "0"],
            &["report", "--hours", "0"],
            &["report", "--limit", "201"],
            &["report", "--decisions-offset", "-1"],
            &["open-link", "APP-1", "1", "--browser", "edge"],
            &["open-link", "APP-1", "1", "--profile", "Default"],
        ] {
            assert!(
                Cli::try_parse_from(["tasks"].iter().chain(args)).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn relationships_are_distinct_from_external_urls() {
        let payload = |target, kind| link_payload("APP-012", target, kind);
        assert_eq!(
            payload("ui-8", None).unwrap(),
            json!({"source":"APP-012","kind":"relates","target":"UI-008"})
        );
        assert_eq!(
            payload("https://example.test/1", None).unwrap()["kind"],
            "issue"
        );
        assert_eq!(
            payload("https://example.test/2", Some("evidence")).unwrap()["kind"],
            "evidence"
        );
        assert!(payload("app-12", None).is_err());
        assert!(payload("12", None).is_err());
        assert!(payload("https://example.test/1", Some("relates")).is_err());
        assert!(payload("UI-4", Some("issue")).is_err());
    }

    #[test]
    fn url_limit_counts_utf8_bytes() {
        let mut target = "https://example.test/".to_owned();
        target.push_str(&"x".repeat(2048 - target.len() - "Ω".len()));
        target.push('Ω');
        assert_eq!(target.len(), 2048);
        assert!(validate_url(&target).is_ok());
        target.push('x');
        assert!(validate_url(&target).is_err());
    }

    #[test]
    fn only_a_unique_url_on_the_requested_task_can_be_opened() {
        let issue = json!({"id":4,"kind":"issue","target":"https://example.test/4"});
        let mut data = json!({"command":"links","source":"UI-001","items":[
            {"id":5,"kind":"relates","target":"APP-001"},issue
        ]});
        assert_eq!(
            selected_url(&data, "UI-001", 4).unwrap(),
            "https://example.test/4"
        );
        assert!(selected_url(&data, "UI-002", 4).is_err());
        assert!(selected_url(&data, "UI-001", 5).is_err());
        assert!(selected_url(&data, "UI-001", 6).is_err());
        data["items"] = json!([issue, issue]);
        assert!(selected_url(&data, "UI-001", 4).is_err());
    }

    #[test]
    fn browser_arguments_keep_profiles_and_urls_separate() {
        let target = "https://example.test/?x=1&y=2#z";
        assert_eq!(
            browser_args(Browser::Edge, "Profile 1", target).unwrap(),
            ["--profile-directory=Profile 1", "--new-window", target]
        );
        assert_eq!(
            browser_args(Browser::Firefox, "Client A", target).unwrap(),
            ["-P", "Client A", "-new-tab", target]
        );
        assert_eq!(browser_args(Browser::FirefoxContainer, "A & B", target).unwrap(),
            ["ext+container:name=A%20%26%20B&url=https%3A%2F%2Fexample.test%2F%3Fx%3D1%26y%3D2%23z"]);
        for profile in ["", " ", "../path", "..\\path", "--switch", "x\"y", "x\ny"] {
            assert!(
                browser_args(Browser::Chrome, profile, target).is_err(),
                "{profile:?}"
            );
        }
        for url in [
            "javascript:alert(1)",
            "file:///tmp/x",
            "https://user:pass@example.test/",
            "https:invalid/?url=https://example.test",
            "https:///example.test",
            "https://ex.test/?a=\n",
            "https://ex.test/\" --switch",
            "--new-window",
            "http:\\example.test",
        ] {
            assert!(
                browser_args(Browser::Edge, "Default", url).is_err(),
                "{url:?}"
            );
        }
    }
}
