//! The xdg-decoration protocol: tells clients not to draw their own titlebars and borders.
//!
//! We always pick server-side decorations, but "server-side" just means "not the client's job":
//! xrcomp doesn't currently draw any, so these windows are borderless. Clients that don't support
//! this protocol will still draw their own.

use smithay::{
    reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    wayland::shell::xdg::{ToplevelSurface, decoration::XdgDecorationHandler},
};

use crate::state::{Backend, State};

impl<BackendData: Backend + 'static> XdgDecorationHandler for State<BackendData> {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        set_server_side(&toplevel);
    }

    // The protocol lets the compositor overrule the client's preference, so ignore the mode.
    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: Mode) {
        set_server_side(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        set_server_side(&toplevel);
    }
}

fn set_server_side(toplevel: &ToplevelSurface) {
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(Mode::ServerSide);
    });

    // Usually this runs before the window's first commit. In that case leave the sending to
    // `State::handle_commit`: a configure sent from here would count as the initial one, and
    // the window would never get its bounds.
    if toplevel.is_initial_configure_sent() {
        toplevel.send_configure();
    }
}
