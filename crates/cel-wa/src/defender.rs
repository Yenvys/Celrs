//! Zero-API configurable anti-bug/virtex/flood defender for WhatsApp messages.

use crate::actions::own_numbers;
use crate::ban::BanState;
use crate::identity::{self, ResolvedIdentity};
use crate::roster::RosterCache;
use crate::throttle::SendThrottle;
use cel_core::{BotConfig, is_lid_like_jid, normalize_digits, normalize_phone_digits, redact_log};
use cel_router::{sanitize_display_text, scan_text_with_limit};
use cel_store::RuntimeState;
use cel_types::{DefenseConfig, DefenseStatus};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use whatsapp_rust::RevokeType;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::types::message::MessageInfo;
use whatsapp_rust::waproto::codec::message_compute_size;
use whatsapp_rust::waproto::protobuf::SizeCache;
use whatsapp_rust::waproto::whatsapp as wa;

const MAX_WRAPPER_DEPTH: usize = 10;
const MAX_MENTIONS: usize = 500;
const MAX_CAROUSEL_CARDS: usize = 20;
const MAX_BUTTON_PARAMS_CHARS: usize = 8192;
const MAX_MESSAGE_PARAMS_CHARS: usize = 4096;
const MAX_NEWSLETTER_CAPTION_CHARS: usize = 512;
const MAX_LOCATION_FIELD_CHARS: usize = 2048;
const MAX_ORDER_ITEMS: i64 = 10_000;
const MAX_PAYMENT_AMOUNT: f64 = 1e12;
const MAX_MEDIA_SECONDS: u32 = 86_400;
const MAX_THUMB_BYTES: usize = 256 * 1024;
const MAX_WAVEFORM_BYTES: usize = 2048;

const FLOOD_WINDOW: Duration = Duration::from_secs(4);
const FLOOD_MAX_MSGS: u32 = 20;
const FLOOD_HEAVY_MAX: u32 = 5;
const FLOOD_HEAVY_BYTES: usize = 4096;
const ACTION_COOLDOWN: Duration = Duration::from_secs(60);
const NOTIFY_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_TRACKED: usize = 1024;

#[derive(Default)]
struct FloodCounter {
    started_at: Option<Instant>,
    last_at: Option<Instant>,
    count: u32,
    heavy_count: u32,
}

#[derive(Default)]
struct StatsState {
    blocked_count: u64,
    last_reason: String,
    last_sender: String,
}

pub struct DefenseRuntime {
    stats: Mutex<StatsState>,
    floods: Mutex<HashMap<String, FloodCounter>>,
    action_cooldowns: Mutex<HashMap<String, Instant>>,
    notify_cooldowns: Mutex<HashMap<String, Instant>>,
}

impl DefenseRuntime {
    pub fn new() -> Self {
        Self {
            stats: Mutex::new(StatsState::default()),
            floods: Mutex::new(HashMap::new()),
            action_cooldowns: Mutex::new(HashMap::new()),
            notify_cooldowns: Mutex::new(HashMap::new()),
        }
    }

    pub fn snapshot(&self, config: DefenseConfig) -> DefenseStatus {
        let stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        DefenseStatus {
            config,
            blocked_count: stats.blocked_count,
            last_reason: stats.last_reason.clone(),
            last_sender: stats.last_sender.clone(),
        }
    }

    fn record_block(&self, reason: &str, sender: &str) {
        let mut stats = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        stats.blocked_count += 1;
        stats.last_reason = reason.to_owned();
        stats.last_sender = sender.to_owned();
    }

    fn check_flood(&self, sender_key: &str, encoded_bytes: usize) -> Option<&'static str> {
        let now = Instant::now();
        let mut map = self.floods.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_TRACKED {
            map.retain(|_, v| {
                v.last_at
                    .is_some_and(|t| now.saturating_duration_since(t) <= FLOOD_WINDOW * 2)
            });
            if map.len() >= MAX_TRACKED {
                map.clear();
            }
        }
        let rec = map.entry(sender_key.to_owned()).or_default();
        if rec
            .started_at
            .is_none_or(|t| now.saturating_duration_since(t) > FLOOD_WINDOW)
        {
            rec.started_at = Some(now);
            rec.count = 0;
            rec.heavy_count = 0;
        }
        rec.count += 1;
        rec.last_at = Some(now);
        if encoded_bytes >= FLOOD_HEAVY_BYTES {
            rec.heavy_count += 1;
        }

