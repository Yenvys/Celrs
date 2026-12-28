//! Bundles the source code of one command into a single file that can be shared.

use super::restart::find_repo_root;
use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, PluginMeta, cel_plugin};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const API: &str = "crates/cel-plugin-api/src/context.rs";
const ACTIONS: &str = "crates/cel-wa/src/actions.rs";
const ENGINE: &str = "crates/cel-wa/src";

/// Every CelRust bot has these already, so a snippet does not repeat them.
const BASE_ACTIONS: &[&str] = &[
    "bot_name", "react", "reply_text", "runtime_snapshot", "send_local_file", "send_text", "spawn_background", "uptime_secs",
    "block_on", "send_reply",
];
const BASE_HELPERS: &[&str] = &["media_ops::download_target_media", "media_ops::send_doc", "sticker::session_key"];

struct Part {
    path: String,
    code: String,
    /// Belongs inside a file that exists already.
    piece: bool,
}

struct Snippet {
    /// File name of the plugin without `.rs`.
    stem: String,
    parts: Vec<Part>,
    /// The line in `plugins/src/lib.rs` that keeps the plugin in the binary.
    register: String,
    needs: Vec<String>,
}

fn read(root: &Path, path: &str) -> BotResult<String> {
    fs::read_to_string(root.join(path)).map_err(|e| BotError::PluginExec(format!("{path} tidak bisa dibaca: {e}")))
}

fn without_tests(code: &str) -> String {
    let end = code.find("\n#[cfg(test)]\nmod tests {").unwrap_or(code.len());
    format!("{}\n", code[..end].trim_end())
}

fn sorted_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    // `mod.rs` explains the rest, so it goes first.
    files.sort_by_key(|p| (!p.ends_with("mod.rs"), p.clone()));
    files
}

fn relative(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

fn plugin_file(root: &Path, name: &str) -> Option<PathBuf> {
    let wanted = format!("name = \"{name}\"");
    sorted_files(&root.join("plugins/src")).iter().flat_map(|dir| sorted_files(dir)).find(|file| {
        let code = fs::read_to_string(file).unwrap_or_default();
        code.split("\n#[cel_plugin(").nth(1).and_then(|c| c.split(")]").next()).is_some_and(|c| c.contains(&wanted))
    })
}

/// Names of the methods that `code` calls on `receiver`.
fn calls<'a>(code: &'a str, receiver: &str) -> Vec<&'a str> {
    code.split(receiver)
        .skip(1)
        .filter_map(|after| {
            let after = after.trim_start().strip_prefix('.')?.trim_start();
            let (name, _) = after.split_once('(')?;
            (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(name)
        })
        .collect()
}

/// One method of an `impl` or `trait` block, relying on the usual indentation of four spaces.
fn method<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let code = &source[source.find(&format!("\n    fn {name}("))? + 1..];
    let end = match (code.find(";\n"), code.find("{\n")) {
        (Some(semicolon), brace) if brace.is_none_or(|b| semicolon < b) => semicolon + 2,
        _ => code.find("\n    }\n")? + 7,
    };
    Some(&code[..end])
}

