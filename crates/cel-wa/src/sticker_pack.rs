//! Album child cache and native WhatsApp `StickerPackMessage` builder.
//!
//! Replying to a single media message (even inside an album) stays a single sticker.
//! Replying directly to an `album_message` header converts all cached album children
//! into one native WhatsApp `StickerPackMessage`.

use crate::ban::BanState;
use crate::downloader::media::{TempFile, ffmpeg_bin, send_checked};
use crate::media_ops::{IncomingMedia, SourceKind, ext_from_mime};
use crate::sticker::{encode_sticker_webp, inject_webp_exif, parse_watermark_split};
use crate::throttle::SendThrottle;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use cel_plugin_api::{BotError, BotResult};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

const MAX_ALBUMS: usize = 128;
const MAX_PACK_STICKERS: usize = 60;

struct CachedAlbum {
    items: Vec<wa::Message>,
    updated_at: Instant,
}

#[derive(Default)]
struct AlbumCache {
    entries: HashMap<String, CachedAlbum>,
    order: VecDeque<String>,
}

static ALBUM_CACHE: LazyLock<Mutex<AlbumCache>> =
    LazyLock::new(|| Mutex::new(AlbumCache::default()));

fn album_key(chat_jid: &str, parent_id: &str) -> String {
    format!("{chat_jid}:{parent_id}")
}

fn has_supported_album_media(msg: &wa::Message) -> bool {
    let base = msg.get_base_message();
    base.image_message.is_set() || base.video_message.is_set()
}

fn media_sha256(msg: &wa::Message) -> Option<&[u8]> {
    let base = msg.get_base_message();
    base.image_message
        .as_option()
        .and_then(|m| m.file_sha256.as_deref())
        .or_else(|| {
            base.video_message
                .as_option()
                .and_then(|m| m.file_sha256.as_deref())
        })
        .filter(|s| !s.is_empty())
}

pub fn record_album_child(chat_jid: &str, parent_id: &str, media_msg: &wa::Message) {
    if chat_jid.is_empty() || parent_id.is_empty() || !has_supported_album_media(media_msg) {
        return;
    }
    let key = album_key(chat_jid, parent_id);
    let mut cache = ALBUM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !cache.entries.contains_key(&key) {
        while cache.entries.len() >= MAX_ALBUMS {
            if let Some(oldest) = cache.order.pop_front() {
                cache.entries.remove(&oldest);
            } else {
                break;
            }
        }
        cache.order.push_back(key.clone());
    }
    let entry = cache.entries.entry(key).or_insert_with(|| CachedAlbum {
        items: Vec::new(),
        updated_at: Instant::now(),
    });
    entry.updated_at = Instant::now();
    let incoming_sha = media_sha256(media_msg);
    if let Some(sha) = incoming_sha
        && entry.items.iter().any(|m| media_sha256(m) == Some(sha))
    {
        return;
    }
    if entry.items.len() < MAX_PACK_STICKERS {
        entry.items.push(media_msg.get_base_message().clone());
    }
}

pub fn prune_expired_albums(max_age: Duration) -> usize {
    let now = Instant::now();
    let mut cache = ALBUM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let AlbumCache { entries, order } = &mut *cache;
    let before = entries.len();
    entries.retain(|_, entry| now.saturating_duration_since(entry.updated_at) < max_age);
    order.retain(|k| entries.contains_key(k));
    before.saturating_sub(entries.len())
}

pub fn record_incoming_album_child(chat_jid: &str, msg: &wa::Message) {
    let Some(assoc) = msg
        .message_context_info
        .as_option()
        .and_then(|ci| ci.message_association.as_option())
    else {
        return;
    };
    if assoc.association_type != Some(wa::message_association::AssociationType::MEDIA_ALBUM) {
        return;
    }
    let Some(parent_id) = assoc
        .parent_message_key
        .as_option()
        .and_then(|k| k.id.as_deref())
    else {
        return;
    };
    record_album_child(chat_jid, parent_id, msg);
}