        if rec.heavy_count >= FLOOD_HEAVY_MAX {
            return Some("Spam / flood payload berat beruntun");
        }
        if rec.count >= FLOOD_MAX_MSGS {
            return Some("Flood pesan beruntun terlalu cepat");
        }
        None
    }

    fn mark_action_cooldown(&self, key: &str) -> bool {
        mark_cooldown(&self.action_cooldowns, key, ACTION_COOLDOWN)
    }

    fn mark_notify_cooldown(&self, key: &str) -> bool {
        mark_cooldown(&self.notify_cooldowns, key, NOTIFY_COOLDOWN)
    }
}

impl Default for DefenseRuntime {
    fn default() -> Self {
        Self::new()
    }
}

fn mark_cooldown(mutex: &Mutex<HashMap<String, Instant>>, key: &str, ttl: Duration) -> bool {
    let now = Instant::now();
    let mut map = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_TRACKED {
        map.retain(|_, t| now.saturating_duration_since(*t) < ttl);
    }
    if let Some(&prev) = map.get(key)
        && now.saturating_duration_since(prev) < ttl
    {
        return true;
    }
    map.insert(key.to_owned(), now);
    false
}

fn check_text(text: &str, max_chars: usize, label: &str) -> Option<String> {
    if let Err(threat) = scan_text_with_limit(text, max_chars) {
        return Some(format!("{threat} ({label})"));
    }
    None
}

fn unwrap_depth_and_base(mut msg: &wa::Message) -> Result<&wa::Message, &'static str> {
    for _ in 0..MAX_WRAPPER_DEPTH {
        let next = msg
            .device_sent_message
            .as_option()
            .and_then(|w| w.message.as_option())
            .or_else(|| msg.ephemeral_message.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| msg.view_once_message.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| msg.view_once_message_v2.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| {
                msg.view_once_message_v2_extension
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                msg.document_with_caption_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| msg.edited_message.as_option().and_then(|w| w.message.as_option()))
            .or_else(|| {
                msg.group_mentioned_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            })
            .or_else(|| {
                msg.associated_child_message
                    .as_option()
                    .and_then(|w| w.message.as_option())
            });
        match next {
            Some(inner) => msg = inner,
            None => return Ok(msg),
        }
    }
    Err("Struktur wrapper pesan terlalu dalam (nested bomb)")
}

fn top_level_kind(msg: &wa::Message) -> &'static str {
    if msg.conversation.is_some() || msg.extended_text_message.is_set() {
        "extendedTextMessage"
    } else if msg.image_message.is_set() {
        "imageMessage"
    } else if msg.video_message.is_set() {
        "videoMessage"
    } else if msg.audio_message.is_set() {
        "audioMessage"
    } else if msg.document_message.is_set() {
        "documentMessage"
    } else if msg.sticker_message.is_set() {
        "stickerMessage"
    } else if msg.protocol_message.is_set() {
        "protocolMessage"
    } else if msg.sender_key_distribution_message.is_set() {
        "senderKeyDistributionMessage"
    } else if msg.associated_child_message.is_set() {
        "associatedChildMessage"
    } else if msg.reaction_message.is_set() {
        "reactionMessage"
    } else if msg.interactive_message.is_set() {
        "interactiveMessage"
    } else if msg.order_message.is_set() {
        "orderMessage"
    } else if msg.location_message.is_set() || msg.live_location_message.is_set() {
        "locationMessage"
    } else if msg.contact_message.is_set() || msg.contacts_array_message.is_set() {
        "contactMessage"
    } else {
        "unknownMessage"
    }
}

