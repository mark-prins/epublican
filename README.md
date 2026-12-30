# epublican

Repairs and upgrades every EPUB in a folder, in place. It runs [epublift](https://github.com/ePubLift/epublift) (which contains epubsana) and the "Check book" fixes of calibre's e-book editor, and replaces a book only when the result checks out.

```sh
epublican ~/Books --dry-run   # show what would happen, replace nothing
epublican ~/Books
```

## Install

1. calibre: `brew install --cask calibre`
2. epublift: download the `aarch64-apple-darwin` file from its [latest release](https://github.com/ePubLift/epublift/releases/latest), unpack it, and put `epublift` in a folder on your PATH, such as `/opt/homebrew/bin`.
3. epublican: `cargo install --path .`

## What it prints

One line per book, in folder order:

```
Zoë & the Broken Book – Zoë Writer, Bob Second: 7 errors found, 6 corrections, 1 left, upgraded to EPUB 3
```

- **Found** adds up the errors from both checkers. Both can report the same fault.
- **Corrections** counts the fixes made. One fix can clear several errors, and warnings get fixed too, so found minus corrections is not what is left.
- **Left** needs a person: open the book in ebook-edit. The log says where.

The exit code is 0 if every book went well, 1 if any had an error, and 2 if the run could not start.

## Where things go

```
Books/_epublican/2026-12-31_102103/log.txt      every fault found, fixed and left
Books/_epublican/2026-12-31_102103/originals/   the replaced files, in the same folder layout
```

Delete `_epublican` when you are happy with the results. Use `--no-backup` to keep no originals.

## What happens to a book

1. Check it, and skip it if it is locked with DRM.
2. Repair it with epublift, then with calibre, then with epublift again, as each can uncover work for the other.
3. If it is EPUB 2, upgrade it to EPUB 3, then repair it for the stricter EPUB 3 rules.
4. Make sure it can be read whole and has lost no text or images.
5. Move the finished file into place in one step.

Any step that would leave more errors than before is undone, including the upgrade: that book stays a repaired EPUB 2. If a tool fails, crashes or takes longer than `--timeout`, the original stays exactly as it was and the line says ERROR. A book that is improved but still has errors is replaced. A book that needs nothing is not touched, so running again is safe.

## Faults calibre reports but cannot fix

epublican fixes these itself, during the calibre step.

| Fault | Fix |
| --- | --- |
| Empty comments in CSS, `<style>`, `style=""` and pages | Removed. One inside a value, as in `0/**/auto`, stays: it separates the two parts, and calibre does not report it |
| `<img>` without `alt` | `alt="Cover"` for the cover image, otherwise `alt=""`, which tells screen readers to pass over it |
| `<svg>` without a `<title>`, or with an empty one | `<title>Cover</title>` as the first child on the cover page or around the cover image, otherwise `<title>Image</title>` |

calibre's accessibility checks are switched on, so it also fills in missing languages and ARIA roles. It will still list "Missing accessibility metadata" for most books. Only a person can judge that, so it is logged as a warning and not counted as left.

## calibre fixes that are left out

These are reported but not made, because they change how a book reads or delete your data. `--all-calibre-fixes` makes them too.

| Rule | What the fix does |
| --- | --- |
| NonLinearItems | Puts pop-up pages, such as notes, into the normal page order |
| UnreferencedDoc | Adds pages missing from the reading order to the end of the book |
| Bookmarks | Deletes the bookmarks saved by calibre's viewer |

## Tests

```sh
cargo test
export EPUBLIFT=$(which epublift) CALIBRE_DEBUG=/Applications/calibre.app/Contents/MacOS/calibre-debug
python3 tests/test_safety.py target/debug/epublican
python3 tests/test_calibre.py target/debug/epublican
```

`test_safety.py` makes epublift hang, crash, damage books and lose text, and checks that the originals survive. `test_calibre.py` checks the fixes made through calibre.
