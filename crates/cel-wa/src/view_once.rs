//! Shared View-Once unwrap/re-upload helpers, snapshot store (for `.rvo`), and silent SpyRVO capture.

use crate::ban::BanState;
use crate::downloader::media::send_checked;
use crate::identity;
use crate::media_ops::sticker_message_from_upload;
use crate::throttle::SendThrottle;
use cel_core::{BotConfig, normalize_phone_digits, redact_log};
use cel_plugin_api::{BotError, BotResult};
use cel_store::RuntimeState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::features::{MediaReuploadRequest, MediaRetryResult};
use whatsapp_rust::media::{
    AudioOptions, DocumentOptions, ImageOptions, VideoOptions, audio_message, document_message,
    image_message, video_message,
};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::types::message_ref::{MessageId, MessageRef};
use whatsapp_rust::waproto::whatsapp as wa;

const MAX_RVO_STORE: usize = 2000;

#[derive(Clone)]
pub struct ReuploadHint {
    pub chat: Jid,
    pub id: String,
    pub sender: Option<Jid>,
    pub from_me: bool,
}

#[derive(Clone)]
struct StoredViewOnce {
    msg: wa::Message,
    hint: ReuploadHint,
}

#[derive(Default)]
struct RvoStore {
    by_id: HashMap<String, StoredViewOnce>,
    by_sha: HashMap<Vec<u8>, StoredViewOnce>,
    by_thumb: HashMap<u64, StoredViewOnce>,
    order_id: VecDeque<String>,
    order_sha: VecDeque<Vec<u8>>,
    order_thumb: VecDeque<u64>,
    unavailable_ids: HashSet<String>,
    unavailable_order: VecDeque<String>,
}

static RVO_STORE: LazyLock<Mutex<RvoStore>> = LazyLock::new(|| Mutex::new(RvoStore::default()));

