#!/usr/bin/env python3
"""Check that originals survive every kind of failure.

    EPUBLIFT=/path/to/epublift python3 tests/test_safety.py target/debug/epublican

Wraps the real epublift in one that misbehaves, runs epublican, and compares files.
calibre is not needed. The cases run at the same time, each in its own folder.
"""
import hashlib, os, signal, stat, subprocess, sys, tempfile, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
sys.dont_write_bytecode = True
import make_samples

EPUBLICAN, REAL = str(Path(sys.argv[1]).resolve()), os.environ["EPUBLIFT"]
OUT = 'for a; do [ "$p" = -o ] && o="$a"; p="$a"; done'  # finds the output path in "$@"
# Each is the body of a shell script; "real" runs the real epublift.
FAULTS = {
    "hang in repair": 'case "$1" in repair) sleep 60;; *) real "$@";; esac',
    "crash in repair": 'case "$1" in repair) kill -SEGV $$;; *) real "$@";; esac',
    "exit 2 in repair": 'case "$1" in repair) echo "error: disk full" >&2; exit 2;; *) real "$@";; esac',
    "nonsense from check": 'case "$1" in check) echo "not json";; *) real "$@";; esac',
    "check without counts": 'case "$1" in check) echo \'{"inputs":[{"status":"ok","items":[]}]}\';; *) real "$@";; esac',
    "crash in upgrade": 'case "$1" in --force) kill -SEGV $$;; *) real "$@";; esac',
    "upgrade writes half a file": f'real "$@"; c=$?; case "$1" in --force) {OUT}; head -c 900 "$o" > "$o.x"; mv "$o.x" "$o";; esac; exit $c',
    "upgrade loses the text": f'real "$@"; c=$?; case "$1" in --force) {OUT}; "$PYTHON" "$DROP" "$o";; esac; exit $c',
}
DROP = '''import re, sys, zipfile
p = sys.argv[1]
with zipfile.ZipFile(p) as z: files = [(i, z.read(i)) for i in z.infolist()]
with zipfile.ZipFile(p, "w") as z:
    for i, d in files: z.writestr(i, re.sub(rb"(?s)<p>.*?</p>", b"<p></p>", d) if i.filename.endswith("c1.xhtml") else d)
'''


def hashes(folder):
    return {str(p.relative_to(folder)): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in Path(folder).rglob("*") if p.is_file() and "_epublican" not in p.parts}


def books(tmp):
    folder = Path(tmp, "books")
    make_samples.main(folder)
    return folder


def wrapper(tmp, body):
    path = Path(tmp, "epublift")
    Path(tmp, "drop.py").write_text(DROP)
    path.write_text(f'#!/bin/sh\nPYTHON="{sys.executable}"; DROP="{tmp}/drop.py"\nreal() {{ "{REAL}" "$@"; }}\n{body}\n')
    path.chmod(0o755)
    return path


def run(folder, *args, lift=REAL):
    return subprocess.run([EPUBLICAN, str(folder), "--no-calibre", "--epublift", str(lift), *args], capture_output=True, text=True, timeout=50)


def fault(body):
    def test(tmp):
        folder = books(tmp)
        before = hashes(folder)
        r = run(folder, "--timeout", "4", "-j", "10", lift=wrapper(tmp, body))
        assert r.returncode == 1, r
        after = hashes(folder)
        assert after.keys() == before.keys(), "files appeared or vanished"
        changed = [k for k in before if before[k] != after[k]]
        assert not changed, changed
        assert "ERROR, original kept" in r.stdout, r.stdout
    return test


def dry_run(tmp):
    folder = books(tmp)
    before = hashes(folder)
    r = run(folder, "--dry-run")
    assert "not saved (dry run)" in r.stdout and hashes(folder) == before, r.stdout


def backups_match_and_second_run_is_quiet(tmp):
    folder = books(tmp)
    before = hashes(folder)
    name = "sub folder/Zoë's broken book.epub"
    (folder / name).chmod(0o640)
    run(folder)
    after = hashes(folder)
    kept = {k: v for d in folder.glob("_epublican/*/originals") for k, v in hashes_all(d).items()}
    changed = {k for k in before if before[k] != after[k]}
    assert changed and kept == {k: before[k] for k in changed}, (changed, kept.keys())
    assert after.keys() == before.keys()
    assert stat.S_IMODE((folder / name).stat().st_mode) == 0o640, "permissions changed"
    r = run(folder)
    assert hashes(folder) == after, "a second run changed books again:\n" + r.stdout


def hashes_all(folder):
    return {str(p.relative_to(folder)): hashlib.sha256(p.read_bytes()).hexdigest() for p in folder.rglob("*") if p.is_file()}


def read_only_folder(tmp):
    folder = books(tmp)
    before = hashes(folder)
    sub = folder / "sub folder"
    sub.chmod(0o555)
    try:
        r = run(folder)
    finally:
        sub.chmod(0o755)
    key = "sub folder/Zoë's broken book.epub"
    assert hashes(folder)[key] == before[key] and "cannot write in the book's folder" in next(folder.glob("_epublican/*/log.txt")).read_text(), r.stdout


def book_changed_meanwhile(tmp):
    folder = books(tmp)
    book = folder / "clean2.epub"
    lift = wrapper(tmp, f'case "$1" in --force) printf changed > "{book}";; esac; real "$@"')
    r = run(book, lift=lift)
    assert r.returncode == 1 and book.read_bytes() == b"changed", r


def interrupt(tmp):
    folder = books(tmp)
    before = hashes(folder)
    lift = wrapper(tmp, 'case "$1" in repair) sleep 60;; *) real "$@";; esac')
    p = subprocess.Popen([EPUBLICAN, str(folder), "--no-calibre", "--epublift", str(lift), "-j", "3"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    time.sleep(2)
    p.send_signal(signal.SIGINT)
    time.sleep(0.5)
    assert p.poll() is None, "the first Ctrl-C should let books finish"
    p.send_signal(signal.SIGINT)
    assert p.wait(5) == 130 and hashes(folder) == before
    left = subprocess.run(["pgrep", "-f", str(lift)], capture_output=True, text=True).stdout
    assert not left, "child programs were left running: " + left


def odd_entries(tmp):
    folder = books(tmp)
    (folder / "apple.epub").mkdir()
    (folder / "link.epub").symlink_to(folder / "clean2.epub")
    (folder / "._clean2.epub").write_bytes(b"finder data")
    r = run(folder)
    assert "10 books" in r.stdout and (folder / "link.epub").is_symlink(), r.stdout
    assert "Apple Books" in r.stderr and "left alone" in r.stderr, r.stderr


CASES = {name: fault(body) for name, body in FAULTS.items()}
CASES |= {f.__name__.replace("_", " "): f for f in
          (dry_run, backups_match_and_second_run_is_quiet, read_only_folder, book_changed_meanwhile, interrupt, odd_entries)}


def one(item):
    name, test = item
    with tempfile.TemporaryDirectory() as tmp:
        try:
            test(tmp)
            return name, None
        except Exception as e:
            return name, f"{type(e).__name__}: {e}"


with ThreadPoolExecutor(4) as pool:
    results = list(pool.map(one, CASES.items()))
for name, problem in results:
    print("FAIL" if problem else "ok  ", name, problem or "")
sys.exit(any(p for _, p in results))
