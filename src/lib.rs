//! dpkg-divert-compatible file diversion manager.
//!
//! Manages the diversions database (`<admindir>/diversions`, default
//! `/var/lib/dpkg/diversions`) in dpkg's 3-line-per-entry format:
//! `<original>\n<divert-to>\n<package-or-:>\n`.
//!
//! Commands: add (default), --remove, --list [glob], --listpackage,
//! --truename. Options: --package, --local, --divert, --rename,
//! --no-rename, --admindir, --instdir, --root, --test, --quiet.

#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;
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

/// `path_skip_slash_dotslash` + node-name construction: strip leading
/// '/' and "./" pairs repeatedly, then prepend a single '/'.
pub fn normalize_name(name: &str) -> String {
    let mut s = name;
    loop {
        if let Some(r) = s.strip_prefix('/') {
            s = r;
        } else if let Some(r) = s.strip_prefix("./") {
            s = r;
        } else {
            break;
        }
    }
    let mut out = String::with_capacity(s.len() + 1);
    out.push('/');
    out.push_str(s);
    out
}

/// FNV-1a 32-bit hash — `str_fnv_hash` in libdpkg.
fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    h
}

/// fsys hash table size (`BINS` in fsys-hash.c).
const FSYS_BINS: u64 = 262139;

/// Hash bucket for a normalized node name (hash input excludes the
/// leading '/', matching `fsys_hash_find_node`).
fn fsys_bucket(node_name: &str) -> u64 {
    let skipped = node_name.strip_prefix('/').unwrap_or(node_name);
    u64::from(fnv1a(skipped)) % FSYS_BINS
}

/// Node creation order index: nodes are created on first appearance
/// scanning entries in order (original, then divert-to) — matching the
/// order `ensure_diversions`/`diversion_add` call `fsys_hash_find_node`.
fn node_creation_order(db: &[Diversion]) -> std::collections::HashMap<String, usize> {
    let mut order = std::collections::HashMap::new();
    let mut next = 0usize;
    for e in db {
        for name in [&e.original, &e.divert_to] {
            if !order.contains_key(name) {
                order.insert(name.clone(), next);
                next += 1;
            }
        }
    }
    order
}

/// An entry is an active "contest" diversion iff its original and
/// divert-to are distinct nodes; a self-pair collapses onto one fsys
/// node whose final `->divert` is the altname (invisible to
/// list/remove/truename and dropped on write).
fn is_active(e: &Diversion) -> bool {
    e.original != e.divert_to
}

/// Indices of active entries in `fsys_hash_iter` order: bucket of the
/// original node ascending, then node-creation order within a bucket.
fn emit_order(db: &[Diversion]) -> Vec<usize> {
    let order = node_creation_order(db);
    let mut idx: Vec<usize> = (0..db.len()).filter(|&i| is_active(&db[i])).collect();
    idx.sort_by_key(|&i| {
        (
            fsys_bucket(&db[i].original),
            *order.get(&db[i].original).unwrap_or(&usize::MAX),
        )
    });
    idx
}

/// Errors while loading the diversions database.
#[derive(Debug)]
pub enum LoadDbError {
    /// ohshit/ohshite outside the abort region (e.g. open failure).
    Error(String),
    /// Inside `onerr_abort` — printed with the abort banner.
    Abort(String),
}

impl From<LoadDbError> for DivertFailure {
    fn from(e: LoadDbError) -> Self {
        match e {
            LoadDbError::Error(m) => DivertFailure::error(m),
            LoadDbError::Abort(m) => DivertFailure::abort(m),
        }
    }
}

/// Parse errors from `ensure_diversions` (all reported under
/// `onerr_abort`).
#[derive(Debug)]
pub enum ParseDbError {
    /// `fgets_must` hit EOF mid-entry.
    Eof,
    /// Line missing '\n' or longer than the 1024-byte buffer.
    LongLine,
    /// A filename node was already involved in another diversion.
    Conflict { orig: String, divert: String },
}

