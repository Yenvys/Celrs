//! Media Inspector: detects true MIME type, file extension, and magic signatures
//! rather than blindly trusting HTTP Content-Type headers.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectedKind {
    Image,
    Audio,
    Video,
    Hls,
    Dash,
    Html,
    Document,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInspection {
    pub kind: InspectedKind,
    pub mime: String,
    pub ext: String,
    pub filename: String,
    pub signature: Option<&'static str>,
    pub header_mime: Option<String>,
    pub url_ext: Option<String>,
    pub disposition_filename: Option<String>,
    pub trusted_header: bool,
}

fn normalize_mime(raw: Option<&str>) -> Option<String> {
    let base = raw?
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() || !base.contains('/') {
        return None;
    }
    Some(base)
}

fn is_generic_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/octet-stream"
            | "binary/octet-stream"
            | "application/x-download"
            | "application/force-download"
            | "application/unknown"
            | "unknown/unknown"
            | "*/*"
    )
}

fn sanitize_stem_or_name(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next()?.trim();
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '<' | '>' | '|' | ':' | '*' | '?'))
        .collect();
    let clean = clean.trim();
    (!matches!(clean, "" | "." | "..")).then(|| clean.to_owned())
}

fn extract_url_filename(url: &str) -> Option<String> {
    let no_frag = url.split('#').next().unwrap_or(url);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let after_scheme = no_query.split_once("://").map(|(_, r)| r).unwrap_or(no_query);
    let path = after_scheme.split_once('/').map(|(_, p)| p).unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("").trim();
    if last.is_empty() {
        return None;
    }
    sanitize_stem_or_name(last)
}

fn extract_safe_ext(filename: &str) -> Option<String> {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") {
        return Some("tar.gz".to_owned());
    }
    if lower.ends_with(".tar.xz") {
        return Some("tar.xz".to_owned());
    }
    if lower.ends_with(".tar.bz2") {
        return Some("tar.bz2".to_owned());
    }
    let (_, ext) = filename.rsplit_once('.')?;
    let clean = ext.trim().to_ascii_lowercase();
    if (1..=10).contains(&clean.len()) && clean.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(clean)
    } else {
        None
    }
}

