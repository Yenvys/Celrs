//! Reads what an AI needs to know about a page: forms, tokens, API addresses, scripts and text.

use crate::downloader::http::{strip_html_tags, unescape_html_and_json_url};

const MAX_HINTS: usize = 20;
const MAX_SELECTORS: usize = 80;

#[derive(Default)]
pub(super) struct Page {
    pub title: String,
    /// Names only. The values belong to one visit and are useless to a scraper.
    pub tokens: Vec<String>,
    pub forms: Vec<String>,
    pub hints: Vec<String>,
    pub scripts: Vec<String>,
    /// One line per kind of element, written as a CSS selector. Links carry an example address.
    pub selectors: Vec<String>,
    pub text: String,
}

pub(super) fn read(html: &str) -> Page {
    // Same length as `html`, so positions fit both.
    let lower = html.to_ascii_lowercase();
    let mut page = Page::default();
    let mut words = Vec::new();
    let mut form: Option<(String, Vec<String>)> = None;
    let mut seen: Vec<String> = Vec::new();
    // The latest element with a class or id, which stands in for the parent of a plain link.
    let mut near = String::new();
    let mut pos = 0;

    while let Some(at) = html[pos..].find('<').map(|i| pos + i) {
        words.extend(html[pos..at].split_whitespace());
        let rest = &html[at + 1..];
        if rest.starts_with("!--") {
            pos = rest.find("-->").map_or(html.len(), |i| at + 1 + i + 3);
            continue;
        }
        if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!') {
            pos = at + 1;
            continue;
        }
        let len = tag_len(rest);
        let tag = &rest[..len];
        pos = (at + 1 + len + 1).min(html.len());
        let name = tag.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or_default().to_ascii_lowercase();

        let name = name.trim_end_matches('/');

        if !name.starts_with(['/', '!']) && !matches!(name, "script" | "style" | "html" | "body") {
            let class: String =
                attr(tag, "class").iter().flat_map(|c| c.split_whitespace().take(3)).map(|c| format!(".{c}")).collect();
            let id = attr(tag, "id").filter(|id| !id.is_empty()).map(|id| format!("#{id}"));
            let mut selector = String::new();
            if let Some(mark) = Some(class).filter(|c| !c.is_empty()).or(id) {
                selector = format!("{name}{mark}");
                near.clone_from(&selector);
            } else if name == "a" {
                selector = format!("{near} a").trim_start().to_owned();
            }
            if !selector.is_empty() && seen.len() < MAX_SELECTORS && !seen.contains(&selector) {
                let href = attr(tag, "href").filter(|_| name == "a");
                let href = href.map_or(String::new(), |h| format!("[href={}]", clip(&h, 80)));
                page.selectors.push(format!("{selector}{href}"));
                seen.push(selector);
            }
        }

        match name {
            raw @ ("script" | "style" | "title") => {
                let end = lower[pos..].find(&format!("</{raw}")).map_or(html.len(), |i| pos + i);
                let inner = &html[pos..end];
                pos = end;
                match (raw, attr(tag, "src")) {
                    ("script", Some(src)) => page.scripts.push(src),
                    ("script", None) => api_hints(inner, &mut page.hints),
                    ("title", _) if page.title.is_empty() => {
                        page.title = clip(&strip_html_tags(inner), 120);
                    }
                    _ => {}
                }
            }
            "meta" => {
                let name = attr(tag, "name").or_else(|| attr(tag, "property")).unwrap_or_default();
                let lower = name.to_ascii_lowercase();
                if ["csrf", "token", "nonce", "verify", "sitekey"].iter().any(|w| lower.contains(w)) {
                    page.tokens.push(name);
                }
            }
            "form" => {
                page.forms.extend(form.take().map(describe));
                let method = attr(tag, "method").unwrap_or_else(|| "get".to_owned()).to_ascii_uppercase();
                let action = attr(tag, "action").filter(|a| !a.is_empty()).unwrap_or_else(|| "(self)".to_owned());
                form = Some((format!("Form({method} {action})"), Vec::new()));
            }
            "/form" => page.forms.extend(form.take().map(describe)),
            kind @ ("input" | "select" | "textarea" | "button") => {
                let field = attr(tag, "name").or_else(|| attr(tag, "id")).unwrap_or_default();
                let hint = attr(tag, "placeholder").unwrap_or_default();
                if let Some((_, fields)) = &mut form
                    && !(field.is_empty() && hint.is_empty())
                {
                    let default = if kind == "input" { "text" } else { kind };
                    let kind = attr(tag, "type").unwrap_or_else(|| default.to_owned());
                    let hint = if hint.is_empty() { hint } else { format!(", placeholder={}", clip(&hint, 40)) };
                    fields.push(format!("{kind}[name={field}{hint}]"));
                }
            }
            _ => {}
        }
    }
    words.extend(html[pos..].split_whitespace());
    page.forms.extend(form.take().map(describe));
    page.forms.truncate(5);
    page.text = clip(&unescape_html_and_json_url(&words.join(" ")), 500);
    page
}

