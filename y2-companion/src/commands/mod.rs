//! Command handlers (`sync`, `backup`, `restore`).

use crate::storage::{self, StoragePaths};

/// Run `sync` subcommands (`navidrome`, `podcasts`).
pub fn sync_with_paths(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("navidrome") => crate::navidrome_sync::cmd_sync_navidrome(paths, &args[1..]),
        Some("podcasts") => {
            println!(
                "y2-companion sync podcasts: scaffold ready (v1.1+ target={})",
                storage::SD_PODCASTS_DIR
            );
            Ok(())
        }
        Some("--help" | "-h") | None => {
            println!("Usage: y2-companion sync <navidrome|podcasts>");
            Ok(())
        }
        Some(other) => Err(format!("unknown sync target: {other}")),
    }
}

/// Run `backup` subcommand.
pub fn backup(_args: &[String]) -> Result<(), String> {
    println!(
        "y2-companion backup: scaffold ready (source={}, v1.1+)",
        storage::DATA_ROOT
    );
    Ok(())
}

/// Run `restore` subcommand.
pub fn restore(_args: &[String]) -> Result<(), String> {
    println!(
        "y2-companion restore: scaffold ready (target={}, v1.1+)",
        storage::DATA_ROOT
    );
    Ok(())
}
