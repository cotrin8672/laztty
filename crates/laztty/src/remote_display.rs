//! Resume input only once the connected client has displayed its snapshot.
pub(crate) fn ready(awaiting_paint: bool, displayed: bool) -> bool {
    awaiting_paint && displayed
}
