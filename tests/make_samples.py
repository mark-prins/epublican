#!/usr/bin/env python3
"""Write a folder of small EPUBs, good and deliberately broken, for testing epublican."""
import sys, zipfile
from pathlib import Path

CONTAINER = '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>'
XHTML11 = '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">'
PNG = bytes.fromhex("89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000000c49444154789c63f8cfc0000003010100c9fe92ef0000000049454e44ae426082")


def page(title, body, head="", v3=False):
    doctype = "<!DOCTYPE html>" if v3 else XHTML11
    return (f'<?xml version="1.0" encoding="utf-8"?>\n{doctype}\n<html xmlns="http://www.w3.org/1999/xhtml">'
            f"<head><title>{title}</title>{head}</head>\n<body>\n{body}\n</body></html>")


def opf2(title, authors, manifest, spine, uid="urn:uuid:11111111-2222-4333-8444-555555555555", extra=""):
    creators = "".join(f'<dc:creator opf:role="aut">{a}</dc:creator>' for a in authors)
    return (f'<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid">'
            f'<metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf"><dc:title>{title}</dc:title>{creators}'
            f'<dc:language>en</dc:language><dc:identifier id="uid">{uid}</dc:identifier>{extra}</metadata>'
            f'<manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>{manifest}</manifest><spine toc="ncx">{spine}</spine></package>')


def ncx(points, uid="urn:uuid:11111111-2222-4333-8444-555555555555"):
    nav = "".join(f'<navPoint id="n{i}" playOrder="{i}"><navLabel><text>{t}</text></navLabel><content src="{s}"/></navPoint>'
                  for i, (t, s) in enumerate(points, 1))
    return (f'<?xml version="1.0" encoding="utf-8"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><head>'
            f'<meta name="dtb:uid" content="{uid}"/></head><docTitle><text>t</text></docTitle><navMap>{nav}</navMap></ncx>')


def write(path, files):
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr(zipfile.ZipInfo("mimetype"), "application/epub+zip")
        z.writestr("META-INF/container.xml", CONTAINER)
        for name, data in files.items():
            z.writestr(name, data)


H = 'media-type="application/xhtml+xml"'
CH = f'<item id="c1" href="c1.xhtml" {H}/><item id="c2" href="c2.xhtml" {H}/>'
SP = '<itemref idref="c1"/><itemref idref="c2"/>'
TOC = ncx([("One", "c1.xhtml"), ("Two", "c2.xhtml")])


