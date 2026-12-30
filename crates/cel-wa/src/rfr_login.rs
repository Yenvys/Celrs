//! Reads the X and Threads logins given to `.rfr x set` and `.rfr t set`.

const THREADS_COOKIES: [&str; 5] = ["sessionid", "ds_user_id", "csrftoken", "ig_did", "mid"];

/// `auth_token` and `ct0` from bare values in any order, a `Cookie` header, or rows of a cookie table.
/// The two are told apart by their length.
pub(crate) fn parse_x(raw: &str) -> (Option<String>, Option<String>) {
    let (mut auth_token, mut ct0) = (None, None);
    for word in raw.split(|c: char| c.is_whitespace() || c == ';' || c == ',') {
        let (name, value) = word.split_once('=').unwrap_or(("", word));
        let value = value.trim_matches(['"', '\'']);
        if !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match (name, value.len()) {
            ("" | "auth_token", 40) => auth_token = Some(value.to_owned()),
            ("" | "ct0", 32 | 64..=256) => ct0 = Some(value.to_owned()),
            _ => {}
        }
    }
    (auth_token, ct0)
}

/// A `Cookie` header from a bare `sessionid`, another header, or rows of a cookie table.
pub(crate) fn parse_threads(raw: &str) -> Option<String> {
    let clean = |value: &str| {
        let value = value.trim().trim_matches(['"', '\'']);
        let safe = value.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\' | b','));
        (safe && !value.is_empty()).then(|| value.to_owned())
    };
    let raw = raw.trim();
    // A session id looks like `123%3Aabc%3A4%3Axyz`, or the same with colons.
    if !raw.contains(['=', ';', '\n', '\t', ' ']) && (raw.contains("%3A") || raw.contains(':')) {
        return clean(raw).map(|id| format!("sessionid={id}"));
    }
    let cookies: Vec<(&str, String)> = raw
        .split(['\n', ';'])
        .filter_map(|part| {
            let (name, value) = part.trim().split_once(['=', '\t', ' '])?;
            let known = THREADS_COOKIES.iter().find(|known| **known == name)?;
            Some((*known, clean(value.trim().split('\t').next()?)?))
        })
        .collect();
    cookies.iter().any(|(name, _)| *name == "sessionid").then(|| {
        cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_logins_are_told_apart_by_length() {
        let (auth, ct0) = ("a1".repeat(20), "b2".repeat(80));
        let both = (Some(auth.clone()), Some(ct0.clone()));
        for raw in [
            format!("{auth} {ct0}"),
            format!("{ct0}\n{auth}"),
            format!("guest_id=v1%3A17; ct0={ct0}; auth_token=\"{auth}\"; kdt={}", "c3".repeat(20)),
            format!("auth_token\t{auth}\t.x.com\t/\nct0\t{ct0}\t.x.com"),
        ] {
            assert_eq!(parse_x(&raw), both, "{raw}");
        }
        assert_eq!(parse_x(&auth), (Some(auth), None));
        assert_eq!(parse_x("halo auth_token=salah"), (None, None));
    }

    #[test]
    fn threads_keeps_only_login_cookies() {
        assert_eq!(parse_threads(" 12%3Aab%3A3%3AAYx ").as_deref(), Some("sessionid=12%3Aab%3A3%3AAYx"));
        assert_eq!(
            parse_threads("dpr=2; sessionid=12%3Aab; csrftoken=tok").as_deref(),
            Some("sessionid=12%3Aab; csrftoken=tok")
        );
        assert_eq!(parse_threads("sessionid\t12%3Aab\t.threads.com\nmid\tx1\t/").as_deref(), Some("sessionid=12%3Aab; mid=x1"));
        for bad in ["", "halo", "csrftoken=tok", "sessionid=", "sessionid=a b\u{7}"] {
            assert_eq!(parse_threads(bad), None, "{bad}");
        }
    }
}
