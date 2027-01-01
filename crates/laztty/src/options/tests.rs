use super::*;

fn ts(body: &str) -> String {
    format!("import {{ config }} from \"laztty\";\n{body}\n")
}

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
fn program_resume_requires_an_explicit_supported_mode() {
    assert!(!parse(&[]).unwrap().program_resume);
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    for setting in [
        "{}",
        "true",
        "\"AUTO\"",
        "[\"ask\"]",
        "{mode:\"ASK\"}",
        "{mode:\"allowlist\"}",
        "{mode:\"off\", rules:[]}",
        "{mode:\"allowlist\",rules:[{executable:\"x.exe\",args:[],cwdUnder:\"C:/work\"}]}",
        "{mode:\"allowlist\",rules:[{executable:\"C:/x.exe\",args:[{type:\"any\"}],cwdUnder:\"C:/work\"}]}",
        "{mode:\"allowlist\",rules:[{executable:\"C:/x.exe\",args:[{type:\"uuid\",extra:true}],cwdUnder:\"C:/work\"}]}",
        "{mode:\"ask\",extra:true}",
        "{mode:true}",
    ] {
        std::fs::write(
            path,
            ts(&format!("config({{ shell: {{ resume: {setting} }} }});")),
        )
        .unwrap();
        assert!(parse(&["--config-file", path]).is_err(), "{setting}");
    }
}

#[test]
fn resume_auto_reaches_the_launch_options_only_with_resume_enabled() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    for (setting, enabled, auto) in [
        ("\"off\"", false, false),
        ("\"ask\"", true, false),
        ("\"auto\"", true, true),
        ("() => \"auto\"", true, false),
    ] {
        std::fs::write(
            path,
            ts(&format!("config({{ shell: {{ resume: {setting} }} }});")),
        )
        .unwrap();
        let opts = parse(&["--config-file", path]).unwrap();
        assert_eq!(
            (opts.program_resume, opts.resume_auto),
            (enabled, auto),
            "{setting}"
        );
    }
}

#[test]
fn parses_kitty_graphics_opt_in_and_checks_the_storage_budget() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    assert_eq!(parse(&[]).unwrap().kitty_graphics, Default::default());
    std::fs::write(
        path,
        ts("config({ images: { allowLocalMedia: true, storageMiB: 128 } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", path]).unwrap().kitty_graphics;
    assert_eq!(options.image_storage_mib, 128);
    assert!(options.for_local_pty(true).allow_local_media);
    assert!(!options.for_local_pty(false).allow_local_media);
    std::fs::write(path, ts("config({ images: { storageMiB: 257 } });")).unwrap();
    let error = parse(&["--config-file", path]).err().unwrap();
    assert!(format!("{error:#}").contains("images.storageMiB"));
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
    assert_eq!(options.background, Background::Acrylic);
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
    let transparent = parse(&["--background", "transparent"]).unwrap();
    assert_eq!(
        (transparent.background, transparent.opacity),
        (Background::Transparent, 0.)
    );
    assert_eq!(parse(&["--background", "acrylic"]).unwrap().opacity, 0.);
}

