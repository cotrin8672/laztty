use super::super::wire::{self, Ref};
use super::*;
use base64::Engine;
use flate2::{Compression, write::ZlibEncoder};
use std::{io::Write, num::NonZeroU32};

fn request(id: u32) -> Transfer {
    Transfer {
        reference: Ref::Id(NonZeroU32::new(id).unwrap()),
        format: Format::Html,
        compressed: false,
        placement: None,
    }
}

fn compress(input: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn competition_does_not_replace_transfer_and_final_commits() {
    let now = Instant::now();
    let mut upload = Upload::default();
    assert!(
        upload
            .start(request(1), Quiet::None, true, b"PGI+", now)
            .unwrap()
            .is_none()
    );
    let err = upload
        .start(request(2), Quiet::None, false, b"SGk=", now)
        .unwrap_err();
    assert_eq!(err.code, Code::Busy);
    assert_eq!(err.request, Some(request(2)));
    let doc = upload
        .next(Some(Quiet::Errors), false, b"eDwvYj4=", now)
        .unwrap()
        .unwrap();
    assert_eq!(doc.request, request(1));
    assert_eq!(doc.quiet, Quiet::Errors);
    assert_eq!(doc.text, "<b>x</b>");
    assert_eq!(
        upload.next(None, false, b"eA==", now).unwrap_err().code,
        Code::NotFound
    );
}

#[test]
fn invalid_chunks_and_expiration_drop_only_uncommitted_data() {
    let now = Instant::now();
    let mut upload = Upload::default();
    assert_eq!(
        upload
            .start(request(1), Quiet::None, true, b"eA==", now)
            .unwrap_err()
            .code,
        Code::Invalid
    );
    upload
        .start(request(1), Quiet::None, true, b"PGI+", now)
        .unwrap();
    assert_eq!(
        upload.next(None, false, b"!", now).unwrap_err().code,
        Code::Invalid
    );
    upload
        .start(request(1), Quiet::None, true, b"PGI+", now)
        .unwrap();
    assert_eq!(
        upload
            .next(None, false, b"eA==", now + IDLE_LIMIT)
            .unwrap_err()
            .code,
        Code::NotFound
    );
    upload
        .start(request(1), Quiet::None, true, b"PGI+", now)
        .unwrap();
    upload.abort();
    assert_eq!(
        upload.next(None, false, b"eA==", now).unwrap_err().code,
        Code::NotFound
    );
}

#[test]
fn compressed_document_requires_complete_single_stream_and_valid_unicode() {
    let compressed = compress("<p>光</p>".as_bytes());
    assert_eq!(
        document(Format::Html, true, compressed.clone()),
        Ok("<p>光</p>".into())
    );
    // An incomplete stream must terminate with EINVAL, not merely outlive
    // the mutation runner. A stuck worker belongs only to this test process.
    let truncated = compressed[..compressed.len() - 1].to_vec();
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(document(Format::Html, true, truncated));
    });
    assert_eq!(
        recv.recv_timeout(std::time::Duration::from_secs(3))
            .expect("short truncated zlib fixture must finish"),
        Err(Code::Invalid)
    );
    let mut trailing = compressed;
    trailing.push(0);
    assert_eq!(document(Format::Html, true, trailing), Err(Code::Invalid));
    assert_eq!(
        document(Format::Html, false, vec![0xff]),
        Err(Code::Invalid)
    );
}

#[test]
fn transfer_and_expansion_have_exact_independent_limits() {
    const DOCUMENT_LIMIT: usize = 4 * 1024 * 1024;
    let too_large = compress(&vec![b'a'; DOCUMENT_LIMIT + 1]);
    assert_eq!(document(Format::Html, true, too_large), Err(Code::Full));
    let exactly = compress(&vec![b'a'; DOCUMENT_LIMIT]);
    assert_eq!(
        document(Format::Html, true, exactly).unwrap().len(),
        DOCUMENT_LIMIT
    );
    let mut bytes = vec![b'a'; DOCUMENT_LIMIT - 1];
    assert_eq!(
        append(&mut bytes, false, STANDARD.encode(b"z").as_bytes()),
        Ok(())
    );
    assert_eq!(
        append(&mut bytes, false, STANDARD.encode(b"!").as_bytes()),
        Err(Code::Full)
    );
    assert_eq!(bytes.len(), DOCUMENT_LIMIT);
}

#[test]
fn accepts_base64_for_a_compressed_document() {
    let now = Instant::now();
    let mut upload = Upload::default();
    let Transfer {
        reference,
        placement,
        ..
    } = request(1);
    let req = Transfer {
        reference,
        placement,
        format: wire::Format::Html,
        compressed: true,
    };
    let text = "<b>図</b>";
    let encoded = STANDARD.encode(compress(text.as_bytes()));
    assert_eq!(
        upload
            .start(req, Quiet::None, false, encoded.as_bytes(), now)
            .unwrap()
            .unwrap()
            .text,
        text
    );
}

#[test]
fn inflate_must_consume_input_or_produce_output_on_each_unfinished_step() {
    assert!(stalled(5, 5, 0));
    assert!(!stalled(5, 6, 0));
    assert!(!stalled(5, 5, 1));
    assert!(!stalled(5, 6, 1));
}
