//! Pictures, sound, video and files a message carries, read alike from every
//! wire format: what each is and how big, so a listing names it and never
//! prints its bytes.
//!
//! A media part keys exactly as it did when no reader modelled it, so runs
//! recorded before media was read still match.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::canon::sorted_json;
use crate::noise::Noise;

/// Hex digits of a digest a stored part keeps.
const SHA_HEX: usize = 24;

/// Hex digits of a digest a listing shows.
const SHA_SHOWN: usize = 8;

/// Characters of a link a listing shows.
const LINK_SHOWN: usize = 48;

/// Where a media part's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Carried in the message, base64-encoded.
    Inline(String),
    /// Named by a URL or a provider's file id; the bytes are elsewhere.
    Link(String),
}

/// One media part: its wire type, its media type, and its bytes or link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    /// The part's type, as the wire names it (`image`, `input_audio`, `inlineData`, …).
    pub kind: String,
    /// Its media type (`image/png`), when the wire names one.
    pub mime: Option<String>,
    /// Its bytes or where they are.
    pub source: Source,
    /// The part as an unmodelled part would have keyed: its kind and sorted JSON.
    wire: (String, String),
}

impl Media {
    /// The media part `part` is, read under the type `kind` its reader gave it.
    pub fn of(kind: &str, part: &Value) -> Option<Media> {
        let (label, mime, source) = read(kind, part)?;
        Some(Media {
            kind: label,
            mime,
            source,
            wire: (kind.to_string(), sorted_json(part)),
        })
    }

    /// The part as a stored block names it, the form before media was read included.
    pub fn stored(block: &Value) -> Option<Media> {
        let s = |k: &str| block.get(k).and_then(Value::as_str).map(str::to_string);
        match s("type")?.as_str() {
            "media" => Some(Media {
                kind: s("kind").unwrap_or_default(),
                mime: s("mime"),
                source: match (s("data"), s("link")) {
                    (Some(data), _) => Source::Inline(data),
                    (None, Some(link)) => Source::Link(link),
                    (None, None) => return None,
                },
                wire: (String::new(), String::new()),
            }),
            "other" => Media::of(&s("kind")?, block.get("value")?),
            _ => None,
        }
    }

    /// The kind and sorted JSON its message key hashes.
    pub(crate) fn wire(&self) -> (&str, &str) {
        (&self.wire.0, &self.wire.1)
    }

    /// Its decoded size in bytes, when carried inline.
    pub fn bytes(&self) -> Option<usize> {
        match &self.source {
            Source::Inline(data) => Some(decoded_len(data)),
            Source::Link(_) => None,
        }
    }

    /// A digest of the base64 text as carried, when carried inline.
    pub fn sha(&self) -> Option<String> {
        match &self.source {
            Source::Inline(data) => {
                let digest = Sha256::digest(data.as_bytes());
                let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
                Some(hex[..SHA_HEX].to_string())
            }
            Source::Link(_) => None,
        }
    }

    /// One line naming it: media type, size and digest, or the link it names.
    pub fn label(&self) -> String {
        let what = self.mime.as_deref().unwrap_or(&self.kind);
        match &self.source {
            Source::Inline(_) => format!(
                "[{what} {} sha:{}]",
                size(self.bytes().unwrap_or(0)),
                &self.sha().unwrap_or_default()[..SHA_SHOWN]
            ),
            Source::Link(link) => {
                let shown: String = link.chars().take(LINK_SHOWN).collect();
                let cut = if shown.len() < link.len() { "…" } else { "" };
                format!("[{what} {shown}{cut}]")
            }
        }
    }

    /// The form a `_runs` plane stores: what it is, its size and digest, and its bytes or link.
    pub fn to_json(&self) -> Value {
        let mut out = json!({"type": "media", "kind": self.kind});
        if let Some(mime) = &self.mime {
            out["mime"] = json!(mime);
        }
        match &self.source {
            Source::Inline(data) => {
                out["bytes"] = json!(self.bytes());
                out["sha"] = json!(self.sha());
                out["data"] = json!(data);
            }
            Source::Link(link) => out["link"] = json!(link),
        }
        out
    }

