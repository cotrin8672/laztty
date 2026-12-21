mod stream;

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{Inbox, ProtocolPage};
use crate::page_asset::MAX_ASSET_BYTES;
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
        let reject = |status| respond(&args, environment, status, None);
        let head = match method {
            "GET" => false,
            "HEAD" => true,
            _ => return reject((405, "Method Not Allowed")),
        };
        if url != self.url.as_str() {
            return reject((403, "Forbidden"));
        }
        if self.resources.pending.borrow().len() >= MAX_PAGE_REQUESTS {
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
        self.requests.borrow_mut().push(request);
        (inbox.wake)();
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
        let response = received_asset(status, mime, bytes, pending.head);
        let result = match response {
            Ok(asset) => respond(
                &pending.args,
                &pending.environment,
                (200, "OK"),
                Some(asset),
            ),
            Err(status) => respond(&pending.args, &pending.environment, status, None),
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

struct Asset {
    content_type: String,
    length: u64,
    body: Option<Arc<Vec<u8>>>,
}

fn received_asset(
    status: u16,
    mime: String,
    bytes: Vec<u8>,
    head: bool,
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
        body: (!head).then(|| Arc::new(bytes)),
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
) -> Result<()> {
    let policy = "\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; worker-src 'none'; frame-src 'none'\r\nX-DNS-Prefetch-Control: off";
    let (content_type, length, stream) = match asset {
        Some(Asset {
            content_type,
            length,
            body,
            ..
        }) => (
            content_type,
            length,
            body.map(|body| stream::inline_stream(body, length)),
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
    use windows::{
        Win32::{
            Foundation::{S_FALSE, S_OK},
            System::Com::{IAgileObject, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET},
        },
        core::Interface,
    };

    #[test]
    fn remote_metadata_cannot_add_headers_or_issue_redirects() {
        for mime in ["", "text/html\r\nSet-Cookie: forged", "text/css\0"] {
            assert!(matches!(
                received_asset(200, mime.into(), vec![], false),
                Err((502, _))
            ));
        }
        assert!(matches!(
            received_asset(302, "text/html".into(), vec![], false),
            Err((502, _))
        ));
        assert!(matches!(
            received_asset(503, String::new(), vec![], false),
            Err((503, _))
        ));
    }

    #[test]
    fn head_preserves_length_without_a_body() {
        let head = received_asset(200, "text/css".into(), b"a{}".to_vec(), true).unwrap();
        assert_eq!(head.length, 3);
        assert!(head.body.is_none());
    }

    #[test]
    fn asset_stream_reads_and_seeks_across_chunks() -> anyhow::Result<()> {
        let payload: Vec<u8> = (0..40_000)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let inline_stream =
            stream::inline_stream(Arc::new(payload.clone()), payload.len() as u64 + 100);
        let mut count = 0;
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
        let stream = stream::inline_stream(Arc::new(payload.clone()), payload.len() as u64);
        assert!(stream.cast::<IAgileObject>().is_ok());
        {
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

        Ok(())
    }
}
