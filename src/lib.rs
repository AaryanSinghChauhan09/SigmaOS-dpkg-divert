//! dpkg-divert-compatible file diversion manager.
//!
//! Manages the diversions database (`<admindir>/diversions`, default
//! `/var/lib/dpkg/diversions`) in dpkg's 3-line-per-entry format:
//! `<divert-to>\n<original>\n<package-or-:>\n`.
//!
//! Commands: add (default), --remove, --list [glob], --listpackage,
//! --truename. Options: --package, --local, --divert, --rename,
//! --no-rename, --admindir, --instdir, --root, --test, --quiet.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

/// One diversions database entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Diversion {
    /// Where the file is actually diverted to.
    pub divert_to: String,
    /// The original path being diverted.
    pub original: String,
    /// Package owning the diversion; `None` = local diversion (`:` in db).
    pub package: Option<String>,
}

impl Diversion {
    /// Human-readable description matching real dpkg-divert output.
    pub fn describe(&self) -> String {
        match &self.package {
            Some(p) => format!(
                "diversion of {} to {} by {}",
                self.original, self.divert_to, p
            ),
            None => format!("local diversion of {} to {}", self.original, self.divert_to),
        }
    }
}

/// Parse the diversions database. Entries are exactly 3 lines:
/// original, divert-to, package (`:` marks a local diversion).
pub fn parse_db(text: &str) -> Result<Vec<Diversion>, String> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    loop {
        let Some(original) = lines.next() else { break };
        if original.is_empty() {
            continue;
        }
        let divert_to = lines
            .next()
            .ok_or_else(|| "truncated diversions file".to_string())?;
        let pkg = lines
            .next()
            .ok_or_else(|| "truncated diversions file".to_string())?;
        let package = if pkg == ":" || pkg.is_empty() {
            None
        } else {
            Some(pkg.to_string())
        };
        out.push(Diversion {
            divert_to: divert_to.to_string(),
            original: original.to_string(),
            package,
        });
    }
    Ok(out)
}

/// Serialize the database (always trailing newline per entry).
pub fn serialize_db(entries: &[Diversion]) -> String {
    let mut s = String::new();
    for e in entries {
        s.push_str(&e.original);
        s.push('\n');
        s.push_str(&e.divert_to);
        s.push('\n');
        s.push_str(e.package.as_deref().unwrap_or(":"));
        s.push('\n');
    }
    s
}

