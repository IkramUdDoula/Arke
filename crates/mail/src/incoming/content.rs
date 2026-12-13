use std::collections::HashSet;

use mail_parser::decoders::html::html_to_text;
use mail_parser::{MessageParser, MessagePart};

use crate::{Attachment, Content, Error, InlineImage};

const TEXT_LIMIT: usize = 1024 * 1024;
const HTML_LIMIT: usize = 1024 * 1024;
const INLINE_IMAGE_BYTES_LIMIT: usize = 12 * 1024 * 1024;
const INLINE_IMAGE_COUNT_LIMIT: usize = 64;

pub(super) fn decode(raw: &[u8]) -> Result<Content, Error> {
    let message = MessageParser::new().parse(raw).ok_or(Error::Read)?;
    let mut body = String::new();
    // The parser decodes plain text and converts HTML fallbacks without fetching resources.
    for text in message.text_bodies() {
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            continue;
        }
        if !body.is_empty() && TEXT_LIMIT - body.len() >= 2 {
            body.push_str("\n\n");
        }
        let remaining = TEXT_LIMIT - body.len();
        body.push_str(&text[..text.floor_char_boundary(text.len().min(remaining))]);
        if text.len() >= remaining {
            break;
        }
    }
    body.retain(|ch| matches!(ch, '\r' | '\n' | '\t') || !ch.is_control());

    let html_part = find_html(message.root_part());
    let html = html_part
        .as_ref()
        // Four extra bytes distinguish an oversized body even at a UTF-8 boundary.
        .and_then(|part| part.text_prefix_bytes(HTML_LIMIT + 4))
        .filter(|text| text.len() <= HTML_LIMIT && !text.trim().is_empty())
        .map(|text| text.into_owned());
    // The parser uses the first related child for its plain-text fallback.
    // A message can designate a different related root via the start parameter.
    if body.is_empty()
        && let Some(text) = html.as_ref()
    {
        body = html_to_text(text);
        body.retain(|ch| matches!(ch, '\r' | '\n' | '\t') || !ch.is_control());
        body.truncate(body.floor_char_boundary(body.len().min(TEXT_LIMIT)));
    }
    let mut inline_images = Vec::new();
    let mut inline_parts = HashSet::new();
    if let Some(html_part) = html_part.as_ref().filter(|_| html.is_some()) {
        let mut branch = *html_part;
        let mut remaining = INLINE_IMAGE_BYTES_LIMIT;
        while let Some(parent) = branch.parent() {
            if parent.is_content_type("multipart", "related") {
                for part in parent.children().filter(|part| part.id() != branch.id()) {
                    if inline_images.len() == INLINE_IMAGE_COUNT_LIMIT || remaining == 0 {
                        break;
                    }
                    let Some(image) = inline_image(part, remaining) else {
                        continue;
                    };
                    inline_parts.insert(part.id());
                    if inline_images
                        .iter()
                        .any(|existing: &InlineImage| existing.content_id == image.content_id)
                    {
                        continue;
                    }
                    remaining -= image.bytes.len();
                    inline_images.push(image);
                }
            }
            branch = parent;
        }
    }

    let attachments = message
        .root()
        .parts()
        .filter(|part| {
            !part.is_multipart()
                && html_part.as_ref().is_none_or(|html| html.id() != part.id())
                && !inline_parts.contains(&part.id())
                && (explicit_attachment(part) || part.is_attachment() && !part.is_inline())
        })
        .enumerate()
        .map(|(index, part)| Attachment {
            name: safe_name(part.attachment_name().unwrap_or_default(), index + 1),
            bytes: part.decoded().into_owned(),
        })
        .collect();
    Ok(Content {
        body,
        html,
        inline_images,
        attachments,
    })
}

