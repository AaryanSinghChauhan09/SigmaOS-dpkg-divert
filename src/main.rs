// SPDX-License-Identifier: GPL-3.0-or-later
//! dpkg-divert CLI — SigmaOS implementation.
//!
//! Implements `dpkg_options_parse` + `divert_main` dispatch: option table
//! order, `--opt=value` matching, conflicting actions, parse-order
//! --instdir/--root admin-dir resets, and structured error/warning/exit codes.

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use sigmaos_dpkg_divert::{canonicalize, dq, normalize_dir, run, Command, DivertOptions, FailKind};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "Usage: dpkg-divert [<option>…] <command>\n\
\n\
Commands:\n\
\x20 [--add] <file>           add a diversion.\n\
\x20 --remove <file>          remove the diversion.\n\
\x20 --list [<glob-pattern>]  show file diversions.\n\
\x20 --listpackage <file>     show what package diverts the file.\n\
\x20 --truename <file>        return the diverted file.\n\
\n\
Options:\n\
\x20 --package <package>      name of the package whose copy of <file> will not\n\
\x20                            be diverted.\n\
\x20 --local                  all packages' versions are diverted.\n\
\x20 --divert <divert-to>     the name used by other packages' versions.\n\
\x20 --rename                 actually move the file aside (or back).\n\
\x20 --no-rename              do not move the file aside (or back) (default).\n\
\x20 --admindir <directory>   set the directory with the diversions file.\n\
\x20 --instdir <directory>    set the root directory, but not the admin dir.\n\
\x20 --root <directory>       set the directory of the root filesystem.\n\
\x20 --test                   don't do anything, just demonstrate.\n\
\x20 --quiet                  quiet operation, minimal output.\n\
\x20 --help                   show this help message.\n\
\x20 --version                show the version.\n\
\n\
When adding, default is --local and --divert <original>.distrib.\n\
When removing, --package or --local and --divert must match if specified.\n\
Package preinst/postrm scripts should always specify --package and --divert.\n";

const VERSION: &str = "Debian dpkg-divert version 1.22.6 (amd64).\n\
This is free software; see the GNU General Public License version 2 or\n\
later for copying conditions. There is NO warranty.\n";

const HELP_HINT: &str = "Use --help for help about diverting files.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Add,
    Remove,
    List,
    ListPackage,
    Truename,
    Help,
    Version,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Add => "add",
            Action::Remove => "remove",
            Action::List => "list",
            Action::ListPackage => "listpackage",
            Action::Truename => "truename",
            Action::Help => "help",
            Action::Version => "version",
        }
    }
    fn short(self) -> Option<char> {
        match self {
            Action::Help => Some('?'),
            _ => None,
        }
    }
}

/// Non-action cmdinfo entries, in `cmdinfos[]` table order. The parser
/// tries each `olong` in order; because the `=`-separator form requires
/// the full name, order only matters for exact/prefix edge cases.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Opt {
    Admindir,
    Instdir,
    Root,
    Divert,
    Package,
    Local,
    Quiet,
    Rename,
    NoRename,
    Test,
}

impl Opt {
    fn olong(self) -> &'static str {
        match self {
            Opt::Admindir => "admindir",
            Opt::Instdir => "instdir",
            Opt::Root => "root",
            Opt::Divert => "divert",
            Opt::Package => "package",
            Opt::Local => "local",
            Opt::Quiet => "quiet",
            Opt::Rename => "rename",
            Opt::NoRename => "no-rename",
            Opt::Test => "test",
        }
    }
    fn takes_value(self) -> bool {
        matches!(
            self,
            Opt::Admindir | Opt::Instdir | Opt::Root | Opt::Divert | Opt::Package
        )
    }
}

/// One cmdinfo row: either an action or a plain option.
#[derive(Clone, Copy)]
enum Cmd {
    Act(Action),
    Opt(Opt),
}

const CMDINFOS: &[Cmd] = &[
    Cmd::Act(Action::Add),
    Cmd::Act(Action::Remove),
    Cmd::Act(Action::List),
    Cmd::Act(Action::ListPackage),
    Cmd::Act(Action::Truename),
    Cmd::Act(Action::Help),
    Cmd::Act(Action::Version),
    Cmd::Opt(Opt::Admindir),
    Cmd::Opt(Opt::Instdir),
    Cmd::Opt(Opt::Root),
    Cmd::Opt(Opt::Divert),
    Cmd::Opt(Opt::Package),
    Cmd::Opt(Opt::Local),
    Cmd::Opt(Opt::Quiet),
    Cmd::Opt(Opt::Rename),
    Cmd::Opt(Opt::NoRename),
    Cmd::Opt(Opt::Test),
];

fn cmd_olong(c: Cmd) -> &'static str {
    match c {
        Cmd::Act(a) => a.name(),
        Cmd::Opt(o) => o.olong(),
    }
}

fn cmd_takes_value(c: Cmd) -> bool {
    match c {
        Cmd::Act(_) => false,
        Cmd::Opt(o) => o.takes_value(),
    }
}