/// `ensure_diversions`: strict 3-line entries; every line must fit in
/// MAXDIVERTFILENAME-1 = 1023 bytes including the newline.
pub fn parse_db(text: &str) -> Result<Vec<Diversion>, ParseDbError> {
    // Split into raw lines keeping the '\n'; a missing trailing newline
    // on the last line is an error (fgets_checked requires it).
    let mut raw_lines: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find('\n') {
        raw_lines.push(&rest[..=pos]);
        rest = &rest[pos + 1..];
    }
    if !rest.is_empty() {
        return Err(ParseDbError::LongLine);
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut it = raw_lines.iter();
    while let Some(l1) = it.next() {
        // Each raw line includes '\n' and is at most 1023 bytes.
        if l1.len() > 1023 {
            return Err(ParseDbError::LongLine);
        }
        let original = &l1[..l1.len() - 1];
        let l2 = it.next().ok_or(ParseDbError::Eof)?;
        if l2.len() > 1023 {
            return Err(ParseDbError::LongLine);
        }
        let divert_to = &l2[..l2.len() - 1];
        let l3 = it.next().ok_or(ParseDbError::Eof)?;
        if l3.len() > 1023 {
            return Err(ParseDbError::LongLine);
        }
        let pkgline = &l3[..l3.len() - 1];

        let n_orig = normalize_name(original);
        let n_div = normalize_name(divert_to);
        // Conflicting diversions: a node may not already carry a
        // diversion pointer (as original or as divert-to).
        if seen.contains(&n_orig) || seen.contains(&n_div) {
            return Err(ParseDbError::Conflict {
                orig: n_orig.chars().take(250).collect(),
                divert: n_div.chars().take(250).collect(),
            });
        }
        seen.insert(n_orig.clone());
        seen.insert(n_div.clone());

        let package = if pkgline == ":" {
            None
        } else {
            // pkg_hash_find_set lowercases the set name.
            Some(pkgline.to_ascii_lowercase())
        };
        out.push(Diversion {
            divert_to: n_div,
            original: n_orig,
            package,
        });
    }
    Ok(out)
}

/// Load the database from `<admindir>/diversions`.
pub fn load_db(admindir: &Path) -> Result<Vec<Diversion>, LoadDbError> {
    let path = admindir.join("diversions");
    // db_get_path truncates the displayed path to 250 bytes (%.250s).
    let shown: String = path.display().to_string().chars().take(250).collect();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(LoadDbError::Error(format!(
                "read error in '{}': {}",
                shown,
                errno_str(&e)
            )))
        }
    };
    parse_db(&text).map_err(|e| match e {
        ParseDbError::Eof => {
            LoadDbError::Abort(format!("unexpected end of file reading '{}'", shown))
        }
        ParseDbError::LongLine => {
            LoadDbError::Abort(format!("too-long line or missing newline in '{}'", shown))
        }
        ParseDbError::Conflict { orig, divert } => LoadDbError::Abort(format!(
            "conflicting diversions involving '{}' or '{}'",
            orig, divert
        )),
    })
}

/// `divertdb_write` + `atomic_file_commit`: write active entries in
/// fsys-hash order to `<diversions>-new`, back up the old file to
/// `<diversions>-old`, then rename into place.
pub fn save_db(admindir: &Path, entries: &[Diversion]) -> Result<(), String> {
    let path = admindir.join("diversions");
    let tmp = admindir.join("diversions-new");
    let old = admindir.join("diversions-old");

    let mut data = String::new();
    for &i in &emit_order(entries) {
        let e = &entries[i];
        data.push_str(&e.original);
        data.push('\n');
        data.push_str(&e.divert_to);
        data.push('\n');
        data.push_str(e.package.as_deref().unwrap_or(":"));
        data.push('\n');
    }

    // atomic_file_open: fopen("w") + fchmod 0644.
    let write_res = (|| -> Result<(), String> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| {
                format!(
                    "unable to create new file '{}': {}",
                    tmp.display(),
                    errno_str(&e)
                )
            })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o644));
        }
        f.write_all(data.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| {
                format!(
                    "unable to write new file '{}': {}",
                    tmp.display(),
                    errno_str(&e)
                )
            })?;
        Ok(())
    })();
    write_res?;

    // atomic_file_backup (ATOMIC_FILE_BACKUP): link old -> -old.
    if old.exists() || fs::symlink_metadata(&old).is_ok() {
        fs::remove_file(&old).map_err(|e| {
            format!(
                "error removing old backup file '{}': {}",
                old.display(),
                errno_str(&e)
            )
        })?;
    }
    if path.exists() || fs::symlink_metadata(&path).is_ok() {
        fs::hard_link(&path, &old).map_err(|e| {
            format!(
                "error creating new backup file '{}': {}",
                old.display(),
                errno_str(&e)
            )
        })?;
    }

    fs::rename(&tmp, &path).map_err(|e| {
        format!(
            "error installing new file '{}': {}",
            path.display(),
            errno_str(&e)
        )
    })?;
    Ok(())
}