fn describe((form, mut fields): (String, Vec<String>)) -> String {
    fields.truncate(10);
    format!("{form}: {}", fields.join(", "))
}

pub(super) fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Length of a tag up to its `>`, which may also occur inside a quoted value.
fn tag_len(tag: &str) -> usize {
    let mut quote = None;
    for (i, c) in tag.char_indices() {
        match quote {
            Some(q) if q == c => quote = None,
            None if c == '>' => return i,
            None if matches!(c, '"' | '\'') => quote = Some(c),
            _ => {}
        }
    }
    // A quote that never closes was just text.
    tag.find('>').unwrap_or(tag.len())
}

/// Unlike `http::extract_attr`, takes values without quotes and does not mistake `data-name` for `name`.
fn attr(tag: &str, wanted: &str) -> Option<String> {
    let mut rest = tag.trim_start_matches(|c: char| !c.is_whitespace());
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if rest.is_empty() {
            return None;
        }
        // From the second character on, so that a stray "=" cannot stop the loop from moving.
        let name_len = rest
            .char_indices()
            .skip(1)
            .find(|(_, c)| c.is_whitespace() || matches!(c, '=' | '/'))
            .map_or(rest.len(), |(i, _)| i);
        let name = &rest[..name_len];
        rest = rest[name_len..].trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(q @ ('"' | '\'')) => after[1..].split_once(q).unwrap_or((&after[1..], "")),
                _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
        }
        if name.eq_ignore_ascii_case(wanted) {
            return Some(unescape_html_and_json_url(value.trim()));
        }
    }
}

/// Collects the texts in `js` that look like an address the site itself calls.
pub(super) fn api_hints(js: &str, found: &mut Vec<String>) {
    const CALLS: [&str; 8] = ["fetch", "axios", "axios.get", "axios.put", "axios.request", "$.get", ".post", ".ajax"];
    const SETTINGS: [&str; 5] = ["action", "endpoint", "baseURL", "apiUrl", "url"];
    const WORDS: [&str; 6] = ["api", "download", "convert", "ajax", "token", "fetch"];

    // Every quote is tried as an opening one, so a stray quote cannot throw off the rest.
    for (at, quote) in js.char_indices().filter(|(_, c)| matches!(c, '"' | '\'' | '`')) {
        if found.len() == MAX_HINTS {
            return;
        }
        let text = &js[at + 1..];
        let end = text.char_indices().take(160).find(|(_, c)| *c == quote || *c == '\n');
        let Some((len, _)) = end.filter(|(_, c)| *c == quote) else { continue };
        let value = text[..len].trim();
        if value.len() < 2 || value.contains(char::is_whitespace) {
            continue;
        }
        let before = js[..at].trim_end();
        let called = before.strip_suffix('(').is_some_and(|b| CALLS.iter().any(|c| b.trim_end().ends_with(c)));
        let set = before.strip_suffix([':', '=']).is_some_and(|b| {
            let b = b.trim_end().trim_end_matches(['"', '\'']);
            SETTINGS.iter().any(|s| b.ends_with(s))
        });
        let api = value.starts_with("/api/")
            || value.starts_with("http") && value.contains("://") && WORDS.iter().any(|w| value.contains(w));
        if (called || set || api) && !found.iter().any(|f| f == value) {
            found.push(value.to_owned());
        }
    }
}

