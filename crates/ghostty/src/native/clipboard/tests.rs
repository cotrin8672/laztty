use super::*;
use std::{cell::RefCell, sync::Mutex};
use vt::ClipboardLocation::{PRIMARY, STANDARD};

type Representations = Vec<(Vec<u8>, Vec<u8>)>;

#[derive(Default)]
struct Clipboard {
    write_attempts: Mutex<Vec<Representations>>,
    write_error: Mutex<Option<ClipboardError>>,
}

impl ClipboardBackend for Clipboard {
    fn supports_kitty(&self) -> bool {
        true
    }

    fn formats(&self) -> Vec<&'static str> {
        vec!["text/plain", "text/uri-list"]
    }

    fn write(&self, contents: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError> {
        self.write_attempts.lock().unwrap().push(
            contents
                .iter()
                .map(|item| (item.mime.as_bytes().to_vec(), item.bytes.to_vec()))
                .collect(),
        );
        self.write_error.lock().unwrap().map_or(Ok(()), Err)
    }
}

#[test]
fn miri_kitty_clipboard_write_borrows_atomic_representations() {
    let effects = Effects::default();
    let backend = Arc::new(Clipboard::default());
    assert!(effects.clipboard_backend.set(backend.clone()).is_ok());

    let mut representations = [
        vt::ClipboardContent {
            mime: native_string(b"image/png"),
            data: native_string(b"\xff\x00png"),
        },
        vt::ClipboardContent {
            mime: native_string(b"text/plain"),
            data: native_string(&b"\0"[..0]),
        },
    ];
    let replies = request_write(kitty_write, &effects, PRIMARY, &representations);
    assert_write_reply(&replies, vt::ClipboardWriteResult::UNSUPPORTED);

    let replies = request_write(kitty_write, &effects, STANDARD, &representations);
    assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);

    representations[1].mime = native_string(b"\xff");
    let replies = request_write(kitty_write, &effects, STANDARD, &representations);
    assert_write_reply(&replies, vt::ClipboardWriteResult::INVALID_DATA);

    let replies = request_write(kitty_write, &effects, STANDARD, &[]);
    assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);
    assert_eq!(
        *backend.write_attempts.lock().unwrap(),
        [
            vec![
                (b"image/png".to_vec(), b"\xff\x00png".to_vec()),
                (b"text/plain".to_vec(), vec![]),
            ],
            vec![],
        ]
    );
}

#[test]
fn miri_legacy_clipboard_write_copies_text_before_returning() {
    let effects = Effects::default();
    {
        let text = String::from("clipboard \u{e9}");
        let contents = [vt::ClipboardContent {
            mime: native_string(b"text/plain"),
            data: native_string(text.as_bytes()),
        }];
        let replies = request_write(clipboard_write, &effects, STANDARD, &contents);
        assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);
    }
    assert_eq!(
        effects.clipboard_write.take().as_deref(),
        Some("clipboard \u{e9}")
    );

    for data in [b"x\0y".as_slice(), b"\xff"] {
        let contents = [vt::ClipboardContent {
            mime: native_string(b"text/plain"),
            data: native_string(data),
        }];
        assert!(request_write(clipboard_write, &effects, STANDARD, &contents).is_empty());
        assert!(effects.clipboard_write.take().is_none());
    }

    let replies = request_write(clipboard_write, &effects, STANDARD, &[]);
    assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);
    assert_eq!(effects.clipboard_write.take().as_deref(), Some(""));

    let backend = Arc::new(Clipboard::default());
    assert!(effects.clipboard_backend.set(backend.clone()).is_ok());
    {
        let text = String::from("host \u{e9}");
        let contents = [vt::ClipboardContent {
            mime: native_string(b"text/plain"),
            data: native_string(text.as_bytes()),
        }];
        let replies = request_write(clipboard_write, &effects, STANDARD, &contents);
        assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);

        let replies = request_write(clipboard_write, &effects, STANDARD, &[]);
        assert_write_reply(&replies, vt::ClipboardWriteResult::SUCCESS);

        *backend.write_error.lock().unwrap() = Some(ClipboardError::Busy);
        assert!(request_write(clipboard_write, &effects, STANDARD, &contents).is_empty());
    }
    assert!(effects.clipboard_write.take().is_none());
    let text_attempt = vec![(b"text/plain".to_vec(), "host \u{e9}".as_bytes().to_vec())];
    assert_eq!(
        *backend.write_attempts.lock().unwrap(),
        [text_attempt.clone(), vec![], text_attempt]
    );
}

