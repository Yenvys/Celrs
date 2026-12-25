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
  let body = code;
  try {
    // Compile only: running the code to find out would repeat its side effects.
    new (require('node:vm').Script)(code);
  } catch {
    body = `(async () => { ${code} })()`;
  }
  const result = await eval(body);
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

fn cached_runtime(name: &'static str, slot: &'static std::sync::OnceLock<Option<String>>) -> Option<&'static str> {
    slot.get_or_init(|| cel_core::find_binary(name, "")).as_deref()
}

fn eval_runtime() -> Option<(&'static str, &'static str)> {
    static NODE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    static PY3: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    static PY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if cached_runtime("node", &NODE).is_some() {
        return Some(("node", "-e"));
    }
    if cached_runtime("python3", &PY3).is_some() {
        return Some(("python3", "-c"));
    }
    if cached_runtime("python", &PY).is_some() {
        return Some(("python", "-c"));
    }
    None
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

    let mut command = match eval_runtime() {
        Some(("node", flag)) => {
            let mut c = Command::new("node");
            c.args([flag, NODE_HARNESS]);
            c
        }
        Some((py, flag)) => {
            let mut c = Command::new(py);
            c.args([flag, code]);
            c
        }
        None => {
            return ctx.reply(messages::warn(
                "Runtime _node_ atau _python_ tidak ditemukan di host untuk _.eval_.",
            ));
        }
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

    let (stdout_buf, stderr_buf, _, timed_out) = run_command_with_timeout(&mut command, EVAL_TIMEOUT)?;
    if timed_out {
        return ctx.reply(messages::warn(
            "Eksekusi _.eval_ dihentikan karena melebihi batas waktu 15 detik.",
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `None` when this machine has no Node.js.
    fn run_js(code: &str) -> Option<(String, String)> {
        if eval_runtime()?.0 != "node" {
            return None;
        }
        let mut command = Command::new("node");
        command.args(["-e", NODE_HARNESS]).env("CEL_CODE", code);
        let (stdout, stderr, _, _) = run_command_with_timeout(&mut command, EVAL_TIMEOUT).unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
        Some((text(stdout), text(stderr)))
    }

    #[test]
    fn failing_code_runs_only_once() {
        let Some((stdout, stderr)) = run_js("console.log('kirim'); JSON.parse('{')") else { return };
        assert_eq!(stdout.matches("kirim").count(), 1);
        assert!(stderr.contains("SyntaxError"));
    }

    #[test]
    fn code_with_await_or_return_still_runs() {
        let Some((stdout, _)) = run_js("const x = await Promise.resolve(41); return x + 1") else { return };
        assert_eq!(stdout, "42");
        assert_eq!(run_js("1 + 1").unwrap().0, "2");
        assert!(run_js("1 +").unwrap().1.contains("SyntaxError"));
    }
}