fn check_button_params(raw: &str, max_chars: usize) -> Option<String> {
    if raw.len() > MAX_BUTTON_PARAMS_CHARS {
        return Some("Payload buttonParamsJson berlebihan".to_owned());
    }
    if let Some(err) = check_text(raw, max_chars, "buttonParamsJson") {
        return Some(err);
    }
    if (raw.contains("total_amount") || raw.contains("order"))
        && let Ok(parsed) = serde_json::from_str::<Value>(raw)
    {
        if let Some(val) = parsed
            .get("total_amount")
            .and_then(|t| t.get("value"))
            .and_then(Value::as_f64)
            && (val < 0.0 || val > MAX_PAYMENT_AMOUNT)
        {
            return Some("Nominal payment spoof ekstrem".to_owned());
        }
        if let Some(items) = parsed
            .get("order")
            .and_then(|o| o.get("items"))
            .and_then(Value::as_array)
        {
            for item in items {
                if let Some(qty) = item.get("quantity").and_then(Value::as_i64)
                    && (qty < 0 || qty > MAX_ORDER_ITEMS)
                {
                    return Some("Item order payment spoof ekstrem".to_owned());
                }
                if let Some(amt) = item
                    .get("amount")
                    .and_then(|a| a.get("value"))
                    .and_then(Value::as_f64)
                    && amt > MAX_PAYMENT_AMOUNT
                {
                    return Some("Nominal item order payment ekstrem".to_owned());
                }
            }
        }
    }
    None
}

fn inspect_interactive(
    inter: &wa::message::InteractiveMessage,
    max_chars: usize,
) -> Option<String> {
    use wa::message::interactive_message::InteractiveMessage as Kind;

    if let Some(body) = inter.body.as_option()
        && let Some(t) = body.text.as_deref()
        && let Some(err) = check_text(t, max_chars, "interactiveBody")
    {
        return Some(err);
    }
    if let Some(footer) = inter.footer.as_option()
        && let Some(t) = footer.text.as_deref()
        && let Some(err) = check_text(t, max_chars, "interactiveFooter")
    {
        return Some(err);
    }

    match &inter.interactive_message {
        Some(Kind::NativeFlowMessage(nf)) => {
            if let Some(params) = nf.message_params_json.as_deref() {
                if params.len() > MAX_MESSAGE_PARAMS_CHARS {
                    return Some("Teks nativeFlowMessage.messageParamsJson berlebihan".to_owned());
                }
                if let Some(err) = check_text(params, max_chars, "messageParamsJson") {
                    return Some(err);
                }
            }
            for btn in &nf.buttons {
                if let Some(bp) = btn.button_params_json.as_deref()
                    && let Some(err) = check_button_params(bp, max_chars)
                {
                    return Some(err);
                }
            }
        }
        Some(Kind::CarouselMessage(car)) => {
            if car.cards.len() > MAX_CAROUSEL_CARDS {
                return Some(format!("Terlalu banyak card carousel ({})", car.cards.len()));
            }
            for card in &car.cards {
                if let Some(err) = inspect_interactive(card, max_chars) {
                    return Some(err);
                }
            }
        }
        _ => {}
    }
    None
}

