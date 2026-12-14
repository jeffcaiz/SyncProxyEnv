use crate::process::{self, Instance, StopEvent};
use crate::registry;
use crate::registry::watch::{Watch, RETRY_MS};
use crate::sync::{self, Action, Plan};
use std::error::Error;
use std::io;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "sync-proxyenv - synchronize Windows proxy environment variables

USAGE:
    sync-proxyenv <COMMAND>

COMMANDS:
    install                Start here and enable automatic startup
    uninstall              Stop, disable startup and restore owned values
    start                  Start the background daemon
    stop                   Stop the background daemon gracefully
    run                    Run in the foreground (Ctrl+C to exit)
    sync                   Apply changes once
    mode [follow|enforce]  Show or set the per-user policy (default: follow)
    status                 Check daemon, proxy and environment status
    help                   Show this help
    version                Show the version
";

pub fn run_cli<I>(args: I) -> Result<()>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let command = args.next().unwrap_or_else(|| "help".into());
    let option = args.next();
    if args.next().is_some() || (option.is_some() && command != "mode") {
        return Err("too many arguments; use `sync-proxyenv help`".into());
    }

    match command.as_str() {
        "install" => install(),
        "uninstall" => uninstall(),
        "start" => start(),
        "stop" => stop(),
        "run" => run_with_logger(|message| println!("{message}")),
        "mode" => {
            let _guard = Instance::writer()?;
            let mode = match option.as_deref() {
                None => registry::mode()?,
                Some("follow") => registry::Mode::Follow,
                Some("enforce") => registry::Mode::Enforce,
                _ => return Err("expected mode follow or mode enforce".into()),
            };
            if option.is_some() {
                registry::set_mode(mode)?;
            }
            println!("Mode: {}", mode.name());
            if mode == registry::Mode::Enforce {
                println!("Manual or direct sync can overwrite or remove existing user variables.");
            }
            Ok(())
        }
        "sync" => {
            let (plan, changed) = sync::sync_once()?;
            println!("Proxy: {} | Mode: {}", plan.source, plan.mode.name());
            for row in plan
                .rows
                .iter()
                .filter(|r| matches!(r.action, Action::Protected | Action::Machine))
            {
                println!("{}: {:?}", row.name, row.action);
            }
            println!(
                "{}",
                if changed {
                    "Environment synchronized."
                } else {
                    "No environment changes."
                }
            );
            Ok(())
        }
        "status" => status(),
        "version" | "--version" | "-V" => {
            println!("sync-proxyenv {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        _ => Err(format!("unknown command: {command}; use `sync-proxyenv help`").into()),
    }
}

pub fn run_with_logger<F>(log: F) -> Result<()>
where
    F: Fn(&str),
{
    let Some(_instance) = Instance::acquire()? else {
        return Err("another sync-proxyenv instance is already running".into());
    };
    let stop = StopEvent::create()?;
    let mut last_error = None;
    let mut watch_error = None;

    loop {
        // Arm before reading, including on startup, so a concurrent edit
        // during synchronization is reflected in the following pass.
        let watch = Watch::arm();
        match sync::sync_once() {
            Ok((_, changed)) => {
                if changed {
                    log("Environment synchronized.");
                }
                if last_error.take().is_some() {
                    log("Synchronization recovered.");
                }
            }
            Err(error) => {
                let message = error.to_string();
                if last_error.as_deref() != Some(message.as_str()) {
                    log(&format!("Synchronization failed: {message}"));
                    last_error = Some(message);
                }
            }
        }
        let stopped = match watch {
            Ok(watch) => {
                if watch_error.take().is_some() {
                    log("Registry notifications recovered.");
                }
                watch.wait(&stop, last_error.is_some())?
            }
            Err(error) => {
                let message = error.to_string();
                if watch_error.as_deref() != Some(message.as_str()) {
                    log(&format!(
                        "Registry notifications unavailable, retrying in 5 seconds: {message}"
                    ));
                    watch_error = Some(message);
                }
                stop.wait(RETRY_MS)?
            }
        };
        if stopped {
            log("Daemon stopped.");
            return Ok(());
        }
    }
}

fn install() -> Result<()> {
    let daemon = process::daemon_path()?;
    require_file(&daemon)?;

    process::stop_process()?;
    registry::set_startup(&daemon)?;
    process::start_process(&daemon)?;

    println!("Startup registered and daemon started.");
    Ok(())
}

fn uninstall() -> Result<()> {
    let stopped = process::stop_process()?;
    let removed = registry::remove_startup()?;
    let (restored, skipped) = sync::uninstall()?;
    println!(
        "Startup {}.",
        if removed {
            "removed"
        } else {
            "was not registered"
        }
    );
    println!(
        "Daemon {}.",
        if stopped {
            "stopped"
        } else {
            "was not running"
        }
    );
    println!("Restored {restored} environment variable(s).");
    if !skipped.is_empty() {
        println!(
            "Left user-modified variables unchanged: {}",
            skipped.join(", ")
        );
    }
    Ok(())
}

fn start() -> Result<()> {
    if Instance::is_running()? {
        println!("Daemon is already running.");
        return Ok(());
    }
    let daemon = process::daemon_path()?;
    require_file(&daemon)?;
    process::start_process(&daemon)?;
    println!("Daemon started.");
    Ok(())
}

fn stop() -> Result<()> {
    if process::stop_process()? {
        println!("Daemon stopped.");
    } else {
        println!("Daemon is not running.");
    }
    Ok(())
}

fn status() -> Result<()> {
    let running = Instance::is_running()?;
    println!(
        "Daemon:     {}",
        if running { "running" } else { "stopped" }
    );
    println!(
        "Auto Start: {}",
        registry::startup(&process::daemon_path()?)?
    );

    let plan = {
        let _guard = Instance::writer()?;
        Plan::read(false)?
    };
    println!("Mode:       {}", plan.mode.name());
    println!("Proxy:      System  = {}", plan.source);
    let (registry, shell, refresh) =
        environment_status(&plan.rows, plan.automatic, |name| std::env::var_os(name));
    for (label, summary) in [("User", registry), ("Current", shell)] {
        let summary = summary.replace('\n', "\n                      ");
        println!("            {label:<7} = {summary}");
    }
    if refresh {
        println!("\nFully exit the terminal app and reopen it from Start to refresh.");
    }
    Ok(())
}

fn environment_status(
    rows: &[sync::Row],
    automatic: bool,
    shell_value: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> (String, String, bool) {
    use winreg::types::ToRegValue;
    if automatic {
        // A PAC/WPAD restore value is not a fixed proxy target.
        let user = rows.iter().filter(|row| row.before.is_some()).count();
        let shell = rows
            .iter()
            .filter(|row| shell_value(row.name).is_some())
            .count();
        let count = |n| format!("{n} of {} proxy variables set", rows.len());
        return (count(user), count(shell), false);
    }

    let mut registry = Vec::new();
    let mut shell = Vec::new();
    for row in rows {
        let current = shell_value(row.name).map(|v| v.to_reg_value());
        if let Some(reason) = difference(&row.before, &row.after) {
            registry.push((row.name, reason));
        }
        if let Some(reason) = difference(&current, &row.after) {
            shell.push((row.name, reason));
        }
    }
    let refresh = registry.is_empty() && !shell.is_empty();
    (
        summarize(&registry, rows.len()),
        summarize(&shell, rows.len()),
        refresh,
    )
}

fn difference(actual: &registry::Value, target: &registry::Value) -> Option<&'static str> {
    if actual == target {
        None
    } else if actual.is_none() {
        Some("unset")
    } else {
        Some("mismatch")
    }
}

fn summarize(differences: &[(&str, &str)], total: usize) -> String {
    if differences.is_empty() {
        return "matches system proxy".to_owned();
    }
    let mut groups = std::collections::BTreeMap::new();
    for &(name, reason) in differences {
        groups.entry(reason).or_insert_with(Vec::new).push(name);
    }
    groups
        .into_iter()
        .map(|(reason, names)| {
            if names.len() == total {
                format!("{reason} (all variables)")
            } else {
                format!("{reason} ({})", names.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn require_file(path: &Path) -> Result<()> {
    if path.is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("required executable not found: {}", path.display()),
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::types::ToRegValue;

    fn saved(name: &'static str) -> sync::Row {
        sync::Row {
            name,
            action: Action::Keep,
            managed: true,
            before: Some("private".to_reg_value()),
            after: Some("private".to_reg_value()),
        }
    }

    #[test]
    fn both_unset_when_proxy_is_required() {
        let mut rows = [saved("HTTP_PROXY"), saved("HTTPS_PROXY")];
        for row in &mut rows {
            row.before = None;
        }
        let (user, shell, refresh) = environment_status(&rows, false, |_| None);
        assert_eq!(user, "unset (all variables)");
        assert_eq!(shell, user);
        assert!(!refresh);
    }

    #[test]
    fn shell_matches_target_independently_of_registry() {
        let mut rows = [
            saved("HTTP_PROXY"),
            saved("HTTPS_PROXY"),
            saved("FTP_PROXY"),
        ];
        rows[1].before = None;
        rows[2].before = Some("other".to_reg_value());
        let (user, shell, refresh) = environment_status(&rows, false, |_| Some("private".into()));
        assert_eq!(user, "mismatch (FTP_PROXY)\nunset (HTTPS_PROXY)");
        assert_eq!(shell, "matches system proxy");
        assert!(!refresh);
    }

    #[test]
    fn stale_shell_can_be_refreshed_when_registry_matches() {
        let rows = [saved("HTTP_PROXY"), saved("HTTPS_PROXY")];
        let (user, shell, refresh) = environment_status(&rows, false, |name| {
            (name == "HTTP_PROXY").then(|| "old".into())
        });
        assert_eq!(user, "matches system proxy");
        assert_eq!(shell, "mismatch (HTTP_PROXY)\nunset (HTTPS_PROXY)");
        assert!(refresh);
    }

    #[test]
    fn direct_and_automatic_do_not_require_proxy_values() {
        let mut row = saved("HTTP_PROXY");
        row.after = None;
        let rows = [row];
        let (user, shell, _) = environment_status(&rows, false, |_| None);
        assert_eq!(user, "mismatch (all variables)");
        assert_eq!(shell, "matches system proxy");
        let (user, shell, refresh) = environment_status(&rows, true, |_| None);
        assert_eq!(user, "1 of 1 proxy variables set");
        assert_eq!(shell, "0 of 1 proxy variables set");
        assert!(!refresh);
    }
}
