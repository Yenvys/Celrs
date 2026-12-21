//! Shared LID -> phone-JID (`@s.whatsapp.net`) & display label resolution helpers.

use cel_core::{is_lid_like_jid, normalize_digits};
use cel_router::sanitize_display_text;
use whatsapp_rust::bot::MessageContext;
use whatsapp_rust::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIdentity {
    pub jid: String,
    pub num: String,
}

fn bare_jid(raw: &str) -> String {
    let Some((left, server)) = raw.split_once('@') else {
        return raw.to_owned();
    };
    let user = left.split(':').next().unwrap_or(left);
    format!("{user}@{server}")
}

fn make_pn_identity(digits: &str) -> Option<ResolvedIdentity> {
    if digits.is_empty() {
        return None;
    }
    let jid = format!("{digits}@s.whatsapp.net");
    (!is_lid_like_jid(&jid)).then(|| ResolvedIdentity {
        jid,
        num: digits.to_owned(),
    })
}

pub async fn resolve_jid_and_alt(
    client: &Client,
    primary: &Jid,
    alt: Option<&Jid>,
) -> ResolvedIdentity {
    let primary_str = primary.to_string();
    let primary_num = normalize_digits(&primary_str);
    if !is_lid_like_jid(&primary_str)
        && let Some(id) = make_pn_identity(&primary_num)
    {
        return id;
    }

    if let Some(alt_jid) = alt {
        let alt_str = alt_jid.to_string();
        let alt_num = normalize_digits(&alt_str);
        if !is_lid_like_jid(&alt_str)
            && let Some(id) = make_pn_identity(&alt_num)
        {
            return id;
        }
    }

    if let Ok(Some(entry)) = client.get_lid_pn_entry(primary).await
        && let Some(id) = make_pn_identity(entry.phone_number.as_ref())
    {
        return id;
    }

    if let Some(alt_jid) = alt
        && let Ok(Some(entry)) = client.get_lid_pn_entry(alt_jid).await
        && let Some(id) = make_pn_identity(entry.phone_number.as_ref())
    {
        return id;
    }

    ResolvedIdentity {
        jid: bare_jid(&primary_str),
        num: primary_num,
    }
}

pub async fn resolve_jid_str(client: &Client, raw_jid: &str) -> ResolvedIdentity {
    let trimmed = raw_jid.trim();
    if trimmed.is_empty() {
        return ResolvedIdentity {
            jid: String::new(),
            num: String::new(),
        };
    }
    if let Ok(parsed) = trimmed.parse::<Jid>() {
        return resolve_jid_and_alt(client, &parsed, None).await;
    }
    ResolvedIdentity {
        jid: bare_jid(trimmed),
        num: normalize_digits(trimmed),
    }
}

pub async fn resolve_sender(ctx: &MessageContext) -> ResolvedIdentity {
    resolve_jid_and_alt(
        &ctx.client,
        &ctx.info.source.sender,
        ctx.info.source.sender_alt.as_ref(),
    )
    .await
}

pub fn format_actor_label(push_name: &str, resolved: &ResolvedIdentity) -> String {
    let safe_name = sanitize_display_text(push_name.trim(), 48);
    let safe_jid = if resolved.jid.is_empty() {
        resolved.num.as_str()
    } else {
        resolved.jid.as_str()
    };
    if safe_name.is_empty() {
        format!("`{safe_jid}`")
    } else {
        format!("{safe_name} (`{safe_jid}`)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_actor_with_pushname_and_jid() {
        let id = ResolvedIdentity {
            jid: "628123456789@s.whatsapp.net".to_owned(),
            num: "628123456789".to_owned(),
        };
        assert_eq!(
            format_actor_label("Budi", &id),
            "Budi (`628123456789@s.whatsapp.net`)"
        );
        assert_eq!(format_actor_label("", &id), "`628123456789@s.whatsapp.net`");
    }

    #[test]
    fn strips_device_suffix_from_bare_jid() {
        assert_eq!(bare_jid("628123:42@s.whatsapp.net"), "628123@s.whatsapp.net");
        assert_eq!(bare_jid("154026234:12@lid"), "154026234@lid");
    }
}
