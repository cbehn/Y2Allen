//! Multicall companion binary (`y2-companion`, `y2-gifts`, `y2-backup`, `y2-restore`).

mod commands;
mod cron;
mod dispatch;
mod event;
mod logging;
mod migrate;
mod probe;
mod setup_server;
mod ssh_net;
mod status;
mod storage;
mod tailscale;
mod time_gate;
mod travel;
mod wakelock;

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
