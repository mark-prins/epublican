//! Running epublift and calibre as child processes, with a time limit.

use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Process groups now running, so that a second Ctrl-C can stop them.
static RUNNING: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

pub fn kill_all() {
    if let Some(groups) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        for &group in groups {
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
}

pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run a command to its end, or kill it and its children when `limit` has passed.
fn run(mut cmd: Command, work: &Path, limit: Duration) -> Result<Output, String> {
    let program = Path::new(cmd.get_program())
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    // Files, not pipes: a child that prints a lot cannot block on a full pipe.
    let (out, err) = (work.join("stdout.txt"), work.join("stderr.txt"));
    let create = |p: &Path| File::create(p).map_err(|e| format!("cannot write {}: {e}", p.display()));
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(create(&out)?)
        .stderr(create(&err)?)
        // Its own group, so Ctrl-C reaches only epublican, which lets the current books finish.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot start {program}: {e}"))?;
    let group = child.id() as i32;
    let track = |add: bool| {
        let mut guard = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        if add { set.insert(group) } else { set.remove(&group) };
    };
    track(true);

    let started = Instant::now();
    let mut pause = Duration::from_millis(2);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() > limit => {
                unsafe { libc::killpg(group, libc::SIGKILL) };
                let _ = child.wait();
                break Err(format!("{program} did not finish in {} s and was stopped", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(pause),
            Err(e) => break Err(format!("lost track of {program}: {e}")),
        }
        pause = (pause * 2).min(Duration::from_millis(50));
    };
    track(false);

    let read = |p: &Path| String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).into_owned();
    Ok(Output { code: result?.code(), stdout: read(&out), stderr: read(&err) })
}

fn failure(what: &str, out: &Output) -> String {
    let code = out.code.map_or("a crash".to_string(), |c| format!("exit code {c}"));
    let detail = out.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no message");
    format!("{what} failed with {code}: {}", detail.trim())
}

/// One problem found in a book, by either checker.
#[derive(Clone, Debug)]
pub struct Problem {
    pub level: String,
    pub text: String,
}

impl Problem {
    pub fn is_error(&self) -> bool {
        matches!(self.level.as_str(), "error" | "fatal")
    }
}

/// What a validation counted. Ordered: fewer fatals first, then fewer errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Counts {
    pub fatals: u64,
    pub errors: u64,
}

pub struct Check {
    pub counts: Counts,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Default, Clone)]
pub struct Meta {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub major_version: Option<u32>,
}

pub struct CalibreResult {
    pub found: Vec<Problem>,
    pub fixed: Vec<Problem>,
    pub left: Vec<Problem>,
    pub changed: bool,
}

pub struct Tools {
    pub epublift: PathBuf,
    pub calibre_debug: Option<PathBuf>,
    pub calibre_script: PathBuf,
    /// Calibre rules that are reported but never fixed automatically.
    pub calibre_skip: String,
    pub limit: Duration,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn first_input<'a>(json: &'a Value, what: &str) -> Result<&'a Value, String> {
    let input = &json["inputs"][0];
    match input["error"].as_str() {
        Some(e) => Err(format!("{what}: {e}")),
        None if input.is_object() => Ok(input),
        None => Err(format!("{what} gave a report without a book in it")),
    }
}

impl Tools {
    fn epublift(&self, args: &[&str], paths: &[(&str, &Path)], work: &Path) -> Result<Output, String> {
        let mut cmd = Command::new(&self.epublift);
        cmd.args(args);
        for (flag, path) in paths {
            cmd.arg(flag).arg(path);
        }
        run(cmd, work, self.limit)
    }

