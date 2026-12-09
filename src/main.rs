//! dpkg-divert CLI — SigmaOS implementation.

use sigmaos_dpkg_divert::{run, Command, DivertOptions};
use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> ! {
    eprintln!(
        "Usage: dpkg-divert [<option>…] <command>\n\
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
         \x20 --version                show the version."
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let mut o = DivertOptions::default();
    let mut file_set = false;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Attached-value options (--opt=value or --optvalue handled below).
        let (opt, inline_val) = match a.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (a, None),
        };
        let take_val = |i: &mut usize| -> String {
            if let Some(v) = &inline_val {
                return v.clone();
            }
            *i += 1;
            args.get(*i).cloned().unwrap_or_default()
        };
        match opt {
            "--help" | "-?" => usage(),
            "--version" => {
                println!("dpkg-divert (SigmaOS) 1.22");
                return ExitCode::SUCCESS;
            }
            "--add" => o.command = Command::Add,
            "--remove" => o.command = Command::Remove,
            "--list" => o.command = Command::List,
            "--listpackage" => o.command = Command::ListPackage,
            "--truename" => o.command = Command::Truename,
            "--package" => {
                o.package = Some(take_val(&mut i));
                o.match_any = false;
            }
            "--local" => {
                o.package = None;
                o.match_any = false;
            }
            "--divert" => o.divert_to = Some(take_val(&mut i)),
            "--rename" => {
                o.rename = true;
                o.no_rename = false;
            }
            "--no-rename" => {
                o.no_rename = true;
                o.rename = false;
            }
            "--admindir" => o.admindir = PathBuf::from(take_val(&mut i)),
            "--instdir" => o.instdir = Some(take_val(&mut i)),
            "--root" => {
                // --root resets the admin dir to <root>/var/lib/dpkg at the
                // point it is parsed (real parse-order semantics).
                let r = PathBuf::from(take_val(&mut i));
                o.admindir = r.join("var/lib/dpkg");
                o.instdir = Some(r.to_string_lossy().into_owned());
            }
            "--test" => o.test = true,
            "--quiet" => o.quiet = true,
            _ if a.starts_with('-') => {
                eprintln!("dpkg-divert: unknown option '{a}'");
                usage();
            }
            _ => {
                if !file_set {
                    o.file = a.to_string();
                    file_set = true;
                } else {
                    o.args.push(a.to_string());
                }
            }
        }
        i += 1;
    }

    // --list takes its glob as the file arg; all other commands require it
    // except bare --list/--truename edge cases handled in run().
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
            for w in &f.warnings {
                eprintln!("dpkg-divert: warning: {w}");
            }
            eprintln!("dpkg-divert: error: {}", f.message);
            ExitCode::from(2)
        }
    }
}