    /// As one part of an MCP tool result: an image, a sound, an embedded blob, or a link.
    pub fn to_mcp(&self) -> Value {
        let mime = self.mime.as_deref().unwrap_or("application/octet-stream");
        match &self.source {
            Source::Inline(data) if mime.starts_with("image/") => {
                json!({"type": "image", "data": data, "mimeType": mime})
            }
            Source::Inline(data) if mime.starts_with("audio/") => {
                json!({"type": "audio", "data": data, "mimeType": mime})
            }
            Source::Inline(data) => json!({"type": "resource", "resource": {
                "uri": format!("media:{}", self.sha().unwrap_or_default()),
                "mimeType": mime, "blob": data}}),
            Source::Link(link) => {
                json!({"type": "resource_link", "uri": link, "name": link, "mimeType": mime})
            }
        }
    }
}

/// A tool result's parts: the text parts joined, media kept apart, and any
/// other part as sorted JSON of `keep(part)` among the text.
pub(crate) fn result_parts(
    parts: &[Value],
    noise: &Noise,
    keep: impl Fn(&Value) -> Value,
) -> (String, Vec<Media>) {
    let mut texts = Vec::new();
    let mut media = Vec::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            texts.extend(noise.clean(text));
            continue;
        }
        let kept = keep(part);
        let kind = part.get("type").and_then(Value::as_str).unwrap_or("part");
        match Media::of(kind, &kept) {
            Some(m) => media.push(m),
            None => texts.push(sorted_json(&kept)),
        }
    }
    (texts.join("\n"), media)
}

/// The label, media type and source of `part`, if it is a media part.
fn read(kind: &str, part: &Value) -> Option<(String, Option<String>, Source)> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    for (key, label) in [("inlineData", "inlineData"), ("inline_data", "inlineData")] {
        if let Some(d) = part.get(key).filter(|d| d.is_object()) {
            let mime = s(d, "mimeType").or_else(|| s(d, "mime_type"));
            return Some((label.into(), mime, Source::Inline(s(d, "data")?)));
        }
    }
    for (key, label) in [("fileData", "fileData"), ("file_data", "fileData")] {
        if let Some(d) = part.get(key).filter(|d| d.is_object()) {
            let mime = s(d, "mimeType").or_else(|| s(d, "mime_type"));
            let uri = s(d, "fileUri").or_else(|| s(d, "file_uri"))?;
            return Some((label.into(), mime, Source::Link(uri)));
        }
    }
    let (mime, source) = match kind {
        "image" | "document" | "audio" | "video" => match part.get("source") {
            Some(src) if src.is_object() => {
                let source = match s(src, "type").as_deref() {
                    Some("base64") => Source::Inline(s(src, "data")?),
                    Some("url") => Source::Link(s(src, "url")?),
                    Some("file") => Source::Link(s(src, "file_id")?),
                    _ => return None,
                };
                (s(src, "media_type"), source)
            }
            _ => (
                s(part, "mimeType").or_else(|| s(part, "mime_type")),
                Source::Inline(s(part, "data")?),
            ),
        },
        "image_url" | "input_image" => match part.get("image_url") {
            Some(Value::String(url)) => url_source(url),
            Some(v) => url_source(&s(v, "url")?),
            None => (None, Source::Link(s(part, "file_id")?)),
        },
        "input_audio" => {
            let audio = part.get("input_audio")?;
            let mime = s(audio, "format").map(|f| format!("audio/{f}"));
            (mime, Source::Inline(s(audio, "data")?))
        }
        "file" => file_source(part.get("file")?)?,
        "input_file" => file_source(part)?,
        _ => return None,
    };
    Some((kind.to_string(), mime, source))
}

/// A URL's media: a `data:` URL's type and bytes, else the link.
fn url_source(url: &str) -> (Option<String>, Source) {
    if let Some((head, data)) = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(','))
        && let Some(mime) = head.strip_suffix(";base64")
    {
        let mime = (!mime.is_empty()).then(|| mime.to_string());
        return (mime, Source::Inline(data.to_string()));
    }
    (None, Source::Link(url.to_string()))
}

