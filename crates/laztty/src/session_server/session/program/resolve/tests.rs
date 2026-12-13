use super::*;
use crate::session_server::persistence::VerificationSummary;
use std::fs;

fn copy_exe(path: &Path) {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    fs::copy(system.join("System32/whoami.exe"), path).unwrap();
}

fn fixture(root: &Path) -> (Lookup, ProgramRule) {
    let image = root.join("tool.exe");
    copy_exe(&image);
    let cwd = root.join("project");
    fs::create_dir(&cwd).unwrap();
    let record = Resume {
        record_id: "a".repeat(32),
        confirm: false,
        argv: vec![
            "tool".into(),
            "resume".into(),
            "bdfeb268-1882-4c41-a433-3bb3acbce627".into(),
        ],
        cwd: None,
        cwd_source: CwdSource::Default,
        owner_kind: OwnerKind::Root,
        reported_at: 1,
        exit_state: ExitState::Running,
        verification_summary: VerificationSummary {
            image: image.clone(),
            relationship: Relationship::Root,
        },
    };
    let lookup = Lookup {
        record: Arc::new(record),
        saved: cwd,
        default: root.to_owned(),
        path: Some(root.to_str().unwrap().into()),
    };
    let rule = ProgramRule {
        image: image.to_str().unwrap().into(),
        cwd_under: root.to_str().unwrap().into(),
        args: vec![
            ProgramArgument::Literal("resume".into()),
            ProgramArgument::Uuid,
        ],
    };
    (lookup, rule)
}

#[test]
fn shell_image_requires_a_supported_interactive_command_and_an_explicit_search_directory() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pwsh.exe");
    copy_exe(&path);
    let absolute = path.to_str().unwrap().to_owned();
    let shell = ShellImage::configured(&[absolute.clone(), "-NoProfile".into()], None).unwrap();
    assert!(shell.matches(&path));
    assert!(ShellImage::configured(&[absolute, "-Command".into()], None).is_none());
    assert!(ShellImage::configured(&["pwsh".into()], Some(";.;relative")).is_none());
    assert!(ShellImage::configured(&["pwsh".into()], None).is_none());
}

#[test]
fn bare_name_uses_only_the_supplied_absolute_path_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, rule) = fixture(tmp.path());
    let alternate = lookup.saved.join("tool.exe");
    copy_exe(&alternate);
    let first = lookup.resolve();
    assert_eq!(first.image, canonical(Path::new(&rule.image)));
    assert!(first.unchanged(&lookup));
    lookup.path = Some(format!(
        ";.;relative;{};{}",
        lookup.saved.display(),
        tmp.path().display()
    ));
    assert_eq!(lookup.resolve().image, canonical(&alternate));
    assert!(!first.unchanged(&lookup));
    assert!(
        !lookup
            .resolve()
            .allowed(&lookup, std::slice::from_ref(&rule))
    );
    lookup.path = Some(";.;relative".into());
    assert!(lookup.resolve().image.is_none());
    lookup.path = None;
    Arc::make_mut(&mut lookup.record).argv[0] = rule.image;
    assert!(lookup.resolve().image.is_some());
    lookup.path = Some(tmp.path().display().to_string());
    fs::write(tmp.path().join("fake.exe"), "not a binary").unwrap();
    for invalid in [
        "",
        "tool.",
        "tool.cmd",
        "tool.ps1",
        "fake.exe",
        r".\tool.exe",
        "C:tool.exe",
        r"\\server\share\tool.exe",
    ] {
        Arc::make_mut(&mut lookup.record).argv[0] = invalid.into();
        let rejected = lookup.resolve();
        assert!(
            rejected.image.is_none() && rejected.reason.is_some(),
            "{invalid}"
        );
    }
}

#[test]
fn reported_directory_never_falls_back_and_other_sources_do() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, _) = fixture(tmp.path());
    let saved = directory(&lookup.saved).unwrap();
    let record = Arc::make_mut(&mut lookup.record);
    record.cwd_source = CwdSource::Reported;
    record.cwd = Some(tmp.path().join("gone"));
    let missing = lookup.resolve();
    assert!(missing.image.is_none() && !missing.unchanged(&lookup));
    Arc::make_mut(&mut lookup.record).cwd_source = CwdSource::Owner;
    assert_eq!(lookup.resolve().cwd, saved);
    fs::remove_dir(&saved).unwrap();
    assert_eq!(lookup.resolve().cwd, directory(tmp.path()).unwrap());
}

#[test]
fn rechecks_file_and_directory_identity_even_at_the_same_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (lookup, rule) = fixture(tmp.path());
    let before = lookup.resolve();
    assert!(before.unchanged(&lookup));
    assert!(fs::rename(&rule.image, tmp.path().join("old.exe")).is_err());
    assert!(
        fs::OpenOptions::new()
            .write(true)
            .open(&rule.image)
            .is_err()
    );
    drop(before);
    fs::rename(&rule.image, tmp.path().join("old.exe")).unwrap();
    copy_exe(Path::new(&rule.image));
    let replaced = lookup.resolve();
    assert!(replaced.unchanged(&lookup));
    fs::rename(&lookup.saved, tmp.path().join("old-project")).unwrap();
    fs::create_dir(&lookup.saved).unwrap();
    assert!(!replaced.unchanged(&lookup));
}

#[test]
fn automatic_resume_requires_matching_evidence_boundary_and_exact_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut lookup, mut rule) = fixture(tmp.path());
    let allowed = |lookup: &Lookup, rule: &ProgramRule| {
        lookup.resolve().allowed(lookup, std::slice::from_ref(rule))
    };
    assert!(allowed(&lookup, &rule));
    let sibling = tmp.path().join("proj");
    fs::create_dir(&sibling).unwrap();
    rule.cwd_under = sibling.to_str().unwrap().into();
    assert!(!allowed(&lookup, &rule));
    rule.cwd_under = lookup.saved.to_str().unwrap().into();
    assert!(allowed(&lookup, &rule));
    let record = Arc::make_mut(&mut lookup.record);
    record.owner_kind = OwnerKind::Job;
    record.verification_summary.relationship = Relationship::DirectShellChild;
    assert!(allowed(&lookup, &rule));
    for change in [
        (|r: &mut Resume| r.confirm = true) as fn(&mut Resume),
        |r| r.exit_state = ExitState::ExitPending,
        |r| r.verification_summary.relationship = Relationship::Other,
        |r| r.verification_summary.image = PathBuf::from("tool.exe"),
        |r| r.argv.push("--extra".into()),
        |r| r.argv.swap(1, 2),
        |r| r.argv[2] = "invalid".into(),
        |r| r.argv[2] = "a".repeat(32),
    ] {
        let mut changed = lookup.clone();
        change(Arc::make_mut(&mut changed.record));
        assert!(!allowed(&changed, &rule));
    }
}
