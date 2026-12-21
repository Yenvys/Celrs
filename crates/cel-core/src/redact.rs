//! Log redaction for sensitive tokens, phone numbers, and oversized message bodies.

const MAX_LOG_CHARS: usize = 160;
const MASK: &str = "[redacted]";

pub fn redact_log(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_LOG_CHARS * 2));
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::from(c);
            let mut digits = 1usize;
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() || next == '-' || next == ' ' {
                    run.push(next);
                    if next.is_ascii_digit() {
                        digits += 1;
                    }
                    chars.next();
                } else {
                    break;
                }
            }
            if digits >= 6 {
                out.push_str(MASK);
            } else {
                out.push_str(&run);
            }
        } else if c.is_ascii_alphabetic() {
            let mut word = String::from(c);
            while let Some(&next) = chars.peek() {
                if next.is_ascii_alphanumeric() {
                    word.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            if word.len() >= 8 && word.bytes().any(|b| b.is_ascii_digit()) {
                out.push_str(MASK);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(c);
        }
    }

    if out.chars().count() > MAX_LOG_CHARS {
        let short: String = out.chars().take(MAX_LOG_CHARS - 1).collect();
        format!("{short}…")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_numbers_tokens_and_truncates_long_text() {
        assert!(!redact_log("kode ABCD12EF ok").contains("ABCD12EF"));
        assert!(!redact_log("nomor 0812-3456-7890").contains("7890"));
        assert_eq!(redact_log("halo dunia"), "halo dunia");
        assert!(redact_log(&"x".repeat(300)).chars().count() <= MAX_LOG_CHARS);
    }
}
