use super::{reply_chunked, run_command_with_timeout};
use cel_core::messages;
use cel_plugin_api::{BotResult, PluginContext, cel_plugin};
use std::process::Command;
use std::time::Duration;

const EVAL_TIMEOUT: Duration = Duration::from_secs(15);

const NODE_HARNESS: &str = r#"
const util = require('node:util');
const ctx = {
  bot: process.env.CEL_BOT || '',
  mode: process.env.CEL_MODE || '',
  uptimeSecs: Number(process.env.CEL_UPTIME || 0),
  prefix: process.env.CEL_PREFIX || '.',
  chat: process.env.CEL_CHAT || '',
  sender: process.env.CEL_SENDER || '',
  quoted: process.env.CEL_QUOTED || '',
  plugins: Number(process.env.CEL_PLUGINS || 0),
};
(async () => {
  const code = process.env.CEL_CODE || '';
  let result;
  try {
    result = await eval(code);
  } catch {
    result = await eval(`(async () => { ${code} })()`);
  }
  if (typeof result !== 'undefined') {
    process.stdout.write(
      typeof result === 'string'
        ? result
        : util.inspect(result, { depth: null, maxArrayLength: null, maxStringLength: null })
    );
  }
})().catch((err) => {
  process.stderr.write(util.inspect(err, { depth: null }));
  process.exit(1);
});
"#;

fn has_bin(name: &str) -> bool {
    let checker = if cfg!(windows) { "where" } else { "which" };
    Command::new(checker)
        .arg(name)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cel_plugin(
    name = ">",
    aliases = [">", "eval", "ev"],
    category = "owner",
    description = "Evaluasi ekspresi/skrip JS (node) atau Python dengan output penuh",
    usage = "<kode>",
    owner_only = true
)]
fn handle_eval(ctx: &PluginContext) -> BotResult<()> {
    let code = ctx.query.trim();
    if code.is_empty() {
        return ctx.reply(messages::format_usage(
            &ctx.prefix,
            &format!("{} <kode>", ctx.command),
            &[
                &format!("{} 1 + 1", ctx.command),
                &format!("{} ctx", ctx.command),
            ],
            &["Menjalankan ekspresi JS via Node.js (atau fallback Python) dengan output utuh tanpa potong."],
            "Owner Code Evaluator",
        ));
    }

    let mut command = if has_bin("node") {
        let mut c = Command::new("node");
        c.args(["-e", NODE_HARNESS]);
        c
    } else if has_bin("python3") || has_bin("python") {
        let py = if has_bin("python3") { "python3" } else { "python" };
        let mut c = Command::new(py);
        c.args(["-c", code]);
        c
    } else {
        return ctx.reply(messages::warn(
            "Runtime `node` atau `python` tidak ditemukan di host untuk `.eval`.",
        ));
    };

    let quoted_body = ctx
        .msg
        .quoted
        .as_ref()
        .map(|q| q.body.as_str())
        .unwrap_or("");
    command
        .env("CEL_CODE", code)
        .env("CEL_BOT", ctx.actions.bot_name())
        .env("CEL_MODE", ctx.actions.current_mode().as_str())
        .env("CEL_UPTIME", ctx.actions.uptime_secs().to_string())
        .env("CEL_PREFIX", &ctx.prefix)
        .env("CEL_CHAT", &ctx.msg.caller.chat_jid)
        .env("CEL_SENDER", &ctx.msg.caller.sender_num)
        .env("CEL_QUOTED", quoted_body)
        .env("CEL_PLUGINS", ctx.plugins.len().to_string());

    let (stdout_buf, stderr_buf, _, timed_out) = run_command_with_timeout(command, EVAL_TIMEOUT)?;
    if timed_out {
        return ctx.reply(messages::warn(
            "Eksekusi `.eval` dihentikan karena melebihi batas waktu 15 detik.",
        ));
    }

    let stdout = String::from_utf8_lossy(&stdout_buf);
    let stderr = String::from_utf8_lossy(&stderr_buf);
    let mut output = String::new();
    if !stdout.is_empty() {
        output.push_str(stdout.trim_end());
    }
    if !stderr.is_empty() {
        if !output.is_empty() {
            output.push_str("\n--- stderr ---\n");
        }
        output.push_str(stderr.trim_end());
    }
    if output.is_empty() {
        output = "undefined".to_owned();
    }

    reply_chunked(ctx, &output, false)
}
