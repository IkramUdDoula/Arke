use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ammonia::{Builder, UrlRelative};
use arke_mail::InlineImage;
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use url::Url;

pub(super) const ORIGIN: &str = "https://arke-mail.localhost";
#[cfg(windows)]
pub(crate) const DOCUMENT_PATH: &str = "/message";
#[cfg(windows)]
pub(crate) const DOCUMENT_URL: &str = "https://arke-mail.localhost/message";
pub(super) const LINK_PATH: &str = "/link/";
pub(super) const IMAGE_PATH: &str = "/image/";

#[cfg(any(windows, test))]
const VIEWPORT_STYLE: &str = r#"
:root { color-scheme: light; }
body { margin: 0; padding: 12px 16px; background: white; color: #202124;
       font: 14px/1.45 system-ui, sans-serif; overflow-wrap: break-word; }
img { max-width: 100%; }
pre { white-space: pre-wrap; }
"#;

/// Sanitized, re-serialized mail and the only resources our local protocol can serve.
/// The message and inline images are held in memory rather than written into the browser profile.
pub(crate) struct HtmlDocument {
    #[cfg(any(windows, test))]
    pub(crate) markup: String,
    #[cfg(any(windows, test))]
    pub(crate) policy: &'static str,
    #[cfg(any(windows, test))]
    images: Arc<Vec<InlineImage>>,
    #[cfg(any(windows, test))]
    links: Vec<String>,
    has_remote_images: bool,
    pub(crate) unavailable: AtomicBool,
}

impl HtmlDocument {
    pub(crate) fn new(html: &str, images: &[InlineImage], remote_images: bool) -> Self {
        let images = Arc::new(
            images
                .iter()
                .filter(|image| is_raster(image))
                .cloned()
                .collect::<Vec<_>>(),
        );
        let mut sanitizer = Builder::empty();
        // This list includes the elements needed for newsletter layout. In particular, active
        // elements (including SVG, prefetch links, frames, forms, and refresh metadata) are absent.
        sanitizer
            .tags(
                [
                    "a",
                    "abbr",
                    "b",
                    "bdi",
                    "bdo",
                    "blockquote",
                    "br",
                    "caption",
                    "center",
                    "cite",
                    "code",
                    "col",
                    "colgroup",
                    "dd",
                    "del",
                    "div",
                    "dl",
                    "dt",
                    "em",
                    "figcaption",
                    "figure",
                    "font",
                    "h1",
                    "h2",
                    "h3",
                    "h4",
                    "h5",
                    "h6",
                    "hr",
                    "i",
                    "img",
                    "ins",
                    "kbd",
                    "li",
                    "mark",
                    "ol",
                    "p",
                    "pre",
                    "q",
                    "s",
                    "samp",
                    "small",
                    "span",
                    "strike",
                    "strong",
                    "style",
                    "sub",
                    "sup",
                    "table",
                    "tbody",
                    "td",
                    "tfoot",
                    "th",
                    "thead",
                    "tr",
                    "tt",
                    "u",
                    "ul",
                    "var",
                    "wbr",
                ]
                .into_iter()
                .collect(),
            )
            .clean_content_tags(
                ["iframe", "noscript", "object", "script", "svg", "template"]
                    .into_iter()
                    .collect(),
            )
            .generic_attributes(
                ["class", "dir", "id", "lang", "style", "title"]
                    .into_iter()
                    .collect(),
            )
            .tag_attributes(Default::default())
            .add_tag_attributes("a", ["href"])
            .add_tag_attributes(
                "table",
                [
                    "align",
                    "bgcolor",
                    "border",
                    "cellpadding",
                    "cellspacing",
                    "height",
                    "role",
                    "width",
                    "background",
                ],
            )
            .add_tag_attributes(
                "td",
                [
                    "align",
                    "bgcolor",
                    "colspan",
                    "height",
                    "rowspan",
                    "valign",
                    "width",
                    "background",
                ],
            )
            .add_tag_attributes(
                "th",
                [
                    "align",
                    "bgcolor",
                    "colspan",
                    "height",
                    "rowspan",
                    "valign",
                    "width",
                    "background",
                ],
            )
            .add_tag_attributes("tr", ["align", "bgcolor", "valign", "background"])
            .add_tag_attributes("div", ["align"])
            .add_tag_attributes("p", ["align"])
            .add_tag_attributes("font", ["color", "face", "size"])
            .add_tag_attributes("img", ["align", "alt", "border", "height", "src", "width"])
            .link_rel(None)
            .url_schemes(["http", "https", "mailto", "cid"].into_iter().collect())
            .url_relative(UrlRelative::PassThrough);

        let links = Arc::new(Mutex::new(Vec::new()));
        let has_remote_images = Arc::new(AtomicBool::new(false));
        let found_links = links.clone();
        let found_remote_images = has_remote_images.clone();
        let cid_images = images.clone();
        sanitizer.attribute_filter(move |tag, attribute, value| {
            if tag == "a" && attribute == "href" {
                if value.starts_with('#') {
                    return Some(value.into());
                }
                let url = external_link(value)?;
                let mut links = found_links.lock();
                let index = links.len();
                links.push(url.into());
                return Some(format!("{ORIGIN}{LINK_PATH}{index}").into());
            }
            if (tag == "img" && attribute == "src") || attribute == "background" {
                if let Some(index) = cid_index(value, &cid_images) {
                    return Some(format!("{ORIGIN}{IMAGE_PATH}{index}").into());
                }
                let url = web_url(value)?;
                found_remote_images.store(true, Ordering::Relaxed);
                return remote_images.then(|| url.to_string().into());
            }
            Some(value.into())
        });
        let fragment = sanitizer.clean(html).to_string();
        drop(sanitizer);
        // CSS images can appear in embedded style blocks or in style attributes. CSP does the
        // actual network enforcement, including escaped CSS URLs and requests made by the parser.
        let lowercase = fragment.to_ascii_lowercase();
        let css_may_have_images = lowercase.contains("url(") || lowercase.contains("image-set(");
        #[cfg(any(windows, test))]
        let markup = format!(
            "<!doctype html><html><head><meta charset=utf-8>\
             <meta name=viewport content=\"width=device-width, initial-scale=1\">\
             <style>{VIEWPORT_STYLE}</style></head><body>{fragment}</body></html>"
        );
        #[cfg(any(windows, test))]
        let policy = if remote_images {
            "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src 'self' http: https:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox allow-same-origin"
        } else {
            "default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox allow-same-origin"
        };
        #[cfg(any(windows, test))]
        let links = std::mem::take(&mut *links.lock());
        Self {
            #[cfg(any(windows, test))]
            markup,
            #[cfg(any(windows, test))]
            policy,
            #[cfg(any(windows, test))]
            images,
            #[cfg(any(windows, test))]
            links,
            has_remote_images: has_remote_images.load(Ordering::Relaxed) || css_may_have_images,
            unavailable: AtomicBool::new(false),
        }
    }

