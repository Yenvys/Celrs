use cel_types::{
    BotMode, BotResult, DefenseConfig, DefenseStatus, DownloadTarget, IncomingMessage, PluginMeta,
    QuotedMessage, YoutubeFormat,
};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct RuntimeSnapshot {
    pub wa_db_bytes: Option<u64>,
    pub no_prefix: bool,
    pub typo_suggest: bool,
    pub anti_call: bool,
    pub auto_read: bool,
    pub spyrvo_global: bool,
    pub defense_active: bool,
    pub defense_blocked: u64,
}

pub trait BotActions: Send + Sync {
    fn send_text(&self, chat_jid: &str, text: &str) -> BotResult<()>;
    fn reply_text(&self, text: &str) -> BotResult<()>;
    fn react(&self, emoji: &str) -> BotResult<()>;
    fn bot_name(&self) -> &str;
    fn current_mode(&self) -> BotMode;
    fn set_mode(&self, mode: BotMode) -> BotResult<()>;
    fn prefix_config(&self) -> (Vec<String>, bool) {
        (vec![".".to_owned()], false)
    }
    fn set_prefix_config(
        &self,
        _prefixes: Option<Vec<String>>,
        _no_prefix: Option<bool>,
    ) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan prefix tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn request_restart(&self);
    fn uptime_secs(&self) -> u64;
    fn rss_kb(&self) -> Option<u64> {
        None
    }
    fn ping_wa_ms(&self) -> BotResult<f64> {
        Err(cel_types::BotError::WhatsApp(
            "ping WhatsApp tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn runtime_snapshot(&self) -> RuntimeSnapshot {
        RuntimeSnapshot::default()
    }
    fn clean_sessions(&self) -> BotResult<u64> {
        Err(cel_types::BotError::Store(
            "pembersihan sesi tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn extract_view_once(&self) -> BotResult<()> {
        Err(cel_types::BotError::WhatsApp(
            "ekstrak view-once tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn set_spyrvo_global(&self, _enabled: bool) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan spyrvo tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn spyrvo_target(&self) -> String {
        "PC Owner (default)".to_owned()
    }
    fn set_spyrvo_target(&self, _target: Option<String>) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan target spyrvo tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn defense_status(&self) -> DefenseStatus {
        DefenseStatus::default()
    }
    fn set_defense_config(&self, _next: DefenseConfig) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan defender tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn download_and_send(&self, _target: DownloadTarget) -> BotResult<()> {
        Err(cel_types::BotError::Download(
            "downloader tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn fetch_url(&self, _request: &str) -> BotResult<()> {
        Err(cel_types::BotError::Download(
            "fitur fetch URL tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn yt_search_and_send(&self, _query: &str, _default_format: YoutubeFormat) -> BotResult<()> {
        Err(cel_types::BotError::Download(
            "pencarian YouTube tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn play_audio(&self, _query: &str, _with_info_card: bool) -> BotResult<()> {
        Err(cel_types::BotError::Download(
            "pemutar musik tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn tagall_group(&self, _message: &str) -> BotResult<()> {
        Err(cel_types::BotError::WhatsApp(
            "tagall grup tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn convert_media(&self, _format: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "konversi media tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn upscale_image(&self, _scale: u8) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "upscale gambar tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn capture_web(&self, _request: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "foto situs tidak tersedia di konteks ini".to_owned(),
        ))
    }
    /// `who` keeps the conversations of different people in one chat apart. `with_media` adds the sent
    /// or quoted file to the question.
    fn ask_gemini(&self, _who: &str, _question: &str, _with_media: bool) -> BotResult<String> {
        Err(cel_types::BotError::PluginExec(
            "Gemini tidak tersedia di konteks ini".to_owned(),
        ))
    }
    /// Starts a new conversation that follows `instruction`, which may be empty.
    fn reset_gemini(&self, _who: &str, _instruction: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "Gemini tidak tersedia di konteks ini".to_owned(),
        ))
    }
    /// Runs a setting of `.claude`, or asks Claude and sends the answer with the files it made.
    fn ask_claude(&self, _request: &str, _quoted: Option<&QuotedMessage>) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "Claude tidak tersedia di konteks ini".to_owned(),
        ))
    }
    /// Tries a claude.ai login cookie, and saves it when it works.
    fn set_claude_cookie(&self, _raw: &str) -> BotResult<String> {
        Err(cel_types::BotError::PluginExec(
            "Claude tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn search_photo(&self, _query: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "Google Lens tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn ocr_image(&self) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "OCR tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn make_sticker(&self, _opts: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "pembuatan stiker tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn crop_media(&self, _opts: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "crop media tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn make_sticker_audio(&self, _args: &str) -> BotResult<Option<String>> {
        Err(cel_types::BotError::PluginExec(
            "stiker audio tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn make_quote_chat(&self, _text: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "quote chat stiker tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn make_sticker_meme(&self, _text: &str) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "stiker meme tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn send_local_file(&self, _path: &str, _caption: Option<&str>) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "pengiriman file lokal tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn save_quoted_media(&self, _dest_path: &str) -> BotResult<(String, usize)> {
        Err(cel_types::BotError::PluginExec(
            "penyimpanan media ke host tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn vps_watch_enabled(&self) -> bool {
        false
    }
    fn set_vps_watch(&self, _enabled: bool) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan watchdog VPS tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn claude_watch_enabled(&self) -> bool {
        false
    }
    fn set_claude_watch(&self, _enabled: bool) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan watcher Claude tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn claude_watch_target(&self) -> String {
        "PC Owner (default)".to_owned()
    }
    fn set_claude_watch_target(&self, _target: Option<String>) -> BotResult<()> {
        Err(cel_types::BotError::Store(
            "pengaturan target watcher Claude tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn claude_watch_threads_status(&self) -> &'static str {
        "AKTIF"
    }
    fn claude_watch_x_status(&self) -> &'static str {
        "OFF"
    }
    /// Deletes the message of the command for everyone.
    fn delete_command(&self) -> BotResult<()> {
        Err(cel_types::BotError::PluginExec(
            "hapus pesan tidak tersedia di konteks ini".to_owned(),
        ))
    }
    /// Tries a login for X (`is_x`) or Threads, and saves it when it works.
    fn set_rfr_login(&self, _is_x: bool, _raw: &str) -> BotResult<String> {
        Err(cel_types::BotError::PluginExec(
            "pengaturan login RFR tidak tersedia di konteks ini".to_owned(),
        ))
    }
    fn claude_watch_check(&self) -> String {
        "Diagnostik RFR tidak tersedia di konteks ini.".to_owned()
    }
    fn spawn_background(&self, work: Box<dyn FnOnce() + Send>) {
        std::thread::spawn(work);
    }
}

pub struct PluginContext {
    pub msg: IncomingMessage,
    pub prefix: String,
    pub command: String,
    pub args: Vec<String>,
    pub query: String,
    pub plugins: Vec<PluginMeta>,
    pub actions: Arc<dyn BotActions>,
}

impl PluginContext {
    pub fn reply(&self, text: impl AsRef<str>) -> BotResult<()> {
        self.actions.reply_text(text.as_ref())
    }

    pub fn react(&self, emoji: impl AsRef<str>) -> BotResult<()> {
        self.actions.react(emoji.as_ref())
    }
}