    pub fn check(&self, book: &Path, work: &Path) -> Result<Check, String> {
        let out = self.epublift(&["check", "--format", "json"], &[("-i", book)], work)?;
        let json: Value = serde_json::from_str(&out.stdout).map_err(|_| failure("epublift check", &out))?;
        let input = first_input(&json, "epublift check")?;
        let count = |key: &str| {
            input["summary"][key].as_u64().ok_or_else(|| format!("epublift check gave no \"{key}\" count"))
        };
        let counts = Counts { fatals: count("fatal")?, errors: count("error")? };
        let problems = input["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| matches!(text(i, "severity"), "fatal" | "error" | "warning"))
            .map(|i| {
                let line = i["position"]["line"].as_u64().map_or(String::new(), |l| format!(":{l}"));
                Problem {
                    level: text(i, "severity").to_string(),
                    text: format!("{} {}{line}: {}", text(i, "code"), text(i, "location"), text(i, "message")),
                }
            })
            .collect();
        Ok(Check { counts, problems })
    }

    /// Repair `book` into `dest`. Returns the fixes made; `dest` exists only if there were any.
    pub fn repair(&self, book: &Path, dest: &Path, work: &Path) -> Result<Vec<String>, String> {
        let out = self.epublift(&["repair", "--yes", "--format", "json"], &[("-i", book), ("-o", dest)], work)?;
        if !matches!(out.code, Some(0 | 1)) {
            return Err(failure("epublift repair", &out));
        }
        let json: Value = serde_json::from_str(&out.stdout).map_err(|_| failure("epublift repair", &out))?;
        let fixes: Vec<String> = first_input(&json, "epublift repair")?["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| text(i, "outcome") == "applied")
            .map(|i| format!("{}: {}", text(i, "code"), text(i, "message")))
            .collect();
        if !fixes.is_empty() && !dest.is_file() {
            return Err("epublift repair reported fixes but wrote no book".into());
        }
        Ok(fixes)
    }

    /// Upgrade `book` to EPUB 3 in `dest`. Returns what epublift said it left undone.
    pub fn upgrade(&self, book: &Path, dest: &Path, work: &Path) -> Result<Vec<String>, String> {
        let report = work.join("upgrade-report.txt");
        let out = self.epublift(&["--force"], &[("-i", book), ("-o", dest), ("--report", &report)], work)?;
        if !matches!(out.code, Some(0 | 1)) || !dest.is_file() {
            return Err(failure("epublift upgrade", &out));
        }
        let mark = "[!] Warning: ";
        Ok(out.stderr.lines().filter_map(|l| l.split_once(mark)).map(|(_, w)| w.trim().to_string()).collect())
    }

    /// Title, authors and version, as far as they can be read.
    pub fn meta(&self, book: &Path, work: &Path) -> Meta {
        let parse = || -> Option<Meta> {
            let out = self.epublift(&["meta", "show", "--format", "metadata"], &[("-i", book)], work).ok()?;
            let json: Value = serde_json::from_str(&out.stdout).ok()?;
            let clean = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            let creators = json["creators"].as_array().cloned().unwrap_or_default();
            // Only authors, unless the book marks nobody as one.
            let named = |wanted: &dyn Fn(&str) -> bool| -> Vec<String> {
                creators
                    .iter()
                    .filter(|c| wanted(text(c, "role")))
                    .map(|c| clean(text(c, "name")))
                    .filter(|n| !n.is_empty())
                    .collect()
            };
            let mut authors = named(&|role| role.is_empty() || role == "aut");
            if authors.is_empty() {
                authors = named(&|_| true);
            }
            Some(Meta {
                title: Some(clean(text(&json["titles"][0], "value"))).filter(|t| !t.is_empty()),
                authors,
                major_version: text(&json, "epub_version").split('.').next().and_then(|v| v.trim().parse().ok()),
            })
        };
        parse().unwrap_or_default()
    }

    /// calibre's "Check book" and "Fix all". `dest` exists only if something changed.
    pub fn calibre(&self, book: &Path, dest: &Path, work: &Path) -> Result<Option<CalibreResult>, String> {
        let Some(calibre) = &self.calibre_debug else { return Ok(None) };
        let result = work.join("calibre.json");
        let _ = fs::remove_file(&result);
        let mut cmd = Command::new(calibre);
        cmd.arg("-e").arg(&self.calibre_script).arg("--");
        cmd.arg(book).arg(dest).arg(&result).arg(&self.calibre_skip);
        // Private settings: the user's calibre, its plugins and other jobs are not involved.
        cmd.env("CALIBRE_CONFIG_DIRECTORY", work.join("calibre-config"));
        cmd.env("CALIBRE_TEMP_DIR", work).env("CALIBRE_OVERRIDE_LANG", "en");
        let out = run(cmd, work, self.limit)?;
        let json: Value = fs::read(&result)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| failure("calibre", &out))?;
        if let Some(e) = json["error"].as_str() {
            return Err(format!("calibre failed: {e}"));
        }
        let list = |key: &str| -> Vec<Problem> {
            json[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| {
                    let line = p["line"].as_u64().map_or(String::new(), |l| format!(":{l}"));
                    Problem {
                        level: text(p, "level").to_string(),
                        text: format!("{} {}{line}: {}", text(p, "rule"), text(p, "file"), text(p, "message")),
                    }
                })
                .collect()
        };
        let changed = json["changed"].as_bool().unwrap_or(false);
        if changed && !dest.is_file() {
            return Err("calibre reported fixes but wrote no book".into());
        }
        Ok(Some(CalibreResult { found: list("found"), fixed: list("fixed"), left: list("left"), changed }))
    }
}