/// Files of the engine that `code` calls into.
fn engine_files(root: &Path, code: &str) -> Vec<PathBuf> {
    let code = BASE_HELPERS.iter().fold(code.to_owned(), |c, helper| c.replace(helper, ""));
    let mut found = Vec::new();
    for entry in sorted_files(&root.join(ENGINE)) {
        let Some(module) = entry.file_stem().and_then(|s| s.to_str()) else { continue };
        let marker = format!("{module}::");
        let uses = code.match_indices(&marker).filter(|(at, _)| {
            !code[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_')
        });
        for (at, path) in uses {
            let next = code[at + path.len()..].split(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or_default();
            let inner = entry.join(format!("{next}.rs"));
            if entry.is_file() {
                found.push(entry.clone());
            } else if inner.is_file() {
                found.push(inner);
            } else {
                found.extend(sorted_files(&entry));
            }
        }
    }
    found
}

fn collect(root: &Path, name: &str) -> BotResult<Snippet> {
    let file = plugin_file(root, name).ok_or_else(|| BotError::PluginExec(format!("kode {name} tidak ketemu di repo")))?;
    let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let path = relative(root, &file);
    let plugin = without_tests(&read(root, &path)?);
    let (api, actions) = (read(root, API)?, read(root, ACTIONS)?);

    let mut todo: Vec<&str> = calls(&plugin, "actions");
    let mut done: Vec<&str> = Vec::new();
    let (mut declared, mut written, mut files) = (Vec::new(), Vec::new(), Vec::new());
    while let Some(name) = todo.pop() {
        if BASE_ACTIONS.contains(&name) || done.contains(&name) {
            continue;
        }
        done.push(name);
        declared.extend(method(&api, name));
        if let Some(code) = method(&actions, name) {
            written.push(code);
            todo.extend(calls(code, "self"));
            files.extend(engine_files(root, code));
        }
    }

    let mut parts = vec![Part { path, code: plugin.clone(), piece: false }];
    for (path, pieces) in [(API, declared), (ACTIONS, written)] {
        if !pieces.is_empty() {
            parts.push(Part { path: path.to_owned(), code: pieces.join("\n"), piece: true });
        }
    }
    for file in files {
        let path = relative(root, &file);
        if !parts.iter().any(|p| p.path == path) {
            let code = without_tests(&read(root, &path)?);
            parts.push(Part { path, code, piece: false });
        }
    }
    let marker = format!("::{stem}::PLUGIN_");
    let list = read(root, "plugins/src/lib.rs")?;
    let register = list.lines().find(|l| l.contains(&marker)).unwrap_or_default().trim().to_owned();
    let needs = needs(root, &parts);
    Ok(Snippet { stem, parts, register, needs })
}

/// Files of the base that the snippet uses but does not contain.
fn needs(root: &Path, parts: &[Part]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for part in parts {
        let base = part.path.rsplit_once('/').map_or("", |(dir, _)| dir);
        for line in part.code.lines() {
            let (dir, path) = match (line.strip_prefix("use crate::"), line.strip_prefix("use super::")) {
                (Some(path), _) => (ENGINE, path),
                (_, Some(path)) => (base, path),
                _ => continue,
            };
            let names: Vec<&str> = path.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|n| !n.is_empty()).collect();
            // `a::b` is a file, or something inside the file `a`.
            let file = [names.iter().take(2), names.iter().take(1)]
                .map(|names| format!("{dir}/{}.rs", names.copied().collect::<Vec<_>>().join("/")))
                .into_iter()
                .find(|file| root.join(file).is_file());
            if let Some(file) = file
                && !found.contains(&file)
                && !parts.iter().any(|p| p.path == file)
            {
                found.push(file);
            }
        }
    }
    found.sort();
    found
}

fn render(meta: &PluginMeta, prefix: &str, snippet: &Snippet) -> String {
    let own = &snippet.parts[0].path;
    let category = own.split('/').nth(2).unwrap_or_default();
    let stem = &snippet.stem;
    let mut head = vec![
        format!("Fitur : {prefix}{} (alias: {})", meta.name, meta.aliases.join(", ")),
        format!("Fungsi: {}", meta.description),
        format!("Pakai : {}", format!("{prefix}{} {}", meta.name, meta.usage).trim_end()),
        "Base  : CelRust (Rust), bukan untuk bot Node.js".to_owned(),
        String::new(),
        "Cara pasang:".to_owned(),
        "- Simpan tiap bagian ke file yang tertulis di penandanya.".to_owned(),
    ];
    if snippet.parts.iter().any(|p| p.piece) {
        head.push("- Bagian \"tambahkan ke\" disisipkan ke file yang sudah ada: context.rs di trait BotActions, actions.rs di impl-nya.".to_owned());
    }
    head.push(format!("- Tambahkan \"pub mod {stem};\" di plugins/src/{category}/mod.rs."));
    head.push(format!("- Tambahkan \"{}\" di plugins/src/lib.rs.", snippet.register));
    let mut modules: Vec<&str> = snippet
        .parts
        .iter()
        .filter(|p| !p.piece)
        .filter_map(|p| p.path.strip_prefix(ENGINE)?.trim_start_matches('/').split(['/', '.']).next())
        .collect();
    modules.dedup();
    for module in modules {
        head.push(format!("- Tambahkan \"pub mod {module};\" di crates/cel-wa/src/lib.rs kalau belum ada."));
    }
    if !snippet.needs.is_empty() {
        head.push(String::new());
        head.push("Butuh juga dari base:".to_owned());
        head.extend(snippet.needs.iter().map(|n| format!("- {n}")));
    }

    let mut out = head.iter().map(|l| format!("// {l}").trim_end().to_owned()).collect::<Vec<_>>().join("\n");
    for part in &snippet.parts {
        let label = if part.piece { "tambahkan ke" } else { "file" };
        out.push_str(&format!("\n\n// ===== {label}: {} =====\n\n{}", part.path, part.code.trim_end()));
    }
    out.push('\n');
    out
}

/// The receiver sees the name, so the file gets a folder of its own instead of a made-up name.
fn send(ctx: &PluginContext, filename: &str, content: &str, caption: &str) -> BotResult<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cel_snippet_{}_{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let path = dir.join(filename);
    let sent = fs::write(&path, content)
        .map_err(BotError::from)
        .and_then(|()| ctx.actions.send_local_file(&path.to_string_lossy(), Some(caption)));
    let _ = fs::remove_dir_all(&dir);
    sent
}

#[cel_plugin(
    name = "tosnippet",
    aliases = ["tosnippet", "snippet", "getfitur"],
    category = "owner",
    usage = "<fitur> [-kotak]",
    description = "Jadikan kode sebuah fitur satu file yang bisa dibagikan",
    owner_only = true
)]
fn handle_tosnippet(ctx: &PluginContext) -> BotResult<()> {
    let boxed = ctx.args.iter().any(|a| a.eq_ignore_ascii_case("-kotak"));
    let wanted = ctx.args.iter().find(|a| !a.eq_ignore_ascii_case("-kotak")).map(|a| a.to_ascii_lowercase());
    let Some(wanted) = wanted else {
        let names: Vec<&str> = ctx.plugins.iter().map(|m| m.name).collect();
        let cmd = &ctx.command;
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{cmd} <fitur> [-kotak]"),
            &[&format!("{cmd} ssweb"), &format!("{cmd} ping -kotak")],
            &[
                &format!("Fitur: {}", names.join(", ")),
                "_-kotak_ mengirim kode command-nya sebagai kotak kode. Masih percobaan, belum tentu muncul di semua HP.",
                "Kodenya Rust untuk base CelRust, bukan untuk bot Node.js.",
            ],
            "Bagikan Kode Fitur",
        ));
    };
    let bare = wanted.strip_prefix(ctx.prefix.as_str()).filter(|w| !w.is_empty()).unwrap_or(&wanted);
    let Some(meta) = ctx.plugins.iter().find(|m| m.aliases.contains(&bare)) else {
        return ctx.reply(messages::warn(&format!("Fitur _{bare}_ tidak ada. Ketik _{}{}_ untuk daftarnya.", ctx.prefix, ctx.command)));
    };
    let Some(root) = find_repo_root() else {
        return ctx.reply(messages::error("Folder repo bot tidak ketemu, jadi kodenya tidak bisa dibaca."));
    };

    let _ = ctx.react("⏳");
    let snippet = collect(&root, meta.name)?;
    if boxed {
        ctx.actions.send_code(&format!("Kode {}{}", ctx.prefix, meta.name), "rust", &snippet.parts[0].code)?;
    } else {
        let content = render(meta, &ctx.prefix, &snippet);
        let caption = format!(
            "♯ *SNIPPET {}{}*\n> {}\n> {} bagian, {} baris",
            ctx.prefix,
            meta.name,
            meta.description,
            snippet.parts.len(),
            content.lines().count()
        );
        send(ctx, &format!("{}.rs", snippet.stem), &content, &caption)?;
    }
    let _ = ctx.react("✅");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Recorder, context};
    use super::*;
    use cel_plugin_api::all_plugins;
    use std::sync::Arc;

    fn paths(name: &str) -> Vec<String> {
        collect(&find_repo_root().unwrap(), name).unwrap().parts.into_iter().map(|p| p.path).collect()
    }

    #[test]
    fn every_command_can_be_shared() {
        let root = find_repo_root().unwrap();
        crate::link_all();
        for entry in all_plugins() {
            let snippet = collect(&root, entry.meta.name).unwrap();
            let text = render(&entry.meta, ".", &snippet);
            assert!(text.contains(&format!("name = \"{}\"", entry.meta.name)), "{}", entry.meta.name);
            assert!(snippet.register.starts_with("std::hint::black_box("), "{}", entry.meta.name);
            assert!(!snippet.parts.iter().any(|p| p.code.contains("\nmod tests {")), "{}", entry.meta.name);
            assert!(snippet.parts.iter().all(|p| !p.code.trim().is_empty()), "{}", entry.meta.name);
        }
    }

    #[test]
    fn a_snippet_follows_the_command_into_the_engine() {
        assert_eq!(
            paths("ssweb"),
            [
                "plugins/src/tools/ssweb.rs", API, ACTIONS, "crates/cel-wa/src/ssweb/mod.rs",
                "crates/cel-wa/src/ssweb/chrome.rs", "crates/cel-wa/src/ssweb/guard.rs",
            ]
        );
        assert_eq!(paths("gemini"), ["plugins/src/tools/gemini.rs", API, ACTIONS, "crates/cel-wa/src/gemini.rs"]);
        assert_eq!(paths("ping"), ["plugins/src/tools/ping.rs", API, ACTIONS]);
        assert_eq!(paths("menu"), ["plugins/src/tools/menu.rs"]);
        assert!(paths("scraper").iter().any(|p| p.ends_with("footer.js")));

        let gemini = collect(&find_repo_root().unwrap(), "gemini").unwrap();
        assert!(gemini.parts[2].code.contains("fn gemini_key("));
        assert_eq!(gemini.needs, ["crates/cel-wa/src/downloader/http.rs", "crates/cel-wa/src/media_ops.rs"]);
        // `use crate::img_tools::missing_bin_err` names a function, not a file.
        let ssweb = collect(&find_repo_root().unwrap(), "ssweb").unwrap();
        assert!(ssweb.needs.contains(&"crates/cel-wa/src/img_tools.rs".to_owned()));
    }

    #[test]
    fn sends_a_file_or_says_what_is_wrong() {
        crate::link_all();
        let actions = Arc::new(Recorder::default());
        let mut ctx = context(&actions, Default::default());
        ctx.plugins = all_plugins().iter().map(|e| e.meta).collect();
        ctx.args = vec!["!SSWEB".to_owned()];
        handle_tosnippet(&ctx).unwrap();
        let file = String::from_utf8(actions.files.lock().unwrap()[0].clone()).unwrap();
        println!("{file}");
        assert!(file.starts_with("// Fitur : !ssweb") && file.contains("fn capture_web("));

        ctx.args = vec!["../../.env".to_owned()];
        handle_tosnippet(&ctx).unwrap();
        ctx.args = Vec::new();
        handle_tosnippet(&ctx).unwrap();
        let replies = actions.replies.lock().unwrap();
        assert!(replies[0].contains("tidak ada") && replies[1].contains("gemini"));
        assert_eq!(actions.files.lock().unwrap().len(), 1);
    }
}
