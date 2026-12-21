//! Shared View-Once unwrap/re-upload helpers and silent SpyRVO capture.

use crate::ban::BanState;
use crate::identity;
use crate::throttle::SendThrottle;
use cel_core::{BotConfig, is_lid_like_jid, normalize_digits, redact_log};
use cel_plugin_api::{BotError, BotResult};
use cel_store::RuntimeState;
use std::time::Instant;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::download::DownloadLimits;
use whatsapp_rust::media::{
    AudioOptions, ImageOptions, VideoOptions, audio_message, image_message, video_message,
};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

pub struct RebuiltMedia {
    pub payload: wa::Message,
    pub kind_label: &'static str,
    pub original_caption: Option<String>,
    pub needs_separate_caption: bool,
}

pub fn is_view_once(msg: &wa::Message) -> bool {
    if msg.is_view_once() {
        return true;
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
            .audio_message
            .as_option()
            .is_some_and(|m| m.view_once == Some(true))
}

pub async fn rebuild_without_view_once(
    client: &Client,
    msg: &wa::Message,
    caption_override: Option<String>,
    quote_ctx: Option<Box<wa::ContextInfo>>,
) -> BotResult<RebuiltMedia> {
    let base = msg.get_base_message();

    if let Some(img) = base.image_message.as_option() {
        let bytes = client
            .download(img, DownloadLimits::default())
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

    if let Some(vid) = base.video_message.as_option() {
        let bytes = client
            .download(vid, DownloadLimits::default())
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
            kind_label: "VIDEO",
            original_caption: orig_cap,
            needs_separate_caption: false,
        });
    }

    if let Some(aud) = base.audio_message.as_option() {
        let bytes = client
            .download(aud, DownloadLimits::default())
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

    Err(BotError::WhatsApp(
        "media bukan gambar, video, atau audio view-once".to_owned(),
    ))
}

fn extract_meta(msg: &wa::Message) -> (&'static str, Option<String>, Option<&[u8]>) {
    let base = msg.get_base_message();
    if let Some(img) = base.image_message.as_option() {
        return (
            "IMAGE",
            img.caption.clone().filter(|c| !c.is_empty()),
            img.jpeg_thumbnail.as_deref().filter(|b| !b.is_empty()),
        );
    }
    if let Some(vid) = base.video_message.as_option() {
        return (
            "VIDEO",
            vid.caption.clone().filter(|c| !c.is_empty()),
            vid.jpeg_thumbnail.as_deref().filter(|b| !b.is_empty()),
        );
    }
    if base.audio_message.as_option().is_some() {
        return ("AUDIO", None, None);
    }
    ("MEDIA", None, None)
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

    let mut owner_nums: Vec<String> = cfg.owners.iter().cloned().collect();
    if owner_nums.is_empty()
        && let Some(pn) = ctx.client.pn()
    {
        let n = normalize_digits(&pn.to_string());
        if !n.is_empty() {
            owner_nums.push(n);
        }
    }
    if owner_nums.is_empty() {
        return;
    }

    // Avoid forwarding loops when an owner sends view-once in their own private chat.
    let from_owner_dm = !ctx.info.source.is_group
        && !is_lid_like_jid(&resolved_sender.jid)
        && owner_nums.contains(&resolved_sender.num);
    if from_owner_dm {
        return;
    }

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

    let rebuilt = rebuild_without_view_once(
        &ctx.client,
        &ctx.message,
        Some(header_text.clone()),
        None,
    )
    .await;

    let fallback_thumb = match (&rebuilt, thumb) {
        (Err(_), Some(raw_thumb)) => ctx
            .client
            .upload(raw_thumb.to_vec(), MediaType::Image, UploadOptions::default())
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

    for num in owner_nums {
        let owner_str = format!("{num}@s.whatsapp.net");
        if !ban.may_send(&owner_str, Instant::now()) {
            continue;
        }
        let Ok(owner_jid) = owner_str.parse::<Jid>() else {
            continue;
        };

        match &rebuilt {
            Ok(media) => {
                if media.needs_separate_caption {
                    throttle.wait(&owner_str).await;
                    let _ = ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(
                            &owner_jid,
                            wa::Message::text(&header_text),
                        ))
                        .await;
                }
                throttle.wait(&owner_str).await;
                if let Err(err) = ctx
                    .client
                    .send(whatsapp_rust::SendRequest::new(
                        &owner_jid,
                        media.payload.clone(),
                    ))
                    .await
                {
                    tracing::warn!(owner = %redact_log(&owner_str), error = %err, "spyrvo gagal kirim ke owner");
                }
            }
            Err(err) => {
                if let Some(thumb_msg) = &fallback_thumb {
                    throttle.wait(&owner_str).await;
                    let _ = ctx
                        .client
                        .send(whatsapp_rust::SendRequest::new(
                            &owner_jid,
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
}
