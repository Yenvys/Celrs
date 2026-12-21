use crate::actions::own_numbers;
use crate::identity;
use crate::roster::{RosterCache, collect_admin_ids};
use cel_core::{BotConfig, is_lid_like_jid, normalize_digits};
use cel_types::{Caller, IncomingMessage, QuotedMessage, SkipReason};
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

fn extract_proto_text(msg: &wa::Message) -> Option<String> {
    if let Some(text) = msg.text_content() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }

    let base = msg.get_base_message();
    if let Some(img) = base.image_message.as_option()
        && let Some(cap) = &img.caption
        && !cap.trim().is_empty()
    {
        return Some(cap.trim().to_owned());
    }
    if let Some(vid) = base.video_message.as_option()
        && let Some(cap) = &vid.caption
        && !cap.trim().is_empty()
    {
        return Some(cap.trim().to_owned());
    }
    if let Some(doc) = base.document_message.as_option()
        && let Some(cap) = &doc.caption
        && !cap.trim().is_empty()
    {
        return Some(cap.trim().to_owned());
    }
    None
}

fn message_has_media(msg: &wa::Message) -> bool {
    let base = msg.get_base_message();
    base.image_message.is_set()
        || base.video_message.is_set()
        || base.audio_message.is_set()
        || base.sticker_message.is_set()
        || base.document_message.is_set()
}

pub fn extract_text_body(ctx: &MessageContext) -> Option<String> {
    extract_proto_text(&ctx.message)
}

async fn extract_quoted(ctx: &MessageContext) -> Option<QuotedMessage> {
    let ci = ctx.message.context_info()?;
    let id = ci.stanza_id.clone().unwrap_or_default();
    let quoted_proto = ci.quoted_message.as_option();
    if id.is_empty() && quoted_proto.is_none() {
        return None;
    }

    let raw_sender = ci.participant.clone().unwrap_or_default();
    let resolved = identity::resolve_jid_str(&ctx.client, &raw_sender).await;

    let (body, is_view_once, has_media) = if let Some(q) = quoted_proto {
        let base = q.get_base_message();
        let vo = q.is_view_once()
            || base
                .image_message
                .as_option()
                .is_some_and(|m| m.view_once == Some(true))
            || base
                .video_message
                .as_option()
                .is_some_and(|m| m.view_once == Some(true))
            || base
                .audio_message
                .as_option()
                .is_some_and(|m| m.view_once == Some(true));
        (
            extract_proto_text(q).unwrap_or_default(),
            vo,
            message_has_media(q),
        )
    } else {
        (String::new(), false, false)
    };

    Some(QuotedMessage {
        id,
        sender_jid: resolved.jid,
        sender_num: resolved.num,
        body,
        is_view_once,
        has_media,
    })
}

pub async fn build_incoming(
    ctx: &MessageContext,
    cfg: &BotConfig,
    roster_cache: &RosterCache,
    received_at: std::time::Instant,
) -> Result<IncomingMessage, SkipReason> {
    if ctx.info.is_status_stanza || ctx.info.source.chat.to_string() == "status@broadcast" {
        return Err(SkipReason::StatusBroadcast);
    }

    let Some(body) = extract_text_body(ctx) else {
        return Err(SkipReason::EmptyBody);
    };

    let raw_sender_jid = ctx.info.source.sender.to_string();
    let raw_sender_num = normalize_digits(&raw_sender_jid);
    let resolved_sender = identity::resolve_sender(ctx).await;

    let sender_phone_match =
        !is_lid_like_jid(&resolved_sender.jid) && cfg.owners.contains(&resolved_sender.num);
    let raw_phone_match = !is_lid_like_jid(&raw_sender_jid) && cfg.owners.contains(&raw_sender_num);
    let is_owner = ctx.info.source.is_from_me || sender_phone_match || raw_phone_match;

    let effective_num = if !resolved_sender.num.is_empty() {
        resolved_sender.num.clone()
    } else {
        raw_sender_num
    };
    let effective_jid = if !resolved_sender.jid.is_empty() {
        resolved_sender.jid
    } else {
        raw_sender_jid.clone()
    };

    let is_group = ctx.info.source.is_group;
    let (is_admin, is_bot_admin) = if is_group {
        resolve_group_roles(ctx, roster_cache, &effective_num, &raw_sender_jid).await
    } else {
        (false, false)
    };

    let caller = Caller {
        sender_jid: effective_jid,
        sender_num: effective_num,
        chat_jid: ctx.info.source.chat.to_string(),
        push_name: ctx.info.push_name.to_string(),
        is_from_me: ctx.info.source.is_from_me,
        is_owner,
        is_group,
        is_admin,
        is_bot_admin,
    };

    Ok(IncomingMessage {
        id: ctx.info.id.to_string(),
        caller,
        body,
        timestamp_secs: ctx.info.timestamp.as_secs(),
        has_media: message_has_media(&ctx.message),
        quoted: extract_quoted(ctx).await,
        received_at: Some(received_at),
    })
}

async fn resolve_group_roles(
    ctx: &MessageContext,
    roster_cache: &RosterCache,
    sender_num: &str,
    sender_jid: &str,
) -> (bool, bool) {
    let group_jid = ctx.info.source.chat.to_string();
    if let Some(hit) = roster_cache.lookup(&group_jid, sender_jid, sender_num) {
        return hit;
    }

    let Ok(meta) = ctx.client.groups().fetch_metadata(&ctx.info.source.chat).await else {
        return (false, false);
    };

    crate::roster::note_group_subject(&group_jid, meta.subject.as_deref());
    let bot_nums = own_numbers(&ctx.client);
    let (admin_ids, bot_admin) = collect_admin_ids(&meta.participants, &bot_nums);
    let caller_admin =
        admin_ids.contains(sender_jid) || (!sender_num.is_empty() && admin_ids.contains(sender_num));
    roster_cache.insert(group_jid, admin_ids, bot_admin);
    (caller_admin, bot_admin)
}
