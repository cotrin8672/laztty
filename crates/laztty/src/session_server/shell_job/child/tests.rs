use super::*;
use std::io::{Read, Seek, Write};
use windows_sys::Win32::{
    Foundation::{CompareObjectHandles, GetHandleInformation, HANDLE},
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
        Threading::GetExitCodeProcess,
    },
};

#[test]
fn inherits_only_selected_streams() {
    const TEST: &str = "session_server::shell_job::child::tests::inherits_only_selected_streams";
    // A second exact test filter identifies this child without changing
    // process-wide environment variables in the parallel test runner.
    const PROBE: &str = "laztty-stdio-probe";
    const CONFIRMATION: &str = "confirmed isolated streams";
    if std::env::args().any(|arg| arg == PROBE) {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        let extra = line.trim().parse::<usize>().unwrap() as HANDLE;
        // SAFETY: GetStdHandle borrows the child's standard handles. The
        // comparison takes no ownership and returns false for an absent handle.
        // A reused numeric slot must not be mistaken for the parent's object.
        unsafe {
            let output = GetStdHandle(STD_OUTPUT_HANDLE);
            assert_eq!(GetStdHandle(STD_ERROR_HANDLE), output);
            assert_eq!(CompareObjectHandles(output, extra), 0);
        }
        println!("{CONFIRMATION}");
        return;
    }

    let mut input = tempfile::tempfile().unwrap();
    let mut output = tempfile::tempfile().unwrap();
    let extra = output.try_clone().unwrap();
    inheritable(&extra).unwrap();
    let mut flags = 0;
    // SAFETY: Both files are alive and flags is a writable out parameter.
    unsafe {
        checked(GetHandleInformation(extra.as_raw_handle(), &mut flags)).unwrap();
        assert_ne!(
            CompareObjectHandles(output.as_raw_handle(), extra.as_raw_handle()),
            0
        );
    }
    assert_ne!(flags & HANDLE_FLAG_INHERIT, 0);
    writeln!(input, "{}", extra.as_raw_handle() as usize).unwrap();
    input.rewind().unwrap();
    let image = std::env::current_exe().unwrap();
    let job = Job {
        argv: vec![
            image.to_string_lossy().into_owned(),
            "--exact".into(),
            TEST.into(),
            PROBE.into(),
            "--nocapture".into(),
        ],
        image,
        cwd: std::env::current_dir().unwrap(),
    };
    let process = spawn_with_io(job, input, output.try_clone().unwrap()).unwrap();
    let mut code = 0;
    // SAFETY: The process handle remains live and code is writable.
    unsafe {
        assert_eq!(
            WaitForSingleObject(process.as_raw_handle(), 15_000),
            WAIT_OBJECT_0
        );
        checked(GetExitCodeProcess(process.as_raw_handle(), &mut code)).unwrap();
    }
    let mut transcript = String::new();
    output.rewind().unwrap();
    output.read_to_string(&mut transcript).unwrap();
    assert_eq!(code, 0, "{transcript}");
    assert!(transcript.contains(CONFIRMATION), "{transcript}");
}
