//! Command handlers for `y2-companion` subcommands.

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

/// Run `setup` / `pair` subcommands.
pub fn setup(args: &[String]) -> Result<(), String> {
    let mode = args.first().map(String::as_str).unwrap_or("homelab");
    println!(
        "y2-companion setup: mode={mode} port={} (scaffold ready)",
        storage::SETUP_SERVER_PORT
    );
    Ok(())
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

/// Run `migrate` subcommand to initialize or upgrade `Y2DATA` schemas.
pub fn migrate(_args: &[String]) -> Result<(), String> {
    println!(
        "y2-companion migrate: data_schema_version={} (scaffold ready)",
        storage::DATA_SCHEMA_VERSION
    );
    Ok(())
}

/// Print machine-readable or human-readable companion status.
pub fn status(_args: &[String]) -> Result<(), String> {
    println!(
        "{{\"service\":\"y2-companion\",\"version\":\"{}\",\"data_schema_version\":{},\"data_root\":\"{}\",\"sd_root\":\"{}\",\"namespaces\":{{\"music\":\"{}\",\"gift\":\"{}\",\"podcasts\":\"{}\",\"vault\":\"{}\",\"staging\":\"{}\"}},\"setup_port\":{}}}",
        env!("CARGO_PKG_VERSION"),
        storage::DATA_SCHEMA_VERSION,
        storage::DATA_ROOT,
        storage::SD_ROOT,
        storage::SD_MUSIC_DIR,
        storage::SD_GIFT_DIR,
        storage::SD_PODCASTS_DIR,
        storage::SD_GIFT_VAULT_DIR,
        storage::SD_STAGING_DIR,
        storage::SETUP_SERVER_PORT
    );
    Ok(())
}
