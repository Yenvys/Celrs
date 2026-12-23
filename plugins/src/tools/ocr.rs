use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "ocr",
    aliases = ["ocr", "totext", "imagetotext"],
    category = "tools",
    usage = "(kirim/reply foto)",
    description = "Ekstrak teks dari gambar menggunakan Tesseract OCR lokal (ind+eng)"
)]
fn handle_ocr(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    if !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &ctx.command,
            &[&format!("{} (reply/kirim foto bertulisan)", ctx.command)],
            &["Menggunakan _tesseract-ocr_ lokal (bahasa Indonesia & Inggris)."],
            "OCR Image to Text",
        ));
    }
    let _ = ctx.react("⏳");
    match ctx.actions.ocr_image() {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("OCR gagal: {err}")))
        }
    }
}