#[test]
fn lua_and_cli_agree_at_opacity_limits() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    for (value, expected) in [
        (0.0_f32.next_down(), None),
        (0., Some(0.)),
        (1., Some(1.)),
        (1.0_f32.next_up(), None),
    ] {
        std::fs::write(
            path,
            ts(&format!("config({{ window: {{ opacity: {value:e} }} }});")),
        )
        .unwrap();
        for result in [
            parse(&["--config-file", path]),
            parse(&[&format!("--opacity={value:e}")]),
        ] {
            assert_eq!(result.ok().map(|opts| opts.opacity), expected, "{value:e}");
        }
    }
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
fn same_defaults_with_missing_empty_or_disabled_lua() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    let load = |args: &[&str]| {
        Options::load_with_default_path(args.iter().map(|s| s.to_string()), Some(path.clone()))
            .unwrap()
            .unwrap()
    };
    let missing = load(&[]);
    std::fs::write(&path, "").unwrap();
    let empty = load(&[]);
    std::fs::write(&path, "\u{feff} \r\n").unwrap();
    let whitespace = load(&[]);
    std::fs::write(&path, ts("config({});")).unwrap();
    let table = load(&["--config-file", path.to_str().unwrap()]);
    std::fs::write(&path, "throw new Error(\"must not evaluate\");").unwrap();
    let disabled = load(&["--no-config"]);
    assert!(disabled.config_path.is_none());
    assert_eq!(missing.config_path.as_deref(), Some(path.as_path()));
    for options in [&missing, &empty, &whitespace, &table, &disabled] {
        assert_eq!(options.command, missing.default_command);
        assert_eq!(options.default_command, missing.default_command);
        assert_eq!(options.background, Background::Acrylic);
        assert_eq!(options.opacity, 0.);
        assert_eq!(options.backdrop_toggle_opacity, 0.7);
        assert!(options.start_maximized && options.resize_only && options.synthetic_bold);
        assert!(!options.report_unmodified_auxiliary_buttons && !options.program_resume);
        assert_eq!(options.initial_grid, (80, 25));
        assert_eq!(options.blink_rate, 500);
        assert_eq!(
            options.cursor_style.terminal(),
            missing.cursor_style.terminal()
        );
        assert_eq!(options.font.as_deref(), Some("UDEV Gothic 35NFLG"));
        assert_eq!(options.font_size, 11.);
        assert_eq!(options.font_zoom_factor, 1.1);
        assert_eq!(
            options.color_output,
            laztty_terminal_api::ColorOutput::Always
        );
        assert!(options.palette == missing.palette);
        assert_eq!(options.status_line, missing.status_line);
        assert_eq!(options.clipboard_read, missing.clipboard_read);
        assert_eq!(options.kitty_graphics, missing.kitty_graphics);
        assert!(!options.resume_auto && options.launch_menu.is_empty());
        let events = options.shell_handlers.filter();
        assert!(events.user_vars.is_empty() && !events.command_finished);
        assert!(
            options
                .keys
                .lookup(u16::from(b'C'), Default::default())
                .is_none()
        );
    }
    // Without a theme the built-in pair follows the Windows app mode.
    assert_eq!(missing.theme, config::ThemeChoice::default());
    assert_eq!(missing.appearance, crate::options::system_appearance());
    assert!(missing.palette == missing.theme.theme(missing.appearance).palette());
}

#[test]
fn spread_theme_override_keeps_the_other_built_in_colors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    std::fs::write(
        &path,
        ts("import { lazttyDark } from \"laztty/themes\";\nconfig({ theme: { ...lazttyDark, split: \"#a0b0c0\" } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", path.to_str().unwrap()]).unwrap();
    let mut expected = config::LAZTTY_DARK.palette();
    expected.split = Some(config::parse_rgb("#a0b0c0").unwrap());
    assert!(options.palette == expected);
}

#[test]
fn nu_fallback_is_applied_to_configured_shell_not_arbitrary_commands() {
    let system = vec![std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())];
    for exe in ["nu", "NU.EXE"] {
        let configured = vec![exe.to_owned(), "-n".into()];
        assert_eq!(default_command(configured.clone(), || true), configured);
        assert_eq!(default_command(configured, || false), system);
    }
    let other = vec!["pwsh".into(), "-NoLogo".into()];
    assert_eq!(default_command(other.clone(), || panic!("not Nu")), other);
}