fn cmd_short(c: Cmd) -> Option<char> {
    match c {
        Cmd::Act(a) => a.short(),
        Cmd::Opt(_) => None,
    }
}

/// `badusage()`: "error: MSG\n\nUse --help …" on stderr, exit 2.
fn badusage(msg: String) -> ! {
    eprintln!("dpkg-divert: error: {msg}\n\n{HELP_HINT}");
    std::process::exit(2);
}

struct Parser {
    action: Option<Action>,
    pkgname: Option<String>,
    /// opt_pkgname_match_any — cleared by --package/--local/env.
    match_any: bool,
    divertto: Option<String>,
    verbose: i32,
    test: bool,
    /// opt_rename: -1 unset, 0 --no-rename, 1 --rename.
    rename: i32,
    /// Explicit admin dir (from --admindir or --root), parse-order.
    db_dir: Option<String>,
    /// Explicit fsys root (from --instdir or --root), parse-order.
    fsys: Option<String>,
}

impl Parser {
    fn new() -> Self {
        Self {
            action: None,
            pkgname: None,
            match_any: true,
            divertto: None,
            verbose: 1,
            test: false,
            rename: -1,
            db_dir: None,
            fsys: None,
        }
    }

    /// `setaction()`: conflicting actions are a badusage; the message
    /// lists the NEW action first, then the previous one, with oshort
    /// rendered as '\b' when unset.
    fn set_action(&mut self, a: Action) {
        if let Some(prev) = self.action {
            let sc = |c: Option<char>| c.unwrap_or('\u{8}');
            badusage(format!(
                "conflicting actions -{} (--{}) and -{} (--{})",
                sc(a.short()),
                a.name(),
                sc(prev.short()),
                prev.name()
            ));
        }
        self.action = Some(a);
    }

    /// `set_package()`: --package <name> or --local (value=None).
    fn set_package(&mut self, value: Option<&str>) {
        self.match_any = false;
        self.pkgname = value.map(str::to_string);
        if let Some(p) = &self.pkgname {
            if p.contains('\n') {
                badusage("package may not contain newlines".into());
            }
        }
    }

    /// `set_divertto()`: parse-time validation of --divert.
    fn set_divertto(&mut self, value: &str) {
        self.divertto = Some(value.to_string());
        if !value.starts_with('/') {
            badusage(format!("filename {} is not absolute", dq(value)));
        }
        if value.contains('\n') {
            badusage("divert-to may not contain newlines".into());
        }
    }

    /// `dpkg_db_get_dir()` default: $DPKG_ADMINDIR else
    /// <fsys>/var/lib/dpkg where fsys is the *current* root.
    fn default_db_dir(fsys: Option<&str>) -> String {
        if let Ok(v) = std::env::var("DPKG_ADMINDIR") {
            return canonicalize(&v);
        }
        let f = match fsys {
            Some(d) => normalize_dir(d),
            None => match std::env::var("DPKG_ROOT") {
                Ok(v) if !v.is_empty() => normalize_dir(&v),
                _ => String::new(),
            },
        };
        format!("{f}/var/lib/dpkg")
    }

    /// `set_instdir()`: initialize the db dir first if unset, then set
    /// the fsys root.
    fn set_instdir(&mut self, value: &str) {
        if self.db_dir.is_none() {
            self.db_dir = Some(Self::default_db_dir(self.fsys.as_deref()));
        }
        self.fsys = Some(value.to_string());
    }

    /// `set_admindir()`.
    fn set_admindir(&mut self, value: &str) {
        self.db_dir = Some(canonicalize(value));
    }

    /// `set_root()`: set fsys root, then reset db dir to
    /// <root>/var/lib/dpkg.
    fn set_root(&mut self, value: &str) {
        self.fsys = Some(value.to_string());
        self.db_dir = Some(format!("{}/var/lib/dpkg", normalize_dir(value)));
    }

    fn apply(&mut self, c: Cmd, value: Option<&str>) {
        match c {
            Cmd::Act(a) => {
                if value.is_some() {
                    badusage(format!("--{} option does not take a value", a.name()));
                }
                self.set_action(a);
            }
            Cmd::Opt(o) => {
                if o.takes_value() {
                    let v = value.unwrap(); // caller guarantees
                    match o {
                        Opt::Admindir => self.set_admindir(v),
                        Opt::Instdir => self.set_instdir(v),
                        Opt::Root => self.set_root(v),
                        Opt::Divert => self.set_divertto(v),
                        Opt::Package => self.set_package(Some(v)),
                        _ => unreachable!(),
                    }
                } else {
                    if value.is_some() {
                        badusage(format!("--{} option does not take a value", o.olong()));
                    }
                    match o {
                        Opt::Local => self.set_package(None),
                        Opt::Quiet => self.verbose = 0,
                        Opt::Rename => self.rename = 1,
                        Opt::NoRename => self.rename = 0,
                        Opt::Test => self.test = true,
                        _ => unreachable!(),
                    }
                }
            }
        }
    }
}

