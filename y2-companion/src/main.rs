//! Multicall companion binary (`y2-companion`, `y2-gifts`, `y2-backup`, `y2-restore`).

mod commands;
mod dispatch;
mod storage;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match dispatch::run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