/// CLI options — mirrors the real tool's `opt_*` globals.
#[derive(Debug)]
pub struct DivertOptions {
    /// Command: Add (default), Remove, List, ListPackage, Truename.
    pub command: Command,
    /// Primary positional argument (single-arg commands; first --list
    /// pattern when `args` is empty).
    pub file: String,
    /// All positional arguments for the action (`--list` takes many).
    /// When empty the effective args are derived from `file`.
    pub args: Vec<String>,
    /// `opt_pkgname` — set by --package or $DPKG_MAINTSCRIPT_PACKAGE.
    pub package: Option<String>,
    /// `opt_pkgname_match_any` — false once --package/--local/env scope
    /// the diversion (the real tool clears it inside diversion_add too,
    /// but only for wording; comparisons always use `package`).
    pub match_any: bool,
    /// --divert <path>
    pub divert_to: Option<String>,
    /// --rename (last-one-wins with --no-rename at parse time).
    pub rename: bool,
    /// --no-rename explicitly given.
    pub no_rename: bool,
    /// --admindir <dir> (default /var/lib/dpkg)
    pub admindir: PathBuf,
    /// Filesystem root for file arguments and rename operations —
    /// set by --instdir or --root (last one wins, real parse-order
    /// semantics; --root additionally resets `admindir`). When `None`,
    /// $DPKG_ROOT is consulted, else "" (the real root).
    pub instdir: Option<String>,
    /// --test: demonstrate without changes.
    pub test: bool,
    /// --quiet: suppress action messages (= !opt_verbose).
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
            args: Vec::new(),
            package: None,
            match_any: true,
            divert_to: None,
            rename: false,
            no_rename: false,
            admindir: PathBuf::from("/var/lib/dpkg"),
            instdir: None,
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

/// `path_canonicalize`: lexical canonicalization — collapse duplicate
/// separators, resolve "." and ".." (a ".." past the root/start is
/// dropped), keep a leading '/' for absolute paths.
pub fn path_canonicalize(path: &str) -> String {
    let is_absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for (i, comp) in path.split('/').enumerate() {
        if comp.is_empty() {
            // A leading empty component marks the root; interior and
            // trailing empties are duplicate separators.
            if i == 0 && is_absolute {
                parts.push("");
            }
            continue;
        }
        match comp {
            "." => {}
            ".." => {
                if is_absolute && parts.len() == 1 {
                    continue;
                }
                if parts.last().is_some_and(|&p| !p.is_empty()) {
                    parts.pop();
                }
            }
            _ => parts.push(comp),
        }
    }
    if is_absolute && parts.len() == 1 {
        parts.push("");
    }
    parts.join("/")
}

/// `file_canonicalize`: realpath(3) when the path resolves, else
/// lexical canonicalization.
pub fn canonicalize(path: &str) -> String {
    match fs::canonicalize(path) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => path_canonicalize(path),
    }
}

