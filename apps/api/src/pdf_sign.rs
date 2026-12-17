//! Stamp a footer on every page and append the certificate page.
//!
//! `lopdf` is used only here. The original bytes are hashed by the caller
//! before this runs. There is no cryptographic PDF signature: the stamp,
//! the certificate, and the stored hashes are the record.
//!
//! The footer sits on a white band at the visual bottom, including landscape
//! pages and pages whose `/Rotate` is 90, 180, or 270. Times in the stamp
//! line are already Europe/London; this module does not read the clock.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

#[derive(Debug)]
pub struct SignError;

pub struct SignRequest<'a> {
    pub stamp_line: &'a str,
    pub certificate_lines: &'a [String],
}

pub struct SignOutput {
    pub stamped_body: Vec<u8>,
    pub signed: Vec<u8>,
}

pub struct SamplePage {
    pub width: f32,
    pub height: f32,
    pub rotate: i32,
    /// When set, the page omits MediaBox and inherits it from the page tree.
    pub inherit_media_box: bool,
    pub label: &'static str,
}

struct Footer {
    rect: [f32; 4],
    tm: [f32; 6],
    font_size: i64,
}

/// Draw the stamp onto every existing page, then append a certificate page
/// that carries the same stamp. The stamped body is the file before that page.
pub fn sign_pdf(original: &[u8], request: SignRequest<'_>) -> Result<SignOutput, SignError> {
    let mut doc = Document::load_mem(original).map_err(|_| SignError)?;
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err(SignError);
    }
    let ids: Vec<ObjectId> = pages.values().copied().collect();
    let stamp = pdf_safe(request.stamp_line);
    for id in ids {
        stamp_page(&mut doc, id, &stamp)?;
    }
    let stamped_body = save(&mut doc)?;
    append_certificate(&mut doc, &stamp, request.certificate_lines)?;
    let signed = save(&mut doc)?;
    Ok(SignOutput {
        stamped_body,
        signed,
    })
}

/// Signed pages plus a void note. A diagonal VOID mark is drawn on every page,
/// including the note. The signed bytes passed in are not modified.
pub fn void_pdf(signed: &[u8], note_lines: &[String]) -> Result<Vec<u8>, SignError> {
    let mut doc = Document::load_mem(signed).map_err(|_| SignError)?;
    append_void_note(&mut doc, note_lines)?;
    let ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    if ids.is_empty() {
        return Err(SignError);
    }
    for id in ids {
        mark_void(&mut doc, id)?;
    }
    save(&mut doc)
}

/// A small valid PDF for tests and for checking landscape and rotated pages.
pub fn sample_pdf(pages: &[SamplePage]) -> Result<Vec<u8>, SignError> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary!(
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica"
    ));
    let resources_id = doc.add_object(dictionary!(
        "Font" => dictionary! {
            "F1" => font_id,
        }
    ));
    let mut kids = Vec::new();
    for page in pages {
        let content = Stream::new(
            dictionary! {},
            format!("BT /F1 12 Tf 36 48 Td ({}) Tj ET", pdf_safe(page.label)).into_bytes(),
        );
        let content_id = doc.add_object(content);
        let mut dict = dictionary!(
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
        );
        if !page.inherit_media_box {
            dict.set(
                "MediaBox",
                vec![
                    0.into(),
                    0.into(),
                    pdf_num(page.width),
                    pdf_num(page.height),
                ],
            );
        }
        let rotate = norm_rotate(page.rotate);
        if rotate != 0 {
            dict.set("Rotate", rotate as i64);
        }
        kids.push(Object::Reference(doc.add_object(dict)));
    }
    let mut pages_dict = dictionary!(
        "Type" => "Pages",
        "Kids" => kids.clone(),
        "Count" => kids.len() as i64,
    );
    if let Some(first) = pages.first() {
        pages_dict.set(
            "MediaBox",
            vec![
                0.into(),
                0.into(),
                pdf_num(first.width),
                pdf_num(first.height),
            ],
        );
    }
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary!(
        "Type" => "Catalog",
        "Pages" => pages_id,
    ));
    doc.trailer.set("Root", catalog_id);
    save(&mut doc)
}

