# CelRust

Base self-bot WhatsApp ringan dan cepat berbasis **Rust** dengan pemisahan definisi domain (`BotError`, `BotMode`, `DenyReason`, `SkipReason`, `ShutdownReason`), registrasi plugin compile-time via `#[cel_plugin(...)]` (`linkme`), isolasi `catch_unwind` per handler, `jemalloc` memory decay (Linux), dan sesi SQLite lokal via `whatsapp-rust` 0.8 (patched `vendor/`).

## Struktur Direktori

```
├── crates/
│   ├── cel-bot/            # Entrypoint binary, CLI subcommands, test linking, & jemalloc (Linux)
│   ├── cel-types/          # Definisi terpisah: BotError, BotMode, DenyReason, SecurityThreat, SkipReason, ShutdownReason, PluginMeta
│   ├── cel-core/           # Config (.env), logger, redaksi log, JID/LID, & VmRSS
│   ├── cel-store/          # State runtime atomik (data/state.json)
│   ├── cel-plugin-macros/  # Proc-macro #[cel_plugin(...)] untuk registrasi linkme otomatis
│   ├── cel-plugin-api/     # Context, trait BotActions, PLUGIN_REGISTRY, & catch_unwind sandbox
│   ├── cel-router/         # Parser (prefix/no_prefix), typo suggestion, gate otorisasi, & anti-bug scanner lokal
│   └── cel-wa/             # Runtime WhatsApp: SqliteStore, roster cache, retry/decrypt quarantine, ban/throttle/dedup, session cleanup
├── plugins/                # Plugin terpisah per kategori (downloader/, owner/, sticker/, tools/)
├── deploy/                 # File service systemd untuk VPS
├── vendor/                 # whatsapp-rust 0.8.0 yang diubah, bedanya dicatat di upstream-0.8.0.patch
├── .github/workflows/      # CI test/check
└── .env.example            # Contoh semua setelan .env
```

## Fitur Core Engine