pub struct RebuiltMedia {
    pub payload: wa::Message,
    pub kind_label: &'static str,
    pub original_caption: Option<String>,
    pub needs_separate_caption: bool,
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn is_all_zero_32(bytes: Option<&[u8]>) -> bool {
    bytes.is_some_and(|b| b.len() == 32 && b.iter().all(|&x| x == 0))
}

fn extract_sha_and_thumb(msg: &wa::Message) -> (Option<Vec<u8>>, Option<Vec<u8>>, bool) {
    let base = msg.get_base_message();
    if let Some(img) = base.image_message.as_option() {
        let has_key = img.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (img.direct_path.is_some() || img.url.is_some())
            && !is_all_zero_32(img.file_sha256.as_deref());
        return (img.file_sha256.clone(), img.jpeg_thumbnail.clone(), has_key);
    }
    if let Some(vid) = base.video_message.as_option() {
        let has_key = vid.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (vid.direct_path.is_some() || vid.url.is_some())
            && !is_all_zero_32(vid.file_sha256.as_deref());
        return (vid.file_sha256.clone(), vid.jpeg_thumbnail.clone(), has_key);
    }
    if let Some(ptv) = base.ptv_message.as_option() {
        let has_key = ptv.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (ptv.direct_path.is_some() || ptv.url.is_some())
            && !is_all_zero_32(ptv.file_sha256.as_deref());
        return (ptv.file_sha256.clone(), ptv.jpeg_thumbnail.clone(), has_key);
    }
    if let Some(aud) = base.audio_message.as_option() {
        let has_key = aud.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (aud.direct_path.is_some() || aud.url.is_some())
            && !is_all_zero_32(aud.file_sha256.as_deref());
        return (aud.file_sha256.clone(), None, has_key);
    }
    if let Some(stk) = base.sticker_message.as_option() {
        let has_key = stk.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (stk.direct_path.is_some() || stk.url.is_some())
            && !is_all_zero_32(stk.file_sha256.as_deref());
        return (stk.file_sha256.clone(), None, has_key);
    }
    if let Some(doc) = base.document_message.as_option() {
        let has_key = doc.media_key.as_ref().is_some_and(|k| !k.is_empty())
            && (doc.direct_path.is_some() || doc.url.is_some())
            && !is_all_zero_32(doc.file_sha256.as_deref());
        return (doc.file_sha256.clone(), doc.jpeg_thumbnail.clone(), has_key);
    }
    (None, None, false)
}

pub fn record_view_once_snapshot(ctx: &MessageContext) {
    if !is_view_once(&ctx.message) {
        return;
    }
    let id_str = ctx.info.id.as_str();
    let (sha, thumb, has_key) = extract_sha_and_thumb(&ctx.message);
    let stored = StoredViewOnce {
        msg: (*ctx.message).clone(),
        hint: ReuploadHint {
            chat: ctx.info.source.chat.clone(),
            id: id_str.to_owned(),
            sender: Some(ctx.info.source.sender.clone()),
            from_me: ctx.info.source.is_from_me,
        },
    };
    let mut store = RVO_STORE.lock().unwrap_or_else(|e| e.into_inner());
    store.unavailable_ids.remove(id_str);
    if !id_str.is_empty() {
        let replace = store.by_id.get(id_str).is_none_or(|_| has_key);
        if replace {
            if !store.by_id.contains_key(id_str) {
                store.order_id.push_back(id_str.to_owned());
                if store.order_id.len() > MAX_RVO_STORE
                    && let Some(old) = store.order_id.pop_front()
                {
                    store.by_id.remove(&old);
                }
            }
            store.by_id.insert(id_str.to_owned(), stored.clone());
        }
    }
    if has_key {
        if let Some(s) = sha
            && !s.is_empty()
            && !is_all_zero_32(Some(&s))
        {
            if !store.by_sha.contains_key(&s) {
                store.order_sha.push_back(s.clone());
                if store.order_sha.len() > MAX_RVO_STORE
                    && let Some(old) = store.order_sha.pop_front()
                {
                    store.by_sha.remove(&old);
                }
            }
            store.by_sha.insert(s, stored.clone());
        }
        if let Some(t) = thumb
            && !t.is_empty()
        {
            let h = hash_bytes(&t);
            if !store.by_thumb.contains_key(&h) {
                store.order_thumb.push_back(h);
                if store.order_thumb.len() > MAX_RVO_STORE
                    && let Some(old) = store.order_thumb.pop_front()
                {
                    store.by_thumb.remove(&old);
                }
            }
            store.by_thumb.insert(h, stored);
        }
    }
}

pub fn record_unavailable_view_once(id: &str) {
    if id.is_empty() {
        return;
    }
    let mut store = RVO_STORE.lock().unwrap_or_else(|e| e.into_inner());
    if !store.unavailable_ids.insert(id.to_owned()) {
        return;
    }
    store.unavailable_order.push_back(id.to_owned());
    if store.unavailable_order.len() > MAX_RVO_STORE
        && let Some(old) = store.unavailable_order.pop_front()
    {
        store.unavailable_ids.remove(&old);
    }
}

pub fn is_known_view_once(stanza_id: &str, preview: Option<&wa::Message>) -> bool {
    let store = RVO_STORE.lock().unwrap_or_else(|e| e.into_inner());
    if !stanza_id.is_empty()
        && (store.by_id.contains_key(stanza_id) || store.unavailable_ids.contains(stanza_id))
    {
        return true;
    }
    if let Some(msg) = preview {
        let (sha, thumb, _) = extract_sha_and_thumb(msg);
        if let Some(s) = sha
            && store.by_sha.contains_key(&s)
        {
            return true;
        }
        if let Some(t) = thumb
            && !t.is_empty()
            && store.by_thumb.contains_key(&hash_bytes(&t))
        {
            return true;
        }
    }
    false
}

fn lookup_snapshot(stanza_id: &str, preview: Option<&wa::Message>) -> Option<StoredViewOnce> {
    let store = RVO_STORE.lock().unwrap_or_else(|e| e.into_inner());
    if !stanza_id.is_empty()
        && let Some(hit) = store.by_id.get(stanza_id)
    {
        return Some(hit.clone());
    }
    if let Some(msg) = preview {
        let (sha, thumb, _) = extract_sha_and_thumb(msg);
        if let Some(s) = sha
            && let Some(hit) = store.by_sha.get(&s)
        {
            return Some(hit.clone());
        }
        if let Some(t) = thumb
            && !t.is_empty()
            && let Some(hit) = store.by_thumb.get(&hash_bytes(&t))
        {
            return Some(hit.clone());
        }
    }
    None
}

fn was_marked_unavailable(stanza_id: &str) -> bool {
    if stanza_id.is_empty() {
        return false;
    }
    RVO_STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unavailable_ids
        .contains(stanza_id)
}

pub fn is_view_once(msg: &wa::Message) -> bool {
    if msg.is_view_once() {
        return true;
    }
    let mut current = msg;
    for _ in 0..10 {
        if current.view_once_message.is_set()
            || current.view_once_message_v2.is_set()
            || current.view_once_message_v2_extension.is_set()
        {
            return true;
        }
        let next = current
            .device_sent_message
            .as_option()
            .and_then(|w| w.message.as_option())
            .or_else(|| current.ephemeral_message.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| {
                current
                    .group_mentioned_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                current
                    .associated_child_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| current.edited_message.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| {
                current
                    .document_with_caption_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            });
        match next {
            Some(inner) => current = inner,
            None => break,
        }
    }
    let base = msg.get_base_message();
    base.image_message
        .as_option()
        .is_some_and(|m| m.view_once == Some(true))
        || base
            .video_message
            .as_option()
            .is_some_and(|m| m.view_once == Some(true))
        || base
            .ptv_message
            .as_option()
            .is_some_and(|m| m.view_once == Some(true))
        || base
            .audio_message
            .as_option()
            .is_some_and(|m| m.view_once == Some(true))
        || base
            .extended_text_message
            .as_option()
            .is_some_and(|m| m.view_once == Some(true))
}

async fn try_reupload_direct_path(
    client: &Client,
    hint: Option<&ReuploadHint>,
    media_key_opt: Option<&[u8]>,
) -> Option<String> {
    let hint = hint?;
    let raw_key = media_key_opt?;
    let media_key: [u8; 32] = raw_key.try_into().ok()?;
    let msg_id = MessageId::new(hint.id.as_str()).ok()?;
    let target = MessageRef::new(&hint.chat, msg_id, hint.sender.as_ref(), hint.from_me).ok()?;
    match client
        .media_reupload()
        .request(&MediaReuploadRequest {
            target,
            media_key: &media_key,
        })
        .await
    {
        Ok(MediaRetryResult::Success { direct_path, .. }) if !direct_path.is_empty() => {
            Some(direct_path)
        }
        _ => None,
    }
}

async fn download_with_reupload<T>(
    client: &Client,
    media: &T,
    media_key: Option<&[u8]>,
    hint: Option<&ReuploadHint>,
    mut set_path: impl FnMut(&mut T, String),
) -> Result<Vec<u8>, String>
where
    T: Clone + whatsapp_rust::wacore::download::Downloadable,
{
    match client.download(media, DownloadLimits::default()).await {
        Ok(bytes) if !bytes.is_empty() => Ok(bytes),
        Ok(_) => Err("buffer hasil dekripsi kosong".to_owned()),
        Err(first_err) => {
            if let Some(new_path) = try_reupload_direct_path(client, hint, media_key).await {
                let mut refreshed = media.clone();
                set_path(&mut refreshed, new_path);
                if let Ok(bytes) = client.download(&refreshed, DownloadLimits::default()).await
                    && !bytes.is_empty()
                {
                    return Ok(bytes);
                }
            }
            Err(first_err.to_string())
        }
    }
}

pub async fn rebuild_without_view_once(
    client: &Client,
    msg: &wa::Message,
    caption_override: Option<String>,
    quote_ctx: Option<Box<wa::ContextInfo>>,
    hint: Option<&ReuploadHint>,
) -> BotResult<RebuiltMedia> {
    let base = msg.get_base_message();

    if let Some(img) = base.image_message.as_option() {
        let bytes = download_with_reupload(
            client,
            img,
            img.media_key.as_deref(),
            hint,
            |m, p| m.direct_path = Some(p),
        )
        .await
        .map_err(|e| BotError::WhatsApp(format!("gagal unduh gambar view-once: {e}")))?;
        let up = client
            .upload(bytes, MediaType::Image, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unggah ulang gambar: {e}")))?;
        let orig_cap = img.caption.clone().filter(|c| !c.is_empty());
        let mut opts = ImageOptions::default();
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        if let Some(mime) = &img.mimetype {
            opts = opts.with_mimetype(mime.clone());
        }
        if let Some(cap) = caption_override.or_else(|| orig_cap.clone()) {
            opts = opts.with_caption(cap);
        }
        return Ok(RebuiltMedia {
            payload: image_message(up, opts),
            kind_label: "IMAGE",
            original_caption: orig_cap,
            needs_separate_caption: false,
        });
    }

    if let Some(vid) = base.video_message.as_option().or_else(|| base.ptv_message.as_option()) {
        let is_ptv = base.video_message.as_option().is_none();
        let bytes = download_with_reupload(
            client,
            vid,
            vid.media_key.as_deref(),
            hint,
            |m, p| m.direct_path = Some(p),
        )
        .await
        .map_err(|e| BotError::WhatsApp(format!("gagal unduh video view-once: {e}")))?;
        let up = client
            .upload(bytes, MediaType::Video, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unggah ulang video: {e}")))?;
        let orig_cap = vid.caption.clone().filter(|c| !c.is_empty());
        let mut opts = VideoOptions::default();
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        if let Some(mime) = &vid.mimetype {
            opts = opts.with_mimetype(mime.clone());
        }
        if let Some(sec) = vid.seconds {
            opts = opts.with_duration_seconds(sec);
        }
        if let Some(cap) = caption_override.or_else(|| orig_cap.clone()) {
            opts = opts.with_caption(cap);
        }
        return Ok(RebuiltMedia {
            payload: video_message(up, opts),
            kind_label: if is_ptv { "VIDEO (PTV)" } else { "VIDEO" },
            original_caption: orig_cap,
            needs_separate_caption: false,
        });
    }

    if let Some(aud) = base.audio_message.as_option() {
        let bytes = download_with_reupload(
            client,
            aud,
            aud.media_key.as_deref(),
            hint,
            |m, p| m.direct_path = Some(p),
        )
        .await
        .map_err(|e| BotError::WhatsApp(format!("gagal unduh audio view-once: {e}")))?;
        let up = client
            .upload(bytes, MediaType::Audio, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unggah ulang audio: {e}")))?;
        let mut opts = AudioOptions::default();
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        if let Some(mime) = &aud.mimetype {
            opts = opts.with_mimetype(mime.clone());
        }
        if let Some(sec) = aud.seconds {
            opts = opts.with_duration_seconds(sec);
        }
        if let Some(ptt) = aud.ptt {
            opts = opts.with_ptt(ptt);
        }
        return Ok(RebuiltMedia {
            payload: audio_message(up, opts),
            kind_label: "AUDIO",
            original_caption: None,
            needs_separate_caption: true,
        });
    }

    if let Some(stk) = base.sticker_message.as_option() {
        let bytes = download_with_reupload(
            client,
            stk,
            stk.media_key.as_deref(),
            hint,
            |m, p| m.direct_path = Some(p),
        )
        .await
        .map_err(|e| BotError::WhatsApp(format!("gagal unduh stiker view-once: {e}")))?;
        let up = client
            .upload(bytes, MediaType::Sticker, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unggah ulang stiker: {e}")))?;
        return Ok(RebuiltMedia {
            payload: sticker_message_from_upload(up, stk.is_animated.unwrap_or(false), quote_ctx),
            kind_label: "STICKER",
            original_caption: None,
            needs_separate_caption: true,
        });
    }

    if let Some(doc) = base.document_message.as_option() {
        let bytes = download_with_reupload(
            client,
            doc,
            doc.media_key.as_deref(),
            hint,
            |m, p| m.direct_path = Some(p),
        )
        .await
        .map_err(|e| BotError::WhatsApp(format!("gagal unduh dokumen view-once: {e}")))?;
        let up = client
            .upload(bytes, MediaType::Document, UploadOptions::default())
            .await
            .map_err(|e| BotError::WhatsApp(format!("gagal unggah ulang dokumen: {e}")))?;
        let orig_cap = doc.caption.clone().filter(|c| !c.is_empty());
        let mut opts = DocumentOptions::default();
        if let Some(ci) = quote_ctx {
            opts = opts.with_context_info(ci);
        }
        if let Some(mime) = &doc.mimetype {
            opts = opts.with_mimetype(mime.clone());
        }
        if let Some(name) = &doc.file_name {
            opts = opts.with_file_name(name.clone());
        }
        if let Some(cap) = caption_override.or_else(|| orig_cap.clone()) {
            opts = opts.with_caption(cap);
        }
        return Ok(RebuiltMedia {
            payload: document_message(up, opts),
            kind_label: "DOCUMENT",
            original_caption: orig_cap,
            needs_separate_caption: false,
        });
    }

    if let Some(txt) = msg.text_content()
        && !txt.trim().is_empty()
    {
        let body = if let Some(prefix) = caption_override {
            format!("{prefix}\n\n{txt}")
        } else {
            format!("♯ *VIEW ONCE TEXT*\n> {txt}")
        };
        let payload = if let Some(ci) = quote_ctx {
            wa::Message::text_with_context(&body, *ci)
        } else {
            wa::Message::text(&body)
        };
        return Ok(RebuiltMedia {
            payload,
            kind_label: "TEXT",
            original_caption: None,
            needs_separate_caption: false,
        });
    }

    Err(BotError::WhatsApp(
        "media view-once kosong atau tidak didukung".to_owned(),
    ))
}

fn extract_meta(msg: &wa::Message) -> (&'static str, Option<String>, Option<Vec<u8>>) {
    let base = msg.get_base_message();
    if let Some(img) = base.image_message.as_option() {
        return (
            "IMAGE",
            img.caption.clone().filter(|c| !c.is_empty()),
            img.jpeg_thumbnail.clone().filter(|b| !b.is_empty()),
        );
    }
    if let Some(vid) = base.video_message.as_option().or_else(|| base.ptv_message.as_option()) {
        return (
            "VIDEO",
            vid.caption.clone().filter(|c| !c.is_empty()),
            vid.jpeg_thumbnail.clone().filter(|b| !b.is_empty()),
        );
    }
    if base.audio_message.as_option().is_some() {
        return ("AUDIO", None, None);
    }
    if base.sticker_message.as_option().is_some() {
        return ("STICKER", None, None);
    }
    if let Some(doc) = base.document_message.as_option() {
        return (
            "DOCUMENT",
            doc.caption.clone().filter(|c| !c.is_empty()),
            doc.jpeg_thumbnail.clone().filter(|b| !b.is_empty()),
        );
    }
    if msg.text_content().is_some_and(|t| !t.trim().is_empty()) {
        return ("TEXT", None, None);
    }
    ("MEDIA", None, None)
}

pub async fn extract_and_send_quoted(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
) -> BotResult<()> {
    let ci = msg_ctx
        .message
        .context_info()
        .ok_or_else(|| BotError::WhatsApp("tidak ada pesan yang di-reply".to_owned()))?;
    let stanza_id = ci.stanza_id.clone().unwrap_or_default();
    let quoted_opt = ci.quoted_message.as_option();

    let mut candidates: Vec<(wa::Message, ReuploadHint)> = Vec::new();
    if let Some(stored) = lookup_snapshot(&stanza_id, quoted_opt) {
        candidates.push((stored.msg, stored.hint));
    }
    if let Some(q) = quoted_opt {
        let sender = ci
            .participant
            .as_deref()
            .and_then(|s| s.parse::<Jid>().ok());
        let own_nums = crate::actions::own_numbers(&msg_ctx.client);
        let from_me = sender.as_ref().is_some_and(|s| {
            let n = normalize_phone_digits(&s.to_string());
            !n.is_empty() && own_nums.iter().any(|o| o == &n)
        });
        candidates.push((
            q.clone(),
            ReuploadHint {
                chat: msg_ctx.info.source.chat.clone(),
                id: stanza_id.clone(),
                sender,
                from_me,
            },
        ));
    }

    if candidates.is_empty() {
        if was_marked_unavailable(&stanza_id) {
            return Err(BotError::WhatsApp(
                "server WhatsApp mengirim stub kosong (<unavailable type=\"view_once\">) tanpa mediaKey ke sesi tertaut (companion)"
                    .to_owned(),
            ));
        }
        return Err(BotError::WhatsApp(
            "isi pesan yang di-reply tidak tersedia".to_owned(),
        ));
    }

    let quote_ctx = Some(Box::new(msg_ctx.build_quote_context()));
    let mut last_err = None;
    for (msg, hint) in &candidates {
        match rebuild_without_view_once(
            &msg_ctx.client,
            msg,
            None,
            quote_ctx.clone(),
            Some(hint),
        )
        .await
        {
            Ok(rebuilt) => {
                send_checked(
                    msg_ctx,
                    throttle,
                    ban,
                    &msg_ctx.info.source.chat,
                    rebuilt.payload,
                )
                .await?;
                return Ok(());
            }
            Err(err) => last_err = Some(err),
        }
    }

    // Fallback to jpeg_thumbnail if full media keys weren't available
    for (msg, _) in &candidates {
        let (_, _, thumb_opt) = extract_meta(msg);
        if let Some(raw_thumb) = thumb_opt
            && let Ok(up) = msg_ctx
                .client
                .upload(raw_thumb, MediaType::Image, UploadOptions::default())
                .await
        {
            let mut opts = ImageOptions::default()
                .with_caption("⚠️ *Thumbnail Fallback*\n> _Media penuh tidak tersedia atau sudah kedaluwarsa._");
            if let Some(ci) = quote_ctx {
                opts = opts.with_context_info(ci);
            }
            send_checked(
                msg_ctx,
                throttle,
                ban,
                &msg_ctx.info.source.chat,
                image_message(up, opts),
            )
            .await?;
            return Ok(());
        }
    }

    if was_marked_unavailable(&stanza_id) {
        return Err(BotError::WhatsApp(
            "server WhatsApp mengirim stub kosong (<unavailable type=\"view_once\">) tanpa mediaKey ke sesi tertaut (companion)"
                .to_owned(),
        ));
    }

    Err(last_err.unwrap_or_else(|| {
        BotError::WhatsApp("gagal membongkar media view-once".to_owned())
    }))
}

pub async fn capture_if_spyrvo(
    ctx: &MessageContext,
    cfg: &BotConfig,
    state: &RuntimeState,
    ban: &BanState,
    throttle: &SendThrottle,
) {
    let chat_str = ctx.info.source.chat.to_string();
    if ctx.info.is_status_stanza
        || ctx.info.source.is_from_me
        || chat_str == "status@broadcast"
        || !state.is_spyrvo_enabled(&chat_str)
        || !is_view_once(&ctx.message)
    {
        return;
    }

    let resolved_sender = identity::resolve_sender(ctx).await;

    let targets: Vec<String> = match state.spyrvo_target() {
        Some(custom) => vec![custom],
        None => {
            let mut owner_nums: Vec<String> = cfg
                .owners
                .iter()
                .map(|n| normalize_phone_digits(n))
                .filter(|n| !n.is_empty())
                .collect();
            if owner_nums.is_empty()
                && let Some(pn) = ctx.client.pn()
            {
                let self_num = normalize_phone_digits(&pn.to_string());
                if !self_num.is_empty() {
                    owner_nums.push(self_num);
                }
            }
            owner_nums.sort();
            owner_nums.dedup();
            owner_nums
                .into_iter()
                .map(|num| format!("{num}@s.whatsapp.net"))
                .collect()
        }
    };
    if targets.is_empty() {
        tracing::warn!("spyrvo dilewati: target kosong, OWNER_NUMBERS kosong dan PN akun belum tersedia");
        return;
    }

    tracing::info!(
        chat = %chat_str,
        sender = %redact_log(&resolved_sender.num),
        targets = targets.len(),
        "spyrvo mendeteksi view-once masuk"
    );

    let (kind_hint, caption_hint, thumb) = extract_meta(&ctx.message);
    let actor_label = identity::format_actor_label(&ctx.info.push_name, &resolved_sender);
    let sender_name = if ctx.info.push_name.is_empty() {
        resolved_sender.jid.as_str()
    } else {
        ctx.info.push_name.as_str()
    };
    let chat_label = crate::roster::resolve_chat_label(&ctx.client, &ctx.info.source.chat).await;
    let origin = if ctx.info.source.is_group {
        chat_label.clone()
    } else {
        format!("Chat Pribadi ({sender_name})")
    };

    let mut lines = vec![
        "♯ *SPY VIEW ONCE* 👁️".to_owned(),
        format!("> *Asal:* {origin}"),
        format!("> *Pengirim:* {actor_label}"),
        format!("> *Tipe:* {kind_hint}"),
    ];
    if let Some(cap) = &caption_hint {
        lines.push(format!("> *Caption:* {cap}"));
    }
    let header_text = lines.join("\n");

    let hint = ReuploadHint {
        chat: ctx.info.source.chat.clone(),
        id: ctx.info.id.to_string(),
        sender: Some(ctx.info.source.sender.clone()),
        from_me: ctx.info.source.is_from_me,
    };

    let rebuilt = rebuild_without_view_once(
        &ctx.client,
        &ctx.message,
        Some(header_text.clone()),
        None,
        Some(&hint),
    )
    .await;

    let fallback_thumb = match (&rebuilt, thumb) {
        (Err(_), Some(raw_thumb)) => ctx
            .client
            .upload(raw_thumb, MediaType::Image, UploadOptions::default())
            .await
            .ok()
            .map(|up| {
                image_message(
                    up,
                    ImageOptions::default()
                        .with_caption(format!("{header_text}\n> _Fallback thumbnail._")),
                )
            }),
        _ => None,
    };

    for target_str in targets {
        if !ban.may_send(&target_str, Instant::now()) {
            tracing::warn!(target = %redact_log(&target_str), "spyrvo kirim ditahan guard ban/timelock");
            continue;
        }
        let Ok(target_jid) = target_str.parse::<Jid>() else {
            tracing::warn!(target = %redact_log(&target_str), "spyrvo JID target tidak valid");
            continue;
        };

        match &rebuilt {
            Ok(media) => {
                if media.needs_separate_caption {
                    throttle.wait(&target_str).await;
                    let _ = ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(
                            &target_jid,
                            wa::Message::text(&header_text),
                        ))
                        .await;
                }
                throttle.wait(&target_str).await;
                match ctx
                    .client
                    .send(whatsapp_rust::SendRequest::new(
                        &target_jid,
                        media.payload.clone(),
                    ))
                    .await
                {
                    Ok(_) => tracing::info!(
                        chat = %chat_label,
                        kind = media.kind_label,
                        target = %redact_log(&target_str),
                        "spyrvo berhasil kirim view-once ke target"
                    ),
                    Err(err) => {
                        tracing::warn!(target = %redact_log(&target_str), error = %err, "spyrvo gagal kirim ke target");
                    }
                }
            }
            Err(err) => {
                if let Some(thumb_msg) = &fallback_thumb {
                    throttle.wait(&target_str).await;
                    let _ = ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(
                            &target_jid,
                            thumb_msg.clone(),
                        ))
                        .await;
                } else {
                    tracing::warn!(chat = %chat_label, error = %err, "spyrvo gagal ekstrak view-once");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::protobuf::MessageField;

    #[test]
    fn detects_view_once_wrapper_and_inner_flag() {
        let mut plain = wa::Message::default();
        assert!(!is_view_once(&plain));

        plain.image_message = MessageField::some({
            let mut img = wa::message::ImageMessage::default();
            img.view_once = Some(true);
            img
        });
        assert!(is_view_once(&plain));
    }

    #[test]
    fn stores_and_recovers_unavailable_view_once_markers() {
        record_unavailable_view_once("STANZA-RVO-TEST");
        assert!(was_marked_unavailable("STANZA-RVO-TEST"));
        assert!(is_known_view_once("STANZA-RVO-TEST", None));
    }
}