/// Plain text of each page, in order, from the decoded content streams.
pub fn page_texts(bytes: &[u8]) -> Result<Vec<String>, SignError> {
    let doc = Document::load_mem(bytes).map_err(|_| SignError)?;
    let pages = doc.get_pages();
    let mut out = Vec::new();
    for id in pages.values() {
        let mut raw = Vec::new();
        let contents = doc
            .get_object(*id)
            .map_err(|_| SignError)?
            .as_dict()
            .map_err(|_| SignError)?
            .get(b"Contents")
            .map_err(|_| SignError)?
            .clone();
        collect_streams(&doc, &contents, &mut raw)?;
        out.push(String::from_utf8_lossy(&raw).into_owned());
    }
    Ok(out)
}

fn stamp_page(doc: &mut Document, page_id: ObjectId, stamp: &str) -> Result<(), SignError> {
    let (llx, lly, urx, ury, rotate) = page_box(doc, page_id)?;
    let footer = footer_for(llx, lly, urx, ury, rotate, stamp.chars().count());
    let ops = footer_ops(&footer, stamp);
    let bytes = encode(&ops)?;
    append_stream(doc, page_id, bytes)?;
    ensure_font(doc, page_id)?;
    Ok(())
}

fn append_certificate(doc: &mut Document, stamp: &str, lines: &[String]) -> Result<(), SignError> {
    let width = 595.0;
    let height = 842.0;
    let footer = footer_for(0.0, 0.0, width, height, 0, stamp.chars().count());
    let mut ops = Vec::new();
    let mut y = height - 48.0;
    for line in lines {
        for piece in wrap_line(&pdf_safe(line)) {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(b"TallyStamp".to_vec()), Object::Integer(9)],
            ));
            ops.push(Operation::new(
                "rg",
                vec![Object::Integer(0), Object::Integer(0), Object::Integer(0)],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    Object::Integer(1),
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(1),
                    pdf_num(36.0),
                    pdf_num(y),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(piece.into_bytes())],
            ));
            ops.push(Operation::new("ET", vec![]));
            y -= 13.0;
        }
    }
    ops.extend(footer_ops(&footer, stamp));
    let bytes = encode(&ops)?;
    let mut stream_dict = Dictionary::new();
    stream_dict.set("Length", bytes.len() as i64);
    let content_id = doc.add_object(Stream::new(stream_dict, bytes));
    let font = stamp_font();
    let resources = dictionary!(
        "Font" => dictionary! {
            "TallyStamp" => font,
        }
    );
    let pages_id = pages_object_id(doc)?;
    let page_dict = dictionary!(
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), pdf_num(width), pdf_num(height)],
        "Contents" => content_id,
        "Resources" => resources,
    );
    let page_id = doc.add_object(page_dict);
    let mut pages = doc
        .get_object(pages_id)
        .map_err(|_| SignError)?
        .as_dict()
        .map_err(|_| SignError)?
        .clone();
    let mut kids = match pages.get(b"Kids").map_err(|_| SignError)? {
        Object::Array(items) => items.clone(),
        _ => return Err(SignError),
    };
    kids.push(Object::Reference(page_id));
    let count = kids.len() as i64;
    pages.set("Kids", kids);
    pages.set("Count", count);
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    Ok(())
}

fn mark_void(doc: &mut Document, page_id: ObjectId) -> Result<(), SignError> {
    let (llx, lly, urx, ury, _) = page_box(doc, page_id)?;
    let width = (urx - llx).abs().max(1.0);
    let height = (ury - lly).abs().max(1.0);
    let font = (width.min(height) / 8.0).clamp(18.0, 72.0).round() as i64;
    let cx = llx + width / 2.0;
    let cy = lly + height / 2.0;
    let ops = vec![
        Operation::new("q", vec![]),
        Operation::new(
            "RG",
            vec![pdf_num(0.6), Object::Integer(0), Object::Integer(0)],
        ),
        Operation::new("w", vec![pdf_num(2.0)]),
        Operation::new(
            "m",
            vec![pdf_num(llx + 12.0), pdf_num(lly + 12.0)],
        ),
        Operation::new(
            "l",
            vec![pdf_num(urx - 12.0), pdf_num(ury - 12.0)],
        ),
        Operation::new("S", vec![]),
        Operation::new(
            "m",
            vec![pdf_num(llx + 12.0), pdf_num(ury - 12.0)],
        ),
        Operation::new(
            "l",
            vec![pdf_num(urx - 12.0), pdf_num(lly + 12.0)],
        ),
        Operation::new("S", vec![]),
        Operation::new("BT", vec![]),
        Operation::new(
            "Tf",
            vec![Object::Name(b"TallyStamp".to_vec()), Object::Integer(font)],
        ),
        Operation::new(
            "rg",
            vec![pdf_num(0.6), Object::Integer(0), Object::Integer(0)],
        ),
        Operation::new(
            "Tm",
            vec![
                pdf_num(0.707),
                pdf_num(0.707),
                pdf_num(-0.707),
                pdf_num(0.707),
                pdf_num(cx - font as f32),
                pdf_num(cy),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal(b"VOID".to_vec())]),
        Operation::new("ET", vec![]),
        Operation::new("Q", vec![]),
    ];
    append_stream(doc, page_id, encode(&ops)?)?;
    ensure_font(doc, page_id)?;
    Ok(())
}

