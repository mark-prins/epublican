//! What happens to one book, from first check to replacing the original.

use crate::content::{self, Book, Content};
use crate::tools::{Counts, Meta, Problem, Tools};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Fixed or upgraded, and the original replaced (or it would be, in a dry run).
    Fixed,
    /// Nothing to change.
    Unchanged,
    /// Locked with DRM.
    Skipped,
    /// Something went wrong. The original is untouched.
    Error,
}

pub struct Options {
    pub upgrade: bool,
    pub dry_run: bool,
    /// Where originals go before they are replaced. None: keep no backup.
    pub backup: Option<PathBuf>,
}

pub struct Outcome {
    pub meta: Meta,
    pub status: Status,
    pub found: usize,
    pub corrected: usize,
    pub left: usize,
    pub log: Vec<String>,
}

/// The book as improved so far, and what checking it says.
struct Candidate {
    path: PathBuf,
    counts: Counts,
    problems: Vec<Problem>,
}

struct Job<'a> {
    tools: &'a Tools,
    work: &'a Path,
    steps: u32,
    log: Vec<String>,
    corrected: usize,
}

impl Job<'_> {
    fn note(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
    }

    fn next_file(&mut self) -> PathBuf {
        self.steps += 1;
        self.work.join(format!("step{}.epub", self.steps))
    }

    fn check(&self, path: PathBuf) -> Result<Candidate, String> {
        let check = self.tools.check(&path, self.work)?;
        Ok(Candidate { path, counts: check.counts, problems: check.problems })
    }

    /// Keep `new` only if checking finds it no worse than `old`.
    fn accept(&mut self, what: &str, old: &Candidate, new: &Candidate) -> bool {
        let ok = new.counts <= old.counts;
        if !ok {
            self.note(format!(
                "  {what} undone: it would leave {} fatal and {} other errors, up from {} and {}",
                new.counts.fatals, new.counts.errors, old.counts.fatals, old.counts.errors
            ));
        }
        ok
    }

    fn repair(&mut self, book: Candidate) -> Result<Candidate, String> {
        let dest = self.next_file();
        let fixes = self.tools.repair(&book.path, &dest, self.work)?;
        if fixes.is_empty() {
            return Ok(book);
        }
        let repaired = self.check(dest)?;
        if !self.accept("epublift repair", &book, &repaired) {
            return Ok(book);
        }
        self.corrected += fixes.len();
        for fix in fixes {
            self.note(format!("  fixed (epublift) {fix}"));
        }
        Ok(repaired)
    }

    /// Returns the book, and the problems calibre found before and after its fixes.
    fn calibre(&mut self, book: Candidate) -> Result<(Candidate, Vec<Problem>, Vec<Problem>), String> {
        let dest = self.next_file();
        let Some(result) = self.tools.calibre(&book.path, &dest, self.work)? else {
            return Ok((book, vec![], vec![]));
        };
        if !result.changed {
            return Ok((book, result.found, result.left));
        }
        let fixed = self.check(dest)?;
        if !self.accept("calibre's fixes", &book, &fixed) {
            return Ok((book, result.found.clone(), result.found));
        }
        self.corrected += result.fixed.len();
        for fix in &result.fixed {
            self.note(format!("  fixed (calibre) {}", fix.text));
        }
        Ok((fixed, result.found, result.left))
    }

    /// Upgrade to EPUB 3, keeping the EPUB 2 version if the result would have more errors.
    fn upgrade(&mut self, book: Candidate) -> Result<(Candidate, bool), String> {
        let dest = self.next_file();
        let warnings = self.tools.upgrade(&book.path, &dest, self.work)?;
        let corrected = self.corrected;
        let log_length = self.log.len();
        for warning in warnings {
            self.note(format!("  upgrade: {warning}"));
        }
        // EPUB 3 is stricter in places, so repair for it before judging the result.
        let upgraded = self.check(dest)?;
        let upgraded = self.repair(upgraded)?;
        if !self.accept("upgrade to EPUB 3", &book, &upgraded) {
            let verdict = self.log.pop();
            self.log.truncate(log_length);
            self.log.extend(verdict);
            self.corrected = corrected;
            return Ok((book, false));
        }
        self.note("  upgraded to EPUB 3");
        Ok((upgraded, true))
    }
}

/// Fix one book. `relative` is its path inside the folder, for the backup.
pub fn process(tools: &Tools, original: &Path, relative: &Path, options: &Options) -> Outcome {
    let mut outcome =
        Outcome { meta: Meta::default(), status: Status::Error, found: 0, corrected: 0, left: 0, log: vec![] };
    if let Err(e) = try_process(tools, original, relative, options, &mut outcome) {
        outcome.status = Status::Error;
        outcome.corrected = 0;
        outcome.log.push(format!("  ERROR: {e}"));
        outcome.log.push("  The original file was left as it was.".into());
    }
    outcome
}

