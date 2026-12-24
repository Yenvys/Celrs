use super::fm::split_fm_args;
use super::{reply_chunked, run_command_with_timeout};
use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT_CHARS: usize = 15_000;

fn default_repo_root() -> PathBuf {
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
                return dir.to_path_buf();
            }
            cur = dir.parent();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

static GIT_CWD: LazyLock<Mutex<PathBuf>> = LazyLock::new(|| Mutex::new(default_repo_root()));

fn current_cwd() -> PathBuf {
    GIT_CWD.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_cwd(next: PathBuf) {
    *GIT_CWD.lock().unwrap_or_else(|e| e.into_inner()) = next;
}

fn resolve_dir(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Masks basic-auth credentials in URLs (e.g. `https://user:token@github.com/...`).
pub(crate) fn redact_git_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = &rest[scheme_pos + 3..];
        let end = after_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | ']'))
            .unwrap_or(after_scheme.len());
        let auth_and_path = &after_scheme[..end];
        let host_part = auth_and_path.split('/').next().unwrap_or("");
        if let Some(at_pos) = host_part.rfind('@') {
            out.push_str(&rest[..scheme_pos + 3]);
            let creds = &host_part[..at_pos];
            if let Some((user, _)) = creds.split_once(':') {
                out.push_str(user);
                out.push_str(":***@");
            } else {
                out.push_str("***@");
            }
            out.push_str(&auth_and_path[at_pos + 1..]);
        } else {
            out.push_str(&rest[..scheme_pos + 3 + end]);
        }
        rest = &after_scheme[end..];
    }
    out.push_str(rest);
    out
}

fn truncate_output(text: &str) -> String {
    let total = text.chars().count();
    if total <= MAX_OUTPUT_CHARS {
        return text.to_owned();
    }
    let head: String = text.chars().take(MAX_OUTPUT_CHARS).collect();
    format!("{head}\n\n... [output dipotong, total {total} karakter; persempit filter/path]")
}

fn run_git(cwd: &Path, args: &[String]) -> Result<(bool, String), String> {
    let mut cmd = Command::new("git");
    cmd.arg("--no-pager")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .env("GIT_EDITOR", "true");

    let (stdout, stderr, status, timed_out) = run_command_with_timeout(cmd, GIT_TIMEOUT)
        .map_err(|e| format!("gagal menjalankan git: {e}"))?;
    if timed_out {
        return Err(format!("perintah git timeout ({}s)", GIT_TIMEOUT.as_secs()));
    }

    let ok = status.is_some_and(|s| s.success());
    let out_s = String::from_utf8_lossy(&stdout).trim_end().to_owned();
    let err_s = String::from_utf8_lossy(&stderr).trim_end().to_owned();
    let combined = match (out_s.is_empty(), err_s.is_empty()) {
        (false, true) => out_s,
        (true, false) => err_s,
        (false, false) => format!("{out_s}\n{err_s}"),
        (true, true) => String::new(),
    };
    let clean = truncate_output(&redact_git_secrets(&combined));
    Ok((ok, clean))
}

fn build_effective_args(args: &[String]) -> Vec<String> {
    if args.len() == 1 {
        match args[0].to_ascii_lowercase().as_str() {
            "status" | "st" => return vec!["status".to_owned(), "-sb".to_owned()],
            "log" => {
                return vec![
                    "log",
                    "-n",
                    "10",
                    "--oneline",
                    "--decorate",
                    "--graph",
                ]
                .into_iter()
                .map(ToOwned::to_owned)
                .collect();
            }
            "br" => return vec!["branch".to_owned(), "-a".to_owned()],
            _ => {}
        }
    }
    if let Some(first) = args.first()
        && first.eq_ignore_ascii_case("st")
    {
        let mut out = vec!["status".to_owned()];
        out.extend(args[1..].iter().cloned());
        return out;
    }
    args.to_vec()
}