fn append_void_note(doc: &mut Document, lines: &[String]) -> Result<(), SignError> {
    let width = 595.0;
    let height = 842.0;
    let mut ops = Vec::new();
    let mut y = height - 48.0;
    for line in lines {
        for piece in wrap_line(&pdf_safe(line)) {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "Tf",
                vec![Object::Name(b"TallyStamp".to_vec()), Object::Integer(9)],
            ));
            ops.push(Operation::new(
                "rg",
                vec![Object::Integer(0), Object::Integer(0), Object::Integer(0)],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    Object::Integer(1),
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(1),
                    pdf_num(36.0),
                    pdf_num(y),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(piece.into_bytes())],
            ));
            ops.push(Operation::new("ET", vec![]));
            y -= 13.0;
        }
    }
    let bytes = encode(&ops)?;
    let mut stream_dict = Dictionary::new();
    stream_dict.set("Length", bytes.len() as i64);
    let content_id = doc.add_object(Stream::new(stream_dict, bytes));
    let resources = dictionary!(
        "Font" => dictionary! {
            "TallyStamp" => stamp_font(),
        }
    );
    let pages_id = pages_object_id(doc)?;
    let page_dict = dictionary!(
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), pdf_num(width), pdf_num(height)],
        "Contents" => content_id,
        "Resources" => resources,
    );
    let page_id = doc.add_object(page_dict);
    let mut pages = doc
        .get_object(pages_id)
        .map_err(|_| SignError)?
        .as_dict()
        .map_err(|_| SignError)?
        .clone();
    let mut kids = match pages.get(b"Kids").map_err(|_| SignError)? {
        Object::Array(items) => items.clone(),
        _ => return Err(SignError),
    };
    kids.push(Object::Reference(page_id));
    let count = kids.len() as i64;
    pages.set("Kids", kids);
    pages.set("Count", count);
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    Ok(())
}

fn footer_for(llx: f32, lly: f32, urx: f32, ury: f32, rotate: i32, text_len: usize) -> Footer {
    let width = (urx - llx).abs().max(1.0);
    let height = (ury - lly).abs().max(1.0);
    let rotate = norm_rotate(rotate);
    let span = match rotate {
        90 | 270 => height,
        _ => width,
    };
    let mut font_size = 7.0_f32;
    if text_len > 0 {
        let need = text_len as f32 * font_size * 0.52;
        let room = (span - 8.0).max(20.0);
        if need > room {
            font_size = (room / (text_len as f32 * 0.52)).clamp(4.0, 7.0);
        }
    }
    let font_size = font_size.round() as i64;
    let band = 14.0;
    let pad = 4.0;
    let (rect, tm) = match rotate {
        90 => (
            [llx, lly, band, height],
            [0.0, 1.0, -1.0, 0.0, llx + 10.0, lly + pad],
        ),
        180 => (
            [llx, ury - band, width, band],
            [-1.0, 0.0, 0.0, -1.0, urx - pad, ury - pad],
        ),
        270 => (
            [urx - band, lly, band, height],
            [0.0, -1.0, 1.0, 0.0, urx - 10.0, ury - pad],
        ),
        _ => (
            [llx, lly, width, band],
            [1.0, 0.0, 0.0, 1.0, llx + pad, lly + pad],
        ),
    };
    Footer {
        rect,
        tm,
        font_size,
    }
}