#[test]
fn unavailable_acrylic_resolves_opaque_for_all_config_sources() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    std::fs::write(
        &path,
        ts("config({ window: { backdrop: \"acrylic\", opacity: 0.4 } });"),
    )
    .unwrap();
    for mut options in [
        Options::load_with_default_path(std::iter::empty(), None)
            .unwrap()
            .unwrap(),
        parse(&["--config-file", path.to_str().unwrap()]).unwrap(),
        parse(&["--background", "acrylic"]).unwrap(),
    ] {
        let mut calls = Vec::new();
        options
            .apply_backdrop(Background::Opaque, |on| {
                calls.push(on);
                anyhow::bail!("unavailable DWM attribute")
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
    }
    let mut supported = parse(&[]).unwrap();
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
    let mut opaque = parse(&["--background", "opaque"]).unwrap();
    assert!(
        opaque
            .apply_backdrop(Background::Acrylic, |_on| anyhow::bail!("disable failed"))
            .is_err()
    );
}

#[test]
fn only_typescript_is_discovered_and_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    let tsx = path.with_extension("tsx");
    let js = path.with_extension("js");
    std::fs::write(&js, ts("config({ font: { size: 77 } });")).unwrap();
    let js_default = Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(js_default.font_size, 11.);
    assert!(js_default.config_text.is_none());
    assert!(parse(&["--config-file", js.to_str().unwrap()]).is_err());
    std::fs::write(&tsx, ts("config({ font: { size: 99 } });")).unwrap();
    let load = || {
        Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
            .unwrap()
            .unwrap()
    };
    let first = load();
    assert_eq!(first.font_size, 99.);
    assert!(first.config_text.is_some());
    assert!(parse(&["--config-file", tsx.to_str().unwrap()]).is_ok());
    std::fs::write(&tsx, ts("config({ font: { size: 98 } });")).unwrap();
    assert!(!first.config_is_unchanged());
    let tsx_reloaded = load();
    assert_eq!(tsx_reloaded.font_size, 98.);
    assert!(tsx_reloaded.config_is_unchanged());
    std::fs::write(&path, ts("config({ font: { size: 19 } });")).unwrap();
    let options = load();
    assert_eq!(options.font_size, 19.);
    assert!(options.config_is_unchanged());
    std::fs::write(&path, ts("config({ font: { size: 20 } });")).unwrap();
    assert!(!options.config_is_unchanged());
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
    let path = dir.path().join("laztty.ts");
    let missing_default = Options::load_with_default_path(std::iter::empty(), Some(path.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(missing_default.read_config_source().unwrap(), None);

    let source_text = ts("config({ font: { size: 21 } });");
    std::fs::write(&path, &source_text).unwrap();
    let source = missing_default.read_config_source().unwrap();
    assert_eq!(source.as_deref(), Some(source_text.as_str()));
    let reloaded = missing_default.reload_with_source(source).unwrap();
    assert_eq!(reloaded.font_size, 21.);
    assert!(reloaded.config_is_unchanged());

    let explicit = parse(&["--config-file", path.to_str().unwrap()]).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(explicit.read_config_source().is_err());
}

#[test]
fn cli_flags_override_lua_config_and_unset_flags_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("laztty.ts");
    let custom_cwd = dir.path().join("work");
    std::fs::create_dir(&custom_cwd).unwrap();
    std::fs::write(
        &cfg_path,
        ts(r#"config({
            shell: { program: ["pwsh.exe", "-NoLogo"] },
            font: { family: "Cascadia Mono", size: 16 },
            window: { decorations: "title-resize", backdrop: "acrylic", opacity: 0.35 },
        });"#),
    )
    .unwrap();
    let cfg = cfg_path.to_str().unwrap();
    let cwd_arg = custom_cwd.to_str().unwrap();

    // Unset CLI flags fall back to the Lua configuration.
    let from_cfg = parse(&["--config-file", cfg]).unwrap();
    assert!(!from_cfg.resize_only);
    assert_eq!(from_cfg.font.as_deref(), Some("Cascadia Mono"));
    assert_eq!(from_cfg.font_size, 16.0);
    assert_eq!(from_cfg.background, Background::Acrylic);
    assert_eq!(from_cfg.opacity, 0.35);
    assert_eq!(from_cfg.command, ["pwsh.exe", "-NoLogo"]);
    assert_eq!(from_cfg.default_command, ["pwsh.exe", "-NoLogo"]);
    assert_eq!(from_cfg.cwd, std::env::current_dir().unwrap());

    // Explicit CLI flags override every corresponding Lua setting.
    let overridden = parse(&[
        "--config-file",
        cfg,
        "--decorations",
        "resize",
        "--font",
        "JetBrains Mono",
        "--font-size",
        "13.5",
        "--background",
        "transparent",
        "--opacity",
        "0.6",
        "--cwd",
        cwd_arg,
        "--",
        "cmd.exe",
        "/c",
        "echo",
        "hi",
    ])
    .unwrap();
    assert!(overridden.resize_only);
    assert_eq!(overridden.font.as_deref(), Some("JetBrains Mono"));
    assert_eq!(overridden.font_size, 13.5);
    assert_eq!(overridden.background, Background::Transparent);
    assert_eq!(overridden.opacity, 0.6);
    assert_eq!(overridden.cwd, std::path::absolute(&custom_cwd).unwrap());
    assert_eq!(overridden.command, ["cmd.exe", "/c", "echo", "hi"]);
    assert_eq!(overridden.default_command, ["pwsh.exe", "-NoLogo"]);

    // Partial CLI override keeps unrelated Lua settings intact.
    let partial = parse(&["--config-file", cfg, "--font-size", "14"]).unwrap();
    assert_eq!(partial.font_size, 14.0);
    assert!(!partial.resize_only);
    assert_eq!(partial.font.as_deref(), Some("Cascadia Mono"));
    assert_eq!(partial.background, Background::Acrylic);
    assert_eq!(partial.opacity, 0.35);
    assert_eq!(partial.command, ["pwsh.exe", "-NoLogo"]);

    // --ssh overrides Lua default_prog for command while keeping default_command.
    let ssh = parse(&["--config-file", cfg, "--ssh", "prod-box"]).unwrap();
    assert_eq!(ssh.command, ["ssh.exe", "prod-box"]);
    assert_eq!(ssh.ssh_host.as_ref().map(SshHost::as_str), Some("prod-box"));
    assert_eq!(ssh.default_command, ["pwsh.exe", "-NoLogo"]);
}

