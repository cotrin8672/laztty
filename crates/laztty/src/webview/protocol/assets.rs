mod stream;

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{Inbox, NativePageEvent, ProtocolPage};
use crate::page_asset::{Asset, Body, MAX_ASSET_BYTES};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Deferral, ICoreWebView2Environment, ICoreWebView2WebResourceRequestedEventArgs,
};
use windows::core::{HSTRING, Result};

const MAX_PAGE_REQUESTS: usize = 128;

#[derive(Default)]
pub(super) struct ResourceResponses {
    pending: RefCell<HashMap<u64, PendingResponse>>,
}

impl ProtocolPage {
    pub(super) fn request_asset(
        &self,
        args: ICoreWebView2WebResourceRequestedEventArgs,
        environment: &ICoreWebView2Environment,
        method: &str,
        url: String,
        inbox: &Inbox,
    ) -> Result<()> {
        let reject = |status| respond(&args, environment, status, None, self.offline);
        let head = match method {
            "GET" => false,
            "HEAD" => true,
            _ => return reject((405, "Method Not Allowed")),
        };
        if !Url::parse(&url).is_ok_and(|uri| uri.scheme() == "orzma" && self.site.allows(&uri)) {
            return reject((403, "Forbidden"));
        }
        if self.offline && url != self.url.as_str() {
            return reject((403, "Forbidden"));
        }
        let bytes = url.len();
        if self.resources.pending.borrow().len() >= MAX_PAGE_REQUESTS || !self.has_room(bytes) {
            return reject((503, "Service Unavailable"));
        }
        // Each request has one COM deferral owned solely by the UI thread.
        // Never reuse an ID when a controller for this mount is replaced.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = NEXT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: args is the live event on this STA, before the handler returns.
        let deferral = Deferral(unsafe { args.GetDeferral()? });
        self.resources.pending.borrow_mut().insert(
            request,
            PendingResponse {
                head,
                args,
                environment: environment.clone(),
                _deferral: deferral,
            },
        );
        self.post(NativePageEvent::Asset { request, url }, bytes, inbox);
        Ok(())
    }

    pub(in crate::webview) fn asset_reply(
        &self,
        request: u64,
        mime: String,
        bytes: Vec<u8>,
        status: u16,
    ) {
        let pending = self.resources.pending.borrow_mut().remove(&request);
        let Some(pending) = pending else {
            return;
        };
        let response = remote_asset(status, mime, bytes, pending.head, self.ssh);
        let result = match response {
            Ok(asset) => respond(
                &pending.args,
                &pending.environment,
                (200, "OK"),
                Some(asset),
                self.offline,
            ),
            Err(status) => respond(
                &pending.args,
                &pending.environment,
                status,
                None,
                self.offline,
            ),
        };
        if let Err(error) = result {
            tracing::warn!("respond to WebView2 asset request: {error}");
        }
    }

    pub(in crate::webview) fn cancel_resources(&self) {
        let pending = self.resources.pending.take();
        drop(pending);
    }
}

fn remote_asset(
    status: u16,
    mime: String,
    bytes: Vec<u8>,
    head: bool,
    ssh: bool,
) -> std::result::Result<Asset, (i32, &'static str)> {
    if status != 200 {
        return Err(match status {
            403 => (403, "Forbidden"),
            404 => (404, "Not Found"),
            413 => (413, "Content Too Large"),
            503 => (503, "Service Unavailable"),
            _ => (502, "Bad Gateway"),
        });
    }
    if bytes.len() as u64 > MAX_ASSET_BYTES
        || mime.is_empty()
        || mime.len() > 256
        || !mime.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
    {
        return Err((502, "Bad Gateway"));
    }
    Ok(Asset {
        content_type: mime,
        length: bytes.len() as u64,
        body: (!head).then(|| Body::Inline(Arc::new(bytes))),
        ssh,
    })
}

struct PendingResponse {
    head: bool,
    _deferral: Deferral,
    args: ICoreWebView2WebResourceRequestedEventArgs,
    environment: ICoreWebView2Environment,
}

