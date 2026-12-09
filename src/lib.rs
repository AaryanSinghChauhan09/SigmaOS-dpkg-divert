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

/// Resolve the filesystem path for stat/rename operations: the fsys dir
/// (instdir/--root) prefixes the absolute filename.
fn fs_path(opts: &DivertOptions, path: &str) -> PathBuf {
    // instdir > $DPKG_ROOT > "" (real root), mirroring the C tool.
    let root = opts
        .instdir
        .clone()
        .or_else(|| std::env::var("DPKG_ROOT").ok())
        .unwrap_or_default();
    if root.is_empty() {
        PathBuf::from(path)
    } else {
        PathBuf::from(root).join(path.trim_start_matches('/'))
    }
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

/// UTF-8 locale check (LC_ALL > LC_CTYPE > LANG) — the real tool renders
/// '…' as “…” and "…" as «…» only in UTF-8 locales.
fn utf8_locale() -> bool {
    // nl_langinfo(CODESET) precedence: LC_ALL > LC_CTYPE > LANG; the
    // first set variable wins even when it is "C"/"POSIX".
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
}

impl DivertFailure {
    fn usage(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Usage,
        }
    }
    fn error(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Error,
        }
    }
    fn abort(message: String) -> Self {
        Self {
            message,
            warnings: Vec::new(),
            kind: FailKind::Abort,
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
fn stat_path(opts: &DivertOptions, path: &str) -> Result<bool, String> {
    let p = fs_path(opts, path);
    match fs::symlink_metadata(&p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!(
            "cannot stat file {}: {}",
            uq(&p.display().to_string()),
            errno_str(&e)
        )),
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
    // Real creates "<fullpath>.dpkg-divert.tmp" — a sibling probe file.
    let p = fs_path(opts, path);
    let tmp = PathBuf::from(format!("{}.dpkg-divert.tmp", p.display()));
    match fs::File::create(&tmp) {
        Ok(_) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => Err(format!(
            "error checking {}: {}",
            uq(&p.display().to_string()),
            errno_str(&e)
        )),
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
                "rename involves overwriting {} with\n  different file {}, not allowed",
                uq(&dp.display().to_string()),
                uq(&sp.display().to_string())
            ));
        }
    }
    Ok(true)
}

/// `file_copy` fallback used when rename(2) fails: copy via
/// `<dst>.dpkg-divert.tmp` then rename into place.
fn file_copy(opts: &DivertOptions, src: &str, dst: &str) -> Result<(), String> {
    let sp = fs_path(opts, src);
    let dp = fs_path(opts, dst);
    let tmp = PathBuf::from(format!("{}.dpkg-divert.tmp", dp.display()));
    fs::copy(&sp, &tmp).map_err(|e| {
        format!(
            "cannot copy {} to {}: {}",
            uq(&sp.display().to_string()),
            uq(&tmp.display().to_string()),
            errno_str(&e)
        )
    })?;
    // preserve mode like file_copy_perms
    if let (Ok(sm), Ok(_)) = (fs::metadata(&sp), fs::metadata(&tmp)) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(sm.permissions().mode()));
    }
    fs::rename(&tmp, &dp).map_err(|e| {
        format!(
            "cannot rename {} to {}: {}",
            uq(&tmp.display().to_string()),
            uq(&dp.display().to_string()),
            errno_str(&e)
        )
    })?;
    Ok(())
}

