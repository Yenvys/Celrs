pub use cel_core::run_command_with_timeout;
use cel_plugin_api::BotResult;
use cel_plugin_api::PluginContext;

pub mod clearsession;
pub mod defender;
pub mod eval;
pub mod exec;
pub mod fm;
pub mod git;
pub mod mode;
pub mod prefix;
pub mod restart;
pub mod rfr;
pub mod spyrvo;
pub mod vps;

const CHUNK_CHARS: usize = 60_000;

pub fn reply_chunked(ctx: &PluginContext, text: &str, code_block: bool) -> BotResult<()> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return ctx.reply(if code_block { "```\n(kosong)\n```" } else { "(kosong)" });
    }
    for chunk in chars.chunks(CHUNK_CHARS) {
        let part: String = chunk.iter().collect();
        if code_block {
            ctx.reply(format!("```\n{part}\n```"))?;
        } else {
            ctx.reply(part)?;
        }
    }
    Ok(())
}
