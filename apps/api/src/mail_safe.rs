//! Untrusted email content. Filenames, HTML, and storage paths are data.
//! Nothing in this module fetches a URL.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const TEN_MIB: usize = 10 * 1024 * 1024;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn receipt_files_dir() -> PathBuf {
    match std::env::var("TALLY_RECEIPT_FILES") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
        _ => PathBuf::from("/app/data/receipt-files"),
    }
}

/// Disk name is the hash. The original filename is not used as a path.
pub fn write_hashed(dir: &Path, bytes: &[u8]) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let hash = sha256_hex(bytes);
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("hash refused");
    }
    let path = dir.join(&hash);
    if path.parent() != Some(dir) {
        bail!("hash path refused");
    }
    if !path.exists() {
        let tmp = dir.join(format!(".{hash}.part"));
        std::fs::write(&tmp, bytes).context("write receipt bytes")?;
        std::fs::rename(&tmp, &path).context("store receipt bytes")?;
    }
    Ok(path)
}

pub fn read_hashed(dir: &Path, hash: &str) -> Result<Vec<u8>> {
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("hash refused");
    }
    let path = dir.join(hash);
    let root = dir.canonicalize().context("receipt directory")?;
    let canon = path.canonicalize().context("receipt file")?;
    if !canon.starts_with(&root) {
        bail!("receipt path refused");
    }
    if is_cencora_location(&canon.to_string_lossy()) {
        bail!("Cencora copy refused");
    }
    let bytes = std::fs::read(&canon).context("read receipt file")?;
    if bytes.len() > 32 * 1024 * 1024 {
        bail!("receipt file is too large");
    }
    Ok(bytes)
}

pub fn is_cencora_location(value: &str) -> bool {
    let folded = value.replace('\\', "/").to_ascii_lowercase();
    folded.contains("stasis/cencora")
}

pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let mut out = String::new();
    for c in base.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
        if out.len() >= 120 {
            break;
        }
    }
    let trimmed = out.trim_matches('.').trim_matches('_');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

const ALLOWED: &[&str] = &[
    "p", "br", "div", "span", "table", "thead", "tbody", "tr", "td", "th", "ul", "ol", "li", "h1",
    "h2", "h3", "h4", "h5", "h6", "strong", "em", "b", "i", "blockquote", "pre", "hr", "caption",
];

const SKIP_BODY: &[&str] = &[
    "script", "style", "iframe", "object", "embed", "svg", "noscript", "head", "title", "form",
];

fn allowed(tag: &str) -> bool {
    ALLOWED.contains(&tag)
}

fn skips_body(tag: &str) -> bool {
    SKIP_BODY.contains(&tag)
}

/// Drop scripts, remote images, and link targets. The result is display HTML only.
pub fn sanitize_html(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut out = String::new();
    let mut skip: Option<String> = None;
    while i < chars.len() {
        if chars[i] == '<' {
            if let Some(end) = comment_end(&chars, i) {
                i = end;
                continue;
            }
            if let Some(tag) = scan_tag(&chars, i) {
                i = tag.end;
                if let Some(open) = skip.as_ref() {
                    if tag.closing && tag.name == *open {
                        skip = None;
                    }
                    continue;
                }
                if tag.closing {
                    if allowed(&tag.name) {
                        out.push_str("</");
                        out.push_str(&tag.name);
                        out.push('>');
                    }
                    continue;
                }
                if skips_body(&tag.name) && !tag.self_close {
                    skip = Some(tag.name);
                    continue;
                }
                if allowed(&tag.name) {
                    out.push('<');
                    out.push_str(&tag.name);
                    out.push('>');
                }
                continue;
            }
        }
        if skip.is_none() {
            match chars[i] {
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '&' => out.push_str("&amp;"),
                c => out.push(c),
            }
        }
        i += 1;
    }
    out
}

struct Tag {
    end: usize,
    name: String,
    closing: bool,
    self_close: bool,
}

fn comment_end(chars: &[char], start: usize) -> Option<usize> {
    let marker: Vec<char> = "<!--".chars().collect();
    if start + marker.len() > chars.len() {
        return None;
    }
    if chars[start..start + marker.len()] != marker {
        return None;
    }
    let mut i = start + marker.len();
    while i + 2 < chars.len() {
        if chars[i] == '-' && chars[i + 1] == '-' && chars[i + 2] == '>' {
            return Some(i + 3);
        }
        i += 1;
    }
    Some(chars.len())
}

fn scan_tag(chars: &[char], start: usize) -> Option<Tag> {
    if chars.get(start) != Some(&'<') {
        return None;
    }
    let mut i = start + 1;
    let mut closing = false;
    if chars.get(i) == Some(&'/') {
        closing = true;
        i += 1;
    }
    let name_at = i;
    while i < chars.len() && (chars[i].is_ascii_alphanumeric()) {
        i += 1;
    }
    if i == name_at {
        return None;
    }
    let name: String = chars[name_at..i].iter().collect::<String>().to_ascii_lowercase();
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if c == '>' {
            let self_close = i > start && chars[i - 1] == '/';
            return Some(Tag {
                end: i + 1,
                name,
                closing,
                self_close,
            });
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_drops_remote_images_scripts_and_link_targets() {
        let raw = r#"<p onclick="steal()">Cafe</p><script>evil()</script><img src="https://evil.test/a.png"><a href="https://evil.test/x">note</a>"#;
        let safe = sanitize_html(raw);
        assert!(safe.contains("Cafe"));
        assert!(safe.contains("note"));
        assert!(!safe.contains("script"));
        assert!(!safe.contains("evil"));
        assert!(!safe.contains("img"));
        assert!(!safe.contains("https://"));
        assert!(!safe.contains("onclick"));
        assert!(!safe.contains("href"));
    }

    #[test]
    fn filename_loses_path_and_odd_characters() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("a b.pdf"), "a_b.pdf");
        assert_eq!(sanitize_filename(".."), "file");
    }

    #[test]
    fn cencora_copy_is_recognised() {
        assert!(is_cencora_location(r"Stasis\Cencora\Inbox\a.eml"));
        assert!(is_cencora_location("Stasis/Cencora/x"));
        assert!(!is_cencora_location("/app/data/receipt-files/abc"));
    }

    #[test]
    fn bytes_are_stored_by_hash() {
        let dir = std::env::temp_dir().join(format!("tally-hash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = write_hashed(&dir, b"receipt-bytes").unwrap();
        let hash = sha256_hex(b"receipt-bytes");
        assert_eq!(path.file_name().unwrap(), hash.as_str());
        assert_eq!(read_hashed(&dir, &hash).unwrap(), b"receipt-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