/// Address of a script on `page`, or `None` when it lives on another site.
pub(super) fn same_site(page: &str, src: &str) -> Option<String> {
    let host = page.find("://")? + 3;
    let host_end = page[host..].find(['/', '?', '#']).map_or(page.len(), |i| host + i);
    let (origin, path) = page.split_at(host_end);
    let src = src.trim();
    let url = if src.starts_with("//") {
        format!("{}{src}", &page[..host - 2])
    } else if src.contains("://") {
        src.to_owned()
    } else if src.starts_with("data:") || src.is_empty() {
        return None;
    } else if src.starts_with('/') {
        format!("{origin}{src}")
    } else {
        let path = path.split(['?', '#']).next().unwrap_or_default();
        format!("{origin}{}{src}", path.rfind('/').map_or("/", |i| &path[..=i]))
    };
    url.strip_prefix(origin).is_some_and(|rest| rest.starts_with('/')).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTML: &str = r#"<!DOCTYPE html><html><head><title> Unduh &amp; Simpan </title>
        <meta name="csrf-token" content="RAHASIA123"><meta name=description content="bukan token">
        <style>.a > b { color: red }</style></head><body>
        <!-- <form action="/palsu"></form> -->
        <h1>Tempel link</h1>
        <form data-action="/salah" action='/unduh?a=1&amp;b=2' method=post>
          <input name=url placeholder="Link > video"><input type="hidden" name="_token" value="RAHASIA456">
          <button>Unduh</button></form>
        <input name="di-luar-form">
        <script src="/js/app.js"></script>
        <script>if (1 < 2) fetch("/api/convert", {method: "POST"}); // <form id=juga-palsu>
        </script></body></html>"#;

    #[test]
    fn page_lists_real_forms_and_their_fields() {
        assert_eq!(
            read(HTML).forms,
            ["Form(POST /unduh?a=1&b=2): text[name=url, placeholder=Link > video], hidden[name=_token]"]
        );
    }

    #[test]
    fn page_keeps_token_names_but_not_their_values() {
        assert_eq!(read(HTML).tokens, ["csrf-token"]);
    }

    #[test]
    fn page_text_leaves_out_code_and_comments() {
        let page = read(HTML);
        assert_eq!(page.title, "Unduh & Simpan");
        assert_eq!(page.text, "Tempel link Unduh");
    }

    #[test]
    fn page_collects_scripts_and_inline_api_addresses() {
        let page = read(HTML);
        assert_eq!(page.scripts, ["/js/app.js"]);
        assert_eq!(page.hints, ["/api/convert"]);
    }

    #[test]
    fn page_lists_each_kind_of_element_once() {
        let html = r#"<div id=satu class="kartu  besar a b"><A class='judul' href=/1>x</A></div>
            <div id=dua class="kartu besar a b"><a class=judul href=/2>y</a></div><section id=isi></section>
            <p>polos</p><li class="">z</li><script class=s></script><li class=next><a href="hal/2">2</a><a href="hal/3">3</a></li>"#;
        assert_eq!(
            read(html).selectors,
            ["div.kartu.besar.a", "a.judul[href=/1]", "section#isi", "li.next", "li.next a[href=hal/2]"]
        );
    }

    #[test]
    fn broken_html_does_not_panic() {
        for html in ["<", "<a", "</", "<!--", "<script>", "<input name=\"x", "a < b", "<é>", "<form><input name='", "<a =x>"] {
            read(html);
        }
    }

    #[test]
    fn api_addresses_are_found_in_minified_code() {
        let js = r#"let a='x',m=new Map;m.get("bukan-api");axios.post(`/ajax/search`,b);$.ajax({url:"/get.php",type:"POST"});
            const o={"endpoint" : 'https://cdn.situs.com/v2'};n("/api/v1/info");n("https://x.com/download/file");fetch("/api/v1/info");n("teks biasa /api/")"#;
        let mut found = Vec::new();
        api_hints(js, &mut found);
        assert_eq!(
            found,
            ["/ajax/search", "/get.php", "https://cdn.situs.com/v2", "/api/v1/info", "https://x.com/download/file"]
        );
    }

    #[test]
    fn only_scripts_of_the_same_site_are_followed() {
        let page = "https://situs.com/id/unduh?x=1";
        let found = |src| same_site(page, src);
        assert_eq!(found("/a.js").as_deref(), Some("https://situs.com/a.js"));
        assert_eq!(found("b.js?v=2").as_deref(), Some("https://situs.com/id/b.js?v=2"));
        assert_eq!(found("//situs.com/c.js").as_deref(), Some("https://situs.com/c.js"));
        assert_eq!(found("https://situs.com.jahat.com/d.js"), None);
        assert_eq!(found("//cdn.lain.com/e.js"), None);
        assert_eq!(found("data:text/javascript,1"), None);
        assert_eq!(same_site("https://situs.com", "f.js").as_deref(), Some("https://situs.com/f.js"));
    }
}
