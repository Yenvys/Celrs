use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

fn parse_scale(args: &[String]) -> u8 {
    match args
        .first()
        .map(|s| s.trim().trim_start_matches('-').to_ascii_lowercase())
        .as_deref()
    {
        Some("4" | "4x" | "ultra" | "high") => 4,
        _ => 2,
    }
}

#[cel_plugin(
    name = "hd",
    aliases = ["hd", "hdimg", "upscale", "remini", "enhance"],
    category = "tools",
    usage = "[2x|4x] (kirim/reply foto)",
    description = "Tingkatkan resolusi & ketajaman foto (iLoveIMG / Lanczos HD)"
)]
fn handle_hd(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} [2x|4x]", ctx.command),
            &[
                &format!("{} (upscale 2x default)", ctx.command),
                &format!("{} 4x (upscale 4x Ultra HD)", ctx.command),
            ],
            &[
                "Kirim foto dengan caption perintah atau reply foto yang ingin diperjelas.",
                "Foto dikirim ke server iLoveIMG, jangan untuk foto rahasia.",
            ],
            "Image Upscaler & HD Enhancer",
        ));
    }

    let scale = parse_scale(&ctx.args);
    let _ = ctx.react("⏳");
    match ctx.actions.upscale_image(scale) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("Upscale gagal: {err}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_scale;

    #[test]
    fn defaults_2x_and_accepts_4x() {
        assert_eq!(parse_scale(&[]), 2);
        assert_eq!(parse_scale(&["4x".to_owned()]), 4);
        assert_eq!(parse_scale(&["ultra".to_owned()]), 4);
    }
}
