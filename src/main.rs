//! Fix and upgrade every EPUB in a folder, in place.

mod book;
mod content;
mod tools;

use book::{Options, Outcome, Status};
use clap::Parser;
use std::fs::{self, File};
use std::io::{IsTerminal, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tools::Tools;
use walkdir::WalkDir;

/// Logs and backups go in this folder, inside the one being fixed.
const OWN_FOLDER: &str = "_epublican";

/// calibre fixes that change how a book reads, or delete a reader's own data:
/// make non-linear pages linear, append unlisted pages to the end, remove saved bookmarks.
const CAREFUL_RULES: &str = "NonLinearItems,UnreferencedDoc,Bookmarks";

/// Fix and upgrade every EPUB in a folder, in place.
///
/// Each book is repaired and upgraded with epublift, then given the fixes of calibre's e-book
/// editor. The result replaces the original only if it checks out as no worse and has lost no
/// text or images. If anything goes wrong, the original stays as it was.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Folder to search for .epub files, or a single book
    folder: PathBuf,
    /// Show and log what would be done, but replace nothing
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Do not search folders inside the folder
    #[arg(long)]
    no_recurse: bool,
    /// Do not keep the original files
    #[arg(long)]
    no_backup: bool,
    /// Keep EPUB 2 books as EPUB 2
    #[arg(long)]
    no_upgrade: bool,
    /// Do not use calibre
    #[arg(long)]
    no_calibre: bool,
    /// Also make calibre's fixes that change the reading order or remove saved bookmarks
    #[arg(long, conflicts_with = "no_calibre")]
    all_calibre_fixes: bool,
    /// How many books to work on at once [default: half the processor cores]
    #[arg(short, long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=64))]
    jobs: Option<u16>,
    /// Seconds one step on one book may take
    #[arg(long, value_name = "SECONDS", default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// The epublift program, if it is not on the PATH
    #[arg(long, value_name = "FILE", env = "EPUBLIFT")]
    epublift: Option<PathBuf>,
    /// calibre's calibre-debug program, if it is not on the PATH or in Applications
    #[arg(long, value_name = "FILE", env = "CALIBRE_DEBUG")]
    calibre_debug: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("epublican: {e}");
            ExitCode::from(2)
        }
    }
}