def main(out):
    out = Path(out)
    p1, p2 = page("One", "<h1>One</h1><p>First chapter text.</p>"), page("Two", "<h1>Two</h1><p>Second chapter text.</p>")

    # Clean EPUB 2: only needs the upgrade.
    write(out / "clean2.epub", {"OEBPS/content.opf": opf2("A Clean Book", ["Ann Author"], CH, SP), "OEBPS/toc.ncx": TOC,
                                "OEBPS/c1.xhtml": p1, "OEBPS/c2.xhtml": p2})
    # Markup, NCX and package faults that epubsana repairs. The name has spaces, an accent and an apostrophe.
    write(out / "sub folder" / "Zoë's broken book.epub", {
        "OEBPS/content.opf": opf2("Zoë &amp; the Broken Book", ["Zoë Writer", "Bob Second"], CH, SP + '<itemref idref="c1"/>', extra="<dc:subject></dc:subject>"),
        "OEBPS/toc.ncx": ncx([("One", "c1.xhtml"), ("Two", "c2.xhtml")], uid="wrong-uid"),
        "OEBPS/c1.xhtml": page("", '<h1>One</h1><p>Space&nbsp;here &copy; and <strike>old</strike></p>loose text<p id="1bad">x</p>'),
        "OEBPS/c2.xhtml": page("Two", '<center><p>Centred</p></center><p><a href="c1.xhtml#1bad">link</a><br clear="all"/></p>')})
    # Faults calibre's checker knows about: bad CSS, stray files, wrong media type, wrong-case link, missing font.
    write(out / "-calibre style.epub", {
        "OEBPS/content.opf": opf2("Calibre Faults", ["Cal Ibre"], CH + '<item id="css" href="s.css" media-type="text/css"/><item id="i" href="a b.png" media-type="image/jpeg"/>', SP),
        "OEBPS/toc.ncx": TOC, "OEBPS/s.css": "p { color: red;; margin: 0 }\n@font-face { font-family: X; src: url(gone.ttf) }\nh1 { colr: blue }\n",
        "OEBPS/a b.png": PNG, "OEBPS/stray.txt": "not in the manifest",
        "OEBPS/c1.xhtml": page("One", '<h1>One</h1><p>Text <a href="C2.xhtml">next</a> <img src="a%20b.png" alt="dot"/></p>', '<link rel="stylesheet" type="text/css" href="s.css"/>'),
        "OEBPS/c2.xhtml": p2})
    # Not well-formed: unclosed tags and a bare ampersand.
    write(out / "malformed.epub", {"OEBPS/content.opf": opf2("Malformed", ["Mal Formed"], CH, SP), "OEBPS/toc.ncx": TOC,
                                   "OEBPS/c1.xhtml": page("One", "<h1>One</h1><p>Fish & chips<br>and <i>peas</p><p>End of it.</p>"), "OEBPS/c2.xhtml": p2})
    # What calibre reports but cannot fix: empty comments, images without alt, SVGs without a title.
    svg = '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" version="1.1" width="100%" height="100%" viewBox="0 0 1 1">{}<image width="1" height="1" xlink:href="{}"/></svg>'
    css = '/**/\n/* keep me */\np { margin: 0/**/auto; color: red /**/ }\n/* */ h1::before { content: "/**/" }\nh2 { background: url(i.png?/**/x) }/**//**/\n'
    write(out / "calibre reports.epub", {
        "OEBPS/content.opf": opf2("Only Reported", ["Al Text"], CH + f'<item id="cv" href="cover.xhtml" {H}/><item id="ci" href="cover.png" media-type="image/png"/>'
                                  '<item id="i" href="i.png" media-type="image/png"/><item id="css" href="s.css" media-type="text/css"/>', '<itemref idref="cv"/>' + SP,
                                  extra='<meta name="cover" content="ci"/>'),
        "OEBPS/toc.ncx": TOC, "OEBPS/s.css": css, "OEBPS/cover.png": PNG, "OEBPS/i.png": PNG,
        "OEBPS/cover.xhtml": page("Cover", f'<div>{svg.format("", "cover.png")}</div>'),
        "OEBPS/c1.xhtml": page("One", '<h1>One</h1><p>Before<!-- -->after <!-- keep --><img src="i.png"/> <img src="cover.png"/> <img src="i.png" alt="A dot"/></p>',
                               '<link rel="stylesheet" type="text/css" href="s.css"/><style type="text/css">/**/ p { color: red }</style>'),
        "OEBPS/c2.xhtml": page("Two", f'<h1>Two</h1><div>{svg.format("<title/>", "i.png")}</div><div>{svg.format("<title>A dot</title>", "i.png")}</div>')})
    # A link whose target only the author knows.
    write(out / "unfixable.epub", {"OEBPS/content.opf": opf2("Unfixable Link", [], CH, SP), "OEBPS/toc.ncx": TOC,
                                   "OEBPS/c1.xhtml": page("One", '<h1>One</h1><p><a href="nowhere.xhtml">gone</a></p>'), "OEBPS/c2.xhtml": p2})
    # Clean EPUB 3.
    nav = page("Nav", '<nav epub:type="toc" xmlns:epub="http://www.idpf.org/2007/ops"><ol><li><a href="c1.xhtml">One</a></li></ol></nav>', v3=True)
    write(out / "clean3.epub", {"OEBPS/content.opf": (
        '<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
        '<dc:title>Already Three</dc:title><dc:creator>Eve Three</dc:creator><dc:language>en</dc:language><dc:identifier id="uid">urn:uuid:99999999-2222-4333-8444-555555555555</dc:identifier>'
        f'<meta property="dcterms:modified">2024-01-01T00:00:00Z</meta></metadata><manifest><item id="nav" href="nav.xhtml" {H} properties="nav"/><item id="c1" href="c1.xhtml" {H}/></manifest>'
        '<spine><itemref idref="c1"/></spine></package>'), "OEBPS/nav.xhtml": nav, "OEBPS/c1.xhtml": page("One", "<h1>One</h1><p>Text.</p>", v3=True)})
    # DRM: the content is encrypted, so nothing may touch it.
    enc = ('<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData>'
           '<enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/><enc:CipherData><enc:CipherReference URI="OEBPS/c1.xhtml"/></enc:CipherData></enc:EncryptedData></encryption>')
    write(out / "drm.epub", {"META-INF/encryption.xml": enc, "META-INF/rights.xml": "<rights/>", "OEBPS/content.opf": opf2("Locked Book", ["Pub Lisher"], CH, SP),
                             "OEBPS/toc.ncx": TOC, "OEBPS/c1.xhtml": bytes(range(256)) * 4, "OEBPS/c2.xhtml": p2})
    # Not a zip at all, and a zip cut short.
    (out / "garbage.epub").write_bytes(b"this is not a zip file" * 50)
    whole = (out / "clean2.epub").read_bytes()
    (out / "truncated.epub").write_bytes(whole[: len(whole) // 2])


if __name__ == "__main__":
    main(sys.argv[1])
