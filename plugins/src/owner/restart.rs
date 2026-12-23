use super::run_command_with_timeout;
use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const BUILD_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Debug, PartialEq, Eq)]
enum RestartAction {
    Plain,
    Help,
    Update {
        pull: bool,
        force_pull: bool,
        build: bool,
    },
}

fn find_repo_root() -> Option<PathBuf> {
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        seeds.push(dir.to_path_buf());
    }
    for seed in seeds {
        let mut cur = Some(seed.as_path());
        while let Some(dir) = cur {
            if dir.join(".git").exists() {
                return Some(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }
    None
}

fn parse_restart_args(raw: &str) -> RestartAction {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return if find_repo_root().is_some() {
            RestartAction::Update {
                pull: true,
                force_pull: false,
                build: true,
            }
        } else {
            RestartAction::Plain
        };
    }

    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();

    if tokens.iter().any(|t| matches!(t.as_str(), "help" | "-h" | "--help")) {
        return RestartAction::Help;
    }

    if tokens
        .iter()
        .any(|t| matches!(t.as_str(), "fast" | "quick" | "only" | "nopull" | "--no-pull"))
    {
        return RestartAction::Plain;
    }

    let force_pull = tokens
        .iter()
        .any(|t| matches!(t.as_str(), "force" | "-f" | "--force" | "hard"));
    let pull = force_pull
        || tokens.iter().any(|t| {
            matches!(
                t.as_str(),
                "pull" | "update" | "up" | "gh" | "get" | "git" | "-p" | "-u" | "--pull" | "--update"
            )
        });
    let no_build = tokens
        .iter()
        .any(|t| matches!(t.as_str(), "--no-build" | "nobuild"));
    let build = !no_build
        && (pull
            || tokens
                .iter()
                .any(|t| matches!(t.as_str(), "build" | "rebuild" | "-b" | "--build")));

    if !pull && !build {
        return RestartAction::Help;
    }

    RestartAction::Update {
        pull,
        force_pull,
        build,
    }
}

fn find_cargo_bin() -> (PathBuf, Option<PathBuf>) {
    let exe = if cfg!(windows) { "cargo.exe" } else { "cargo" };
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let cargo_dir = PathBuf::from(home).join(".cargo").join("bin");
        let candidate = cargo_dir.join(exe);
        if candidate.is_file() {
            return (candidate, Some(cargo_dir));
        }
    }
    #[cfg(unix)]
    {
        let fallback_dir = PathBuf::from("/root/.cargo/bin");
        let candidate = fallback_dir.join("cargo");
        if candidate.is_file() {
            return (candidate, Some(fallback_dir));
        }
    }
    (PathBuf::from("cargo"), None)
}

fn run_step(
    bin: &Path,
    args: &[&str],
    workdir: Option<&Path>,
    extra_path: Option<&Path>,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    if let Some(dir) = workdir {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    if std::env::var_os("HOME").is_none() {
        cmd.env("HOME", "/root");
    }
    if let Some(dir) = extra_path {
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(std::env::split_paths(&cur));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    let (stdout, stderr, status, timed_out) = run_command_with_timeout(cmd, timeout)
        .map_err(|e| format!("gagal menjalankan _{}_: {e}", bin.display()))?;
    if timed_out {
        return Err(format!("perintah timeout ({} detik)", timeout.as_secs()));
    }
    let out_s = String::from_utf8_lossy(&stdout).trim().to_owned();
    let err_s = String::from_utf8_lossy(&stderr).trim().to_owned();
    let ok = status.is_some_and(|s| s.success());
    if !ok {
        let detail = if !err_s.is_empty() {
            err_s
        } else if !out_s.is_empty() {
            out_s
        } else {
            format!("exit code {:?}", status.and_then(|s| s.code()))
        };
        return Err(detail);
    }
    Ok(if out_s.is_empty() { err_s } else { out_s })
}

fn git_short_head(workdir: Option<&Path>) -> String {
    run_step(
        Path::new("git"),
        &["rev-parse", "--short", "HEAD"],
        workdir,
        None,
        GIT_TIMEOUT,
    )
    .unwrap_or_else(|_| "unknown".to_owned())
}

fn is_release_running() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.contains("release")))
        .unwrap_or(true)
}

