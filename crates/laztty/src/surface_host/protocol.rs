//! Private server ↔ host transport. Orzma's opaque types intentionally
//! don't implement Serialize. Preserve their public values at this boundary.
use super::{HostCommand, Input, NativePageEvent};
use laztty_surface::{ForwardChord, MountSpec, Navigation, PageOutcome, PlacementSize};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub(super) struct Packet {
    pub id: u64,
    pub action: Action,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Form(PathBuf, (u32, u32)),
    Mount(Mount, Option<Asset>, (u32, u32)),
    Resize((u32, u32)),
    Capture(bool),
    Input(Input),
    Close,
    Navigate(Destination),
    Reply(String, PageOutcome),
    Event(String, Value),
    ForwardKeys(Vec<Chord>),
}

#[derive(Serialize, Deserialize)]
pub(super) enum Asset {
    Directory(usize),
    Inline(String),
}

#[derive(Serialize, Deserialize)]
pub(super) enum Destination {
    To(String),
    Back,
    Forward,
    Reload,
}

impl From<Destination> for Navigation {
    fn from(dest: Destination) -> Self {
        match dest {
            Destination::To(url) => Self::To(url),
            Destination::Back => Self::Back,
            Destination::Forward => Self::Forward,
            Destination::Reload => Self::Reload,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Chord(Vec<String>, String);
impl From<&ForwardChord> for Chord {
    fn from(value: &ForwardChord) -> Self {
        Self(value.mods().to_vec(), value.key().to_owned())
    }
}
impl From<Chord> for ForwardChord {
    fn from(Chord(mods, key): Chord) -> Self {
        Self::new(mods, key)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Mount {
    handle: String,
    url: String,
    interactive: bool,
    bridged: bool,
    preload: Vec<String>,
    forward: Vec<Chord>,
    rows: u16,
    cols: u16,
}

impl From<MountSpec> for Mount {
    fn from(spec: MountSpec) -> Self {
        Self {
            handle: spec.handle().as_str().to_owned(),
            url: spec.url().to_owned(),
            interactive: spec.interactive(),
            bridged: spec.bridged(),
            preload: spec.preload().to_vec(),
            forward: spec.forward_keys().iter().map(Chord::from).collect(),
            rows: spec.size().rows,
            cols: spec.size().cols,
        }
    }
}
impl From<Mount> for MountSpec {
    fn from(spec: Mount) -> Self {
        Self::new(
            spec.handle.as_str().into(),
            spec.url,
            PlacementSize {
                rows: spec.rows,
                cols: spec.cols,
            },
        )
        .with_interactive(spec.interactive)
        .with_bridge(spec.bridged)
        .with_preload(spec.preload)
        .with_forward_keys(spec.forward.into_iter().map(Into::into).collect())
    }
}

impl Packet {
    pub fn new(cmd: HostCommand, asset: Option<Asset>) -> Self {
        let (id, action) = match cmd {
            HostCommand::Form { id, path, size } => (id, Action::Form(path, size)),
            HostCommand::Mount { id, spec, size, .. } => {
                (id, Action::Mount(spec.into(), asset, size))
            }
            HostCommand::Resize { id, size } => (id, Action::Resize(size)),
            HostCommand::Capture { id, visible } => (id, Action::Capture(visible)),
            HostCommand::Input { id, input } => (id, Action::Input(input)),
            HostCommand::Close { id } => (id, Action::Close),
            HostCommand::Navigate { id, navigation } => (
                id,
                Action::Navigate(match navigation {
                    Navigation::To(url) => Destination::To(url),
                    Navigation::Back => Destination::Back,
                    Navigation::Forward => Destination::Forward,
                    Navigation::Reload => Destination::Reload,
                }),
            ),
            HostCommand::Reply {
                id,
                page_req,
                outcome,
            } => (id, Action::Reply(page_req, outcome)),
            HostCommand::Event { id, event, payload } => (id, Action::Event(event, payload)),
            HostCommand::ForwardKeys { id, keys } => (
                id,
                Action::ForwardKeys(keys.iter().map(Chord::from).collect()),
            ),
        };
        Self { id, action }
    }
}

// NativePageEvent's public JSON decoder deliberately ignores URL and key
// notifications. Never extend the set of events a document can submit.
#[derive(Serialize, Deserialize)]
pub(super) enum PageEvent {
    Call(String, String, Value),
    Emit(String, Value),
    UrlChanged(String),
    ForwardKey(Chord, u8, u16, Option<char>),
}

impl From<NativePageEvent> for PageEvent {
    fn from(event: NativePageEvent) -> Self {
        match event {
            NativePageEvent::Call {
                page_req,
                method,
                params,
            } => Self::Call(page_req, method, params),
            NativePageEvent::Emit { event, payload } => Self::Emit(event, payload),
            NativePageEvent::UrlChanged(url) => Self::UrlChanged(url),
            NativePageEvent::ForwardKey {
                chord,
                scan,
                repeats,
                text,
            } => Self::ForwardKey((&chord).into(), scan, repeats, text),
        }
    }
}
impl From<PageEvent> for NativePageEvent {
    fn from(event: PageEvent) -> Self {
        match event {
            PageEvent::Call(page_req, method, params) => Self::Call {
                page_req,
                method,
                params,
            },
            PageEvent::Emit(event, payload) => Self::Emit { event, payload },
            PageEvent::UrlChanged(url) => Self::UrlChanged(url),
            PageEvent::ForwardKey(chord, scan, repeats, text) => Self::ForwardKey {
                chord: chord.into(),
                scan,
                repeats,
                text,
            },
        }
    }
}

impl From<super::HostEvent<PageEvent>> for super::HostEvent {
    fn from(event: super::HostEvent<PageEvent>) -> Self {
        use super::HostEvent::*;
        match event {
            Protocol { id, event } => Protocol {
                id,
                event: event.into(),
            },
            Frame { id, frame } => Frame { id, frame },
            Ready { id } => Ready { id },
            Submitted { id, value } => Submitted { id, value },
            Failed { id } => Failed { id },
            Exited => Exited,
        }
    }
}
