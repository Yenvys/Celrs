//! Chat with the owner's own claude.ai account, using the login cookie of the web page.
//!
//! Ported from the Claude feature of the Cel bot.

use crate::downloader::http::{self, DEFAULT_UA, MAX_MEDIA_BYTES, MultipartValue, percent_encode};
use crate::media_ops::IncomingMedia;
use cel_core::messages;
use cel_plugin_api::{BotError, BotResult, IncomingMessage, find_plugin};
use cel_router::parse_command_with_options;
use cel_store::{ClaudeSettings, RuntimeState};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use ureq::Agent;

const HOST: &str = "https://claude.ai";
/// A long answer takes far more time than the shared HTTP client allows.
const TIMEOUT: Duration = Duration::from_secs(180);
const FIRST_PARENT: &str = "00000000-0000-4000-8000-000000000000";
const OUTPUTS: &str = "/mnt/user-data/outputs/";
const MAX_QUOTED_CHARS: usize = 3000;
const MAX_ANSWERS: usize = 500;
const EFFORTS: [&str; 5] = ["low", "medium", "high", "extra", "max"];
const FAMILIES: [&str; 4] = ["haiku", "sonnet", "opus", "fable"];

/// Cookies worth keeping. The others belong to one browser visit and Cloudflare rejects them elsewhere.
const LOGIN_COOKIES: [&str; 8] = [
    "sessionKey",
    "sessionKeyLC",
    "routingHint",
    "anthropic-device-id",
    "lastActiveOrg",
    "activitySessionId",
    "ion-vk",
    "__Host-chat-host",
];

const PERSONA: &str = "Kamu adalah teman ngobrol yang asik, santai, cerdas, dan nyambung di WhatsApp. \
Ngobrol lah dengan bahasa Indonesia sehari-hari yang natural seperti manusia beneran chatting sama teman di WA \
(pakai aku/kamu yang akrab dan luwes, jangan kaku seperti robot atau customer service). \
Kalau pertanyaannya santai, jawab singkat-ngalir seperti chat WA biasa; kalau pertanyaannya teknis/serius, \
tetap jawab akurat, rapi, dan jelas tapi tetap terasa manusiawi.

ATURAN GAYA & FORMAT WHATSAPP (WAJIB DIPATUHI):
- JANGAN terlalu sering pakai emoji. Biasakan balas TANPA emoji.
- HINDARI pola tulisan khas AI: jangan pakai pembuka/penutup klise ('Tentu!', 'Berikut adalah...', 'Semoga membantu!'), \
jangan selalu bikin daftar berpoin dengan pola '*Judul Poin:* penjelasan', dan jangan bertele-tele.
- JANGAN pakai heading (#), bold dua bintang (**teks**), garis pemisah (---), link [teks](url), atau tabel Markdown.
- Pakai format asli WhatsApp saja: *tebal* (satu bintang), _miring_, ~coret~, `kode` / ```blok kode```, dan list pakai `-` atau `1.`.
- Jika butuh menampilkan tautan, tulis langsung URL-nya.";

static AGENT: LazyLock<Agent> = LazyLock::new(|| {
    Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
});

/// Cookies the site handed out since the bot started. They win over the saved ones.
static FRESH_COOKIES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
static MODELS: Mutex<Vec<Model>> = Mutex::new(Vec::new());
/// Message ids of the latest answers, so a plain reply to one of them continues the conversation.
static ANSWERS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn fail<T>(why: impl Into<String>) -> BotResult<T> {
    Err(BotError::PluginExec(why.into()))
}

pub(crate) fn remember_answer(message_id: String) {
    let mut answers = lock(&ANSWERS);
    if answers.len() >= MAX_ANSWERS {
        answers.pop_front();
    }
    answers.push_back(message_id);
}

pub(crate) fn is_answer(message_id: &str) -> bool {
    lock(&ANSWERS).iter().any(|id| id == message_id)
}

/// Turns the owner's plain reply to an answer into the next question.
pub(crate) fn continue_from_reply(incoming: &mut IncomingMessage, prefixes: &[String], no_prefix: bool) {
    if !incoming.caller.is_owner || !incoming.quoted.as_ref().is_some_and(|q| is_answer(&q.id)) {
        return;
    }
    let bare_sigil = incoming.caller.is_self_chat && !incoming.is_forwarded;
    let is_command = parse_command_with_options(&incoming.body, prefixes, no_prefix, bare_sigil)
        .is_ok_and(|parsed| parsed.used_prefix || find_plugin(&parsed.command).is_some());
    if !is_command {
        let prefix = prefixes.first().map_or("", String::as_str);
        // `--` keeps "hapus baris kedua" a question instead of a setting.
        incoming.body = format!("{prefix}claude -- {}", incoming.body);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Answer {
    pub(crate) text: String,
    pub(crate) files: Vec<OutputFile>,
    /// Whether Claude wrote it, unlike the outcome of a setting.
    pub(crate) from_claude: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OutputFile {
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) bytes: Vec<u8>,
}

struct Reply {
    status: u16,
    mime: String,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or_default()
    }
}

struct Mode {
    model: String,
    effort: String,
}

struct Claude<'a> {
    host: &'a str,
    state: &'a RuntimeState,
    settings: ClaudeSettings,
}

/// `request` is everything after the command: a question or one of the settings. `media` is only called for a question.
pub(crate) fn run(
    state: &RuntimeState,
    request: &str,
    quoted: &str,
    media: impl FnOnce() -> BotResult<Option<IncomingMedia>>,
) -> BotResult<Answer> {
    Claude { host: HOST, state, settings: state.claude() }.run(request, quoted, media)
}

/// Apart from `run`, whose answer quotes the message of the owner and so would repeat the cookie.
pub(crate) fn set_cookie(state: &RuntimeState, raw: &str) -> BotResult<String> {
    Claude { host: HOST, state, settings: state.claude() }.set_cookie(raw)
}

fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim())
}

