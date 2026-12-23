use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "exif",
    aliases = ["exif", "meta", "noexif", "rmexif"],
    category = "tools",
    usage = "(reply/kirim media)",
    description = "Lihat metadata/EXIF berkas atau hapus seluruh metadata (_noexif_)"
)]
fn handle_exif(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[
                "exif (lihat metadata/EXIF media)",
                "noexif (hapus semua metadata/EXIF media)",
            ],
            &["Menggunakan _ffprobe_ dan ffmpeg -map_metadata -1 lokal."],
            "EXIF Viewer & Remover",
        ));
    }

    let strip = matches!(
        ctx.command.to_ascii_lowercase().as_str(),
        "noexif" | "rmexif"
    ) || ctx
        .args
        .first()
        .is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "rm" | "del" | "strip" | "clean"));

    let _ = ctx.react("⏳");
    match ctx.actions.exif_tool(strip) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("EXIF gagal: {err}")))
        }
    }
}
