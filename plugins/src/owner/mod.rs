use cel_plugin_api::BotResult;
use cel_plugin_api::PluginContext;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub mod clearsession;
pub mod defender;
pub mod eval;
pub mod exec;
pub mod fm;
pub mod mode;
pub mod prefix;
pub mod restart;
pub mod rfr;
pub mod spyrvo;
pub mod vps;

const CHUNK_CHARS: usize = 3900;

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

pub fn run_command_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> std::io::Result<(Vec<u8>, Vec<u8>, Option<std::process::ExitStatus>, bool)> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdout_handle = child.stdout.take();
    let mut stderr_handle = child.stderr.take();
    let started = Instant::now();
    let mut timed_out = false;

    let (stdout_buf, stderr_buf, status) = std::thread::scope(|scope| {
        let out_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut out) = stdout_handle {
                let _ = out.read_to_end(&mut buf);
            }
            buf
        });
        let err_t = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut err) = stderr_handle {
                let _ = err.read_to_end(&mut buf);
            }
            buf
        });

        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Some(st);
            }
            if started.elapsed() >= timeout {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        Ok::<_, std::io::Error>((
            out_t.join().unwrap_or_default(),
            err_t.join().unwrap_or_default(),
            status,
        ))
    })?;

    Ok((stdout_buf, stderr_buf, status, timed_out))
}
