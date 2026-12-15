//! Remaining scaffold command handlers (`sync`, `gifts`, `backup`, `restore`).

use crate::storage;

/// Run `sync` subcommands (`navidrome`, `podcasts`).
pub fn sync(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("navidrome") => {
            println!(
                "y2-companion sync navidrome: scaffold ready (target={})",
                storage::SD_MUSIC_DIR
            );
            Ok(())
        }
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

/// Run `gifts` subcommands (`check`, `test`, `fetch`).
pub fn gifts(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("check") => {
            println!(
                "y2-companion gifts check: scaffold ready (vault={})",
                storage::SD_GIFT_VAULT_DIR
            );
            Ok(())
        }
        Some("test") => {
            let mut date: Option<&str> = None;
            let mut dry_run = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--dry-run" => dry_run = true,
                    "--date" => {
                        i += 1;
                        date = args.get(i).map(String::as_str);
                        if date.is_none() {
                            return Err("--date requires a YYYY-MM-DD value".to_string());
                        }
                    }
                    flag => return Err(format!("unknown gifts test option: {flag}")),
                }
                i += 1;
            }
            println!(
                "y2-companion gifts test: date={} dry_run={} (scaffold ready; no vault state mutated)",
                date.unwrap_or("today"),
                dry_run
            );
            Ok(())
        }
        Some("fetch") => {
            println!("y2-companion gifts fetch: scaffold ready (v1.1+ remote content pack)");
            Ok(())
        }
        Some("--help" | "-h") | None => {
            println!(
                "Usage: y2-companion gifts <check|test [--date YYYY-MM-DD] [--dry-run]|fetch>"
            );
            Ok(())
        }
        Some(other) => Err(format!("unknown gifts subcommand: {other}")),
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
