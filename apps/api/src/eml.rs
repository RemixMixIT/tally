//! Minimal MIME reader for one receipt email. It does not follow links.

use crate::mail_safe::sanitize_html;
use base64::{engine::general_purpose::STANDARD as B64, Engine};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmlPart {
    pub filename: Option<String>,
    pub content_type: String,
    pub inline: bool,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEml {
    pub from: String,
    pub subject: String,
    pub date_raw: String,
    pub body_text: String,
    pub body_html_safe: String,
    pub parts: Vec<EmlPart>,
}

pub fn parse_eml(bytes: &[u8]) -> Result<ParsedEml, String> {
    let text = String::from_utf8_lossy(bytes);
    let (headers, body) = split_head_body(&text);
    let map = header_map(headers);
    let from = header(&map, "from").unwrap_or_default();
    let subject = header(&map, "subject").unwrap_or_default();
    let date_raw = header(&map, "date").unwrap_or_default();
    let content_type = header(&map, "content-type").unwrap_or_else(|| "text/plain".into());
    let encoding = header(&map, "content-transfer-encoding").unwrap_or_default();
    let mut parts = Vec::new();
    walk(&content_type, &encoding, "", body.as_bytes(), &mut parts)?;
    let body_text = parts
        .iter()
        .find(|p| p.content_type.starts_with("text/plain"))
        .map(|p| String::from_utf8_lossy(&p.bytes).trim().to_string())
        .unwrap_or_default();
    let body_html_safe = parts
        .iter()
        .find(|p| p.content_type.starts_with("text/html"))
        .map(|p| sanitize_html(&String::from_utf8_lossy(&p.bytes)))
        .unwrap_or_default();
    Ok(ParsedEml {
        from: address_only(&from),
        subject: subject.trim().to_string(),
        date_raw: date_raw.trim().to_string(),
        body_text,
        body_html_safe,
        parts,
    })
}

/// First PDF or image that is not an inline part.
pub fn primary_document(eml: &ParsedEml) -> Option<&EmlPart> {
    eml.parts.iter().find(|p| {
        !p.inline
            && (p.content_type.starts_with("application/pdf")
                || p.content_type.starts_with("image/"))
    })
}

fn walk(
    content_type: &str,
    encoding: &str,
    disposition: &str,
    body: &[u8],
    out: &mut Vec<EmlPart>,
) -> Result<(), String> {
    let mime = media_type(content_type);
    if mime.starts_with("multipart/") {
        let boundary = param(content_type, "boundary").ok_or_else(|| "multipart boundary missing".to_string())?;
        for part in split_multipart(body, &boundary) {
            let owned = String::from_utf8_lossy(&part).into_owned();
            let (headers, raw) = split_head_body(&owned);
            let map = header_map(headers);
            let child_type = header(&map, "content-type").unwrap_or_else(|| "text/plain".into());
            let child_enc = header(&map, "content-transfer-encoding").unwrap_or_default();
            let child_disp = header(&map, "content-disposition").unwrap_or_default();
            walk(&child_type, &child_enc, &child_disp, raw.as_bytes(), out)?;
        }
        return Ok(());
    }
    let decoded = decode(encoding, body)?;
    let filename = param(disposition, "filename")
        .or_else(|| param(content_type, "name"));
    let inline = is_inline(disposition, &mime, filename.as_deref());
    out.push(EmlPart {
        filename,
        content_type: mime,
        inline,
        bytes: decoded,
    });
    Ok(())
}

fn is_inline(disposition: &str, mime: &str, filename: Option<&str>) -> bool {
    let d = disposition.to_ascii_lowercase();
    if d.contains("attachment") {
        return false;
    }
    if d.contains("inline") {
        return true;
    }
    if mime.starts_with("text/") {
        return true;
    }
    filename.is_none()
}

fn split_head_body(raw: &str) -> (&str, &str) {
    if let Some(i) = raw.find("\r\n\r\n") {
        (&raw[..i], &raw[i + 4..])
    } else if let Some(i) = raw.find("\n\n") {
        (&raw[..i], &raw[i + 2..])
    } else {
        (raw, "")
    }
}

fn header_map(head: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in head.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some((_, value)) = current.as_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
            continue;
        }
        if let Some(done) = current.take() {
            out.push(done);
        }
        if let Some((name, value)) = line.split_once(':') {
            current = Some((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    if let Some(done) = current {
        out.push(done);
    }
    out
}

fn header(map: &[(String, String)], name: &str) -> Option<String> {
    map.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
}

fn media_type(header: &str) -> String {
    header
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_ascii_lowercase()
}

fn param(header: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let lower = header.to_ascii_lowercase();
    let at = lower.find(&needle)?;
    let rest = &header[at + needle.len()..];
    let rest = rest.trim();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        return Some(stripped[..end].to_string());
    }
    if let Some(stripped) = rest.strip_prefix('\'') {
        let end = stripped.find('\'')?;
        return Some(stripped[..end].to_string());
    }
    Some(
        rest.split([';', ' ', '\r', '\n'])
            .next()
            .unwrap_or("")
            .trim()
            .to_string(),
    )
    .filter(|s| !s.is_empty())
}

fn split_multipart(body: &[u8], boundary: &str) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(body);
    let mark = format!("--{boundary}");
    let mut parts = Vec::new();
    for chunk in text.split(&mark).skip(1) {
        let chunk = chunk.trim_start_matches(['\r', '\n']);
        if chunk.starts_with("--") {
            break;
        }
        if !chunk.is_empty() {
            parts.push(chunk.as_bytes().to_vec());
        }
    }
    parts
}

fn decode(encoding: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    match encoding.trim().to_ascii_lowercase().as_str() {
        "" | "7bit" | "8bit" | "binary" => Ok(body.to_vec()),
        "base64" => {
            let cleaned: String = String::from_utf8_lossy(body)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            B64.decode(cleaned).map_err(|_| "base64 part refused".to_string())
        }
        "quoted-printable" => Ok(decode_qp(&String::from_utf8_lossy(body))),
        _ => Err("content transfer encoding refused".into()),
    }
}

fn decode_qp(input: &str) -> Vec<u8> {
    let folded = input.replace("=\r\n", "").replace("=\n", "");
    let bytes = folded.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn address_only(from: &str) -> String {
    if let Some(start) = from.rfind('<') {
        if let Some(end) = from[start + 1..].find('>') {
            return from[start + 1..start + 1 + end].trim().to_string();
        }
    }
    from.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        b"From: Cafe North <cafe@example.test>\r\n\
Subject: Lunch\r\n\
Date: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=bound\r\n\
\r\n\
--bound\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Cafe North\r\n\
Date: 01/12/2026\r\n\
Total 12.40\r\n\
Visa\r\n\
--bound\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Disposition: inline\r\n\
\r\n\
<p>Cafe North</p><img src=\"https://evil.test/a.png\"><a href=\"https://evil.test/x\">note</a>\r\n\
--bound\r\n\
Content-Type: application/pdf\r\n\
Content-Disposition: attachment; filename=\"../../note.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjEK\r\n\
--bound\r\n\
Content-Type: image/png\r\n\
Content-Disposition: inline; filename=\"logo.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--bound--\r\n"
            .to_vec()
    }

    #[test]
    fn primary_is_the_first_non_inline_pdf() {
        let eml = parse_eml(&sample()).unwrap();
        assert_eq!(eml.from, "cafe@example.test");
        assert_eq!(eml.subject, "Lunch");
        assert!(eml.body_text.contains("Total 12.40"));
        assert!(!eml.body_html_safe.contains("https://"));
        assert!(!eml.body_html_safe.contains("<img"));
        assert!(eml.body_html_safe.contains("note"));
        let primary = primary_document(&eml).unwrap();
        assert_eq!(primary.content_type, "application/pdf");
        assert_eq!(primary.filename.as_deref(), Some("../../note.pdf"));
        assert!(primary.bytes.starts_with(b"%PDF"));
    }
}