/// A file part's bytes, URL or id, whichever it carries.
fn file_source(file: &Value) -> Option<(Option<String>, Source)> {
    let s = |k: &str| file.get(k).and_then(Value::as_str);
    if let Some(data) = s("file_data") {
        return Some(match url_source(data) {
            (mime, Source::Inline(d)) => (mime, Source::Inline(d)),
            (_, Source::Link(_)) => (None, Source::Inline(data.to_string())),
        });
    }
    let link = s("file_url").or_else(|| s("file_id"))?;
    Some((None, Source::Link(link.to_string())))
}

/// How many bytes base64 text decodes to.
fn decoded_len(data: &str) -> usize {
    let chars = data
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .count();
    chars * 3 / 4
}

/// A byte count for a person: `512 B`, `412 KB`, `3.1 MB`.
fn size(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = KB * KB;
    match bytes {
        b if b < KB => format!("{b} B"),
        b if b < MB => format!("{} KB", b.div_ceil(KB)),
        b => format!("{}.{} MB", b / MB, (b % MB) * 10 / MB),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 bytes of base64.
    const DATA: &str = "AAECAwQFBgcICQoLDA0ODw==";

    fn inline(m: &Media) -> (&str, Option<&str>, &str) {
        let Source::Inline(data) = &m.source else {
            panic!("{m:?} is not inline");
        };
        (m.kind.as_str(), m.mime.as_deref(), data.as_str())
    }

    #[test]
    fn every_formats_inline_media_is_read_alike() {
        let url = format!("data:image/png;base64,{DATA}");
        let cases = [
            (
                "image",
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": DATA}}),
                "image",
                Some("image/png"),
            ),
            (
                "image",
                json!({"type": "image", "data": DATA, "mimeType": "image/png"}),
                "image",
                Some("image/png"),
            ),
            (
                "image_url",
                json!({"type": "image_url", "image_url": {"url": url, "detail": "low"}}),
                "image_url",
                Some("image/png"),
            ),
            (
                "input_image",
                json!({"type": "input_image", "image_url": url}),
                "input_image",
                Some("image/png"),
            ),
            (
                "input_audio",
                json!({"type": "input_audio", "input_audio": {"data": DATA, "format": "wav"}}),
                "input_audio",
                Some("audio/wav"),
            ),
            (
                "file",
                json!({"type": "file", "file": {"file_data": format!("data:application/pdf;base64,{DATA}")}}),
                "file",
                Some("application/pdf"),
            ),
            (
                "input_file",
                json!({"type": "input_file", "file_data": DATA, "filename": "a.pdf"}),
                "input_file",
                None,
            ),
            (
                "part",
                json!({"inlineData": {"mimeType": "video/mp4", "data": DATA}}),
                "inlineData",
                Some("video/mp4"),
            ),
            (
                "part",
                json!({"inline_data": {"mime_type": "audio/mp3", "data": DATA}}),
                "inlineData",
                Some("audio/mp3"),
            ),
        ];
        for (kind, part, label, mime) in cases {
            let m = Media::of(kind, &part).unwrap_or_else(|| panic!("{part} is media"));
            assert_eq!(inline(&m), (label, mime, DATA), "{part}");
            assert_eq!(m.bytes(), Some(16));
            assert_eq!(m.wire(), (kind, sorted_json(&part).as_str()));
        }
    }

    #[test]
    fn a_link_or_a_file_id_is_named_not_fetched() {
        let cases = [
            (
                "image",
                json!({"source": {"type": "url", "url": "https://x/a.png"}}),
                "https://x/a.png",
            ),
            (
                "document",
                json!({"source": {"type": "file", "file_id": "file_1"}}),
                "file_1",
            ),
            (
                "image_url",
                json!({"image_url": {"url": "https://x/b.jpg"}}),
                "https://x/b.jpg",
            ),
            ("input_image", json!({"file_id": "file_2"}), "file_2"),
            (
                "input_file",
                json!({"file_url": "https://x/c.pdf"}),
                "https://x/c.pdf",
            ),
            (
                "part",
                json!({"fileData": {"mimeType": "video/mp4", "fileUri": "gs://v"}}),
                "gs://v",
            ),
        ];
        for (kind, part, link) in cases {
            let m = Media::of(kind, &part).unwrap_or_else(|| panic!("{part} is media"));
            assert_eq!(m.source, Source::Link(link.into()));
            assert_eq!((m.bytes(), m.sha()), (None, None));
        }
    }

    #[test]
    fn what_is_not_media_is_left_to_its_reader() {
        for (kind, part) in [
            ("refusal", json!("no")),
            (
                "document",
                json!({"source": {"type": "text", "data": "plain"}}),
            ),
            ("attachment", json!({"file": "y"})),
            ("part", json!({"executableCode": {"code": "1"}})),
            ("image", json!({"type": "image"})),
        ] {
            assert_eq!(Media::of(kind, &part), None, "{part}");
        }
    }

    #[test]
    fn a_label_names_type_size_and_digest_and_never_the_bytes() {
        let big = "A".repeat(4 * 1024 * 300);
        let m = Media::of("image", &json!({"data": big, "mimeType": "image/png"})).unwrap();
        let label = m.label();
        assert!(label.starts_with("[image/png 900 KB sha:"), "{label}");
        assert!(!label.contains("AAAA"));
        let link = Media::of(
            "image_url",
            &json!({"image_url": {"url": format!("https://x/{}", "p".repeat(80))}}),
        )
        .unwrap()
        .label();
        assert!(
            link.starts_with("[image_url https://x/p") && link.ends_with("…]"),
            "{link}"
        );
        assert_eq!(size(512), "512 B");
        assert_eq!(size(3 * 1024 * 1024 + 200_000), "3.1 MB");
    }

    #[test]
    fn the_stored_form_reads_back_and_so_does_the_form_before_media_was_read() {
        let m = Media::of("image", &json!({"data": DATA, "mimeType": "image/png"})).unwrap();
        let back = Media::stored(&m.to_json()).unwrap();
        assert_eq!(
            (back.mime, back.source, back.kind),
            (m.mime.clone(), m.source.clone(), m.kind.clone())
        );
        assert_eq!(m.to_json()["bytes"], 16);
        let legacy = json!({"type": "other", "kind": "image", "value": {"data": DATA, "mimeType": "image/png"}});
        assert_eq!(Media::stored(&legacy).unwrap().source, m.source);
        assert_eq!(Media::stored(&json!({"type": "text", "text": "a"})), None);
        assert_eq!(Media::stored(&json!({"type": "media", "kind": "x"})), None);
    }

    #[test]
    fn as_an_mcp_part_an_image_and_a_sound_stay_what_they_are() {
        let of = |mime: &str| {
            Media::of("image", &json!({"data": DATA, "mimeType": mime}))
                .unwrap()
                .to_mcp()
        };
        assert_eq!(of("image/png")["type"], "image");
        assert_eq!(of("audio/wav")["type"], "audio");
        let pdf = of("application/pdf");
        assert_eq!(
            (pdf["type"].as_str(), pdf["resource"]["blob"].as_str()),
            (Some("resource"), Some(DATA))
        );
        let link = Media::of("input_image", &json!({"file_id": "f"}))
            .unwrap()
            .to_mcp();
        assert_eq!(link["type"], "resource_link");
    }

    #[test]
    fn a_tool_results_media_is_kept_apart_from_its_text() {
        let parts = [
            json!({"type": "text", "text": "shot"}),
            json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": DATA}}),
            json!({"type": "search_result", "x": 1}),
        ];
        let (text, media) = result_parts(&parts, &Noise::none(), Clone::clone);
        assert_eq!(text, "shot\n{\"type\":\"search_result\",\"x\":1}");
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].mime.as_deref(), Some("image/png"));
    }
}