pub fn inspect_message_threat(
    msg: &wa::Message,
    push_name: &str,
    is_status: bool,
    cfg: &DefenseConfig,
) -> Option<String> {
    if !cfg.active {
        return None;
    }

    if !push_name.is_empty()
        && let Some(err) = check_text(push_name, 256, "pushName")
    {
        return Some(err);
    }

    if is_status && !cfg.allow_status.is_empty() {
        let kind = top_level_kind(msg);
        if !cfg.allow_status.iter().any(|allowed| allowed == kind) {
            return Some(format!("Pesan status tipe `{kind}` tidak diizinkan"));
        }
    }

    let base = match unwrap_depth_and_base(msg) {
        Ok(b) => b,
        Err(reason) => return Some(reason.to_owned()),
    };

    if let Some(ci) = base.context_info() {
        if ci.mentioned_jid.len() > MAX_MENTIONS {
            return Some(format!(
                "Terlalu banyak mention JID ({})",
                ci.mentioned_jid.len()
            ));
        }
        if let Some(nl) = ci.forwarded_newsletter_message_info.as_option()
            && nl.newsletter_name.as_deref().is_some_and(|n| n.len() > 256)
        {
            return Some("Nama newsletter berlebihan".to_owned());
        }
    }

    if let Some(t) = base.conversation.as_deref()
        && let Some(err) = check_text(t, cfg.max_text_chars, "text")
    {
        return Some(err);
    }
    if let Some(ext) = base.extended_text_message.as_option()
        && let Some(t) = ext.text.as_deref()
        && let Some(err) = check_text(t, cfg.max_text_chars, "extendedText")
    {
        return Some(err);
    }
    if let Some(img) = base.image_message.as_option() {
        if img.jpeg_thumbnail.as_ref().is_some_and(|b| b.len() > MAX_THUMB_BYTES) {
            return Some("Thumbnail JPEG berukuran abnormal".to_owned());
        }
        if let Some(cap) = img.caption.as_deref()
            && let Some(err) = check_text(cap, cfg.max_text_chars, "imageCaption")
        {
            return Some(err);
        }
    }
    if let Some(vid) = base.video_message.as_option() {
        if vid.seconds.is_some_and(|s| s > MAX_MEDIA_SECONDS) {
            return Some("Durasi video tidak wajar (spoof)".to_owned());
        }
        if vid.jpeg_thumbnail.as_ref().is_some_and(|b| b.len() > MAX_THUMB_BYTES) {
            return Some("Thumbnail video berukuran abnormal".to_owned());
        }
        if let Some(cap) = vid.caption.as_deref()
            && let Some(err) = check_text(cap, cfg.max_text_chars, "videoCaption")
        {
            return Some(err);
        }
    }
    if let Some(aud) = base.audio_message.as_option() {
        if aud.seconds.is_some_and(|s| s > MAX_MEDIA_SECONDS) {
            return Some("Durasi audio tidak wajar (spoof)".to_owned());
        }
        if aud.waveform.as_ref().is_some_and(|b| b.len() > MAX_WAVEFORM_BYTES) {
            return Some("Waveform audio berukuran abnormal".to_owned());
        }
    }
    if let Some(doc) = base.document_message.as_option()
        && let Some(cap) = doc.caption.as_deref()
        && let Some(err) = check_text(cap, cfg.max_text_chars, "documentCaption")
    {
        return Some(err);
    }
    if let Some(nl) = base.newsletter_admin_invite_message.as_option()
        && nl
            .caption
            .as_deref()
            .is_some_and(|c| c.len() > MAX_NEWSLETTER_CAPTION_CHARS)
    {
        return Some("Teks newsletterAdminInviteMessage berlebihan".to_owned());
    }
    if let Some(ord) = base.order_message.as_option()
        && ord
            .item_count
            .is_some_and(|c| c < 0 || i64::from(c) > MAX_ORDER_ITEMS)
    {
        return Some("Jumlah item orderMessage tidak wajar (spoof)".to_owned());
    }
    if let Some(loc) = base.location_message.as_option() {
        if let Some(err) = check_location_fields(
            loc.degrees_latitude,
            loc.degrees_longitude,
            [
                loc.name.as_deref(),
                loc.address.as_deref(),
                loc.url.as_deref(),
                loc.comment.as_deref(),
            ],
            cfg.max_text_chars,
        ) {
            return Some(err);
        }
    }
    if let Some(loc) = base.live_location_message.as_option()
        && let Some(err) = check_location_fields(
            loc.degrees_latitude,
            loc.degrees_longitude,
            [loc.caption.as_deref(), None, None, None],
            cfg.max_text_chars,
        )
    {
        return Some(err);
    }
    if let Some(inter) = base.interactive_message.as_option()
        && let Some(err) = inspect_interactive(inter, cfg.max_text_chars)
    {
        return Some(err);
    }

    None
}

fn check_location_fields(
    lat: Option<f64>,
    lng: Option<f64>,
    fields: [Option<&str>; 4],
    max_chars: usize,
) -> Option<String> {
    if lat.is_some_and(|v| !v.is_finite() || v.abs() > 90.0)
        || lng.is_some_and(|v| !v.is_finite() || v.abs() > 180.0)
    {
        return Some("Koordinat lokasi tidak valid (spoof)".to_owned());
    }
    for field in fields.into_iter().flatten() {
        if field.len() > MAX_LOCATION_FIELD_CHARS {
            return Some("Teks lokasi berlebihan".to_owned());
        }
        if let Some(err) = check_text(field, max_chars, "location") {
            return Some(err);
        }
    }
    None
}

