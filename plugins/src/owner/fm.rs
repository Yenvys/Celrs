use super::reply_chunked;
use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LS_ITEMS: usize = 150;
const MAX_TREE_ITEMS: usize = 120;
const MAX_FIND_HITS: usize = 80;
const MAX_CAT_BYTES: usize = 48 * 1024;
const DEFAULT_LINES: usize = 25;

struct FmState {
    home: PathBuf,
    cwd: PathBuf,
    prev: Option<PathBuf>,
}

fn default_doc_base(bot_root: &Path) -> PathBuf {
    bot_root.join("data").join("Doc")
}

impl FmState {
    fn new() -> Self {
        let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let doc_base = default_doc_base(&root);
        let _ = fs::create_dir_all(&doc_base);
        Self {
            home: doc_base.clone(),
            cwd: doc_base,
            prev: None,
        }
    }
}

static FM_STATE: LazyLock<Mutex<FmState>> = LazyLock::new(|| Mutex::new(FmState::new()));

pub fn split_fm_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                quote = None;
            }
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
            }
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None if c == '\\' && cfg!(not(windows)) => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !out.has_root() {
                    out.push(comp);
                }
            }
            _ => out.push(comp),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn resolve_path(cwd: &Path, home: &Path, prev: Option<&Path>, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return cwd.to_path_buf();
    }
    if trimmed == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return lexical_normalize(&home.join(rest));
    }
    if trimmed == "-" {
        return prev.unwrap_or(cwd).to_path_buf();
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        lexical_normalize(p)
    } else {
        lexical_normalize(&cwd.join(p))
    }
}

pub fn fmt_size(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.2} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_time_wib(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let wib = secs + 7 * 3600;
    let days = wib / 86_400;
    let rem = wib % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = mp + if mp < 10 { 3 } else { -9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} WIB")
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<u64> {
    fs::create_dir_all(dst)?;
    let mut files = 0u64;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            files += copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
            files += 1;
        }
    }
    Ok(files)
}

fn dir_stats(root: &Path) -> (u64, u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut dirs = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                dirs += 1;
                stack.push(entry.path());
            } else {
                files += 1;
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    (bytes, files, dirs)
}

fn build_tree(
    dir: &Path,
    prefix: &str,
    depth: usize,
    max_depth: usize,
    lines: &mut Vec<String>,
) {
    if depth >= max_depth || lines.len() >= MAX_TREE_ITEMS {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    entries.sort_by(|a, b| {
        let ad = a.file_type().map(|t| !t.is_dir()).unwrap_or(true);
        let bd = b.file_type().map(|t| !t.is_dir()).unwrap_or(true);
        ad.cmp(&bd)
            .then_with(|| {
                a.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .cmp(&b.file_name().to_string_lossy().to_ascii_lowercase())
            })
    });

    let total = entries.len();
    for (idx, entry) in entries.into_iter().enumerate() {
        if lines.len() >= MAX_TREE_ITEMS {
            lines.push(format!("{prefix}... (dipotong)"));
            return;
        }
        let last = idx + 1 == total;
        let branch = if last { "└── " } else { "├── " };
        let child_prefix = if last { "    " } else { "│   " };
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            lines.push(format!("{prefix}{branch}{name}/"));
            build_tree(
                &entry.path(),
                &format!("{prefix}{child_prefix}"),
                depth + 1,
                max_depth,
                lines,
            );
        } else {
            let sz = entry.metadata().map(|m| fmt_size(m.len())).unwrap_or_default();
            lines.push(format!("{prefix}{branch}{name} ({sz})"));
        }
    }
}

fn read_text_preview(path: &Path, max_bytes: usize) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| format!("gagal baca metadata: {e}"))?;
    if meta.is_dir() {
        return Err("target adalah direktori, gunakan `ls`".to_owned());
    }
    let mut f = fs::File::open(path).map_err(|e| format!("gagal membuka file: {e}"))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes + 1));
    f.by_ref()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("gagal membaca file: {e}"))?;

    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    if buf.iter().take(1024).any(|&b| b == 0) {
        return Err(format!(
            "file biner ({}), gunakan `.getfile` untuk mengunduh",
            fmt_size(meta.len())
        ));
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str(&format!(
            "\n\n... [terpotong, total {} — gunakan .getfile untuk unduh utuh]",
            fmt_size(meta.len())
        ));
    }
    Ok(text)
}

