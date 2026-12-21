# CelRust

Base self-bot WhatsApp ringan, cepat, dan **zero-API** berbasis **Rust** dengan pemisahan definisi domain (`BotError`, `BotMode`, `DenyReason`, `SkipReason`, `ShutdownReason`), registrasi plugin compile-time via `#[cel_plugin(...)]` (`linkme`), isolasi `catch_unwind` per handler, `jemalloc` memory decay (Linux), dan sesi SQLite lokal via `whatsapp-rust` 0.8 (patched `vendor/`).

## Struktur Direktori

```
├── crates/
│   ├── cel-bot/            # Entrypoint binary, CLI subcommands, test linking, & jemalloc (Linux)
│   ├── cel-types/          # Definisi terpisah: BotError, BotMode, DenyReason, SecurityThreat, SkipReason, ShutdownReason, PluginMeta
│   ├── cel-core/           # Config (.env), i18n tertanam (locales/id.json & en.json), logger, redaksi log, JID/LID, & VmRSS
│   ├── cel-store/          # State runtime atomik (data/state.json) & tracker cooldown
│   ├── cel-plugin-macros/  # Proc-macro #[cel_plugin(...)] untuk registrasi linkme otomatis
│   ├── cel-plugin-api/     # Context, trait BotActions, PLUGIN_REGISTRY, & catch_unwind sandbox
│   ├── cel-router/         # Parser (prefix/no_prefix), typo suggestion, gate otorisasi, & anti-bug scanner lokal
│   └── cel-wa/             # Runtime WhatsApp: SqliteStore, roster cache, retry/decrypt quarantine, ban/throttle/dedup, session cleanup
├── plugins/                # Plugin terpisah per kategori (general/, owner/)
├── vendor/                 # Fork/patch wacore, waproto, whatsapp-rust, wa-sqlite-storage
├── .github/workflows/      # CI test/check & build release statis Linux x86_64
└── launcher.js             # Bootstrap opsional tanpa dependency untuk panel Pterodactyl/VPS
```

## Fitur Core Engine (Zero External API)

* **Isolasi Per-Pesan & Graceful Shutdown**: handler dieksekusi di `tokio::spawn` + `spawn_blocking`, serta menangani `SIGINT` dan `SIGTERM` (Linux/Docker/Pterodactyl).
* **Pelindung Akun & Kecepatan**: `RosterCache` grup (TTL `90 detik`, auto-invalidate `Event::GroupUpdate`), `RetryPolicy` & `DecryptPolicy`, `BanState` (`402` temporary ban / `463` reach-out timelock), `SendThrottle` non-blocking saat idle, `InboundDedup` (`30 detik`), auto-repair kiriman grup (`code=400`), dan sinkronisasi timer pesan sementara (`ephemeral_expiration`).
* **Anti-Bug & Redaksi Log Lokal**: memindai pesan non-owner (batas `60k` karakter, control/CR flood, hidden Unicode/SPR, combining flood) dan menyensor token/nomor panjang di log.
* **Maintenance SQLite Otomatis**: cleanup berkala tiap 10 menit (ditunda 10 menit saat startup) untuk `msg_secrets`, `sent_messages`, `pending_inbound_messages`, `prekeys` yatim/rusak, `identities` rusak, sesi yatim, serta `WAL checkpoint` & `shrink_memory`.

## Menjalankan Lokal & CLI

```bash
cp .env.example .env
# isi OWNER_NUMBERS, LOGIN_METHOD, PAIRING_NUMBER di .env
cargo test --workspace
cargo run --bin cel-bot
```

Subcommand CLI yang tersedia:

```bash
cel-bot plugins                       # Daftar plugin ter-link + jumlah total tanpa login WA
cel-bot pair-code 6281234567890       # Paksa pairing code (opsional tambah custom code di argumen ke-3)
cel-bot pair-qr                       # Paksa mode QR code
```

Opsi utama `.env`: `BOT_NAME`, `OWNER_NUMBERS`, `PREFIXES`, `BOT_MODE` (`self`|`public`|`group`|`private`), `BOT_LANG` (`id`|`en`), `COOLDOWN_SECS`, `NO_PREFIX`, `TYPO_SUGGEST`, `ANTICALL`, `AUTOREAD`, `LOGIN_METHOD`, `PAIRING_NUMBER`, `PAIRING_CODE`.

## Command Bawaan

### General
* `.ping` / `.p` / `.status` — Cek latensi respon lokal dan ping ke server WhatsApp
* `.info` / `.i` / `.botinfo` `[command]` — Statistik memori, CPU, uptime, runtime bot, & detail command
* `.menu` / `.help` — Daftar perintah per kategori
* `.del` / `.delete` — Hapus pesan yang di-reply (pesan sendiri atau pesan grup jika pemanggil & bot admin)
* `.rvo` / `.readviewonce` / `.once` — Ekstrak media view-once (1x lihat) yang di-reply

### Owner
* `.mode` / `.m` `<self|public|group|private>` — Ubah mode akses bot
* `.defender` / `.def` / `.defense` / `.skip` — Atur pertahanan anti-bug/virtex/flood (`block`, `delete`, `kick`, `notif`, `maxchars`, whitelist status)
* `.spyrvo` / `.autorvo` `<on|off|global on|global off|list>` — Tangkap pesan view-once diam-diam ke PC Owner
* `.clearsession` / `.cs` / `.prunedb` — Bersihkan sesi & prekey SQLite usang secara manual
* `.exec` / `.sh` / `.$` `<command>` — Jalankan perintah shell lokal (timeout `30 detik`)
* `.restart` / `.reboot` — Restart bersih (exit code `0`)

## Menambah Plugin Baru

1. Buat file di `plugins/src/<kategori>/<nama>.rs` dengan `#[cel_plugin(...)]` dan ekspor di `mod.rs` kategorinya.
2. Daftarkan `std::hint::black_box(&<kategori>::<nama>::PLUGIN_<NAMA>);` di [`plugins/src/lib.rs`](plugins/src/lib.rs) agar tidak ter-strip linker.
3. Jalankan `cargo test --workspace` untuk memastikan tidak ada alias bentrok (`crates/cel-bot/tests/plugin_link.rs`).
