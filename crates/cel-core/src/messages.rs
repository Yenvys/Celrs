fn quote_lines(msg: &str) -> String {
    let lines: Vec<String> = msg
        .lines()
        .map(|l| {
            let trimmed = l.trim_start();
            if trimmed.starts_with('>') {
                l.to_owned()
            } else {
                format!("> {l}")
            }
        })
        .collect();
    if lines.is_empty() {
        "> -".to_owned()
    } else {
        lines.join("\n")
    }
}

pub fn ok(msg: &str) -> String {
    format!("✅ *BERHASIL*\n{}", quote_lines(msg))
}

pub fn warn(msg: &str) -> String {
    format!("⚠️ *PERINGATAN*\n{}", quote_lines(msg))
}

pub fn error(msg: &str) -> String {
    format!("❌ *GAGAL*\n{}", quote_lines(msg))
}

pub fn section(title: &str, body_lines: &[String]) -> String {
    if body_lines.is_empty() {
        format!("♯ *{title}*")
    } else {
        format!("♯ *{title}*\n{}", body_lines.join("\n"))
    }
}

pub fn format_usage(
    prefix: &str,
    cmd_usage: &str,
    examples: &[&str],
    notes: &[&str],
    title: &str,
) -> String {
    let mut lines = vec![
        "♯ *FORMAT PENGGUNAAN*".to_owned(),
        format!("_{title}_"),
        String::new(),
        format!("> *Perintah:* _{prefix}{cmd_usage}_"),
    ];
    if !examples.is_empty() {
        lines.push("> *Contoh:*".to_owned());
        for ex in examples {
            lines.push(format!("> • _{prefix}{ex}_"));
        }
    }
    if !notes.is_empty() {
        lines.push("> *Catatan:*".to_owned());
        for note in notes {
            lines.push(format!("> • {note}"));
        }
    }
    lines.join("\n")
}
