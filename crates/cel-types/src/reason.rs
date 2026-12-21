use crate::mode::BotMode;
use std::fmt;

/// Explains why a command invocation was refused by the router gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyReason {
    OwnerOnly,
    GroupOnly,
    PrivateOnly,
    GroupAdminOnly,
    BotAdminOnly,
    ModeRestricted(BotMode),
    PluginDisabled,
}

impl DenyReason {
    /// Whether the bot should notify the user or stay silent on this denial.
    pub fn should_notify_user(&self) -> bool {
        !matches!(self, Self::ModeRestricted(_))
    }

    pub fn message(&self) -> String {
        match self {
            Self::OwnerOnly => "Perintah ini khusus untuk Owner bot.".to_owned(),
            Self::GroupOnly => "Perintah ini hanya dapat digunakan di dalam grup.".to_owned(),
            Self::PrivateOnly => "Perintah ini hanya dapat digunakan di chat pribadi.".to_owned(),
            Self::GroupAdminOnly => "Kamu harus menjadi Admin grup terlebih dahulu.".to_owned(),
            Self::BotAdminOnly => "Bot harus menjadi Admin grup terlebih dahulu.".to_owned(),
            Self::ModeRestricted(mode) => format!("Bot sedang dalam mode `{mode}`."),
            Self::PluginDisabled => "Fitur ini sedang dinonaktifkan.".to_owned(),
        }
    }
}

impl fmt::Display for DenyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// Threat categories detected locally by the zero-API anti-bug scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityThreat {
    OversizedText,
    ControlCharFlood,
    HiddenWatermark,
    CombiningFlood,
}

impl fmt::Display for SecurityThreat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::OversizedText => "teks melebihi batas aman (60k karakter)",
            Self::ControlCharFlood => "karakter kontrol / null byte mencurigakan",
            Self::HiddenWatermark => "pola karakter tersembunyi (zero-width / SPR)",
            Self::CombiningFlood => "banjir combining mark / karakter crash",
        };
        f.write_str(label)
    }
}

/// Explains why an inbound event/message was skipped before command routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    EmptyBody,
    StatusBroadcast,
    BugDetected(SecurityThreat),
    NoMatchingPrefix,
    UnknownCommand,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBody => f.write_str("pesan tanpa teks"),
            Self::StatusBroadcast => f.write_str("status broadcast diabaikan"),
            Self::BugDetected(threat) => write!(f, "pesan ditolak anti-bug: {threat}"),
            Self::NoMatchingPrefix => f.write_str("tidak diawali prefix command"),
            Self::UnknownCommand => f.write_str("perintah tidak terdaftar"),
        }
    }
}

/// Explains why the WhatsApp runner exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShutdownReason {
    CtrlC,
    RestartRequested,
    LoggedOut(LogoutReason),
    Fatal(String),
}

impl ShutdownReason {
    /// Exit code 0 tells supervisor/panel wrappers to restart cleanly on `.restart`.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::RestartRequested | Self::CtrlC => 0,
            Self::LoggedOut(_) | Self::Fatal(_) => 1,
        }
    }
}

impl fmt::Display for ShutdownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CtrlC => f.write_str("menerima sinyal Ctrl+C / SIGTERM"),
            Self::RestartRequested => f.write_str("permintaan restart dari owner"),
            Self::LoggedOut(why) => write!(f, "sesi WhatsApp logout ({why})"),
            Self::Fatal(err) => write!(f, "kesalahan fatal: {err}"),
        }
    }
}

/// Distinguishes a genuine device unpair from a temporary disconnect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogoutReason {
    DeviceUnpaired,
    StreamError(u16),
}

impl fmt::Display for LogoutReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeviceUnpaired => f.write_str("perangkat dilepas dari HP"),
            Self::StreamError(code) => write!(f, "stream error code {code}"),
        }
    }
}