fn strip_utf8_bom_and_ws(bytes: &[u8]) -> &[u8] {
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let first_non_ws = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    &b[first_non_ws..]
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn is_valid_mp3_frame_sync(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF || (bytes[1] & 0xE0) != 0xE0 {
        return false;
    }
    let version_id = (bytes[1] >> 3) & 0x03;
    let layer = (bytes[1] >> 1) & 0x03;
    let bitrate_idx = (bytes[2] >> 4) & 0x0F;
    let sample_idx = (bytes[2] >> 2) & 0x03;
    // version_id == 1 is reserved; layer == 0 is reserved; layer == 1 is Layer III (MP3)
    if version_id == 1 || layer == 0 || bitrate_idx == 0 || bitrate_idx == 15 || sample_idx == 3 {
        return false;
    }
    if layer != 1 {
        return false;
    }

    // Verify a second frame sync when we have enough bytes to rule out random 0xFF 0xFB binary.
    let bitrates_v1_l3 = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    let bitrates_v2_l3 = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    let sr_v1 = [44100usize, 48000, 32000, 0];
    let sr_v2 = [22050usize, 24000, 16000, 0];
    let sr_v25 = [11025usize, 12000, 8000, 0];

    let (kbps, sr, coeff) = match version_id {
        3 => (bitrates_v1_l3[bitrate_idx as usize], sr_v1[sample_idx as usize], 144usize),
        2 => (bitrates_v2_l3[bitrate_idx as usize], sr_v2[sample_idx as usize], 72usize),
        0 => (bitrates_v2_l3[bitrate_idx as usize], sr_v25[sample_idx as usize], 72usize),
        _ => return false,
    };
    if kbps == 0 || sr == 0 {
        return false;
    }
    let padding = ((bytes[2] >> 1) & 0x01) as usize;
    let frame_len = (coeff * kbps * 1000) / sr + padding;
    if frame_len < 16 {
        return false;
    }
    if bytes.len() >= frame_len + 2 {
        return bytes[frame_len] == 0xFF && (bytes[frame_len + 1] & 0xE0) == 0xE0;
    }
    true
}

fn is_valid_aac_adts(bytes: &[u8]) -> bool {
    if bytes.len() < 7 || bytes[0] != 0xFF || (bytes[1] & 0xF6) != 0xF0 {
        return false;
    }
    let sample_idx = (bytes[2] >> 2) & 0x0F;
    if sample_idx >= 13 {
        return false;
    }
    let frame_len = (((bytes[3] & 0x03) as usize) << 11)
        | ((bytes[4] as usize) << 3)
        | (((bytes[5] & 0xE0) as usize) >> 5);
    if frame_len < 7 {
        return false;
    }
    if bytes.len() >= frame_len + 2 {
        return bytes[frame_len] == 0xFF && (bytes[frame_len + 1] & 0xF6) == 0xF0;
    }
    true
}

struct SignatureHit {
    kind: InspectedKind,
    mime: &'static str,
    ext: &'static str,
    label: &'static str,
}

fn detect_isobmff(bytes: &[u8], header_mime: Option<&str>, url_ext: Option<&str>) -> Option<SignatureHit> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let major = &bytes[8..12];
    if matches!(major, b"avif" | b"avis") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/avif",
            ext: "avif",
            label: "ISOBMFF/AVIF",
        });
    }
    if matches!(major, b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/heic",
            ext: "heic",
            label: "ISOBMFF/HEIC",
        });
    }
    if matches!(major, b"M4A " | b"M4B " | b"M4P ") {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/mp4",
            ext: "m4a",
            label: "ISOBMFF/M4A",
        });
    }
    if major == b"qt  " {
        return Some(SignatureHit {
            kind: InspectedKind::Video,
            mime: "video/quicktime",
            ext: "mov",
            label: "ISOBMFF/MOV",
        });
    }
    if major.starts_with(b"3gp") || major.starts_with(b"3g2") {
        return Some(SignatureHit {
            kind: InspectedKind::Video,
            mime: "video/3gpp",
            ext: "3gp",
            label: "ISOBMFF/3GP",
        });
    }

    // Check compatible brands in ftyp box for avif/heic/m4a
    let ftyp_end = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let ftyp_slice = &bytes[..ftyp_end.min(bytes.len()).min(128)];
    if contains_subslice(ftyp_slice, b"avif") || contains_subslice(ftyp_slice, b"avis") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/avif",
            ext: "avif",
            label: "ISOBMFF/AVIF",
        });
    }
    if contains_subslice(ftyp_slice, b"heic") || contains_subslice(ftyp_slice, b"heix") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/heic",
            ext: "heic",
            label: "ISOBMFF/HEIC",
        });
    }

    // Distinguish audio-only MP4 (e.g. ftypdash/ftypisom M4A) from video MP4 via track handler bytes.
    let probe = &bytes[..bytes.len().min(512 * 1024)];
    let has_vide = contains_subslice(probe, b"vide");
    let has_soun = contains_subslice(probe, b"soun");
    if (!has_vide && has_soun)
        || (!has_vide
            && (header_mime.is_some_and(|m| m.starts_with("audio/")) || url_ext == Some("m4a")))
    {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/mp4",
            ext: "m4a",
            label: "ISOBMFF/M4A",
        });
    }

    Some(SignatureHit {
        kind: InspectedKind::Video,
        mime: "video/mp4",
        ext: "mp4",
        label: "ISOBMFF/MP4",
    })
}

fn detect_zip_variant(bytes: &[u8]) -> SignatureHit {
    let probe = &bytes[..bytes.len().min(256 * 1024)];
    if contains_subslice(probe, b"word/") {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ext: "docx",
            label: "ZIP/DOCX",
        }
    } else if contains_subslice(probe, b"xl/") {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ext: "xlsx",
            label: "ZIP/XLSX",
        }
    } else if contains_subslice(probe, b"ppt/") {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ext: "pptx",
            label: "ZIP/PPTX",
        }
    } else if contains_subslice(probe, b"application/epub+zip")
        || contains_subslice(probe, b"META-INF/container.xml")
    {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/epub+zip",
            ext: "epub",
            label: "ZIP/EPUB",
        }
    } else if contains_subslice(probe, b"AndroidManifest.xml") {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.android.package-archive",
            ext: "apk",
            label: "ZIP/APK",
        }
    } else {
        SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/zip",
            ext: "zip",
            label: "ZIP",
        }
    }
}