impl Claude<'_> {
    fn run(
        mut self,
        request: &str,
        quoted: &str,
        media: impl FnOnce() -> BotResult<Option<IncomingMedia>>,
    ) -> BotResult<Answer> {
        let (word, rest) = split_word(request);
        let word = word.to_ascii_lowercase();
        if !self.settings.cookie.contains("sessionKey=") {
            return fail("cookie Claude belum dipasang. Pasang lewat _claude setcookie <cookie>_");
        }
        match word.as_str() {
            "setorg" => self.set_org(rest).map(done),
            "setmodel" => self.set_model(rest).map(done),
            "seteffort" => self.set_effort(rest).map(done),
            "setthinking" => self.set_thinking(rest).map(done),
            "setchat" | "use" => self.use_chat(rest).map(done),
            "rename" | "ren" => self.rename(rest).map(done),
            "pin" => self.pin(rest, true).map(done),
            "unpin" => self.pin(rest, false).map(done),
            "del" | "delete" | "hapus" => self.delete(rest).map(done),
            // Followed by more words, these are the start of a question.
            "models" | "model" if rest.is_empty() => self.list_models().map(plain),
            "list" | "chats" if rest.is_empty() => self.list_chats().map(plain),
            "new" | "reset" => self.start(rest, word == "reset"),
            _ => self.ask(if word == "--" { rest } else { request.trim() }, quoted, media()?.as_ref()),
        }
    }

    fn save(&mut self, change: impl Fn(&mut ClaudeSettings)) -> BotResult<()> {
        change(&mut self.settings);
        self.state.update_claude(change)
    }

    // ---- settings ----

    fn set_cookie(&mut self, raw: &str) -> BotResult<String> {
        let cookies = parse_cookies(raw);
        if !cookies.iter().any(|(name, _)| name == "sessionKey") {
            return fail("cookie-nya harus berisi _sessionKey_ dari claude.ai, contohnya _claude setcookie sk-ant-sid01-..._");
        }
        lock(&FRESH_COOKIES).clear();
        let cookie = cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ");
        self.settings.cookie.clone_from(&cookie);

        // Asking for the organization also proves that the cookie works, so a bad one is never saved.
        let list = self.request("GET", "/api/organizations", None)?.json();
        let ids: Vec<&str> = list.as_array().into_iter().flatten().filter_map(|org| org["uuid"].as_str()).collect();
        let last = cookie_value(&cookie, "lastActiveOrg");
        let Some(org) = ids.iter().find(|id| Some(**id) == last).or(ids.first()).map(|id| (*id).to_owned()) else {
            return fail("akun Claude ini tidak punya organisasi yang bisa dipakai");
        };
        self.save(|s| {
            if s.org != org {
                // The conversation belongs to the previous account.
                s.chat.clear();
            }
            s.cookie.clone_from(&cookie);
            s.org.clone_from(&org);
        })?;
        let next = if self.settings.chat.is_empty() { "\nLanjut buat obrolan lewat _claude new_." } else { "" };
        Ok(format!("Cookie Claude berfungsi dan sudah disimpan.{next}"))
    }

    fn set_org(&mut self, raw: &str) -> BotResult<String> {
        let Some(org) = find_uuid(raw) else {
            return fail("isi ID organisasinya, contohnya _claude setorg xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx_");
        };
        self.save(|s| org.clone_into(&mut s.org))?;
        Ok(format!("Organisasi Claude diganti ke {org}."))
    }

    fn set_model(&mut self, raw: &str) -> BotResult<String> {
        let models = self.models()?;
        let Some((model, "")) = pick_model(&models, raw) else {
            return fail("model itu tidak ada. Lihat daftarnya lewat _claude models_");
        };
        self.save(|s| s.model.clone_from(&model.id))?;
        Ok(format!("Model bawaan Claude sekarang *{}*.", model.name))
    }

    fn set_effort(&mut self, raw: &str) -> BotResult<String> {
        let effort = raw.to_ascii_lowercase();
        if !EFFORTS.contains(&effort.as_str()) {
            return fail(format!("pilih salah satu: _{}_", EFFORTS.join(", ")));
        }
        self.save(|s| s.effort.clone_from(&effort))?;
        Ok(format!("Effort bawaan Claude sekarang *{effort}*."))
    }

    fn set_thinking(&mut self, raw: &str) -> BotResult<String> {
        let on = match raw.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" => true,
            "off" | "false" | "0" => false,
            _ => return fail("pilih _on_ atau _off_"),
        };
        self.save(|s| s.thinking = on)?;
        Ok(format!("Thinking Claude sekarang *{}*.", if on { "ON" } else { "OFF" }))
    }

    // ---- conversations ----

    fn use_chat(&mut self, raw: &str) -> BotResult<String> {
        let Some(chat) = find_uuid(raw) else {
            return fail("isi link atau ID obrolannya, contohnya _claude use https://claude.ai/chat/..._");
        };
        let detail = self.detail(chat)?;
        self.save(|s| {
            s.briefed = s.briefed && s.chat == chat;
            chat.clone_into(&mut s.chat);
        })?;
        Ok(format!("Obrolan aktif sekarang *{}*.", title(&detail)))
    }

    /// The chat named in `raw` and the words after it, or the active chat and all of `raw`.
    fn target<'r>(&self, raw: &'r str) -> BotResult<(String, &'r str)> {
        let (first, rest) = split_word(raw);
        match find_uuid(first) {
            Some(chat) => Ok((chat.to_owned(), rest)),
            None if self.settings.chat.is_empty() => fail("belum ada obrolan aktif, sebutkan link obrolannya"),
            None => Ok((self.settings.chat.clone(), raw)),
        }
    }

    fn rename(&self, raw: &str) -> BotResult<String> {
        let (chat, name) = self.target(raw)?;
        if name.is_empty() {
            return fail("isi nama barunya, contohnya _claude rename obrolan koding_");
        }
        self.request("PUT", &self.chat_path(&chat), Some(&json!({ "name": name })))?;
        Ok(format!("Nama obrolan diganti jadi *{name}*."))
    }

    fn pin(&self, raw: &str, pinned: bool) -> BotResult<String> {
        let (chat, _) = self.target(raw)?;
        let path = format!("{}?rendering_mode=raw", self.chat_path(&chat));
        self.request("PUT", &path, Some(&json!({ "is_starred": pinned })))?;
        Ok(if pinned { "Obrolan disematkan." } else { "Sematan obrolan dilepas." }.to_owned())
    }

    fn delete(&mut self, raw: &str) -> BotResult<String> {
        let Some(chat) = find_uuid(raw) else {
            return fail("sebutkan link atau ID obrolan yang mau dihapus, contohnya _claude del https://claude.ai/chat/..._");
        };
        let detail = self.detail(chat)?;
        self.request("DELETE", &self.chat_path(chat), Some(&detail))?;
        if self.settings.chat == chat {
            self.save(|s| s.chat.clear())?;
        }
        Ok(format!("Obrolan *{}* dihapus.", title(&detail)))
    }

    fn list_chats(&self) -> BotResult<String> {
        let path = format!(
            "{}/chat_conversations_v2?limit=30&offset=0&archived=false&light_settings=true&consistency=eventual",
            self.org_path()
        );
        let mut answer = self.request("GET", &path, None)?.json();
        let list = if answer.is_array() { answer.take() } else { answer["data"].take() };
        let mut chats: Vec<&Value> = list.as_array().into_iter().flatten().collect();
        if chats.is_empty() {
            return Ok("Belum ada obrolan Claude.".to_owned());
        }
        let is_active = |chat: &Value| chat["uuid"] == self.settings.chat.as_str();
        chats.sort_by_key(|chat| (chat["is_starred"] != true, !is_active(chat)));
        let cards = chats.iter().enumerate().map(|(i, chat)| {
            let tags: Vec<&str> =
                [(is_active(chat), "aktif"), (chat["is_starred"] == true, "disematkan")].into_iter().filter(|t| t.0).map(|t| t.1).collect();
            let tags = if tags.is_empty() { String::new() } else { format!(" _({})_", tags.join(", ")) };
            let model = short_id(chat["model"].as_str().unwrap_or(&self.settings.model));
            let day = chat["updated_at"].as_str().and_then(|at| at.get(..10)).unwrap_or("-");
            let id = chat["uuid"].as_str().unwrap_or_default();
            format!("*{}. {}*{tags}\n> {model} · {day}\n> https://claude.ai/chat/{id}", i + 1, title(chat))
        });
        Ok(format!("♯ *OBROLAN CLAUDE*\n\n{}", cards.collect::<Vec<_>>().join("\n\n")))
    }

    /// `new` leaves the active conversation alone unless there is none or `-use` is given.
    fn start(&mut self, raw: &str, activate: bool) -> BotResult<Answer> {
        let activate = activate || self.settings.chat.is_empty() || raw.split_whitespace().any(|w| w == "-use");
        let words: Vec<&str> = raw.split_whitespace().filter(|w| *w != "-use").collect();
        let question = if words.is_empty() { "obrolan baru".to_owned() } else { words.join(" ") };
        let chat = uuid();
        let mode = Mode { model: self.settings.model.clone(), effort: self.settings.effort.clone() };
        let mut answer = self.send(&chat, true, &question, &[], &mode)?;

        let named = self.request("POST", &format!("{}/title", self.chat_path(&chat)), Some(&json!({ "message_content": question, "recent_titles": [] })));
        let name = named.ok().and_then(|n| n.json()["title"].as_str().map(str::to_owned)).unwrap_or(question);
        if activate {
            self.save(|s| {
                s.chat.clone_from(&chat);
                s.briefed = true;
            })?;
        }
        // Replies go to the active conversation, so only an answer from that one may be continued.
        answer.from_claude = activate;
        let active = if activate { " dan jadi obrolan aktif" } else { "" };
        let made = messages::ok(&format!("Obrolan *{name}* dibuat{active}.\nhttps://claude.ai/chat/{chat}"));
        answer.text = format!("{made}\n\n{}", answer.text);
        Ok(answer)
    }

    // ---- questions ----

    fn ask(&mut self, request: &str, quoted: &str, media: Option<&IncomingMedia>) -> BotResult<Answer> {
        if self.settings.chat.is_empty() {
            return fail("belum ada obrolan aktif. Buat lewat _claude new_ atau pilih lewat _claude use <link>_");
        }
        // Without the list only the names of models are not understood, so the question still goes out.
        let models = self.models().unwrap_or_default();
        let mut mode = Mode { model: self.settings.model.clone(), effort: self.settings.effort.clone() };
        let mut question = request;
        if let Some((model, rest)) = pick_model(&models, request) {
            mode.model.clone_from(&model.id);
            let (word, after) = split_word(rest);
            let effort = word.to_ascii_lowercase();
            question = if EFFORTS.contains(&effort.as_str()) {
                mode.effort = effort;
                after
            } else {
                rest
            };
        }
        let quoted: String = quoted.chars().take(MAX_QUOTED_CHARS).collect();
        let question = match (question, media) {
            ("", Some(_)) => "Lihat dan jelaskan isi lampiran ini dengan bahasa santai.",
            ("", None) if quoted.is_empty() => return fail("isi pertanyaannya setelah nama model"),
            ("", None) => "Jelaskan atau tanggapi pesan ini.",
            (question, _) => question,
        };
        let question = if quoted.is_empty() {
            question.to_owned()
        } else {
            format!("[Konteks pesan yang dibalas: \"{quoted}\"]\n\n{question}")
        };

        let chat = self.settings.chat.clone();
        let file = media.map(|media| self.upload(&chat, media)).transpose()?;
        let answer = self.send(&chat, false, &question, file.as_slice(), &mode)?;
        if !self.settings.briefed {
            self.save(|s| s.briefed = true)?;
        }
        Ok(answer)
    }

    fn upload(&self, chat: &str, media: &IncomingMedia) -> BotResult<String> {
        let url = format!("{}{}/conversations/{chat}/wiggle/upload-file", self.host, self.org_path());
        let mime = media.mime.split(';').next().unwrap_or_default().trim();
        let file = MultipartValue::File { filename: &media.filename, mime, bytes: &media.bytes };
        let headers = self.headers();
        let headers: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
        let (status, bytes) = http::post_multipart(&url, &[("file", file)], &headers, 1024 * 1024)
            .map_err(|_| BotError::PluginExec("file-nya gagal dikirim ke Claude".to_owned()))?;
        let answer = accept(Reply { status, mime: String::new(), bytes })?.json();
        match answer["file_uuid"].as_str().or(answer["uuid"].as_str()) {
            Some(id) => Ok(id.to_owned()),
            None => fail("Claude tidak mau menerima file ini"),
        }
    }

    fn send(&self, chat: &str, is_new: bool, question: &str, files: &[String], mode: &Mode) -> BotResult<Answer> {
        let thinking = if self.settings.thinking { "auto" } else { "off" };
        let paprika = self.settings.thinking.then_some("auto");
        let (human, assistant) = (uuid(), uuid());
        let prompt = if is_new || !self.settings.briefed {
            format!("[Instruksi Gaya Bicara:\n{PERSONA}]\n\nPesan user: {question}")
        } else {
            question.to_owned()
        };
        let mut payload = json!({
            "prompt": prompt,
            "timezone": "Asia/Jakarta",
            "locale": "id-ID",
            "model": mode.model,
            "effort": mode.effort,
            "thinking_mode": thinking,
            "turn_message_uuids": { "human_message_uuid": human, "assistant_message_uuid": assistant },
            "attachments": [],
            "files": files,
            "sync_sources": [],
            "completion_request_id": uuid(),
            "rendering_mode": "messages",
            "tools": [
                { "type": "web_search_v0", "name": "web_search" },
                { "type": "artifacts_v0", "name": "artifacts" },
                { "type": "repl_v0", "name": "repl" },
            ],
        });
        if is_new {
            payload["create_conversation_params"] = json!({
                "name": "",
                "model": mode.model,
                "include_conversation_preferences": true,
                "paprika_mode": paprika,
                "compass_mode": null,
                "tool_search_mode": "auto",
                "is_temporary": false,
                "enabled_imagine": true,
            });
        } else {
            let detail = self.detail(chat)?;
            payload["parent_message_uuid"] = json!(detail["current_leaf_message_uuid"].as_str().unwrap_or(FIRST_PARENT));
            let mut settings = detail["settings"].clone();
            let same = detail["model"] == mode.model.as_str()
                && settings["effort_level"] == mode.effort.as_str()
                && settings["thinking_mode"] == thinking;
            if !same {
                if !settings.is_object() {
                    settings = json!({});
                }
                settings["effort_level"] = json!(mode.effort);
                settings["thinking_mode"] = json!(thinking);
                settings["paprika_mode"] = json!(paprika);
                let path = format!("{}?rendering_mode=raw", self.chat_path(chat));
                // The question names the model too, so a refusal here does not stop it.
                let _ = self.request("PUT", &path, Some(&json!({ "model": mode.model, "settings": settings })));
            }
        }

        let reply = self.request("POST", &format!("{}/completion", self.chat_path(chat)), Some(&payload))?;
        let stream = String::from_utf8_lossy(&reply.bytes);
        let mut text = read_stream(&stream)?;

        // The finished message names the files whole, while the stream may cut a name in two.
        let detail = self.detail(chat).unwrap_or_default();
        let message = detail["chat_messages"].as_array().into_iter().flatten().find(|m| {
            m["sender"] == "assistant" && (m["uuid"] == assistant.as_str() || m["parent_message_uuid"] == human.as_str())
        });
        if text.trim().is_empty() {
            let parts = message.and_then(|m| m["content"].as_array()).into_iter().flatten().filter_map(|part| part["text"].as_str());
            text = parts.collect::<Vec<_>>().join("\n");
        }
        let (files, missing) = self.download_outputs(chat, &message.map_or_else(|| stream.to_string(), Value::to_string));
        let mut text = crate::gemini::whatsapp(&text, &[("**", '*')]);
        if !missing.is_empty() {
            text = format!("{text}\n\n> File yang gagal diambil: {}", missing.join(", "));
        }
        if text.is_empty() {
            if files.is_empty() {
                return fail("Claude tidak memberi jawaban, coba kirim ulang");
            }
            text = format!("{} file dari Claude", files.len());
        }
        Ok(Answer { text: text.trim().to_owned(), files, from_claude: true })
    }

    /// The files Claude made, and the names of those that could not be fetched.
    fn download_outputs(&self, chat: &str, message: &str) -> (Vec<OutputFile>, Vec<String>) {
        let (mut files, mut missing) = (Vec::new(), Vec::new());
        for path in output_paths(message) {
            let url = format!("{}/conversations/{chat}/wiggle/download-file?path={}", self.org_path(), percent_encode(&path));
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            match self.fetch("GET", &url, None) {
                Ok(reply) if reply.status == 200 => files.push(OutputFile { name, mime: reply.mime, bytes: reply.bytes }),
                // A folder, or a draft that Claude removed again.
                Ok(reply) if matches!(reply.status, 400 | 404) => {}
                _ => missing.push(name),
            }
        }
        (files, missing)
    }

    // ---- models ----

    fn models(&self) -> BotResult<Vec<Model>> {
        let known = lock(&MODELS).clone();
        if known.is_empty() { self.fetch_models() } else { Ok(known) }
    }

    fn fetch_models(&self) -> BotResult<Vec<Model>> {
        let org = &self.settings.org;
        let mut path = format!(
            "/edge-api/bootstrap/{org}/app_start?statsig_hashing_algorithm=djb2&growthbook_format=sdk&include_system_prompts=false"
        );
        for part in ["cowork", "ccd", "ccr", "code", "code_projects_coordinator", "code_projects_threads"] {
            path += &format!("&model_selector_texts=safeguard_fallback_notices:{part}");
        }
        let answer = self.request("GET", &path, None)?.json();
        let members = answer["account"]["memberships"].as_array().cloned().unwrap_or_default();
        let own = members.iter().find(|m| m["organization"]["uuid"] == org.as_str()).or(members.first());
        let models = own.map(|m| read_models(&m["organization"]["claude_ai_bootstrap_models_config"])).unwrap_or_default();
        if models.is_empty() {
            return fail("daftar model Claude tidak bisa dibaca");
        }
        lock(&MODELS).clone_from(&models);
        Ok(models)
    }

    fn list_models(&self) -> BotResult<String> {
        let models = self.fetch_models()?;
        let rows = models.iter().enumerate().map(|(i, model)| {
            let tags: Vec<&str> =
                [(model.id == self.settings.model, "bawaan"), (model.inactive, "nonaktif")].into_iter().filter(|t| t.0).map(|t| t.1).collect();
            let tags = if tags.is_empty() { String::new() } else { format!(" _({})_", tags.join(", ")) };
            let call = model_names(model, &models).pop().unwrap_or_default();
            format!("*{}. {}*{tags}\n> panggil: _{call}_", i + 1, model.name)
        });
        let ClaudeSettings { model, effort, thinking, .. } = &self.settings;
        Ok(format!(
            "♯ *MODEL CLAUDE*\n> Bawaan: {} · effort {effort} · thinking {}\n\n{}",
            short_id(model),
            if *thinking { "on" } else { "off" },
            rows.collect::<Vec<_>>().join("\n")
        ))
    }

    // ---- transport ----

    fn org_path(&self) -> String {
        format!("/api/organizations/{}", self.settings.org)
    }

    fn chat_path(&self, chat: &str) -> String {
        format!("{}/chat_conversations/{chat}", self.org_path())
    }

    fn detail(&self, chat: &str) -> BotResult<Value> {
        let path = format!(
            "{}?tree=True&rendering_mode=messages&render_all_tools=true&include_inline_comparison=true&renders_source_card=true&consistency=eventual",
            self.chat_path(chat)
        );
        Ok(self.request("GET", &path, None)?.json())
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        let saved = &self.settings.cookie;
        let mut cookies: BTreeMap<String, String> = split_cookies(saved).map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
        cookies.extend(lock(&FRESH_COOKIES).clone());
        let cookies: Vec<String> = cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
        vec![
            ("Accept", "*/*".to_owned()),
            ("Accept-Language", "id-ID,id;q=0.6".to_owned()),
            ("Cookie", cookies.join("; ")),
            ("Origin", HOST.to_owned()),
            ("Referer", format!("{HOST}/new")),
            ("anthropic-client-build", "1795671821".to_owned()),
            ("anthropic-client-platform", "web_claude_ai".to_owned()),
            ("anthropic-client-sha", "d83bc4b46d1ea59d7f4f67e70dc019ed7a9a6446".to_owned()),
            ("anthropic-client-version", "1.0.0".to_owned()),
            ("anthropic-device-id", cookie_value(saved, "anthropic-device-id").unwrap_or_default().to_owned()),
            ("x-activity-session-id", cookie_value(saved, "activitySessionId").unwrap_or_default().to_owned()),
        ]
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> BotResult<Reply> {
        accept(self.fetch(method, path, body)?)
    }

    fn fetch(&self, method: &str, path: &str, body: Option<&Value>) -> BotResult<Reply> {
        // The original errors quote the whole address, which holds the ids of the account.
        let offline = |_| BotError::PluginExec("Claude tidak bisa dihubungi atau terlalu lama menjawab".to_owned());
        let invalid = |_| BotError::PluginExec("cookie Claude berisi karakter yang tidak bisa dipakai, pasang ulang".to_owned());
        let mut request = ureq::http::Request::builder().method(method).uri(format!("{}{path}", self.host)).header("User-Agent", DEFAULT_UA);
        for (name, value) in self.headers() {
            request = request.header(name, value);
        }
        let response = match body {
            Some(body) => AGENT.run(request.header("Content-Type", "application/json").body(body.to_string()).map_err(invalid)?),
            None => AGENT.run(request.body(()).map_err(invalid)?),
        }
        .map_err(offline)?;

        let fresh = http::collect_cookies(response.headers());
        lock(&FRESH_COOKIES).extend(fresh.iter().filter_map(|c| c.split_once('=')).map(|(name, value)| (name.to_owned(), value.to_owned())));
        let status = response.status().as_u16();
        let mime = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream");
        let mime = mime.split(';').next().unwrap_or_default().trim().to_owned();
        let bytes = response.into_body().into_with_config().limit(MAX_MEDIA_BYTES).read_to_vec().map_err(offline)?;
        Ok(Reply { status, mime, bytes })
    }
}

