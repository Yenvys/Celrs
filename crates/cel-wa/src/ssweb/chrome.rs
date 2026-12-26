//! Starts Chromium and talks to it over the DevTools protocol.

use crate::downloader::media::find_binary;
use crate::img_tools::missing_bin_err;
use cel_core::{kill_tree, own_group};
use cel_plugin_api::{BotError, BotResult};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};
use tokio_websockets::{ClientBuilder, MaybeTlsStream, Message, WebSocketStream};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ERRORS: usize = 3;

fn fail(why: impl Into<String>) -> BotError {
    BotError::PluginExec(why.into())
}

/// What the page did since the last navigation.
#[derive(Default)]
pub(super) struct PageLog {
    pub loaded: bool,
    pub response: Value,
    /// Why a document, the page or a frame in it, could not be opened.
    pub failure: String,
    pub requests: u32,
    pub bytes: f64,
    pub error_count: usize,
    pub errors: Vec<String>,
}

pub(super) struct Chrome {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    session: Option<String>,
    main_frame: String,
    last_id: u64,
    pub page: PageLog,
    _process: Process,
}

struct Process {
    child: Child,
    profile: PathBuf,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = kill_tree(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Windows frees the files of a killed program a moment later.
        for _ in 0..10 {
            if fs::remove_dir_all(&self.profile).is_ok() || !self.profile.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Web pages are untrusted, so Chromium must not run as root or see the bot's settings.
#[cfg(target_os = "linux")]
fn drop_privileges(cmd: &mut Command, profile: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::{fs::MetadataExt, fs::chown, process::CommandExt};
    const NOBODY: u32 = 65_534;
    cmd.env_clear();
    cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", profile).env("TMPDIR", profile);
    if fs::metadata("/proc/self")?.uid() == 0 {
        chown(profile, Some(NOBODY), Some(NOBODY))?;
        cmd.uid(NOBODY).gid(NOBODY);
    }
    Ok(())
}

impl Process {
    fn start(proxy_port: u16) -> BotResult<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let bin = ["chromium-headless-shell", "chromium", "google-chrome"]
            .iter()
            .find_map(|name| find_binary(name, "CHROMIUM_PATH"))
            .ok_or_else(|| missing_bin_err("chromium", "chromium-headless-shell chromium-sandbox"))?;
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let profile = std::env::temp_dir().join(format!("cel_ssweb_{}_{seq}", std::process::id()));
        fs::create_dir(&profile)?;

        let mut cmd = Command::new(bin);
        cmd.args([
            "--headless",
            "--remote-debugging-port=0",
            // Without the second flag Chromium would reach local addresses directly.
            &format!("--proxy-server=socks5://127.0.0.1:{proxy_port}"),
            "--proxy-bypass-list=<-loopback>",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--disable-background-networking",
            "--disable-dev-shm-usage",
            "--disable-extensions",
            // Full Chrome would turn a typed http:// into https://.
            "--disable-features=HttpsUpgrades,HttpsFirstBalancedMode,HttpsFirstBalancedModeAutoEnable",
            "--disable-gpu",
            "--hide-scrollbars",
            "--mute-audio",
            "--no-first-run",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .current_dir(&profile);
        let started = (|| {
            #[cfg(target_os = "linux")]
            drop_privileges(&mut cmd, &profile)?;
            own_group(&mut cmd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(profile.join("stderr.log"))?)
                .spawn()
        })();
        match started {
            Ok(child) => Ok(Self { child, profile }),
            Err(e) => {
                let _ = fs::remove_dir_all(&profile);
                Err(fail(format!("Chromium tidak bisa dijalankan: {e}")))
            }
        }
    }

    /// Chromium prints its DevTools address once it is ready.
    async fn address(&mut self) -> BotResult<String> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let log = fs::read(self.profile.join("stderr.log")).unwrap_or_default();
            let log = String::from_utf8_lossy(&log);
            if let Some((_, rest)) = log.split_once("DevTools listening on ")
                && let Some((address, _)) = rest.split_once(['\r', '\n'])
            {
                return Ok(address.to_owned());
            }
            if self.child.try_wait()?.is_some() || Instant::now() > deadline {
                tracing::warn!(log = %log.trim(), "chromium gagal menyala");
                return Err(fail(if log.to_ascii_lowercase().contains("sandbox") {
                    "pengaman (sandbox) Chromium tidak bisa jalan di server ini, detailnya ada di log bot"
                } else {
                    "Chromium gagal menyala, detailnya ada di log bot"
                }));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Chrome {
    /// Starts Chromium with an empty profile and opens one blank page in it.
    pub(super) async fn launch(proxy_port: u16) -> BotResult<Self> {
        let mut process = Process::start(proxy_port)?;
        let address = process.address().await?;
        let connected = ClientBuilder::new().uri(&address).map_err(|e| fail(e.to_string()))?.connect().await;
        let (ws, _) = connected.map_err(|e| fail(format!("DevTools tidak bisa dihubungi: {e}")))?;
        let mut chrome = Self {
            ws,
            session: None,
            main_frame: String::new(),
            last_id: 0,
            page: PageLog::default(),
            _process: process,
        };

        chrome.call("Browser.setDownloadBehavior", json!({"behavior": "deny"})).await?;
        let target = chrome.call("Target.createTarget", json!({"url": "about:blank"})).await?["targetId"].take();
        let attached = chrome.call("Target.attachToTarget", json!({"targetId": target, "flatten": true})).await?;
        chrome.session = attached["sessionId"].as_str().map(str::to_owned);
        // The main frame has the same id as its target.
        chrome.main_frame = target.as_str().unwrap_or_default().to_owned();
        for domain in ["Page", "Network", "Runtime", "Log", "Inspector"] {
            chrome.call(&format!("{domain}.enable"), json!({})).await?;
        }
        Ok(chrome)
    }

    async fn send(&mut self, method: &str, params: Value) -> BotResult<u64> {
        self.last_id += 1;
        let mut msg = json!({"id": self.last_id, "method": method, "params": params});
        if let Some(session) = &self.session {
            msg["sessionId"] = json!(session);
        }
        self.ws.send(Message::text(msg.to_string())).await.map_err(|e| fail(format!("Chromium berhenti: {e}")))?;
        Ok(self.last_id)
    }

    /// Reads one message; anything that is not an answer is noted in `page`.
    async fn next(&mut self) -> BotResult<Value> {
        let msg = match self.ws.next().await {
            Some(Ok(msg)) => msg,
            Some(Err(e)) => return Err(fail(format!("Chromium berhenti: {e}"))),
            None => return Err(fail("Chromium berhenti di tengah jalan")),
        };
        let msg: Value = msg.as_text().map(serde_json::from_str).transpose()?.unwrap_or_default();
        self.note(&msg).await?;
        Ok(msg)
    }

    pub(super) async fn call(&mut self, method: &str, params: Value) -> BotResult<Value> {
        let id = self.send(method, params).await?;
        loop {
            let mut msg = self.next().await?;
            if msg["id"] == id {
                return match msg["error"]["message"].as_str() {
                    Some(e) => Err(fail(format!("{method} ditolak Chromium: {e}"))),
                    None => Ok(msg["result"].take()),
                };
            }
        }
    }

    /// Runs JavaScript in the page and returns its value, or the exception as the inner error.
    pub(super) async fn eval(&mut self, script: &str) -> BotResult<Result<Value, String>> {
        let params = json!({"expression": script, "awaitPromise": true, "returnByValue": true});
        let mut got = self.call("Runtime.evaluate", params).await?;
        Ok(match got["exceptionDetails"]["exception"]["description"].as_str() {
            Some(e) => Err(e.to_owned()),
            None => Ok(got["result"]["value"].take()),
        })
    }

    /// Waits for the page to finish loading; `false` when it took longer than `limit`.
    pub(super) async fn wait_loaded(&mut self, limit: Duration) -> BotResult<bool> {
        let done = timeout(limit, async {
            while !self.page.loaded {
                self.next().await?;
            }
            Ok(())
        });
        done.await.map_or(Ok(false), |r| r.map(|()| true))
    }

    async fn note(&mut self, msg: &Value) -> BotResult<()> {
        let params = &msg["params"];
        let page = &mut self.page;
        let error = match msg["method"].as_str().unwrap_or_default() {
            "Page.loadEventFired" => {
                page.loaded = true;
                None
            }
            // An open dialog stops the whole page.
            "Page.javascriptDialogOpening" => {
                self.send("Page.handleJavaScriptDialog", json!({"accept": true})).await?;
                return Ok(());
            }
            "Network.requestWillBeSent" => {
                page.requests += 1;
                None
            }
            "Network.loadingFinished" => {
                page.bytes += params["encodedDataLength"].as_f64().unwrap_or(0.0);
                None
            }
            "Network.responseReceived" if params["type"] == "Document" && params["frameId"] == self.main_frame.as_str() => {
                page.response = params["response"].clone();
                None
            }
            "Network.loadingFailed" if params["type"] == "Document" => {
                page.failure = params["errorText"].as_str().unwrap_or_default().to_owned();
                None
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                details["exception"]["description"].as_str().or(details["text"].as_str())
            }
            "Log.entryAdded" if params["entry"]["level"] == "error" => params["entry"]["text"].as_str(),
            "Inspector.targetCrashed" => {
                return Err(fail("halamannya berhenti mendadak, kemungkinan terlalu berat untuk RAM server"));
            }
            _ => None,
        };
        if let Some(error) = error {
            page.error_count += 1;
            if page.errors.len() < MAX_ERRORS {
                page.errors.push(error.lines().next().unwrap_or_default().to_owned());
            }
        }
        Ok(())
    }
}
