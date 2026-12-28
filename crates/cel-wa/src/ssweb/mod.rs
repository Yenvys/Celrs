//! `.ssweb`: photographs a web page with Chromium, driven over the DevTools protocol.

mod chrome;
pub(crate) mod guard;

use crate::ban::BanState;
use crate::media_ops::{run_ffmpeg_io, send_doc, send_media};
use crate::throttle::SendThrottle;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use cel_core::{format_bytes, unix_now_secs};
use cel_plugin_api::{BotError, BotResult};
use cel_router::sanitize_display_text;
use chrome::Chrome;
use guard::{Allow, Guard};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use whatsapp_rust::bot::MessageContext;

const TOTAL_TIMEOUT: Duration = Duration::from_secs(90);
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Image pixels per page pixel.
const SHARPNESS: f64 = 2.0;
/// Chromium cannot draw an image longer than this in one piece.
const MAX_SIDE: f64 = 16_384.0;
/// WhatsApp shows longer photos too small to read.
const LONG_PHOTO: f64 = 6_000.0;
const VIDEO_FPS: u32 = 10;
const MIN_FRAMES: u32 = 20;
const MAX_FRAMES: u32 = 100;
const VIDEO_BUDGET: Duration = Duration::from_secs(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Device {
    Laptop,
    Tablet,
    Phone,
}

impl Device {
    /// Width, height and browser identity, as DevTools' own device list does it.
    fn emulation(self, version: &str) -> (f64, f64, String, &'static str) {
        let (width, height, system, mobile, platform) = match self {
            Self::Laptop => (1366.0, 768.0, "X11; Linux x86_64", "", "Linux"),
            Self::Tablet => (820.0, 1180.0, "Linux; Android 10; K", "", "Android"),
            Self::Phone => (412.0, 915.0, "Linux; Android 10; K", " Mobile", "Android"),
        };
        let agent = format!("Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version}.0.0.0{mobile} Safari/537.36");
        (width, height, agent, platform)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Output {
    Screen,
    Full,
    Element(String),
    Pdf,
    Video,
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    url: String,
    device: Device,
    output: Output,
    dark: bool,
    info: bool,
}

fn parse(raw: &str) -> Result<Request, String> {
    let mut url = None;
    let mut device = Device::Laptop;
    let (mut output, mut full, mut dark, mut info) = (None, false, false, false);
    let mut words = raw.split_whitespace().peekable();
    // Phone keyboards turn "--" into a long dash.
    let is_flag = |w: &str| w.starts_with(['-', '\u{2013}', '\u{2014}']);

    while let Some(word) = words.next() {
        if !is_flag(word) {
            if url.is_some() {
                return Err(format!("_{word}_ tidak dikenal. Semua opsi diawali tanda minus, contohnya _-hp_"));
            }
            url = Some(web_url(word)?);
            continue;
        }
        let flag = word.trim_start_matches(['-', '\u{2013}', '\u{2014}']).to_ascii_lowercase();
        let picked = match flag.as_str() {
            "pc" => { device = Device::Laptop; None }
            "hp" => { device = Device::Phone; None }
            "tablet" => { device = Device::Tablet; None }
            "full" => { full = true; None }
            "gelap" | "dark" => { dark = true; None }
            "info" => { info = true; None }
            "pdf" => Some(Output::Pdf),
            "video" => Some(Output::Video),
            "el" => {
                let mut selector = Vec::new();
                while let Some(part) = words.next_if(|w| !is_flag(w)) {
                    selector.push(part);
                }
                if selector.is_empty() {
                    return Err("isi bagian halaman setelah _-el_, contohnya _-el .harga_".to_owned());
                }
                Some(Output::Element(selector.join(" ")))
            }
            _ => return Err(format!("opsi _{word}_ tidak dikenal")),
        };
        if picked.is_some() {
            if output.is_some() {
                return Err("pilih salah satu saja: _-pdf_, _-video_ atau _-el_".to_owned());
            }
            output = picked;
        }
    }
    Ok(Request {
        url: url.ok_or("link situsnya belum diisi")?,
        device,
        output: output.unwrap_or(if full { Output::Full } else { Output::Screen }),
        dark,
        info,
    })
}

pub(crate) fn web_url(raw: &str) -> Result<String, String> {
    match raw.split_once("://") {
        Some((scheme, _)) if ["http", "https"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) => Ok(raw.to_owned()),
        // A "/" before "://" means it belongs to a link inside the link, not to a scheme.
        Some((before, _)) if !before.contains('/') => Err("hanya link _http://_ dan _https://_ yang bisa dibuka".to_owned()),
        _ => Ok(format!("https://{raw}")),
    }
}

struct Shot {
    /// JPEG, PDF, or for a video the JPEG frames one after another.
    bytes: Vec<u8>,
    /// Height of the image in pixels, 0 for anything else.
    height: f64,
    title: String,
    url: String,
    /// What the reader must know, such as a page that was cut off.
    notes: Vec<String>,
    /// The `-info` lines.
    details: Vec<String>,
}

fn fail(why: impl Into<String>) -> BotError {
    BotError::PluginExec(why.into())
}

fn image_data(mut answer: Value) -> BotResult<Vec<u8>> {
    let Value::String(data) = answer["data"].take() else {
        return Err(fail("Chromium tidak mengirim hasil"));
    };
    BASE64.decode(data).map_err(|e| fail(format!("hasil dari Chromium rusak: {e}")))
}

#[derive(Clone, Copy)]
struct View {
    width: f64,
    height: f64,
    sharpness: f64,
    mobile: bool,
}

impl View {
    async fn apply(self, chrome: &mut Chrome) -> BotResult<()> {
        let params = json!({
            "width": self.width, "height": self.height.ceil(),
            "deviceScaleFactor": self.sharpness, "mobile": self.mobile,
        });
        chrome.call("Emulation.setDeviceMetricsOverride", params).await?;
        // Time for the page to lay itself out again.
        let _ = chrome.eval("new Promise(r=>setTimeout(r,400))").await?;
        Ok(())
    }

    /// The same screen, tall enough for `height` and less sharp when that would be too much.
    fn tall(self, height: f64) -> Self {
        let height = height.clamp(self.height, MAX_SIDE);
        Self { height, sharpness: self.sharpness.min(MAX_SIDE / height), ..self }
    }
}

/// Photographs a rectangle of the page: x, y, width, height.
async fn photo(chrome: &mut Chrome, area: [f64; 4], scale: f64, outside_screen: bool) -> BotResult<Vec<u8>> {
    let [x, y, width, height] = area;
    let params = json!({
        "format": "jpeg", "quality": 85, "captureBeyondViewport": outside_screen,
        "clip": {"x": x, "y": y, "width": width, "height": height, "scale": scale},
    });
    image_data(chrome.call("Page.captureScreenshot", params).await?)
}

/// Finds an element and brings it on screen. Returns its place on the page.
async fn locate(chrome: &mut Chrome, selector: &str) -> BotResult<[f64; 4]> {
    let script = format!(
        "(s=>{{const e=document.querySelector(s);if(!e)return null;e.scrollIntoView({{block:'center',behavior:'instant'}});
        const r=e.getBoundingClientRect();return[r.x+scrollX,r.y+scrollY,r.width,r.height]}})({})",
        json!(selector)
    );
    let found = chrome.eval(&script).await?.map_err(|_| fail(format!("selector _{selector}_ tidak valid")))?;
    if found.is_null() {
        return Err(fail(format!("_{selector}_ tidak ditemukan di halaman itu")));
    }
    let area = std::array::from_fn(|i| found[i].as_f64().unwrap_or(0.0));
    if area[2] < 1.0 || area[3] < 1.0 {
        return Err(fail(format!("_{selector}_ ada, tapi tidak terlihat di halaman")));
    }
    Ok(area)
}

