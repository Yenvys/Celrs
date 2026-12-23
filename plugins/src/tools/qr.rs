use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "qr",
    aliases = ["qr", "qrcode", "scanqr", "barcode"],
    category = "tools",
    usage = "[teks] (atau reply gambar QR/barcode)",
    description = "Buat QR/barcode dari teks atau scan QR/barcode dari gambar (lokal)"
)]
fn handle_qr(ctx: &PluginContext) -> BotResult<()> {
    let has_media = ctx.msg.has_media || ctx.msg.quoted.as_ref().is_some_and(|q| q.has_media);
    let as_barcode = ctx.command.eq_ignore_ascii_case("barcode");
    let text_arg = ctx.query.trim();

    if text_arg.is_empty() && !has_media {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <teks> | (reply gambar)", ctx.command),
            &[
                &format!("{} https://example.com (buat QR)", ctx.command),
                &format!("{} (reply foto QR/barcode untuk scan)", ctx.command),
                "barcode 1234567890 (buat Code128 barcode)",
            ],
            &["Memakai _qrencode_, _zbarimg_, dan _zint_ lokal."],
            "QR Code & Barcode Tool",
        ));
    }

    let _ = ctx.react("⏳");
    match ctx.actions.qr_tool(text_arg, as_barcode) {
        Ok(()) => {
            let _ = ctx.react("✅");
            Ok(())
        }
        Err(err) => {
            let _ = ctx.react("❌");
            ctx.reply(messages::error(&format!("QR/Barcode gagal: {err}")))
        }
    }
}
