# Runs inside calibre:  calibre-debug -e calibre_fix.py -- IN.epub OUT.epub RESULT.json SKIP,RULES
#
# Does what "Check book" and "Fix all" do in ebook-edit, without a window, and fixes three things
# calibre reports but cannot fix: empty comments, images without alt text, SVGs without a title.
# OUT.epub is written only when something was changed. RESULT.json always says what was found,
# fixed and left.
import json
import re
import sys
import traceback

MAX_ROUNDS = 5

# Strings, URLs and escapes are matched first, so that a comment inside one is not taken for one.
CSS_PARTS = re.compile(
    r"""(?P<empty>(?:/\*\s*\*/)+)"""
    r"""|/\*.*?(?:\*/|\Z)|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|url\([^)]*\)|\\.""",
    re.DOTALL | re.IGNORECASE,
)


def rule_name(err):
    # CSS problems share one class, and are told apart by the name of the rule.
    return getattr(err, 'css_rule_id', None) or type(err).__name__


def describe(err):
    from calibre.ebooks.oeb.polish.check.base import CRITICAL, ERROR, INFO, WARN

    level = {INFO: 'info', WARN: 'warning', ERROR: 'error', CRITICAL: 'fatal'}.get(err.level, 'info')
    if type(err).__name__ == 'MissingAltText':
        level = 'error'  # a warning to calibre, but this tool fixes it, so it counts
    return {'rule': rule_name(err), 'level': level, 'file': err.name or '', 'line': err.line, 'message': str(err.msg)}


def fixable(err, skip):
    if type(err).__name__ in skip:
        return False
    return bool(err.INDIVIDUAL_FIX or err.is_parsing_error or getattr(err, 'FIXABLE_CSS_ERROR', False))


def key(d):
    # Line numbers move when a file is rewritten, so they are not part of a problem's identity.
    return d['rule'], d['file'], d['message']


def difference(before, after):
    left = {}
    for d in after:
        left[key(d)] = left.get(key(d), 0) + 1
    gone = []
    for d in before:
        if left.get(key(d), 0):
            left[key(d)] -= 1
        else:
            gone.append(d)
    return gone


def without_empty_comments(css):
    """The CSS without its empty comments, and how many were removed. One inside a value or
    selector, as in 0/**/auto, separates its neighbours and stays; calibre does not mind those."""
    count = 0

    def replace(m):
        nonlocal count
        if not m.group('empty'):
            return m.group()
        before, after = css[: m.start()][-1:], css[m.end() :][:1]
        if any(not c or c.isspace() or c in '{};' for c in (before, after)):
            count += m.group().count('/*')
            return ''
        return m.group()

    return CSS_PARTS.sub(replace, css), count


def fix_css_comments(container, note):
    from calibre.ebooks.oeb.base import OEB_STYLES

    for name, mt in tuple(container.mime_map.items()):
        if mt in OEB_STYLES:
            css, count = without_empty_comments(container.raw_data(name, decode=True))
            if count:
                with container.open(name, 'wb') as f:
                    f.write(css.encode('utf-8'))
                note('EmptyComment', name, f'Removed empty CSS comments: {count}')


def fix_page_comments(root):
    count = 0
    for style in root.xpath('//*[local-name()="style"]'):
        if style.text:
            style.text, n = without_empty_comments(style.text)
            count += n
    for elem in root.xpath('//*[@style]'):
        css, n = without_empty_comments(elem.get('style'))
        if n:
            elem.set('style', css)
            count += n
    for comment in root.xpath('//*/comment()'):
        if not (comment.text or '').strip():
            # Removing a node also removes the text after it, so hand that to its neighbour.
            parent, previous, tail = comment.getparent(), comment.getprevious(), comment.tail or ''
            if previous is not None:
                previous.tail = (previous.tail or '') + tail
            else:
                parent.text = (parent.text or '') + tail
            comment.tail = None
            parent.remove(comment)
            count += 1
    return count


