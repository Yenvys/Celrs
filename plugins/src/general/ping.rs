use cel_plugin_api::{BotResult, PluginContext, cel_plugin};

#[cel_plugin(
    name = "ping",
    aliases = ["ping", "p", "status"],
    category = "general",
    description = "Cek latensi respon lokal dan ping ke server WhatsApp"
)]
fn handle_ping(ctx: &PluginContext) -> BotResult<()> {
    let resp_ms = ctx
        .msg
        .received_at
        .map(|t| t.elapsed().as_secs_f64() * 1000.0);

    let wa_status = match ctx.actions.ping_wa_ms() {
        Ok(ms) => format!("{ms:.1} ms"),
        Err(err) => format!("error ({err})"),
    };

    let resp_line = match resp_ms {
        Some(ms) => format!("{ms:.2} ms"),
        None => "-".to_owned(),
    };

    ctx.reply(format!(
        "♯ *PONG!* ⚡\n\
         > *Respon:* {resp_line}\n\
         > *Server WA:* {wa_status}"
    ))
}
