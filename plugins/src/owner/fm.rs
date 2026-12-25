use super::reply_chunked;
use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, cel_plugin};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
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

/// Keeps file commands inside `home`, also when the path goes through a symlink.
fn confine(target: PathBuf, home: &Path) -> BotResult<PathBuf> {
    fs::create_dir_all(home)?;
    let real_home = fs::canonicalize(home)?;
    // The deepest part that exists; `symlink_metadata` also finds links with a missing target.
    let real = target
        .ancestors()
        .find(|p| p.symlink_metadata().is_ok())
        .and_then(|p| fs::canonicalize(p).ok());
    if target.starts_with(home) && real.is_some_and(|r| r.starts_with(&real_home)) {
        return Ok(target);
    }
    Err(BotError::PluginExec(format!(
        "_{}_ ada di luar _data/Doc_. Pakai _$_ (shell) untuk folder lain.",
        target.display()
    )))
}

pub fn resolve_path(cwd: &Path, home: &Path, prev: Option<&Path>, raw: &str) -> BotResult<PathBuf> {
    let trimmed = raw.trim();
    let target = if trimmed == "-" {
        prev.unwrap_or(cwd).to_path_buf()
    } else if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        lexical_normalize(&home.join(rest))
    } else {
        // `join` replaces the base when the argument is an absolute path.
        lexical_normalize(&cwd.join(trimmed))
    };
    confine(target, home)
}

pub use cel_core::format_bytes as fmt_size;

fn split_tail_after_first_token(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if let Some(q) = trimmed.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let rest = &trimmed[1..];
        if let Some(end) = rest.find(q) {
            return rest[end + 1..].trim_start();
        }
    }
    trimmed
        .split_once(char::is_whitespace)
        .map_or("", |(_, r)| r)
}