fn parse_line_count_and_path<'a>(args: &'a [String]) -> (usize, Option<&'a str>) {
    let mut lines = DEFAULT_LINES;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n"
            && let Some(val) = args.get(i + 1)
            && let Ok(n) = val.parse::<usize>()
        {
            lines = n.clamp(1, 500);
            i += 2;
            continue;
        }
        if let Some(num) = a.strip_prefix('-').and_then(|s| s.parse::<usize>().ok()) {
            lines = num.clamp(1, 500);
            i += 1;
            continue;
        }
        return (lines, Some(a));
    }
    (lines, None)
}

fn cmd_ls(cwd: &Path, home: &Path, prev: Option<&Path>, args: &[String]) -> BotResult<String> {
    let mut show_hidden = false;
    let mut target_arg: Option<&str> = None;
    for a in args {
        if a.starts_with('-') {
            if a.contains('a') || a.contains('A') {
                show_hidden = true;
            }
        } else if target_arg.is_none() {
            target_arg = Some(a.as_str());
        }
    }
    let path = target_arg
        .map(|t| resolve_path(cwd, home, prev, t))
        .unwrap_or_else(|| cwd.to_path_buf());

    if path.is_file() {
        let meta = fs::metadata(&path)?;
        return Ok(format!(
            "♯ *FILE MANAGER (ls)*\n> 📄 `{}` — {}",
            path.display(),
            fmt_size(meta.len())
        ));
    }

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let meta = entry.metadata();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            dirs.push(name);
        } else {
            let sz = meta.map(|m| m.len()).unwrap_or(0);
            files.push((name, sz));
        }
    }
    dirs.sort_by_key(|d| d.to_ascii_lowercase());
    files.sort_by_key(|(f, _)| f.to_ascii_lowercase());

    let total_dirs = dirs.len();
    let total_files = files.len();
    let mut out = vec![
        format!("♯ *FILE MANAGER (`ls`)*"),
        format!("> *Path:* `{}`", path.display()),
        format!("> *Total:* {total_dirs} folder, {total_files} file"),
        String::new(),
    ];

    let mut shown = 0usize;
    for d in dirs {
        if shown >= MAX_LS_ITEMS {
            break;
        }
        out.push(format!("> 📁 `{d}/`"));
        shown += 1;
    }
    for (f, sz) in files {
        if shown >= MAX_LS_ITEMS {
            break;
        }
        out.push(format!("> 📄 `{f}` ({})", fmt_size(sz)));
        shown += 1;
    }
    let total = total_dirs + total_files;
    if total == 0 {
        out.push("> _(direktori kosong)_".to_owned());
    } else if total > shown {
        out.push(format!("> _... dan {} item lainnya_", total - shown));
    }
    Ok(out.join("\n"))
}

fn resolve_save_dest(
    cwd: &Path,
    home: &Path,
    prev: Option<&Path>,
    raw: Option<&str>,
) -> String {
    let Some(arg) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        let mut s = cwd.to_string_lossy().into_owned();
        if !s.ends_with(std::path::MAIN_SEPARATOR) {
            s.push(std::path::MAIN_SEPARATOR);
        }
        return s;
    };
    let dir_hint = arg.ends_with('/') || arg.ends_with('\\');
    let resolved = resolve_path(cwd, home, prev, arg);
    let mut s = resolved.to_string_lossy().into_owned();
    if dir_hint && !s.ends_with(std::path::MAIN_SEPARATOR) {
        s.push(std::path::MAIN_SEPARATOR);
    }
    s
}

fn save_media_to_dest(
    ctx: &PluginContext,
    cwd: &Path,
    home: &Path,
    prev: Option<&Path>,
    raw_dest: Option<&str>,
) -> BotResult<()> {
    let dest = resolve_save_dest(cwd, home, prev, raw_dest);
    let _ = ctx.react("⏳");
    match ctx.actions.save_quoted_media(&dest) {
        Ok((saved_path, bytes)) => {
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Media disimpan ({}) ke `{saved_path}`",
                fmt_size(bytes as u64)
            )))
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Gagal menyimpan media: {err}")))
        }
    }
}