/// Waits for fonts and late content; `scroll` first visits the whole page, so images that load
/// only when seen are there too.
async fn settle(chrome: &mut Chrome, scroll: bool) -> BotResult<()> {
    let script = format!(
        "(async()=>{{const nap=ms=>new Promise(r=>setTimeout(r,ms));
        if({scroll}){{for(let y=0;y<Math.min(document.documentElement.scrollHeight,{MAX_SIDE});y+=innerHeight){{
        scrollTo({{top:y,behavior:'instant'}});await nap(100)}}scrollTo({{top:0,behavior:'instant'}})}}
        await Promise.race([document.fonts.ready,nap(2000)]);await nap(700)}})()"
    );
    // A page that sends the visitor on to another one ends the script; then the new page counts.
    if chrome.eval(&script).await.is_err() {
        chrome.page.loaded = false;
        chrome.wait_loaded(LOAD_TIMEOUT / 3).await?;
        let _ = chrome.eval(&script).await?;
    }
    Ok(())
}

async fn capture(req: &Request, allow: Allow) -> BotResult<Shot> {
    let guard = Guard::start(allow).await?;
    let mut chrome = Chrome::launch(guard.port).await?;

    let version = chrome.call("Browser.getVersion", json!({})).await?;
    let version = version["product"].as_str().and_then(|p| p.split(['/', '.']).nth(1)).unwrap_or("150");
    let (width, height, agent, platform) = req.device.emulation(version);
    let mobile = req.device != Device::Laptop;
    let video = req.output == Output::Video;
    let sharpness = if video && req.device != Device::Phone { 1.0 } else { SHARPNESS };
    let view = View { width, height, sharpness, mobile };
    view.apply(&mut chrome).await?;
    chrome.call("Emulation.setTouchEmulationEnabled", json!({"enabled": mobile})).await?;
    chrome
        .call(
            "Emulation.setUserAgentOverride",
            json!({
                "userAgent": agent,
                "userAgentMetadata": {
                    "platform": platform, "platformVersion": "", "architecture": "", "model": "",
                    "mobile": req.device == Device::Phone,
                },
            }),
        )
        .await?;
    // Always set: left alone, Chromium follows the settings of the machine it runs on.
    let features = json!([
        {"name": "prefers-color-scheme", "value": if req.dark { "dark" } else { "light" }},
        {"name": "prefers-reduced-motion", "value": "no-preference"},
    ]);
    chrome.call("Emulation.setEmulatedMedia", json!({"features": features})).await?;
    if req.dark {
        // For pages without a dark design of their own.
        chrome.call("Emulation.setAutoDarkModeOverride", json!({"enabled": true})).await?;
    }

    chrome.page = Default::default();
    guard.seen.lock().unwrap_or_else(|e| e.into_inner()).refused = None;
    let started = Instant::now();
    let opened = chrome.call("Page.navigate", json!({"url": req.url})).await.map_err(|e| {
        if e.to_string().contains("invalid URL") { fail("link tidak valid") } else { e }
    })?;
    if let Some(error) = opened["errorText"].as_str() {
        let refused = guard.seen.lock().unwrap_or_else(|e| e.into_inner()).refused;
        return Err(fail(match (refused, error) {
            (Some(why), _) => why.to_owned(),
            (None, "net::ERR_ABORTED") => "link itu file unduhan, bukan halaman".to_owned(),
            (None, e) if e.contains("CERT") => format!("sertifikat HTTPS situsnya bermasalah ({e})"),
            (None, e) => format!("situsnya tidak bisa dibuka ({e})"),
        }));
    }

    let mut notes = Vec::new();
    let loaded = chrome.wait_loaded(LOAD_TIMEOUT).await?;
    let load_time = started.elapsed();
    if !loaded {
        notes.push(format!("Situsnya belum selesai dimuat setelah {} detik", LOAD_TIMEOUT.as_secs()));
    }
    settle(&mut chrome, matches!(req.output, Output::Full | Output::Element(_) | Output::Pdf)).await?;

    let place = chrome
        .eval("({title:document.title,url:location.href,host:location.hostname})")
        .await?
        .map_err(fail)?;
    if place["url"].as_str().is_some_and(|url| url.starts_with("chrome-error:")) {
        let refused = guard.seen.lock().unwrap_or_else(|e| e.into_inner()).refused;
        return Err(fail(format!(
            "situsnya mengalihkan ke halaman yang gagal dibuka: {}",
            refused.unwrap_or(&chrome.page.failure)
        )));
    }
    let page_height = async |chrome: &mut Chrome| -> BotResult<f64> {
        let layout = chrome.call("Page.getLayoutMetrics", json!({})).await?;
        Ok(layout["cssContentSize"]["height"].as_f64().unwrap_or(height).max(height))
    };

    let (bytes, image_height) = match &req.output {
        Output::Screen => (photo(&mut chrome, [0.0, 0.0, width, height], 1.0, false).await?, height * sharpness),
        Output::Full => {
            let total = page_height(&mut chrome).await?;
            if total > MAX_SIDE {
                notes.push(format!("Halamannya terlalu panjang, yang terfoto {:.0}% dari atas", MAX_SIDE / total * 100.0));
            }
            let tall = view.tall(total);
            let area = [0.0, 0.0, width, tall.height];
            tall.apply(&mut chrome).await?;
            let bytes = if page_height(&mut chrome).await? > total * 1.02 {
                // Parts made as tall as the screen grew along, so keep the normal screen and draw
                // outside it. Not the first choice: Chromium never finishes that on some pages.
                view.apply(&mut chrome).await?;
                photo(&mut chrome, area, tall.sharpness / view.sharpness, true).await?
            } else {
                photo(&mut chrome, area, 1.0, false).await?
            };
            (bytes, tall.height * tall.sharpness)
        }
        Output::Element(selector) => {
            let mut area = locate(&mut chrome, selector).await?;
            let tall = view.tall(area[3]);
            if tall.height > view.height {
                tall.apply(&mut chrome).await?;
                area = locate(&mut chrome, selector).await?;
            }
            area[2] = area[2].min(width);
            area[3] = area[3].min(tall.height);
            (photo(&mut chrome, area, 1.0, false).await?, area[3] * tall.sharpness)
        }
        Output::Pdf => (image_data(chrome.call("Page.printToPDF", json!({"printBackground": true})).await?)?, 0.0),
        Output::Video => {
            let travel = page_height(&mut chrome).await? - height;
            // One screen per second.
            let step = height / f64::from(VIDEO_FPS);
            let count = ((travel / step).ceil() as u32 + 1).clamp(MIN_FRAMES, MAX_FRAMES);
            let (mut frames, mut top, filming) = (Vec::new(), 0.0, Instant::now());
            for i in 0..count {
                if filming.elapsed() > VIDEO_BUDGET {
                    break;
                }
                top = (f64::from(i) * step).min(travel);
                let _ = chrome.eval(&format!("scrollTo({{top:{top},behavior:'instant'}})")).await?;
                let frame = chrome.call("Page.captureScreenshot", json!({"format": "jpeg", "quality": 75})).await?;
                frames.extend(image_data(frame)?);
            }
            if top < travel {
                notes.push(format!("Videonya sampai {:.0}% halaman", (top + height) / (travel + height) * 100.0));
            }
            (frames, 0.0)
        }
    };

    let ip = place["host"].as_str().and_then(|host| {
        guard.seen.lock().unwrap_or_else(|e| e.into_inner()).ips.get(host).copied()
    });
    let page = &chrome.page;
    let mut details = vec![
        format!("*Status:* {} {}", page.response["status"], page.response["statusText"].as_str().unwrap_or_default()).trim_end().to_owned(),
        format!("*Waktu muat:* {:.1} detik", load_time.as_secs_f64()),
        format!("*Ukuran:* {} dalam {} permintaan", format_bytes(page.bytes as u64), page.requests),
    ];
    details.extend(ip.map(|ip| format!("*IP server:* {ip}")));
    let cert = &page.response["securityDetails"];
    if let (Some(issuer), Some(until)) = (cert["issuer"].as_str(), cert["validTo"].as_f64()) {
        details.push(format!("*Sertifikat:* {issuer}, sisa {} hari", (until as i64 - unix_now_secs()) / 86_400));
    }
    details.push(format!("*Error di halaman:* {}", page.error_count));
    details.extend(page.errors.iter().map(|e| sanitize_display_text(e, 150)));

    let text = |key: &str, max| sanitize_display_text(place[key].as_str().unwrap_or_default(), max);
    Ok(Shot { bytes, height: image_height, title: text("title", 120), url: text("url", 300), notes, details })
}

