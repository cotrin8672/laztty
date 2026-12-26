//! Compare first and post-output searches using an identical ConPTY workload.

use laztty_core::{
    ColorOutput, CopyCommand, CopyMotion, FrameMode, MatchType, TerminalEvent, TerminalHooks,
    TerminalSession,
};
use std::hint::black_box;
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

const COLS: u16 = 120;
const ROWS: u16 = 36;
const QUERY: &str = "日本語ログ.*値=[0-9]{5}";

fn fixture() -> Vec<u8> {
    let mut data = Vec::with_capacity(1_176_000);
    for row in 0..12_000 {
        let color = 31 + row % 6;
        write!(
            data,
            "\x1b[{color}m[{row:05}] 日本語ログ 端末設定を検証中 / 編集・保存・検索 / 値={row:05}\x1b[0m\r\n"
        )
        .unwrap();
    }
    data
}

fn child() -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(&fixture())?;
    writeln!(out, "PROBE_READY")?;
    out.flush()?;
    for (index, line) in io::stdin().lock().lines().enumerate() {
        line?;
        writeln!(out, "PROBE_APPEND_{index}")?;
        out.flush()?;
    }
    Ok(())
}

fn wait_for_output(session: &TerminalSession, marker: &str) {
    let start = Instant::now();
    loop {
        let frame = session.snapshot();
        if frame.cells.chunks(usize::from(frame.cols)).any(|line| {
            line.iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .contains(marker)
        }) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "missing {marker}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn run(registered: bool, alacritty: bool) {
    let args = vec![
        std::env::current_exe()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap(),
        "--child".to_owned(),
    ];
    let ready = Instant::now();
    let session = TerminalSession::spawn_with_hooks(
        args,
        (COLS, ROWS),
        (0, 0),
        ColorOutput::Auto,
        &std::env::current_dir().unwrap(),
        &[],
        TerminalHooks {
            notify: |_: TerminalEvent| {},
            clipboard: None,
            kitty_graphics: Default::default(),
            terminal_settings: Default::default(),
            frame_mode: FrameMode::Cache,
            offline_orzma_apc: registered,
        },
    )
    .unwrap();
    wait_for_output(&session, "PROBE_READY");
    println!("registered={registered} ready_ms={:.6}", ms(ready));

    for trial in 0..8 {
        let mut query = session.begin_search();
        query.set_query(QUERY.to_owned(), MatchType::Regex);
        let time = Instant::now();
        let frame = black_box(session.search_snapshot(&mut query));
        let search = ms(time);
        assert_eq!((frame.cols, frame.rows), (COLS, ROWS));
        let hits = query.count();
        // The legacy Alacritty pane showed a one-row variation at its history limit.
        let expected = if alacritty {
            let count = 10_034 - 2 * trial;
            count..=count + 1
        } else {
            9_702..=9_702
        };
        assert!(
            expected.contains(&hits),
            "trial {trial}: {hits} hits, expected {expected:?}"
        );
        let current = query
            .visible_matches(&frame)
            .find_map(|(range, current)| current.then_some(range))
            .expect("current search hit is visible");
        let matched: String = frame.cells[current]
            .iter()
            .filter(|cell| !cell.wide_spacer)
            .map(|cell| {
                if cell.text.is_empty() {
                    " "
                } else {
                    cell.text.as_str()
                }
            })
            .collect();
        assert_eq!(
            matched,
            "日本語ログ 端末設定を検証中 / 編集・保存・検索 / 値=11999"
        );
        drop(frame);
        session.end_search(query);

        let time = Instant::now();
        session.copy_command(CopyCommand::Start);
        let copy_start = ms(time);
        session.text("\r").unwrap();
        wait_for_output(&session, &format!("PROBE_APPEND_{trial}"));
        let time = Instant::now();
        session.copy_command(CopyCommand::Motion(CopyMotion::Right));
        let copy_motion = ms(time);
        session.copy_command(CopyCommand::Close);

        let condition = if trial == 0 { "first" } else { "after_output" };
        println!(
            "registered={registered} condition={condition} trial={trial} hits={hits} \
             search_ms={search:.6} copy_start_ms={copy_start:.6} copy_motion_ms={copy_motion:.6}"
        );
    }
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--child") => child(),
        Some("--write-fixture") => std::fs::write(args.next().expect("fixture path"), fixture()),
        Some(case @ ("--ordinary" | "--registered" | "--ordinary-alacritty")) => {
            run(case == "--registered", case == "--ordinary-alacritty");
            Ok(())
        }
        None => {
            for registered in [false, true] {
                run(registered, false);
            }
            Ok(())
        }
        Some(_) => Err(io::Error::other(
            "expected --ordinary, --registered, --ordinary-alacritty, or --write-fixture <path>",
        )),
    }
}