fn footer_ops(footer: &Footer, stamp: &str) -> Vec<Operation> {
    let [x, y, w, h] = footer.rect;
    let [a, b, c, d, e, f] = footer.tm;
    vec![
        Operation::new("q", vec![]),
        Operation::new(
            "rg",
            vec![Object::Integer(1), Object::Integer(1), Object::Integer(1)],
        ),
        Operation::new("re", vec![pdf_num(x), pdf_num(y), pdf_num(w), pdf_num(h)]),
        Operation::new("f", vec![]),
        Operation::new("BT", vec![]),
        Operation::new(
            "Tf",
            vec![
                Object::Name(b"TallyStamp".to_vec()),
                Object::Integer(footer.font_size),
            ],
        ),
        Operation::new(
            "rg",
            vec![Object::Integer(0), Object::Integer(0), Object::Integer(0)],
        ),
        Operation::new(
            "Tm",
            vec![
                pdf_num(a),
                pdf_num(b),
                pdf_num(c),
                pdf_num(d),
                pdf_num(e),
                pdf_num(f),
            ],
        ),
        Operation::new(
            "Tj",
            vec![Object::string_literal(stamp.as_bytes().to_vec())],
        ),
        Operation::new("ET", vec![]),
        Operation::new("Q", vec![]),
    ]
}

fn ensure_font(doc: &mut Document, page_id: ObjectId) -> Result<(), SignError> {
    let mut resources = resources_for_page(doc, page_id)?;
    let mut fonts = match resources.get(b"Font") {
        Ok(obj) => resolve_dict(doc, obj)?,
        Err(_) => Dictionary::new(),
    };
    if fonts.get(b"TallyStamp").is_err() {
        fonts.set("TallyStamp", stamp_font());
    }
    resources.set("Font", fonts);
    doc.get_object_mut(page_id)
        .map_err(|_| SignError)?
        .as_dict_mut()
        .map_err(|_| SignError)?
        .set("Resources", resources);
    Ok(())
}

fn stamp_font() -> Dictionary {
    dictionary!(
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    )
}

fn resources_for_page(doc: &Document, page_id: ObjectId) -> Result<Dictionary, SignError> {
    for id in page_chain(doc, page_id) {
        let dict = doc
            .get_object(id)
            .map_err(|_| SignError)?
            .as_dict()
            .map_err(|_| SignError)?;
        if let Ok(resources) = dict.get(b"Resources") {
            return resolve_dict(doc, resources);
        }
    }
    Ok(Dictionary::new())
}

fn page_box(doc: &Document, page_id: ObjectId) -> Result<(f32, f32, f32, f32, i32), SignError> {
    let chain = page_chain(doc, page_id);
    let mut media = None;
    let mut crop = None;
    let mut rotate = 0;
    for id in &chain {
        let dict = doc
            .get_object(*id)
            .map_err(|_| SignError)?
            .as_dict()
            .map_err(|_| SignError)?;
        if media.is_none() {
            if let Ok(value) = dict.get(b"MediaBox") {
                media = box_of(value);
            }
        }
        if crop.is_none() {
            if let Ok(value) = dict.get(b"CropBox") {
                crop = box_of(value);
            }
        }
        if rotate == 0 {
            if let Ok(value) = dict.get(b"Rotate") {
                if let Some(angle) = value.as_i64().ok() {
                    rotate = norm_rotate(angle as i32);
                }
            }
        }
    }
    let (llx, lly, urx, ury) = crop.or(media).unwrap_or((0.0, 0.0, 612.0, 792.0));
    Ok((llx, lly, urx, ury, rotate))
}

