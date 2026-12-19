use super::*;

fn verify(body: &[u8], token: &[u8], received: u64, last: impl Fn(u32) -> Option<u64>) -> Outcome {
    authenticate(body.to_vec(), token)
        .map_or(Outcome::Ignore, |body| super::verify(&body, received, last))
}

const TOKEN: &[u8] = b"dummy-token-replace-me";
const CLEAR: &[u8] = b"pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";

#[test]
fn published_vectors_authenticate_before_applying_windows_rules() {
    // https://www.superlogical.com/rex/docs/build/program-resume#examples
    let check = |body: &[u8]| verify(body, TOKEN, 1795543200, |_| None);
    assert!(matches!(check(CLEAR), Outcome::Clear(74877, 1795543200)));
    let Outcome::Report(report) = check(b"pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b") else {
        panic!("expected a valid report");
    };
    assert_eq!((report.pid, report.time), (74877, 1795543200));
    assert_eq!(
        report.argv,
        [
            "nvim",
            "-S",
            "/home/user/.local/state/nvim/sessions/8f2c1d.vim"
        ]
    );
    assert_eq!(report.cwd, None);
    assert!(matches!(check(b"pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1"), Outcome::Reject(Some(74877), 1795543200)));
}

fn sign(raw: &[u8]) -> Vec<u8> {
    let digest = Sha256::digest([raw, b":", TOKEN].concat());
    [raw, b":mac=", HEXLOWER.encode(&digest).as_bytes()].concat()
}

fn check(raw: &str) -> Outcome {
    verify(&sign(raw.as_bytes()), TOKEN, 100, |_| None)
}

#[test]
fn unauthenticated_input_never_consults_owner_state() {
    let mut uppercase = CLEAR.to_vec();
    uppercase
        .last_chunk_mut::<64>()
        .unwrap()
        .make_ascii_uppercase();
    let mut modified = CLEAR.to_vec();
    modified[4] = b'1';
    for body in [
        b"?" as &[u8],
        &CLEAR[..CLEAR.len() - 1],
        &uppercase,
        &modified,
        &[CLEAR, b":extra="].concat(),
    ] {
        assert!(matches!(
            verify(body, TOKEN, 1795543200, |_| unreachable!()),
            Outcome::Ignore
        ));
    }
    assert!(matches!(
        verify(CLEAR, b"other", 1795543200, |_| unreachable!()),
        Outcome::Ignore
    ));
}

#[test]
fn freshness_checks_precede_rejection_and_allow_equal_times() {
    for time in [
        "0",
        "040",
        "+100",
        "18446744073709551616",
        "100:time=100",
        "39",
        "161",
    ] {
        assert!(
            matches!(check(&format!("pid=1:time={time}:bad")), Outcome::Ignore),
            "{time}"
        );
    }
    assert!(matches!(check("pid=1:clear=1"), Outcome::Ignore));
    let last = |pid| (pid == 1).then_some(100);
    assert!(matches!(
        verify(&sign(b"pid=1:time=99:bad"), TOKEN, 100, last),
        Outcome::Ignore
    ));
    for (pid, time) in [(1, 100), (1, 160), (2, 40)] {
        let body = sign(format!("pid={pid}:time={time}:clear=1").as_bytes());
        assert!(matches!(verify(&body,TOKEN,100,last), Outcome::Clear(p,t) if (p,t)==(pid,time)));
    }
}

#[test]
fn rejection_only_identifies_an_unambiguous_owner() {
    for prefix in [
        "",
        "pid=0:",
        "pid=07:",
        "pid=+7:",
        "pid=4294967296:",
        "pid=7:pid=8:",
    ] {
        assert!(
            matches!(
                check(&format!("{prefix}time=100:clear=1")),
                Outcome::Reject(None, 100)
            ),
            "{prefix}"
        );
    }
    for tail in [
        "",
        "clear=1:argv=YQ==",
        "clear=0",
        "clear=1:clear=1",
        "clear=1:mac=abc",
        "clear=1:x=:x=",
        "clear=1:bad",
        "clear=1:Bad=",
        "clear=1:=",
        "clear=1:x=;",
        "clear=1:need=future:future=1",
        "clear=1:need=",
        "clear=1:need=pid,",
        "clear=1:cwd=YQ==",
        "argv=",
        "argv=,YQ==",
        "argv=YQ=",
        "argv=YQ===",
        "argv=YQ,YR==",
        "argv=YQ,_w",
        "argv=YQ,/w==",
        "argv=YQ,AA",
        "argv=YQ,fw",
        "argv=YQ,woA",
        "argv=YQ:cwd=QzpcCg==",
    ] {
        assert!(
            matches!(
                check(&format!("pid=7:time=100:{tail}")),
                Outcome::Reject(Some(7), 100)
            ),
            "{tail}"
        );
    }
    let signed = sign(b"x=\xff:pid=7:time=100:clear=1");
    assert!(matches!(
        verify(&signed, TOKEN, 100, |_| None),
        Outcome::Reject(Some(7), 100)
    ));
}

#[test]
fn empty_arguments_count_toward_the_limit() {
    let raw = format!("argv=YQ{}:time=100:pid=7", ",".repeat(63));
    let Outcome::Report(report) = check(&raw) else {
        panic!("expected 64 arguments")
    };
    assert_eq!(report.argv.len(), 64);
    assert!(report.argv[1..].iter().all(String::is_empty));
    assert!(matches!(
        check(&raw.replacen(',', ",,", 1)),
        Outcome::Reject(Some(7), 100)
    ));
}

#[test]
fn windows_paths_and_arguments_are_preserved_without_normalization() {
    for path in [r"C:\日本 語", "c:/Tools", r"\\server\share\dir"] {
        let encoded = STANDARD.encode(path);
        let raw = format!(
            "x=ABC_.,+/=-:need=pid,cwd:argv={encoded},,YQ,Yg==,:time=100:pid=7:cwd={encoded}"
        );
        let Outcome::Report(report) = check(&raw) else {
            panic!("invalid path {path}")
        };
        assert_eq!(report.cwd.as_deref(), Some(path));
        assert_eq!(report.argv, [path, "", "a", "b", ""]);
    }
    for path in [
        "-tool",
        "C:tool",
        r"\tool",
        "/tool",
        "/C:/tool",
        "./tool",
        r".\tool",
        r"\\server",
        r"\\?\C:\tool",
        r"\\.\pipe\tool",
        "//?/C:/tool",
    ] {
        let encoded = STANDARD.encode(path);
        for tail in [format!("argv={encoded}"), format!("argv=YQ:cwd={encoded}")] {
            assert!(
                matches!(
                    check(&format!("pid=7:time=100:{tail}")),
                    Outcome::Reject(Some(7), 100)
                ),
                "{path} {tail}"
            );
        }
    }
}