Engine inti jalan lokal. Beberapa command mengirim data ke server luar, lihat [Server Luar](#server-luar).

* **Isolasi Per-Pesan & Graceful Shutdown**: handler dieksekusi di `tokio::spawn` + `spawn_blocking`, serta menangani `SIGINT` dan `SIGTERM` (Linux/Docker).
* **Pelindung Akun & Kecepatan**: `RosterCache` grup (TTL `1 jam`, auto-invalidate `Event::GroupUpdate`), `RetryPolicy` & `DecryptPolicy`, `BanState` (`402` temporary ban / `463` reach-out timelock), `SendThrottle` non-blocking saat idle, `InboundDedup` (`30 detik`), auto-repair kiriman grup (`code=400`), dan sinkronisasi timer pesan sementara (`ephemeral_expiration`).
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

Opsi utama `.env`: `BOT_NAME`, `OWNER_NUMBERS`, `PREFIXES`, `BOT_MODE` (`self`|`public`|`group`|`private`), `NO_PREFIX`, `TYPO_SUGGEST`, `ANTICALL`, `AUTOREAD`, `LOGIN_METHOD`, `PAIRING_NUMBER`, `PAIRING_CODE`. Daftar lengkap ada di [`.env.example`](.env.example). Satu baris `.env` yang salah format membuat bot menolak jalan, dan pesannya menyebut letak baris itu.

## Jalan di VPS

File service menganggap repo ada di `/root/celrs`. Sesuaikan isinya kalau beda.

```bash
cargo build --release
cp deploy/cel-bot.service /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now cel-bot
```

`.ssweb` butuh Chromium versi tanpa layar (sekitar 225 MB setelah dipasang):

```bash
apt install -y chromium-headless-shell chromium-sandbox fonts-noto-color-emoji
```

## Memperbarui Library WhatsApp

`vendor/` berasal dari versi 0.8.0 di crates.io. Semua perubahan CelRust ada di [`vendor/upstream-0.8.0.patch`](vendor/upstream-0.8.0.patch). Untuk naik versi, salin versi baru ke `vendor/`, lalu pasang lagi perubahan itu dengan `git apply --directory=vendor --reject vendor/upstream-0.8.0.patch`.

Kalau isi `vendor/` diubah, buat ulang patch-nya.

## Command Bawaan

`cel-bot plugins` menampilkan semua command beserta aliasnya.

* **Tools**: `.menu` / `.h`, `.ping`, `.info`, `.convert`, `.hd`, `.ocr`, `.rvo`, `.tagall`
  * `.gemini` / `.ai` `<pertanyaan>` (bisa kirim/reply teks, foto, PDF, video, atau voice note): ngobrol dengan Gemini tanpa key. Obrolan dan file terakhir tiap orang di tiap chat diingat sampai 1 jam setelah pesan terakhir. `-i <instruksi> | [pertanyaan]` memasang instruksi, `reset` memulai dari awal
  * `.claude` / `.cl` `<pertanyaan>` (bisa kirim/reply teks, foto, atau file): ngobrol dengan Claude lewat akun claude.ai sendiri, khusus owner. Balas jawabannya untuk lanjut tanpa command, dan file buatan Claude ikut dikirim. Pertanyaan bisa diawali model dan effort, misalnya `.claude sonnet high <pertanyaan>`
    * Pasang dulu: `setcookie <cookie sessionKey dari claude.ai>` di chat ke nomor sendiri (pesannya langsung dihapus), lalu `new`
    * Obrolan: `new [-use]`, `reset`, `list`, `use <link>`, `rename <nama>`, `pin`, `unpin`, `del <link>`
    * Setelan: `models`, `setmodel`, `seteffort`, `setthinking <on|off>`, `setorg`
  * `.lens` / `.glens` `[link foto] [pertanyaan]` (kirim/reply foto): cari 5 situs teratas yang memuat foto itu lewat Yandex, baca teks di foto lewat Google Lens, plus link Google Lens yang sudah berisi pertanyaannya. Foto ditaruh di tmpfile.link selama 7 hari
  * `.ssweb` `<link> [opsi]`: foto situs, khusus owner. Opsi bisa digabung: `-hp`, `-tablet`, `-full` (seluruh halaman), `-gelap`, `-info`, dan salah satu dari `-pdf`, `-video`, `-el <selector>`. Situs dibuka dengan profil kosong, dan alamat lokal ditolak
* **Downloader**: `.dl`, `.play`, `.spotify`
* **Sticker**: `.s`, `.sm`, `.sa`, `.qc`, `.crop`

### Owner
* `.mode` / `.m` `<self|public|group|private>`: ubah mode akses bot
* `.prefix` / `.setprefix`: ubah prefix command
* `.defender` / `.def` / `.skip` / `.wl`: atur pertahanan anti-bug/virtex/flood dan whitelist
* `.spyrvo` / `.autorvo` `<on|off|target>`: tangkap pesan view-once di semua chat dan kirim ke target
* `.rfr`: pantau link referral Claude di Threads dan X. Dikirim ke chat owner kalau target belum diatur. Login dipasang dengan `.rfr x set <auth_token> <ct0>` dan `.rfr t set <sessionid>`, cuma di chat ke nomor sendiri. Pesannya langsung dihapus, login-nya disimpan di `data/state.json` dan dipakai menggantikan yang di `.env`
* `.clearsession` / `.cs` / `.prunedb`: bersihkan sesi & prekey SQLite usang
* `.exec` / `.sh` / `$` `<command>`: jalankan shell (timeout `120 detik`, bisa dinaikkan sampai `600 detik`)
* `.eval` / `>`: jalankan kode
* `.fm` / `.ls` / `.cat` / ...: file manager, terkunci di `data/Doc`
* `.git`: jalankan git di repo bot
* `.vps` / `~`: status dan kelola server. `~ backup` berisi kredensial, jadi hanya jalan di chat dengan nomor sendiri
* `.restart` / `.reboot`: tarik update, build, lalu keluar dengan kode `0`. Harus ada systemd yang menyalakannya lagi, lihat [Jalan di VPS](#jalan-di-vps)

`$`, `>` dan `~` tanpa prefix hanya jalan di chat dengan nomor sendiri dan tidak untuk pesan terusan. Di chat lain pakai prefix, misalnya `.$`, `.>` atau `.~`.

### Server Luar

Jangan pakai command ini untuk file rahasia:

* `.convert` ke PDF: demo.gotenberg.dev. Format dokumen lain: convertio.co
* `.convert tourl`: catbox.moe, tmpfiles.org atau qu.ax (link publik)
* `.hd`: iloveimg.com, dengan cadangan lokal kalau gagal
* `.gemini`: gemini.google.com, termasuk pesan dan file yang di-reply
* `.claude`: claude.ai, termasuk pesan dan file yang di-reply. Cookie login-nya disimpan di `data/state.json`, jadi jangan bagikan file itu
* `.lens`: tmpfile.link (link publik), lalu dibuka oleh Yandex dan Google Lens

## Menambah Plugin Baru

1. Buat file di `plugins/src/<kategori>/<nama>.rs` dengan `#[cel_plugin(...)]` dan ekspor di `mod.rs` kategorinya.
2. Daftarkan `std::hint::black_box(&<kategori>::<nama>::PLUGIN_<NAMA>);` di [`plugins/src/lib.rs`](plugins/src/lib.rs) agar tidak ter-strip linker.
3. Jalankan `cargo test --workspace` untuk memastikan tidak ada alias bentrok (`crates/cel-bot/tests/plugin_link.rs`).
