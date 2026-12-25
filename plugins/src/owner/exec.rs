use super::{reply_chunked, run_command_with_timeout};
use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;
const CWD_MARKER: &str = "__CEL_CWD__=";

struct ShellSession {
    initial_cwd: PathBuf,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
}

impl ShellSession {
    fn new() -> Self {
        let initial = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            initial_cwd: initial.clone(),
            cwd: initial,
            env: BTreeMap::new(),
        }
    }

    fn reset(&mut self) {
        self.cwd = self.initial_cwd.clone();
        self.env.clear();
    }
}

static SHELL_SESSION: LazyLock<Mutex<ShellSession>> =
    LazyLock::new(|| Mutex::new(ShellSession::new()));

enum ExecAction {
    Usage,
    Reset,
    Run {
        cmd: String,
        timeout: Duration,
        use_powershell: bool,
    },
}

fn parse_exec_input(raw: &str) -> ExecAction {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ExecAction::Usage;
    }

    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut use_powershell = false;
    let mut rest_idx = 0usize;
    let bytes = trimmed.as_bytes();

    // Parse leading flags (-t <secs>, -ps, --reset) while leaving everything inside the shell command intact.
    loop {
        while rest_idx < bytes.len() && bytes[rest_idx].is_ascii_whitespace() {
            rest_idx += 1;
        }
        let slice = &trimmed[rest_idx..];
        if slice.is_empty() {
            break;
        }
        let token_end = slice
            .find(char::is_whitespace)
            .map_or(slice.len(), |i| i);
        let tok = &slice[..token_end];
        let lower = tok.to_ascii_lowercase();

        if matches!(lower.as_str(), "--reset" | "--reset-shell") {
            return ExecAction::Reset;
        } else if matches!(lower.as_str(), "-ps" | "--ps" | "--powershell") {
            use_powershell = true;
            rest_idx += token_end;
        } else if matches!(lower.as_str(), "-t" | "--timeout") {
            let after_flag = trimmed[rest_idx + token_end..].trim_start();
            let val_end = after_flag
                .find(char::is_whitespace)
                .map_or(after_flag.len(), |i| i);
            if let Ok(secs) = after_flag[..val_end].parse::<u64>() {
                timeout_secs = if secs == 0 {
                    MAX_TIMEOUT_SECS
                } else {
                    secs.clamp(1, MAX_TIMEOUT_SECS)
                };
                let consumed = trimmed.len() - after_flag.len() + val_end;
                rest_idx = consumed;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let cmd = trimmed[rest_idx..].trim();
    if cmd.is_empty() {
        ExecAction::Usage
    } else {
        ExecAction::Run {
            cmd: cmd.to_owned(),
            timeout: Duration::from_secs(timeout_secs),
            use_powershell,
        }
    }
}

fn normalize_tree_cmd(cmd: &str) -> String {
    let trimmed = cmd.trim();
    let is_bare_tree = trimmed == "tree"
        || trimmed
            .strip_prefix("tree")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace));
    if !is_bare_tree {
        return cmd.to_owned();
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let first_sep = tokens
        .iter()
        .position(|t| matches!(*t, "|" | "||" | "&&" | ";" | ">" | ">>"))
        .unwrap_or(tokens.len());
    let head = &tokens[..first_sep];

    let has_depth = head.iter().any(|t| *t == "-L" || *t == "--level");
    let has_ignore = head.iter().any(|t| *t == "-I");
    if has_depth && has_ignore {
        return cmd.to_owned();
    }

    let mut extra = String::new();
    if !has_depth {
        extra.push_str(" -L 2");
    }
    if !has_ignore {
        extra.push_str(" -I 'target|.git|node_modules'");
    }
    format!("tree{extra}{}", &trimmed["tree".len()..])
}

fn is_tree_command(cmd: &str) -> bool {
    let mut parts = cmd.trim_start().split_whitespace();
    match parts.next() {
        Some("tree" | "\\tree") => true,
        Some("command") => parts.next() == Some("tree"),
        _ => false,
    }
}

fn normalize_tree_output(raw: &str) -> String {
    raw.lines()
        .map(|line| {
            let clean = line.replace('\u{00a0}', " ");
            let mut rest = clean.as_str();
            let mut out = String::with_capacity(clean.len());
            loop {
                if let Some(after) = rest
                    .strip_prefix("│   ")
                    .or_else(|| rest.strip_prefix("|   "))
                {
                    out.push_str("│   ");
                    rest = after;
                } else if let Some(after) = rest.strip_prefix("    ") {
                    out.push_str("    ");
                    rest = after;
                } else {
                    break;
                }
            }
            if let Some(after) = rest
                .strip_prefix("├── ")
                .or_else(|| rest.strip_prefix("|-- "))
                .or_else(|| rest.strip_prefix("+---"))
            {
                out.push_str("├── ");
                rest = after;
            } else if let Some(after) = rest
                .strip_prefix("└── ")
                .or_else(|| rest.strip_prefix("`-- "))
                .or_else(|| rest.strip_prefix("\\---"))
            {
                out.push_str("└── ");
                rest = after;
            }
            out.push_str(rest);
            out
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_cwd_marker(raw_stdout: &str) -> (String, Option<PathBuf>) {
    let mut kept = Vec::new();
    let mut next_cwd = None;
    for line in raw_stdout.lines() {
        if let Some(path_str) = line.strip_prefix(CWD_MARKER) {
            let candidate = path_str.trim();
            if !candidate.is_empty() {
                next_cwd = Some(PathBuf::from(candidate));
            }
        } else {
            kept.push(line);
        }
    }
    (kept.join("\n"), next_cwd)
}

fn apply_inline_env_or_cd(cmd: &str, session: &mut ShellSession) -> Option<String> {
    let trimmed = cmd.trim();

    if trimmed == "cd" {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let target = PathBuf::from(home);
            if target.is_dir() {
                session.cwd = target;
                return Some(format!("📁 _{}_", session.cwd.display()));
            }
        }
    }

    if let Some(rest) = trimmed
        .strip_prefix("cd /d ")
        .or_else(|| trimmed.strip_prefix("cd /D "))
        .or_else(|| trimmed.strip_prefix("cd "))
        && !rest.contains("&&")
        && !rest.contains("||")
        && !rest.contains(';')
        && !rest.contains('\n')
    {
        let raw_path = rest.trim().trim_matches(|c| matches!(c, '"' | '\''));
        // `join` replaces the base when the path is absolute, and adds nothing for a bare `~`.
        let target = if raw_path == "~" || raw_path.starts_with("~/") {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(raw_path[1..].trim_start_matches('/')))
        } else {
            Some(session.cwd.join(raw_path))
        };
        if let Some(t) = target {
            if let Ok(canon) = std::fs::canonicalize(&t) {
                session.cwd = canon;
                return Some(format!("📁 _{}_", session.cwd.display()));
            }
            return Some(format!("cd gagal: direktori tidak ditemukan ({})", t.display()));
        }
    }

    if let Some(assign) = trimmed.strip_prefix("export ")
        && !assign.contains("&&")
        && !assign.contains(';')
        && !assign.contains('\n')
        && let Some((k, v)) = assign.split_once('=')
    {
        let key = k.trim();
        let val = v.trim().trim_matches(|c| matches!(c, '"' | '\''));
        if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            session.env.insert(key.to_owned(), val.to_owned());
            return Some(format!("env diset: _{key}={val}_"));
        }
    }

    if let Some(key) = trimmed.strip_prefix("unset ")
        && !key.contains(' ')
    {
        session.env.remove(key.trim());
        return Some(format!("env dihapus: _{}_", key.trim()));
    }

    None
}

fn unix_shell_bin() -> &'static str {
    static SHELL: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| {
        if Path::new("/bin/bash").is_file() || cel_core::find_binary("bash", "").is_some() {
            "bash"
        } else {
            "sh"
        }
    })
}