fn is_owner_inbound(info: &MessageInfo, cfg: &BotConfig, sender_jid: &str, sender_num: &str) -> bool {
    if info.source.is_from_me {
        return true;
    }
    if !is_lid_like_jid(sender_jid) && cfg.owners.contains(sender_num) {
        return true;
    }
    info.source
        .sender_alt
        .as_ref()
        .map(|j| normalize_phone_digits(&j.to_string()))
        .is_some_and(|n| !n.is_empty() && cfg.owners.contains(&n))
}

fn is_whitelisted_sender(
    info: &MessageInfo,
    def_cfg: &DefenseConfig,
    resolved_jid: &str,
    resolved_num: &str,
) -> bool {
    if def_cfg.whitelist.is_empty() {
        return false;
    }
    let candidates = [
        (!is_lid_like_jid(resolved_jid)).then(|| normalize_phone_digits(resolved_jid)),
        (!resolved_num.is_empty()).then(|| normalize_phone_digits(resolved_num)),
        Some(normalize_phone_digits(&info.source.sender.to_string())),
        info.source
            .sender_alt
            .as_ref()
            .map(|j| normalize_phone_digits(&j.to_string())),
    ];
    candidates
        .into_iter()
        .flatten()
        .filter(|n| !n.is_empty())
        .any(|n| def_cfg.whitelist.iter().any(|w| w == &n))
}

fn is_blockable_jid(jid: &str) -> bool {
    jid.ends_with("@s.whatsapp.net") || jid.ends_with("@lid")
}

pub(crate) fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn is_backlog_message(
    is_offline: bool,
    msg_ts_secs: i64,
    now_secs: i64,
    max_age_secs: i64,
) -> bool {
    is_offline || now_secs.saturating_sub(msg_ts_secs) > max_age_secs
}