#[test]
fn cli_decorations_and_backdrop_negative_overrides_beat_lua_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("laztty.ts");
    let cfg = cfg_path.to_str().unwrap();

    // Decorations: CLI overrides Lua in both directions, and last CLI flag wins.
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { decorations: "title-resize" } });"#),
    )
    .unwrap();
    assert!(!parse(&["--config-file", cfg]).unwrap().resize_only);
    assert!(
        parse(&["--config-file", cfg, "--decorations", "resize"])
            .unwrap()
            .resize_only
    );
    for removed in ["FULL", "TITLE | RESIZE"] {
        std::fs::write(
            &cfg_path,
            ts(&format!(
                "config({{ window: {{ decorations: {removed:?} }} }});"
            )),
        )
        .unwrap();
        assert!(parse(&["--config-file", cfg]).is_err());
    }
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { decorations: "resize" } });"#),
    )
    .unwrap();
    assert!(parse(&["--config-file", cfg]).unwrap().resize_only);
    assert!(
        !parse(&["--config-file", cfg, "--decorations", "full"])
            .unwrap()
            .resize_only
    );
    assert!(
        parse(&[
            "--config-file",
            cfg,
            "--decorations",
            "full",
            "--decorations",
            "resize",
        ])
        .unwrap()
        .resize_only
    );
    assert!(
        !parse(&[
            "--config-file",
            cfg,
            "--decorations",
            "resize",
            "--decorations",
            "full",
        ])
        .unwrap()
        .resize_only
    );

    // Backdrop + opacity: --background opaque clears translucent Lua opacity.
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { backdrop: "acrylic", opacity: 0.35 } });"#),
    )
    .unwrap();
    let opaque = parse(&["--config-file", cfg, "--background", "opaque"]).unwrap();
    assert_eq!(opaque.background, Background::Opaque);
    assert_eq!(opaque.opacity, 1.0);

    let transparent = parse(&["--config-file", cfg, "--background", "transparent"]).unwrap();
    assert_eq!(transparent.background, Background::Transparent);
    assert_eq!(transparent.opacity, 0.35);

    let custom_opacity = parse(&["--config-file", cfg, "--opacity", "0.5"]).unwrap();
    assert_eq!(custom_opacity.background, Background::Acrylic);
    assert_eq!(custom_opacity.opacity, 0.5);

    // Translucent Lua config overridden back to opaque via --opacity 1.0.
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { backdrop: "none", opacity: 0.5 } });"#),
    )
    .unwrap();
    let translucent = parse(&["--config-file", cfg]).unwrap();
    assert_eq!(translucent.background, Background::Transparent);
    assert_eq!(translucent.opacity, 0.5);
    let restored_opaque = parse(&["--config-file", cfg, "--opacity", "1.0"]).unwrap();
    assert_eq!(restored_opaque.background, Background::Opaque);
    assert_eq!(restored_opaque.opacity, 1.0);

    // Disabled backdrop in Lua overridden by CLI --background acrylic or --opacity.
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { backdrop: "none" } });"#),
    )
    .unwrap();
    let untinted = parse(&["--config-file", cfg]).unwrap();
    assert_eq!(
        (untinted.background, untinted.opacity),
        (Background::Opaque, 1.)
    );
    let acrylic = parse(&["--config-file", cfg, "--background", "acrylic"]).unwrap();
    assert_eq!(acrylic.background, Background::Acrylic);
    assert_eq!(acrylic.opacity, 0.);
    let tinted = parse(&["--config-file", cfg, "--opacity", "0.7"]).unwrap();
    assert_eq!(tinted.background, Background::Transparent);
    assert_eq!(tinted.opacity, 0.7);
    std::fs::write(
        &cfg_path,
        ts(r#"config({ window: { backdrop: "none", opacity: 0 } });"#),
    )
    .unwrap();
    let clear = parse(&["--config-file", cfg]).unwrap();
    assert_eq!(
        (clear.background, clear.opacity),
        (Background::Transparent, 0.)
    );
}

