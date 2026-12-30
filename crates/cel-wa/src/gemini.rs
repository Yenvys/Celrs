//! Chat with Gemini through the endpoint of its own web page, without an account or a key.
//!
//! Ported from the "InduminaGemini" scraper. Credit: Indumina

use crate::downloader::http::{self, MultipartValue, TextResponse};
use crate::media_ops::IncomingMedia;
use cel_plugin_api::{BotError, BotResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const COOKIE_URL: &str = "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=maGuAc&source-path=%2F&bl=boq_assistant-bard-web-server_20250814.06_p1&f.sid=-7816331052118000090&hl=en-US&_reqid=173780&rt=c";
const COOKIE_CALL: &str = r#"[[["maGuAc","[0]",null,"generic"]]]"#;
const CHAT_URL: &str = "https://gemini.google.com/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate?bl=boq_assistant-bard-web-server_20250729.06_p0&f.sid=4206607810970164620&hl=en-US&_reqid=2813378&rt=c";
const CHAT_HEADER: (&str, &str) =
    ("x-goog-ext-525001261-jspb", r#"[1,null,null,null,"9ec249fc9ad08861",null,null,null,[4]]"#);

const UPLOAD_URL: &str = "https://content-push.googleapis.com/upload";
const UPLOAD_HEADER: (&str, &str) = ("Push-ID", "feeds/mcudyrk2a4khkz");
const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;

/// Stands in for pictures and widgets that only the web page can show.
const WIDGET_LINK: &str = "http://googleusercontent.com/";
const BASE_INSTRUCTION: &str = "Jawabanmu dibaca di chat WhatsApp. Pakai bahasa yang dipakai penanya. \
Jawab ringkas, kecuali diminta panjang. Jangan pakai tabel, heading, LaTeX, atau gambar.";

const SESSION_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_SESSIONS: usize = 256;

#[derive(Clone)]
struct Session {
    cookie: String,
    /// Ids of the conversation, the last answer and the chosen draft. Null starts a new conversation.
    resume: Value,
    /// The last file. Gemini cannot open it again by itself, so it goes along with every question.
    files: Value,
    instruction: String,
    used_at: Instant,
}

impl Session {
    fn new(instruction: &str) -> Self {
        Self {
            cookie: String::new(),
            resume: Value::Null,
            files: Value::Null,
            instruction: instruction.to_owned(),
            used_at: Instant::now(),
        }
    }
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn load(key: &str) -> Session {
    let map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    map.get(key).filter(|s| s.used_at.elapsed() < SESSION_TTL).cloned().unwrap_or_else(|| Session::new(""))
}

fn save(key: &str, session: Session) {
    let mut map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, s| s.used_at.elapsed() < SESSION_TTL);
    if map.len() >= MAX_SESSIONS
        && !map.contains_key(key)
        && let Some(oldest) = map.iter().min_by_key(|(_, s)| s.used_at).map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    map.insert(key.to_owned(), Session { used_at: Instant::now(), ..session });
}

/// Forgets the conversation. The next one follows `instruction`, which may be empty.
pub(crate) fn reset(key: &str, instruction: &str) {
    save(key, Session::new(instruction));
}

pub(crate) fn ask(key: &str, question: &str, media: Option<&IncomingMedia>) -> BotResult<String> {
    let mut session = load(key);
    if let Some(media) = media {
        session.files = upload(media)?;
    }
    let mut response = send(&mut session, question)?;
    let mut answer = read(&response.body);
    let mut note = "";
    if answer.is_none() && !session.resume.is_null() {
        // Google drops conversations after a while and then refuses to continue them.
        // An old file may be the reason, so only a new one comes along.
        let files = if media.is_some() { session.files } else { Value::Null };
        session = Session { files, ..Session::new(&session.instruction) };
        response = send(&mut session, question)?;
        answer = read(&response.body);
        note = "\n\n> Obrolan sebelumnya sudah tidak bisa dilanjutkan, jadi ini dimulai dari awal";
    }
    let (text, resume) = answer.ok_or_else(|| BotError::PluginExec(refusal(&response)))?;
    session.resume = resume;
    save(key, session);
    Ok(whatsapp(&text, &MARKS) + note)
}

/// Google keeps the file for a day and answers with the name it goes by.
fn upload(media: &IncomingMedia) -> BotResult<Value> {
    if media.bytes.len() > MAX_FILE_BYTES {
        return Err(BotError::PluginExec("file-nya terlalu besar, maksimal 20 MB".to_owned()));
    }
    let mime = media.mime.split(';').next().unwrap_or_default().trim();
    let file = MultipartValue::File { filename: &media.filename, mime, bytes: &media.bytes };
    let (status, answer) = http::post_multipart(UPLOAD_URL, &[("file", file)], &[UPLOAD_HEADER], 64 * 1024)
        .map_err(|_| BotError::PluginExec("file-nya gagal dikirim ke Gemini".to_owned()))?;
    let id = String::from_utf8_lossy(&answer);
    if status != 200 || !id.starts_with('/') {
        return Err(BotError::PluginExec(format!("Gemini tidak mau menerima file ini (HTTP {status})")));
    }
    Ok(json!([[[id.trim(), file_kind(mime), null, mime], media.filename]]))
}

fn file_kind(mime: &str) -> u8 {
    match mime.split('/').next() {
        Some("image") => 1,
        Some("video") => 2,
        Some("audio") => 4,
        _ => 3,
    }
}

fn send(session: &mut Session, question: &str) -> BotResult<TextResponse> {
    // The original error quotes the whole address.
    let offline = |_| BotError::PluginExec("Gemini tidak bisa dihubungi atau terlalu lama menjawab".to_owned());
    if session.cookie.is_empty() {
        let hello = http::post_form(COOKIE_URL, &[("f.req", COOKIE_CALL)], &[]).map_err(offline)?;
        session.cookie = hello.set_cookies.join("; ");
    }
    let headers = [CHAT_HEADER, ("Accept-Language", "en-US,en;q=0.9"), ("Cookie", &session.cookie)];
    http::post_form(CHAT_URL, &[("f.req", &payload(session, question))], &headers).map_err(offline)
}

/// The page sends a bare list, so every position below has a fixed meaning.
fn payload(session: &Session, question: &str) -> String {
    let mut instruction = BASE_INSTRUCTION.to_owned();
    if !session.instruction.is_empty() {
        instruction = format!("{instruction}\n\nInstruksi dari penanya:\n{}", session.instruction);
    }
    let resume = match &session.resume {
        Value::Null => json!(["", "", "", null, null, null, null, null, null, ""]),
        ids => ids.clone(),
    };
    let tools: Vec<u8> = (1..=20).collect();
    let request = json!([
        [question, 0, null, session.files, null, null, 0],
        ["en-US"],
        resume,
        null, null, null, [1], 1, null, null, 1, 0, null, null, null, null, null, [[0]], 1, null, null, null, null, null,
        ["", "", instruction, null, null, null, null, null, 0, null, 1, null, null, null, []],
        null, null, 1, null, null, null, null, null, null, null,
        tools,
        1, null, null, null, null, [1]
    ]);
    json!([null, request.to_string()]).to_string()
}

/// The answer arrives in growing pieces, one per line, so the last readable one is complete.
fn read(body: &str) -> Option<(String, Value)> {
    body.lines().rev().find_map(|line| {
        let line: Value = serde_json::from_str(line).ok()?;
        let piece: Value = serde_json::from_str(line[0][2].as_str()?).ok()?;
        let draft = &piece[4][0];
        let text = draft[1][0].as_str().filter(|t| !t.trim().is_empty())?;
        let mut resume = piece[1].as_array().cloned().unwrap_or_default();
        resume.push(draft[0].clone());
        Some((text.to_owned(), Value::Array(resume)))
    })
}

fn refusal(response: &TextResponse) -> String {
    let code = response.body.lines().find_map(|line| {
        let line: Value = serde_json::from_str(line).ok()?;
        line[0][5][2][0][1][0].as_i64()
    });
    match code {
        Some(code) => format!("Gemini menolak menjawab (kode {code})"),
        None => format!("Gemini tidak memberi jawaban (HTTP {})", response.status),
    }
}

/// Rewrites Markdown the way WhatsApp spells it, using `marks` for emphasis. Code blocks stay as they are.
pub(crate) fn whatsapp(markdown: &str, marks: &[Mark]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut in_code = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            // WhatsApp would show the language as part of the code.
            lines.push("```".to_owned());
            continue;
        }
        if in_code {
            lines.push(line.to_owned());
            continue;
        }
        let blank = trimmed.is_empty() || trimmed.starts_with(WIDGET_LINK) || matches!(trimmed, "---" | "***" | "___");
        if blank {
            if lines.last().is_some_and(|last| !last.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let line = &without_citations(line);
        let trimmed = line.trim();
        let indent = &line[..line.len() - line.trim_start().len()];
        let title = trimmed.trim_start_matches('#');
        lines.push(if title.len() < trimmed.len() && title.starts_with(' ') {
            format!("*{}*", inline(title.trim(), marks).replace('*', ""))
        } else if let Some(item) = trimmed.strip_prefix("* ") {
            format!("{indent}- {}", inline(item.trim_start(), marks))
        } else {
            format!("{indent}{}", inline(trimmed, marks))
        });
    }
    if in_code {
        lines.push("```".to_owned());
    }
    lines.join("\n").trim().to_owned()
}

/// Answers about a file carry marks like `[cite: 1]` that point nowhere outside the web page.
fn without_citations(line: &str) -> String {
    let mut out = line.to_owned();
    while let Some(at) = out.find("[cite")
        && let Some(end) = out[at..].find(']')
    {
        out.replace_range(at..=at + end, "");
    }
    out
}

type Mark = (&'static str, char);
const MARKS: [Mark; 2] = [("**", '*'), ("*", '_')];

fn inline(text: &str, marks: &[Mark]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        // `2*3*4` and `2**8` are not emphasis.
        let in_word = out.ends_with(char::is_alphanumeric);
        let part = code(rest).or_else(|| link(rest)).or_else(|| if in_word { None } else { emphasis(rest, marks) });
        let (piece, tail) = part.unwrap_or_else(|| (ch.to_string(), &rest[ch.len_utf8()..]));
        out.push_str(&piece);
        rest = tail;
    }
    out
}

fn code(rest: &str) -> Option<(String, &str)> {
    let end = rest.strip_prefix('`')?.find('`')? + 2;
    Some((rest[..end].to_owned(), &rest[end..]))
}

fn link(rest: &str) -> Option<(String, &str)> {
    let (label, tail) = rest.strip_prefix('[')?.split_once("](")?;
    let (url, tail) = tail.split_once(')')?;
    if label.contains(['[', ']']) || !url.starts_with("http") || url.contains(' ') {
        return None;
    }
    Some((if label == url { url.to_owned() } else { format!("{label} ({url})") }, tail))
}

/// Each mark is dropped from `marks` for the text inside it, so odd input cannot nest deeply.
fn emphasis<'a>(rest: &'a str, marks: &[Mark]) -> Option<(String, &'a str)> {
    marks.iter().find_map(|&(mark, own)| {
        let body = rest.strip_prefix(mark)?;
        if body.starts_with(char::is_whitespace) || (mark == "*" && body.starts_with('*')) {
            return None;
        }
        let end = body.match_indices('*').map(|(at, _)| at).find(|&at| {
            let before = &body[..at];
            let closes = body[at..].strip_prefix(mark).is_some_and(|t| !t.starts_with(|c: char| c == '*' || c.is_alphanumeric()));
            closes && !before.is_empty() && !before.ends_with(char::is_whitespace) && (mark == "**" || !before.ends_with('*'))
        })?;
        let others: Vec<Mark> = marks.iter().copied().filter(|m| m.0 != mark).collect();
        Some((format!("{own}{}{own}", inline(&body[..end], &others)), &body[end + mark.len()..]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(text: &str) -> String {
        let inner = json!([null, ["c_1", "r_1"], null, null, [["rc_1", [text]]]]).to_string();
        format!("99\n{}\n", json!([["wrb.fr", null, inner]]))
    }

    #[test]
    fn reads_the_last_piece_and_where_to_continue() {
        let body = format!(")]}}'\n\n{}{}25\n[[\"e\",4,null,null,296]]\n", piece("Halo"), piece("Halo Budi"));
        assert_eq!(read(&body), Some(("Halo Budi".to_owned(), json!(["c_1", "r_1", "rc_1"]))));
    }

    #[test]
    fn a_refused_question_names_the_code() {
        let mut response = TextResponse {
            status: 200,
            final_url: String::new(),
            set_cookies: Vec::new(),
            body: ")]}'\n\n202\n[[\"wrb.fr\",null,null,null,null,[13,null,[[\"type.googleapis.com/assistant.boq.bard.application.BardErrorInfo\",[1097,null,\"Can't continue conversation.\"]]]]]]\n".to_owned(),
        };
        assert_eq!(read(&response.body), None);
        assert!(refusal(&response).contains("1097"));

        response.status = 429;
        response.body = "<html>sorry</html>".to_owned();
        assert_eq!(read(&response.body), None);
        assert!(refusal(&response).contains("HTTP 429"));
    }

    #[test]
    fn payload_carries_question_instruction_and_conversation() {
        let mut session = Session::new("jawab kayak bajak laut");
        let request = |s: &Session| -> Vec<Value> {
            let outer: Value = serde_json::from_str(&payload(s, "a \"b\"\nc")).unwrap();
            serde_json::from_str(outer[1].as_str().unwrap()).unwrap()
        };
        let first = request(&session);
        assert_eq!(first.len(), 42);
        assert_eq!(first[0][0], "a \"b\"\nc");
        assert_eq!(first[2][0], "");
        assert!(first[24][2].as_str().unwrap().ends_with("jawab kayak bajak laut"));

        session.resume = json!(["c_1", "r_1", "rc_1"]);
        session.files = json!([[["/id", 1, null, "image/png"], "a.png"]]);
        assert_eq!(first[0][3], Value::Null);
        let next = request(&session);
        assert_eq!((&next[2], &next[0][3]), (&session.resume, &session.files));
    }

    #[test]
    fn sessions_are_separate_and_reset_starts_over() {
        save("test:a", Session { resume: json!(["c_a"]), ..Session::new("singkat") });
        assert_eq!(load("test:a").resume, json!(["c_a"]));
        assert!(load("test:b").resume.is_null());

        reset("test:a", "panjang");
        let fresh = load("test:a");
        assert!(fresh.resume.is_null());
        assert_eq!(fresh.instruction, "panjang");
    }

    #[test]
    fn markdown_becomes_whatsapp_text() {
        for (markdown, expected) in [
            ("**tebal** dan *miring*", "*tebal* dan _miring_"),
            ("***dua-duanya***", "*_dua-duanya_*"),
            ("**malas (*lazy*)** itu", "*malas (_lazy_)* itu"),
            ("## Judul **penting**", "*Judul penting*"),
            ("*   **Satu:** isi\n    * dua", "- *Satu:* isi\n    - dua"),
            ("2*3*4 = 24, 2**8 dan 3**2, 5 * 6 * 7", "2*3*4 = 24, 2**8 dan 3**2, 5 * 6 * 7"),
            ("pakai `a ** b ** c`", "pakai `a ** b ** c`"),
            ("[Tokio](https://tokio.rs) [https://a.id](https://a.id)", "Tokio (https://tokio.rs) https://a.id"),
            ("[Rust](https://id.wikipedia.org/wiki/Rust_(bahasa))", "Rust (https://id.wikipedia.org/wiki/Rust_(bahasa))"),
            ("arr[0](x) #tag C# itu", "arr[0](x) #tag C# itu"),
            ("satu\n\n---\n\ndua", "satu\n\ndua"),
            ("kucing\n\nhttp://googleusercontent.com/lmdx_content/AbC\n\nlagi?", "kucing\n\nlagi?"),
            ("```rust\nlet a = **b;\n\n\n# c\n```\nok", "```\nlet a = **b;\n\n\n# c\n```\nok"),
            ("Namanya **Paijo**[cite: 1], umurnya 3 [cite: 1, 2].", "Namanya *Paijo*, umurnya 3 ."),
            ("belum ditutup [cite: 1", "belum ditutup [cite: 1"),
            ("```\nputus", "```\nputus\n```"),
        ] {
            assert_eq!(whatsapp(markdown, &MARKS), expected, "{markdown}");
        }
    }

    #[test]
    fn hostile_markdown_does_not_exhaust_the_stack() {
        let nested = "*a ".repeat(3_000) + &"b* ".repeat(3_000);
        assert!(!whatsapp(&nested, &MARKS).is_empty());
    }

    #[test]
    fn a_file_is_labelled_by_its_type() {
        let kinds = ["image/webp", "video/mp4", "audio/ogg", "application/pdf", "text/plain", ""].map(file_kind);
        assert_eq!(kinds, [1, 2, 4, 3, 3, 3]);
    }

    #[test]
    #[ignore = "butuh internet"]
    fn live_file_is_read_and_remembered() {
        let key = "test:file";
        let media = IncomingMedia {
            bytes: b"Total penjualan Mei 4821 unit, manajer Sari.".to_vec(),
            kind: crate::media_ops::SourceKind::Document,
            mime: "text/plain; charset=utf-8".to_owned(),
            filename: "laporan mei.txt".to_owned(),
            is_animated: false,
        };
        let first = ask(key, "Berapa total penjualannya?", Some(&media)).unwrap();
        println!("1: {first}");
        assert!(first.contains("4821") || first.contains("4.821"));
        assert!(!first.contains("[cite"));
        let second = ask(key, "Siapa manajernya?", None).unwrap();
        println!("2: {second}");
        assert!(second.contains("Sari"));
    }

    /// Talks to Google: `cargo test -p cel-wa gemini -- --ignored --nocapture`
    #[test]
    #[ignore = "butuh internet"]
    fn live_conversation_remembers_and_recovers() {
        let key = "test:live";
        reset(key, "Akhiri setiap jawaban dengan kata MEONG.");
        let first = ask(key, "Halo, nama gw Budi.", None).unwrap();
        println!("1: {first}");
        assert!(first.contains("MEONG"));
        let second = ask(key, "Nama gw siapa? Jawab satu kalimat.", None).unwrap();
        println!("2: {second}");
        assert!(second.contains("Budi"));

        // A conversation that belongs to another cookie is refused.
        save(key, Session { cookie: String::new(), ..load(key) });
        let third = ask(key, "Sebutkan 2 keunggulan Rust dibanding Go, plus contoh kode pendek.", None).unwrap();
        println!("3: {third}");
        assert!(third.contains("dimulai dari awal") && third.contains("MEONG"));
    }
}
