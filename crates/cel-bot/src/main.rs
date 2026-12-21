use cel_core::{BotConfig, LoginMethod, init_logging, normalize_digits};
use cel_store::RuntimeState;
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[cfg(target_os = "linux")]
union ConfChar {
    b: &'static u8,
    c: &'static std::ffi::c_char,
}

#[cfg(target_os = "linux")]
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static malloc_conf: Option<&'static std::ffi::c_char> = Some(unsafe {
    ConfChar {
        b: &b"dirty_decay_ms:5000,muzzy_decay_ms:5000\0"[0],
    }
    .c
});

#[cfg(target_os = "linux")]
fn configure_allocator() {
    if let Err(err) = unsafe { tikv_jemalloc_ctl::raw::write(b"background_thread\0", true) } {
        tracing::warn!("gagal mengaktifkan background_thread jemalloc: {err}");
    }
}

#[cfg(not(target_os = "linux"))]
fn configure_allocator() {}

fn print_plugins() {
    let plugins = cel_plugin_api::all_plugins();
    for entry in &plugins {
        println!(
            "{} [{}] aliases={}",
            entry.meta.name,
            entry.meta.category.label(),
            entry.meta.aliases.join(",")
        );
    }
    println!("{{\"plugins\":{}}}", plugins.len());
}

#[tokio::main]
async fn main() -> ExitCode {
    cel_plugins::link_all();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("plugins") {
        print_plugins();
        return ExitCode::SUCCESS;
    }

    init_logging();
    configure_allocator();

    let mut cfg = match BotConfig::load() {
        Ok(c) => c,
        Err(err) => {
            tracing::error!("Konfigurasi gagal dimuat: {err}");
            return ExitCode::from(1);
        }
    };

    match args.first().map(String::as_str) {
        Some("pair-code") => {
            let num = args.get(1).map(|s| normalize_digits(s)).unwrap_or_default();
            if num.is_empty() {
                tracing::error!("Pemakaian: cel-bot pair-code <nomor> [custom_code]");
                return ExitCode::from(1);
            }
            let custom = args
                .get(2)
                .map(|s| s.trim().to_ascii_uppercase())
                .filter(|s| !s.is_empty());
            cfg.login = LoginMethod::Pairing {
                phone_number: num,
                custom_code: custom,
            };
        }
        Some("pair-qr") => {
            cfg.login = LoginMethod::Qr;
        }
        _ => {}
    }

    let cfg = Arc::new(cfg);
    let state = match RuntimeState::load_or_init(&cfg.state_path, cfg.default_mode) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            tracing::error!("Gagal memuat runtime state: {err}");
            return ExitCode::from(1);
        }
    };

    tracing::info!(
        bot = %cfg.bot_name,
        mode = %state.mode(),
        plugins = cel_plugin_api::all_plugins().len(),
        "Memulai CelRust..."
    );

    let reason = cel_wa::run_bot(cfg, state).await;
    tracing::info!("Bot berhenti: {reason}");
    ExitCode::from(reason.exit_code() as u8)
}
