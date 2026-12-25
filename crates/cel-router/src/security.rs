//! Inbound anti-bug, virtex, and invisible-character scanner.

use cel_types::SecurityThreat;

pub const MAX_BODY_CHARS: usize = 60_000;
const MAX_CR_CHARS: usize = 100;
const MAX_CONSECUTIVE_COMBINING: usize = 25;
const MAX_TOTAL_COMBINING: usize = 250;
const MAX_HIDDEN_MARKERS: usize = 24;
const MAX_CONSECUTIVE_CRASH_GLYPHS: usize = 60;
const MAX_TOTAL_CRASH_GLYPHS: usize = 250;
const MAX_KNOWN_VIRTEX_CHARS: usize = 40;

fn is_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{180E}'
            | '\u{034F}'
            | '\u{00AD}'
    )
}

fn is_variation_selector(c: char) -> bool {
    matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Emoji sequences are full of these, so only long runs of them are suspicious, not the total.
fn is_emoji_joiner(c: char) -> bool {
    matches!(c, '\u{200D}' | '\u{FE0F}')
}

/// Vowel marks sit on almost every letter of vocalized Arabic, so only stacked ones are suspicious.
fn is_arabic_vowel_mark(c: char) -> bool {
    matches!(c, '\u{0610}'..='\u{061A}' | '\u{064B}'..='\u{065F}')
}

fn is_blank_filler(c: char) -> bool {
    matches!(
        c,
        '\u{2800}' | '\u{3164}' | '\u{FFA0}' | '\u{115F}' | '\u{1160}'
    )
}

fn is_crash_script_glyph(c: char) -> bool {
    matches!(c, '\u{A980}'..='\u{A9DF}' | '\u{1780}'..='\u{17FF}')
}

fn is_known_virtex_char(c: char) -> bool {
    matches!(c, '\u{A9BD}' | '\u{A9BE}' | '\u{17C4}' | '\u{17DD}')
}

fn is_combining_or_crash_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0E31}'
            | '\u{0E34}'..='\u{0E3A}'
            | '\u{0E47}'..='\u{0E4E}'
            | '\u{17C9}'..='\u{17DD}'
            | '\u{A9B6}'..='\u{A9C0}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

pub fn scan_message(text: &str) -> Result<(), SecurityThreat> {
    scan_text_with_limit(text, MAX_BODY_CHARS)
}

pub fn scan_text_with_limit(text: &str, max_chars: usize) -> Result<(), SecurityThreat> {
    let mut char_count = 0usize;
    let mut cr_count = 0usize;
    let mut zero_run = 0usize;
    let mut vs_run = 0usize;
    let mut blank_run = 0usize;
    let mut hidden_total = 0usize;
    let mut combining_run = 0usize;
    let mut combining_total = 0usize;
    let mut crash_run = 0usize;
    let mut crash_total = 0usize;
    let mut known_virtex_total = 0usize;
    let mut in_flag_tag = false;
    let mut tag_len = 0usize;
    let mut prev_char: Option<char> = None;

    for c in text.chars() {
        char_count += 1;
        if char_count > max_chars {
            return Err(SecurityThreat::OversizedText);
        }

        if c == '\0' {
            return Err(SecurityThreat::ControlCharFlood);
        }
        if c == '\r' {
            cr_count += 1;
            if cr_count > MAX_CR_CHARS {
                return Err(SecurityThreat::ControlCharFlood);
            }
        } else if c.is_control() && !matches!(c, '\n' | '\t') {
            return Err(SecurityThreat::ControlCharFlood);
        }

        if matches!(c, '\u{E0020}'..='\u{E007F}') {
            if !in_flag_tag {
                if prev_char != Some('\u{1F3F4}') {
                    return Err(SecurityThreat::HiddenWatermark);
                }
                in_flag_tag = true;
                tag_len = 0;
            }
            if c == '\u{E007F}' {
                in_flag_tag = false;
            } else {
                tag_len += 1;
                if tag_len > 6 {
                    return Err(SecurityThreat::HiddenWatermark);
                }
            }
            prev_char = Some(c);
            continue;
        }
        in_flag_tag = false;

        if is_zero_width(c) {
            zero_run += 1;
            hidden_total += usize::from(!is_emoji_joiner(c));
            if zero_run >= 4 || hidden_total > MAX_HIDDEN_MARKERS {
                return Err(SecurityThreat::HiddenWatermark);
            }
        } else {
            zero_run = 0;
        }

        if is_variation_selector(c) {
            vs_run += 1;
            hidden_total += usize::from(!is_emoji_joiner(c));
            if vs_run >= 3 || hidden_total > MAX_HIDDEN_MARKERS {
                return Err(SecurityThreat::HiddenWatermark);
            }
        } else {
            vs_run = 0;
        }

        if is_blank_filler(c) {
            blank_run += 1;
            if blank_run >= 6 {
                return Err(SecurityThreat::HiddenWatermark);
            }
        } else {
            blank_run = 0;
        }

        if is_crash_script_glyph(c) {
            crash_run += 1;
            crash_total += 1;
            if crash_run >= MAX_CONSECUTIVE_CRASH_GLYPHS || crash_total >= MAX_TOTAL_CRASH_GLYPHS {
                return Err(SecurityThreat::CombiningFlood);
            }
        } else {
            crash_run = 0;
        }

        if is_known_virtex_char(c) {
            known_virtex_total += 1;
            if known_virtex_total >= MAX_KNOWN_VIRTEX_CHARS {
                return Err(SecurityThreat::CombiningFlood);
            }
        }

        if is_combining_or_crash_mark(c) {
            combining_run += 1;
            combining_total += usize::from(!is_arabic_vowel_mark(c));
            if combining_run > MAX_CONSECUTIVE_COMBINING || combining_total > MAX_TOTAL_COMBINING {
                return Err(SecurityThreat::CombiningFlood);
            }
        } else {
            combining_run = 0;
        }

        prev_char = Some(c);
    }

    Ok(())
}