fn detect_signature(
    bytes: &[u8],
    header_mime: Option<&str>,
    url_ext: Option<&str>,
) -> Option<SignatureHit> {
    if bytes.is_empty() {
        return None;
    }

    // 1. RIFF family (WebP, WAV, AVI)
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" {
        match &bytes[8..12] {
            b"WEBP" => {
                return Some(SignatureHit {
                    kind: InspectedKind::Image,
                    mime: "image/webp",
                    ext: "webp",
                    label: "RIFF/WEBP",
                });
            }
            b"WAVE" => {
                return Some(SignatureHit {
                    kind: InspectedKind::Audio,
                    mime: "audio/wav",
                    ext: "wav",
                    label: "RIFF/WAVE",
                });
            }
            b"AVI " => {
                return Some(SignatureHit {
                    kind: InspectedKind::Video,
                    mime: "video/x-msvideo",
                    ext: "avi",
                    label: "RIFF/AVI",
                });
            }
            _ => {}
        }
    }

    // 2. Images
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/png",
            ext: "png",
            label: "PNG",
        });
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/jpeg",
            ext: "jpg",
            label: "JPEG",
        });
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/gif",
            ext: "gif",
            label: "GIF",
        });
    }
    if bytes.len() >= 26
        && bytes.starts_with(b"BM")
        && matches!(
            u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
            12 | 40 | 52 | 56 | 64 | 108 | 124
        )
    {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/bmp",
            ext: "bmp",
            label: "BMP",
        });
    }
    if bytes.starts_with(&[0x49, 0x49, 0x2A, 0x00])
        || bytes.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
    {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/tiff",
            ext: "tiff",
            label: "TIFF",
        });
    }
    if bytes.starts_with(b"8BPS") {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/vnd.adobe.photoshop",
            ext: "psd",
            label: "PSD",
        });
    }
    if bytes.len() >= 6
        && (bytes.starts_with(&[0x00, 0x00, 0x01, 0x00])
            || bytes.starts_with(&[0x00, 0x00, 0x02, 0x00]))
        && (1..=256).contains(&u16::from_le_bytes([bytes[4], bytes[5]]))
    {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/x-icon",
            ext: "ico",
            label: "ICO",
        });
    }
    if bytes.starts_with(&[0xFF, 0x0A])
        || bytes.starts_with(&[
            0x00, 0x00, 0x00, 0x0C, 0x4A, 0x58, 0x4C, 0x20, 0x0D, 0x0A, 0x87, 0x0A,
        ])
    {
        return Some(SignatureHit {
            kind: InspectedKind::Image,
            mime: "image/jxl",
            ext: "jxl",
            label: "JPEG-XL",
        });
    }

    // 3. ISO BMFF (MP4 / M4A / MOV / 3GP / AVIF / HEIC)
    if let Some(hit) = detect_isobmff(bytes, header_mime, url_ext) {
        return Some(hit);
    }

    // 4. EBML (WebM / Matroska)
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let probe = &bytes[..bytes.len().min(256)];
        if contains_subslice(probe, b"webm") {
            let is_audio = header_mime.is_some_and(|m| m == "audio/webm");
            return Some(SignatureHit {
                kind: if is_audio {
                    InspectedKind::Audio
                } else {
                    InspectedKind::Video
                },
                mime: if is_audio { "audio/webm" } else { "video/webm" },
                ext: "webm",
                label: "EBML/WebM",
            });
        }
        return Some(SignatureHit {
            kind: InspectedKind::Video,
            mime: "video/x-matroska",
            ext: "mkv",
            label: "EBML/Matroska",
        });
    }

    // 5. Other Video & Audio containers
    if bytes.starts_with(b"FLV\x01") {
        return Some(SignatureHit {
            kind: InspectedKind::Video,
            mime: "video/x-flv",
            ext: "flv",
            label: "FLV",
        });
    }
    if bytes.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ]) {
        let is_wma = url_ext == Some("wma") || header_mime == Some("audio/x-ms-wma");
        return Some(SignatureHit {
            kind: if is_wma {
                InspectedKind::Audio
            } else {
                InspectedKind::Video
            },
            mime: if is_wma {
                "audio/x-ms-wma"
            } else {
                "video/x-ms-wmv"
            },
            ext: if is_wma { "wma" } else { "wmv" },
            label: "ASF",
        });
    }
    if bytes.len() >= 377 && bytes[0] == 0x47 && bytes[188] == 0x47 && bytes[376] == 0x47 {
        return Some(SignatureHit {
            kind: InspectedKind::Video,
            mime: "video/mp2t",
            ext: "ts",
            label: "MPEG-TS",
        });
    }
    if bytes.starts_with(b"OggS") {
        let probe = &bytes[..bytes.len().min(512)];
        if contains_subslice(probe, b"\x80theora") {
            return Some(SignatureHit {
                kind: InspectedKind::Video,
                mime: "video/ogg",
                ext: "ogv",
                label: "OGG/Theora",
            });
        }
        if contains_subslice(probe, b"OpusHead") {
            return Some(SignatureHit {
                kind: InspectedKind::Audio,
                mime: "audio/ogg",
                ext: if url_ext == Some("opus") {
                    "opus"
                } else {
                    "ogg"
                },
                label: "OGG/Opus",
            });
        }
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/ogg",
            ext: "ogg",
            label: "OGG",
        });
    }
    if bytes.starts_with(b"fLaC") {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/flac",
            ext: "flac",
            label: "FLAC",
        });
    }
    if bytes.len() >= 12
        && &bytes[0..4] == b"FORM"
        && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC")
    {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/aiff",
            ext: "aiff",
            label: "AIFF",
        });
    }
    if bytes.starts_with(b"MThd") {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/midi",
            ext: "mid",
            label: "MIDI",
        });
    }
    if bytes.starts_with(b"#!AMR\n") || bytes.starts_with(b"#!AMR-WB\n") {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/amr",
            ext: "amr",
            label: "AMR",
        });
    }
    if bytes.starts_with(b"ID3") || is_valid_mp3_frame_sync(bytes) {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/mpeg",
            ext: "mp3",
            label: if bytes.starts_with(b"ID3") {
                "ID3/MP3"
            } else {
                "MPEG/MP3"
            },
        });
    }
    if is_valid_aac_adts(bytes) {
        return Some(SignatureHit {
            kind: InspectedKind::Audio,
            mime: "audio/aac",
            ext: "aac",
            label: "ADTS/AAC",
        });
    }

    // 6. Documents & Archives
    if bytes.starts_with(b"%PDF-") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/pdf",
            ext: "pdf",
            label: "PDF",
        });
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Some(detect_zip_variant(bytes));
    }
    if bytes.starts_with(&[0x1F, 0x8B, 0x08]) {
        let ext = match url_ext {
            Some("tgz") => "tgz",
            Some("tar.gz") => "tar.gz",
            _ => "gz",
        };
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/gzip",
            ext,
            label: "GZIP",
        });
    }
    if bytes.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/zstd",
            ext: "zst",
            label: "ZSTD",
        });
    }
    if bytes.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00]) {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/x-xz",
            ext: "xz",
            label: "XZ",
        });
    }
    if bytes.len() >= 4 && bytes.starts_with(b"BZh") && bytes[3].is_ascii_digit() {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/x-bzip2",
            ext: "bz2",
            label: "BZIP2",
        });
    }
    if bytes.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/x-7z-compressed",
            ext: "7z",
            label: "7Z",
        });
    }
    if bytes.starts_with(b"Rar!\x1A\x07") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.rar",
            ext: "rar",
            label: "RAR",
        });
    }
    if bytes.len() > 262 && &bytes[257..262] == b"ustar" {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/x-tar",
            ext: "tar",
            label: "TAR",
        });
    }
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        let (mime, ext) = match url_ext {
            Some("xls") => ("application/vnd.ms-excel", "xls"),
            Some("ppt") => ("application/vnd.ms-powerpoint", "ppt"),
            _ => ("application/msword", "doc"),
        };
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime,
            ext,
            label: "OLE2",
        });
    }
    if bytes.starts_with(b"{\\rtf") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/rtf",
            ext: "rtf",
            label: "RTF",
        });
    }
    if bytes.starts_with(b"\0asm\x01\0\0\0") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/wasm",
            ext: "wasm",
            label: "WASM",
        });
    }
    if bytes.starts_with(b"SQLite format 3\0") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/vnd.sqlite3",
            ext: "sqlite",
            label: "SQLite3",
        });
    }
    if bytes.starts_with(b"wOFF") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "font/woff",
            ext: "woff",
            label: "WOFF",
        });
    }
    if bytes.starts_with(b"wOF2") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "font/woff2",
            ext: "woff2",
            label: "WOFF2",
        });
    }
    if bytes.starts_with(b"OTTO") {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "font/otf",
            ext: "otf",
            label: "OTF",
        });
    }

    // 7. Text-based signatures (HLS, DASH, SVG, HTML, XML, JSON)
    let trimmed = strip_utf8_bom_and_ws(bytes);
    if trimmed.starts_with(b"#EXTM3U") {
        let head = String::from_utf8_lossy(&trimmed[..trimmed.len().min(4096)]);
        if head.contains("#EXT-X-") || head.contains("#EXTINF") {
            return Some(SignatureHit {
                kind: InspectedKind::Hls,
                mime: "application/vnd.apple.mpegurl",
                ext: "m3u8",
                label: "HLS/M3U8",
            });
        }
    }

    if trimmed.starts_with(b"<") {
        let head_str = String::from_utf8_lossy(&trimmed[..trimmed.len().min(4096)]);
        let head_lower = head_str.to_ascii_lowercase();
        if head_str.contains("<MPD") && (head_lower.starts_with("<mpd") || head_lower.starts_with("<?xml") || head_lower.starts_with("<!--")) {
            return Some(SignatureHit {
                kind: InspectedKind::Dash,
                mime: "application/dash+xml",
                ext: "mpd",
                label: "DASH/MPD",
            });
        }
        if (head_lower.starts_with("<svg") || head_lower.starts_with("<?xml") || head_lower.starts_with("<!doctype svg"))
            && head_lower.contains("<svg")
        {
            return Some(SignatureHit {
                kind: InspectedKind::Image,
                mime: "image/svg+xml",
                ext: "svg",
                label: "SVG",
            });
        }
        if head_lower.starts_with("<!doctype html")
            || head_lower.starts_with("<html")
            || head_lower.starts_with("<head")
            || head_lower.starts_with("<body")
            || head_lower.starts_with("<title")
            || (head_lower.contains("<html") && head_lower.contains("</html>"))
        {
            return Some(SignatureHit {
                kind: InspectedKind::Html,
                mime: "text/html",
                ext: "html",
                label: "HTML",
            });
        }
        if head_lower.starts_with("<?xml") {
            return Some(SignatureHit {
                kind: InspectedKind::Document,
                mime: "application/xml",
                ext: "xml",
                label: "XML",
            });
        }
    }

    if (trimmed.starts_with(b"{") || trimmed.starts_with(b"["))
        && !bytes.contains(&0)
        && bytes.len() <= 4 * 1024 * 1024
        && serde_json::from_slice::<serde_json::Value>(trimmed).is_ok()
    {
        return Some(SignatureHit {
            kind: InspectedKind::Document,
            mime: "application/json",
            ext: "json",
            label: "JSON",
        });
    }

    None
}