/// Load the database from `<admindir>/diversions`.
pub fn load_db(admindir: &Path) -> Result<Vec<Diversion>, String> {
    let path = admindir.join("diversions");
    match fs::read_to_string(&path) {
        Ok(t) => parse_db(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Atomic write via `<file>.new` + rename (real tool behavior).
pub fn save_db(admindir: &Path, entries: &[Diversion]) -> Result<(), String> {
    let path = admindir.join("diversions");
    let tmp = admindir.join("diversions-new");
    fs::write(&tmp, serialize_db(entries))
        .map_err(|e| format!("unable to create new file '{}': {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| {
        format!(
            "unable to install new diversions file '{}': {e}",
            path.display()
        )
    })?;
    Ok(())
}

/// CLI options.
#[derive(Debug)]
pub struct DivertOptions {
    /// Command: Add (default), Remove, List, ListPackage, Truename.
    pub command: Command,
    /// File argument (the path being diverted / queried).
    pub file: String,
    /// --package <pkg>
    pub package: Option<String>,
    /// --local (explicit)
    pub local: bool,
    /// --divert <path>
    pub divert_to: Option<String>,
    /// --rename
    pub rename: bool,
    /// --no-rename explicitly given
    pub no_rename: bool,
    /// --admindir <dir> (default /var/lib/dpkg)
    pub admindir: PathBuf,
    /// --instdir <dir> — prefix for file rename operations.
    pub instdir: Option<PathBuf>,
    /// --root <dir> — sets rootdir; also resets admindir to <root>/var/lib/dpkg
    /// when it appears after --admindir (parse-order semantics).
    pub root: Option<PathBuf>,
    /// --test: demonstrate without changes.
    pub test: bool,
    /// --quiet: suppress action messages.
    pub quiet: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Command {
    #[default]
    Add,
    Remove,
    List,
    ListPackage,
    Truename,
}

impl Default for DivertOptions {
    fn default() -> Self {
        Self {
            command: Command::Add,
            file: String::new(),
            package: None,
            local: false,
            divert_to: None,
            rename: false,
            no_rename: false,
            admindir: PathBuf::from("/var/lib/dpkg"),
            instdir: None,
            root: None,
            test: false,
            quiet: false,
        }
    }
}

/// Effective rename flag: --rename and --no-rename are last-one-wins at
/// parse time in the real tool; here `rename` already reflects the final
/// state (main.rs enforces ordering).
pub fn effective_rename(o: &DivertOptions) -> bool {
    o.rename && !o.no_rename
}

/// Resolve the filesystem path for rename operations: instdir wins,
/// then root, else the path itself.
fn fs_path(opts: &DivertOptions, path: &str) -> PathBuf {
    if let Some(d) = &opts.instdir {
        return d.join(path.trim_start_matches('/'));
    }
    if let Some(r) = &opts.root {
        return r.join(path.trim_start_matches('/'));
    }
    PathBuf::from(path)
}

/// Result of a divert operation.
#[derive(Debug)]
pub struct DivertResult {
    pub messages: Vec<String>,
    pub warnings: Vec<String>,
}

/// Fatal failure carrying warnings emitted before the error (real tool
/// prints the rename-default warning before clash/mismatch errors).
#[derive(Debug)]
pub struct DivertFailure {
    pub message: String,
    pub warnings: Vec<String>,
}

impl From<String> for DivertFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
        }
    }
}

fn say(result: &mut DivertResult, opts: &DivertOptions, msg: String) {
    if !opts.quiet {
        result.messages.push(msg);
    }
}

/// Execute the requested command. Returns Ok(result) or Err(message) —
/// the caller maps errors to exit code 2 (real tool's mismatch/clash
/// errors exit 2; DB write failures exit 1).
pub fn run(opts: &DivertOptions) -> Result<DivertResult, DivertFailure> {
    let mut warnings = Vec::new();
    if matches!(opts.command, Command::Add | Command::Remove) && !opts.rename && !opts.no_rename {
        warnings.push(
            "please specify --no-rename explicitly, the default will change to --rename in 1.20.x"
                .to_string(),
        );
    }
    match run_inner(opts, &mut warnings) {
        Ok(mut r) => {
            r.warnings = warnings;
            Ok(r)
        }
        Err(e) => Err(DivertFailure {
            message: e,
            warnings,
        }),
    }
}

fn run_inner(opts: &DivertOptions, warnings: &mut Vec<String>) -> Result<DivertResult, String> {
    let mut result = DivertResult {
        messages: Vec::new(),
        warnings: Vec::new(),
    };
    let _ = warnings;

    let admindir = opts.admindir.clone();
    let mut db = load_db(&admindir)?;

    match opts.command {
        Command::List => {
            // Optional glob pattern on the original path.
            let pattern = if opts.file.is_empty() {
                None
            } else {
                Some(opts.file.as_str())
            };
            for e in &db {
                if let Some(p) = pattern {
                    if !glob_match(p, &e.original) {
                        continue;
                    }
                }
                result.messages.push(e.describe());
            }
        }
        Command::ListPackage => {
            if let Some(e) = db.iter().find(|e| e.original == opts.file) {
                match &e.package {
                    Some(p) => result.messages.push(p.clone()),
                    None => result.messages.push("LOCAL".to_string()),
                }
            }
        }
        Command::Truename => {
            let out = db
                .iter()
                .find(|e| e.original == opts.file)
                .map(|e| e.divert_to.clone())
                .unwrap_or_else(|| opts.file.clone());
            result.messages.push(out);
        }
        Command::Add => {
            let file = opts.file.clone();
            if file.is_empty() {
                return Err("no file specified".into());
            }
            // Scope: --package wins; --local or default → local.
            let scope: Option<String> = opts.package.clone();
            if opts.package.is_some() && opts.local {
                return Err("--package and --local are mutually exclusive".into());
            }
            let divert_to = opts
                .divert_to
                .clone()
                .unwrap_or_else(|| format!("{file}.distrib"));

            // Existing diversion for same file+scope?
            let existing = db
                .iter()
                .position(|e| e.original == file && e.package == scope);
            if let Some(idx) = existing {
                let e = &db[idx];
                if e.divert_to == divert_to {
                    say(&mut result, opts, format!("Leaving “{}”", e.describe()));
                    return Ok(result);
                }
                return Err(format!(
                    "'{}' clashes with '{}'",
                    Diversion {
                        divert_to: divert_to.clone(),
                        original: file.clone(),
                        package: scope.clone(),
                    }
                    .describe(),
                    e.describe()
                ));
            }
            // Same file diverted by different scope is allowed (real dpkg
            // permits per-package + local coexistence? — actually real
            // rejects ANY second diversion of the same original).
            if db.iter().any(|e| e.original == file) {
                let e = db.iter().find(|e| e.original == file).unwrap();
                return Err(format!(
                    "'{}' clashes with '{}'",
                    Diversion {
                        divert_to: divert_to.clone(),
                        original: file.clone(),
                        package: scope.clone(),
                    }
                    .describe(),
                    e.describe()
                ));
            }

            let entry = Diversion {
                divert_to: divert_to.clone(),
                original: file.clone(),
                package: scope.clone(),
            };
            say(&mut result, opts, format!("Adding “{}”", entry.describe()));

            if !opts.test {
                db.push(entry);
                // --rename: move original aside to divert-to under instdir.
                if effective_rename(opts) {
                    rename_file(opts, &file, &divert_to)?;
                }
                save_db(&admindir, &db)?;
            }
        }
        Command::Remove => {
            let file = opts.file.clone();
            if file.is_empty() {
                return Err("no file specified".into());
            }
            // Match: same original; scope must match --package/--local;
            // --divert must match if specified.
            let want_pkg: Option<Option<String>> = if opts.package.is_some() {
                Some(opts.package.clone())
            } else if opts.local {
                Some(None)
            } else {
                None
            };
            let pos = db.iter().position(|e| {
                if e.original != file {
                    return false;
                }
                if let Some(wp) = &want_pkg {
                    if &e.package != wp {
                        return false;
                    }
                }
                if let Some(dt) = &opts.divert_to {
                    if &e.divert_to != dt {
                        return false;
                    }
                }
                true
            });
            let Some(idx) = pos else {
                // Distinguish "no diversion at all" from scope/divert
                // mismatch — real tool reports which dimension failed.
                if let Some(e) = db.iter().find(|e| e.original == file) {
                    // Package scope match?
                    let pkg_ok = match &want_pkg {
                        Some(wp) => &e.package == wp,
                        None => true,
                    };
                    // Wanted description mirrors real wording.
                    let wanted = {
                        let scope = match &want_pkg {
                            Some(Some(p)) => format!("diversion of {file} by {p}"),
                            Some(None) => format!("local diversion of {file}"),
                            None => format!("any diversion of {file}"),
                        };
                        match &opts.divert_to {
                            Some(dt) => {
                                // Insert "to <dt>" before " by <pkg>".
                                if let Some(sp) = scope.find(" by ") {
                                    format!("{} to {dt}{}", &scope[..sp], &scope[sp..])
                                } else {
                                    format!("{scope} to {dt}")
                                }
                            }
                            None => scope,
                        }
                    };
                    let kind = if !pkg_ok {
                        "mismatch on package"
                    } else {
                        "mismatch on divert-to"
                    };
                    return Err(format!(
                        "{kind}\n  when removing '{wanted}'\n  found '{}'",
                        e.describe()
                    ));
                }
                say(
                    &mut result,
                    opts,
                    format!("No diversion «any diversion of {file}», none removed."),
                );
                return Ok(result);
            };
            let e = db.remove(idx);
            say(&mut result, opts, format!("Removing “{}”", e.describe()));
            if !opts.test {
                if effective_rename(opts) {
                    // Move divert-to back to original.
                    rename_file(opts, &e.divert_to, &e.original)?;
                }
                save_db(&admindir, &db)?;
            }
        }
    }
    Ok(result)
}

/// Rename `from` → `to` under the instdir/root prefix.
fn rename_file(opts: &DivertOptions, from: &str, to: &str) -> Result<(), String> {
    let src = fs_path(opts, from);
    let dst = fs_path(opts, to);
    // Real tool only moves files that exist; diversions are routinely
    // declared for paths not yet installed.
    if !src.exists() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
    }
    fs::rename(&src, &dst)
        .map_err(|e| format!("cannot rename {} to {}: {e}", src.display(), dst.display()))?;
    Ok(())
}