/// `file_rename(src, dst)`: no-op when src is absent; removes src when
/// dst already exists; otherwise rename(2) with copy fallback.
fn file_rename(opts: &DivertOptions, src: &str, dst: &str) -> Result<(), String> {
    let sp = fs_path(opts, src);
    let dp = fs_path(opts, dst);
    if !sp.exists() {
        // lstat semantics: broken symlink still "exists" for rename
        if fs::symlink_metadata(&sp).is_err() {
            return Ok(());
        }
    }
    if dp.exists() || fs::symlink_metadata(&dp).is_ok() {
        fs::remove_file(&sp).map_err(|e| {
            format!(
                "rename: remove duplicate old link {}: {}",
                uq(&sp.display().to_string()),
                errno_str(&e)
            )
        })?;
        return Ok(());
    }
    if let Some(parent) = dp.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "cannot create directory {}: {}",
                uq(&parent.display().to_string()),
                errno_str(&e)
            )
        })?;
    }
    match fs::rename(&sp, &dp) {
        Ok(()) => Ok(()),
        Err(_) => {
            file_copy(opts, src, dst)?;
            fs::remove_file(&sp).map_err(|e| {
                format!(
                    "unable to remove copied source file {}: {}",
                    uq(&sp.display().to_string()),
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
            for e in &db {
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
            let file = &args[0];
            // The fsys node is "diverted" when the path is involved on
            // either side of a diversion.
            if let Some(e) = db
                .iter()
                .find(|e| e.original == *file || e.divert_to == *file)
            {
                match &e.package {
                    Some(p) => result.messages.push(p.clone()),
                    None => result.messages.push("LOCAL".to_string()),
                }
            }
        }
        Command::Truename => {
            let file = &args[0];
            let out = db
                .iter()
                .find(|e| e.original == *file)
                .map(|e| e.divert_to.clone())
                .unwrap_or_else(|| file.clone());
            result.messages.push(out);
        }
        Command::Add => add_diversion(opts, &args[0], &db, &admindir, &mut result)?,
        Command::Remove => remove_diversion(opts, &args[0], &db, &admindir, &mut result)?,
    }
    Ok(result)
}

/// `diversion_add`.
fn add_diversion(
    opts: &DivertOptions,
    filename: &str,
    db: &[Diversion],
    admindir: &Path,
    result: &mut DivertResult,
) -> Result<(), DivertFailure> {
    // opt_pkgname_match_any = false for add (wording only).
    let pkgname = opts.package.as_deref();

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
            "cannot divert file {} to itself",
            uq(filename)
        )));
    }

    // Clobber check: fnn_from->divert || fnn_to->divert — a node is
    // "diverted" when it participates in any diversion on either side.
    let involved = |path: &str| {
        db.iter()
            .find(|e| e.original == path || e.divert_to == path)
    };
    let from_hit = involved(filename);
    let to_hit = involved(&divertto);

    if from_hit.is_some() || to_hit.is_some() {
        // "Leaving" iff the exact reciprocal diversion already exists.
        if let Some(e) = db.iter().find(|e| {
            e.original == filename && e.divert_to == divertto && e.package == opts.package
        }) {
            say(result, opts, format!("Leaving {}", uq(&e.describe())));
            return Ok(());
        }
        // clash: prefer the diversion involving `filename`.
        let culprit = from_hit.or(to_hit).unwrap();
        let current = describe_scoped(pkgname, filename, Some(&divertto));
        return Err(DivertFailure::error(format!(
            "{} clashes with {}",
            uq(&current),
            uq(&culprit.describe())
        )));
    }

    let entry = Diversion {
        divert_to: divertto.clone(),
        original: filename.to_string(),
        package: opts.package.clone(),
    };
    say(result, opts, format!("Adding {}", uq(&entry.describe())));

    // Real order: "Adding" → check_rename → divertdb_write → file_rename.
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
    let pkgname = opts.package.as_deref();
    let current = || diversion_current(match_any, pkgname, filename, opts.divert_to.as_deref());

    // Only a diversion where `filename` is the *original* counts —
    // being merely a divert-to target gives "No diversion".
    let Some(idx) = db.iter().position(|e| e.original == filename) else {
        say(
            result,
            opts,
            format!("No diversion {}, none removed.", uq(&current())),
        );
        return Ok(());
    };
    let e = db[idx].clone();

    // divert-to mismatch is reported before package mismatch.
    if let Some(dt) = &opts.divert_to {
        if *dt != e.divert_to {
            return Err(DivertFailure::error(format!(
                "mismatch on divert-to\n  when removing {}\n  found {}",
                uq(&current()),
                uq(&e.describe())
            )));
        }
    }
    if !match_any && e.package != opts.package {
        return Err(DivertFailure::error(format!(
            "mismatch on package\n  when removing {}\n  found {}",
            uq(&current()),
            uq(&e.describe())
        )));
    }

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
