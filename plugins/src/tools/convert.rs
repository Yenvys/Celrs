use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

fn build_convert_spec(command: &str, query: &str) -> Option<String> {
    let cmd = command.to_ascii_lowercase();
    let trimmed = query.trim();
    if matches!(cmd.as_str(), "convert" | "conv" | "convertio") {
        if trimmed.is_empty() {
            return None;
        }
        let mut tokens = trimmed.split_whitespace();
        let first = tokens.next()?;
        let rest: Vec<&str> = tokens.collect();
        if matches!(first.to_ascii_lowercase().as_str(), "-to" | "to") {
            let next = rest.first().copied()?;
            let tail = rest[1..].join(" ");
            return Some(if tail.is_empty() {
                next.to_owned()
            } else {
                format!("{next} {tail}")
            });
        }
        Some(trimmed.to_owned())
    } else if trimmed.is_empty() {
        Some(cmd)
    } else {
        Some(format!("{cmd} {trimmed}"))
    }
}

fn has_inline_url(spec: &str) -> bool {
    spec.split_whitespace()
        .any(|t| t.starts_with("http://") || t.starts_with("https://"))
}

fn spec_needs_media(spec: &str) -> bool {
    let head = spec
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('-')
        .to_ascii_lowercase();
    if matches!(head.as_str(), "quota" | "kuota" | "convertioquota") {
        return false;
    }
    !has_inline_url(spec)
}

#[cel_plugin(
    name = "convert",
    aliases = [
        "convert", "conv", "convertio", "topdf", "tomp3", "togif", "tovideo", "towav",
        "toogg", "tovn", "toimg", "tojpg", "towebp", "tosticker", "totxt", "tourl",
        "fotolive", "livephoto", "blur", "pixel", "8bit", "sketsa", "sketch", "gray",
        "invert", "mirror", "rotate", "compress", "kompres", "mute", "trim", "cut",
        "bass", "slow", "nightcore", "reverse",
        "duotone", "vintage", "sepia", "vignette", "noise", "grain", "glitch",
        "halftone", "cartoon", "oilpaint", "tiltshift", "colorsplash", "coloring",
        "circle", "rounded", "border", "resize", "pasfoto", "split", "iggrid",
        "collage", "merge", "ascii", "palette", "stego", "pdfimg", "pdfextract",
        "avif", "tiff", "ico"
    ],
    category = "tools",
    usage = "<opsi/format> (reply/kirim media)",
    description = "Konversi lengkap media, format khusus, efek foto/audio, preset resize, split/collage, ASCII, palette, stego & PDF"
)]
fn handle_convert(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media
        || ctx
            .msg
            .quoted
            .as_ref()
            .is_some_and(|q| q.has_media || q.is_album);
    let Some(spec) = build_convert_spec(&ctx.command, &ctx.query) else {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <opsi/format>", ctx.command),
            &[
                &format!("{} -toimg | -tomp3 | -avif | -ico | -tiff", ctx.command),
                &format!("{} -compress 100kb | -resize pasfoto3x4", ctx.command),
                &format!("{} -split 3x3 | -collage (reply album)", ctx.command),
                &format!("{} -duotone | -glitch | -circle | -border 24", ctx.command),
                &format!("{} -ascii | -palette | -stego encode rahasia", ctx.command),
                &format!("{} -pdfimg | -topdf https://example.com", ctx.command),
            ],
            &[
                "*Media & Format:* _toimg_, _tojpg_, _towebp_, _tomp4_, _togif_, _avif_, _tiff_, _ico_, _heic_/_svg_/_psd_, _mute_, _trim_, _compress [kb/mb]_",
                "*Audio:* _tomp3_, _towav_, _toogg_, _tovn_, _bass_, _slow_, _nightcore_, _reverse_",
                "*Efek & Bentuk:* _blur_, _pixel_, _8bit_, _sketsa_, _gray_, _invert_, _mirror_, _rotate_, _duotone_, _vintage_, _vignette_, _noise_, _glitch_, _halftone_, _cartoon_, _oilpaint_, _tiltshift_, _colorsplash_, _coloring_, _circle_, _rounded_, _border_",
                "*Layout & Util:* _resize <WxH|preset>_, _split <CxR>_, _collage_, _ascii_, _palette_, _stego_, _pdfimg_, _pdfextract_, _topdf_, _totxt_, _tourl_",
                "*Privasi:* _topdf_, format dokumen (Convertio) dan _tourl_ mengirim file ke server luar, link _tourl_ bisa dibuka siapa saja. Jangan untuk file rahasia.",
            ],
            "Konversi Media, Efek & Utilitas Gambar",
        ));
    };

    if !has_media && spec_needs_media(&spec) {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <opsi/format>", ctx.command),
            &[
                &format!("{} {}", ctx.command, spec),
                &format!("{} -tourl", ctx.command),
            ],
            &["Kirim atau reply media/dokumen yang akan diproses terlebih dahulu."],
            "Media Target Tidak Ditemukan",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.convert_media(&spec) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Konversi gagal: {err}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_convert_spec, spec_needs_media};

    #[test]
    fn builds_specs_and_checks_media_requirements() {
        assert_eq!(build_convert_spec("tomp3", ""), Some("tomp3".to_owned()));
        assert_eq!(
            build_convert_spec("blur", "30 -doc"),
            Some("blur 30 -doc".to_owned())
        );
        assert_eq!(
            build_convert_spec("conv", "-to docx https://a.b/c.pdf"),
            Some("docx https://a.b/c.pdf".to_owned())
        );
        assert_eq!(build_convert_spec("convert", ""), None);
        assert!(!spec_needs_media("quota"));
        assert!(!spec_needs_media("pdf https://example.com"));
        assert!(spec_needs_media("blur 20"));
    }
}
