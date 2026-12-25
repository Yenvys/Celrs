use cel_types::SkipReason;

const MAX_BARE_CMD_LEN: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub prefix: String,
    pub command: String,
    pub args: Vec<String>,
    pub query: String,
    pub used_prefix: bool,
}

pub fn parse_command(body: &str, prefixes: &[String]) -> Result<ParsedCommand, SkipReason> {
    parse_command_with_options(body, prefixes, false, false)
}

fn parse_sigil_command(rest: &str, prefix: String, used_prefix: bool) -> Option<ParsedCommand> {
    let first = rest.chars().next()?;
    if first != '>' && first != '$' && first != '~' {
        return None;
    }
    let after = rest[first.len_utf8()..].trim();
    Some(ParsedCommand {
        prefix,
        command: first.to_string(),
        args: after.split_whitespace().map(str::to_owned).collect(),
        query: after.to_owned(),
        used_prefix,
    })
}

/// `bare_sigil` lets `>`, `$` and `~` work without a prefix. Those characters also start ordinary
/// text (quotes, prices, strikethrough), so callers allow it only where nobody writes such text.
pub fn parse_command_with_options(
    body: &str,
    prefixes: &[String],
    no_prefix: bool,
    bare_sigil: bool,
) -> Result<ParsedCommand, SkipReason> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(SkipReason::EmptyBody);
    }

    let mut sorted: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    sorted.sort_by(|a, b| b.len().cmp(&a.len()));

    if let Some(matched_prefix) = sorted
        .into_iter()
        .find(|p| !p.is_empty() && trimmed.starts_with(p))
    {
        let rest = trimmed[matched_prefix.len()..].trim();
        if let Some(sigil) = parse_sigil_command(rest, matched_prefix.to_owned(), true) {
            return Ok(sigil);
        }
        let mut split = rest.split_whitespace();
        let Some(cmd_raw) = split.next() else {
            return Err(SkipReason::EmptyBody);
        };
        let after_cmd = rest[cmd_raw.len()..].trim();
        return Ok(ParsedCommand {
            prefix: matched_prefix.to_owned(),
            command: cmd_raw.to_ascii_lowercase(),
            args: split.map(str::to_owned).collect(),
            query: after_cmd.to_owned(),
            used_prefix: true,
        });
    }

    if bare_sigil
        && let Some(sigil) = parse_sigil_command(trimmed, String::new(), false)
    {
        return Ok(sigil);
    }

    if !no_prefix {
        return Err(SkipReason::NoMatchingPrefix);
    }

    let mut split = trimmed.split_whitespace();
    let Some(cmd_raw) = split.next() else {
        return Err(SkipReason::EmptyBody);
    };
    if cmd_raw.len() > MAX_BARE_CMD_LEN
        || !cmd_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SkipReason::NoMatchingPrefix);
    }

    let after_cmd = trimmed[cmd_raw.len()..].trim();
    Ok(ParsedCommand {
        prefix: String::new(),
        command: cmd_raw.to_ascii_lowercase(),
        args: split.map(str::to_owned).collect(),
        query: after_cmd.to_owned(),
        used_prefix: false,
    })
}
