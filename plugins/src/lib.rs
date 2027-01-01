mod login;
pub mod downloader;
pub mod owner;
pub mod sticker;
pub mod tools;

/// Ensures the linker retains all plugin static slices registered via `linkme`.
pub fn link_all() {
    std::hint::black_box(&downloader::dl::PLUGIN_DL);
    std::hint::black_box(&downloader::fetch::PLUGIN_FETCH);
    std::hint::black_box(&downloader::play::PLUGIN_PLAY);
    std::hint::black_box(&downloader::spotify::PLUGIN_SPOTIFY);
    std::hint::black_box(&tools::claude::PLUGIN_CLAUDE);
    std::hint::black_box(&tools::convert::PLUGIN_CONVERT);
    std::hint::black_box(&tools::gemini::PLUGIN_GEMINI);
    std::hint::black_box(&tools::hd::PLUGIN_HD);
    std::hint::black_box(&tools::info::PLUGIN_INFO);
    std::hint::black_box(&tools::lens::PLUGIN_LENS);
    std::hint::black_box(&tools::menu::PLUGIN_MENU);
    std::hint::black_box(&tools::ocr::PLUGIN_OCR);
    std::hint::black_box(&tools::ping::PLUGIN_PING);
    std::hint::black_box(&tools::rvo::PLUGIN_RVO);
    std::hint::black_box(&tools::ssweb::PLUGIN_SSWEB);
    std::hint::black_box(&tools::tagall::PLUGIN_TAGALL);
    std::hint::black_box(&owner::clearsession::PLUGIN_CLEARSESSION);
    std::hint::black_box(&owner::defender::PLUGIN_DEFENDER);
    std::hint::black_box(&owner::eval::PLUGIN_EVAL);
    std::hint::black_box(&owner::exec::PLUGIN_EXEC);
    std::hint::black_box(&owner::fm::PLUGIN_FM);
    std::hint::black_box(&owner::git::PLUGIN_GIT);
    std::hint::black_box(&owner::mode::PLUGIN_MODE);
    std::hint::black_box(&owner::prefix::PLUGIN_PREFIX);
    std::hint::black_box(&owner::restart::PLUGIN_RESTART);
    std::hint::black_box(&owner::rfr::PLUGIN_RFR);
    std::hint::black_box(&owner::spyrvo::PLUGIN_SPYRVO);
    std::hint::black_box(&owner::vps::PLUGIN_VPS);
    std::hint::black_box(&sticker::crop::PLUGIN_CROP);
    std::hint::black_box(&sticker::qc::PLUGIN_QC);
    std::hint::black_box(&sticker::s::PLUGIN_S);
    std::hint::black_box(&sticker::sa::PLUGIN_SA);
    std::hint::black_box(&sticker::sm::PLUGIN_SM);
}
