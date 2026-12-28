use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, PluginContext, QuotedMessage, cel_plugin};

/// Text after `-i`, or nothing when the message does not set an instruction.
fn instruction_option(query: &str) -> Option<&str> {
    let rest = query.strip_prefix("-i")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn with_quoted(question: &str, quoted: Option<&QuotedMessage>) -> String {
    match quoted.map(|q| q.body.trim()).filter(|body| !body.is_empty()) {
        Some(body) if question.is_empty() => body.to_owned(),
        Some(body) => format!("Pesan yang gw balas:\n\"\"\"\n{body}\n\"\"\"\n\n{question}"),
        None => question.to_owned(),
    }
}

fn usage(ctx: &PluginContext) -> BotResult<()> {
    let cmd = &ctx.command;
    ctx.reply(messages::format_usage(
        &ctx.prefix,
        &format!("{cmd} <pertanyaan> (bisa kirim/reply foto atau file)"),
        &[
            &format!("{cmd} kenapa langit warnanya biru?"),
            &format!("{cmd} rangkum ini (reply pesan, foto, PDF, video, atau voice note)"),
            &format!("{cmd} -i jawab kayak bajak laut | siapa kamu?"),
            &format!("{cmd} reset"),
        ],
        &[
            "Obrolan tiap orang di tiap chat diingat sampai 1 jam setelah pesan terakhir. _reset_ untuk mulai dari awal.",
            "_-i_ memasang instruksi yang dipakai terus sampai _reset_, sekaligus memulai obrolan baru.",
            "Foto atau file terakhir ikut diingat, maksimal 20 MB.",
            "Pertanyaan, pesan yang di-reply, dan file-nya dikirim ke Google, jangan untuk hal rahasia.",
        ],
        "Tanya Gemini",
    ))
}

#[cel_plugin(
    name = "gemini",
    aliases = ["gemini", "ai", "gmn"],
    category = "tools",
    usage = "<pertanyaan> | -i <instruksi> | reset",
    description = "Ngobrol dengan Gemini, bisa baca foto dan file"
)]
fn handle_gemini(ctx: &PluginContext) -> BotResult<()> {
    let caller = &ctx.msg.caller;
    let who = if caller.sender_num.is_empty() { &caller.sender_jid } else { &caller.sender_num };
    let mut question = ctx.query.trim();

    if question.eq_ignore_ascii_case("reset") {
        ctx.actions.reset_gemini(who, "")?;
        return ctx.reply(messages::ok("Obrolan Gemini dimulai dari awal."));
    }

    let quoted = ctx.msg.quoted.as_ref();
    let has_media = ctx.msg.has_media || quoted.is_some_and(|q| q.has_media);

    if let Some(rest) = instruction_option(question) {
        let (instruction, asked) = rest.split_once('|').unwrap_or((rest, ""));
        if instruction.trim().is_empty() {
            return usage(ctx);
        }
        ctx.actions.reset_gemini(who, instruction.trim())?;
        question = asked.trim();
        if question.is_empty() && !has_media {
            return ctx.reply(messages::ok("Instruksi dipasang dan obrolan dimulai dari awal."));
        }
    }

    if question.is_empty() && has_media {
        question = "Jelaskan isi kiriman ini.";
    }
    let question = with_quoted(question, quoted);
    if question.is_empty() {
        return usage(ctx);
    }

    let _ = ctx.react("⏳");
    match ctx.actions.ask_gemini(who, &question, has_media) {
        Ok(answer) => {
            let _ = ctx.react("✅");
            ctx.reply(format!("♯ *GEMINI*\n\n{answer}"))
        }
        Err(err) => {
            let _ = ctx.react("❌");
            let why = match err {
                BotError::PluginExec(why) => why,
                other => other.to_string(),
            };
            ctx.reply(messages::error(&why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_separate_i_sets_an_instruction() {
        assert_eq!(instruction_option("-i singkat | halo"), Some("singkat | halo"));
        assert_eq!(instruction_option("-i"), Some(""));
        assert_eq!(instruction_option("-info apa?"), None);
        assert_eq!(instruction_option("apa itu -i"), None);
    }

    #[test]
    fn quoted_text_joins_the_question() {
        let quoted = QuotedMessage { body: "bumi datar".to_owned(), ..Default::default() };
        assert_eq!(with_quoted("", Some(&quoted)), "bumi datar");
        let both = with_quoted("bener gak?", Some(&quoted));
        assert!(both.contains("bumi datar") && both.ends_with("bener gak?"));
        assert_eq!(with_quoted("halo", Some(&QuotedMessage::default())), "halo");
    }
}