fn request_write(
    callback: unsafe extern "C" fn(vt::Terminal, *mut c_void, *const vt::ClipboardWrite),
    effects: &Effects,
    location: vt::ClipboardLocation::Type,
    contents: &[vt::ClipboardContent],
) -> Vec<vt::ClipboardWriteReply> {
    let replies = RefCell::new(Vec::<vt::ClipboardWriteReply>::new());
    let request = vt::ClipboardWrite {
        location,
        contents: if contents.is_empty() {
            ptr::null()
        } else {
            contents.as_ptr()
        },
        contents_len: contents.len(),
        name: native_string(&b"\0"[..0]),
        ctx: ptr::from_ref(&replies).cast(),
        reply: Some(record_write_reply),
        ..Default::default()
    };
    // SAFETY: Effects, the request and its contents, and the reply storage
    // live through this synchronous call. Neither callback uses the handle.
    unsafe {
        callback(
            ptr::null_mut(),
            ptr::from_ref(effects).cast_mut().cast(),
            &request,
        )
    };
    replies.into_inner()
}

unsafe extern "C" fn record_write_reply(
    request: *const vt::ClipboardWrite,
    reply: *const vt::ClipboardWriteReply,
) {
    // SAFETY: request_write passes a live RefCell in ctx. The write reply is
    // borrowed for this call and contains only values we can copy.
    let replies = unsafe {
        &*(*request)
            .ctx
            .cast::<RefCell<Vec<vt::ClipboardWriteReply>>>()
    };
    replies.borrow_mut().push(unsafe { *reply });
}

fn assert_write_reply(replies: &[vt::ClipboardWriteReply], result: vt::ClipboardWriteResult::Type) {
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].size, size_of::<vt::ClipboardWriteReply>());
    assert_eq!(replies[0].result, result);
    assert!(!replies[0].remember);
}

#[test]
fn miri_kitty_clipboard_read_replies_with_snapshot_once() {
    let effects = Effects::default();
    assert!(
        effects
            .clipboard_backend
            .set(Arc::new(Clipboard::default()))
            .is_ok()
    );
    effects.paste.replace(Some(PasteSnapshot {
        password: b"paste".to_vec(),
        contents: vec![
            ClipboardData {
                mime: "text/plain",
                bytes: b"hello".to_vec(),
            },
            ClipboardData {
                mime: "image/png",
                bytes: b"\xff\x00png".to_vec(),
            },
        ],
    }));
    effects
        .clipboard_command
        .replace(Some(ClipboardCommand::Kitty(Some(b"older".to_vec()))));

    let listed = request_read(&effects, STANDARD, &[], true, false);
    assert_eq!(listed.result, vt::ClipboardReadResult::SUCCESS);
    assert!(listed.contents.is_empty());
    assert_eq!(
        listed.available,
        [b"text/plain".to_vec(), b"text/uri-list".to_vec()]
    );

    let mimes = [native_string(b"image/png"), native_string(b"text/html")];
    let denied = request_read(&effects, STANDARD, &mimes, true, true);
    assert_eq!(denied.result, vt::ClipboardReadResult::DENIED);
    assert!(denied.contents.is_empty());
    assert!(denied.available.is_empty());

    effects
        .clipboard_command
        .replace(Some(ClipboardCommand::Kitty(Some(b"paste".to_vec()))));
    let unsupported = request_read(&effects, PRIMARY, &mimes, true, true);
    assert_eq!(unsupported.result, vt::ClipboardReadResult::UNSUPPORTED);
    assert!(unsupported.contents.is_empty());
    assert!(unsupported.available.is_empty());

    let ungranted = request_read(&effects, STANDARD, &mimes, true, false);
    assert_eq!(ungranted.result, vt::ClipboardReadResult::DENIED);
    assert!(ungranted.contents.is_empty());
    assert!(ungranted.available.is_empty());

    let granted = request_read(&effects, STANDARD, &mimes, true, true);
    assert_eq!(granted.result, vt::ClipboardReadResult::SUCCESS);
    assert_eq!(
        granted.contents,
        [(b"image/png".to_vec(), b"\xff\x00png".to_vec())]
    );
    assert_eq!(
        granted.available,
        [b"text/plain".to_vec(), b"image/png".to_vec()]
    );

    let repeated = request_read(&effects, STANDARD, &mimes, true, true);
    assert_eq!(repeated.result, vt::ClipboardReadResult::DENIED);
    assert!(repeated.contents.is_empty());
    assert!(repeated.available.is_empty());
}