/// Inspects an inbound message and enforces configured defender actions.
/// Returns `true` if a threat was detected and handled (caller should stop processing).
pub async fn check_and_enforce(
    ctx: &MessageContext,
    cfg: &BotConfig,
    state: &RuntimeState,
    runtime: &DefenseRuntime,
    ban: &BanState,
    throttle: &SendThrottle,
    roster_cache: &RosterCache,
) -> bool {
    let def_cfg = state.defense_config();
    if !def_cfg.active || ctx.info.source.is_from_me {
        return false;
    }

    let chat_jid = ctx.info.source.chat.to_string();
    let resolved_sender = identity::resolve_sender(ctx).await;
    let sender_jid = ctx.info.source.sender.to_string();
    let sender_num = if !resolved_sender.num.is_empty() {
        resolved_sender.num.clone()
    } else {
        normalize_digits(&sender_jid)
    };
    if is_owner_inbound(&ctx.info, cfg, &resolved_sender.jid, &sender_num)
        || is_whitelisted_sender(&ctx.info, &def_cfg, &resolved_sender.jid, &sender_num)
    {
        return false;
    }

    let now_secs = unix_now_secs();
    let msg_ts = ctx.info.timestamp.as_secs();
    // Offline sync delivers historical batches at once; never treat arrival bursts as flood.
    let is_backlog = is_backlog_message(ctx.info.is_offline, msg_ts, now_secs, 30);

    let is_status = ctx.info.is_status_stanza || chat_jid == "status@broadcast";
    let mut reason = inspect_message_threat(&ctx.message, &ctx.info.push_name, is_status, &def_cfg);

    if !is_backlog && reason.is_none() && def_cfg.anti_flood && !is_status && !chat_jid.ends_with("@newsletter") {
        let mut cache = SizeCache::new();
        let size = message_compute_size(&ctx.message, &mut cache);
        let flood_key = if !sender_num.is_empty() {
            sender_num.as_str()
        } else {
            resolved_sender.jid.as_str()
        };
        reason = runtime.check_flood(flood_key, size).map(str::to_owned);
    }

    let Some(reason) = reason else {
        return false;
    };

    let actor_label = if !resolved_sender.jid.is_empty() {
        resolved_sender.jid.clone()
    } else if !sender_num.is_empty() {
        sender_num.clone()
    } else {
        sender_jid.clone()
    };
    runtime.record_block(&reason, &actor_label);
    let chat_display = crate::roster::format_chat_with_cached_subject(&chat_jid);
    tracing::warn!(
        reason = %reason,
        sender = %redact_log(&actor_label),
        chat = %redact_log(&chat_display),
        "DEFENDER memblokir ancaman"
    );

    // Avoid firing burst IQ calls (block/kick/delete/alert -> 429 rate-overlimit) for stale >5m offline backlog.
    if is_backlog_message(ctx.info.is_offline, msg_ts, now_secs, 300) {
        return true;
    }

    let cooldown_key = format!("{chat_jid}:{actor_label}");
    let is_cooling = runtime.mark_action_cooldown(&cooldown_key);
    let mut actions_taken: Vec<&'static str> = Vec::new();

    if def_cfg.auto_block
        && !is_cooling
        && is_blockable_jid(&sender_jid)
        && ctx.client.blocking().block(&ctx.info.source.sender).await.is_ok()
    {
        actions_taken.push("Block pengirim");
    }

    let mut group_subject: Option<String> = None;
    if def_cfg.auto_delete {
        let is_group = ctx.info.source.is_group;
        let bot_admin = if is_group {
            if let Some((_, b)) = roster_cache.lookup(&chat_jid, &sender_jid, &sender_num) {
                b
            } else if let Ok(meta) = ctx.client.groups().fetch_metadata(&ctx.info.source.chat).await
            {
                crate::roster::note_group_subject(&chat_jid, meta.subject.as_deref());
                group_subject = meta.subject.clone().filter(|s| !s.is_empty());
                let bot_nums = own_numbers(&ctx.client);
                let (admins, b) = crate::roster::collect_admin_ids(&meta.participants, &bot_nums);
                roster_cache.insert(chat_jid.clone(), admins, b);
                b
            } else {
                false
            }
        } else {
            false
        };

        if is_group && bot_admin {
            if ctx
                .revoke_message_raw(
                    ctx.info.id.clone(),
                    RevokeType::Admin {
                        original_sender: ctx.info.source.sender.clone(),
                    },
                )
                .await
                .is_ok()
            {
                actions_taken.push("Hapus pesan grup");
            }
            if def_cfg.auto_kick
                && !is_cooling
                && is_blockable_jid(&sender_jid)
                && ctx
                    .client
                    .groups()
                    .remove_participants(
                        ctx.info.source.chat.clone(),
                        std::slice::from_ref(&ctx.info.source.sender),
                    )
                    .await
                    .is_ok()
            {
                actions_taken.push("Kick pelaku");
            }
        } else if let Ok(mref) = ctx.message_ref()
            && ctx
                .client
                .chat_actions()
                .delete_message_for_me(&mref, true, Some(ctx.info.timestamp.as_secs()))
                .await
                .is_ok()
        {
            actions_taken.push("Hapus untuk saya");
        }
    }

    if def_cfg.notify_owner && !runtime.mark_notify_cooldown(&actor_label) {
        if ctx.info.source.is_group
            && group_subject.is_none()
            && let Ok(meta) = ctx.client.groups().fetch_metadata(&ctx.info.source.chat).await
        {
            group_subject = meta.subject.filter(|s| !s.is_empty());
        }
        notify_owners(
            ctx,
            cfg,
            ban,
            throttle,
            &reason,
            &resolved_sender,
            group_subject.as_deref(),
            &chat_jid,
            &actions_taken,
        )
        .await;
    }

    true
}

