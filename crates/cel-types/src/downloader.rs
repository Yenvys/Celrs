//! Target & format definitions for zero-API social media and YouTube downloaders.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadPlatform {
    Facebook,
    Instagram,
    TikTok,
    Threads,
    Twitter,
}

impl DownloadPlatform {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Facebook => "Facebook",
            Self::Instagram => "Instagram",
            Self::TikTok => "TikTok",
            Self::Threads => "Threads",
            Self::Twitter => "Twitter / X",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YoutubeFormat {
    Mp3,
    Mp4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadTarget {
    Social {
        platform: DownloadPlatform,
        url: String,
    },
    YouTube {
        query_or_url: String,
        format: YoutubeFormat,
    },
}
