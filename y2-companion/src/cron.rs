//! BusyBox `crond` crontab parser, toggle bridge, and bounded `Run Now` execution.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crate::logging::log_event;
use crate::storage::{json_escape, write_atomic, StoragePaths};
use crate::wakelock::ActivityLease;

const DISABLED_PREFIX: &str = "# y2-disabled: ";
const LABEL_PREFIX: &str = "# y2-label: ";

/// A single crontab entry from `/data/cron/root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronJob {
    pub line: usize,
    pub schedule: String,
    pub command: String,
    pub label: String,
    pub enabled: bool,
}

impl CronJob {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"line\":{},\"schedule\":\"{}\",\"command\":\"{}\",\"label\":\"{}\",\"enabled\":{}}}",
            self.line,
            json_escape(&self.schedule),
            json_escape(&self.command),
            json_escape(&self.label),
            self.enabled
        )
    }
}

/// Handle `y2-companion cron <list|toggle <line>|run <line>>`.
pub fn cmd_cron(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("list") | None => {
            let jobs = list_jobs(paths)?;
            let serialized: Vec<String> = jobs.iter().map(CronJob::to_json).collect();
            println!("{{\"jobs\":[{}]}}", serialized.join(","));
            Ok(())
        }
        Some("toggle") => {
            let line = parse_line_arg(args.get(1))?;
            let job = toggle_job(paths, line)?;
            println!("{}", job.to_json());
            Ok(())
        }
        Some("run") => {
            let line = parse_line_arg(args.get(1))?;
            let out = run_job(paths, line)?;
            println!("{out}");
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("Usage: y2-companion cron <list|toggle <line>|run <line>>");
            Ok(())
        }
        Some(other) => Err(format!("unknown cron subcommand: {other}")),
    }
}

fn parse_line_arg(arg: Option<&String>) -> Result<usize, String> {
    let raw = arg.ok_or_else(|| "missing 1-based crontab line number".to_string())?;
    let line: usize = raw
        .parse()
        .map_err(|_| format!("invalid line number: {raw}"))?;
    if line == 0 {
        return Err("line numbers are 1-based".to_string());
    }
    Ok(line)
}

/// List all active and `# y2-disabled:` jobs in `/data/cron/root`.
pub fn list_jobs(paths: &StoragePaths) -> Result<Vec<CronJob>, String> {
    let cron_path = paths.cron_root_file();
    if !cron_path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&cron_path)
        .map_err(|e| format!("failed to read {}: {e}", cron_path.display()))?;
    Ok(parse_crontab(&text))
}

/// Parse crontab content into jobs while ignoring plain comments and `KEY=VALUE` env lines.
pub fn parse_crontab(text: &str) -> Vec<CronJob> {
    let mut jobs = Vec::new();
    let mut pending_label: Option<String> = None;

    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if let Some(label) = trimmed.strip_prefix(LABEL_PREFIX) {
            let clean = label.trim();
            pending_label = (!clean.is_empty()).then(|| clean.to_string());
            continue;
        }

        if trimmed.is_empty() {
            pending_label = None;
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix(DISABLED_PREFIX) {
            if let Some((schedule, command)) = parse_job_body(rest) {
                let label = pending_label
                    .take()
                    .unwrap_or_else(|| default_label(&command));
                jobs.push(CronJob {
                    line: idx + 1,
                    schedule,
                    command,
                    label,
                    enabled: false,
                });
                continue;
            }
            pending_label = None;
            continue;
        }

        if trimmed.starts_with('#') || is_env_assignment(trimmed) {
            pending_label = None;
            continue;
        }

        if let Some((schedule, command)) = parse_job_body(trimmed) {
            let label = pending_label
                .take()
                .unwrap_or_else(|| default_label(&command));
            jobs.push(CronJob {
                line: idx + 1,
                schedule,
                command,
                label,
                enabled: true,
            });
        } else {
            pending_label = None;
        }
    }

    jobs
}

fn is_env_assignment(line: &str) -> bool {
    let Some((lhs, _)) = line.split_once('=') else {
        return false;
    };
    !lhs.is_empty()
        && !lhs.contains(char::is_whitespace)
        && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_job_body(body: &str) -> Option<(String, String)> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('@') {
        let mut split = trimmed.splitn(2, char::is_whitespace);
        let sched = split.next()?;
        let cmd = split.next()?.trim();
        if matches!(
            sched,
            "@reboot" | "@yearly" | "@annually" | "@monthly" | "@weekly" | "@daily" | "@hourly"
        ) && !cmd.is_empty()
        {
            return Some((sched.to_string(), cmd.to_string()));
        }
        return None;
    }

    let mut fields = Vec::with_capacity(5);
    let mut rest = trimmed;
    for _ in 0..5 {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = &rest[end..];
    }
    let command = rest.trim();
    if command.is_empty() {
        return None;
    }
    Some((fields.join(" "), command.to_string()))
}

