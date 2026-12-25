//! JID and LID classification helpers for WhatsApp multi-device identities.

use crate::normalize_phone_digits;

/// Every assigned E.164 country code; a missing one locks its owners out.
const VALID_COUNTRY_CODES: &[&str] = &[
    "1", "7", "20", "27", "30", "31", "32", "33", "34", "36", "39", "40", "41", "43", "44", "45",
    "46", "47", "48", "49", "51", "52", "53", "54", "55", "56", "57", "58", "60", "61", "62", "63",
    "64", "65", "66", "81", "82", "84", "86", "90", "91", "92", "93", "94", "95", "98", "211",
    "212", "213", "216", "218", "220", "221", "222", "223", "224", "225", "226", "227", "228",
    "229", "230", "231", "232", "233", "234", "235", "236", "237", "238", "239", "240", "241",
    "242", "243", "244", "245", "246", "247", "248", "249", "250", "251", "252", "253", "254",
    "255", "256", "257", "258", "260", "261", "262", "263", "264", "265", "266", "267", "268",
    "269", "290", "291", "297", "298", "299", "350", "351", "352", "353", "354", "355", "356",
    "357", "358", "359", "370", "371", "372", "373", "374", "375", "376", "377", "378", "380",
    "381", "382", "383", "385", "386", "387", "389", "420", "421", "423", "500", "501", "502",
    "503", "504", "505", "506", "507", "508", "509", "590", "591", "592", "593", "594", "595",
    "596", "597", "598", "599", "670", "672", "673", "674", "675", "676", "677", "678", "679",
    "680", "681", "682", "683", "685", "686", "687", "688", "689", "690", "691", "692", "850",
    "852", "853", "855", "856", "880", "886", "960", "961", "962", "963", "964", "965", "966",
    "967", "968", "970", "971", "972", "973", "974", "975", "976", "977", "992", "993", "994",
    "995", "996", "998",
];

pub fn is_lid_converted(jid: &str) -> bool {
    let Some(user) = jid.strip_suffix("@s.whatsapp.net") else {
        return false;
    };
    let number = user.split(':').next().unwrap_or(user);
    if number.len() > 14 {
        return true;
    }
    for len in 1..=3usize {
        if let Some(prefix) = number.get(..len)
            && VALID_COUNTRY_CODES.contains(&prefix)
            && number.len() >= len + 6
            && number.len() <= len + 12
        {
            return false;
        }
    }
    true
}

pub fn is_lid_like_jid(jid: &str) -> bool {
    if jid.is_empty() {
        return false;
    }
    if jid.ends_with("@lid") {
        return true;
    }
    let Some(user) = jid.strip_suffix("@s.whatsapp.net") else {
        return false;
    };
    let number = user.split(':').next().unwrap_or(user);
    is_lid_converted(jid) && number.len() >= 10 && number.bytes().all(|b| b.is_ascii_digit())
}