fn try_process(
    tools: &Tools,
    original: &Path,
    relative: &Path,
    options: &Options,
    outcome: &mut Outcome,
) -> Result<(), String> {
    let temp = tempfile::Builder::new()
        .prefix("epublican-")
        .tempdir()
        .map_err(|e| format!("cannot make a temporary folder: {e}"))?;
    let work = temp.path();
    // The tools only ever see a copy with a plain name.
    let start = work.join("original.epub");
    let before = stamp(original)?;
    fs::copy(original, &start).map_err(|e| format!("cannot read the book: {e}"))?;

    outcome.meta = tools.meta(&start, work);
    let content = match content::read(&start)? {
        Book::Readable(content) => content,
        Book::Locked => {
            outcome.status = Status::Skipped;
            outcome.log.push("  skipped: the book is locked with DRM".into());
            return Ok(());
        }
    };

    let mut job = Job { tools, work, steps: 0, log: vec![], corrected: 0 };
    let result = improve(&mut job, start.clone(), content, options, outcome);
    outcome.log.append(&mut job.log);
    outcome.corrected = job.corrected;
    let book = result?;

    if book.path == start {
        outcome.status = Status::Unchanged;
        outcome.log.push("  nothing to change".into());
        return Ok(());
    }
    if options.dry_run {
        outcome.log.push("  dry run: the original was not replaced".into());
    } else {
        replace(original, &book.path, before, options.backup.as_ref().map(|b| b.join(relative)).as_deref())?;
        outcome.log.push("  replaced the original".into());
    }
    outcome.status = Status::Fixed;
    Ok(())
}

fn improve(
    job: &mut Job,
    start: PathBuf,
    content: Content,
    options: &Options,
    outcome: &mut Outcome,
) -> Result<Candidate, String> {
    let tools = job.tools;
    let first = job.check(start.clone())?;
    let errors = |list: &[Problem]| list.iter().filter(|p| p.is_error()).count();
    outcome.found = errors(&first.problems);
    for p in &first.problems {
        job.note(format!("  found (epublift) {}: {}", p.level, p.text));
    }

    // epublift first: its repairs change the least. calibre then gets the rest, such as pages
    // too broken to parse, which may let epublift repair more.
    let book = job.repair(first)?;
    let logged = job.log.len();
    let (book, found, mut left) = job.calibre(book)?;
    outcome.found += errors(&found);
    // Report what calibre found ahead of what it fixed.
    let lines = found.iter().map(|p| format!("  found (calibre) {}: {}", p.level, p.text)).collect::<Vec<_>>();
    job.log.splice(logged..logged, lines);
    let mut book = job.repair(book)?;

    if options.upgrade {
        let version = tools.meta(&book.path, job.work).major_version;
        if version.is_some_and(|v| v < 3) {
            let (upgraded, done) = job.upgrade(book)?;
            book = upgraded;
            if done {
                (book, _, left) = job.calibre(book)?;
            }
        } else if version.is_none() {
            job.note("  not upgraded: the EPUB version could not be read");
        }
    }

    if book.path != start {
        match content::read(&book.path).map_err(|e| format!("the fixed book is damaged: {e}"))? {
            Book::Readable(after) => {
                if let Some(loss) = after.loss_from(&content) {
                    return Err(format!("the fixed book lost content: {loss}"));
                }
            }
            Book::Locked => return Err("the fixed book reads as locked".into()),
        }
        let meta = tools.meta(&book.path, job.work);
        if meta.title.is_some() || outcome.meta.title.is_none() {
            outcome.meta = meta;
        }
    }
    outcome.left = errors(&book.problems) + errors(&left);
    for (tool, list) in [("epublift", &book.problems), ("calibre", &left)] {
        for p in list.iter() {
            job.note(format!("  left ({tool}) {}: {}", p.level, p.text));
        }
    }
    Ok(book)
}

/// Enough to notice that a file was changed by something else.
fn stamp(path: &Path) -> Result<(u64, std::time::SystemTime), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot read the book: {e}"))?;
    Ok((meta.len(), meta.modified().map_err(|e| e.to_string())?))
}

/// Put `fixed` in the place of `original` in one step, so that at every moment the original
/// name holds either the whole old book or the whole new one.
fn replace(
    original: &Path,
    fixed: &Path,
    before: (u64, std::time::SystemTime),
    backup: Option<&Path>,
) -> Result<(), String> {
    let folder = original.parent().ok_or("the book has no folder")?;
    let staged = tempfile::Builder::new()
        .prefix(".epublican-")
        .suffix(".tmp")
        .tempfile_in(folder)
        .map_err(|e| format!("cannot write in the book's folder: {e}"))?
        .into_temp_path();
    let stage = || -> io::Result<()> {
        // Copying the original first carries over its permissions, Finder tags and comments.
        fs::copy(original, &staged)?;
        let mut out = OpenOptions::new().write(true).truncate(true).open(&staged)?;
        io::copy(&mut File::open(fixed)?, &mut out)?;
        out.flush()?;
        out.sync_all()
    };
    stage().map_err(|e| format!("cannot write the fixed book: {e}"))?;
    if fs::metadata(&staged).map(|m| m.len()).ok() != fs::metadata(fixed).map(|m| m.len()).ok() {
        return Err("the fixed book was not written whole".into());
    }
    if stamp(original)? != before {
        return Err("the book was changed by another program while it was being fixed".into());
    }
    if let Some(backup) = backup {
        keep(original, backup).map_err(|e| format!("cannot back up the original: {e}"))?;
    }
    staged.persist(original).map_err(|e| format!("cannot replace the original: {}", e.error))
}

fn keep(original: &Path, backup: &Path) -> io::Result<()> {
    fs::create_dir_all(backup.parent().unwrap_or(backup))?;
    // A second name for the same file costs nothing. Some drives cannot do that: copy there.
    if fs::hard_link(original, backup).is_err() {
        let copied = fs::copy(original, backup)?;
        if copied != fs::metadata(original)?.len() {
            return Err(io::Error::other("the copy is not complete"));
        }
        File::open(backup)?.sync_all()?;
    }
    Ok(())
}