fn default_label(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or(command);
    let base = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first);
    if command.len() <= 36 {
        command.to_string()
    } else {
        format!("{base}…")
    }
}

/// Toggle `# y2-disabled: ` on the exact 1-based line and notify BusyBox `crond`.
pub fn toggle_job(paths: &StoragePaths, target_line: usize) -> Result<CronJob, String> {
    let cron_path = paths.cron_root_file();
    let text = fs::read_to_string(&cron_path)
        .map_err(|e| format!("failed to read {}: {e}", cron_path.display()))?;
    let jobs = parse_crontab(&text);
    let existing = jobs
        .iter()
        .find(|j| j.line == target_line)
        .ok_or_else(|| format!("crontab line {target_line} is not a toggleable job"))?
        .clone();

    let trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
    let line_ref = lines
        .get_mut(target_line - 1)
        .ok_or_else(|| format!("line {target_line} out of range"))?;

    let trimmed = line_ref.trim();
    let new_enabled = if let Some(rest) = trimmed.strip_prefix(DISABLED_PREFIX) {
        *line_ref = rest.to_string();
        true
    } else {
        *line_ref = format!("{DISABLED_PREFIX}{trimmed}");
        false
    };

    let mut updated = lines.join("\n");
    if trailing_newline || !updated.is_empty() {
        updated.push('\n');
    }
    write_atomic(&cron_path, updated.as_bytes(), 0o600)?;
    // BusyBox crond checks cron.update for modified spool files.
    let _ = write_atomic(&paths.cron_update_file(), b"root\n", 0o600);

    log_event(
        paths,
        "INFO",
        "cron",
        &format!("toggled line={} enabled={new_enabled}", target_line),
    );

    Ok(CronJob {
        enabled: new_enabled,
        ..existing
    })
}

/// Execute the command at `target_line` under a `Maintenance` activity wakelock.
pub fn run_job(paths: &StoragePaths, target_line: usize) -> Result<String, String> {
    let jobs = list_jobs(paths)?;
    let job = jobs
        .into_iter()
        .find(|j| j.line == target_line)
        .ok_or_else(|| format!("crontab line {target_line} is not a valid job"))?;

    let _lease = ActivityLease::acquire(paths, "Maintenance")?;
    let started = Instant::now();
    let output = Command::new("/bin/sh")
        .args(["-c", &job.command])
        .output()
        .map_err(|e| format!("failed to execute cron command: {e}"))?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let exit_code = output.status.code().unwrap_or(-1);
    let ok = output.status.success();

    log_event(
        paths,
        if ok { "INFO" } else { "WARN" },
        "cron",
        &format!(
            "run line={} exit={} duration_ms={}",
            target_line, exit_code, duration_ms
        ),
    );

    Ok(format!(
        "{{\"line\":{},\"ok\":{},\"exit_code\":{},\"duration_ms\":{}}}",
        target_line, ok, exit_code, duration_ms
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root =
            std::env::temp_dir().join(format!("y2allen-cron-test-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn crontab_preserves_comments_and_toggles_cleanly() {
        let paths = temp_paths("toggle");
        let sample = "\
# Header comment
PATH=/sbin:/bin:/usr/sbin:/usr/bin
# y2-label: Nightly Cleanup
0 3 * * * /usr/sbin/y2-companion logs rotate
# y2-label: Disabled Echo
# y2-disabled: @hourly echo hi
";
        write_atomic(&paths.cron_root_file(), sample.as_bytes(), 0o600).unwrap();

        let jobs = list_jobs(&paths).unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].line, 4);
        assert!(jobs[0].enabled);
        assert_eq!(jobs[0].label, "Nightly Cleanup");
        assert_eq!(jobs[1].line, 6);
        assert!(!jobs[1].enabled);
        assert_eq!(jobs[1].schedule, "@hourly");

        let toggled = toggle_job(&paths, 4).unwrap();
        assert!(!toggled.enabled);
        let toggled_back = toggle_job(&paths, 6).unwrap();
        assert!(toggled_back.enabled);

        let disk = fs::read_to_string(paths.cron_root_file()).unwrap();
        assert!(disk.contains("# Header comment\nPATH=/sbin:/bin:/usr/sbin:/usr/bin\n"));
        assert!(disk.contains("# y2-disabled: 0 3 * * * /usr/sbin/y2-companion logs rotate\n"));
        assert!(disk.contains("@hourly echo hi\n"));
        assert_eq!(
            fs::read_to_string(paths.cron_update_file()).unwrap(),
            "root\n"
        );

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn cron_run_executes_job_under_lease() {
        let paths = temp_paths("run");
        write_atomic(&paths.cron_root_file(), b"* * * * * true\n", 0o600).unwrap();
        let res = run_job(&paths, 1).expect("run true");
        assert!(res.contains("\"ok\":true"));
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