struct ReadReply {
    size: usize,
    result: vt::ClipboardReadResult::Type,
    contents: Representations,
    available: Vec<Vec<u8>>,
    remember: bool,
}

fn request_read(
    effects: &Effects,
    location: vt::ClipboardLocation::Type,
    mimes: &[vt::String],
    list: bool,
    granted: bool,
) -> ReadReply {
    let replies = RefCell::new(Vec::<ReadReply>::new());
    let request = vt::ClipboardRead {
        location,
        mimes: if mimes.is_empty() {
            ptr::null()
        } else {
            mimes.as_ptr()
        },
        mimes_len: mimes.len(),
        list,
        name: native_string(&b"\0"[..0]),
        granted,
        can_remember: true,
        ctx: ptr::from_ref(&replies).cast(),
        reply: Some(record_read_reply),
    };
    // SAFETY: Effects, the requested MIME strings, and the reply storage
    // live through this synchronous call. The callback ignores the handle.
    unsafe {
        kitty_read(
            ptr::null_mut(),
            ptr::from_ref(effects).cast_mut().cast(),
            &request,
        )
    };
    let mut replies = replies.into_inner();
    assert_eq!(replies.len(), 1);
    let reply = replies.pop().unwrap();
    assert_eq!(reply.size, size_of::<vt::ClipboardReadReply>());
    assert!(!reply.remember);
    reply
}

unsafe extern "C" fn record_read_reply(
    request: *const vt::ClipboardRead,
    reply: *const vt::ClipboardReadReply,
) {
    // SAFETY: request_read owns the live RefCell in ctx. The arrays and
    // strings in the reply are only accessible during this callback.
    let (replies, reply) = unsafe { (&*(*request).ctx.cast::<RefCell<Vec<ReadReply>>>(), &*reply) };
    let contents = unsafe { copy_reply_array(reply.contents, reply.contents_len) }
        .into_iter()
        .map(|item| unsafe {
            (
                copy_reply_array(item.mime.ptr, item.mime.len),
                copy_reply_array(item.data.ptr, item.data.len),
            )
        })
        .collect();
    let available = unsafe { copy_reply_array(reply.available, reply.available_len) }
        .into_iter()
        .map(|mime| unsafe { copy_reply_array(mime.ptr, mime.len) })
        .collect();
    replies.borrow_mut().push(ReadReply {
        size: reply.size,
        result: reply.result,
        contents,
        available,
        remember: reply.remember,
    });
}

unsafe fn copy_reply_array<T: Copy>(data: *const T, len: usize) -> Vec<T> {
    if len == 0 {
        return Vec::new();
    }
    // SAFETY: Nonempty reply arrays are readable for the duration of the call.
    unsafe { slice::from_raw_parts(data, len) }.to_vec()
}