struct Deferral(ICoreWebView2Deferral);

impl Drop for Deferral {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live `ICoreWebView2Deferral` completed once on the WebView2 STA.
        let _ = unsafe { self.0.Complete() };
    }
}

fn respond(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    environment: &ICoreWebView2Environment,
    (status, reason): (i32, &str),
    asset: Option<Asset>,
    offline: bool,
) -> Result<()> {
    let policy = if offline {
        "\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'; frame-src 'none'\r\nX-DNS-Prefetch-Control: off"
    } else if asset.as_ref().is_some_and(|a| a.ssh) {
        "\r\nContent-Security-Policy: default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; worker-src 'none'; frame-src 'none'\r\nX-DNS-Prefetch-Control: off"
    } else {
        ""
    };
    let (content_type, length, stream) = match asset {
        Some(Asset {
            content_type,
            length,
            body,
            ..
        }) => (
            content_type,
            length,
            body.map(|body| body.into_stream(length)),
        ),
        None => ("text/plain".into(), 0, None),
    };
    let headers = HSTRING::from(format!(
        "Content-Type: {content_type}\r\nContent-Length: {length}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store{policy}"
    ));
    // SAFETY: `environment`, `args`, and `stream` are live COM objects on the WebView2 STA.
    unsafe {
        let response = environment.CreateWebResourceResponse(
            stream.as_ref(),
            status,
            &HSTRING::from(reason),
            &headers,
        )?;
        args.SetResponse(&response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use windows::{
        Win32::{
            Foundation::{S_FALSE, S_OK},
            System::Com::{
                IAgileObject, STATFLAG_NONAME, STATSTG, STREAM_SEEK_CUR, STREAM_SEEK_END,
                STREAM_SEEK_SET,
            },
        },
        core::Interface,
    };

    #[test]
    fn remote_metadata_cannot_add_headers_or_issue_redirects() {
        for mime in ["", "text/html\r\nSet-Cookie: forged", "text/css\0"] {
            assert!(matches!(
                remote_asset(200, mime.into(), vec![], false, true),
                Err((502, _))
            ));
        }
        assert!(matches!(
            remote_asset(302, "text/html".into(), vec![], false, true),
            Err((502, _))
        ));
        assert!(matches!(
            remote_asset(503, String::new(), vec![], false, true),
            Err((503, _))
        ));
    }

    #[test]
    fn remote_head_preserves_length_and_ssh_policy_without_a_body() {
        let head = remote_asset(200, "text/css".into(), b"a{}".to_vec(), true, true).unwrap();
        assert_eq!(head.length, 3);
        assert!(head.body.is_none() && head.ssh);
    }

    fn file_stream(path: &std::path::Path) -> anyhow::Result<windows::Win32::System::Com::IStream> {
        let file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        Ok(Body::File(Arc::new(file)).into_stream(length))
    }

    #[test]
    fn file_stream_caps_growth() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("later.txt");
        std::fs::write(&path, b"data")?;
        let stream = file_stream(&path)?;
        assert!(stream.cast::<IAgileObject>().is_ok());

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(b"more")?;
        let mut stat = STATSTG::default();
        // SAFETY: `stream` is a live COM `IStream` and `stat` is a valid out-pointer.
        unsafe { stream.Stat(&mut stat, STATFLAG_NONAME)? };
        assert_eq!(stat.cbSize, 4);
        let mut bytes = [0u8; 8];
        let mut count = 0;
        assert_eq!(
            // SAFETY: `bytes` has 8 writable bytes and `count` is a valid out-pointer.
            unsafe { stream.Read(bytes.as_mut_ptr().cast(), 8, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 4);
        assert_eq!(&bytes[..4], b"data");

        // SAFETY: `stream` is a live COM `IStream`.
        let copy = unsafe { stream.Clone()? };
        // SAFETY: `copy` is a live COM `IStream`.
        unsafe { copy.Seek(1, STREAM_SEEK_SET, None)? };
        assert_eq!(
            // SAFETY: `bytes` has at least 3 writable bytes and `count` is a valid out-pointer.
            unsafe { copy.Read(bytes.as_mut_ptr().cast(), 3, Some(&mut count)) },
            S_OK
        );
        assert_eq!(count, 3);
        assert_eq!(&bytes[..3], b"ata");
        assert_eq!(
            // SAFETY: `bytes` has at least 1 writable byte and `count` is a valid out-pointer.
            unsafe { stream.Read(bytes.as_mut_ptr().cast(), 1, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);
        Ok(())
    }

    #[test]
    fn asset_stream_reads_large_files_and_inline_chunks_across_scratch_boundaries()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("big.bin");
        let payload: Vec<u8> = (0..40_000)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        std::fs::write(&path, &payload)?;

        let file = file_stream(&path)?;
        let mut out = vec![0xAAu8; payload.len() + 16];
        let mut count = 0;
        assert_eq!(
            // SAFETY: `out` has `out.len()` writable bytes and `count` is a valid out-pointer.
            unsafe { file.Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count as usize, payload.len());
        assert_eq!(&out[..payload.len()], payload.as_slice());

        let inline_stream =
            Body::Inline(Arc::new(payload.clone())).into_stream(payload.len() as u64 + 100);
        let mut part = vec![0u8; 20_000];
        assert_eq!(
            // SAFETY: `part` has at least 20_000 writable bytes and `count` is a valid out-pointer.
            unsafe { inline_stream.Read(part.as_mut_ptr().cast(), 20_000, Some(&mut count)) },
            S_OK
        );
        assert_eq!(count, 20_000);
        assert_eq!(part.as_slice(), &payload[..20_000]);

        // SAFETY: `inline_stream` is a live COM `IStream`.
        unsafe { inline_stream.Seek(payload.len() as i64 + 10, STREAM_SEEK_SET, None)? };
        assert_eq!(
            // SAFETY: `part` has at least 16 writable bytes and `count` is a valid out-pointer.
            unsafe { inline_stream.Read(part.as_mut_ptr().cast(), 16, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);

        // Differential seek+read sequence check against a reference slice.
        let ops = [
            (0i64, STREAM_SEEK_SET, 123u32),
            (16_380, STREAM_SEEK_SET, 17_000),
            (-500, STREAM_SEEK_CUR, 1024),
            (-100, STREAM_SEEK_END, 256),
        ];
        for stream in [
            file_stream(&path)?,
            Body::Inline(Arc::new(payload.clone())).into_stream(payload.len() as u64),
        ] {
            for (disp, origin, want) in ops {
                let mut pos = 0u64;
                // SAFETY: `stream` is a live COM `IStream` and `pos` is a valid out-pointer.
                unsafe { stream.Seek(disp, origin, Some(&mut pos))? };
                let mut buf = vec![0u8; want as usize];
                let mut got = 0u32;
                // SAFETY: `buf` has `want` writable bytes and `got` is a valid out-pointer.
                let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), want, Some(&mut got)) };
                let expected_end = (pos as usize + want as usize).min(payload.len());
                let expected = &payload[pos as usize..expected_end];
                assert_eq!(got as usize, expected.len());
                assert_eq!(&buf[..got as usize], expected);
                assert_eq!(hr, if got == want { S_OK } else { S_FALSE });
            }
        }

        // Truncated file shorter than its opened length yields a clean short read.
        std::fs::write(&path, b"short")?;
        let truncated = Body::File(Arc::new(std::fs::File::open(&path)?)).into_stream(128);
        let mut short_buf = vec![0x55u8; 32];
        assert_eq!(
            // SAFETY: `short_buf` has 32 writable bytes and `count` is a valid out-pointer.
            unsafe { truncated.Read(short_buf.as_mut_ptr().cast(), 32, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 5);
        assert_eq!(&short_buf[..5], b"short");
        assert_eq!(
            // SAFETY: `short_buf` has 32 writable bytes and `count` is a valid out-pointer.
            unsafe { truncated.Read(short_buf.as_mut_ptr().cast(), 32, Some(&mut count)) },
            S_FALSE
        );
        assert_eq!(count, 0);
        Ok(())
    }
}