#[test]
fn config_source_precedence_and_reload_preserve_cli_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let default_cfg = dir.path().join("default.ts");
    let explicit_cfg = dir.path().join("explicit.ts");
    let absent_cfg = dir.path().join("missing.ts");

    std::fs::write(
        &default_cfg,
        ts(r#"config({
            font: { family: "Default Font", size: 18 },
            window: { decorations: "title-resize" },
        });"#),
    )
    .unwrap();
    std::fs::write(
        &explicit_cfg,
        ts(r#"config({
            font: { family: "Explicit Font", size: 20 },
            window: { decorations: "resize" },
        });"#),
    )
    .unwrap();
    let explicit = explicit_cfg.to_str().unwrap();

    let load = |args: &[&str], default_path: Option<PathBuf>| {
        Options::load_with_default_path(args.iter().map(|s| (*s).to_owned()), default_path)
            .unwrap()
            .unwrap()
    };

    // Default user file wins over bundled defaults.
    let from_default = load(&[], Some(default_cfg.clone()));
    assert_eq!(from_default.font.as_deref(), Some("Default Font"));
    assert_eq!(from_default.font_size, 18.0);
    assert!(!from_default.resize_only);

    // --config-file overrides an existing default config file.
    let from_explicit = load(&["--config-file", explicit], Some(default_cfg.clone()));
    assert_eq!(from_explicit.font.as_deref(), Some("Explicit Font"));
    assert_eq!(from_explicit.font_size, 20.0);
    assert!(from_explicit.resize_only);

    // --no-config bypasses an existing file, not the application defaults.
    let generic = load(&["--no-config"], Some(default_cfg.clone()));
    assert_eq!(generic.font.as_deref(), Some("UDEV Gothic 35NFLG"));
    assert_eq!(generic.font_size, 11.0);
    assert!(generic.resize_only);
    assert_eq!(generic.background, Background::Acrylic);
    assert_eq!(generic.opacity, 0.);

    // Last config selector flag wins (--no-config followed by --config-file loads the file).
    let last_wins = load(
        &["--no-config", "--config-file", explicit],
        Some(default_cfg.clone()),
    );
    assert_eq!(last_wins.font.as_deref(), Some("Explicit Font"));
    assert_eq!(last_wins.font_size, 20.0);

    // CLI flags override bundled profile values when the default file is absent.
    let bundled_overridden = load(
        &[
            "--decorations",
            "full",
            "--font-size",
            "15",
            "--background",
            "opaque",
        ],
        Some(absent_cfg),
    );
    assert!(!bundled_overridden.resize_only);
    assert_eq!(bundled_overridden.font_size, 15.0);
    assert_eq!(bundled_overridden.background, Background::Opaque);
    assert_eq!(bundled_overridden.opacity, 1.0);
    assert_eq!(
        bundled_overridden.font.as_deref(),
        Some("UDEV Gothic 35NFLG")
    );

    // Reloading picks up new Lua values while preserving CLI overrides.
    let with_cli = load(
        &["--font-size", "15", "--decorations", "resize"],
        Some(default_cfg.clone()),
    );
    assert_eq!(with_cli.font.as_deref(), Some("Default Font"));
    assert_eq!(with_cli.font_size, 15.0);
    assert!(with_cli.resize_only);

    std::fs::write(
        &default_cfg,
        ts(r#"config({
            font: { family: "Reloaded Font", size: 24 },
            window: { decorations: "title-resize" },
        });"#),
    )
    .unwrap();
    let reloaded = with_cli.reload().unwrap();
    assert_eq!(reloaded.font.as_deref(), Some("Reloaded Font"));
    assert_eq!(reloaded.font_size, 15.0);
    assert!(reloaded.resize_only);
}

