//! Multicall `argv[0]` resolution and CLI dispatch.

use std::path::Path;

use crate::commands;

/// Normalized invocation target resolved from `argv[0]` and arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Version,
    Help,
    Sync,
    Gifts,
    Setup,
    Backup,
    Restore,
    Migrate,
    Status,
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
            Some("gifts") => Ok((Command::Gifts, &rest[1..])),
            Some("setup" | "pair") => Ok((Command::Setup, &rest[1..])),
            Some("backup") => Ok((Command::Backup, &rest[1..])),
            Some("restore") => Ok((Command::Restore, &rest[1..])),
            Some("migrate") => Ok((Command::Migrate, &rest[1..])),
            Some("status") => Ok((Command::Status, &rest[1..])),
            Some(unknown) => Err(format!("unknown subcommand: {unknown}")),
        },
    }
}

/// Execute the resolved command.
pub fn run(args: &[String]) -> Result<(), String> {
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
        Command::Sync => commands::sync(sub_args),
        Command::Gifts => commands::gifts(sub_args),
        Command::Setup => commands::setup(sub_args),
        Command::Backup => commands::backup(sub_args),
        Command::Restore => commands::restore(sub_args),
        Command::Migrate => commands::migrate(sub_args),
        Command::Status => commands::status(sub_args),
    }
}

fn print_help() {
    println!(
        "\
y2-companion {} — Y2Allen multicall backend

Usage:
  y2-companion <command> [args...]
  y2-gifts <check|test|fetch> [args...]
  y2-backup [args...]
  y2-restore [args...]

Commands:
  sync      Sync Navidrome music or Audiobookshelf podcasts
  gifts     Check, dry-run test, or fetch surprise drops
  setup     Run SSH key pairing or Home Lab Setup HTTP server
  backup    Create a Y2DATA config/state snapshot (v1.1+)
  restore   Restore a Y2DATA snapshot (v1.1+)
  migrate   Initialize or migrate Y2DATA schemas
  status    Print companion status as JSON
  version   Print version information",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn status_and_migrate_succeed() {
        assert!(run(&vec_args(&["y2-companion", "status"])).is_ok());
        assert!(run(&vec_args(&["y2-companion", "migrate"])).is_ok());
    }
}