#[allow(clippy::too_many_arguments)]
async fn notify_owners(
    ctx: &MessageContext,
    cfg: &BotConfig,
    ban: &BanState,
    throttle: &SendThrottle,
    reason: &str,
    resolved_sender: &ResolvedIdentity,
    group_subject: Option<&str>,
    chat_jid: &str,
    actions_taken: &[&'static str],
) {
    let mut owners: Vec<String> = cfg.owners.iter().cloned().collect();
    if owners.is_empty()
        && let Some(pn) = ctx.client.pn()
    {
        let n = normalize_digits(&pn.to_string());
        if !n.is_empty() {
            owners.push(n);
        }
    }
    if owners.is_empty() {
        return;
    }

    let safe_reason = sanitize_display_text(reason, 120);
    let actor_display = identity::format_actor_label(&ctx.info.push_name, resolved_sender);
    let loc = if chat_jid == "status@broadcast" {
        "Status WhatsApp".to_owned()
    } else if chat_jid.ends_with("@g.us") {
        match group_subject {
            Some(subj) if !subj.is_empty() => {
                let safe_subj = sanitize_display_text(subj, 64);
                format!("Grup {safe_subj} (`{chat_jid}`)")
            }
            _ => format!("Grup (`{chat_jid}`)"),
        }
    } else {
        "Private Chat".to_owned()
    };
    let action_str = if actions_taken.is_empty() {
        "Diabaikan".to_owned()
    } else {
        actions_taken.join(", ")
    };

    let alert = format!(
        "♯ *DEFENDER ALERT — ANCAMAN DIBLOKIR* 🛡️\n\
         > *Alasan:* {safe_reason}\n\
         > *Pelaku:* {actor_display}\n\
         > *Lokasi:* {loc}\n\
         > *Tindakan:* {action_str}"
    );

    for num in owners {
        let owner_str = format!("{num}@s.whatsapp.net");
        if !ban.may_send(&owner_str, Instant::now()) {
            continue;
        }
        let Ok(owner_jid) = owner_str.parse::<Jid>() else {
            continue;
        };
        throttle.wait(&owner_str).await;
        let _ = ctx
            .client
            .send(whatsapp_rust::SendRequest::new(
                &owner_jid,
                wa::Message::text(&alert),
            ))
            .await;
    }
}

pub fn new_runtime() -> Arc<DefenseRuntime> {
    Arc::new(DefenseRuntime::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::waproto::protobuf::MessageField;

    #[test]
    fn detects_bad_location_order_mentions_and_disallowed_status() {
        let cfg = DefenseConfig::default();

        let mut status_msg = wa::Message::default();
        status_msg.order_message = MessageField::some(Default::default());
        assert!(inspect_message_threat(&status_msg, "", true, &cfg).is_some());

        let mut bad_loc = wa::Message::default();
        bad_loc.location_message = MessageField::some({
            let mut l = wa::message::LocationMessage::default();
            l.degrees_latitude = Some(150.0);
            l
        });
        assert!(inspect_message_threat(&bad_loc, "", false, &cfg).is_some());

        let mut bad_mentions = wa::Message::default();
        bad_mentions.extended_text_message = MessageField::some({
            let mut ext = wa::message::ExtendedTextMessage::default();
            ext.text = Some("hi".to_owned());
            ext.context_info = MessageField::some({
                let mut ci = wa::ContextInfo::default();
                ci.mentioned_jid = vec!["1@s.whatsapp.net".to_owned(); 501];
                ci
            });
            ext
        });
        assert!(inspect_message_threat(&bad_mentions, "", false, &cfg).is_some());
    }

    #[test]
    fn detects_sender_flood() {
        let rt = DefenseRuntime::new();
        for _ in 0..4 {
            assert!(rt.check_flood("628111", 5000).is_none());
        }
        assert!(rt.check_flood("628111", 5000).is_some());
    }

    #[test]
    fn identifies_offline_or_stale_backlog_messages() {
        let now = 1_800_000_000;
        assert!(is_backlog_message(true, now, now, 30));
        assert!(is_backlog_message(false, now - 31, now, 30));
        assert!(!is_backlog_message(false, now - 5, now, 30));
    }

    #[test]
    fn whitelist_matches_pn_and_alt_numbers() {
        let mut cfg = DefenseConfig::default();
        cfg.whitelist.push("628123456789".to_owned());

        let mut info = MessageInfo::default();
        info.source.sender = "99999999@lid".parse().unwrap();
        info.source.sender_alt = Some("628123456789@s.whatsapp.net".parse().unwrap());
        assert!(is_whitelisted_sender(&info, &cfg, "99999999@lid", "99999999"));

        info.source.sender_alt = Some("628999888777@s.whatsapp.net".parse().unwrap());
        assert!(!is_whitelisted_sender(&info, &cfg, "99999999@lid", "99999999"));
    }
}