#[test]
fn imported_assets_are_compared_with_their_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let svg = dir.path().join("icon.svg");
    let png = dir.path().join("icon.png");
    std::fs::write(&svg, "<svg/>").unwrap();
    std::fs::write(&png, [0x89, 0xff]).unwrap();
    std::fs::write(&entry, ts(r#"import a from "./icon.svg"; import b from "./icon.png"; config({font:{size:a && b ? 14 : 18}});"#)).unwrap();
    let options = parse(&["--config-file", entry.to_str().unwrap()]).unwrap();
    assert!(options.config_is_unchanged());
    std::fs::write(&svg, "<svg />").unwrap();
    assert!(!options.config_is_unchanged());
    let reloaded = options.reload().unwrap();
    assert!(reloaded.config_is_unchanged());
    std::fs::write(&png, [0x89, 0xfe]).unwrap();
    assert!(!reloaded.config_is_unchanged());
}

#[test]
fn imported_file_changes_are_detected_and_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("colors.ts");
    std::fs::write(&colors, "export const size = 14;").unwrap();
    std::fs::write(
        &entry,
        ts("import { size } from \"./colors\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", entry.to_str().unwrap()]).unwrap();
    assert_eq!(options.font_size, 14.);
    assert!(options.config_is_unchanged());
    std::fs::write(&colors, "export const size = 18;").unwrap();
    assert!(!options.config_is_unchanged());
    let reloaded = options.reload().unwrap();
    assert_eq!(reloaded.font_size, 18.);
    assert!(reloaded.config_is_unchanged());
}

#[test]
fn imports_must_stay_inside_the_configuration_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("config");
    std::fs::create_dir(&folder).unwrap();
    let entry = folder.join("laztty.ts");
    std::fs::write(&entry, ts("import { x } from \"../outside\";")).unwrap();
    let error = parse(&["--config-file", entry.to_str().unwrap()])
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("escapes"), "{error:#}");
    std::fs::write(&entry, ts("import { x } from \"./missing\";")).unwrap();
    let error = parse(&["--config-file", entry.to_str().unwrap()])
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("module not found"),
        "{error:#}"
    );
}

#[test]
fn legacy_lua_only_defaults_with_notice_and_explicit_lua_fails() {
    let dir = tempfile::tempdir().unwrap();
    let lua = dir.path().join("laztty.lua");
    std::fs::write(&lua, "return { font_size = 99 }").unwrap();
    let canonical = dir.path().join("laztty.ts");
    let options = Options::load_with_default_path(std::iter::empty(), Some(canonical))
        .unwrap()
        .unwrap();
    assert_eq!(options.font_size, 11.);
    assert_eq!(
        options.config_error.as_deref(),
        Some("laztty.lua is no longer supported; move your settings to laztty.ts")
    );
    let error = parse(&["--config-file", lua.to_str().unwrap()])
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("no longer supported"),
        "{error:#}"
    );
}

#[test]
fn case_insensitive_import_paths_read_once_watch_real_path_and_reload() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("Colors.ts");
    std::fs::write(&colors, "export const size = 14;").unwrap();
    std::fs::write(
        &entry,
        ts("import { size } from \"./colors\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", entry.to_str().unwrap()]).unwrap();
    assert_eq!(options.font_size, 14.);
    let real_colors = dunce::canonicalize(&colors).unwrap();
    assert_eq!(options.config_files.len(), 2);
    assert!(
        options
            .config_files
            .iter()
            .any(|(path, _)| path == &real_colors)
    );
    assert!(options.config_watch_paths().contains(&real_colors));
    std::fs::write(&colors, "export const size = 19;").unwrap();
    assert!(!options.config_is_unchanged());
    let reloaded = options.reload().unwrap();
    assert_eq!(reloaded.font_size, 19.);
    assert!(reloaded.config_is_unchanged());
}