#[cel_plugin(
    name = "$",
    aliases = ["$", "exec", "sh"],
    category = "owner",
    description = "Terminal shell persisten (cwd & env tersimpan, tanpa limit output)",
    usage = "[-t <detik>] [-ps] [--reset] <command>",
    owner_only = true
)]
fn handle_exec(ctx: &PluginContext) -> BotResult<()> {
    let (cmd, timeout, use_powershell) = match parse_exec_input(&ctx.query) {
        ExecAction::Usage => {
            let cur = SHELL_SESSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cwd
                .display()
                .to_string();
            return ctx.reply(messages::format_usage(
                &ctx.prefix,
                &format!("{} [-t <detik>] [-ps] [--reset] <command>", ctx.command),
                &[
                    &format!("{} git status", ctx.command),
                    &format!("{} cd crates/cel-wa && ls", ctx.command),
                    &format!("{} -t 300 cargo build --release", ctx.command),
                    &format!("{} --reset", ctx.command),
                ],
                &[
                    &format!("Direktori aktif saat ini: _{cur}_ (tersimpan antar perintah)."),
                    "Mendukung _cd_, _export KEY=VAL_, _unset KEY_, pipe, _&&_, dan skrip multi-baris.",
                    "Default timeout 120d (pakai _-t <detik>_ hingga 600d, _-ps_ untuk PowerShell di Windows).",
                ],
                "Owner Persistent Shell",
            ));
        }
        ExecAction::Reset => {
            let mut guard = SHELL_SESSION.lock().unwrap_or_else(|e| e.into_inner());
            guard.reset();
            return ctx.reply(messages::ok(&format!(
                "Sesi shell direset ke direktori awal:\n> _{}_",
                guard.cwd.display()
            )));
        }
        ExecAction::Run {
            cmd,
            timeout,
            use_powershell,
        } => (cmd, timeout, use_powershell),
    };

    let cmd = if cfg!(unix) {
        normalize_tree_cmd(&cmd)
    } else {
        cmd
    };

    let (cwd, env_snapshot) = {
        let mut guard = SHELL_SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(msg) = apply_inline_env_or_cd(&cmd, &mut guard) {
            return ctx.reply(messages::ok(&msg));
        }
        (guard.cwd.clone(), guard.env.clone())
    };

    let mut command = if cfg!(target_os = "windows") {
        if use_powershell {
            let mut c = Command::new("powershell");
            let script = format!(
                "{cmd}; $__rc = $LASTEXITCODE; Write-Output ('{CWD_MARKER}' + (Get-Location).Path); if ($__rc) {{ exit $__rc }}"
            );
            c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            c
        } else {
            let mut c = Command::new("cmd");
            let script = format!("{cmd} & set __cel_rc=!errorlevel!& echo.& echo.{CWD_MARKER}!CD!& exit /b !__cel_rc!");
            c.args(["/V:ON", "/C", &script]);
            c
        }
    } else {
        let mut c = Command::new(unix_shell_bin());
        let script = format!(
            "{cmd}\n__cel_rc=$?\nprintf '\\n{CWD_MARKER}%s\\n' \"$PWD\"\nexit $__cel_rc"
        );
        c.args(["-c", &script]);
        c
    };

    command.current_dir(&cwd);
    for (k, v) in &env_snapshot {
        command.env(k, v);
    }

    let (stdout_buf, stderr_buf, status, timed_out) =
        run_command_with_timeout(&mut command, timeout)?;

    let raw_stdout = String::from_utf8_lossy(&stdout_buf);
    let (clean_stdout, next_cwd) = strip_cwd_marker(&raw_stdout);
    let clean_stdout = if is_tree_command(&cmd) {
        normalize_tree_output(&clean_stdout)
    } else {
        clean_stdout
    };

    if let Some(ref next) = next_cwd
        && next.is_dir()
        && let Ok(mut guard) = SHELL_SESSION.lock()
    {
        guard.cwd = next.clone();
    }

    let stderr = String::from_utf8_lossy(&stderr_buf);
    let mut combined = String::new();
    if !clean_stdout.trim().is_empty() {
        combined.push_str(clean_stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n--- stderr ---\n");
        }
        combined.push_str(stderr.trim_end());
    }

    if timed_out {
        let note = format!("⏱️ Timeout ({} detik).", timeout.as_secs());
        if combined.is_empty() {
            return ctx.reply(messages::warn(&note));
        }
        combined = format!("{note}\n{combined}");
        return reply_chunked(ctx, &combined, true);
    }

    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    if combined.is_empty() {
        let active_dir = next_cwd.unwrap_or(cwd);
        return ctx.reply(messages::ok(&format!(
            "_{}_ (exit code: _{code}_)",
            active_dir.display()
        )));
    }

    if code != 0 {
        combined.push_str(&format!("\n\n[exit code: {code}]"));
    }

    reply_chunked(ctx, &combined, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cd_expands_the_home_folder() {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap();
        let mut session = ShellSession::new();
        apply_inline_env_or_cd("cd ~/.", &mut session);
        assert_eq!(session.cwd, std::fs::canonicalize(home).unwrap());
    }

    #[test]
    fn cd_accepts_the_windows_drive_flag() {
        let mut session = ShellSession::new();
        let temp = std::env::temp_dir();
        apply_inline_env_or_cd(&format!("cd /d {}", temp.display()), &mut session);
        assert_eq!(session.cwd, std::fs::canonicalize(temp).unwrap());
    }

    #[test]
    fn multi_line_export_goes_to_the_shell() {
        let mut session = ShellSession::new();
        assert!(apply_inline_env_or_cd("export A=1\necho hi", &mut session).is_none());
        assert!(session.env.is_empty());
        assert!(apply_inline_env_or_cd("export A=1", &mut session).is_some());
        assert_eq!(session.env["A"], "1");
    }

    #[test]
    fn parses_exec_flags_without_corrupting_command() {
        match parse_exec_input("-t 300 cargo build --release") {
            ExecAction::Run {
                cmd,
                timeout,
                use_powershell,
            } => {
                assert_eq!(cmd, "cargo build --release");
                assert_eq!(timeout, Duration::from_secs(300));
                assert!(!use_powershell);
            }
            _ => panic!("expected Run"),
        }

        match parse_exec_input("-ps -t 0 Get-Process | Select-Object -First 5") {
            ExecAction::Run {
                cmd,
                timeout,
                use_powershell,
            } => {
                assert_eq!(cmd, "Get-Process | Select-Object -First 5");
                assert_eq!(timeout, Duration::from_secs(MAX_TIMEOUT_SECS));
                assert!(use_powershell);
            }
            _ => panic!("expected Run"),
        }

        assert!(matches!(parse_exec_input("--reset"), ExecAction::Reset));
        assert!(matches!(parse_exec_input("   "), ExecAction::Usage));
    }

    #[test]
    fn strips_cwd_marker_cleanly() {
        let out = "hello\nworld\n__CEL_CWD__=/home/bot/CelRust\n";
        let (clean, dir) = strip_cwd_marker(out);
        assert_eq!(clean, "hello\nworld");
        assert_eq!(dir, Some(PathBuf::from("/home/bot/CelRust")));
    }

    #[test]
    fn normalizes_tree_cmd_with_safe_defaults() {
        assert_eq!(
            normalize_tree_cmd("tree"),
            "tree -L 2 -I 'target|.git|node_modules'"
        );
        assert_eq!(
            normalize_tree_cmd("tree ~/celrs"),
            "tree -L 2 -I 'target|.git|node_modules' ~/celrs"
        );
        assert_eq!(
            normalize_tree_cmd("tree -L 4 ~/celrs"),
            "tree -I 'target|.git|node_modules' -L 4 ~/celrs"
        );
        assert_eq!(
            normalize_tree_cmd("tree -L 3 -I 'vendor' ~/celrs"),
            "tree -L 3 -I 'vendor' ~/celrs"
        );
        assert_eq!(
            normalize_tree_cmd("tree ~/celrs | head -n 20"),
            "tree -L 2 -I 'target|.git|node_modules' ~/celrs | head -n 20"
        );
        assert_eq!(normalize_tree_cmd("treehouse"), "treehouse");
    }

    #[test]
    fn normalizes_ascii_and_windows_tree_symbols() {
        let ascii = ".\n|-- crates\n|   `-- cel-wa\n`-- plugins\n";
        assert_eq!(
            normalize_tree_output(ascii),
            ".\n├── crates\n│   └── cel-wa\n└── plugins"
        );
        let win = "C:. \n+---crates\n|   \\---cel-wa\n\\---plugins";
        assert_eq!(
            normalize_tree_output(win),
            "C:. \n├── crates\n│   └── cel-wa\n└── plugins"
        );
        assert!(is_tree_command("tree -L 3"));
        assert!(is_tree_command("\\tree"));
        assert!(is_tree_command("command tree"));
        assert!(!is_tree_command("treehouse"));
    }
}