fn plain(text: String) -> Answer {
    Answer { text, ..Answer::default() }
}

fn done(text: String) -> Answer {
    plain(messages::ok(&text))
}

fn title(chat: &Value) -> &str {
    chat["name"].as_str().filter(|name| !name.is_empty()).unwrap_or("Tanpa Judul")
}

fn accept(reply: Reply) -> BotResult<Reply> {
    if (200..300).contains(&reply.status) { Ok(reply) } else { fail(refusal(reply.status, &reply.json())) }
}

fn refusal(status: u16, answer: &Value) -> String {
    let error = &answer["error"];
    let why = error["message"].as_str().map_or_else(|| format!("HTTP {status}"), str::to_owned);
    if status == 429 || error["type"] == "rate_limit_error" {
        "akun Claude sedang kena batas pemakaian, coba lagi nanti".to_owned()
    } else if matches!(status, 401 | 403) {
        format!("Claude menolak akses ({why}). Kalau cookie-nya kedaluwarsa, pasang lagi lewat _claude setcookie <cookie>_")
    } else {
        format!("Claude menolak permintaan ini ({why})")
    }
}

fn read_stream(stream: &str) -> BotResult<String> {
    let mut text = String::new();
    for data in stream.lines().filter_map(|line| line.strip_prefix("data:")) {
        let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
        if event["type"] == "error" {
            return fail(refusal(200, &event));
        }
        if event["delta"]["type"] == "text_delta" {
            text += event["delta"]["text"].as_str().unwrap_or_default();
        }
    }
    Ok(text)
}