#[test]
fn default_config_watches_ts_and_tsx_and_prefers_ts_when_created() {
    let dir = tempfile::tempdir().unwrap();
    let ts_path = dir.path().join("laztty.ts");
    let tsx = ts_path.with_extension("tsx");
    std::fs::write(&tsx, ts("config({ font: { size: 91 } });")).unwrap();
    let first = Options::load_with_default_path(std::iter::empty(), Some(ts_path.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(first.font_size, 91.);
    let watched = first.config_watch_paths();
    assert!(
        watched.iter().any(|path| path.ends_with("laztty.ts")),
        "{watched:?}"
    );
    assert!(
        watched.iter().any(|path| path.ends_with("laztty.tsx")),
        "{watched:?}"
    );
    std::fs::write(&ts_path, ts("config({ font: { size: 19 } });")).unwrap();
    assert!(!first.config_is_unchanged());
    let second = first.reload().unwrap();
    assert_eq!(second.font_size, 19.);
    assert_eq!(second.config_path.as_deref(), Some(ts_path.as_path()));
}

#[test]
fn missing_default_config_watches_both_extensions_and_loads_a_later_tsx() {
    let dir = tempfile::tempdir().unwrap();
    let ts_path = dir.path().join("laztty.ts");
    let tsx = ts_path.with_extension("tsx");
    let missing = Options::load_with_default_path(std::iter::empty(), Some(ts_path.clone()))
        .unwrap()
        .unwrap();
    assert!(missing.config_text.is_none());
    let watched = missing.config_watch_paths();
    assert!(
        watched.iter().any(|path| path.ends_with("laztty.ts")),
        "{watched:?}"
    );
    assert!(
        watched.iter().any(|path| path.ends_with("laztty.tsx")),
        "{watched:?}"
    );
    std::fs::write(&tsx, ts("config({ font: { size: 31 } });")).unwrap();
    assert!(!missing.config_is_unchanged());
    let loaded = missing.reload().unwrap();
    assert_eq!(loaded.font_size, 31.);
    assert_eq!(loaded.config_path.as_deref(), Some(tsx.as_path()));
}

#[test]
fn oversized_entry_is_rejected_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("laztty.ts");
    std::fs::write(&path, vec![0xff; 1024 * 1024 + 1]).unwrap();
    let error = parse(&["--config-file", path.to_str().unwrap()])
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("exceeds 1 MiB"), "{error:#}");
}

#[test]
fn imported_files_may_start_with_a_bom_and_stay_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let colors = dir.path().join("colors.ts");
    std::fs::write(&colors, "\u{feff}export const size = 17;").unwrap();
    std::fs::write(
        &entry,
        ts("import { size } from \"./colors\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", entry.to_str().unwrap()]).unwrap();
    assert_eq!(options.font_size, 17.);
    assert!(options.config_is_unchanged());
    std::fs::write(&colors, "\u{feff}export const size = 18;").unwrap();
    assert!(!options.config_is_unchanged());
    let reloaded = options.reload().unwrap();
    assert_eq!(reloaded.font_size, 18.);
    assert!(reloaded.config_is_unchanged());
}