fn find_html(part: MessagePart<'_>) -> Option<MessagePart<'_>> {
    if explicit_attachment(&part) {
        return None;
    }
    if part.is_content_type("text", "html") {
        return (part.is_text() && part.attachment_name().is_none()).then_some(part);
    }
    let mut children = part.children();
    if part.is_content_type("multipart", "related") {
        let start = part.content_type().and_then(|kind| kind.attribute("start"));
        let root = start
            .and_then(normalize_content_id)
            .and_then(|id| {
                part.children()
                    .find(|child| child.content_id().and_then(normalize_content_id) == Some(id))
            })
            .or_else(|| children.next());
        return root.and_then(find_html);
    }
    if part.is_content_type("multipart", "alternative") {
        return children.rev().find_map(find_html);
    }
    children.find_map(find_html)
}

fn explicit_attachment(part: &MessagePart<'_>) -> bool {
    part.content_disposition()
        .is_some_and(|disposition| disposition.is_attachment())
}

fn normalize_content_id(id: &str) -> Option<&str> {
    let id = id.trim();
    let id = id
        .strip_prefix('<')
        .and_then(|id| id.strip_suffix('>'))
        .unwrap_or(id)
        .trim();
    (!id.is_empty()
        && !id.contains(['<', '>'])
        && !id.chars().any(|ch| ch.is_control() || ch.is_whitespace()))
    .then_some(id)
}

fn inline_image(part: MessagePart<'_>, remaining: usize) -> Option<InlineImage> {
    let content_id = part.content_id().and_then(normalize_content_id)?;
    let mime_type = ["png", "jpeg", "gif", "webp", "bmp"]
        .into_iter()
        .find(|subtype| part.is_content_type("image", subtype))?;
    let bytes = part.decoded();
    if bytes.is_empty() || bytes.len() > remaining {
        return None;
    }
    Some(InlineImage {
        content_id: content_id.into(),
        mime_type: format!("image/{mime_type}"),
        bytes: bytes.into_owned(),
    })
}

fn safe_name(raw: &str, index: usize) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .map(|ch| {
            if matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                ch
            }
        })
        .take(200)
        .collect();
    let clean = clean[..clean.floor_char_boundary(clean.len().min(200))]
        .trim_matches(|ch: char| ch == '.' || ch.is_whitespace());
    if clean.is_empty() {
        return format!("attachment-{index}");
    }

    let stem = clean
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(suffix.as_bytes(), [b'1'..=b'9']) || matches!(suffix, "¹" | "²" | "³")
        })
    {
        format!("_{clean}")
    } else {
        clean.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_user_attachments_and_skips_inline_images() {
        let raw = concat!(
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=fixture\r\n\r\n",
            "--fixture\r\nContent-Type: text/plain\r\n\r\nPlain version\r\n",
            "--fixture\r\nContent-Type: image/png\r\n",
            "Content-Disposition: inline; filename=signature.png\r\n",
            "Content-ID: <signature@example.test>\r\n\r\nimage\r\n",
            "--fixture\r\nContent-Type: application/octet-stream\r\n",
            "Content-Disposition: attachment; filename=\"../../sample.txt\"\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\nY2FmZQ==\r\n",
            "--fixture--\r\n",
        );
        assert_eq!(
            decode(raw.as_bytes()),
            Ok(Content {
                body: "Plain version".into(),
                attachments: vec![Attachment {
                    name: "sample.txt".into(),
                    bytes: b"cafe".to_vec()
                }],
                ..Content::default()
            })
        );
    }

    #[test]
    fn preserves_html_and_resolves_only_raster_images_from_its_related_body() {
        let raw = concat!(
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=alt\r\n\r\n",
            "--alt\r\nContent-Type: text/plain\r\n\r\nPlain version\r\n",
            "--alt\r\nContent-Type: text/html\r\n\r\n<p>Earlier alternative</p>\r\n",
            "--alt\r\nContent-Type: multipart/related; boundary=rel; ",
            "start=\"<body@example.test>\"\r\n\r\n",
            "--rel\r\nContent-Type: image/PNG\r\n",
            "Content-ID: <logo@example.test>\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n",
            "--rel\r\nContent-Type: text/html; charset=utf-8\r\n",
            "Content-ID: <body@example.test>\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
            "<style>p{color:red}</style><p>caf=C3=A9</p><img src=3D\"cid:logo@example.test\">\r\n",
            "--rel\r\nContent-Type: image/png\r\n",
            "Content-Disposition: inline\r\nContent-ID: <logo@example.test>\r\n\r\nduplicate\r\n",
            "--rel\r\nContent-Type: image/svg+xml\r\n",
            "Content-ID: <svg@example.test>\r\n\r\n<svg/>\r\n",
            "--rel\r\nContent-Type: text/html\r\n",
            "Content-ID: <other@example.test>\r\n\r\n<html>Another resource</html>\r\n",
            "--rel--\r\n--alt--\r\n",
        );
        let content = decode(raw.as_bytes()).unwrap();
        assert_eq!(content.body, "Plain version");
        assert_eq!(
            content.html.as_deref(),
            Some("<style>p{color:red}</style><p>café</p><img src=\"cid:logo@example.test\">")
        );
        assert_eq!(
            content.inline_images,
            vec![InlineImage {
                content_id: "logo@example.test".into(),
                mime_type: "image/png".into(),
                bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            }]
        );
        assert!(content.attachments.is_empty());
    }

    #[test]
    fn keeps_an_html_only_message_and_its_plain_text_fallback() {
        let raw = b"Content-Type: text/html\r\n\r\n<b>HTML only</b>";
        let content = decode(raw).unwrap();
        assert_eq!(content.html.as_deref(), Some("<b>HTML only</b>"));
        assert_eq!(content.body.trim(), "HTML only");
    }

    #[test]
    fn excludes_html_attachments_and_forwarded_messages_from_the_display_body() {
        let raw = concat!(
            "Content-Type: multipart/mixed; boundary=mixed\r\n\r\n",
            "--mixed\r\nContent-Type: text/plain\r\n\r\nOuter message\r\n",
            "--mixed\r\nContent-Type: text/html\r\n",
            "Content-Disposition: attachment; filename=page.html\r\n\r\n<b>File</b>\r\n",
            "--mixed\r\nContent-Type: message/rfc822\r\n\r\n",
            "Content-Type: text/html\r\n\r\n<b>Forwarded message</b>\r\n",
            "--mixed--\r\n",
        );
        let content = decode(raw.as_bytes()).unwrap();
        assert_eq!(content.body, "Outer message");
        assert_eq!(content.html, None);
        assert!(content.inline_images.is_empty());
        assert_eq!(content.attachments[0].name, "page.html");
    }

    #[test]
    fn uses_plain_text_when_decoded_html_exceeds_the_limit() {
        let raw = format!(
            "Content-Type: multipart/alternative; boundary=alt\r\n\r\n\
             --alt\r\nContent-Type: text/plain\r\n\r\nPlain version\r\n\
             --alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>{}</p>\r\n\
             --alt--\r\n",
            "🦀".repeat(HTML_LIMIT / 4)
        );
        let content = decode(raw.as_bytes()).unwrap();
        assert_eq!(content.body, "Plain version");
        assert_eq!(content.html, None);
        assert!(content.inline_images.is_empty());
    }

    #[test]
    fn sanitizes_windows_device_filenames() {
        assert_eq!(safe_name("C:\\file\\COM7.txt", 1), "_COM7.txt");
        assert_eq!(safe_name("..", 2), "attachment-2");
    }
}