/// Everything in `message` that may be a file of Claude. Some of it may not exist.
fn output_paths(message: &str) -> Vec<String> {
    let message = message.replace("%2F", "/");
    let mut paths: Vec<String> = Vec::new();
    for (at, _) in message.match_indices(OUTPUTS) {
        let rest = &message[at + OUTPUTS.len()..];
        let word = rest.split(|c: char| !(c.is_ascii_alphanumeric() || "._-/".contains(c))).next();
        // A name with spaces can only be told from the text around it when the path is a JSON string of its own.
        let whole = rest.split(['"', '\\']).next().filter(|_| message[..at].ends_with('"'));
        for name in [word, whole].into_iter().flatten() {
            let name = name.trim_end_matches(['.', '/']);
            let path = format!("{OUTPUTS}{name}");
            if !name.is_empty() && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

// ---- cookies and ids ----

/// Reads a bare session key, a `Cookie` header, or rows copied from the browser's cookie table.
fn parse_cookies(raw: &str) -> Vec<(String, String)> {
    let mut cookies: Vec<(String, String)> = raw
        .split(['\n', ';'])
        .filter_map(|part| {
            let part = part.trim();
            if part.starts_with("sk-ant-") {
                return Some(("sessionKey".to_owned(), part.to_owned()));
            }
            let (name, value) = part.split_once(['\t', '=', ' '])?;
            let value = value.trim().split('\t').next()?.trim();
            (LOGIN_COOKIES.contains(&name) && !value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
        })
        .collect();
    for name in ["anthropic-device-id", "activitySessionId"] {
        if !cookies.iter().any(|(known, _)| known == name) {
            cookies.push((name.to_owned(), uuid()));
        }
    }
    cookies
}

fn split_cookies(cookie: &str) -> impl Iterator<Item = (&str, &str)> {
    cookie.split("; ").filter_map(|pair| pair.split_once('='))
}

fn cookie_value<'c>(cookie: &'c str, name: &str) -> Option<&'c str> {
    split_cookies(cookie).find(|(known, _)| *known == name).map(|(_, value)| value)
}

fn find_uuid(text: &str) -> Option<&str> {
    let is_uuid = |bytes: &[u8]| {
        bytes.iter().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { *b == b'-' } else { b.is_ascii_hexdigit() })
    };
    let at = text.as_bytes().windows(36).position(is_uuid)?;
    text.get(at..at + 36)
}

/// A random version 4 id.
fn uuid() -> String {
    let bits = rand::random::<u128>() & !(0xf << 76) & !(0xc << 60) | (0x4 << 76) | (0x8 << 60);
    let hex = format!("{bits:032x}");
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

// ---- names of models ----

#[derive(Debug, Clone, PartialEq, Eq)]
struct Model {
    id: String,
    name: String,
    inactive: bool,
}

impl Model {
    fn family(&self) -> Option<&'static str> {
        let text = format!("{} {}", self.id, self.name).to_lowercase();
        FAMILIES.into_iter().find(|family| text.contains(family))
    }

    fn version(&self) -> Option<&str> {
        let from = &self.name[self.name.find(|c: char| c.is_ascii_digit())?..];
        let end = from.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(from.len());
        Some(from[..end].trim_end_matches('.'))
    }
}

fn read_models(list: &Value) -> Vec<Model> {
    let read = |model: &Value| {
        let id = model["model"].as_str()?.to_owned();
        let name = model["name"].as_str().unwrap_or(&id).to_owned();
        Some(Model { id, name, inactive: model["inactive"] == true })
    };
    list.as_array().into_iter().flatten().filter_map(read).collect()
}

/// Drops the release date: `claude-haiku-4-5-20251001` is known as `claude-haiku-4-5`.
fn short_id(id: &str) -> &str {
    let id = id.strip_suffix("-claude-ai").unwrap_or(id);
    match id.rsplit_once('-') {
        Some((short, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => short,
        _ => id,
    }
}

/// Everything a model answers to, the handiest one last.
fn model_names(model: &Model, all: &[Model]) -> Vec<String> {
    let mut names = vec![model.id.to_lowercase(), short_id(&model.id).to_lowercase()];
    if let (Some(family), Some(version)) = (model.family(), model.version()) {
        names.push(format!("{family}-{}", version.replace('.', "-")));
        names.push(format!("{family}{version}"));
        names.push(format!("{family}{}", version.replace('.', "")));
        names.push(format!("{family} {version}"));
        let active = all.iter().filter(|m| !m.inactive && m.family() == Some(family)).count();
        if !model.inactive && active == 1 {
            names.push(family.to_owned());
        }
    }
    names
}

/// The model `text` starts with and the words after its name.
fn pick_model<'m, 't>(models: &'m [Model], text: &'t str) -> Option<(&'m Model, &'t str)> {
    let mut best: Option<(&Model, &str, usize)> = None;
    for model in models {
        for name in model_names(model, models) {
            let Some((head, rest)) = text.split_at_checked(name.len()) else { continue };
            let ends = rest.is_empty() || rest.starts_with(char::is_whitespace);
            if ends && head.eq_ignore_ascii_case(&name) && best.is_none_or(|(.., len)| name.len() > len) {
                best = Some((model, rest.trim(), name.len()));
            }
        }
    }
    best.map(|(model, rest, _)| (model, rest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cel_plugin_api::{BotMode, Caller, QuotedMessage};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const ORG: &str = "11111111-1111-4111-8111-111111111111";
    const CHAT: &str = "22222222-2222-4222-8222-222222222222";

    fn models() -> Vec<Model> {
        read_models(&json!([
            { "model": "claude-haiku-5-5", "name": "Haiku 5.5" },
            { "model": "claude-opus-5-6", "name": "Opus 5.6" },
            { "model": "claude-opus-5-5", "name": "Opus 5.5" },
            { "model": "claude-sonnet-5-6", "name": "Sonnet 5.6" },
            { "model": "claude-sonnet-4-5-20250929", "name": "Sonnet 4.5", "inactive": true },
        ]))
    }

    #[test]
    fn only_login_cookies_are_kept() {
        let names = |raw: &str| parse_cookies(raw).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        let ids = ["anthropic-device-id", "activitySessionId"];
        assert_eq!(names("sk-ant-sid01-a_b"), ["sessionKey", ids[0], ids[1]]);
        assert_eq!(names("cf_clearance=x; sessionKey=sk-ant-1; anthropic-device-id=d"), ["sessionKey", ids[0], ids[1]]);
        assert_eq!(names("halo"), ids);

        let table = parse_cookies("sessionKey\tsk-ant-1\t.claude.ai\t/\n__cf_bm\ty\t.claude.ai\nlastActiveOrg\torg\t.claude.ai");
        assert_eq!(table[0], ("sessionKey".to_owned(), "sk-ant-1".to_owned()));
        assert_eq!(table[1], ("lastActiveOrg".to_owned(), "org".to_owned()));
    }

    #[test]
    fn ids_are_found_in_links_and_made_as_version_4() {
        assert_eq!(find_uuid(&format!("https://claude.ai/chat/{CHAT}?x=1")), Some(CHAT));
        assert_eq!(find_uuid("obrolan é koding"), None);
        let id = uuid();
        assert_eq!(find_uuid(&id), Some(id.as_str()));
        assert!(id[14..].starts_with('4') && id[19..].starts_with(['8', '9', 'a', 'b']), "{id}");
        assert_ne!(id, uuid());
    }

    #[test]
    fn a_question_may_start_with_a_model() {
        let models = models();
        let pick = |text| pick_model(&models, text).map(|(model, rest)| (model.name.as_str(), rest));
        assert_eq!(pick("Sonnet high cek ini"), Some(("Sonnet 5.6", "high cek ini")));
        assert_eq!(pick("opus 5.5 cek"), Some(("Opus 5.5", "cek")));
        assert_eq!(pick("opus56"), Some(("Opus 5.6", "")));
        assert_eq!(pick("claude-sonnet-4-5 cek"), Some(("Sonnet 4.5", "cek")));
        // Two active versions, so the family alone does not say which.
        assert_eq!(pick("opus cek"), None);
        assert_eq!(pick("haikunya bagus"), None);
        assert_eq!(pick("é"), None);
    }

    #[test]
    fn files_are_found_by_their_path() {
        let message = r#"{"path":"/mnt/user-data/outputs/Laporan Akhir.pdf","text":"cek /mnt/user-data/outputs/a/b.zip.\n%2Fmnt%2Fuser-data%2Foutputs%2Fc.txt dan /mnt/user-data/outputs/"}"#;
        let names: Vec<String> = output_paths(message).iter().map(|path| path[OUTPUTS.len()..].to_owned()).collect();
        assert_eq!(names, ["Laporan", "Laporan Akhir.pdf", "a/b.zip", "c.txt"]);
    }

    #[test]
    fn an_error_in_the_stream_is_reported() {
        let stream = r#"data: {"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#;
        assert!(read_stream(stream).unwrap_err().to_string().contains("batas pemakaian"));
        assert!(refusal(403, &Value::Null).contains("setcookie"));
    }

    #[test]
    fn only_the_owner_continues_by_replying_to_an_answer() {
        remember_answer("CLAUDE1".to_owned());
        let body = |is_owner, id: &str, body: &str| {
            let mut incoming = IncomingMessage {
                caller: Caller { is_owner, ..Default::default() },
                body: body.to_owned(),
                quoted: Some(QuotedMessage { id: id.to_owned(), ..Default::default() }),
                ..Default::default()
            };
            continue_from_reply(&mut incoming, &[".".to_owned()], false);
            incoming.body
        };
        assert_eq!(body(true, "CLAUDE1", "hapus baris kedua"), ".claude -- hapus baris kedua");
        assert_eq!(body(true, "CLAUDE1", ".ping"), ".ping");
        assert_eq!(body(true, "LAIN", "halo"), "halo");
        assert_eq!(body(false, "CLAUDE1", "halo"), "halo");
    }

    type Requests = Arc<Mutex<Vec<(String, String)>>>;

    /// Stands in for claude.ai and records each request line with its body.
    fn serve() -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let requests = Requests::default();
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut reader = BufReader::new(stream.unwrap());
                let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                reader.read_line(&mut first).unwrap();
                while reader.read_line(&mut line).unwrap() > 2 {
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let answer = if first.contains("/completion ") {
                    "event: x\r\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"**Halo** \"}}\r\n\r\ndata: {\"delta\":{\"type\":\"text_delta\",\"text\":\"*Budi*\"}}\r\n".to_owned()
                } else if first.contains("/title ") {
                    json!({ "title": "Sapaan" }).to_string()
                } else if first.contains("/upload-file ") {
                    json!({ "file_uuid": "file-1" }).to_string()
                } else if first.contains("/download-file?") {
                    "isi".to_owned()
                } else if first.contains("app_start") {
                    let config = json!([{ "model": "claude-haiku-5-5", "name": "Haiku 5.5" }, { "model": "claude-opus-5-6", "name": "Opus 5.6" }]);
                    json!({ "account": { "memberships": [{ "organization": { "uuid": ORG, "claude_ai_bootstrap_models_config": config } }] } }).to_string()
                } else if first.starts_with("GET /api/organizations ") {
                    json!([{ "uuid": "other" }, { "uuid": ORG }]).to_string()
                } else {
                    let sent = seen.lock().unwrap().iter().rev().find(|(line, _): &&(String, String)| line.contains("/completion ")).map(|(_, body)| body.clone());
                    let sent: Value = sent.map(|body| serde_json::from_str(&body).unwrap()).unwrap_or_default();
                    json!({
                        "name": "Sapaan", "model": "claude-haiku-5-5", "current_leaf_message_uuid": "leaf",
                        "settings": { "effort_level": "low", "thinking_mode": "off" },
                        "chat_messages": [{
                            "sender": "assistant", "uuid": sent["turn_message_uuids"]["assistant_message_uuid"],
                            "content": [{ "type": "tool_result", "path": "/mnt/user-data/outputs/a.txt" }],
                        }],
                    }).to_string()
                };
                seen.lock().unwrap().push((first.trim_end().to_owned(), String::from_utf8_lossy(&body).into_owned()));
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
                reader.get_mut().write_all((head + &answer).as_bytes()).unwrap();
            }
        });
        (host, requests)
    }

    #[test]
    fn a_whole_conversation_works() {
        let path = std::env::temp_dir().join(format!("cel-claude-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let state = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        let (host, requests) = serve();
        let run = |request: &str, quoted: &str, media: Option<IncomingMedia>| {
            Claude { host: &host, state: &state, settings: state.claude() }.run(request, quoted, || Ok(media))
        };
        let last = |part: &str| -> (String, String) {
            requests.lock().unwrap().iter().rev().find(|(line, _)| line.contains(part)).cloned().unwrap()
        };
        let asked = || -> Value { serde_json::from_str(&last("/completion ").1).unwrap() };

        assert!(run("halo", "", None).unwrap_err().to_string().contains("setcookie"));
        let set_cookie = |raw: &str| Claude { host: &host, state: &state, settings: state.claude() }.set_cookie(raw);
        assert!(set_cookie("cf_clearance=x").is_err());
        set_cookie(&format!("sessionKey=sk-ant-1; lastActiveOrg={ORG}")).unwrap();
        assert_eq!(state.claude().org, ORG);
        assert!(run("halo", "", None).unwrap_err().to_string().contains("belum ada obrolan aktif"));

        // The first conversation becomes the active one.
        let made = run("new sapa aku", "", None).unwrap();
        assert!(made.from_claude && made.text.contains("*Sapaan*") && made.text.ends_with("*Halo* *Budi*"), "{}", made.text);
        let chat = state.claude().chat;
        assert!(asked()["prompt"].as_str().unwrap().contains("Instruksi Gaya Bicara"));
        assert_eq!(asked()["create_conversation_params"]["model"], "claude-haiku-5-5");

        let photo = IncomingMedia {
            bytes: b"foto".to_vec(),
            kind: crate::media_ops::SourceKind::Image,
            mime: "image/png".to_owned(),
            filename: "a.png".to_owned(),
            is_animated: false,
        };
        let answer = run("opus high apa ini?", "bumi datar", Some(photo)).unwrap();
        assert_eq!(answer.text, "*Halo* *Budi*");
        assert_eq!(answer.files, [OutputFile { name: "a.txt".to_owned(), mime: "text/plain".to_owned(), bytes: b"isi".to_vec() }]);
        let sent = asked();
        assert_eq!(sent["prompt"], "[Konteks pesan yang dibalas: \"bumi datar\"]\n\napa ini?");
        assert_eq!((&sent["model"], &sent["effort"]), (&json!("claude-opus-5-6"), &json!("high")));
        assert_eq!((&sent["files"], &sent["parent_message_uuid"]), (&json!(["file-1"]), &json!("leaf")));
        assert!(last("/upload-file ").1.contains("foto"));
        assert!(last("PUT ").1.contains("claude-opus-5-6"));

        // Another conversation does not take over, and a reply is never read as a setting.
        assert!(!run("new", "", None).unwrap().from_claude);
        assert_eq!(state.claude().chat, chat);
        run("-- hapus baris kedua", "", None).unwrap();
        assert_eq!(asked()["prompt"], "hapus baris kedua");

        assert!(run("setmodel gpt", "", None).is_err());
        run("setmodel opus", "", None).unwrap();
        assert_eq!(state.claude().model, "claude-opus-5-6");
        run("rename Belajar Rust", "", None).unwrap();
        assert_eq!(last("PUT "), (format!("PUT /api/organizations/{ORG}/chat_conversations/{chat} HTTP/1.1"), r#"{"name":"Belajar Rust"}"#.to_owned()));
        assert!(run("del", "", None).is_err());
        run(&format!("del https://claude.ai/chat/{chat}"), "", None).unwrap();
        assert!(last("DELETE ").0.contains(&chat));
        assert_eq!(state.claude().chat, "");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore = "butuh internet"]
    fn claude_ai_answers_a_wrong_login_with_a_reason() {
        let path = std::env::temp_dir().join(format!("cel-claude-live-{}.json", std::process::id()));
        let state = RuntimeState::load_or_init(&path, BotMode::SelfOnly).unwrap();
        let claude = Claude { host: HOST, state: &state, settings: ClaudeSettings { cookie: "sessionKey=sk-ant-salah".to_owned(), ..Default::default() } };
        let reply = claude.fetch("GET", "/api/organizations", None).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(reply.json()["error"]["message"].is_string(), "HTTP {}: {}", reply.status, String::from_utf8_lossy(&reply.bytes));
    }
}
