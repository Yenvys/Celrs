//! JID and LID classification helpers for WhatsApp multi-device identities.

const VALID_COUNTRY_CODES: &[&str] = &[
    "1", "7", "20", "27", "30", "31", "32", "33", "34", "36", "39", "40", "41", "43", "44", "45",
    "46", "47", "48", "49", "51", "52", "53", "54", "55", "56", "57", "58", "60", "61", "62", "63",
    "64", "65", "66", "81", "82", "84", "86", "90", "91", "92", "93", "94", "95", "98", "212",
    "213", "216", "218", "220", "221", "234", "249", "254", "255", "256", "260", "263", "351",
    "352", "353", "354", "355", "356", "357", "358", "359", "370", "371", "372", "373", "374",
    "375", "376", "377", "378", "380", "381", "382", "383", "385", "386", "387", "389", "420",
    "421", "423", "852", "853", "855", "856", "880", "886", "960", "961", "962", "963", "964",
    "965", "966", "967", "968", "970", "971", "972", "973", "974", "975", "976", "977", "992",
    "993", "994", "995", "996", "998",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_phone_from_converted_lid() {
        assert!(!is_lid_like_jid("6281234567890@s.whatsapp.net"));
        assert!(is_lid_like_jid("123456789012345@lid"));
        assert!(is_lid_like_jid("1234567890123456@s.whatsapp.net"));
    }
}