fn mime_from_ext(ext: &str) -> Option<(InspectedKind, &'static str)> {
    match ext {
        "jpg" | "jpeg" => Some((InspectedKind::Image, "image/jpeg")),
        "png" => Some((InspectedKind::Image, "image/png")),
        "gif" => Some((InspectedKind::Image, "image/gif")),
        "webp" => Some((InspectedKind::Image, "image/webp")),
        "bmp" => Some((InspectedKind::Image, "image/bmp")),
        "svg" => Some((InspectedKind::Image, "image/svg+xml")),
        "avif" => Some((InspectedKind::Image, "image/avif")),
        "heic" | "heif" => Some((InspectedKind::Image, "image/heic")),
        "tiff" | "tif" => Some((InspectedKind::Image, "image/tiff")),
        "ico" => Some((InspectedKind::Image, "image/x-icon")),
        "mp3" => Some((InspectedKind::Audio, "audio/mpeg")),
        "wav" => Some((InspectedKind::Audio, "audio/wav")),
        "ogg" | "opus" => Some((InspectedKind::Audio, "audio/ogg")),
        "m4a" => Some((InspectedKind::Audio, "audio/mp4")),
        "flac" => Some((InspectedKind::Audio, "audio/flac")),
        "aac" => Some((InspectedKind::Audio, "audio/aac")),
        "mp4" | "m4v" => Some((InspectedKind::Video, "video/mp4")),
        "webm" => Some((InspectedKind::Video, "video/webm")),
        "mkv" => Some((InspectedKind::Video, "video/x-matroska")),
        "mov" => Some((InspectedKind::Video, "video/quicktime")),
        "avi" => Some((InspectedKind::Video, "video/x-msvideo")),
        "ts" => Some((InspectedKind::Video, "video/mp2t")),
        "m3u8" => Some((InspectedKind::Hls, "application/vnd.apple.mpegurl")),
        "mpd" => Some((InspectedKind::Dash, "application/dash+xml")),
        "html" | "htm" => Some((InspectedKind::Html, "text/html")),
        "pdf" => Some((InspectedKind::Document, "application/pdf")),
        "json" => Some((InspectedKind::Document, "application/json")),
        "xml" => Some((InspectedKind::Document, "application/xml")),
        "csv" => Some((InspectedKind::Document, "text/csv")),
        "md" => Some((InspectedKind::Document, "text/markdown")),
        "txt" | "log" | "yaml" | "yml" | "toml" | "ini" | "srt" | "vtt" => {
            Some((InspectedKind::Document, "text/plain"))
        }
        "zip" => Some((InspectedKind::Document, "application/zip")),
        "docx" => Some((InspectedKind::Document, "application/vnd.openxmlformats-officedocument.wordprocessingml.document")),
        "xlsx" => Some((InspectedKind::Document, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")),
        "pptx" => Some((InspectedKind::Document, "application/vnd.openxmlformats-officedocument.presentationml.presentation")),
        _ => None,
    }
}

fn kind_and_ext_from_mime(mime: &str) -> (InspectedKind, &'static str) {
    match mime {
        "application/vnd.apple.mpegurl" | "application/x-mpegurl" | "audio/mpegurl" | "audio/x-mpegurl" => {
            (InspectedKind::Hls, "m3u8")
        }
        "application/dash+xml" => (InspectedKind::Dash, "mpd"),
        "text/html" | "application/xhtml+xml" => (InspectedKind::Html, "html"),
        "image/jpeg" | "image/jpg" => (InspectedKind::Image, "jpg"),
        "image/png" => (InspectedKind::Image, "png"),
        "image/gif" => (InspectedKind::Image, "gif"),
        "image/webp" => (InspectedKind::Image, "webp"),
        "image/svg+xml" => (InspectedKind::Image, "svg"),
        "image/avif" => (InspectedKind::Image, "avif"),
        "image/heic" | "image/heif" => (InspectedKind::Image, "heic"),
        "image/bmp" => (InspectedKind::Image, "bmp"),
        "image/tiff" => (InspectedKind::Image, "tiff"),
        "image/x-icon" | "image/vnd.microsoft.icon" => (InspectedKind::Image, "ico"),
        m if m.starts_with("image/") => (InspectedKind::Image, "png"),
        "audio/mpeg" => (InspectedKind::Audio, "mp3"),
        "audio/ogg" | "audio/opus" => (InspectedKind::Audio, "ogg"),
        "audio/wav" | "audio/x-wav" => (InspectedKind::Audio, "wav"),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => (InspectedKind::Audio, "m4a"),
        "audio/flac" => (InspectedKind::Audio, "flac"),
        "audio/aac" => (InspectedKind::Audio, "aac"),
        "audio/webm" => (InspectedKind::Audio, "webm"),
        m if m.starts_with("audio/") => (InspectedKind::Audio, "mp3"),
        "video/mp4" => (InspectedKind::Video, "mp4"),
        "video/webm" => (InspectedKind::Video, "webm"),
        "video/quicktime" => (InspectedKind::Video, "mov"),
        "video/x-matroska" => (InspectedKind::Video, "mkv"),
        "video/mp2t" => (InspectedKind::Video, "ts"),
        m if m.starts_with("video/") => (InspectedKind::Video, "mp4"),
        "application/pdf" => (InspectedKind::Document, "pdf"),
        "application/json" => (InspectedKind::Document, "json"),
        "text/csv" => (InspectedKind::Document, "csv"),
        "text/markdown" => (InspectedKind::Document, "md"),
        "text/plain" => (InspectedKind::Document, "txt"),
        "application/zip" => (InspectedKind::Document, "zip"),
        _ => (InspectedKind::Document, "bin"),
    }
}

fn compatible_exts(a: &str, b: &str) -> bool {
    a == b
        || matches!((a, b), ("jpg", "jpeg") | ("jpeg", "jpg") | ("tif", "tiff") | ("tiff", "tif") | ("htm", "html") | ("html", "htm"))
        || (b == "gz" && matches!(a, "tgz" | "tar.gz"))
}

fn build_filename(
    disp_name: Option<&str>,
    url_name: Option<&str>,
    true_ext: &str,
) -> String {
    let raw_name = disp_name.or(url_name).unwrap_or("fetched");
    let raw_ext = extract_safe_ext(raw_name);
    if let Some(ref e) = raw_ext
        && compatible_exts(e, true_ext)
    {
        return raw_name.to_owned();
    }
    let stem = Path::new(raw_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .unwrap_or("fetched");
    format!("{stem}.{true_ext}")
}

/// Inspects downloaded bytes alongside URL and HTTP headers, prioritizing binary/manifest signatures
/// over untrusted HTTP `Content-Type` headers.
pub fn inspect_media(
    bytes: &[u8],
    final_url: &str,
    content_type_header: Option<&str>,
    content_disposition_filename: Option<&str>,
) -> MediaInspection {
    let header_mime = normalize_mime(content_type_header);
    let url_filename = extract_url_filename(final_url);
    let disp_filename = content_disposition_filename.and_then(sanitize_stem_or_name);
    let preferred_ext = disp_filename
        .as_deref()
        .and_then(extract_safe_ext)
        .or_else(|| url_filename.as_deref().and_then(extract_safe_ext));

    if let Some(sig) = detect_signature(bytes, header_mime.as_deref(), preferred_ext.as_deref()) {
        let trusted_header = header_mime
            .as_deref()
            .is_some_and(|hm| !is_generic_mime(hm) && hm == sig.mime);
        let filename = build_filename(
            disp_filename.as_deref(),
            url_filename.as_deref(),
            sig.ext,
        );
        return MediaInspection {
            kind: sig.kind,
            mime: sig.mime.to_owned(),
            ext: sig.ext.to_owned(),
            filename,
            signature: Some(sig.label),
            header_mime,
            url_ext: preferred_ext,
            disposition_filename: disp_filename,
            trusted_header,
        };
    }

    // No strong binary/manifest signature matched; check if bytes are valid UTF-8 text.
    let sample = &bytes[..bytes.len().min(64 * 1024)];
    let is_utf8_text = !sample.is_empty()
        && !sample.contains(&0)
        && std::str::from_utf8(sample).is_ok();

    if is_utf8_text {
        // Keep text file extensions (csv, rs, py, js, md, srt, vtt, css, m3u8, etc.) when safe.
        if let Some(ref ext) = preferred_ext
            && let Some((kind, mime)) = mime_from_ext(ext)
            && matches!(
                kind,
                InspectedKind::Document | InspectedKind::Hls | InspectedKind::Dash | InspectedKind::Html
            )
        {
            let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
            return MediaInspection {
                kind,
                mime: mime.to_owned(),
                ext: ext.clone(),
                filename,
                signature: Some("UTF-8 Text"),
                header_mime,
                url_ext: preferred_ext,
                disposition_filename: disp_filename,
                trusted_header: false,
            };
        }
        // Source/text extensions not in mime_from_ext table (e.g. rs, py, js, css, ts, sh)
        if let Some(ref ext) = preferred_ext
            && matches!(
                ext.as_str(),
                "rs" | "py" | "js" | "ts" | "css" | "sh" | "sql" | "java" | "go" | "c" | "cpp" | "h" | "rb" | "php" | "ass"
            )
        {
            let mime = header_mime
                .as_deref()
                .filter(|hm| !is_generic_mime(hm) && (hm.starts_with("text/") || hm.contains("javascript")))
                .unwrap_or("text/plain")
                .to_owned();
            let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
            return MediaInspection {
                kind: InspectedKind::Document,
                mime,
                ext: ext.clone(),
                filename,
                signature: Some("UTF-8 Text"),
                header_mime,
                url_ext: preferred_ext,
                disposition_filename: disp_filename,
                trusted_header: false,
            };
        }

        if let Some(ref hm) = header_mime
            && !is_generic_mime(hm)
            && (hm.starts_with("text/") || hm.contains("xml") || hm.contains("json") || hm.contains("mpegurl") || hm.contains("dash"))
        {
            let (kind, ext) = kind_and_ext_from_mime(hm);
            let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
            return MediaInspection {
                kind,
                mime: hm.clone(),
                ext: ext.to_owned(),
                filename,
                signature: Some("UTF-8 Text"),
                header_mime,
                url_ext: preferred_ext,
                disposition_filename: disp_filename,
                trusted_header: true,
            };
        }

        let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), "txt");
        return MediaInspection {
            kind: InspectedKind::Document,
            mime: "text/plain".to_owned(),
            ext: "txt".to_owned(),
            filename,
            signature: Some("UTF-8 Text"),
            header_mime,
            url_ext: preferred_ext,
            disposition_filename: disp_filename,
            trusted_header: false,
        };
    }

    // Binary fallback without matching magic signature: never trust misleading text/* or octet-stream.
    if let Some(ref ext) = preferred_ext
        && let Some((kind, mime)) = mime_from_ext(ext)
        && kind == InspectedKind::Document
    {
        let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
        return MediaInspection {
            kind,
            mime: mime.to_owned(),
            ext: ext.clone(),
            filename,
            signature: None,
            header_mime,
            url_ext: preferred_ext,
            disposition_filename: disp_filename,
            trusted_header: false,
        };
    }

    if let Some(ref hm) = header_mime
        && !is_generic_mime(hm)
        && !hm.starts_with("text/")
    {
        let (kind, mime_ext) = kind_and_ext_from_mime(hm);
        let ext = preferred_ext.as_deref().unwrap_or(mime_ext);
        let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
        return MediaInspection {
            kind,
            mime: hm.clone(),
            ext: ext.to_owned(),
            filename,
            signature: None,
            header_mime,
            url_ext: preferred_ext,
            disposition_filename: disp_filename,
            trusted_header: true,
        };
    }

    let ext = preferred_ext.as_deref().unwrap_or("bin");
    let filename = build_filename(disp_filename.as_deref(), url_filename.as_deref(), ext);
    MediaInspection {
        kind: InspectedKind::Document,
        mime: "application/octet-stream".to_owned(),
        ext: ext.to_owned(),
        filename,
        signature: None,
        header_mime,
        url_ext: preferred_ext,
        disposition_filename: disp_filename,
        trusted_header: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_misleading_content_type_using_file_signature() {
        // Server claims image/jpeg + URL says .jpg, but actual bytes are WebP!
        let mut webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
        webp.extend_from_slice(&[0u8; 16]);
        let res = inspect_media(&webp, "https://cdn.example.com/photo.jpg", Some("image/jpeg"), None);
        assert_eq!(res.kind, InspectedKind::Image);
        assert_eq!(res.mime, "image/webp");
        assert_eq!(res.ext, "webp");
        assert_eq!(res.filename, "photo.webp");
        assert_eq!(res.signature, Some("RIFF/WEBP"));
        assert!(!res.trusted_header);

        // Server claims application/octet-stream, bytes are PNG, URL has no extension
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        let res2 = inspect_media(png, "https://example.com/get?id=99", Some("application/octet-stream"), None);
        assert_eq!(res2.kind, InspectedKind::Image);
        assert_eq!(res2.mime, "image/png");
        assert_eq!(res2.ext, "png");
        assert_eq!(res2.filename, "get.png");
    }

    #[test]
    fn detects_mp4_vs_m4a_and_hls_dash_and_html_and_docx() {
        // MP4 video with video/mp4 ftypisom + vide handler
        let mut mp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
        mp4.extend_from_slice(b"moovtrakmdiahdlr\x00\x00\x00\x00\x00\x00\x00\x00vide");
        let vid = inspect_media(&mp4, "https://cdn.example.com/clip", Some("application/octet-stream"), None);
        assert_eq!(vid.kind, InspectedKind::Video);
        assert_eq!(vid.mime, "video/mp4");

        // Audio-only MP4 (ftypdash + soun handler, no vide)
        let mut m4a = b"\x00\x00\x00\x18ftypdash\x00\x00\x00\x00dashmp41".to_vec();
        m4a.extend_from_slice(b"moovtrakmdiahdlr\x00\x00\x00\x00\x00\x00\x00\x00soun");
        let aud = inspect_media(&m4a, "https://cdn.example.com/audio", Some("video/mp4"), None);
        assert_eq!(aud.kind, InspectedKind::Audio);
        assert_eq!(aud.mime, "audio/mp4");
        assert_eq!(aud.ext, "m4a");

        // HLS disguised as text/plain
        let hls = b"#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:6.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
        let h = inspect_media(hls, "https://cdn.example.com/stream", Some("text/plain"), None);
        assert_eq!(h.kind, InspectedKind::Hls);
        assert_eq!(h.ext, "m3u8");

        // DASH disguised as application/octet-stream
        let dash = br#"<?xml version="1.0"?><MPD type="static"><Period></Period></MPD>"#;
        let d = inspect_media(dash, "https://cdn.example.com/manifest", Some("application/octet-stream"), None);
        assert_eq!(d.kind, InspectedKind::Dash);
        assert_eq!(d.ext, "mpd");

        // HTML error disguised as image/png
        let html = b"<!DOCTYPE html><html><body>Access Denied</body></html>";
        let ht = inspect_media(html, "https://cdn.example.com/pic.png", Some("image/png"), None);
        assert_eq!(ht.kind, InspectedKind::Html);
        assert_eq!(ht.mime, "text/html");

        // DOCX ZIP
        let docx = b"PK\x03\x04\x14\x00\x00\x00\x08\x00[Content_Types].xmlword/document.xml";
        let doc = inspect_media(docx, "https://example.com/download", Some("application/zip"), Some("laporan.docx"));
        assert_eq!(doc.kind, InspectedKind::Document);
        assert_eq!(doc.ext, "docx");
        assert_eq!(doc.filename, "laporan.docx");
    }

    #[test]
    fn detects_mp3_id3_and_frame_sync_and_rejects_random_binary() {
        let id3 = b"ID3\x04\x00\x00\x00\x00\x00\x00";
        assert_eq!(inspect_media(id3, "https://x.com/a", None, None).kind, InspectedKind::Audio);

        // Two consecutive 128kbps 44.1kHz MPEG1 Layer3 frames (417 bytes apart)
        let mut raw_mp3 = vec![0u8; 425];
        raw_mp3[0] = 0xFF;
        raw_mp3[1] = 0xFB;
        raw_mp3[2] = 0x90;
        raw_mp3[417] = 0xFF;
        raw_mp3[418] = 0xFB;
        let mp3 = inspect_media(&raw_mp3, "https://x.com/song", None, None);
        assert_eq!(mp3.kind, InspectedKind::Audio);
        assert_eq!(mp3.ext, "mp3");

        // Random binary starting with FF FB without valid second sync must NOT be misclassified as MP3
        let mut noise = vec![0x11u8; 425];
        noise[0] = 0xFF;
        noise[1] = 0xFB;
        noise[2] = 0x90;
        let bin = inspect_media(&noise, "https://x.com/blob", None, None);
        assert_eq!(bin.kind, InspectedKind::Document);
        assert_eq!(bin.ext, "bin");
    }
}