pub(crate) fn lookup_album_children(chat_jid: &str, parent_id: &str) -> Option<Vec<wa::Message>> {
    let key = album_key(chat_jid, parent_id);
    let cache = ALBUM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entries
        .get(&key)
        .filter(|v| !v.items.is_empty())
        .map(|v| v.items.clone())
}

pub(crate) fn quoted_album_parent_id(msg_ctx: &MessageContext) -> Option<String> {
    let ci = msg_ctx.message.context_info()?;
    let quoted = ci.quoted_message.as_option()?;
    if quoted.get_base_message().album_message.is_unset() {
        return None;
    }
    ci.stanza_id.clone().filter(|id| !id.is_empty())
}

pub(crate) async fn download_album_media(
    msg_ctx: &MessageContext,
    msg: &wa::Message,
    index: usize,
) -> BotResult<IncomingMedia> {
    let base = msg.get_base_message();
    if let Some(img) = base.image_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(img, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unduh foto album #{} gagal: {e}", index + 1)))?;
        let mime = img.mimetype.clone().unwrap_or_else(|| "image/jpeg".to_owned());
        let ext = ext_from_mime(&mime, "jpg");
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Image,
            mime,
            filename: format!("album_{index}.{ext}"),
            is_animated: false,
        });
    }
    if let Some(vid) = base.video_message.as_option() {
        let bytes = msg_ctx
            .client
            .download(vid, DownloadLimits::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("unduh video album #{} gagal: {e}", index + 1)))?;
        let mime = vid.mimetype.clone().unwrap_or_else(|| "video/mp4".to_owned());
        let ext = ext_from_mime(&mime, "mp4");
        return Ok(IncomingMedia {
            bytes,
            kind: SourceKind::Video,
            mime,
            filename: format!("album_{index}.{ext}"),
            is_animated: true,
        });
    }
    Err(BotError::PluginExec("item album bukan foto atau video".to_owned()))
}