#[test]
fn failed_reload_reports_watch_targets_and_recovers_when_files_are_fixed() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    std::fs::write(&entry, ts("config({ font: { size: 14 } });")).unwrap();
    let options = Options::load_with_default_path(std::iter::empty(), Some(entry.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(options.font_size, 14.);

    let missing = dir.path().join("parts").join("colors.ts");
    std::fs::write(
        &entry,
        ts("import { size } from \"./parts/colors\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    let (result, watch) = options.reload_observed();
    assert!(result.is_err());
    let candidate = std::path::absolute(&missing).unwrap();
    assert!(watch.contains(&candidate), "{watch:?}");

    std::fs::create_dir_all(missing.parent().unwrap()).unwrap();
    std::fs::write(&missing, "export const size = 21;").unwrap();
    assert_eq!(options.reload_observed().0.unwrap().font_size, 21.);

    let broken = dir.path().join("broken.ts");
    std::fs::write(
        &entry,
        ts("import { size } from \"./broken\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    std::fs::write(&broken, "export const = ;").unwrap();
    let (result, watch) = options.reload_observed();
    assert!(result.is_err());
    assert!(
        watch.contains(&dunce::canonicalize(&broken).unwrap()),
        "{watch:?}"
    );
    std::fs::write(&broken, "export const size = 23;").unwrap();
    assert_eq!(options.reload_observed().0.unwrap().font_size, 23.);
}

#[test]
fn pointing_an_imported_link_at_another_file_is_a_change() {
    use std::os::windows::fs::symlink_file;
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    let small = dir.path().join("small.ts");
    let large = dir.path().join("large.ts");
    let colors = dir.path().join("colors.ts");
    std::fs::write(&small, "export const size = 14;").unwrap();
    std::fs::write(&large, "export const size = 18;").unwrap();
    match symlink_file(&small, &colors) {
        // Creating symbolic links needs Developer Mode or elevation.
        Err(error) if error.raw_os_error() == Some(1314) => {
            eprintln!("skipped: cannot create a file symbolic link here");
            return;
        }
        result => result.unwrap(),
    }
    std::fs::write(
        &entry,
        ts("import { size } from \"./colors\";\nconfig({ font: { size } });"),
    )
    .unwrap();
    let options = parse(&["--config-file", entry.to_str().unwrap()]).unwrap();
    assert_eq!(options.font_size, 14.);
    assert!(options.config_is_unchanged());
    let link = std::path::absolute(&colors).unwrap();
    assert!(
        options
            .config_watch_paths()
            .iter()
            .any(|watched| crate::watch::paths_equal(watched, &link)),
        "the link itself must be watched: {:?}",
        options.config_watch_paths()
    );

    // Neither file changes; only the link moves to the other one.
    std::fs::remove_file(&colors).unwrap();
    symlink_file(&large, &colors).unwrap();
    assert!(!options.config_is_unchanged());
    let reloaded = options.reload().unwrap();
    assert_eq!(reloaded.font_size, 18.);
    assert!(reloaded.config_is_unchanged());
}

#[test]
fn an_unused_tsx_beside_the_profile_is_not_a_link_change() {
    // Both laztty.ts and laztty.tsx are watched; a plain file that was not
    // read must not keep the profile "changed", or every save would loop.
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("laztty.ts");
    std::fs::write(&entry, ts("config({ font: { size: 14 } });")).unwrap();
    std::fs::write(
        dir.path().join("laztty.tsx"),
        ts("config({ font: { size: 15 } });"),
    )
    .unwrap();
    let options = Options::load_with_default_path(std::iter::empty(), Some(entry))
        .unwrap()
        .unwrap();
    assert_eq!(options.font_size, 14.);
    assert!(options.config_is_unchanged());
}

#[test]
fn preference_settings_survive_loading_and_reload_without_changing_defaults() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    std::fs::write(
        path,
        ts(r#"config({
        history: {lines: 1234},
        selection: {wordSeparators: " /"},
        shell: {env: {JULIA_NUM_THREADS: "8"}},
        clipboard: {copyOnSelect: false, write: "deny"},
        mouse: {wheelScrollLines: 9},
        font: {ligatures: false},
        window: {motion: "off"}
    });"#),
    )
    .unwrap();
    let options = parse(&["--config-file", path]).unwrap();
    assert_eq!(options.terminal_settings.history_lines, 1234);
    assert_eq!(
        options.terminal_settings.word_separators.as_deref(),
        Some(" /")
    );
    assert_eq!(options.shell_env["JULIA_NUM_THREADS"], "8");
    assert!(!options.copy_on_select && !options.clipboard_write);
    assert_eq!(options.wheel_scroll_lines, 9);
    assert!(!options.ligatures && options.disable_motion);
    std::fs::write(path, ts("config({});")).unwrap();
    let defaults = options.reload().unwrap();
    assert_eq!(defaults.terminal_settings.history_lines, 10_000);
    assert_eq!(defaults.terminal_settings.word_separators, None);
    assert!(defaults.shell_env.is_empty());
    assert!(defaults.copy_on_select && defaults.clipboard_write);
    assert_eq!(defaults.wheel_scroll_lines, 3);
    assert!(defaults.ligatures && !defaults.disable_motion);
}