/// `path_trim_slash_slashdot`: trim trailing '/' and '/.' sequences
/// while at least two characters remain.
fn trim_slash_slashdot(d: &mut String) {
    loop {
        let b = d.as_bytes();
        let n = b.len();
        if n < 2 {
            break;
        }
        let last = b[n - 1];
        if last == b'/' || (b[n - 2] == b'/' && last == b'.') {
            d.truncate(n - 1);
        } else {
            break;
        }
    }
}

/// `dpkg_fsys_normalize_dir`: canonicalize, trim trailing slashes and
/// '/.', and map a lone "/" to "" (the real root).
pub fn normalize_dir(dir: &str) -> String {
    let mut d = canonicalize(dir);
    trim_slash_slashdot(&mut d);
    if d == "/" {
        String::new()
    } else {
        d
    }
}

/// Current fsys dir: explicit --instdir/--root, else $DPKG_ROOT,
/// else "" (real root). Normalized like `dpkg_fsys_normalize_dir`.
fn fsys_dir(opts: &DivertOptions) -> String {
    if let Some(d) = &opts.instdir {
        return normalize_dir(d);
    }
    if let Ok(v) = std::env::var("DPKG_ROOT") {
        if !v.is_empty() {
            return normalize_dir(&v);
        }
    }
    String::new()
}

/// `file_init`: `file->name = fsys_dir + filename` — verbatim
/// concatenation (the filename keeps its raw spelling and leading '/').
fn fs_path(opts: &DivertOptions, path: &str) -> String {
    format!("{}{}", fsys_dir(opts), path)
}

/// Positional args for the action: `args` when populated (the CLI path),
/// else `file` when non-empty (single-argument API use).
fn action_args(o: &DivertOptions) -> Vec<String> {
    if !o.args.is_empty() {
        return o.args.clone();
    }
    if !o.file.is_empty() {
        return vec![o.file.clone()];
    }
    Vec::new()
}

/// `diversion_check_filename`: absolute path, no newlines.
fn check_filename(filename: &str) -> Result<(), String> {
    if !filename.starts_with('/') {
        return Err(format!("filename {} is not absolute", dq(filename)));
    }
    if filename.contains('\n') {
        return Err("file may not contain newlines".into());
    }
    Ok(())
}

/// UTF-8 locale check — `nl_langinfo(CODESET)` in the real tool.
/// Resolved once via `locale charmap` (same env precedence as
/// setlocale(LC_ALL,"")); falls back to inspecting the locale name
/// when the locale tooling is unavailable.
fn utf8_locale() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| {
        if let Ok(out) = std::process::Command::new("locale").arg("charmap").output() {
            if out.status.success() {
                let cs = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_uppercase();
                if !cs.is_empty() {
                    return cs == "UTF-8" || cs == "UTF8";
                }
            }
        }
        // Fallback: LC_ALL > LC_CTYPE > LANG; first set variable wins.
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.is_empty() {
                    continue;
                }
                let l = v.to_ascii_lowercase();
                return l.contains("utf-8") || l.contains("utf8");
            }
        }
        false
    })
}

/// Single-quote style: “…” in UTF-8 locales, '…' otherwise.
pub fn uq(s: &str) -> String {
    if utf8_locale() {
        format!("\u{201c}{}\u{201d}", s)
    } else {
        format!("'{}'", s)
    }
}

/// Double-quote style: «…» in UTF-8 locales, "…" otherwise.
pub fn dq(s: &str) -> String {
    if utf8_locale() {
        format!("\u{ab}{}\u{bb}", s)
    } else {
        format!("\"{}\"", s)
    }
}

/// Result of a divert operation.
#[derive(Debug)]
pub struct DivertResult {
    pub messages: Vec<String>,
    pub warnings: Vec<String>,
}

/// How the real tool reports a failure: `badusage` appends the help
/// hint, `ohshit`/`ohshite` print a plain error, and errors inside
/// `onerr_abort` (DB load/parse) print the abort banner. All exit 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    /// `badusage()` — "error: MSG\n\nUse --help for help about diverting files."
    Usage,
    /// `ohshit()`/`ohshite()` — "error: MSG[: errno]"
    Error,
    /// abort-context error — "unrecoverable fatal error, aborting:\n MSG"
    Abort,
}