fn page_chain(doc: &Document, page_id: ObjectId) -> Vec<ObjectId> {
    let mut chain = vec![page_id];
    let mut current = page_id;
    for _ in 0..8 {
        let Ok(dict) = doc.get_object(current).and_then(|obj| obj.as_dict()) else {
            break;
        };
        let Ok(parent) = dict.get(b"Parent").and_then(|obj| obj.as_reference()) else {
            break;
        };
        if chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

fn append_stream(doc: &mut Document, page_id: ObjectId, data: Vec<u8>) -> Result<(), SignError> {
    let mut dict = Dictionary::new();
    dict.set("Length", data.len() as i64);
    let stream_id = doc.add_object(Stream::new(dict, data));
    let existing = doc
        .get_object(page_id)
        .map_err(|_| SignError)?
        .as_dict()
        .map_err(|_| SignError)?
        .get(b"Contents")
        .cloned()
        .ok();
    let contents = match existing {
        None => Object::Reference(stream_id),
        Some(Object::Reference(id)) => {
            Object::Array(vec![Object::Reference(id), Object::Reference(stream_id)])
        }
        Some(Object::Array(mut items)) => {
            items.push(Object::Reference(stream_id));
            Object::Array(items)
        }
        Some(_) => return Err(SignError),
    };
    doc.get_object_mut(page_id)
        .map_err(|_| SignError)?
        .as_dict_mut()
        .map_err(|_| SignError)?
        .set("Contents", contents);
    Ok(())
}

fn collect_streams(doc: &Document, obj: &Object, out: &mut Vec<u8>) -> Result<(), SignError> {
    match obj {
        Object::Reference(id) => {
            let next = doc.get_object(*id).map_err(|_| SignError)?;
            collect_streams(doc, next, out)
        }
        Object::Stream(stream) => {
            let data = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            out.extend_from_slice(&data);
            Ok(())
        }
        Object::Array(items) => {
            for item in items {
                collect_streams(doc, item, out)?;
            }
            Ok(())
        }
        _ => Err(SignError),
    }
}

fn resolve_dict(doc: &Document, obj: &Object) -> Result<Dictionary, SignError> {
    match obj {
        Object::Dictionary(dict) => Ok(dict.clone()),
        Object::Reference(id) => Ok(doc
            .get_object(*id)
            .map_err(|_| SignError)?
            .as_dict()
            .map_err(|_| SignError)?
            .clone()),
        _ => Err(SignError),
    }
}

fn pages_object_id(doc: &Document) -> Result<ObjectId, SignError> {
    let root = doc
        .trailer
        .get(b"Root")
        .map_err(|_| SignError)?
        .as_reference()
        .map_err(|_| SignError)?;
    doc.get_object(root)
        .map_err(|_| SignError)?
        .as_dict()
        .map_err(|_| SignError)?
        .get(b"Pages")
        .map_err(|_| SignError)?
        .as_reference()
        .map_err(|_| SignError)
}

fn box_of(obj: &Object) -> Option<(f32, f32, f32, f32)> {
    let Object::Array(items) = obj else {
        return None;
    };
    if items.len() != 4 {
        return None;
    }
    Some((
        number(&items[0])?,
        number(&items[1])?,
        number(&items[2])?,
        number(&items[3])?,
    ))
}

fn number(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(value) => Some(*value as f32),
        Object::Real(value) => Some(*value as f32),
        _ => None,
    }
}

fn pdf_num(value: f32) -> Object {
    if (value - value.round()).abs() < 0.01 {
        Object::Integer(value.round() as i64)
    } else {
        Object::Real(value)
    }
}

fn norm_rotate(angle: i32) -> i32 {
    let mut angle = angle % 360;
    if angle < 0 {
        angle += 360;
    }
    match angle {
        90 | 180 | 270 => angle,
        _ => 0,
    }
}

fn encode(ops: &[Operation]) -> Result<Vec<u8>, SignError> {
    Content {
        operations: ops.to_vec(),
    }
    .encode()
    .map_err(|_| SignError)
}

fn save(doc: &mut Document) -> Result<Vec<u8>, SignError> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).map_err(|_| SignError)?;
    Ok(bytes)
}

fn pdf_safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_control() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