fn encode_pack_thumb(first_sticker_webp: &[u8], as_webp: bool) -> BotResult<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg_bin() else {
        return Err(BotError::PluginExec(
            "ffmpeg tidak ditemukan untuk thumbnail sticker pack".to_owned(),
        ));
    };
    let in_tmp = TempFile::new("pack_thumb_in", "webp");
    let ext = if as_webp { "webp" } else { "jpg" };
    let out_tmp = TempFile::new("pack_thumb_out", ext);
    std::fs::write(&in_tmp.0, first_sticker_webp)?;

    let vf = if as_webp {
        "scale=252:252:force_original_aspect_ratio=decrease,pad=252:252:(ow-iw)/2:(oh-ih)/2:color=0x00000000"
    } else {
        "scale=252:252:force_original_aspect_ratio=decrease,pad=252:252:(ow-iw)/2:(oh-ih)/2:color=white"
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&in_tmp.0)
        .args(["-frames:v", "1", "-vf", vf]);
    if as_webp {
        cmd.args(["-c:v", "libwebp", "-q:v", "85"]);
    } else {
        cmd.args(["-q:v", "4"]);
    }
    let out = cmd
        .arg(&out_tmp.0)
        .output()
        .map_err(|e| BotError::PluginExec(format!("ffmpeg thumbnail pack gagal: {e}")))?;
    if !out.status.success() {
        return Err(BotError::PluginExec(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    Ok(std::fs::read(&out_tmp.0)?)
}

/// Delegates ZIP packaging to `wacore::sticker_pack::create_sticker_pack_zip`.
fn build_pack_zip(
    pack_id: &str,
    rendered: &[(Vec<u8>, bool)],
    pack_name: &str,
    cover_webp: &[u8],
) -> BotResult<whatsapp_rust::wacore::sticker_pack::StickerPackZipResult> {
    let inputs: Vec<whatsapp_rust::wacore::sticker_pack::StickerInput<'_>> = rendered
        .iter()
        .enumerate()
        .map(|(idx, (buf, _))| {
            whatsapp_rust::wacore::sticker_pack::StickerInput::new(buf.as_slice())
                .with_emojis(vec!["✨".to_owned()])
                .with_accessibility_label(format!("{pack_name} sticker {}", idx + 1))
        })
        .collect();
    whatsapp_rust::wacore::sticker_pack::create_sticker_pack_zip(pack_id, &inputs, cover_webp)
        .map_err(|e| BotError::PluginExec(format!("gagal membungkus ZIP sticker pack: {e}")))
}

pub async fn try_make_sticker_pack_from_quoted_album(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    opts: &str,
    default_pack: &str,
) -> Option<BotResult<()>> {
    let parent_id = quoted_album_parent_id(msg_ctx)?;
    let chat_str = msg_ctx.info.source.chat.to_string();
    let Some(children) = lookup_album_children(&chat_str, &parent_id) else {
        return Some(Err(BotError::PluginExec(
            "isi album tidak ada di cache bot (kirim ulang album, atau reply 1 media dari dalam album)".to_owned(),
        )));
    };

    Some(
        send_sticker_pack_from_messages(msg_ctx, throttle, ban, &children, opts, default_pack)
            .await,
    )
}

async fn send_sticker_pack_from_messages(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    messages: &[wa::Message],
    opts: &str,
    default_pack: &str,
) -> BotResult<()> {
    let (pack, author) = parse_watermark_split(opts)
        .unwrap_or_else(|| (default_pack.to_owned(), String::new()));
    let crop = !opts.contains('|')
        && opts
            .split_whitespace()
            .any(|w| matches!(w.trim_start_matches('-').to_ascii_lowercase().as_str(), "crop" | "fill"));

    let mut rendered: Vec<(Vec<u8>, bool)> = Vec::new();
    for (idx, msg) in messages.iter().take(MAX_PACK_STICKERS).enumerate() {
        let Ok(media) = download_album_media(msg_ctx, msg, idx).await else {
            continue;
        };
        let p = pack.clone();
        let a = author.clone();
        if let Ok(Ok((webp, is_anim))) = tokio::task::spawn_blocking(move || {
            let (w, anim) = encode_sticker_webp(&media, crop)?;
            Ok::<_, BotError>((inject_webp_exif(&w, &p, &a), anim))
        })
        .await
        {
            rendered.push((webp, is_anim));
        }
    }

    if rendered.is_empty() {
        return Err(BotError::PluginExec(
            "tidak ada media album yang berhasil diubah menjadi stiker".to_owned(),
        ));
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pack_id = format!("cel-{ts}-{:04x}", rand::random::<u16>());

    let first_webp = rendered[0].0.clone();
    let (tray_webp, thumb_jpg) = tokio::task::spawn_blocking(move || {
        let tray = encode_pack_thumb(&first_webp, true).unwrap_or_else(|_| first_webp.clone());
        let thumb = encode_pack_thumb(&first_webp, false).ok();
        (tray, thumb)
    })
    .await
    .map_err(|e| BotError::PluginExec(format!("worker thumbnail pack gagal: {e}")))?;

    let zip_res = build_pack_zip(&pack_id, &rendered, &pack, &tray_webp)?;
    let zip_len = zip_res.zip_bytes.len() as u64;
    let tray_file_name = zip_res.tray_icon_file_name;
    let sticker_metas = zip_res.stickers;

    let pack_up = msg_ctx
        .client
        .upload(zip_res.zip_bytes, MediaType::StickerPack, UploadOptions::default())
        .await
        .map_err(|e| BotError::WhatsApp(format!("unggah sticker pack gagal: {e}")))?;

    let mut sp = wa::message::StickerPackMessage::default();
    sp.sticker_pack_id = Some(pack_id);
    sp.name = Some(pack.clone());
    sp.publisher = Some(if author.is_empty() {
        "CelRust".to_owned()
    } else {
        author
    });
    sp.pack_description = Some(pack);
    sp.sticker_pack_origin =
        Some(wa::message::sticker_pack_message::StickerPackOrigin::USER_CREATED);
    sp.sticker_pack_size = Some(zip_len);
    sp.stickers = sticker_metas;
    sp.file_sha256 = Some(pack_up.file_sha256.to_vec());
    sp.file_enc_sha256 = Some(pack_up.file_enc_sha256.to_vec());
    sp.media_key = Some(pack_up.media_key.to_vec());
    sp.direct_path = Some(pack_up.direct_path);
    sp.file_length = Some(pack_up.file_length);
    sp.media_key_timestamp = Some(pack_up.media_key_timestamp);
    sp.tray_icon_file_name = Some(tray_file_name);
    sp.context_info = waproto::protobuf::MessageField::some(msg_ctx.build_quote_context());

    if let Some(jpeg) = thumb_jpg
        && let Ok(thumb_up) = msg_ctx
            .client
            .upload(
                jpeg.clone(),
                MediaType::StickerPackThumbnail,
                UploadOptions::default().with_media_key(pack_up.media_key),
            )
            .await
    {
        sp.thumbnail_direct_path = Some(thumb_up.direct_path);
        sp.thumbnail_sha256 = Some(thumb_up.file_sha256.to_vec());
        sp.thumbnail_enc_sha256 = Some(thumb_up.file_enc_sha256.to_vec());
        sp.thumbnail_height = Some(252);
        sp.thumbnail_width = Some(252);
        sp.image_data_hash = Some(B64.encode(Sha256::digest(&jpeg)));
    }

    let mut payload = wa::Message::default();
    payload.sticker_pack_message = waproto::protobuf::MessageField::some(sp);
    send_checked(msg_ctx, throttle, ban, &msg_ctx.info.source.chat, payload).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_store_zip_archive() {
        let rendered = vec![(b"RIFF1234".to_vec(), false), (b"RIFF1234".to_vec(), false)];
        let res = build_pack_zip("cel-test", &rendered, "Pack", b"TRAY").unwrap();
        assert_eq!(&res.zip_bytes[0..4], b"PK\x03\x04");
        assert!(res.zip_bytes.windows(4).any(|w| w == b"PK\x01\x02"));
        let eocd_pos = res
            .zip_bytes
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .unwrap();
        let total = u16::from_le_bytes([res.zip_bytes[eocd_pos + 10], res.zip_bytes[eocd_pos + 11]]);
        // Cover + 1 deduplicated sticker
        assert_eq!(total, 2);
    }

    #[test]
    fn deduplicates_album_children_by_sha256() {
        let mut m1 = wa::Message::default();
        let mut img = wa::message::ImageMessage::default();
        img.file_sha256 = Some(vec![7u8; 32]);
        m1.image_message = waproto::protobuf::MessageField::some(img);
        record_album_child("dedup@g.us", "A1", &m1);
        record_album_child("dedup@g.us", "A1", &m1);
        assert_eq!(lookup_album_children("dedup@g.us", "A1").unwrap().len(), 1);
    }

    #[test]
    fn records_and_returns_album_children_in_order() {
        let mut m1 = wa::Message::default();
        m1.image_message = waproto::protobuf::MessageField::some(wa::message::ImageMessage::default());
        let mut m2 = wa::Message::default();
        m2.video_message = waproto::protobuf::MessageField::some(wa::message::VideoMessage::default());

        record_album_child("test@g.us", "ALBUM1", &m1);
        record_album_child("test@g.us", "ALBUM1", &m2);

        let got = lookup_album_children("test@g.us", "ALBUM1").unwrap();
        assert_eq!(got.len(), 2);
        assert!(got[0].image_message.is_set());
        assert!(got[1].video_message.is_set());
        assert!(lookup_album_children("other@g.us", "ALBUM1").is_none());
    }

    #[test]
    fn prunes_expired_albums_and_keeps_fresh() {
        let mut m = wa::Message::default();
        m.image_message =
            waproto::protobuf::MessageField::some(wa::message::ImageMessage::default());
        record_album_child("ttl@g.us", "OLD", &m);
        record_album_child("ttl@g.us", "FRESH", &m);

        {
            let mut cache = ALBUM_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.entries.get_mut(&album_key("ttl@g.us", "OLD")) {
                entry.updated_at = Instant::now() - Duration::from_secs(2 * 3600 + 5);
            }
        }

        let removed = prune_expired_albums(Duration::from_secs(2 * 3600));
        assert!(removed >= 1);
        assert!(lookup_album_children("ttl@g.us", "OLD").is_none());
        assert!(lookup_album_children("ttl@g.us", "FRESH").is_some());
    }
}