/// Fatal failure carrying warnings emitted before the error (real tool
/// prints the rename-default warning before clash/mismatch errors).
#[derive(Debug)]
pub struct DivertFailure {
    pub message: String,
    pub warnings: Vec<String>,
    pub kind: FailKind,
    /// stdout messages already emitted before the failure (the real
    /// tool printf()s them immediately, so they survive the error).
    pub messages: Vec<String>,
}

impl DivertFailure {
    fn usage(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Usage,
            messages: Vec::new(),
        }
    }
    fn error(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Error,
            messages: Vec::new(),
        }
    }
    fn abort(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Abort,
            messages: Vec::new(),
        }
    }
}

impl From<String> for DivertFailure {
    fn from(message: String) -> Self {
        Self::error(message)
    }
}

fn say(result: &mut DivertResult, opts: &DivertOptions, msg: String) {
    if !opts.quiet {
        result.messages.push(msg);
    }
}

/// `opt_rename_setup()` — warns once when neither --rename nor
/// --no-rename was given; only add/remove call it.
fn rename_setup_warning(opts: &DivertOptions) -> Option<String> {
    if matches!(opts.command, Command::Add | Command::Remove) && !opts.rename && !opts.no_rename {
        Some(
            "please specify --no-rename explicitly, the default will change to --rename in 1.20.x"
                .to_string(),
        )
    } else {
        None
    }
}

/// Execute the requested command. Errors map to exit code 2 — every
/// failure path in the real tool exits 2 (ohshit/ohshite/badusage all
/// funnel to `exit(2)`).
pub fn run(opts: &DivertOptions) -> Result<DivertResult, DivertFailure> {
    let warnings: Vec<String> = rename_setup_warning(opts).into_iter().collect();
    match run_inner(opts) {
        Ok(mut r) => {
            r.warnings = warnings;
            Ok(r)
        }
        Err(mut e) => {
            e.warnings = warnings;
            Err(e)
        }
    }
}

/// `varbuf_diversion`/`diversion_current` — description of a diversion
/// or of what the user asked for, without surrounding quotes.
fn describe_scoped(pkgname: Option<&str>, file: &str, divertto: Option<&str>) -> String {
    match (pkgname, divertto) {
        (None, None) => format!("local diversion of {}", file),
        (None, Some(d)) => format!("local diversion of {} to {}", file, d),
        (Some(p), None) => format!("diversion of {} by {}", file, p),
        (Some(p), Some(d)) => format!("diversion of {} to {} by {}", file, d, p),
    }
}

/// `diversion_current()`: "any diversion of …" when match_any, else the
/// scoped description.
fn diversion_current(
    match_any: bool,
    pkgname: Option<&str>,
    file: &str,
    divertto: Option<&str>,
) -> String {
    if match_any {
        match divertto {
            None => format!("any diversion of {}", file),
            Some(d) => format!("any diversion of {} to {}", file, d),
        }
    } else {
        describe_scoped(pkgname, file, divertto)
    }
}

fn command_name(c: Command) -> &'static str {
    match c {
        Command::Add => "add",
        Command::Remove => "remove",
        Command::List => "list",
        Command::ListPackage => "listpackage",
        Command::Truename => "truename",
    }
}

/// lstat wrapper: Ok(true)=exists, Ok(false)=ENOENT, Err=other errno.
/// `cannot stat file '%s'` uses the full fsys path.
fn stat_path(opts: &DivertOptions, path: &str) -> Result<bool, String> {
    let p = fs_path(opts, path);
    match fs::symlink_metadata(&p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot stat file '{}': {}", p, errno_str(&e))),
    }
}

