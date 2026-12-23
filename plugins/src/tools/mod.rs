pub mod convert;
pub mod del;
pub mod hd;
pub mod info;
pub mod menu;
pub mod ping;
pub mod rvo;
pub mod tagall;

pub(crate) fn format_uptime(secs: u64) -> String {
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{d}h"));
    }
    if h > 0 {
        parts.push(format!("{h}j"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    parts.push(format!("{s}d"));
    parts.join(" ")
}
