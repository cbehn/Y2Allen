//! Multicall `argv[0]` resolution and CLI dispatch.

use std::path::Path;

use crate::commands;
use crate::storage::StoragePaths;

/// Normalized invocation target resolved from `argv[0]` and arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Version,
    Help,
    Sync,
    Navidrome,
    Gifts,
    Setup,
    Backup,
    Restore,
    Migrate,
    Status,
    TimeStatus,
    Cron,
    Travel,
    Event,
    Logs,
    Tailscale,
    Ssh,
    Radio,
}

/// Extract the lowercase applet basename from `argv[0]`.
pub fn applet_name(argv0: &str) -> &str {
    Path::new(argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("y2-companion")
}

/// Resolve the target command and its remaining argument slice.
pub fn resolve(args: &[String]) -> Result<(Command, &[String]), String> {
    let argv0 = args.first().map(String::as_str).unwrap_or("y2-companion");
    let rest = args.get(1..).unwrap_or(&[]);

    match applet_name(argv0) {
        "y2-gifts" => Ok((Command::Gifts, rest)),
        "y2-backup" => Ok((Command::Backup, rest)),
        "y2-restore" => Ok((Command::Restore, rest)),
        _ => match rest.first().map(String::as_str) {
            Some("--version" | "-V" | "version") => Ok((Command::Version, &rest[1..])),
            Some("--help" | "-h" | "help") | None => Ok((Command::Help, &[])),
            Some("sync") => Ok((Command::Sync, &rest[1..])),
            Some("navidrome") => Ok((Command::Navidrome, &rest[1..])),
            Some("gifts") => Ok((Command::Gifts, &rest[1..])),
            Some("setup" | "pair") => Ok((Command::Setup, &rest[1..])),
            Some("backup") => Ok((Command::Backup, &rest[1..])),
            Some("restore") => Ok((Command::Restore, &rest[1..])),
            Some("migrate") => Ok((Command::Migrate, &rest[1..])),
            Some("status") => Ok((Command::Status, &rest[1..])),
            Some("time-status") => Ok((Command::TimeStatus, &rest[1..])),
            Some("cron") => Ok((Command::Cron, &rest[1..])),
            Some("travel") => Ok((Command::Travel, &rest[1..])),
            Some("event") => Ok((Command::Event, &rest[1..])),
            Some("logs") => Ok((Command::Logs, &rest[1..])),
            Some("tailscale") => Ok((Command::Tailscale, &rest[1..])),
            Some("ssh") => Ok((Command::Ssh, &rest[1..])),
            Some("radio") => Ok((Command::Radio, &rest[1..])),
            Some(unknown) => Err(format!("unknown subcommand: {unknown}")),
        },
    }
}

/// Execute the resolved command using environment-configured storage paths.
pub fn run(args: &[String]) -> Result<(), String> {
    run_with_paths(args, &StoragePaths::from_env())
}

/// Execute the resolved command against explicit `StoragePaths`.
pub fn run_with_paths(args: &[String], paths: &StoragePaths) -> Result<(), String> {
    let (command, sub_args) = resolve(args)?;
    match command {
        Command::Version => {
            println!("y2-companion {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Help => {
            print_help();
            Ok(())
        }
        Command::Sync => commands::sync_with_paths(paths, sub_args),
        Command::Navidrome => crate::navidrome_sync::cmd_navidrome(paths, sub_args),
        Command::Gifts => crate::gifts::cmd_gifts(paths, sub_args),
        Command::Setup => crate::setup_server::cmd_setup(paths, sub_args),
        Command::Backup => commands::backup(sub_args),
        Command::Restore => commands::restore(sub_args),
        Command::Migrate => crate::migrate::cmd_migrate(paths, sub_args),
        Command::Status => crate::status::cmd_status(paths, sub_args),
        Command::TimeStatus => crate::time_gate::cmd_time_status(paths, sub_args),
        Command::Cron => crate::cron::cmd_cron(paths, sub_args),
        Command::Travel => crate::travel::cmd_travel(paths, sub_args),
        Command::Event => crate::event::cmd_event(paths, sub_args),
        Command::Logs => crate::logging::cmd_logs(paths, sub_args),
        Command::Tailscale => crate::tailscale::cmd_tailscale(paths, sub_args),
        Command::Ssh => crate::ssh_net::cmd_ssh(paths, sub_args),
        Command::Radio => crate::radio::cmd_radio(paths, sub_args),
    }
}

fn print_help() {
    println!(
        "\
y2-companion {} — Y2Allen multicall backend

Usage:
  y2-companion <command> [args...]
  y2-gifts <check|list|mark-seen|test|fetch> [args...]
  y2-backup [args...]
  y2-restore [args...]

Commands:
  sync         Sync Navidrome music or Audiobookshelf podcasts
  navidrome    Inspect status, settings, plan, or start/cancel Navidrome sync
  gifts        Check, list, mark-seen, dry-run test, or fetch surprise drops
  setup        Run SSH key pairing or Home Lab Setup HTTP server
  cron         List, toggle, or execute /data/cron/root jobs
  travel       Query or toggle Travel / Offline Mode
  event        Handle event-driven triggers (wall-charge, wake, ntp-sync)
  time-status  Evaluate NTP/RTC time-validity gate and POSIX TZ
  logs         Rotate or inspect bounded /data/logs/ storage
  tailscale    Manage native Tailscale daemon and QR login
  ssh          Manage toggleable key-only network SSH
  radio        Inspect SUB/WAVE stations and toggle auto-reconnect
  backup       Create a Y2DATA config/state snapshot (v1.1+)
  restore      Restore a Y2DATA snapshot (v1.1+)
  migrate      Initialize or migrate Y2DATA schemas
  status       Print companion or full Home Lab status as JSON
  version      Print version information",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn multicall_symlinks_dispatch_directly() {
        let args = vec_args(&["/usr/bin/y2-gifts", "test", "--date", "2027-02-14"]);
        let (cmd, rest) = resolve(&args).expect("y2-gifts should resolve");
        assert_eq!(cmd, Command::Gifts);
        assert_eq!(rest, &["test", "--date", "2027-02-14"]);

        let args = vec_args(&["y2-backup", "--exclude-secrets"]);
        let (cmd, rest) = resolve(&args).expect("y2-backup should resolve");
        assert_eq!(cmd, Command::Backup);
        assert_eq!(rest, &["--exclude-secrets"]);

        let args = vec_args(&["/usr/bin/y2-restore"]);
        let (cmd, rest) = resolve(&args).expect("y2-restore should resolve");
        assert_eq!(cmd, Command::Restore);
        assert!(rest.is_empty());
    }

    #[test]
    fn primary_binary_dispatches_subcommands() {
        let args = vec_args(&["/usr/sbin/y2-companion", "sync", "navidrome"]);
        let (cmd, rest) = resolve(&args).expect("sync should resolve");
        assert_eq!(cmd, Command::Sync);
        assert_eq!(rest, &["navidrome"]);

        let args = vec_args(&["y2-companion", "--version"]);
        let (cmd, _) = resolve(&args).expect("version should resolve");
        assert_eq!(cmd, Command::Version);

        let args = vec_args(&["y2-companion", "pair"]);
        let (cmd, _) = resolve(&args).expect("pair alias should resolve");
        assert_eq!(cmd, Command::Setup);

        let args = vec_args(&["y2-companion", "time-status", "--posix-tz"]);
        let (cmd, rest) = resolve(&args).expect("time-status should resolve");
        assert_eq!(cmd, Command::TimeStatus);
        assert_eq!(rest, &["--posix-tz"]);

        let args = vec_args(&["y2-companion", "radio", "status"]);
        let (cmd, rest) = resolve(&args).expect("radio should resolve");
        assert_eq!(cmd, Command::Radio);
        assert_eq!(rest, &["status"]);
    }

    #[test]
    fn unknown_subcommand_returns_error() {
        let args = vec_args(&["y2-companion", "bogus"]);
        let err = resolve(&args).unwrap_err();
        assert!(err.contains("bogus"));
    }

    #[test]
    fn gifts_dry_run_validates_date_flag() {
        let args = vec_args(&["y2-gifts", "test", "--date", "2027-02-14", "--dry-run"]);
        assert!(run(&args).is_ok());

        let missing_date = vec_args(&["y2-gifts", "test", "--date"]);
        assert!(run(&missing_date).is_err());
    }

    #[test]
    fn status_and_migrate_succeed_in_isolated_root() {
        let root =
            std::env::temp_dir().join(format!("y2allen-dispatch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        };
        assert!(run_with_paths(&vec_args(&["y2-companion", "status"]), &paths).is_ok());
        assert!(run_with_paths(&vec_args(&["y2-companion", "migrate"]), &paths).is_ok());
        assert!(run_with_paths(&vec_args(&["y2-companion", "cron", "list"]), &paths).is_ok());
        assert!(run_with_paths(&vec_args(&["y2-companion", "travel", "status"]), &paths).is_ok());
        assert!(run_with_paths(&vec_args(&["y2-companion", "time-status"]), &paths).is_ok());
        let _ = fs::remove_dir_all(&root);
    }
}