fn is_dir(opts: &DivertOptions, path: &str) -> bool {
    fs::symlink_metadata(fs_path(opts, path))
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

/// `check_writable_dir`: create `<path>.dpkg-divert.tmp` next to the
/// file to prove the directory is writable, then remove it.
fn check_writable(opts: &DivertOptions, path: &str) -> Result<(), String> {
    let p = fs_path(opts, path);
    let tmp = format!("{p}.dpkg-divert.tmp");
    match fs::File::create(&tmp) {
        Ok(_) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => Err(format!("error checking '{}': {}", p, errno_str(&e))),
    }
}

/// `check_rename(src, dst)`: returns false when src doesn't exist (no
/// rename needed); probes writability of both sides; refuses to
/// overwrite a different existing file.
fn check_rename(opts: &DivertOptions, src: &str, dst: &str) -> Result<bool, String> {
    if !stat_path(opts, src)? {
        return Ok(false);
    }
    let _ = stat_path(opts, dst)?;
    check_writable(opts, src)?;
    check_writable(opts, dst)?;

    let sp = fs_path(opts, src);
    let dp = fs_path(opts, dst);
    if let (Ok(sm), Ok(dm)) = (fs::symlink_metadata(&sp), fs::symlink_metadata(&dp)) {
        use std::os::unix::fs::MetadataExt;
        if (sm.dev(), sm.ino()) != (dm.dev(), dm.ino()) {
            return Err(format!(
                "rename involves overwriting '{}' with\n  different file '{}', not allowed",
                dp, sp
            ));
        }
    }
    Ok(true)
}

/// `file_copy` fallback used when rename(2) fails: copy via
/// `<dst>.dpkg-divert.tmp` then rename into place. Operates on full
/// `file->name` paths.
fn file_copy(src: &str, dst: &str) -> Result<(), String> {
    let tmp = format!("{dst}.dpkg-divert.tmp");
    let mut input = fs::File::open(src)
        .map_err(|e| format!("unable to open file '{}': {}", src, errno_str(&e)))?;
    let mut output = fs::File::create(&tmp)
        .map_err(|e| format!("unable to create file '{}': {}", tmp, errno_str(&e)))?;
    std::io::copy(&mut input, &mut output)
        .map_err(|e| format!("cannot copy '{}' to '{}': {}", src, tmp, errno_str(&e)))?;
    output
        .sync_all()
        .map_err(|e| format!("unable to sync file '{}': {}", tmp, errno_str(&e)))?;
    drop(output);
    // file_copy_perms: preserve the source mode.
    if let Ok(sm) = fs::metadata(src) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(sm.permissions().mode()));
        }
    }
    fs::rename(&tmp, dst)
        .map_err(|e| format!("cannot rename '{}' to '{}': {}", tmp, dst, errno_str(&e)))?;
    Ok(())
}

/// `file_rename(src, dst)`: no-op when src is absent; removes src when
/// dst already exists; otherwise rename(2) with copy fallback.
/// Operates on full `file->name` paths.
fn file_rename(opts: &DivertOptions, src: &str, dst: &str) -> Result<(), String> {
    let sp = fs_path(opts, src);
    let dp = fs_path(opts, dst);
    if fs::symlink_metadata(&sp).is_err() {
        return Ok(());
    }
    if fs::symlink_metadata(&dp).is_ok() {
        return fs::remove_file(&sp).map_err(|e| {
            format!(
                "rename: remove duplicate old link '{}': {}",
                sp,
                errno_str(&e)
            )
        });
    }
    match fs::rename(&sp, &dp) {
        Ok(()) => Ok(()),
        Err(_) => {
            file_copy(&sp, &dp)?;
            fs::remove_file(&sp).map_err(|e| {
                format!(
                    "unable to remove copied source file '{}': {}",
                    sp,
                    errno_str(&e)
                )
            })
        }
    }
}

