use thiserror::Error;

pub type BotResult<T> = std::result::Result<T, BotError>;

#[derive(Debug, Error)]
pub enum BotError {
    #[error("kesalahan I/O: {0}")]
    Io(#[from] std::io::Error),

    #[error("kesalahan JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("konfigurasi tidak valid: {0}")]
    Config(String),

    #[error("penyimpanan gagal: {0}")]
    Store(String),

    #[error("transport WhatsApp error: {0}")]
    WhatsApp(String),

    #[error("unduhan gagal: {0}")]
    Download(String),

    #[error("plugin '{plugin}' mengalami panic: {message}")]
    PluginPanic { plugin: &'static str, message: String },

    #[error("plugin gagal dieksekusi: {0}")]
    PluginExec(String),
}
