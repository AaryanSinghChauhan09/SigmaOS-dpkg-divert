use sigmaos_dpkg_divert::*;
use std::fs;
use std::path::PathBuf;

fn sandbox(tag: &str) -> (PathBuf, DivertOptions) {
    let dir = std::env::temp_dir().join(format!("dv-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("adm")).unwrap();
    fs::create_dir_all(dir.join("inst")).unwrap();
    let o = DivertOptions {
        admindir: dir.join("adm"),
        instdir: Some(dir.join("inst").to_string_lossy().into_owned()),
        no_rename: true, // silence the default-change warning in tests
        ..Default::default()
    };
    (dir, o)
}

#[test]
fn arrange_empty_db_act_add_list_assert_roundtrip() {
    let (dir, mut o) = sandbox("t1");
    o.command = Command::Add;
    o.file = "/etc/foo.conf".into();
    let r = run(&o).unwrap();
    // Quote style is locale-dependent (“…” UTF-8, '…' otherwise).
    assert!(r.messages[0].contains("Adding"));
    assert!(r.messages[0].contains("local diversion of /etc/foo.conf"));

    let db = load_db(&o.admindir).unwrap();
    assert_eq!(db.len(), 1);
    assert_eq!(db[0].original, "/etc/foo.conf");
    assert_eq!(db[0].divert_to, "/etc/foo.conf.distrib");
    assert_eq!(db[0].package, None);

    // DB on disk: original, divert-to, ':' lines.
    let raw = fs::read_to_string(dir.join("adm/diversions")).unwrap();
    assert_eq!(raw, "/etc/foo.conf\n/etc/foo.conf.distrib\n:\n");

    o.command = Command::List;
    o.file = String::new();
    let r = run(&o).unwrap();
    assert_eq!(
        r.messages,
        vec!["local diversion of /etc/foo.conf to /etc/foo.conf.distrib"]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_diversion_act_remove_assert_db_update() {
    let (dir, mut o) = sandbox("t2");
    o.file = "/etc/x".into();
    o.package = Some("pkg1".into());
    run(&o).unwrap();

    let db = load_db(&o.admindir).unwrap();
    assert_eq!(db[0].package.as_deref(), Some("pkg1"));

    // Wrong scope remove → mismatch error (package implies scoped match).
    o.command = Command::Remove;
    o.match_any = false;
    o.package = Some("other".into());
    let err = run(&o).unwrap_err();
    assert!(err.message.contains("mismatch on package"));

    // Correct scope remove.
    o.package = Some("pkg1".into());
    let r = run(&o).unwrap();
    assert!(r.messages[0].contains("Removing"));
    assert!(r.messages[0].contains("diversion of /etc/x"));
    assert!(load_db(&o.admindir).unwrap().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_clash_act_add_assert_error() {
    let (dir, mut o) = sandbox("t3");
    o.file = "/etc/c".into();
    run(&o).unwrap();
    o.divert_to = Some("/etc/c.mine".into());
    let err = run(&o).unwrap_err();
    assert!(err.message.contains("clashes with"));
    // DB unchanged.
    assert_eq!(load_db(&o.admindir).unwrap().len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_rename_act_verify_files_move() {
    let (dir, mut o) = sandbox("t4");
    let f = dir.join("inst/etc/mv");
    fs::create_dir_all(f.parent().unwrap()).unwrap();
    fs::write(&f, b"data").unwrap();
    o.file = "/etc/mv".into();
    o.rename = true;
    o.no_rename = false;
    run(&o).unwrap();
    assert!(!f.exists());
    assert!(dir.join("inst/etc/mv.distrib").exists());

    o.command = Command::Remove;
    run(&o).unwrap();
    assert!(f.exists());
    assert!(!dir.join("inst/etc/mv.distrib").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_queries_act_assert_truename_listpackage() {
    let (dir, mut o) = sandbox("t5");
    o.file = "/etc/q".into();
    run(&o).unwrap();

    o.command = Command::Truename;
    let r = run(&o).unwrap();
    assert_eq!(r.messages, vec!["/etc/q.distrib"]);

    o.file = "/etc/other".into();
    let r = run(&o).unwrap();
    assert_eq!(r.messages, vec!["/etc/other"]);

    o.file = "/etc/q".into();
    o.command = Command::ListPackage;
    let r = run(&o).unwrap();
    assert_eq!(r.messages, vec!["LOCAL"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_glob_act_list_assert_pattern_filter() {
    let (dir, mut o) = sandbox("t6");
    for f in ["/etc/alpha", "/etc/beta", "/usr/gamma"] {
        o.file = f.into();
        run(&o).unwrap();
    }
    o.command = Command::List;
    o.file = "/etc/*".into();
    let r = run(&o).unwrap();
    assert_eq!(r.messages.len(), 2);
    assert!(r.messages.iter().all(|m| m.contains("/etc/")));
    let _ = fs::remove_dir_all(&dir);
}
