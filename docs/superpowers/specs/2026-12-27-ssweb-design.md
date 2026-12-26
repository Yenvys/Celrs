# ssweb: foto situs lewat DevTools

**Tujuan:** `.ssweb <link> [opsi]` memotret situs memakai Chrome DevTools Protocol. Khusus owner.

**Tidak termasuk:** situs yang butuh login, klik otomatis, menjalankan JavaScript sendiri, menutup popup cookie.

## Perintah

| Opsi | Hasil |
|---|---|
| (kosong) / `-pc` | Foto layar laptop |
| `-hp`, `-tablet` | Tampilan HP atau tablet |
| `-full` | Seluruh halaman, dikirim sebagai file kalau terlalu panjang |
| `-gelap` | Paksa mode gelap |
| `-pdf` | PDF |
| `-video` | Halaman digulir ke bawah |
| `-el <selector>` | Satu elemen. Selector dibaca sampai opsi berikutnya |
| `-info` | Status, waktu muat, ukuran, IP server, sertifikat, error halaman |

Semua opsi diawali `-` dan bisa digabung. `-pdf`, `-video` dan `-el` tidak bisa dipakai bersamaan.

## Cara dibuat

Pilihan: (1) Chromium dinyalakan per perintah, (2) Chromium menyala terus, (3) layanan screenshot luar.
Dipilih 1: tidak memakan RAM saat menganggur, dan link tidak dikirim ke pihak lain.

- `crates/cel-wa/src/ssweb/guard.rs`: proxy SOCKS5 di 127.0.0.1. Semua koneksi Chromium lewat sini. Proxy yang mencari alamat domain dan hanya menyambung ke IP publik, jadi redirect, iframe, websocket dan DNS yang berubah-ubah ikut terjaga.
- `crates/cel-wa/src/ssweb/chrome.rs`: menyalakan dan mematikan Chromium, serta mengirim perintah DevTools lewat websocket.
- `crates/cel-wa/src/ssweb/mod.rs`: membaca opsi, memotret, mengirim hasil.
- `plugins/src/owner/ssweb.rs`: command `ssweb`, `owner_only`.

## Aturan

- Hanya `http://` dan `https://`.
- Satu pemotretan dalam satu waktu, total paling lama 90 detik.
- Foto panjang: layar dipanjangkan setinggi halaman. Kalau halaman ikut melar (bagian setinggi layar), baru dipotret di luar layar. Urutannya tidak boleh dibalik, karena di sebagian halaman Wikipedia Chromium tidak pernah selesai memotret di luar layar.
- Tema, animasi dan ukuran layar selalu diatur, supaya hasilnya tidak ikut setelan mesin.
- Profil Chromium selalu baru dan kosong, lalu dihapus.
- Di Linux sebagai root: Chromium dijalankan sebagai `nobody`, tanpa variabel lingkungan bot, dengan sandbox tetap menyala.

## Tes

Tes biasa: opsi, link, IP publik, proxy menolak alamat lokal dan meneruskan yang boleh.
Tes `#[ignore]` memakai Chromium sungguhan (`CHROMIUM_PATH`) ke halaman lokal: foto, full, el, pdf, video, gelap, dialog, alamat terlarang.