fn encode_video(frames: &[u8]) -> BotResult<Vec<u8>> {
    let output = [
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "26", "-pix_fmt", "yuv420p",
        "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-movflags", "+faststart",
    ];
    run_ffmpeg_io(frames, "mjpeg", "mp4", &["-f", "mjpeg", "-framerate", &VIDEO_FPS.to_string()], &output)
}

pub async fn capture_and_send(
    msg_ctx: &MessageContext,
    throttle: &SendThrottle,
    ban: &BanState,
    raw: &str,
) -> BotResult<()> {
    /// One Chromium at a time: a heavy page needs most of a small server's memory.
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    let req = parse(raw).map_err(fail)?;
    let shot = {
        let _turn = TURN.lock().await;
        tokio::time::timeout(TOTAL_TIMEOUT, capture(&req, guard::is_public))
            .await
            .map_err(|_| fail(format!("situsnya terlalu lama, dihentikan setelah {} detik", TOTAL_TIMEOUT.as_secs())))??
    };

    let mut caption = "\u{266f} *SSWEB*".to_owned();
    if !shot.title.is_empty() {
        caption += &format!("\n> *Judul:* {}", shot.title);
    }
    caption += &format!("\n> *Link:* {}", shot.url);
    for line in shot.details.iter().filter(|_| req.info).chain(&shot.notes) {
        caption += &format!("\n> {line}");
    }

    match req.output {
        Output::Pdf => send_doc(msg_ctx, throttle, ban, shot.bytes, "ssweb.pdf", "application/pdf", Some(&caption)).await,
        Output::Video => {
            let mp4 = tokio::task::spawn_blocking(move || encode_video(&shot.bytes))
                .await
                .map_err(|e| fail(format!("worker video gagal: {e}")))??;
            send_media(msg_ctx, throttle, ban, mp4, "video/mp4", Some(&caption)).await
        }
        _ if shot.height > LONG_PHOTO => {
            send_doc(msg_ctx, throttle, ban, shot.bytes, "ssweb.jpg", "image/jpeg", Some(&caption)).await
        }
        _ => send_media(msg_ctx, throttle, ban, shot.bytes, "image/jpeg", Some(&caption)).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(url: &str) -> Request {
        Request { url: url.to_owned(), device: Device::Laptop, output: Output::Screen, dark: false, info: false }
    }

    #[test]
    fn a_link_alone_is_a_laptop_screen() {
        assert_eq!(parse("situs.com"), Ok(screen("https://situs.com")));
        assert_eq!(parse("HTTP://situs.com/A?b=C"), Ok(screen("HTTP://situs.com/A?b=C")));
        assert_eq!(parse("situs.com/?u=https://lain.com"), Ok(screen("https://situs.com/?u=https://lain.com")));
    }

    #[test]
    fn flags_combine_in_any_order() {
        let want = Request { device: Device::Phone, output: Output::Full, dark: true, info: true, ..screen("https://situs.com") };
        assert_eq!(parse("situs.com -hp -full -gelap -info").as_ref(), Ok(&want));
        assert_eq!(parse("-INFO -dark --full \u{2014}hp situs.com").as_ref(), Ok(&want));
        assert_eq!(parse("situs.com -tablet -pdf -full").unwrap().output, Output::Pdf);
        assert_eq!(parse("situs.com -tablet -video").unwrap().device, Device::Tablet);
    }

    #[test]
    fn a_selector_runs_until_the_next_flag() {
        let got = parse("situs.com -el div.Harga > a -hp").unwrap();
        assert_eq!(got.output, Output::Element("div.Harga > a".to_owned()));
        assert_eq!(got.device, Device::Phone);
        assert!(parse("situs.com -el -hp").unwrap_err().contains("-el"));
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(parse("-hp").unwrap_err().contains("link"));
        assert!(parse("situs.com hp").unwrap_err().contains("-hp"));
        assert!(parse("situs.com -hpp").unwrap_err().contains("-hpp"));
        assert!(parse("situs.com -pdf -video").unwrap_err().contains("salah satu"));
    }

    #[test]
    fn only_web_links_are_opened() {
        for raw in ["file:///etc/passwd", "FILE:///C:/x", "view-source:http://situs.com", "chrome://version", "ftp://situs.com"] {
            assert!(parse(raw).unwrap_err().contains("http"), "{raw}");
        }
    }

    // The tests below need Chromium: CHROMIUM_PATH=... cargo test -p cel-wa ssweb -- --ignored

    const PAGE: &str = r#"<!doctype html><meta name=viewport content="width=device-width">
        <style>body{margin:0;height:3000px}.harga{position:absolute;top:2000px;width:200px;height:100px;background:red}</style>
        <div class=harga>Rp1</div><div id=kosong></div><script>
        alert('halo'); undefinedFunction();
        </script><script>
        document.title = [innerWidth, /Mobile/.test(navigator.userAgent), matchMedia('(prefers-color-scheme:dark)').matches,
        matchMedia('(prefers-reduced-motion:reduce)').matches].join()
        </script>"#;

    /// Serves a page with status 404 and returns its address.
    async fn site(page: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = server.accept().await {
                let _ = s.read(&mut [0; 4096]).await;
                let head = format!("HTTP/1.1 404 Not Found\r\ncontent-type: text/html\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", page.len());
                let _ = s.write_all(&[head.as_bytes(), page.as_bytes()].concat()).await;
            }
        });
        address
    }

    async fn shoot(flags: &str) -> BotResult<Shot> {
        shoot_page(PAGE, flags).await
    }

    async fn shoot_page(page: &'static str, flags: &str) -> BotResult<Shot> {
        capture(&parse(&format!("{} {flags}", site(page).await)).unwrap(), |_| true).await
    }

    /// Width and height from the frame header of a JPEG.
    fn jpeg_size(jpeg: &[u8]) -> (u16, u16) {
        let mut at = 2;
        while !matches!(jpeg[at + 1], 0xc0..=0xc2) {
            at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        }
        let side = |i: usize| u16::from_be_bytes([jpeg[at + i], jpeg[at + i + 1]]);
        (side(7), side(5))
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn photographs_what_each_device_would_show() {
        let (laptop, phone) = tokio::join!(shoot("-info"), shoot("-hp -gelap"));
        let (laptop, phone) = (laptop.unwrap(), phone.unwrap());
        assert_eq!((laptop.title.as_str(), jpeg_size(&laptop.bytes)), ("1366,false,false,false", (2732, 1536)));
        assert_eq!((phone.title.as_str(), jpeg_size(&phone.bytes)), ("412,true,true,false", (824, 1830)));
        let details = laptop.details.join("\n");
        for part in ["404", "127.0.0.1", "undefinedFunction"] {
            assert!(details.contains(part), "{details}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn photographs_the_whole_page_or_one_part() {
        let (full, part) = tokio::join!(shoot("-full"), shoot("-el .harga"));
        assert_eq!(jpeg_size(&full.unwrap().bytes), (2732, 6000));
        let part = part.unwrap().bytes;
        assert_eq!(jpeg_size(&part), (400, 200));
        let average = run_ffmpeg_io(&part, "jpg", "rgb", &[], &["-vf", "scale=1:1", "-f", "rawvideo", "-pix_fmt", "rgb24"]).unwrap();
        assert!(average[0] > 200 && average[1] < 60, "bukan kotak merahnya: {average:?}");
        let (missing, empty, broken) = tokio::join!(shoot("-el .tidakada"), shoot("-el #kosong"), shoot("-el a[["));
        for (result, why) in [(missing, "tidak ditemukan"), (empty, "tidak terlihat"), (broken, "tidak valid")] {
            let err = result.err().unwrap().to_string();
            assert!(err.contains(why), "{err}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium dan ffmpeg"]
    async fn makes_a_pdf_and_a_video() {
        let (pdf, video) = tokio::join!(shoot("-pdf"), shoot("-video -hp"));
        assert!(pdf.unwrap().bytes.starts_with(b"%PDF"));
        let mp4 = encode_video(&video.unwrap().bytes).unwrap();
        assert_eq!(&mp4[4..8], b"ftyp");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn says_why_a_page_could_not_be_opened() {
        let open = async |url: &str| capture(&parse(url).unwrap(), guard::is_public).await.err().unwrap().to_string();
        let local = site(PAGE).await;
        let (a, b, c) = tokio::join!(open(&local), open("tidak-ada.invalid"), open("http://[salah"));
        assert!(a.contains("alamat lokal"), "{a}");
        assert!(b.contains("domain tidak ditemukan"), "{b}");
        assert!(c.contains("link tidak valid"), "{c}");
        let moved = shoot_page("<script>location='http://tidak-ada.invalid/'</script>", "").await;
        let moved = moved.err().unwrap().to_string();
        assert!(moved.contains("domain tidak ditemukan"), "{moved}");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn a_part_taller_than_the_screen_is_photographed_whole() {
        let page = "<body style='margin:0'><p style='height:5000px'></p><div id=a style='width:300px;height:2000px'></div>";
        assert_eq!(jpeg_size(&shoot_page(page, "-el #a").await.unwrap().bytes), (600, 4000));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn a_banner_as_tall_as_the_screen_keeps_its_height_in_a_full_photo() {
        let page = "<body style='margin:0'><div style='height:100vh;background:red'></div><div style='height:3000px'></div>";
        assert_eq!(jpeg_size(&shoot_page(page, "-full").await.unwrap().bytes), (2732, (768 + 3000) * 2));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "butuh Chromium"]
    async fn a_crashed_page_is_an_error_not_a_long_wait() {
        let guard = Guard::start(guard::is_public).await.unwrap();
        let mut chrome = Chrome::launch(guard.port).await.unwrap();
        let err = chrome.call("Page.crash", serde_json::json!({})).await.unwrap_err();
        assert!(err.to_string().contains("berhenti"), "{err}");
    }
}