/// `dpkg_options_parse`: consumes argv, returns positionals.
fn parse_args(args: &[String]) -> (Parser, Vec<String>) {
    let mut p = Parser::new();
    let mut i = 0;
    // Index where positional args start: the first non-option arg, the
    // arg after "--", or args.len() when options ran to the end.
    let mut pos_start = args.len();
    while i < args.len() {
        let arg = &args[i];
        // Option parsing stops at "--" or the first non-option arg;
        // everything after is positional.
        if arg == "--" {
            pos_start = i + 1;
            break;
        }
        if !(arg.starts_with('-') && arg.len() > 1) {
            pos_start = i;
            break;
        }
        i += 1;
        if let Some(long) = arg.strip_prefix("--") {
            // Long option: exact match or `name=value` (the separator
            // must be '=' for all takesvalue != 2 cmdinfos here).
            let mut found: Option<(Cmd, Option<&str>)> = None;
            for &c in CMDINFOS {
                let name = cmd_olong(c);
                if long == name {
                    found = Some((c, None));
                    break;
                }
                let l = name.len();
                if long.len() > l
                    && long.as_bytes()[..l] == *name.as_bytes()
                    && long.as_bytes()[l] == b'='
                {
                    found = Some((c, Some(&long[l + 1..])));
                    break;
                }
            }
            let Some((c, inline)) = found else {
                badusage(format!("unknown option --{long}"));
            };
            if cmd_takes_value(c) {
                let value: String = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        if i >= args.len() {
                            badusage(format!("--{} option takes a value", cmd_olong(c)));
                        }
                        let v = args[i].clone();
                        i += 1;
                        v
                    }
                };
                p.apply(c, Some(&value));
            } else {
                if inline.is_some() {
                    badusage(format!("--{} option does not take a value", cmd_olong(c)));
                }
                p.apply(c, None);
            }
            continue;
        }
        // Short option cluster: only '?' is defined.
        let cluster = &arg[1..];
        for ch in cluster.chars() {
            let mut hit = None;
            for &c in CMDINFOS {
                if cmd_short(c) == Some(ch) {
                    hit = Some(c);
                    break;
                }
            }
            let Some(c) = hit else {
                badusage(format!("unknown option -{ch}"));
            };
            // No short option takes a value in this tool.
            if cmd_takes_value(c) {
                unreachable!()
            }
            p.apply(c, None);
        }
    }
    let positionals: Vec<String> = args[pos_start..].to_vec();
    (p, positionals)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut p, positionals) = parse_args(&args);

    // DPKG_MAINTSCRIPT_PACKAGE scopes the diversion when no explicit
    // --package/--local was given (opt_pkgname_match_any still true).
    if p.match_any {
        if let Ok(env_pkg) = std::env::var("DPKG_MAINTSCRIPT_PACKAGE") {
            if !env_pkg.is_empty() {
                p.set_package(Some(&env_pkg));
            }
        }
    }

    let action = p.action.unwrap_or(Action::Add);
    match action {
        Action::Help => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Action::Version => {
            print!("{VERSION}");
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    // Final admin dir: explicit (--admindir/--root/--instdir-init) wins;
    // otherwise $DPKG_ADMINDIR else <fsys>/var/lib/dpkg.
    let admindir = p
        .db_dir
        .clone()
        .unwrap_or_else(|| Parser::default_db_dir(p.fsys.as_deref()));

    let command = match action {
        Action::Add => Command::Add,
        Action::Remove => Command::Remove,
        Action::List => Command::List,
        Action::ListPackage => Command::ListPackage,
        Action::Truename => Command::Truename,
        _ => unreachable!(),
    };

    let o = DivertOptions {
        command,
        file: positionals.first().cloned().unwrap_or_default(),
        args: positionals,
        package: p.pkgname,
        match_any: p.match_any,
        divert_to: p.divertto,
        rename: p.rename == 1,
        no_rename: p.rename == 0,
        admindir: PathBuf::from(admindir),
        instdir: p.fsys,
        test: p.test,
        quiet: p.verbose == 0,
    };

    match run(&o) {
        Ok(res) => {
            for w in &res.warnings {
                eprintln!("dpkg-divert: warning: {w}");
            }
            for m in &res.messages {
                println!("{m}");
            }
            ExitCode::SUCCESS
        }
        Err(f) => {
            for m in &f.messages {
                println!("{m}");
            }
            for w in &f.warnings {
                eprintln!("dpkg-divert: warning: {w}");
            }
            match f.kind {
                FailKind::Usage => {
                    eprintln!("dpkg-divert: error: {}\n\n{HELP_HINT}", f.message);
                }
                FailKind::Error => {
                    eprintln!("dpkg-divert: error: {}", f.message);
                }
                FailKind::Abort => {
                    eprintln!(
                        "dpkg-divert: unrecoverable fatal error, aborting:\n {}",
                        f.message
                    );
                }
            }
            ExitCode::from(2)
        }
    }
}