def fix_images(container, name, root, covers):
    """Give every image calibre reports a description. Returns how many got each text."""
    from calibre.ebooks.oeb.polish.accessibility import IMG, ElementsById, linked_image_name, set_svg_alt_text
    from calibre.ebooks.oeb.polish.check.accessibility import images_without_alt

    cover_image, cover_page = covers
    counts = {}
    for elem in list(images_without_alt(root)):
        if elem.tag == IMG:
            src = (elem.get('src') or '').strip()
            is_cover = bool(src and cover_image and container.href_to_name(src, name) == cover_image)
            alt = 'Cover' if is_cover else ''
            elem.set('alt', alt)
            what = f'alt="{alt}" added to images'
        else:
            is_cover = name == cover_page or (cover_image and linked_image_name(container, name, elem) == cover_image)
            title = 'Cover' if is_cover else 'Image'
            set_svg_alt_text(elem, title, ElementsById(root))
            what = f'<title>{title}</title> added to SVG images'
        counts[what] = counts.get(what, 0) + 1
    return counts


def find_covers(container):
    from calibre.ebooks.oeb.polish.cover import get_cover_page_name, get_raster_cover_name

    page = get_cover_page_name(container)
    if page is None:
        # Books that do not name their cover page still open with it.
        page = next((name for name, _ in container.spine_names), None)
    return get_raster_cover_name(container), page


def own_fixes(container, broken):
    """Fix what calibre only reports. `broken` pages do not parse, and are left alone."""
    from calibre.ebooks.oeb.base import OEB_DOCS

    notes = []

    def note(rule, name, message):
        notes.append({'rule': rule, 'level': 'error', 'file': name, 'line': None, 'message': message})

    fix_css_comments(container, note)
    covers = find_covers(container)
    for name, mt in tuple(container.mime_map.items()):
        if mt not in OEB_DOCS or name in broken:
            continue
        root = container.parsed(name)
        comments = fix_page_comments(root)
        if comments:
            note('EmptyComment', name, f'Removed empty comments: {comments}')
        images = fix_images(container, name, root, covers)
        for what, count in images.items():
            note('MissingAltText', name, f'{what}: {count}')
        if comments or images:
            container.dirty(name)
    return notes


def save_pages(container):
    # Fixes edit the parsed files in memory: write them out so the next check sees them.
    for name in tuple(container.dirtied):
        container.commit_item(name)


def main(src, dest, skip):
    from calibre.ebooks.oeb.polish.check.main import fix_errors, run_checks
    from calibre.ebooks.oeb.polish.container import get_container
    from calibre.utils.logging import DevNull

    container = get_container(src, log=DevNull(), tweak_mode=True)
    errors = run_checks(container, accessibility=True)
    found = [describe(e) for e in errors]
    fixed = []
    changed = False
    for _ in range(MAX_ROUNDS):
        todo = [e for e in errors if fixable(e, skip)]
        if not todo or not fix_errors(container, todo):
            break
        save_pages(container)
        before = [describe(e) for e in errors]
        errors = run_checks(container, accessibility=True)
        after = [describe(e) for e in errors]
        gone = difference(before, after)
        fixed.extend(gone)
        # A page that does not parse hides the other problems in the book until it is fixed.
        found.extend(difference(after, before))
        changed = True
        if not gone:
            break
    notes = own_fixes(container, {e.name for e in errors if e.is_parsing_error})
    if notes:
        save_pages(container)
        fixed.extend(notes)
        errors = run_checks(container, accessibility=True)
        changed = True
    if changed:
        container.commit(dest)
    return {'found': found, 'fixed': fixed, 'left': [describe(e) for e in errors], 'changed': changed}


if __name__ == '__main__':
    src, dest, result_path, skip = sys.argv[-4:]
    try:
        result = main(src, dest, set(skip.split(',')))
    except BaseException as e:
        result = {'error': f'{type(e).__name__}: {e}', 'traceback': traceback.format_exc()}
    with open(result_path, 'w', encoding='utf-8') as f:
        json.dump(result, f)
    sys.exit(1 if 'error' in result else 0)
