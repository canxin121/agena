use url::Url;

use crate::{FetchedPage, PageContentStatus};

mod html;

pub fn robots_allows(body: &str, user_agent: &str, url: &str) -> bool {
    let product = user_agent
        .split(|ch: char| !ch.is_ascii_alphabetic() && ch != '-' && ch != '_')
        .next()
        .unwrap_or("");
    !product.is_empty()
        && robotstxt::DefaultMatcher::default().one_agent_allowed_by_robots(body, product, url)
}

/// Decode a bounded transport body using the declared HTTP charset, BOM, or
/// HTML `<meta charset>` hint. UTF-8 is the fallback; the returned flag makes
/// replacement characters explicit.
pub fn decode_response_body(bytes: &[u8], content_type: &str) -> (String, bool) {
    let label = content_type.split(';').skip(1).find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['"', '\'']))
    });
    let encoding = label
        .and_then(|value| encoding_rs::Encoding::for_label(value.as_bytes()))
        .or_else(|| encoding_rs::Encoding::for_bom(bytes).map(|(enc, _)| enc))
        .or_else(|| sniff_html_meta_charset(bytes))
        .unwrap_or(encoding_rs::UTF_8);
    let (text, _, errors) = encoding.decode(bytes);
    (text.into_owned(), errors)
}

fn sniff_html_meta_charset(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    let head = &bytes[..bytes.len().min(4096)];
    let lower: Vec<u8> = head.iter().map(u8::to_ascii_lowercase).collect();
    let mut cursor = 0;
    while let Some(offset) = find_bytes(&lower[cursor..], b"<meta") {
        let tag_start = cursor + offset + 5;
        if tag_start >= lower.len() || !lower[tag_start].is_ascii_whitespace() {
            cursor = tag_start;
            continue;
        }
        let Some(end_offset) = lower[tag_start..].iter().position(|&b| b == b'>') else {
            break;
        };
        let tag = &lower[tag_start..tag_start + end_offset];
        cursor = tag_start + end_offset + 1;
        if let Some(label) = extract_meta_charset_label(tag)
            && let Some(encoding) = encoding_rs::Encoding::for_label(label)
        {
            // Per WHATWG HTML prescan, ASCII `<meta charset="utf-16">` resolves to UTF-8.
            if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
                return Some(encoding_rs::UTF_8);
            }
            return Some(encoding);
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn extract_meta_charset_label(tag: &[u8]) -> Option<&[u8]> {
    let mut pos = 0;
    while let Some(offset) = find_bytes(&tag[pos..], b"charset") {
        let start = pos + offset;
        pos = start + 7;
        if start > 0 && (tag[start - 1].is_ascii_alphanumeric() || tag[start - 1] == b'-') {
            continue;
        }
        let mut i = pos;
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() || tag[i] != b'=' {
            continue;
        }
        i += 1;
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tag.len() {
            break;
        }
        let quote = matches!(tag[i], b'"' | b'\'').then_some(tag[i]);
        if quote.is_some() {
            i += 1;
        }
        let value_start = i;
        while i < tag.len() {
            let b = tag[i];
            if let Some(q) = quote {
                if b == q || b == b';' {
                    break;
                }
            } else if b.is_ascii_whitespace() || matches!(b, b';' | b'"' | b'\'' | b'/') {
                break;
            }
            i += 1;
        }
        let label = trim_ascii_whitespace(&tag[value_start..i]);
        if !label.is_empty() {
            return Some(label);
        }
    }
    None
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

#[allow(clippy::too_many_arguments)]
pub fn extract_page_from_body(
    requested_url: &Url,
    final_url: &Url,
    content_type: &str,
    status: u16,
    truncated: bool,
    rendered: bool,
    body: &str,
    etag: Option<String>,
    last_modified: Option<String>,
) -> FetchedPage {
    let raw_html_hash = blake3::hash(body.as_bytes()).to_hex().to_string();
    let extracted = if is_html_response(content_type, body) {
        html::extract(body, final_url)
    } else {
        html::ExtractedHtml {
            canonical_url: final_url.clone(),
            title: final_url.to_string(),
            markdown: body.to_string(),
            links: Vec::new(),
            strategy: "passthrough".into(),
            status: if body.trim().is_empty() {
                PageContentStatus::Empty
            } else {
                PageContentStatus::Readable
            },
            warnings: Vec::new(),
        }
    };
    let (markdown, clipped) = truncate_utf8(&extracted.markdown, 2 * 1024 * 1024);
    let mut warnings = extracted.warnings;
    if clipped {
        warnings.push("Extracted text was clipped to 2 MiB.".into());
    }

    FetchedPage {
        url: requested_url.to_string(),
        final_url: final_url.to_string(),
        canonical_url: extracted.canonical_url.to_string(),
        title: crate::preview_text(&extracted.title, 512),
        markdown,
        content_type: content_type.to_string(),
        status,
        truncated: truncated || clipped,
        rendered,
        extraction_strategy: extracted.strategy,
        content_status: extracted.status,
        warnings,
        raw_html_hash,
        etag,
        last_modified,
        links: extracted.links,
    }
}

fn is_html_response(content_type: &str, body: &str) -> bool {
    match content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "text/html" | "application/xhtml+xml" => true,
        "" | "application/octet-stream" => looks_like_html(body),
        _ => false,
    }
}

pub fn truncate_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    let prefix = agena_domain::text::truncate_utf8_prefix(input, max_bytes);
    (prefix.text.to_owned(), prefix.truncated)
}

pub fn looks_like_html(body: &str) -> bool {
    let head = body.trim_start();
    head.starts_with('<') || head.to_ascii_lowercase().contains("<html")
}

fn normalize_markdown(markdown: String) -> String {
    // Trailing spaces can be meaningful inside code and Markdown hard breaks.
    markdown.trim_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::decode_response_body;

    #[test]
    fn decode_response_body_sniffs_html_meta_charset_and_bom() {
        let (gbk_bytes, _, _) = encoding_rs::GBK
            .encode("<html><head><meta charset=\"gbk\"></head><body>中文测试内容</body></html>");
        let (decoded, errors) = decode_response_body(&gbk_bytes, "text/html");
        assert!(!errors);
        assert!(decoded.contains("中文测试内容"));

        let (http_equiv_bytes, _, _) = encoding_rs::GB18030.encode(
            "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=gb18030\"></head><body>旧站正文</body></html>",
        );
        let (decoded, errors) = decode_response_body(&http_equiv_bytes, "text/html");
        assert!(!errors);
        assert!(decoded.contains("旧站正文"));

        let mut bom_utf8 = vec![0xEF, 0xBB, 0xBF];
        bom_utf8.extend_from_slice("你好".as_bytes());
        let (decoded, errors) = decode_response_body(&bom_utf8, "text/plain");
        assert!(!errors);
        assert_eq!(decoded, "你好");
    }
}