    pub(in crate::mail) fn has_remote_images(&self) -> bool {
        self.has_remote_images
    }

    pub(super) fn is_unavailable(&self) -> bool {
        self.unavailable.load(Ordering::Relaxed)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn opened_link(&self, navigation: &str) -> Option<&str> {
        let path = navigation.strip_prefix(ORIGIN)?.strip_prefix(LINK_PATH)?;
        let index = route_index(path)?;
        self.links.get(index).map(String::as_str)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn image(&self, path: &str) -> Option<&InlineImage> {
        self.images
            .get(route_index(path.strip_prefix(IMAGE_PATH)?)?)
    }
}

#[cfg(any(windows, test))]
fn route_index(path: &str) -> Option<usize> {
    let index: usize = path.parse().ok()?;
    (index.to_string() == path).then_some(index)
}

fn web_url(value: &str) -> Option<Url> {
    let value = value.trim();
    if value.chars().any(char::is_control) {
        return None;
    }
    let url = if value.starts_with("//") {
        Url::parse(&format!("https:{value}")).ok()?
    } else {
        Url::parse(value).ok()?
    };
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn external_link(value: &str) -> Option<Url> {
    if let Some(url) = web_url(value) {
        return Some(url);
    }
    let value = value.trim();
    if value.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let decoded = percent_decode_str(url.path()).decode_utf8().ok()?;
    (url.scheme() == "mailto" && !decoded.chars().any(char::is_control)).then_some(url)
}

fn cid_index(src: &str, images: &[InlineImage]) -> Option<usize> {
    let (scheme, escaped_id) = src.trim().split_once(':')?;
    if !scheme.eq_ignore_ascii_case("cid") {
        return None;
    }
    let decoded = percent_decode_str(escaped_id).decode_utf8().ok()?;
    let id = decoded
        .strip_prefix('<')
        .and_then(|id| id.strip_suffix('>'))
        .unwrap_or(&decoded);
    images
        .iter()
        .position(|image| image.content_id == id)
        .or_else(|| {
            images
                .iter()
                .position(|image| image.content_id.eq_ignore_ascii_case(id))
        })
}

fn is_raster(image: &InlineImage) -> bool {
    let bytes = &image.bytes;
    match image.mime_type.as_str() {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "image/bmp" => bytes.starts_with(b"BM"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_email_styles_and_tables_without_active_html() {
        let doc = HtmlDocument::new(
            r#"
            <!doctype html><html><head><meta http-equiv="refresh" content="0;url=https://invalid/">
            <style>.receipt { color: #ab16ff; background-image: url(https://invalid/tracker); }</style>
            <base href="https://invalid/"></head><body>
            <table width="600" cellpadding="4" class="receipt"><tr><td style="color: #000" onclick="alert(1)">Receipt</td></tr></table>
            <script>alert(1)</script><svg onload="alert(1)"></svg><form action="https://invalid/">
            <input value="pw"><button>Submit</button></form><iframe src="https://invalid/"></iframe>
            <img src="https://invalid/track" srcset="https://invalid/2x 2x"></body></html>"#,
            &[],
            false,
        );
        assert!(doc.markup.contains(".receipt { color: #ab16ff"));
        assert!(doc.markup.contains("cellpadding=\"4\""));
        assert!(doc.markup.contains("style=\"color: #000\""));
        for stripped in [
            "<script",
            "<svg",
            "<form",
            "<iframe",
            "<input",
            "<button",
            "<base",
            "http-equiv",
            "onclick=",
            "srcset=",
            "src=\"https://invalid/track",
        ] {
            assert!(!doc.markup.contains(stripped), "{stripped}");
        }
        assert!(doc.policy.contains("img-src 'self';"));
        assert!(doc.policy.contains("frame-ancestors 'none'"));
        assert!(doc.has_remote_images());
    }

    #[test]
    fn resolves_only_raster_cids_and_opted_in_remote_images() {
        let images = [
            InlineImage {
                content_id: "Logo@local".into(),
                mime_type: "image/gif".into(),
                bytes: b"GIF89a".to_vec(),
            },
            InlineImage {
                content_id: "bad".into(),
                mime_type: "image/png".into(),
                bytes: b"<svg/>".to_vec(),
            },
        ];
        let doc = HtmlDocument::new(
            r#"<img src="CID:Logo%40local"><img src="cid:bad"><img src="data:image/png,x"><img src="//example.invalid/p.png">"#,
            &images,
            true,
        );
        assert_eq!(doc.image("/image/0"), Some(&images[0]));
        assert!(doc.image("/image/1").is_none());
        assert!(
            doc.markup
                .contains("src=\"https://arke-mail.localhost/image/0\"")
        );
        assert!(doc.markup.contains("src=\"https://example.invalid/p.png\""));
        assert!(!doc.markup.contains("data:image"));
        assert!(doc.policy.contains("img-src 'self' http: https:;"));
        assert!(doc.has_remote_images());
    }

    #[test]
    fn rewrites_clicks_to_exact_inert_routes() {
        let doc = HtmlDocument::new(
            r#"
            <a href="https://example.invalid/path?q=1&amp;x=2" target="_blank" ping="https://invalid">Go</a>
            <a href="mailto:someone@example.invalid">Email</a>
            <a href="JaVaScRiPt:alert(1)">Script</a><a href="file:///C:/Windows">File</a>
            <a href="https://user:pass@example.invalid/">Credentials</a>"#,
            &[],
            false,
        );
        assert_eq!(
            doc.opened_link("https://arke-mail.localhost/link/0"),
            Some("https://example.invalid/path?q=1&x=2")
        );
        assert_eq!(
            doc.opened_link("https://arke-mail.localhost/link/1"),
            Some("mailto:someone@example.invalid")
        );
        assert!(
            doc.opened_link("https://arke-mail.localhost/link/2")
                .is_none()
        );
        assert!(
            doc.opened_link("https://arke-mail.localhost/link/0?extra")
                .is_none()
        );
        assert!(
            doc.opened_link("https://arke-mail.localhost.evil/link/0")
                .is_none()
        );
        assert!(!doc.markup.contains("target=\"_blank\""));
        assert!(!doc.markup.contains("ping="));
    }
}
