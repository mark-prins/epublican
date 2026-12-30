#!/usr/bin/env python3
"""Check the fixes made through calibre, on real epublift and calibre.

    EPUBLIFT=... CALIBRE_DEBUG=... python3 tests/test_calibre.py target/debug/epublican
"""
import hashlib, re, subprocess, sys, tempfile, unittest, zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path[:0] = [str(HERE), str(HERE.parent / "src")]
import make_samples
from calibre_fix import without_empty_comments

EPUBLICAN = str(Path(sys.argv.pop(1)).resolve())


def run(folder, *args):
    return subprocess.run([EPUBLICAN, str(folder), *args], capture_output=True, text=True, timeout=100)


def hashes(folder):
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in folder.rglob("*.epub") if "_epublican" not in p.parts}


class Comments(unittest.TestCase):
    def test_removed(self):
        for css, wanted in {"/**/": "", "/* \n */": "", "p{}/**//**/": "p{}", "a{color:red/**/}": "a{color:red}",
                            "/* a *//**/\n": "/* a */\n", "a{b:c; /**/ d:e}": "a{b:c;  d:e}"}.items():
            self.assertEqual(without_empty_comments(css)[0], wanted, css)

    def test_kept(self):
        for css in ("/* x */", "/***/", "/*/**/", "a{margin:0/**/auto}", "a/**/.b{c:d}", 'a{content:"/**/"}', "a{content:'\\'/**/'}",
                    "a{b:url(x /**/ y)}", 'a{content:"\\"/**/ "}', "/* open /**", "/*\\*/ a{} /* */x".replace("/* */", "/*b*/")):
            self.assertEqual(without_empty_comments(css), (css, 0), css)


class Books(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.folder = Path(cls.tmp.name, "books")
        make_samples.main(cls.folder)
        cls.first = run(cls.folder)
        cls.after = hashes(cls.folder)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def read(self, book, name):
        with zipfile.ZipFile(self.folder / book) as z:
            return z.read(name).decode()

    def test_images_and_svgs(self):
        book = "calibre reports.epub"
        page = self.read(book, "OEBPS/c1.xhtml")
        for tag in ('<img src="i.png" alt=""/>', '<img src="cover.png" alt="Cover"/>', '<img src="i.png" alt="A dot"/>'):
            self.assertIn(tag, page)
        self.assertRegex(self.read(book, "OEBPS/cover.xhtml"), r"<svg [^>]*><title>Cover</title><image")
        self.assertEqual(re.findall("<title>(.*?)</title><image", self.read(book, "OEBPS/c2.xhtml")), ["Image", "A dot"])

    def test_comments(self):
        page = self.read("calibre reports.epub", "OEBPS/c1.xhtml")
        self.assertIn("Beforeafter <!-- keep -->", page)
        css = self.read("calibre reports.epub", "OEBPS/s.css")
        self.assertIn("/* keep me */", css)
        self.assertEqual(css.count("/**/"), 3, css)

    def test_malformed_page_keeps_its_words(self):
        text = re.sub("<[^>]*>", "", self.read("malformed.epub", "OEBPS/c1.xhtml").split("<body")[1])
        self.assertEqual("".join(text.split()).split(">", 1)[-1], "OneFish&amp;chipsandpeasEndofit.")

    def test_dead_link_keeps_its_text(self):
        page = self.read("unfixable.epub", "OEBPS/c1.xhtml")
        self.assertIn("gone", page)
        self.assertNotIn("nowhere", page)

    def test_second_run_changes_nothing(self):
        again = run(self.folder)
        self.assertEqual(hashes(self.folder), self.after, again.stdout)
        self.assertIn("0 fixed", again.stdout)


unittest.main()