/// Parses a user-supplied delivery target into a normalized WhatsApp JID (`@g.us`, `@s.whatsapp.net`, or `@lid`).
pub fn parse_target_jid(raw: &str, current_chat_jid: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Target tidak boleh kosong.");
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "here" | "sini" | "disini" | "this") {
        if current_chat_jid.is_empty() || current_chat_jid == "status@broadcast" {
            return Err("Chat saat ini tidak valid sebagai target kirim.");
        }
        return Ok(current_chat_jid.to_owned());
    }
    if let Some((user, server)) = trimmed.split_once('@') {
        if trimmed.chars().any(char::is_whitespace) || server.contains('@') {
            return Err("Format JID tidak valid.");
        }
        return match server.to_ascii_lowercase().as_str() {
            "g.us" => {
                if !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
                    Ok(format!("{user}@g.us"))
                } else {
                    Err("Format JID grup (@g.us) tidak valid.")
                }
            }
            "s.whatsapp.net" => {
                let digits = normalize_phone_digits(user);
                if digits.len() >= 7 {
                    Ok(format!("{digits}@s.whatsapp.net"))
                } else {
                    Err("Format JID nomor (@s.whatsapp.net) tidak valid.")
                }
            }
            "lid" => {
                let lid_user = user.split(':').next().unwrap_or("");
                if !lid_user.is_empty() && lid_user.bytes().all(|b| b.is_ascii_digit()) {
                    Ok(format!("{lid_user}@lid"))
                } else {
                    Err("Format JID @lid tidak valid.")
                }
            }
            _ => Err("Domain JID harus @g.us, @s.whatsapp.net, atau @lid."),
        };
    }

    if !trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | ' ' | '(' | ')' | '.'))
    {
        return Err(
            "Format target tidak valid. Gunakan JID (@g.us / @s.whatsapp.net / @lid), nomor WA, atau 'here'.",
        );
    }
    let raw_digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    if !trimmed.contains('+') && raw_digits.starts_with("120363") && (15..=25).contains(&raw_digits.len()) {
        return Ok(format!("{raw_digits}@g.us"));
    }
    let digits = normalize_phone_digits(trimmed);
    if (8..=15).contains(&digits.len()) {
        Ok(format!("{digits}@s.whatsapp.net"))
    } else {
        Err("Nomor atau ID grup tidak valid.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_phone_from_converted_lid() {
        assert!(!is_lid_like_jid("6281234567890@s.whatsapp.net"));
        assert!(is_lid_like_jid("123456789012345@lid"));
        assert!(is_lid_like_jid("1234567890123456@s.whatsapp.net"));
    }

    #[test]
    fn phone_numbers_of_every_region_are_not_lids() {
        for number in [
            "6737123456",    // Brunei
            "67077234567",   // Timor-Leste
            "233241234567",  // Ghana
            "251911234567",  // Ethiopia
            "237671234567",  // Kamerun
            "595961456789",  // Paraguay
            "59171234567",   // Bolivia
            "50212345678",   // Guatemala
            "6797012345",    // Fiji
            "2250123456789", // Pantai Gading
        ] {
            let jid = format!("{number}@s.whatsapp.net");
            assert!(!is_lid_like_jid(&jid), "{number} dianggap LID");
        }
    }

    #[test]
    fn parses_custom_target_jids() {
        assert_eq!(
            parse_target_jid("here", "120363000000000001@g.us"),
            Ok("120363000000000001@g.us".to_owned())
        );
        assert_eq!(
            parse_target_jid("sini", "6281234567890@s.whatsapp.net"),
            Ok("6281234567890@s.whatsapp.net".to_owned())
        );
        assert!(parse_target_jid("here", "status@broadcast").is_err());
        assert_eq!(
            parse_target_jid("120363000000000001@g.us", ""),
            Ok("120363000000000001@g.us".to_owned())
        );
        assert_eq!(
            parse_target_jid("120363000000000001", ""),
            Ok("120363000000000001@g.us".to_owned())
        );
        assert_eq!(
            parse_target_jid("62812-3456-7890-1612345678@g.us", ""),
            Ok("62812-3456-7890-1612345678@g.us".to_owned())
        );
        assert_eq!(
            parse_target_jid("081234567890", ""),
            Ok("6281234567890@s.whatsapp.net".to_owned())
        );
        assert_eq!(
            parse_target_jid("+62 812-3456-7890", ""),
            Ok("6281234567890@s.whatsapp.net".to_owned())
        );
        assert_eq!(
            parse_target_jid("6281234567890@s.whatsapp.net", ""),
            Ok("6281234567890@s.whatsapp.net".to_owned())
        );
        assert_eq!(
            parse_target_jid("123456789012345:1@lid", ""),
            Ok("123456789012345@lid".to_owned())
        );
        assert!(parse_target_jid("status@broadcast", "").is_err());
        assert!(parse_target_jid("abc", "").is_err());
        assert!(parse_target_jid("12345", "").is_err());
        assert!(parse_target_jid("foo@bar.com", "").is_err());
    }
}