/// strerror(3) text for an io::Error (no "(os error N)" suffix).
fn errno_str(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

fn run_inner(opts: &DivertOptions) -> Result<DivertResult, DivertFailure> {
    let mut result = DivertResult {
        messages: Vec::new(),
        warnings: Vec::new(),
    };
    let args = action_args(opts);
    let admindir = opts.admindir.clone();

    // Per-action argument validation (badusage) happens before the DB
    // is opened; --list accepts any number of patterns.
    let needs_file = !matches!(opts.command, Command::List);
    if needs_file && args.len() != 1 {
        return Err(DivertFailure::usage(format!(
            "--{} needs a single argument",
            command_name(opts.command)
        )));
    }
    if needs_file {
        check_filename(&args[0]).map_err(DivertFailure::usage)?;
    }

    // ensure_diversions() — parse failures abort (onerr_abort context).
    let db = load_db(&admindir).map_err(DivertFailure::from)?;

    match opts.command {
        Command::List => {
            let mut patterns: Vec<String> = args;
            if patterns.is_empty() {
                patterns.push("*".into());
            }
            // fsys_hash_iter order: bucket of the original node, then
            // node-creation order within the bucket.
            for &i in &emit_order(&db) {
                let e = &db[i];
                let pkgname = e.package.as_deref().unwrap_or(":");
                if patterns.iter().any(|p| {
                    glob_match(p, pkgname)
                        || glob_match(p, &e.divert_to)
                        || glob_match(p, &e.original)
                }) {
                    result.messages.push(e.describe());
                }
            }
        }
        Command::ListPackage => {
            let n = normalize_name(&args[0]);
            // The fsys node is "diverted" when the path is involved on
            // either side of a diversion (contest or altname).
            if let Some(e) = db.iter().find(|e| e.original == n || e.divert_to == n) {
                match &e.package {
                    Some(p) => result.messages.push(p.clone()),
                    None => result.messages.push("LOCAL".to_string()),
                }
            }
        }
        Command::Truename => {
            let n = normalize_name(&args[0]);
            // Only a contest diversion (original-side, active) redirects.
            let out = db
                .iter()
                .find(|e| is_active(e) && e.original == n)
                .map(|e| e.divert_to.clone())
                .unwrap_or_else(|| args[0].clone());
            result.messages.push(out);
        }
        Command::Add => {
            add_diversion(opts, &args[0], &db, &admindir, &mut result).map_err(|mut f| {
                f.messages = std::mem::take(&mut result.messages);
                f
            })?
        }
        Command::Remove => {
            remove_diversion(opts, &args[0], &db, &admindir, &mut result).map_err(|mut f| {
                f.messages = std::mem::take(&mut result.messages);
                f
            })?
        }
    }
    Ok(result)
}

/// Lowercase a package name the way `pkg_hash_find_set` does
/// (`c_tolower` per byte).
fn pkgset_name(pkg: Option<&str>) -> Option<String> {
    pkg.map(|p| p.to_ascii_lowercase())
}

/// `diversion_add`.
fn add_diversion(
    opts: &DivertOptions,
    filename: &str,
    db: &[Diversion],
    admindir: &Path,
    result: &mut DivertResult,
) -> Result<(), DivertFailure> {
    // diversion_add sets opt_pkgname_match_any = false; diversion_current
    // therefore uses the scoped (raw) package name in clash messages.
    let pkgname_raw = opts.package.as_deref();
    let pkgset = pkgset_name(opts.package.as_deref());

    // file_stat + directory refusal.
    let exists = stat_path(opts, filename).map_err(DivertFailure::error)?;
    if exists && is_dir(opts, filename) {
        return Err(DivertFailure::usage("cannot divert directories".into()));
    }

    let divertto = opts
        .divert_to
        .clone()
        .unwrap_or_else(|| format!("{filename}.distrib"));
    if filename == divertto {
        return Err(DivertFailure::usage(format!(
            "cannot divert file '{}' to itself",
            filename
        )));
    }

    // Nodes are looked up by normalized name; fsys node names are what
    // the database stores.
    let n_from = normalize_name(filename);
    let n_to = normalize_name(&divertto);

    // Clobber check: fnn_from->divert || fnn_to->divert — a node carries
    // a diversion pointer when involved on either side of any entry.
    let involved = |n: &str| db.iter().any(|e| e.original == n || e.divert_to == n);
    let from_hit = involved(&n_from);
    let to_hit = involved(&n_to);

    if from_hit || to_hit {
        // "Leaving" iff the exact reciprocal diversion already exists.
        // The C code strcmp()s the *node* names against the raw argv
        // strings, so non-normalized spellings never match.
        if let Some(e) = db.iter().find(|e| {
            is_active(e) && e.original == filename && e.divert_to == divertto && e.package == pkgset
        }) {
            say(result, opts, format!("Leaving {}", uq(&e.describe())));
            return Ok(());
        }
        // clash: prefer the diversion involving `filename`.
        let culprit = db
            .iter()
            .find(|e| e.original == n_from || e.divert_to == n_from)
            .or_else(|| {
                db.iter()
                    .find(|e| e.original == n_to || e.divert_to == n_to)
            })
            .unwrap();
        let current = describe_scoped(pkgname_raw, filename, Some(&divertto));
        return Err(DivertFailure::error(format!(
            "'{}' clashes with '{}'",
            current,
            culprit.describe()
        )));
    }

    // The stored entry uses normalized node names and the lowercased
    // pkgset name.
    let entry = Diversion {
        divert_to: n_to,
        original: n_from,
        package: pkgset,
    };
    say(result, opts, format!("Adding {}", uq(&entry.describe())));

    // Real order: "Adding" → check_rename → divertdb_write → file_rename.
    // diversion_is_owned_by_self / diversion_is_essential need the
    // package status DB; without it both are false.
    let mut do_rename = false;
    if effective_rename(opts) {
        do_rename = check_rename(opts, filename, &divertto).map_err(DivertFailure::error)?;
    }
    if !opts.test {
        let mut newdb = db.to_vec();
        newdb.push(entry);
        save_db(admindir, &newdb).map_err(DivertFailure::error)?;
        if do_rename {
            file_rename(opts, filename, &divertto).map_err(DivertFailure::error)?;
        }
    }
    Ok(())
}

/// `diversion_remove`.
fn remove_diversion(
    opts: &DivertOptions,
    filename: &str,
    db: &[Diversion],
    admindir: &Path,
    result: &mut DivertResult,
) -> Result<(), DivertFailure> {
    let match_any = opts.match_any;
    let pkgname_raw = opts.package.as_deref();
    let pkgset = pkgset_name(opts.package.as_deref());
    let current = || diversion_current(match_any, pkgname_raw, filename, opts.divert_to.as_deref());

    // Only a contest diversion where `filename` is the *original* node
    // counts — being merely a divert-to target gives "No diversion".
    let n = normalize_name(filename);
    let Some(idx) = db.iter().position(|e| is_active(e) && e.original == n) else {
        say(
            result,
            opts,
            format!("No diversion {}, none removed.", dq(&current())),
        );
        return Ok(());
    };
    let e = db[idx].clone();

    // divert-to mismatch is reported before package mismatch; the raw
    // --divert string is strcmp()ed against the normalized node name.
    if let Some(dt) = &opts.divert_to {
        if *dt != e.divert_to {
            return Err(DivertFailure::error(format!(
                "mismatch on divert-to\n  when removing '{}'\n  found '{}'",
                current(),
                e.describe()
            )));
        }
    }
    if !match_any && e.package != pkgset {
        return Err(DivertFailure::error(format!(
            "mismatch on package\n  when removing '{}'\n  found '{}'",
            current(),
            e.describe()
        )));
    }

    // diversion_is_shared needs the package status DB; without it the
    // diversion is never shared.
    say(result, opts, format!("Removing {}", uq(&e.describe())));

    // Real order on remove: check_rename → file_rename → divertdb_write.
    let mut do_rename = false;
    if effective_rename(opts) {
        do_rename = check_rename(opts, &e.divert_to, &e.original).map_err(DivertFailure::error)?;
    }
    if !opts.test {
        if do_rename {
            file_rename(opts, &e.divert_to, &e.original).map_err(DivertFailure::error)?;
        }
        let mut newdb = db.to_vec();
        newdb.remove(idx);
        save_db(admindir, &newdb).map_err(DivertFailure::error)?;
    }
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
