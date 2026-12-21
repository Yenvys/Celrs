//! Zero-API downloader orchestrator bridging `DownloadTarget` -> platform scraper -> WhatsApp media delivery.

pub mod fb;
pub mod http;
pub mod ig;
pub mod media;
pub mod music;
pub mod omdown;
pub mod threads;
pub mod tt;
pub mod twt;
pub mod yt;

use crate::ban::BanState;
use crate::throttle::SendThrottle;
use cel_plugin_api::{BotResult, DownloadPlatform, DownloadTarget};
use whatsapp_rust::bot::MessageContext;

pub async fn download_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    target: DownloadTarget,
) -> BotResult<()> {
    // Run blocking ureq HTTP downloads & ffmpeg calls off the Tokio reactor thread.
    let resolved = tokio::task::spawn_blocking(move || match target {
        DownloadTarget::Social { platform, url } => match platform {
            DownloadPlatform::Facebook => fb::resolve(&url),
            DownloadPlatform::Instagram => ig::resolve(&url),
            DownloadPlatform::TikTok => tt::resolve(&url),
            DownloadPlatform::Threads => threads::resolve(&url),
            DownloadPlatform::Twitter => twt::resolve(&url),
        },
        DownloadTarget::YouTube {
            query_or_url,
            format,
        } => yt::resolve(&query_or_url, format),
    })
    .await
    .map_err(|e| cel_plugin_api::BotError::Download(format!("worker downloader gagal: {e}")))??;

    media::deliver_download(msg_ctx, throttle, ban, resolved).await
}