#[cel_plugin(
    name = "restart",
    aliases = ["restart", "reboot"],
    category = "owner",
    usage = "[fast|-f|build|help]",
    description = "Auto git pull dari GitHub, build jika ada update, lalu restart bot",
    owner_only = true
)]
fn handle_restart(ctx: &PluginContext) -> BotResult<()> {
    match parse_restart_args(&ctx.query) {
        RestartAction::Plain => {
            let _ = ctx.react("🔄");
            let _ = ctx.reply(messages::ok("Memulai ulang proses bot..."));
            ctx.actions.request_restart();
            Ok(())
        }
        RestartAction::Help => ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [fast|-f|build]", ctx.command),
            &[
                &ctx.command,
                &format!("{} fast (restart cepat tanpa git pull)", ctx.command),
                &format!("{} -f (fetch + reset --hard origin lalu build & restart)", ctx.command),
                &format!("{} build (paksa compile ulang binary lalu restart)", ctx.command),
            ],
            &["Secara default _.restart_ otomatis menjalankan _git pull_ dan rebuild jika ada commit baru."],
            "Auto-Update & Restart Bot",
        )),
        RestartAction::Update {
            pull,
            force_pull,
            build,
        } => {
            let _ = ctx.react("⏳");
            let root = find_repo_root();
            let root_ref = root.as_deref();
            let before = git_short_head(root_ref);
            let mut summary = vec!["♯ *UPDATE & RESTART*".to_owned()];
            let mut changed = false;

            if pull {
                let pull_res = if force_pull {
                    let branch = run_step(
                        Path::new("git"),
                        &["rev-parse", "--abbrev-ref", "HEAD"],
                        root_ref,
                        None,
                        GIT_TIMEOUT,
                    )
                    .unwrap_or_else(|_| "main".to_owned());
                    let target = format!("origin/{branch}");
                    run_step(
                        Path::new("git"),
                        &["fetch", "origin", &branch],
                        root_ref,
                        None,
                        GIT_TIMEOUT,
                    )
                    .and_then(|_| {
                        run_step(
                            Path::new("git"),
                            &["reset", "--hard", &target],
                            root_ref,
                            None,
                            GIT_TIMEOUT,
                        )
                    })
                } else {
                    run_step(
                        Path::new("git"),
                        &["pull", "--ff-only"],
                        root_ref,
                        None,
                        GIT_TIMEOUT,
                    )
                };

                match pull_res {
                    Ok(msg) => {
                        let after = git_short_head(root_ref);
                        changed = before != after;
                        let first_line = msg.lines().last().unwrap_or("ok");
                        summary.push(format!("> *Git:* _{before}_ -> _{after}_ ({first_line})"));
                    }
                    Err(err) => {
                        let _ = ctx.react("❌");
                        let short: String = err.chars().take(600).collect();
                        return ctx.reply(messages::error(&format!(
                            "_git pull_ gagal:\n{short}\n\nGunakan _{}{} fast_ untuk restart tanpa pull.",
                            ctx.prefix, ctx.command
                        )));
                    }
                }
            }

            let should_build = build && (!pull || changed || !is_release_running());
            if should_build {
                let (cargo_bin, cargo_dir) = find_cargo_bin();
                let release = is_release_running();
                let profile = if release { "release" } else { "debug" };
                let t0 = Instant::now();
                let build_args: Vec<&str> = if release {
                    vec!["build", "--release", "-j", "1", "--bin", "cel-bot"]
                } else {
                    vec!["build", "-j", "1", "--bin", "cel-bot"]
                };

                match run_step(
                    &cargo_bin,
                    &build_args,
                    root_ref,
                    cargo_dir.as_deref(),
                    BUILD_TIMEOUT,
                ) {
                    Ok(_) => {
                        let secs = t0.elapsed().as_secs();
                        summary.push(format!("> *Build:* _{profile}_ selesai dalam {secs}s"));
                    }
                    Err(err) => {
                        let _ = ctx.react("❌");
                        let tail: String = err
                            .lines()
                            .rev()
                            .take(12)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<Vec<_>>()
                            .join("\n");
                        return ctx.reply(messages::error(&format!("_cargo build_ gagal:\n{tail}")));
                    }
                }
            } else if pull && !changed {
                summary.push("> *Build:* dilewati (sudah versi terbaru)".to_owned());
            }

            summary.push("> Memulai ulang proses bot...".to_owned());
            let _ = ctx.react("🔄");
            let _ = ctx.reply(summary.join("\n"));
            ctx.actions.request_restart();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_restart_modes_accurately() {
        assert_eq!(
            parse_restart_args(""),
            if find_repo_root().is_some() {
                RestartAction::Update {
                    pull: true,
                    force_pull: false,
                    build: true,
                }
            } else {
                RestartAction::Plain
            }
        );
        assert_eq!(parse_restart_args("fast"), RestartAction::Plain);
        assert_eq!(parse_restart_args("help"), RestartAction::Help);
        assert_eq!(
            parse_restart_args("-f"),
            RestartAction::Update {
                pull: true,
                force_pull: true,
                build: true,
            }
        );
        assert_eq!(
            parse_restart_args("pull"),
            RestartAction::Update {
                pull: true,
                force_pull: false,
                build: true,
            }
        );
        assert_eq!(
            parse_restart_args("update -f --no-build"),
            RestartAction::Update {
                pull: true,
                force_pull: true,
                build: false,
            }
        );
        assert_eq!(
            parse_restart_args("build"),
            RestartAction::Update {
                pull: false,
                force_pull: false,
                build: true,
            }
        );
    }
}
