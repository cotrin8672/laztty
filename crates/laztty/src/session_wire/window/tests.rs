use super::*;
use crate::session_wire::{Lane, Reply, write_window};
use serde::Serialize;
use std::sync::Mutex;
const PACKET: usize = 64 * 1024 - 4;
use std::collections::VecDeque;

fn packets<T: Serialize>(value: &T, codec: WireCodec, lane: Lane) -> VecDeque<Vec<u8>> {
    let data = Mutex::new(Vec::new());
    write_window(&data, codec, lane, value).unwrap();
    let data = data.into_inner().unwrap();
    let mut packets = VecDeque::new();
    let mut bytes = data.as_slice();
    while !bytes.is_empty() {
        let len = u16::from_le_bytes(bytes[..2].try_into().unwrap()) as usize;
        packets.push_back(bytes[..len + 4].to_vec());
        bytes = &bytes[len + 4..];
    }
    packets
}

fn reply() -> WindowReply {
    WindowReply {
        link: None,
        dnd: vec![],
        view: Reply::Unchanged,
        clipboard: None,
        copied: None,
        notice: None,
        clipboard_read: None,
        program_prompt: None,
    }
}

#[test]
fn a_push_can_precede_poll_or_interrupt_large_assets_and_views() {
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let event = |action| WindowPush {
            pane: 3,
            id: 7,
            generation: 11,
            action,
        };
        let mut asset = packets(
            &event(PagePush::Asset {
                request: 5,
                mime: "text/html".into(),
                bytes: vec![0xca; PACKET * 2],
                status: 200,
            }),
            codec,
            Lane::Asset,
        );
        let mut view = packets(
            &WindowReply {
                copied: Some("x".repeat(PACKET + 9)),
                ..reply()
            },
            codec,
            Lane::View,
        );
        let mut wire = Vec::new();
        wire.extend(asset.pop_front().unwrap());
        wire.extend(view.pop_front().unwrap());
        let call = event(PagePush::Reply {
            page_req: "o0".into(),
            outcome: Ok("saved".into()),
        });
        wire.extend(
            packets(&call, codec, Lane::Control)
                .make_contiguous()
                .concat(),
        );
        wire.extend(view.make_contiguous().concat());
        wire.extend(asset.make_contiguous().concat());
        wire.extend(
            packets(&reply(), codec, Lane::View)
                .make_contiguous()
                .concat(),
        );
        let mut input = wire.as_slice();
        let mut reader = WindowReader::default();
        let mut got = Vec::new();
        let mut deliver = |p: WindowPush| {
            got.push(p.action);
            Ok(())
        };
        assert_eq!(
            reader
                .read(&mut input, codec, &mut deliver)
                .unwrap()
                .copied
                .unwrap()
                .len(),
            PACKET + 9
        );
        assert!(matches!(got.as_slice(),[PagePush::Reply{outcome:Ok(v), ..}] if v=="saved"));
        let second = reader
            .read(&mut input, codec, |p| {
                got.push(p.action);
                Ok(())
            })
            .unwrap();
        assert!(matches!(second.view, Reply::Unchanged));
        assert!(
            matches!(got.pop(),Some(PagePush::Asset{request:5,bytes,status:200,..}) if bytes==vec![0xca;PACKET*2])
        );
        assert!(input.is_empty());
    }
}

#[test]
fn rejects_ill_ordered_and_empty_fragments() {
    for header in [0u32, 3 << 30 | 1, 1 << 16 | 1, 0xffff] {
        let mut input = header.to_le_bytes().to_vec();
        input.push(0);
        let err = WindowReader::default()
            .read(&mut input.as_slice(), WireCodec::Binary, |_| panic!())
            .err()
            .unwrap();
        assert!(err.to_string().contains("window"));
    }
}