/// Shell-style glob match supporting `*`, `?`, `[...]` — used by --list.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_inner(&p, &t)
}

fn glob_inner(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            // Collapse consecutive stars.
            let mut i = 0;
            while i < p.len() && p[i] == '*' {
                i += 1;
            }
            for skip in 0..=t.len() {
                if glob_inner(&p[i..], &t[skip..]) {
                    return true;
                }
            }
            false
        }
        '?' => !t.is_empty() && glob_inner(&p[1..], &t[1..]),
        '[' => {
            if t.is_empty() {
                return false;
            }
            // Parse class until ']'
            let mut j = 1;
            let mut negate = false;
            if j < p.len() && (p[j] == '!' || p[j] == '^') {
                negate = true;
                j += 1;
            }
            let mut matched = false;
            let mut first = true;
            while j < p.len() && (p[j] != ']' || first) {
                first = false;
                if j + 2 < p.len() && p[j + 1] == '-' && p[j + 2] != ']' {
                    if t[0] >= p[j] && t[0] <= p[j + 2] {
                        matched = true;
                    }
                    j += 3;
                } else {
                    if p[j] == t[0] {
                        matched = true;
                    }
                    j += 1;
                }
            }
            if j >= p.len() {
                return false; // unterminated class
            }
            if matched != negate {
                glob_inner(&p[j + 1..], &t[1..])
            } else {
                false
            }
        }
        c => !t.is_empty() && t[0] == c && glob_inner(&p[1..], &t[1..]),
    }
}