fn find_program(given: Option<PathBuf>, name: &str, places: &[&str]) -> Option<PathBuf> {
    if given.is_some() {
        return given.filter(|p| p.is_file()).and_then(|p| p.canonicalize().ok());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .chain(places.iter().map(PathBuf::from))
        .find(|p| p.is_file())
}

/// All books, in name order, and folders that only look like books.
fn find_books(root: &Path, recurse: bool) -> (Vec<PathBuf>, Vec<String>) {
    let (mut books, mut remarks) = (vec![], vec![]);
    let is_epub = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("epub"));
    let mut walk = WalkDir::new(root).max_depth(if recurse { usize::MAX } else { 1 }).sort_by_file_name().into_iter();
    while let Some(entry) = walk.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                remarks.push(format!("cannot look in a folder: {e}"));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy();
        let kind = entry.file_type();
        if entry.depth() > 0 && (name.starts_with('.') || name == OWN_FOLDER) {
            if kind.is_dir() {
                walk.skip_current_dir();
            }
        } else if !is_epub(entry.path()) {
            continue;
        } else if kind.is_file() {
            books.push(entry.into_path());
        } else if kind.is_dir() {
            remarks.push(format!("not a file but a folder, as Apple Books makes them: {}", entry.path().display()));
            walk.skip_current_dir();
        } else {
            remarks.push(format!("a link to a file elsewhere, left alone: {}", entry.path().display()));
        }
    }
    (books, remarks)
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn summary_line(relative: &Path, outcome: &Outcome, dry_run: bool) -> String {
    let title = outcome.meta.title.clone();
    let title = title.unwrap_or_else(|| relative.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    let authors =
        if outcome.meta.authors.is_empty() { "unknown author".into() } else { outcome.meta.authors.join(", ") };
    let result = match outcome.status {
        Status::Error => "ERROR, original kept (see log)".to_string(),
        Status::Skipped => "skipped, locked with DRM".to_string(),
        status => {
            let mut parts =
                vec![plural(outcome.found, "error") + " found", plural(outcome.corrected, "correction")];
            if outcome.left > 0 {
                parts.push(format!("{} left", outcome.left));
            }
            if outcome.log.iter().any(|l| l == "  upgraded to EPUB 3") {
                parts.push("upgraded to EPUB 3".into());
            }
            if status == Status::Unchanged {
                parts.push("unchanged".into());
            } else if dry_run {
                parts.push("not saved (dry run)".into());
            }
            parts.join(", ")
        }
    };
    format!("{title} – {authors}: {result}")
}

fn run(args: Args) -> Result<bool, String> {
    let target = args.folder.canonicalize().map_err(|e| format!("{}: {e}", args.folder.display()))?;
    let root = if target.is_dir() { target.clone() } else { target.parent().unwrap_or(&target).to_path_buf() };
    let epublift = find_program(args.epublift, "epublift", &["/opt/homebrew/bin/epublift", "/usr/local/bin/epublift"])
        .ok_or("epublift was not found. Get it from https://github.com/ePubLift/epublift/releases, or use --epublift FILE")?;
    let calibre_debug = if args.no_calibre {
        None
    } else {
        let places = ["/Applications/calibre.app/Contents/MacOS/calibre-debug", "/opt/calibre/calibre-debug"];
        Some(find_program(args.calibre_debug, "calibre-debug", &places).ok_or(
            "calibre was not found. Get it from https://calibre-ebook.com, use --calibre-debug FILE, or go without it with --no-calibre",
        )?)
    };
    let (books, remarks) = find_books(&target, !args.no_recurse);
    for remark in &remarks {
        eprintln!("epublican: {remark}");
    }
    if books.is_empty() {
        return Err(format!("no .epub files in {}", target.display()));
    }

    let script_folder = tempfile::tempdir().map_err(|e| format!("cannot make a temporary folder: {e}"))?;
    let calibre_script = script_folder.path().join("calibre_fix.py");
    fs::write(&calibre_script, include_str!("calibre_fix.py")).map_err(|e| e.to_string())?;
    let tools = Tools {
        epublift,
        calibre_debug,
        calibre_script,
        calibre_skip: if args.all_calibre_fixes { "none".into() } else { CAREFUL_RULES.into() },
        limit: Duration::from_secs(args.timeout),
    };

    let own = root.join(OWN_FOLDER);
    fs::create_dir_all(&own).map_err(|e| format!("cannot write in {}: {e}", root.display()))?;
    let started = chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string();
    // create_dir fails if the folder exists, so two runs can never share one.
    let run_folder = (0..100)
        .map(|n| own.join(if n == 0 { started.clone() } else { format!("{started}-{n}") }))
        .find(|p| fs::create_dir(p).is_ok())
        .ok_or_else(|| format!("cannot make a log folder in {}", own.display()))?;
    let log_path = run_folder.join("log.txt");
    let mut log = File::create(&log_path).map_err(|e| format!("cannot write the log: {e}"))?;
    let mode = if args.dry_run { ", dry run" } else { "" };
    writeln!(log, "epublican {} on {}, {started}{mode}\n", env!("CARGO_PKG_VERSION"), target.display())
        .map_err(|e| format!("cannot write the log: {e}"))?;
    for remark in &remarks {
        let _ = writeln!(log, "Not handled: {remark}\n");
    }

    let options = Options {
        upgrade: !args.no_upgrade,
        dry_run: args.dry_run,
        backup: (!args.no_backup).then(|| run_folder.join("originals")),
    };
    static STOP: AtomicBool = AtomicBool::new(false);
    ctrlc::set_handler(|| {
        if STOP.swap(true, Ordering::SeqCst) {
            tools::kill_all();
            std::process::exit(130);
        }
        eprintln!("\nFinishing the books in progress. Press Ctrl-C again to stop at once.");
    })
    .map_err(|e| e.to_string())?;

    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let jobs = args.jobs.map_or((cores / 2).max(1), usize::from).min(books.len());
    let show_progress = std::io::stderr().is_terminal();
    let (next, finished) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let results: Mutex<Vec<(usize, Status, String)>> = Mutex::new(vec![]);
    let log = Mutex::new(log);
    let log_failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                while !STOP.load(Ordering::SeqCst) && !log_failed.load(Ordering::SeqCst) {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(path) = books.get(i) else { break };
                    let relative = path.strip_prefix(&root).unwrap_or(path);
                    let outcome = catch_unwind(AssertUnwindSafe(|| book::process(&tools, path, relative, &options)))
                        .unwrap_or_else(|_| Outcome {
                            meta: Default::default(),
                            status: Status::Error,
                            found: 0,
                            corrected: 0,
                            left: 0,
                            log: vec!["  ERROR: epublican itself failed on this book; the original was left as it was".into()],
                        });
                    let line = summary_line(relative, &outcome, options.dry_run);
                    let entry = format!("{line}\n  file: {}\n{}\n\n", relative.display(), outcome.log.join("\n"));
                    // Written book by book, so an interrupted run still has its log.
                    if log.lock().unwrap().write_all(entry.as_bytes()).is_err() {
                        log_failed.store(true, Ordering::SeqCst);
                    }
                    let done = finished.fetch_add(1, Ordering::SeqCst) + 1;
                    if show_progress {
                        eprint!("\r{done} of {} books done", books.len());
                    }
                    results.lock().unwrap().push((i, outcome.status, line));
                }
            });
        }
    });
    if show_progress {
        eprintln!();
    }

    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(i, ..)| *i);
    let mut out = std::io::stdout().lock();
    for (_, _, line) in &results {
        let _ = writeln!(out, "{line}");
    }
    let count = |wanted: Status| results.iter().filter(|(_, s, _)| *s == wanted).count();
    let errors = count(Status::Error);
    let mut total = format!(
        "{}: {} {}, {} unchanged, {} skipped, {} with an error",
        plural(results.len(), "book"),
        count(Status::Fixed),
        if options.dry_run { "to fix" } else { "fixed" },
        count(Status::Unchanged),
        count(Status::Skipped),
        errors
    );
    let not_reached = books.len() - results.len();
    if not_reached > 0 {
        total += &format!(", {not_reached} not reached");
    }
    let _ = writeln!(log.into_inner().unwrap(), "{total}");
    let _ = writeln!(out, "\n{total}\nLog: {}", log_path.display());
    if let Some(backup) = options.backup.filter(|b| b.is_dir()) {
        let _ = writeln!(out, "Originals: {}", backup.display());
    }
    if log_failed.load(Ordering::SeqCst) {
        return Err("stopped because the log could not be written (is the disk full?)".into());
    }
    Ok(errors == 0 && not_reached == 0)
}
