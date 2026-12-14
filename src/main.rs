use std::process::ExitCode;

fn main() -> ExitCode {
    match sync_proxyenv::app::run_cli(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}