fn wrap_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= 100 {
        return vec![line.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + 100).min(chars.len());
        out.push(chars[start..end].iter().collect());
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GMT: &str = "Approved by John Lancaster, 16 Dec 2026 14:05 GMT, Doc D-000123";
    const BST: &str = "Approved by John Lancaster, 1 Jul 2026 13:00 BST, Doc D-000123";

    fn pages() -> Vec<SamplePage> {
        vec![
            SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 0,
                inherit_media_box: false,
                label: "Synthetic test record portrait",
            },
            SamplePage {
                width: 792.0,
                height: 612.0,
                rotate: 0,
                inherit_media_box: false,
                label: "Synthetic test record landscape",
            },
            SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 90,
                inherit_media_box: true,
                label: "Synthetic test record rotated",
            },
            SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 180,
                inherit_media_box: false,
                label: "Synthetic test record upside down",
            },
            SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 270,
                inherit_media_box: false,
                label: "Synthetic test record turned",
            },
        ]
    }

    fn certificate() -> Vec<String> {
        vec![
            "Approver: John Lancaster, Tally user ID 1.".into(),
            "How he signed in: Tally session; one-time code re-entered at approval.".into(),
            "Approved: 16 Dec 2026 14:05 GMT, and UTC 2026-12-16T14:05:00Z.".into(),
            "Document: D-000123, Board minutes, Synthetic test record, 2026-12-16, version 1."
                .into(),
            "Original file name: minute.pdf.".into(),
            "Uploaded by finance-preparer at 16 Dec 2026 14:00 GMT.".into(),
            "SHA-256 of the original upload: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.".into(),
            "SHA-256 of the stamped pages: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.".into(),
            "Linked journal: none.".into(),
            "Check this file at Tally > Verify.".into(),
        ]
    }

    #[test]
    fn every_page_carries_a_gmt_stamp_and_the_certificate_lists_each_item() {
        let original = sample_pdf(&pages()).unwrap();
        let lines = certificate();
        let signed = sign_pdf(
            &original,
            SignRequest {
                stamp_line: GMT,
                certificate_lines: &lines,
            },
        )
        .unwrap();
        let body = page_texts(&signed.stamped_body).unwrap();
        assert_eq!(body.len(), 5);
        for page in &body {
            assert!(page.contains(GMT), "{page}");
            assert!(page.contains("1 1 1 rg"), "{page}");
        }
        assert!(body[0].contains("1 0 0 1 4 4 Tm"));
        assert!(body[2].contains("0 1 -1 0 10 4 Tm"));
        assert!(body[3].contains("-1 0 0 -1 608 788 Tm"));
        assert!(body[4].contains("0 -1 1 0 602 788 Tm"));
        let all = page_texts(&signed.signed).unwrap();
        assert_eq!(all.len(), 6);
        for page in &all {
            assert!(page.contains(GMT));
        }
        let certificate = &all[5];
        for line in &lines {
            assert!(certificate.contains(line), "{line}");
        }
        let signed_sha = crate::mail_safe::sha256_hex(&signed.signed);
        assert!(!signed
            .signed
            .windows(64)
            .any(|w| w == signed_sha.as_bytes()));
    }

    #[test]
    fn a_bst_stamp_is_on_a_landscape_page() {
        let original = sample_pdf(&[SamplePage {
            width: 792.0,
            height: 612.0,
            rotate: 0,
            inherit_media_box: false,
            label: "Synthetic test record",
        }])
        .unwrap();
        let signed = sign_pdf(
            &original,
            SignRequest {
                stamp_line: BST,
                certificate_lines: &["Linked journal: none.".into()],
            },
        )
        .unwrap();
        let pages = page_texts(&signed.signed).unwrap();
        assert!(pages.iter().all(|page| page.contains(BST)));
        assert!(pages[0].contains("1 0 0 1 4 4 Tm"));
    }

    #[test]
    fn void_marks_every_page_and_adds_the_note() {
        let original = sample_pdf(&pages()).unwrap();
        let signed = sign_pdf(
            &original,
            SignRequest {
                stamp_line: GMT,
                certificate_lines: &["Linked journal: none.".into()],
            },
        )
        .unwrap();
        let when = "16 Dec 2026 14:05 GMT";
        let note = vec![
            "VOID".into(),
            "Reason: Synthetic test record".into(),
            format!("When: {when}"),
            "SHA-256 of the signed file: abc.".into(),
        ];
        let voided = void_pdf(&signed.signed, &note).unwrap();
        assert_ne!(
            crate::mail_safe::sha256_hex(&signed.signed),
            crate::mail_safe::sha256_hex(&voided)
        );
        let pages = page_texts(&voided).unwrap();
        assert_eq!(pages.len(), 7);
        for page in &pages {
            assert!(page.contains("VOID"), "{page}");
        }
        let note_page = pages.last().unwrap();
        assert!(note_page.contains("Reason: Synthetic test record"));
        assert!(note_page.contains(when));
        assert!(note_page.contains("SHA-256 of the signed file"));
    }
}
