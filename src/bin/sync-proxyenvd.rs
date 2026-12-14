#![windows_subsystem = "windows"]

use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let result = sync_proxyenv::app::run_with_logger(log);
    if let Err(error) = result {
        log(&format!("Daemon exited with an error: {error}"));
    }
}

fn log(message: &str) {
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(executable.with_file_name("daemon.log"))
    {
        let _ = writeln!(file, "[{timestamp}] {message}");
    }
}
