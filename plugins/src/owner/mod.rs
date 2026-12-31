pub use cel_core::{kill_tree, own_group, run_command_with_timeout};
use cel_plugin_api::BotResult;
use cel_plugin_api::PluginContext;
use std::sync::atomic::{AtomicU64, Ordering};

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
const MAX_CHUNKS: usize = 5;

pub fn reply_chunked(ctx: &PluginContext, text: &str, code_block: bool) -> BotResult<()> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return ctx.reply(if code_block { "```\n(kosong)\n```" } else { "(kosong)" });
    }
    if chars.len() > CHUNK_CHARS * MAX_CHUNKS {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("cel_output_{}_{seq}.txt", std::process::id()));
        std::fs::write(&path, text)?;
        let sent = ctx
            .actions
            .send_local_file(&path.to_string_lossy(), Some("Output terlalu panjang, jadi dikirim sebagai file."));
        let _ = std::fs::remove_file(&path);
        return sent;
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

#[cfg(test)]
pub(crate) mod testing {
    use cel_plugin_api::{BotActions, BotMode, BotResult, Caller, IncomingMessage, PluginContext};
    use std::sync::{Arc, Mutex};

    /// Records what a command sends instead of sending it.
    #[derive(Default)]
    pub struct Recorder {
        pub replies: Mutex<Vec<String>>,
        /// Contents of the files that were sent.
        pub files: Mutex<Vec<Vec<u8>>>,
        /// Whether it is for X, and the text it was read from.
        pub logins: Mutex<Vec<(bool, String)>>,
        pub cookies: Mutex<Vec<String>>,
        pub deleted: Mutex<u32>,
    }

    impl BotActions for Recorder {
        fn send_text(&self, _chat_jid: &str, _text: &str) -> BotResult<()> {
            Ok(())
        }
        fn reply_text(&self, text: &str) -> BotResult<()> {
            self.replies.lock().unwrap().push(text.to_owned());
            Ok(())
        }
        fn react(&self, _emoji: &str) -> BotResult<()> {
            Ok(())
        }
        fn send_local_file(&self, path: &str, _caption: Option<&str>) -> BotResult<()> {
            self.files.lock().unwrap().push(std::fs::read(path)?);
            Ok(())
        }
        fn delete_command(&self) -> BotResult<()> {
            *self.deleted.lock().unwrap() += 1;
            Ok(())
        }
        fn set_claude_cookie(&self, raw: &str) -> BotResult<String> {
            self.cookies.lock().unwrap().push(raw.to_owned());
            Ok("terpasang".to_owned())
        }
        fn set_rfr_login(&self, is_x: bool, raw: &str) -> BotResult<String> {
            self.logins.lock().unwrap().push((is_x, raw.to_owned()));
            Ok("terpasang".to_owned())
        }
        fn bot_name(&self) -> &str {
            "CelRustTest"
        }
        fn current_mode(&self) -> BotMode {
            BotMode::SelfOnly
        }
        fn set_mode(&self, _mode: BotMode) -> BotResult<()> {
            Ok(())
        }
        fn request_restart(&self) {}
        fn uptime_secs(&self) -> u64 {
            0
        }
    }

    pub fn context(actions: &Arc<Recorder>, caller: Caller) -> PluginContext {
        PluginContext {
            msg: IncomingMessage { caller, ..Default::default() },
            prefix: "!".to_owned(),
            command: String::new(),
            args: Vec::new(),
            query: String::new(),
            plugins: Vec::new(),
            actions: actions.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use testing::{Recorder, context};

    #[test]
    fn very_long_output_is_sent_as_one_file() {
        let actions = std::sync::Arc::new(Recorder::default());
        let ctx = context(&actions, Default::default());
        reply_chunked(&ctx, &"a".repeat(CHUNK_CHARS * MAX_CHUNKS), true).unwrap();
        assert_eq!(actions.replies.lock().unwrap().len(), MAX_CHUNKS);
        assert!(actions.files.lock().unwrap().is_empty());

        let long = "é".repeat(CHUNK_CHARS * MAX_CHUNKS + 1);
        reply_chunked(&ctx, &long, true).unwrap();
        assert_eq!(actions.replies.lock().unwrap().len(), MAX_CHUNKS);
        assert_eq!(*actions.files.lock().unwrap(), [long.into_bytes()]);
    }
}