/// Copying `src` onto itself empties the file, and copying it into itself never ends.
fn overlaps(src: &Path, dst: &Path) -> bool {
    let same_on_disk = || Some(fs::canonicalize(dst).ok()?.starts_with(fs::canonicalize(src).ok()?));
    dst.starts_with(src) || same_on_disk().unwrap_or(false)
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

fn copy_dir_recursive(src: &Path, dst: &Path, home: &Path) -> BotResult<u64> {
    fs::create_dir_all(dst)?;
    let mut files = 0u64;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = confine(entry.path(), home)?;
        let target = confine(dst.join(entry.file_name()), home)?;
        if entry.file_type()?.is_dir() {
            files += copy_dir_recursive(&from, &target, home)?;
        } else {
            fs::copy(from, target)?;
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
        .filter(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            !s.starts_with('.') && !matches!(s.as_ref(), "target" | "node_modules")
        })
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

fn read_text_preview(path: &Path, max_bytes: usize, from_end: bool) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| format!("gagal baca metadata: {e}"))?;
    if meta.is_dir() {
        return Err("target adalah direktori, gunakan _ls_".to_owned());
    }
    let mut f = fs::File::open(path).map_err(|e| format!("gagal membuka file: {e}"))?;
    let skip = if from_end { meta.len().saturating_sub(max_bytes as u64) } else { 0 };
    f.seek(SeekFrom::Start(skip)).map_err(|e| format!("gagal membaca file: {e}"))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes + 1));
    f.by_ref()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("gagal membaca file: {e}"))?;

    let truncated = !from_end && buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    if buf.iter().take(1024).any(|&b| b == 0) {
        return Err(format!(
            "file biner ({}), gunakan _.getfile_ untuk mengunduh",
            fmt_size(meta.len())
        ));
    }
    if skip > 0
        && let Some(line_end) = buf.iter().position(|&b| b == b'\n')
    {
        buf.drain(..=line_end);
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
        .transpose()?
        .unwrap_or_else(|| cwd.to_path_buf());

    if path.is_file() {
        let meta = fs::metadata(&path)?;
        return Ok(format!(
            "♯ *FILE MANAGER (ls)*\n> 📄 _{}_ — {}",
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
        format!("♯ *FILE MANAGER (_ls_)*"),
        format!("> *Path:* _{}_", path.display()),
        format!("> *Total:* {total_dirs} folder, {total_files} file"),
        String::new(),
    ];

    let mut shown = 0usize;
    for d in dirs {
        if shown >= MAX_LS_ITEMS {
            break;
        }
        out.push(format!("> 📁 _{d}/_"));
        shown += 1;
    }
    for (f, sz) in files {
        if shown >= MAX_LS_ITEMS {
            break;
        }
        out.push(format!("> 📄 _{f}_ ({})", fmt_size(sz)));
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
) -> BotResult<String> {
    let Some(arg) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        let mut s = cwd.to_string_lossy().into_owned();
        if !s.ends_with(std::path::MAIN_SEPARATOR) {
            s.push(std::path::MAIN_SEPARATOR);
        }
        return Ok(s);
    };
    let dir_hint = arg.ends_with('/') || arg.ends_with('\\');
    let resolved = resolve_path(cwd, home, prev, arg)?;
    let mut s = resolved.to_string_lossy().into_owned();
    if dir_hint && !s.ends_with(std::path::MAIN_SEPARATOR) {
        s.push(std::path::MAIN_SEPARATOR);
    }
    Ok(s)
}

fn save_media_to_dest(
    ctx: &PluginContext,
    cwd: &Path,
    home: &Path,
    prev: Option<&Path>,
    raw_dest: Option<&str>,
) -> BotResult<()> {
    let dest = resolve_save_dest(cwd, home, prev, raw_dest)?;
    let _ = ctx.react("⏳");
    match ctx.actions.save_quoted_media(&dest) {
        Ok((saved_path, bytes)) => {
            let _ = ctx.react("✅");
            ctx.reply(messages::ok(&format!(
                "Media disimpan ({}) ke _{saved_path}_",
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
    description = "File manager bergaya Linux (terkunci di data/Doc)"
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
                    &format!("Working directory saat ini: _{cwd_disp}_"),
                    "Semua perintah di atas bisa langsung dipanggil tanpa _fm_ (misal _.ls_, _.cd .._).",
                    "Terkunci di _data/Doc_; untuk folder lain pakai shell (_$_).",
                    "Reply media dengan _.getfile_ / _.savefile [sub/]_ untuk simpan ke _data/Doc_.",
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
            &[format!("> _{}_", cwd.display())],
        )),
        "ls" | "dir" => match cmd_ls(&cwd, &home, prev.as_deref(), &args) {
            Ok(txt) => reply_chunked(ctx, &txt, false),
            Err(err) => ctx.reply(messages::error(&format!("_ls_ gagal: {err}"))),
        },
        "cd" => {
            let target_raw = args.first().map(String::as_str).unwrap_or("~");
            let next = resolve_path(&cwd, &home, prev.as_deref(), target_raw)?;
            if !next.is_dir() {
                return ctx.reply(messages::error(&format!(
                    "Direktori tidak ditemukan: _{}_",
                    next.display()
                )));
            }
            let mut st = FM_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.prev = Some(std::mem::replace(&mut st.cwd, next.clone()));
            ctx.reply(messages::ok(&format!("Pindah ke: _{}_", next.display())))
        }
        "cat" => {
            let Some(file_arg) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}cat Cargo.toml_",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg)?;
            match read_text_preview(&target, MAX_CAT_BYTES, false) {
                Ok(text) => reply_chunked(ctx, &text, true),
                Err(msg) => ctx.reply(messages::error(&msg)),
            }
        }
        "head" | "tail" => {
            let (n, file_opt) = parse_line_count_and_path(&args);
            let Some(file_arg) = file_opt else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}{subcmd} -n 20 file.txt_",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg)?;
            match read_text_preview(&target, MAX_CAT_BYTES * 2, subcmd == "tail") {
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
                    "Contoh: {}mkdir folder_baru",
                    ctx.prefix
                )));
            }
            let mut created = Vec::new();
            for p in paths {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p)?;
                fs::create_dir_all(&target)?;
                created.push(format!("> 📁 _{}_", target.display()));
            }
            ctx.reply(messages::section("DIREKTORI DIBUAT", &created))
        }
        "touch" => {
            if args.is_empty() {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}touch catatan.txt_",
                    ctx.prefix
                )));
            }
            let mut done = Vec::new();
            for p in &args {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p)?;
                let _ = OpenOptions::new().create(true).write(true).open(&target)?;
                done.push(format!("> 📄 _{}_", target.display()));
            }
            ctx.reply(messages::section("FILE DISENTUH", &done))
        }
        "write" => {
            let Some(file_arg) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}write notes.txt isi teks_ (atau reply pesan teks)",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), file_arg)?;
            // Preserve exact content after first filename token (supports quoted filenames with spaces)
            let inline = split_tail_after_first_token(rest_raw);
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
                "Menulis {} ke _{}_",
                fmt_size(content.len() as u64),
                target.display()
            )))
        }
        "cp" => {
            let recursive = args.iter().any(|a| a == "-r" || a == "-R" || a == "-rf");
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            if paths.len() < 2 {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}cp [-r] sumber tujuan_",
                    ctx.prefix
                )));
            }
            let src = resolve_path(&cwd, &home, prev.as_deref(), paths[0])?;
            let mut dst = resolve_path(&cwd, &home, prev.as_deref(), paths[1])?;
            if dst.is_dir()
                && let Some(name) = src.file_name()
            {
                dst = confine(dst.join(name), &home)?;
            }
            if overlaps(&src, &dst) {
                return ctx.reply(messages::warn("Ditolak: tujuan sama dengan atau berada di dalam sumber."));
            }
            if let Some(parent) = dst.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            if src.is_dir() {
                if !recursive {
                    return ctx.reply(messages::warn("Gunakan flag _-r_ untuk menyalin direktori."));
                }
                let count = copy_dir_recursive(&src, &dst, &home)?;
                ctx.reply(messages::ok(&format!(
                    "Direktori disalin ({count} file): _{}_ -> _{}_",
                    src.display(),
                    dst.display()
                )))
            } else {
                let bytes = fs::copy(&src, &dst)?;
                ctx.reply(messages::ok(&format!(
                    "Disalin ({}): _{}_ -> _{}_",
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
                    "Contoh: _{}mv sumber tujuan_",
                    ctx.prefix
                )));
            }
            let src = resolve_path(&cwd, &home, prev.as_deref(), paths[0])?;
            let mut dst = resolve_path(&cwd, &home, prev.as_deref(), paths[1])?;
            if dst.is_dir()
                && let Some(name) = src.file_name()
            {
                dst = confine(dst.join(name), &home)?;
            }
            if overlaps(&src, &dst) {
                return ctx.reply(messages::warn("Ditolak: tujuan sama dengan atau berada di dalam sumber."));
            }
            if let Err(err) = fs::rename(&src, &dst) {
                if src.is_dir() {
                    copy_dir_recursive(&src, &dst, &home)?;
                    fs::remove_dir_all(&src)?;
                } else if fs::copy(&src, &dst).is_ok() {
                    fs::remove_file(&src)?;
                } else {
                    return Err(err.into());
                }
            }
            ctx.reply(messages::ok(&format!(
                "Dipindahkan: _{}_ -> _{}_",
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
                    "Contoh: _{}rm file.txt_ atau _{}rm -rf folder_",
                    ctx.prefix, ctx.prefix
                )));
            }
            let mut deleted = Vec::new();
            for p in paths {
                let target = resolve_path(&cwd, &home, prev.as_deref(), p)?;
                if target == home {
                    return ctx.reply(messages::warn(&format!(
                        "Ditolak: _{}_ adalah folder utama file manager.",
                        target.display()
                    )));
                }
                if target.is_dir() {
                    if !recursive {
                        return ctx.reply(messages::warn(&format!(
                            "_{}_ adalah direktori. Gunakan _-rf_ untuk menghapus rekursif.",
                            target.display()
                        )));
                    }
                    fs::remove_dir_all(&target)?;
                    deleted.push(format!("> 🗑️ _{}/_", target.display()));
                } else {
                    fs::remove_file(&target)?;
                    deleted.push(format!("> 🗑️ _{}_", target.display()));
                }
            }
            ctx.reply(messages::section("DIHAPUS", &deleted))
        }
        "stat" => {
            let Some(p) = args.first() else {
                return ctx.reply(messages::warn(&format!(
                    "Contoh: _{}stat Cargo.toml_",
                    ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), p)?;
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
                    format!("> *Path:* _{}_", target.display()),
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
                .transpose()?
                .unwrap_or_else(|| cwd.clone());
            let (bytes, files, dirs) = if target.is_file() {
                (fs::metadata(&target)?.len(), 1, 0)
            } else {
                dir_stats(&target)
            };
            ctx.reply(messages::section(
                "DISK USAGE (du)",
                &[
                    format!("> *Path:* _{}_", target.display()),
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
                .transpose()?
                .unwrap_or_else(|| cwd.clone());
            let root_label = if path_arg.is_none() {
                ".".to_owned()
            } else {
                format!("{}/", target.display())
            };
            let mut lines = vec![root_label];
            build_tree(&target, "", 0, max_depth, &mut lines);
            reply_chunked(ctx, &lines.join("\n"), true)
        }
        "find" => {
            let paths: Vec<_> = args.iter().filter(|a| !a.starts_with('-')).collect();
            let (root, pattern) = match paths.as_slice() {
                [] => {
                    return ctx.reply(messages::warn(&format!(
                        "Contoh: _{}find sticker_ atau _{}find crates Cargo_",
                        ctx.prefix, ctx.prefix
                    )));
                }
                [pat] => (cwd.clone(), pat.to_ascii_lowercase()),
                [dir, pat, ..] => (
                    resolve_path(&cwd, &home, prev.as_deref(), dir)?,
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
                        hits.push(format!("> _{}{suffix}_", rel.display()));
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
                    "Tidak ada kecocokan untuk _{pattern}_."
                )))
            } else {
                let count = hits.len();
                let mut body = vec![format!("> *Root:* _{}_ ({count} hasil)", root.display())];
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
                    .and_then(|p| resolve_path(&cwd, &home, prev.as_deref(), p).ok())
                    .is_some_and(|p| p.is_file());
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
                    "Contoh: _{}getfile laporan.pdf_ atau reply media dengan _{}getfile [sub/nama]_",
                    ctx.prefix, ctx.prefix
                )));
            };
            let target = resolve_path(&cwd, &home, prev.as_deref(), p)?;
            if !target.is_file() {
                return ctx.reply(messages::error(&format!(
                    "File tidak ditemukan: _{}_",
                    target.display()
                )));
            }
            let _ = ctx.react("⏳");
            let cap = format!("📄 _{}_", target.display());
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
            "Sub-perintah _{other}_ tidak dikenal. Ketik _{}fm_ untuk melihat daftar perintah.",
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

    /// A real `data/Doc` in a temp folder, removed when dropped.
    struct TestDoc(PathBuf);
    impl TestDoc {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("cel_fm_{}_{name}", std::process::id()));
            fs::create_dir_all(default_doc_base(&root)).unwrap();
            Self(root)
        }
        fn home(&self) -> PathBuf {
            default_doc_base(&self.0)
        }
    }
    impl Drop for TestDoc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_tilde_dash_and_dotdot() {
        let doc = TestDoc::new("resolve");
        let home = doc.home();
        let cwd = home.join("materi/bab1");
        let prev = home.join("foto");
        let resolve = |raw| resolve_path(&cwd, &home, Some(&prev), raw).unwrap();
        assert_eq!(resolve(".."), home.join("materi"));
        assert_eq!(resolve("../.."), home);
        assert_eq!(resolve("~/src"), home.join("src"));
        assert_eq!(resolve("-"), prev);
    }

    #[test]
    fn refuses_paths_outside_doc() {
        let doc = TestDoc::new("outside");
        let home = doc.home();
        let absolute = doc.0.join(".env");
        let neighbour = doc.0.join("data/Doc2/a.txt");
        for raw in [
            "..",
            "../../.env",
            "~/../state.json",
            "sub/../../wa.db",
            "/etc/passwd",
            absolute.to_str().unwrap(),
            neighbour.to_str().unwrap(),
        ] {
            assert!(resolve_path(&home, &home, None, raw).is_err(), "{raw}");
        }
        assert!(resolve_save_dest(&home, &home, None, Some("../")).is_err());
    }

    #[test]
    fn refuses_links_that_lead_outside_doc() {
        let doc = TestDoc::new("link");
        let home = doc.home();
        let outside = doc.0.join("rahasia");
        fs::create_dir_all(&outside).unwrap();
        let folder = home.join("isi");
        fs::create_dir_all(&folder).unwrap();
        let link = folder.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([link.as_os_str(), outside.as_os_str()])
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(resolve_path(&home, &home, None, "isi/link/a.txt").is_err());
        assert!(resolve_path(&home, &home, None, "isi/link/baru/b.txt").is_err());
        assert!(copy_dir_recursive(&folder, &home.join("salinan"), &home).is_err());
    }

    #[test]
    fn detects_copying_onto_or_into_itself() {
        let doc = TestDoc::new("overlap");
        let a = doc.home().join("a");
        fs::create_dir_all(&a).unwrap();
        assert!(overlaps(&a, &a));
        assert!(overlaps(&a, &a.join("backup")));
        assert!(!overlaps(&a, &doc.home().join("ab")));
        assert!(!overlaps(&a.join("x"), &a));
    }

    #[test]
    fn tail_reads_the_end_of_a_big_file() {
        let doc = TestDoc::new("tail");
        let file = doc.home().join("log.txt");
        let body: Vec<String> = (0..5000).map(|i| format!("baris {i}")).collect();
        fs::write(&file, body.join("\n")).unwrap();
        let text = read_text_preview(&file, 1000, true).unwrap();
        assert!(text.ends_with("baris 4999"));
        assert!(text.starts_with("baris "), "partial first line is dropped");
        assert!(read_text_preview(&file, 1000, false).unwrap().starts_with("baris 0\n"));
    }

    #[test]
    fn formats_human_sizes() {
        assert_eq!(fmt_size(500), "500 B");
        assert_eq!(fmt_size(2048), "2.0 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn splits_tail_after_quoted_filename() {
        assert_eq!(split_tail_after_first_token("\"my note.txt\" hello world"), "hello world");
        assert_eq!(split_tail_after_first_token("note.txt hi"), "hi");
    }

    #[test]
    fn save_dest_keeps_the_subfolder_hint() {
        let doc = TestDoc::new("save");
        let base = doc.home();
        let saved_dir = resolve_save_dest(&base, &base, None, Some("materi/")).unwrap();
        assert!(saved_dir.ends_with(std::path::MAIN_SEPARATOR));
        assert!(saved_dir.contains("materi"));
    }
}
