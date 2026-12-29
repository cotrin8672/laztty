//! Sandboxed CEF bootstrap client. CEF owns the UI loop on this process's
//! main thread. Only the pipe reader may schedule work from another thread.
mod gpu;
mod idle;
mod input;
mod offline;
mod page;
use cef::*;
use laztty_webview_protocol::{Command, Reply, read_command, send};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    sync::{Arc, Mutex, mpsc},
    thread,
};

type Message = (u64, Command, Vec<u8>);
thread_local! {
 static PAGES:RefCell<HashMap<u64,page::Page>>=RefCell::default();
 static EXIT:Cell<bool>=const{Cell::new(false)};
 static LIVE:Cell<usize>=const{Cell::new(0)};
}

wrap_app! {
    struct Application;
    impl App {
        fn on_before_command_line_processing(
            &self,
            _process: Option<&CefString>,
            line: Option<&mut CommandLine>,
        ) {
            if let Some(line) = line {
                offline::configure(line);
            }
        }
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(offline::renderer())
        }
    }
}

fn finish_if_idle() {
    if LIVE.get() == 0 {
        if EXIT.get() {
            quit_message_loop();
        } else {
            idle::last_browser_closed();
        }
    }
}

fn close_all() {
    EXIT.set(true);
    idle::cancel();
    let pages = PAGES.take();
    for (_, page) in pages {
        page.close()
    }
    finish_if_idle();
}

fn dispatch((id, cmd, body): Message) {
    if EXIT.get() {
        return;
    }
    if let Command::Open { size, svg, shared } = cmd {
        let allowed = PAGES.with_borrow(|pages| {
            !pages.contains_key(&id) && pages.len() < laztty_webview_protocol::MAX_PAGES
        });
        let result = if allowed {
            idle::cancel();
            page::Page::new(Some(id), size, body, svg, shared)
        } else {
            Err("page limit")
        };
        match result {
            Ok(page) => {
                LIVE.set(LIVE.get() + 1);
                PAGES.with_borrow_mut(|pages| pages.insert(id, page));
            }
            Err(reason) => {
                let _ = send(io::stdout().lock(), id, &Reply::Failed(reason.into()), &[]);
            }
        }
    } else if matches!(cmd, Command::Software) {
        if let Some(page) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) {
            page.fallback(id);
        }
    } else if matches!(cmd, Command::Close) {
        if let Some(page) = PAGES.with_borrow_mut(|pages| pages.remove(&id)) {
            gpu::forget(id);
            page.close();
            if PAGES.with_borrow(HashMap::is_empty) {
                idle::schedule();
            }
        }
    } else if let Some(page) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) {
        page.update(cmd);
    }
}

wrap_task! {
    struct Dispatch {
        receiver: Arc<Mutex<mpsc::Receiver<Option<Message>>>>,
    }
    impl Task {
        fn execute(&self) {
            let command = self.receiver.lock().unwrap().try_recv();
            match command {
                Ok(Some(message)) => dispatch(message),
                _ => close_all(),
            }
        }
    }
}

fn read_pipe() {
    let (tx, rx) = mpsc::sync_channel(32);
    let rx = Arc::new(Mutex::new(rx));
    let mut source = io::stdin().lock();
    loop {
        let message = read_command(&mut source).ok();
        let done = message.is_none();
        if tx.send(message).is_err()
            || post_task(ThreadId::UI, Some(&mut Dispatch::new(rx.clone()))) == 0
            || done
        {
            break;
        }
    }
}

// Matches cef_sandbox_win.h. The upstream bootstrap invokes this export in
// the browser and every subprocess with its version-matched sandbox object.
#[unsafe(no_mangle)]
pub extern "C" fn RunWinMain(
    _instance: *mut u8,
    _cmd: *mut u16,
    _show: i32,
    sandbox: *mut u8,
    _version: *mut u8,
) -> i32 {
    if sandbox.is_null() {
        return 1;
    }
    let args = args::Args::new();
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = Application::new();
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), sandbox);
    if code >= 0 {
        return code;
    }
    let Ok(path) = std::env::var("LAZTTY_CEF_PROFILE") else {
        return 2;
    };
    let settings = Settings {
        no_sandbox: 0,
        command_line_args_disabled: 1,
        windowless_rendering_enabled: 1,
        log_file: format!("{path}/browser.log").as_str().into(),
        root_cache_path: path.as_str().into(),
        ..Default::default()
    };
    if initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        sandbox,
    ) != 1
    {
        return 3;
    }
    let reader = thread::spawn(read_pipe);
    run_message_loop();
    let _ = reader.join();
    gpu::shutdown();
    shutdown();
    0
}
