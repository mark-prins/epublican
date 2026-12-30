//! Reading a book directly: is it whole, is it locked, and how much text and how many
//! images does it hold? Used to prove that a repair lost nothing.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The two ways of scrambling embedded fonts, which are not DRM.
const FONT_ALGORITHMS: [&str; 2] = ["http://www.idpf.org/2008/embedding", "http://ns.adobe.com/pdf/enc#RC"];
/// More than this unpacked is refused: it is a zip bomb or not a book.
const MAX_UNPACKED: u64 = 2 << 30;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Content {
    /// Letters and digits in the text of the book's pages.
    pub letters: u64,
    pub images: u64,
}

impl Content {
    /// Why `self` cannot replace `original`, if it lost something.
    pub fn loss_from(&self, original: &Content) -> Option<String> {
        // Repairs move and rewrite markup but keep the words. A little slack covers odd cases,
        // such as a broken tag that used to be counted as text.
        if self.letters + original.letters / 200 < original.letters {
            return Some(format!("text shrank from {} to {} letters", original.letters, self.letters));
        }
        if self.images < original.images {
            return Some(format!("images fell from {} to {}", original.images, self.images));
        }
        None
    }
}

pub enum Book {
    Readable(Content),
    Locked,
}

/// Read every file in the book. Fails if any is damaged (each has a checksum).
pub fn read(path: &Path) -> Result<Book, String> {
    let file = File::open(path).map_err(|e| format!("cannot open: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("not a readable EPUB (zip) file: {e}"))?;
    let mut package = String::new();
    let mut pages = Vec::new();
    let mut images = Vec::new();
    let mut total = 0;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("damaged zip entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_UNPACKED - total + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("damaged file inside the book, {name}: {e}"))?;
        total += data.len() as u64;
        if total > MAX_UNPACKED {
            return Err("unpacks to more than 2 GB".into());
        }
        if name == "META-INF/encryption.xml" && is_locked(&decode(&data)) {
            return Ok(Book::Locked);
        }
        let base = name.rsplit('/').next().unwrap_or("").to_string();
        match base.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
            Some("opf") => package.push_str(&percent_decode(&decode(&data))),
            Some("xhtml" | "html" | "htm" | "xml") => pages.push((base, letters(&decode(&data)))),
            Some("jpg" | "jpeg" | "png" | "gif" | "svg" | "webp") => images.push(base),
            _ => {}
        }
    }
    // Stray files that the package does not list are not part of the book, and may be removed.
    let listed = |name: &String| package.contains(&percent_decode(name)) || package.contains(&name.replace('&', "&amp;"));
    Ok(Book::Readable(Content {
        letters: pages.iter().filter(|(n, _)| listed(n)).filter_map(|(_, l)| *l).sum(),
        images: images.iter().filter(|n| listed(n)).count() as u64,
    }))
}

/// True if anything but a font is encrypted.
fn is_locked(encryption: &str) -> bool {
    encryption.split("EncryptionMethod").skip(1).any(|part| {
        let tag = part.split('>').next().unwrap_or("");
        tag.contains("Algorithm") && !FONT_ALGORITHMS.iter().any(|a| tag.contains(a))
    })
}

fn decode(data: &[u8]) -> String {
    let wide = |f: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data[2..].chunks_exact(2).map(|c| f([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match data {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        _ => String::from_utf8_lossy(data).into_owned(),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Count the letters and digits a reader sees, tolerating any markup. None for a page that is
/// a table of contents, which an upgrade adds or rebuilds, or that is not a page at all.
fn letters(page: &str) -> Option<u64> {
    let lower = page.to_ascii_lowercase();
    if !lower.contains("<html") && !lower.contains("<body") {
        return None;
    }
    if lower.contains("<nav") && lower.contains("epub:type=\"toc\"") {
        return None;
    }
    // ASCII lower-casing keeps byte positions, so `lower` can be searched in place of `page`.
    let mut at = lower.find("<body").unwrap_or(0);
    let mut count = 0;
    while at < page.len() {
        let rest = &lower[at..];
        if let Some(tag) = rest.strip_prefix('<') {
            let skip = |end: &str| rest.find(end).map_or(rest.len(), |p| p + end.len());
            at += if tag.starts_with("!--") {
                skip("-->")
            } else if tag.starts_with("script") {
                skip("</script")
            } else if tag.starts_with("style") {
                skip("</style")
            } else {
                skip(">")
            };
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        count += count_text(&page[at..at + end]);
        at += end;
    }
    Some(count)
}

/// Entities count as nothing on both sides of `&`: `&eacute;` may become `é`, never the reverse.
fn count_text(text: &str) -> u64 {
    let mut count = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '&' {
            let entity = text[i + 1..].find(|c: char| !c.is_ascii_alphanumeric() && c != '#');
            if let Some(len) = entity.filter(|&n| n > 0 && text.as_bytes()[i + 1 + n] == b';') {
                while chars.next_if(|(j, _)| *j <= i + 1 + len).is_some() {}
            }
        } else if c.is_alphanumeric() {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_visible_text() {
        let page = "<html><head><title>No</title><style>p{}</style></head><body><p class=\"x\">Caf&eacute; &amp; 12</p><!-- no --><script>no()</script></body></html>";
        assert_eq!(letters(page), Some(5));
    }

    #[test]
    fn a_bare_ampersand_hides_nothing() {
        assert_eq!(count_text("Fish & chips"), 9);
        assert_eq!(count_text("Fish &amp; chips"), 9);
        assert_eq!(count_text("A&B; é"), 2);
        assert_eq!(count_text("tail &"), 4);
    }

    #[test]
    fn contents_pages_and_other_xml_are_left_out() {
        assert_eq!(letters("<html><body><nav epub:type=\"toc\">One</nav></body></html>"), None);
        assert_eq!(letters("<container>text</container>"), None);
    }

    #[test]
    fn only_font_scrambling_is_not_a_lock() {
        let method = |a: &str| format!("<enc:EncryptionMethod Algorithm=\"{a}\"/>");
        assert!(!is_locked(&method(FONT_ALGORITHMS[0])));
        assert!(!is_locked("<encryption/>"));
        assert!(is_locked(&(method(FONT_ALGORITHMS[1]) + &method("http://www.w3.org/2001/04/xmlenc#aes128-cbc"))));
    }

    #[test]
    fn loss_is_noticed() {
        let c = |letters, images| Content { letters, images };
        assert!(c(1000, 2).loss_from(&c(1000, 2)).is_none());
        assert!(c(996, 2).loss_from(&c(1000, 2)).is_none());
        assert!(c(900, 2).loss_from(&c(1000, 2)).is_some());
        assert!(c(1000, 1).loss_from(&c(1000, 2)).is_some());
        assert!(c(0, 0).loss_from(&c(5, 0)).is_some());
    }

    #[test]
    fn names_are_decoded() {
        assert_eq!(percent_decode("a%20b%C3%A9%zz%"), "a bé%zz%");
    }
}
