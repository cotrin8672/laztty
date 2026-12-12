use super::*;

#[test]
fn ssh_profile_is_explicit_and_is_not_inherited_by_new_windows() {
    let profile = parse(&["--no-config", "--ssh", "lab-1.example"]).unwrap();
    assert_eq!(profile.command, ["ssh.exe", "lab-1.example"]);
    assert_eq!(
        profile.ssh_host.as_ref().map(SshHost::as_str),
        Some("lab-1.example"),
    );
    assert_eq!(profile.window_args, ["--no-config"]);
    let local = parse(&["--no-config"]).unwrap();
    assert_eq!(profile.default_command, local.command);
    for args in [
        &["ssh", "lab-1.example", "-v"][..],
        &["--", "ssh", "lab-1.example", "-v"],
    ] {
        let command = parse(args).unwrap();
        assert_eq!(command.command, ["ssh", "lab-1.example", "-v"]);
        assert_eq!(command.ssh_host, None);
    }
    for args in [
        &["--ssh"][..],
        &["--ssh="],
        &["--ssh=-o"],
        &["--ssh", "host with spaces"],
        &["--ssh", "user@host"],
        &["--ssh", "lab-1.example", "--", "pwsh"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn effective_options_round_trip_without_inheriting_cwd_or_child_arguments() {
    let cwd = std::env::current_dir().unwrap();
    let cwd = cwd.to_str().unwrap();
    let first = parse(&[
        "--font-size",
        "10",
        "--font-size=14",
        "--cwd",
        cwd,
        "--background=transparent",
        "--opacity",
        ".4",
        "--font",
        "日本語 font",
        "nu",
        "--help",
        "--font-size",
        "200",
    ])
    .unwrap();
    assert_eq!(first.command, ["nu", "--help", "--font-size", "200"]);
    assert!(
        !first
            .window_args
            .iter()
            .any(|arg| arg == "--cwd" || arg == "nu")
    );
    let mut inherited = first.window_args.clone();
    inherited.extend([
        "--cwd".into(),
        cwd.into(),
        "--".into(),
        "cmd.exe".into(),
        "/d".into(),
    ]);
    let next = Options::parse(inherited.into_iter()).unwrap().unwrap();
    assert_eq!(next.background, first.background);
    assert_eq!(next.opacity, first.opacity);
    assert_eq!(next.font, first.font);
    assert_eq!(next.font_size, 14.);
    assert_eq!(next.cwd, first.cwd);
    assert_eq!(next.command, ["cmd.exe", "/d"]);
    assert!(next.config_path.is_none());
}

#[test]
fn last_config_choice_wins_and_unknown_options_are_rejected() {
    let missing = "laztty-nonexistent-config-test.ts";
    assert!(
        parse(&["--config-file", missing, "--no-config"])
            .unwrap()
            .config_path
            .is_none()
    );
    assert!(parse(&["--config-file", missing]).is_err());
    assert!(parse(&["--unknown"]).is_err());
    assert_eq!(
        parse(&["--", "--unknown", "--help"]).unwrap().command,
        ["--unknown", "--help"]
    );
    assert!(parse(&["--font", "   "]).is_err());
    assert!(parse(&["--font-size", "inf"]).is_err());
    assert!(parse(&["--cwd", ""]).is_err());
    assert!(parse(&["--config-file", ""]).is_err());
    let first = parse(&["--font=--help"]).unwrap();
    let inherited = Options::parse(first.window_args.into_iter())
        .unwrap()
        .unwrap();
    assert_eq!(inherited.font.as_deref(), Some("--help"));
    let help = help();
    for flag in [
        "--cwd",
        "--config-file",
        "--background",
        "--help",
        "PROGRAM",
    ] {
        assert!(help.contains(flag), "{help}");
    }
}

#[test]
fn parses_kitty_graphics_opt_in_and_checks_the_storage_budget() {
    let file = tempfile::Builder::new().suffix(".lua").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    assert_eq!(parse(&[]).unwrap().kitty_graphics, Default::default());
    std::fs::write(
        path,
        "return {kitty_graphics = {allow_local_media = true, image_storage_mib = 128}}",
    )
    .unwrap();
    let options = parse(&["--config-file", path]).unwrap().kitty_graphics;
    assert_eq!(options.image_storage_mib, 128);
    assert!(options.for_local_pty(true).allow_local_media);
    assert!(!options.for_local_pty(false).allow_local_media);
    std::fs::write(path, "return {kitty_graphics = {image_storage_mib = 257}}").unwrap();
    let error = parse(&["--config-file", path]).err().unwrap();
    assert!(format!("{error:#}").contains("kitty_graphics.image_storage_mib"));
}

fn parse(args: &[&str]) -> Result<Options> {
    Options::parse(
        std::iter::once("--no-config".to_owned()).chain(args.iter().map(|s| (*s).to_owned())),
    )?
    .ok_or_else(|| anyhow::anyhow!("help requested"))
}

#[test]
fn opacity_and_argv_are_independent() {
    let options = parse(&["--opacity", ".4", "--", "nu", "--background", "other"]).unwrap();
    assert_eq!(options.background, Background::Transparent);
    assert_eq!(options.opacity, 0.4);
    assert_eq!(options.command, ["nu", "--background", "other"]);
    assert_eq!(
        parse(&["nu", "--opacity", "2"]).unwrap().command,
        ["nu", "--opacity", "2"]
    );
}

#[test]
fn validates_backdrop_settings() {
    assert!(parse(&["--opacity", "NaN"]).is_err());
    assert!(parse(&["--opacity", "2"]).is_err());
    assert!(parse(&["--background", "opaque", "--opacity", ".8"]).is_err());
    assert!(parse(&["--background"]).is_err());
    assert_eq!(
        parse(&["--background", "acrylic"]).unwrap().opacity,
        0.20_f32
    );
}

#[test]
fn separates_help_and_window_options_from_child_arguments() {
    assert!(
        Options::parse(["--help".into()].into_iter())
            .unwrap()
            .is_none()
    );
    let opts = parse(&[
        "--decorations",
        "resize",
        "--font",
        "UDEV Gothic 35NFLG",
        "--font-size",
        "11",
        "--",
        "nu",
        "--help",
    ])
    .unwrap();
    assert!(opts.resize_only);
    assert_eq!(opts.font.as_deref(), Some("UDEV Gothic 35NFLG"));
    assert_eq!(opts.font_size, 11.0);
    assert_eq!(opts.command, ["nu", "--help"]);
    assert!(parse(&["--font-size", "NaN"]).is_err());
    assert!(parse(&["--font-size", "0"]).is_err());
    assert!(parse(&["--decorations", "other"]).is_err());
}

#[test]
fn absent_user_file_loads_the_bundled_profile_and_no_config_bypasses_it() {
    let absent = std::path::absolute(format!(
        "target/missing-profile-{}/laztty.lua",
        std::process::id()
    ))
    .unwrap();
    assert!(!absent.exists());
    let load = |args: &[&str]| {
        Options::load_with_default_path(args.iter().map(|s| s.to_string()), Some(absent.clone()))
            .unwrap()
            .unwrap()
    };
    let normal = load(&[]);
    assert!(normal.start_maximized);
    assert_eq!(normal.initial_grid, (80, 25));
    assert_eq!(normal.blink_rate, 500);
    assert_eq!(normal.font.as_deref(), Some("UDEV Gothic 35NFLG"));
    let generic = load(&["--no-config"]);
    assert!(!generic.start_maximized);
    assert_eq!(generic.initial_grid, (100, 30));
    assert!(generic.font.is_none());
    assert!(
        generic
            .keys
            .lookup(u16::from(b'C'), Default::default())
            .is_none()
    );
}

#[test]
fn unavailable_bundled_acrylic_resolves_opaque_on_start_and_reload() {
    let mut options = Options::load_with_default_path(std::iter::empty(), None)
        .unwrap()
        .unwrap();
    let mut calls = Vec::new();
    options
        .apply_backdrop(Background::Opaque, |on| {
            calls.push(on);
            anyhow::bail!("unsupported DWM attribute")
        })
        .unwrap();
    assert_eq!(calls, [true, false]);
    assert_eq!(
        (options.background, options.opacity),
        (Background::Opaque, 1.)
    );
    options
        .apply_backdrop(Background::Opaque, |_| panic!("unchanged material"))
        .unwrap();
    let mut supported = Options::load_with_default_path(std::iter::empty(), None)
        .unwrap()
        .unwrap();
    supported
        .apply_backdrop(Background::Opaque, |on| {
            assert!(on);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        (supported.background, supported.opacity),
        (Background::Acrylic, 0.)
    );
}

#[test]
fn unavailable_explicit_acrylic_reports_the_dwm_error() {
    let mut options = parse(&["--background", "acrylic"]).unwrap();
    assert!(
        options
            .apply_backdrop(Background::Opaque, |_| anyhow::bail!(
                "unsupported DWM attribute"
            ))
            .is_err()
    );
}

#[test]
fn only_lua_is_discovered_and_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.lua");
    let ts = path.with_extension("ts");
    std::fs::write(&ts, "return { font_size=99 }").unwrap();
    let load = || {
        Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
            .unwrap()
            .unwrap()
    };
    let first = load();
    assert!(first.config_text.is_none());
    assert!(parse(&["--config-file", ts.to_str().unwrap()]).is_err());
    std::fs::write(&path, "return { font_size=19 }").unwrap();
    assert!(!first.config_is_unchanged());
    let options = load();
    assert_eq!(options.font_size, 19.);
    assert!(options.config_is_unchanged());
    assert_eq!(
        parse(&["--config-file", path.to_str().unwrap(), "--font-size", "14"])
            .unwrap()
            .font_size,
        14.
    );
}

#[test]
fn read_config_source_and_reload_with_source_match_disk_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.lua");
    let missing_default = Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(missing_default.read_config_source().unwrap(), None);

    std::fs::write(&path, "return { font_size=21 }").unwrap();
    let source = missing_default.read_config_source().unwrap();
    assert_eq!(source.as_deref(), Some("return { font_size=21 }"));
    let reloaded = missing_default.reload_with_source(source).unwrap();
    assert_eq!(reloaded.font_size, 21.);
    assert!(reloaded.config_is_unchanged());

    let explicit = parse(&["--config-file", path.to_str().unwrap()]).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(explicit.read_config_source().is_err());
}
