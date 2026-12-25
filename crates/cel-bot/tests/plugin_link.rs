//! Guard: memastikan seluruh plugin benar-benar ter-link dan tidak ada alias bentrok.

use std::collections::HashMap;

#[test]
fn all_plugins_link_without_alias_collisions() {
    cel_plugins::link_all();
    let plugins = cel_plugin_api::all_plugins();
    assert!(
        plugins.len() >= 28,
        "jumlah plugin ter-link kurang ({}), cek link_all() di plugins/src/lib.rs",
        plugins.len()
    );

    let mut seen: HashMap<String, &'static str> = HashMap::new();
    for entry in &plugins {
        assert!(!entry.meta.name.is_empty(), "ada plugin dengan name kosong");
        assert!(
            !entry.meta.aliases.is_empty(),
            "plugin '{}' tidak punya alias",
            entry.meta.name
        );
        for &alias in entry.meta.aliases {
            let key = alias.to_ascii_lowercase();
            if let Some(prev) = seen.insert(key.clone(), entry.meta.name) {
                panic!(
                    "alias '{key}' bentrok antara '{}' dan '{}'",
                    prev, entry.meta.name
                );
            }
        }
    }
}

#[test]
fn cli_plugins_subcommand_reports_all_linked() {
    let exe = env!("CARGO_BIN_EXE_cel-bot");
    let out = std::process::Command::new(exe)
        .arg("plugins")
        .output()
        .expect("cel-bot plugins harus bisa dijalankan");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("{\"plugins\":28}"),
        "output tidak sesuai: {stdout}"
    );
}