pub fn sanitize_display_text(text: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_len));
    let mut prev_space = false;
    for c in text.chars() {
        if out.chars().count() >= max_len {
            break;
        }
        if c == '\0'
            || is_zero_width(c)
            || is_combining_or_crash_mark(c)
            || is_known_virtex_char(c)
        {
            continue;
        }
        if c == '\r' || c == '\n' || c == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if !c.is_control() {
            prev_space = c == ' ';
            out.push(c);
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_normal_text_and_valid_emoji() {
        assert!(scan_message(".ping").is_ok());
        assert!(scan_message("Halo 🇮🇩 👨‍👩‍👧‍👦 teks biasa").is_ok());
        assert!(scan_message(&"a".repeat(55_000)).is_ok());
    }

    #[test]
    fn allows_many_emoji_and_vocalized_arabic() {
        assert_eq!(scan_message(&"❤️ ".repeat(40)), Ok(()));
        assert_eq!(scan_message(&"👨‍👩‍👧‍👦 ".repeat(20)), Ok(()));
        let basmalah = "بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ ";
        assert_eq!(scan_message(&basmalah.repeat(40)), Ok(()));
    }

    #[test]
    fn blocks_scattered_watermarks_and_stacked_marks() {
        assert_eq!(scan_message(&"a\u{200B}".repeat(25)), Err(SecurityThreat::HiddenWatermark));
        assert_eq!(scan_message(&"\u{200D}".repeat(4)), Err(SecurityThreat::HiddenWatermark));
        assert_eq!(scan_message(&"\u{FE0F}".repeat(3)), Err(SecurityThreat::HiddenWatermark));
        let stacked = format!("ب{}", "\u{064E}".repeat(26));
        assert_eq!(scan_message(&stacked), Err(SecurityThreat::CombiningFlood));
    }

    #[test]
    fn blocks_oversized_null_zero_width_zalgo_and_virtex() {
        assert_eq!(scan_message(&"a".repeat(60_001)), Err(SecurityThreat::OversizedText));
        assert_eq!(scan_message("hi\0crash"), Err(SecurityThreat::ControlCharFlood));
        assert_eq!(
            scan_message(&"\u{200B}".repeat(5)),
            Err(SecurityThreat::HiddenWatermark)
        );
        let zalgo = format!("a{}", "\u{0301}".repeat(28));
        assert_eq!(scan_message(&zalgo), Err(SecurityThreat::CombiningFlood));
        let virtex = "\u{A9BE}".repeat(42);
        assert_eq!(scan_message(&virtex), Err(SecurityThreat::CombiningFlood));
    }

    #[test]
    fn sanitizes_toxic_display_strings() {
        let dirty = "Budi\0\u{200B}\u{A9BE}\nVirtex";
        assert_eq!(sanitize_display_text(dirty, 40), "Budi Virtex");
    }
}
