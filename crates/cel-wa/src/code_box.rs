//! A box of coloured code, like the ones in answers of WhatsApp's own AI.
//!
//! Such boxes are not meant for ordinary accounts, so some phones may show nothing. The field names
//! inside `unified_response` were learned from @itsliaaa/baileys. That project also adds a made-up
//! signature and says the message comes from Meta AI. This one does neither.

use serde_json::json;
use whatsapp_rust::waproto::whatsapp as wa;
use wa::ai_rich_response_code_metadata::{AIRichResponseCodeBlock, AIRichResponseCodeHighlightType as Colour};
use waproto::protobuf::MessageField;

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
    "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
];

fn colour_name(colour: Colour) -> &'static str {
    match colour {
        Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_KEYWORD => "KEYWORD",
        Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_METHOD => "METHOD",
        Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_STRING => "STRING",
        Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_NUMBER => "NUMBER",
        Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_COMMENT => "COMMENT",
        _ => "DEFAULT",
    }
}

/// Length of the string or character that `code` starts with.
fn literal(code: &str) -> Option<usize> {
    if let Some(raw) = code.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        let text = raw[hashes..].strip_prefix('"')?;
        let close = format!("\"{}", "#".repeat(hashes));
        return Some(2 + hashes + text.find(&close).map_or(text.len(), |at| at + close.len()));
    }
    let quote = code.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let mut escaped = false;
    for (at, ch) in code.char_indices().skip(1) {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            _ if ch == quote => return Some(at + 1),
            // A lifetime such as `'a`, not a character.
            _ if quote == '\'' && at > 1 && !code[1..].starts_with('\\') => return None,
            _ => {}
        }
    }
    (quote == '"').then_some(code.len())
}

/// Cuts Rust code into coloured pieces. Joined together they are the code again.
fn colour(code: &str) -> Vec<(Colour, String)> {
    let mut pieces: Vec<(Colour, String)> = Vec::new();
    let mut rest = code;
    while let Some(first) = rest.chars().next() {
        let word = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
        let (colour, len) = if rest.starts_with("//") {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_COMMENT, rest.find('\n').unwrap_or(rest.len()))
        } else if rest.starts_with("/*") {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_COMMENT, rest.find("*/").map_or(rest.len(), |at| at + 2))
        } else if let Some(len) = literal(rest) {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_STRING, len)
        } else if first.is_ascii_digit() {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_NUMBER, word)
        } else if word > 0 && KEYWORDS.contains(&&rest[..word]) {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_KEYWORD, word)
        } else if word > 0 && rest[word..].starts_with(['(', '!']) && !rest[word..].starts_with("!=") {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_METHOD, word)
        } else {
            (Colour::AI_RICH_RESPONSE_CODE_HIGHLIGHT_DEFAULT, word.max(first.len_utf8()))
        };
        match pieces.last_mut() {
            Some((last, text)) if *last == colour => text.push_str(&rest[..len]),
            _ => pieces.push((colour, rest[..len].to_owned())),
        }
        rest = &rest[len..];
    }
    pieces
}

pub(crate) fn message(title: &str, language: &str, code: &str) -> wa::Message {
    let pieces = colour(code);
    let section = |primitive| json!({"view_model": {"primitive": primitive, "__typename": "GenAISingleLayoutViewModel"}});
    let blocks: Vec<_> =
        pieces.iter().map(|(colour, text)| json!({"content": text, "type": colour_name(*colour)})).collect();
    let id = rand::random::<u128>();
    let unified = json!({
        "response_id": format!("{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}",
            (id >> 96) as u32, (id >> 80) as u16, (id >> 64) as u16 & 0xfff, (id >> 48) as u16 & 0xfff, id as u64 & 0xffff_ffff_ffff),
        "sections": [
            section(json!({"text": title, "inline_entities": [], "__typename": "GenAIMarkdownTextUXPrimitive"})),
            section(json!({"language": language, "code_blocks": blocks, "__typename": "GenAICodeUXPrimitive"})),
        ],
    });

    let mut metadata = wa::AIRichResponseCodeMetadata::default().with_code_language(language);
    metadata.code_blocks = pieces
        .into_iter()
        .map(|(colour, text)| AIRichResponseCodeBlock::default().with_highlight_type(colour).with_code_content(text))
        .collect();
    let heading = wa::AIRichResponseSubMessage::default()
        .with_message_type(wa::AIRichResponseSubMessageType::AI_RICH_RESPONSE_TEXT)
        .with_message_text(title);
    let mut body = wa::AIRichResponseSubMessage::default()
        .with_message_type(wa::AIRichResponseSubMessageType::AI_RICH_RESPONSE_CODE);
    body.code_metadata = MessageField::some(metadata);

    let mut rich = wa::AIRichResponseMessage::default()
        .with_message_type(wa::AIRichResponseMessageType::AI_RICH_RESPONSE_TYPE_STANDARD);
    rich.submessages = vec![heading, body];
    rich.unified_response =
        MessageField::some(wa::AIRichResponseUnifiedResponse::default().with_data(unified.to_string().into_bytes()));

    let mut inner = wa::Message::default();
    inner.rich_response_message = MessageField::some(rich);
    let mut wrapper = wa::message::FutureProofMessage::default();
    wrapper.message = MessageField::some(inner);
    let mut message = wa::Message::default();
    message.bot_forwarded_message = MessageField::some(wrapper);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_rust_without_losing_a_character() {
        let code = "/// Doc\npub fn a<'x>(s: &'x str) -> char { let n = 0x1f; /* é */ s.len(); println!(\"a \\\" {n}\"); r#\"b \"c\"#; '\\''; 'é' }";
        let pieces = colour(code);
        assert_eq!(pieces.iter().map(|(_, t)| t.as_str()).collect::<String>(), code);
        let found: Vec<_> = pieces.iter().map(|(c, t)| (colour_name(*c), t.as_str())).collect();
        for piece in [
            ("COMMENT", "/// Doc"), ("KEYWORD", "pub"), ("NUMBER", "0x1f"), ("COMMENT", "/* é */"), ("METHOD", "len"),
            ("METHOD", "println"), ("STRING", "\"a \\\" {n}\""), ("STRING", "r#\"b \"c\"#"), ("STRING", "'\\''"), ("STRING", "'é'"),
        ] {
            assert!(found.contains(&piece), "{piece:?} tidak ada di {found:?}");
        }
        assert!(!found.iter().any(|(c, t)| *c == "STRING" && t.contains("'x")));
    }

    #[test]
    fn broken_code_still_ends() {
        for code in ["", "\"", "'", "r#\"", "/*", "'a", "é'\\"] {
            assert_eq!(colour(code).into_iter().map(|(_, t)| t).collect::<String>(), code);
        }
    }

    #[test]
    fn both_forms_of_the_box_hold_the_code() {
        let sent = message("judul", "rust", "fn a() {}");
        let rich = &sent.bot_forwarded_message.message.rich_response_message;
        assert_eq!(rich.submessages[0].message_text.as_deref(), Some("judul"));
        let blocks = &rich.submessages[1].code_metadata.code_blocks;
        assert_eq!(blocks.iter().filter_map(|b| b.code_content.as_deref()).collect::<String>(), "fn a() {}");
        let unified: serde_json::Value = serde_json::from_slice(rich.unified_response.data.as_ref().unwrap()).unwrap();
        assert_eq!(unified["sections"][1]["view_model"]["primitive"]["code_blocks"][0]["type"], "KEYWORD");
        assert_eq!(unified["response_id"].as_str().unwrap().len(), 36);
    }
}