fn repo_info(cwd: &Path) -> String {
    let field = |args: &[&str]| -> String {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        match run_git(cwd, &owned) {
            Ok((true, s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => "-".to_owned(),
        }
    };
    let top = field(&["rev-parse", "--show-toplevel"]);
    if top == "-" {
        return messages::warn(&format!(
            "Folder aktif bukan repository git:\n> _{}_",
            cwd.display()
        ));
    }
    let branch = field(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let last = field(&["log", "-1", "--oneline"]);
    let remote = field(&["remote", "get-url", "origin"]);
    let changes_raw = field(&["status", "--porcelain"]);
    let changes = if changes_raw == "-" {
        "bersih".to_owned()
    } else {
        format!("{} file berubah", changes_raw.lines().count())
    };
    let stash_raw = field(&["stash", "list"]);
    let stashes = if stash_raw == "-" {
        0
    } else {
        stash_raw.lines().count()
    };
    let tags_raw = field(&["describe", "--tags", "--abbrev=0"]);

    messages::section(
        "GIT REPO INFO",
        &[
            format!("> *Path:* _{top}_"),
            format!("> *Branch:* _{branch}_ | *Tag:* _{tags_raw}_"),
            format!("> *Status:* {changes} | *Stash:* {stashes}"),
            format!("> *Remote:* _{remote}_"),
            format!("> *Commit:* _{last}_"),
        ],
    )
}

#[cel_plugin(
    name = "git",
    aliases = ["git"],
    category = "owner",
    description = "Jalankan seluruh perintah Git langsung dari WhatsApp",
    usage = "<command> [args...]",
    owner_only = true
)]
fn handle_git(ctx: &PluginContext) -> BotResult<()> {
    let raw = ctx.query.trim();
    let cwd = current_cwd();

    if raw.is_empty() || matches!(raw.to_ascii_lowercase().as_str(), "help" | "-h" | "--help") {
        let p = &ctx.prefix;
        let c = &ctx.command;
        return ctx.reply(messages::format_usage(
            p,
            &format!("{c} <subcommand> [args...]"),
            &[
                &format!("{c} info"),
                &format!("{c} status"),
                &format!("{c} log"),
                &format!("{c} diff --stat"),
                &format!("{c} add -A"),
                &format!("{c} commit -m \"pesan commit\""),
                &format!("{c} push origin main"),
                &format!("{c} pull"),
                &format!("{c} branch -a"),
                &format!("{c} checkout -b fitur-baru"),
                &format!("{c} stash list"),
                &format!("{c} cd /path/ke/repo"),
            ],
            &[
                &format!("Repo aktif: _{}_", cwd.display()),
                "Mendukung seluruh subcommand git: _init, clone, fetch, pull, push, add, commit, diff, log, branch, switch, checkout, merge, rebase, reset, revert, restore, stash, tag, remote, show, blame, reflog, cherry-pick, clean, config, submodule, worktree, dll._",
                "Shortcut bawaan: _info_, _cd <path>_, _pwd_, _st_, _br_.",
                "Output rahasia di URL remote otomatis disensor (`user:***@`).",
            ],
            "Full Git CLI (Owner)",
        ));
    }

    let args = split_fm_args(raw);
    let Some(first) = args.first().map(|s| s.to_ascii_lowercase()) else {
        return Ok(());
    };

    match first.as_str() {
        "pwd" | "cwd" => {
            return ctx.reply(messages::section(
                "GIT CWD",
                &[format!("> *Path aktif:* _{}_", cwd.display())],
            ));
        }
        "cd" => {
            let next = match args.get(1) {
                None => default_repo_root(),
                Some(p) => resolve_dir(&cwd, p),
            };
            if !next.is_dir() {
                return ctx.reply(messages::warn(&format!(
                    "Direktori tidak ditemukan: _{}_",
                    next.display()
                )));
            }
            let canonical = next.canonicalize().unwrap_or(next);
            set_cwd(canonical.clone());
            let _ = ctx.react("✅");
            return ctx.reply(messages::ok(&format!(
                "Direktori kerja git pindah ke:\n> _{}_",
                canonical.display()
            )));
        }
        "info" | "summary" => {
            return ctx.reply(repo_info(&cwd));
        }
        _ => {}
    }

    let effective = build_effective_args(&args);
    let _ = ctx.react("⏳");
    match run_git(&cwd, &effective) {
        Ok((true, output)) => {
            let _ = ctx.react("✅");
            if output.is_empty() {
                ctx.reply(messages::ok(&format!("`git {}` selesai tanpa output.", effective.join(" "))))
            } else {
                reply_chunked(ctx, &output, true)
            }
        }
        Ok((false, output)) => {
            let _ = ctx.react("❌");
            let body = if output.is_empty() {
                "(gagal tanpa output)".to_owned()
            } else {
                output
            };
            reply_chunked(ctx, &format!("git gagal:\n{body}"), true)
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_git_shortcuts_and_preserves_raw_commands() {
        assert_eq!(
            build_effective_args(&["status".to_owned()]),
            vec!["status", "-sb"]
        );
        assert_eq!(
            build_effective_args(&["st".to_owned(), "--short".to_owned()]),
            vec!["status", "--short"]
        );
        assert_eq!(
            build_effective_args(&["log".to_owned()]),
            vec!["log", "-n", "10", "--oneline", "--decorate", "--graph"]
        );
        assert_eq!(
            build_effective_args(&["push".to_owned(), "origin".to_owned(), "main".to_owned()]),
            vec!["push", "origin", "main"]
        );
    }

    #[test]
    fn redacts_basic_auth_tokens_in_urls() {
        assert_eq!(
            redact_git_secrets("origin\thttps://user:ghp_secret123@github.com/Yenvys/Celrs.git (fetch)"),
            "origin\thttps://user:***@github.com/Yenvys/Celrs.git (fetch)"
        );
        assert_eq!(
            redact_git_secrets("https://tokenonly@github.com/a/b.git"),
            "https://***@github.com/a/b.git"
        );
        assert_eq!(
            redact_git_secrets("https://github.com/Yenvys/Celrs.git"),
            "https://github.com/Yenvys/Celrs.git"
        );
    }

    #[test]
    fn truncates_oversized_output() {
        let big = "a".repeat(MAX_OUTPUT_CHARS + 50);
        let out = truncate_output(&big);
        assert!(out.contains("output dipotong"));
    }
}
