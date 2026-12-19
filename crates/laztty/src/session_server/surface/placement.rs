use super::Pane;
use laztty_core::{
    AnchorKind, InlineTicket, RelativeTo, SurfaceLayout, SurfaceUpdate, TerminalSession,
    WebviewChange, WebviewError,
};
use laztty_surface::{CellSize, SurfaceAnchoring, SurfaceMountLayout, SurfaceUpdateSpec};

fn wire_error(error: WebviewError) -> String {
    match error {
        WebviewError::MalformedInstance => "malformed_instance",
        WebviewError::UnknownInstance => "unknown_instance",
        WebviewError::SizeOutOfRange => "size_out_of_range",
        WebviewError::InvalidRequest => "invalid_request",
        WebviewError::NotMounted => "not_mounted",
        WebviewError::UnknownParent => "unknown_parent",
        WebviewError::NestedParent => "nested_parent",
        WebviewError::ParentScreen => "parent_screen",
        WebviewError::PlacementLimit => "placement_limit",
        WebviewError::OwnerGone => "owner_gone",
    }
    .into()
}

impl Pane {
    fn validate(
        &self,
        terminal: &TerminalSession,
        owner: u64,
        instance: &str,
        interactive: Option<bool>,
    ) -> Result<(), String> {
        if terminal.exited() {
            return Err("owner_gone".into());
        }
        let registration = self
            .sockets
            .registration(instance)
            .ok_or("unknown_instance")?;
        if registration.owner != owner {
            return Err("not_owner".into());
        }
        if interactive == Some(true) && !registration.interactive {
            return Err("invalid_request".into());
        }
        Ok(())
    }

    pub(super) fn place(
        &self,
        terminal: &TerminalSession,
        owner: u64,
        instance: &str,
        size: CellSize,
        layout: SurfaceMountLayout,
    ) -> Result<(), String> {
        self.validate(terminal, owner, instance, layout.interactive)?;
        let anchor = match layout.anchoring {
            SurfaceAnchoring::At { row, col } => AnchorKind::Active { row, col },
            SurfaceAnchoring::Viewport { row, col } => AnchorKind::Viewport { row, col },
            SurfaceAnchoring::RelativeTo {
                instance: parent,
                row,
                col,
            } => {
                let ticket = InlineTicket::parse(parent.as_bytes()).ok_or("malformed_instance")?;
                if self
                    .sockets
                    .registration(&parent)
                    .ok_or("unknown_parent")?
                    .owner
                    != owner
                {
                    return Err("not_owner".into());
                }
                AnchorKind::Relative(RelativeTo {
                    parent: ticket,
                    row,
                    col,
                })
            }
        };
        terminal
            .mount_webview_with(
                instance,
                anchor,
                size.cols,
                size.rows,
                SurfaceLayout {
                    zindex: layout.zindex,
                    offset: layout.offset,
                    interactive: layout.interactive,
                },
            )
            .map_err(wire_error)
    }

    pub(super) fn update(
        &self,
        terminal: &TerminalSession,
        owner: u64,
        instance: &str,
        update: SurfaceUpdateSpec,
    ) -> Result<(), String> {
        self.validate(terminal, owner, instance, update.interactive)?;
        terminal
            .update_webview(
                instance,
                SurfaceUpdate {
                    zindex: update.zindex,
                    offset: update.offset,
                    interactive: update.interactive,
                },
            )
            .map_err(wire_error)
    }

    // Only published layouts reach the upstream focus gate. An update or
    // same-size remount can change the gate without generating a Mounted event.
    pub(super) fn drain_placements(&mut self, terminal: &TerminalSession) {
        let Some(socket) = self.listener.socket_host() else {
            return;
        };
        let (changes, overrides) = terminal.take_webview_state();
        let allows_input = |instance: &str| {
            !overrides
                .iter()
                .any(|(id, enabled)| id == instance && !enabled)
        };
        for change in changes {
            let result = match change {
                WebviewChange::Mounted {
                    instance,
                    rows,
                    cols,
                } => {
                    crate::logging::webview_bootstrap(&instance, "terminal_mounted");
                    let Some(registration) = self.sockets.registration(&instance) else {
                        continue;
                    };
                    let interactive = registration.interactive && allows_input(&instance);
                    socket.placement_mounted_with(&instance, rows, cols, interactive)
                }
                WebviewChange::Unmounted { instance } => {
                    socket.placement_unmounted(instance.as_deref())
                }
                WebviewChange::Evicted { instances } => socket.placements_evicted(&instances),
            };
            if let Err(error) = result {
                tracing::warn!("surface placement: {error:#}");
            }
        }
        for mounted in self.sockets.mounts.values_mut() {
            let interactive = mounted.spec.interactive() && allows_input(&mounted.instance);
            if mounted.interactive != interactive {
                mounted.interactive = interactive;
                if let Err(error) = socket.set_interactive(&mounted.instance, interactive) {
                    tracing::warn!("surface input: {error:#}");
                }
            }
        }
    }
}