#[cel_plugin(
    name = "fm",
    aliases = [
        "fm", "ls", "dir", "cd", "pwd", "cat", "head", "tail", "mkdir", "touch",
        "rm", "cp", "mv", "find", "stat", "tree", "du", "write", "getfile", "savefile"
    ],
    category = "owner",
    owner_only = true,
    usage = "<cmd linux> [argumen]",
    description = "File manager bergaya Linux (base di data/Doc, tetap bebas akses folder lain)"
)]
fn handle_fm(ctx: &PluginContext) -> BotResult<()> {
    let caller_cmd = ctx.command.to_ascii_lowercase();
    let (subcmd, rest_raw) = if caller_cmd == "fm" {
        let trimmed = ctx.query.trim();
        if trimmed.is_empty() {
            let cwd_disp = {
                let st = FM_STATE.lock().unwrap_or_else(|e| e.into_inner());
                st.cwd.display().to_string()
            };
            return ctx.reply(messages::format_usage(
                &ctx.prefix,
                "fm <cmd> [arg]",
                &[
                    "ls [-a] [dir]",
                    "dir [dir]",
                    "cd <path|~|->",
                    "pwd",
                    "cat <file>",
                    "head -n 20 <file>",
                    "tail -n 20 <file>",
                    "mkdir <dir>",
                    "touch <file>",
                    "write <file> <isi>",
                    "cp [-r] <src> <dst>",
                    "mv <src> <dst>",
                    "rm [-rf] <path>",
                    "find [dir] <pola>",
                    "tree [-L 2] [dir]",
                    "stat <path>",
                    "du [dir]",
                    "getfile <file>",
                    "savefile [sub/nama]",
                ],
                &[
                    &format!("Working directory saat ini: `{cwd_disp}`"),
                    "Semua perintah di atas bisa langsung dipanggil tanpa `fm` (misal `.ls`, `.cd ..`).",
                    "Reply media dengan `.getfile` / `.savefile [sub/]` untuk simpan ke `data/Doc`.",
                ],
                "Linux-Style File Manager",
            ));
        }
        match trimmed.split_once(char::is_whitespace) {
            Some((sub, tail)) => (sub.to_ascii_lowercase(), tail.trim()),
            None => (trimmed.to_ascii_lowercase(), ""),
        }
    } else {
        (caller_cmd, ctx.query.trim())
    };

    let args = split_fm_args(rest_raw);
    let (cwd, home, prev) = {
        let st = FM_STATE.lock().unwrap_or_else(|e| e.into_inner());
        (st.cwd.clone(), st.home.clone(), st.prev.clone())
    };

    match subcmd.as_str() {
        "pwd" => ctx.reply(messages::section(
            "CURRENT DIRECTORY",
            &[format!("> `{}`", cwd.display())],
        )),
        "ls" | "dir" => match cmd_ls(&cwd, &home, prev.as_deref(), &args) {
            Ok(txt) => reply_chunked(ctx, &txt, false),
            Err(err) => ctx.reply(messages::error(&format!("`ls` gagal: {err}"))),
        },
        "cd" => {
            let target_raw = args.first().map(String::as_str).unwrap_or("~");
            let next = resolve_path(&cwd, &home, prev.as_deref(), target_raw);
            if !next.is_dir() {
                return ctx.reply(messages::error(&format!(
                    "Direktori tidak ditemukan: `{}`",
                    next.display()
                )));
            }
            let canonical = fs::canonicalize(&next).unwrap_or(next);
            let mut st = FM_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.prev = Some(st.cwd.clone());
            st.cwd = canonical.clone();
            ctx.reply(messages::ok(&format!(
                "Pindah ke: `{}`",
                canonical.display()
            )))
        }
        "cat" => {
            let Some(file_arg) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}cat Cargo.toml`",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg);
            match read_text_preview(&target, MAX_CAT_BYTES) {
                Ok(text) => reply_chunked(ctx, &text, true),
                Err(msg) => ctx.reply(messages::error(&msg)),
            }
        }
        "head" | "tail" => {
            let (n, file_opt) = parse_line_count_and_path(&args);
            let Some(file_arg) = file_opt else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}{subcmd} -n 20 file.txt`",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg);
            match read_text_preview(&target, MAX_CAT_BYTES * 2) {
                Ok(text) => {
                    let all: Vec<&str> = text.lines().collect();
                    let slice = if subcmd == "head" {
                        &all[..all.len().min(n)]
                    } else {
                        &all[all.len().saturating_sub(n)..]
                    };
                    reply_chunked(ctx, &slice.join("\n"), true)
                }
                Err(msg) => ctx.reply(messages::error(&msg)),
            }
        }
        "mkdir" => {
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if paths.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}mkdir folder_baru`",
                    ctx.prefix
                )));
            }
            let mut created = Vec::new();
            for p in paths {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p);
                fs::create_dir_all(&target)?;
                created.push(format!("> 📁 `{}`", target.display()));
            }
            ctx.reply(messages::section("DIREKTORI DIBUAT", &created))
        }
        "touch" => {
            if args.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}touch catatan.txt`",
                    ctx.prefix
                )));
            }
            let mut done = Vec::new();
            for p in &args {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p);
                let _ = OpenOptions::new().create(true).write(true).open(&target)?;
                done.push(format!("> 📄 `{}`", target.display()));
            }
            ctx.reply(messages::section("FILE DISENTUH", &done))
        }
        "write" => {
            let Some(file_arg) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}write notes.txt isi teks` (atau reply pesan teks)",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg);
            // Preserve exact content after first whitespace-delimited filename token if unquoted
            let inline = rest_raw
                .split_once(char::is_whitespace)
                .map(|(_, r)| r)
                .unwrap_or("");
            let content = if !inline.is_empty() {
                inline.to_owned()
            } else if let Some(q) = &ctx.msg.quoted
                && !q.body.is_empty()
            {
                q.body.clone()
            } else {
                return ctx.reply(messages::warn(
                    "Berikan isi teks setelah nama file atau reply pesan teks.",
                ));
            };
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, content.as_bytes())?;
            ctx.reply(messages::ok(&format!(
                "Menulis {} ke `{}`",
                fmt_size(content.len() as u64),
                target.display()
            )))
        }
        "cp" => {
            let recursive = args.iter().any(|a| a == "-r" || a == "-R" || a == "-rf");
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if paths.len() < 2 {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}cp [-r] sumber tujuan`",
                    ctx.prefix
                )));
            }
            let src = resolve_path(&cwd, &home, prev.as_deref(), paths[0]);
            let mut dst = resolve_path(&cwd, &home, prev.as_deref(), paths[1]);
            if dst.is_dir()
                && let Some(name) = src.file_name()
            {
                dst = dst.join(name);
            }
            if src.is_dir() {
                if !recursive {
                    return ctx.reply(messages::warn("Gunakan flag `-r` untuk menyalin direktori."));
                }
                let count = copy_dir_recursive(&src, &dst)?;
                ctx.reply(messages::ok(&format!(
                    "Direktori disalin ({count} file): `{}` -> `{}`",
                    src.display(),
                    dst.display()
                )))
            } else {
                let bytes = fs::copy(&src, &dst)?;
                ctx.reply(messages::ok(&format!(
                    "Disalin ({}): `{}` -> `{}`",
                    fmt_size(bytes),
                    src.display(),
                    dst.display()
                )))
            }
        }
        "mv" => {
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if paths.len() < 2 {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}mv sumber tujuan`",
                    ctx.prefix
                )));
            }
            let src = resolve_path(&cwd, &home, prev.as_deref(), paths[0]);
            let mut dst = resolve_path(&cwd, &home, prev.as_deref(), paths[1]);
            if dst.is_dir()
                && let Some(name) = src.file_name()
            {
                dst = dst.join(name);
            }
            if let Err(err) = fs::rename(&src, &dst) {
                if src.is_dir() {
                    copy_dir_recursive(&src, &dst)?;
                    fs::remove_dir_all(&src)?;
                } else if fs::copy(&src, &dst).is_ok() {
                    fs::remove_file(&src)?;
                } else {
                    return Err(err.into());
                }
            }
            ctx.reply(messages::ok(&format!(
                "Dipindahkan: `{}` -> `{}`",
                src.display(),
                dst.display()
            )))
        }
        "rm" => {
            let recursive = args
                .iter()
                .any(|a| a.starts_with('-') && (a.contains('r') || a.contains('R')));
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if paths.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}rm file.txt` atau `{}rm -rf folder`",
                    ctx.prefix, ctx.prefix
                )));
            }
            let mut deleted = Vec::new();
            for p in paths {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p);
                if target.is_dir() {
                    if !recursive {
                        return ctx.reply(messages::warn(&format!(
                            "`{}` adalah direktori. Gunakan `-rf` untuk menghapus rekursif.",
                            target.display()
                        )));
                    }
                    fs::remove_dir_all(&target)?;
                    deleted.push(format!("> 🗑️ `{}/`", target.display()));
                } else {
                    fs::remove_file(&target)?;
                    deleted.push(format!("> 🗑️ `{}`", target.display()));
                }
            }
            ctx.reply(messages::section("DIHAPUS", &deleted))
        }
        "stat" => {
            let Some(p) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}stat Cargo.toml`",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), p);
            let meta = fs::metadata(&target)?;
            let kind = if meta.is_dir() {
                "Direktori"
            } else if meta.is_symlink() {
                "Symlink"
            } else {
                "File"
            };
            let perm = if meta.permissions().readonly() {
                "read-only"
            } else {
                "read-write"
            };
            let mod_str = meta
                .modified()
                .map(fmt_time_wib)
                .unwrap_or_else(|_| "-".to_owned());
            ctx.reply(messages::section(
                "STATISTIK FILE",
                &[
                    format!("> *Path:* `{}`", target.display()),
                    format!("> *Tipe:* {kind}"),
                    format!("> *Ukuran:* {} ({} B)", fmt_size(meta.len()), meta.len()),
                    format!("> *Izin:* {perm}"),
                    format!("> *Diubah:* {mod_str}"),
                ],
            ))
        }
        "du" => {
            let path_arg = args.iter().find(|a| !a.starts_with('-')).map(String::as_str);
            let target = path_arg
                .map(|p| resolve_path(&cwd, &home, prev.as_deref(), p))
                .unwrap_or_else(|| cwd.clone());
            let (bytes, files, dirs) = if target.is_file() {
                (fs::metadata(&target)?.len(), 1, 0)
            } else {
                dir_stats(&target)
            };
            ctx.reply(messages::section(
                "DISK USAGE (du)",
                &[
                    format!("> *Path:* `{}`", target.display()),
                    format!("> *Total Ukuran:* {}", fmt_size(bytes)),
                    format!("> *Isi:* {dirs} folder, {files} file"),
                ],
            ))
        }
        "tree" => {
            let mut max_depth = 2usize;
            let mut path_arg: Option<&str> = None;
            let mut i = 0;
            while i < args.len() {
                if args[i] == "-L"
                    && let Some(val) = args.get(i + 1)
                    && let Ok(d) = val.parse::<usize>()
                {
                    max_depth = d.clamp(1, 4);
                    i += 2;
                    continue;
                }
                if !args[i].starts_with('-') && path_arg.is_none() {
                    path_arg = Some(args[i].as_str());
                }
                i += 1;
            }
            let target = path_arg
                .map(|p| resolve_path(&cwd, &home, prev.as_deref(), p))
                .unwrap_or_else(|| cwd.clone());
            let mut lines = vec![format!("{}/", target.display())];
            build_tree(&target, "", 0, max_depth, &mut lines);
            reply_chunked(ctx, &lines.join("\n"), true)
        }
        "find" => {
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            let (root, pattern) = match paths.as_slice() {
                [] => {
                    return ctx.reply(messages::warn(&format!(
                        "Contoh: `{}find sticker` atau `{}find crates Cargo`",
                        ctx.prefix, ctx.prefix
                    )));
                }
                [pat] => (cwd.clone(), pat.to_ascii_lowercase()),
                [dir, pat, ..] => (
                    resolve_path(&cwd, &home, prev.as_deref(), dir),
                    pat.to_ascii_lowercase(),
                ),
            };
            let mut hits = Vec::new();
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let p = entry.path();
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    if name.contains(&pattern) {
                        let rel = p.strip_prefix(&root).unwrap_or(&p);
                        let suffix = if is_dir { "/" } else { "" };
                        hits.push(format!("> `{}{suffix}`", rel.display()));
                        if hits.len() >= MAX_FIND_HITS {
                            break;
                        }
                    }
                    if is_dir && name != ".git" && name != "target" {
                        stack.push(p);
                    }
                }
                if hits.len() >= MAX_FIND_HITS {
                    break;
                }
            }
            if hits.is_empty() {
                ctx.reply(messages::warn(&format!(
                    "Tidak ada kecocokan untuk `{pattern}`."
                )))
            } else {
                let count = hits.len();
                let mut body = vec![format!("> *Root:* `{}` ({count} hasil)", root.display())];
                body.extend(hits);
                ctx.reply(messages::section("HASIL PENCARIAN (find)", &body))
            }
        }
        "getfile" => {
            let has_incoming_media =
                ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
            if has_incoming_media {
                let first_exists_as_file = args
                    .first()
                    .map(|p| resolve_path(&cwd, &home, prev.as_deref(), p).is_file())
                    .unwrap_or(false);
                if args.is_empty() || !first_exists_as_file {
                    return save_media_to_dest(
                        ctx,
                        &cwd,
                        &home,
                        prev.as_deref(),
                        args.first().map(String::as_str),
                    );
                }
            }

            let Some(p) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: `{}getfile laporan.pdf` atau reply media dengan `{}getfile [sub/nama]`",
                    ctx.prefix, ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), p);
            if !target.is_file() {
                return ctx.reply(messages::error(&format!(
                    "File tidak ditemukan: `{}`",
                    target.display()
                )));
            }
            let _ = ctx.react("⏳");
            let cap = format!("📄 `{}`", target.display());
            match ctx
                .actions
                .send_local_file(&target.to_string_lossy(), Some(&cap))
            {
                Ok(()) => {
                    let _ = ctx.react("✅");
                    Ok(())
                }
                Err(err) => {
                    let _ = ctx.react("❌");
                    ctx.reply(messages::error(&format!("Gagal mengirim file: {err}")))
                }
            }
        }
        "savefile" => save_media_to_dest(
            ctx,
            &cwd,
            &home,
            prev.as_deref(),
            args.first().map(String::as_str),
        ),
        other => ctx.reply(messages::warn(&format!(
            "Sub-perintah `{other}` tidak dikenal. Ketik `{}fm` untuk melihat daftar perintah.",
            ctx.prefix
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quoted_and_unquoted_args() {
        assert_eq!(
            split_fm_args(r#"cp "my folder/a.txt" 'dest dir/b.txt'"#),
            vec!["cp", "my folder/a.txt", "dest dir/b.txt"]
        );
    }

    #[test]
    fn resolves_tilde_dash_and_dotdot() {
        let cwd = Path::new("/repo/crates/cel-wa");
        let home = Path::new("/repo");
        let prev = Path::new("/repo/plugins");
        assert_eq!(resolve_path(cwd, home, Some(prev), ".."), Path::new("/repo/crates"));
        assert_eq!(resolve_path(cwd, home, Some(prev), "~/src"), Path::new("/repo/src"));
        assert_eq!(resolve_path(cwd, home, Some(prev), "-"), Path::new("/repo/plugins"));
    }

    #[test]
    fn formats_human_sizes() {
        assert_eq!(fmt_size(500), "500 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn doc_base_defaults_to_data_doc_and_preserves_subfolder_hint() {
        let base = default_doc_base(Path::new("/root/celrs"));
        assert_eq!(base, Path::new("/root/celrs/data/Doc"));

        let saved_dir = resolve_save_dest(&base, &base, None, Some("materi/"));
        assert!(saved_dir.ends_with(std::path::MAIN_SEPARATOR));
        assert!(saved_dir.contains("materi"));

        // Still allows navigating out of data/Doc via .. or absolute paths
        assert_eq!(
            resolve_path(&base, &base, None, "../.."),
            Path::new("/root/celrs")
        );
    }
}
