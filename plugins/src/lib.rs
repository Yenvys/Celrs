pub mod downloader;
pub mod general;
pub mod media;
pub mod owner;
pub mod search;
pub mod sticker;

/// Ensures the linker retains all plugin static slices registered via `linkme`.
pub fn link_all() {
    std::hint::black_box(&downloader::dl::PLUGIN_DL);
    std::hint::black_box(&downloader::play::PLUGIN_PLAY);
    std::hint::black_box(&downloader::spotify::PLUGIN_SPOTIFY);
    std::hint::black_box(&general::del::PLUGIN_DEL);
    std::hint::black_box(&general::info::PLUGIN_INFO);
    std::hint::black_box(&general::menu::PLUGIN_MENU);
    std::hint::black_box(&general::ping::PLUGIN_PING);
    std::hint::black_box(&general::rvo::PLUGIN_RVO);
    std::hint::black_box(&general::tagall::PLUGIN_TAGALL);
    std::hint::black_box(&media::convert::PLUGIN_CONVERT);
    std::hint::black_box(&media::hd::PLUGIN_HD);
    std::hint::black_box(&owner::clearsession::PLUGIN_CLEARSESSION);
    std::hint::black_box(&owner::defender::PLUGIN_DEFENDER);
    std::hint::black_box(&owner::eval::PLUGIN_EVAL);
    std::hint::black_box(&owner::exec::PLUGIN_EXEC);
    std::hint::black_box(&owner::fm::PLUGIN_FM);
    std::hint::black_box(&owner::mode::PLUGIN_MODE);
    std::hint::black_box(&owner::prefix::PLUGIN_PREFIX);
    std::hint::black_box(&owner::restart::PLUGIN_RESTART);
    std::hint::black_box(&owner::rfr::PLUGIN_RFR);
    std::hint::black_box(&owner::spyrvo::PLUGIN_SPYRVO);
    std::hint::black_box(&owner::vps::PLUGIN_VPS);
    std::hint::black_box(&search::google::PLUGIN_GOOGLE);
    std::hint::black_box(&sticker::qc::PLUGIN_QC);
    std::hint::black_box(&sticker::s::PLUGIN_S);
    std::hint::black_box(&sticker::sa::PLUGIN_SA);
    std::hint::black_box(&sticker::sm::PLUGIN_SM);
}
