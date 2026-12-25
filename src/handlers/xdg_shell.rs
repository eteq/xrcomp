use smithay::{
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        find_popup_root_surface,
    },
    //desktop::get_popup_toplevel_coords, // for unconstrain_popup
    input::{
        Seat,
        pointer::{Focus, GrabStartData as PointerGrabStartData},
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Resource,
            protocol::{wl_seat, wl_surface::WlSurface},
        },
    },
    utils::Serial,
    wayland::{
        compositor::with_states,
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            XdgToplevelSurfaceData,
        },
    },
};
use glam::{Mat4, Vec3};

use crate::{
    grabs::{MoveSurfaceGrab, ResizeSurfaceGrab},
    state::{Backend, State},
};

impl<BackendData: Backend + 'static> XdgShellHandler for State<BackendData> {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface);
        let pose = Mat4::from_translation(Vec3::new(0.0, 0.0, -self.config.focal_length_pixels));
        self.window_store.add_window(window, pose);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        // `WindowStore::refresh` would also drop the window once it is dead, but doing it
        // here removes it right away instead of on the next refresh.
        if let Some(window) = self.window_store.find_toplevel(surface.wl_surface()).cloned() {
            self.window_store.remove_window(&window);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat = Seat::from_resource(&seat).unwrap();
        let wl_surface = surface.wl_surface();

        let Some(start_data) = check_grab(&seat, wl_surface, serial) else { return };
        let Some(window) = self.window_store.find_toplevel(wl_surface).cloned() else { return };
        let pointer = seat.get_pointer().unwrap();

        let Some(grab) = MoveSurfaceGrab::start(self, start_data, window) else { return };
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge) {
        let seat = Seat::from_resource(&seat).unwrap();
        let wl_surface = surface.wl_surface();

        let Some(start_data) = check_grab(&seat, wl_surface, serial) else { return };
        let Some(window) = self.window_store.find_toplevel(wl_surface).cloned() else { return };
        let pointer = seat.get_pointer().unwrap();

        // None if e.g. the window's plane can't be hit by the pointer, so there's nothing to drag
        let Some(grab) = ResizeSurfaceGrab::start(self, start_data, window, edges.into()) else { return };

        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
        });
        surface.send_pending_configure();

        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    /// A client wants a popup (e.g. a menu) to take over the input: the popup gets the keyboard
    /// focus, and clicking anywhere outside of the client dismisses it.
    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat: Seat<Self> = Seat::from_resource(&seat).unwrap();
        let popup = PopupKind::Xdg(surface);

        let Ok(root) = find_popup_root_surface(&popup) else { return };
        if self.window_store.find_toplevel(&root).is_none() { return }

        // On failure smithay has already dismissed the popup or sent a protocol error if needed
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else { return };

        let keyboard = seat.get_keyboard();
        let pointer = seat.get_pointer();

        // Don't steal the input from an unrelated grab, e.g. a window being moved. The previous
        // serial is that of the parent menu's grab, which a submenu is allowed to replace.
        let is_ours = |s: Serial| s == serial || Some(s) == grab.previous_serial();
        let keyboard_busy = keyboard.as_ref()
            .and_then(|k| k.with_grab(|s, _| !is_ours(s)))
            .unwrap_or(false);
        let pointer_busy = pointer.as_ref()
            .and_then(|p| p.with_grab(|s, _| !is_ours(s)))
            .unwrap_or(false);
        if keyboard_busy || pointer_busy {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }

        // The keyboard has to go first: replacing a parent menu's pointer grab also ends the
        // keyboard grab if that still has the parent's serial.
        if let Some(keyboard) = keyboard {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = pointer {
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}

fn check_grab<BackendData: Backend + 'static>(
    seat: &Seat<State<BackendData>>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<PointerGrabStartData<State<BackendData>>> {
    let pointer = seat.get_pointer()?;

    if !pointer.has_grab(serial) {
        return None;
    }

    let start_data = pointer.grab_start_data()?;

    let (focus, _) = start_data.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }

    Some(start_data)
}



impl<BackendData: Backend + 'static> State<BackendData> {
    /// Should be called on `WlSurface::commit`
    pub fn handle_commit(self: &mut State<BackendData>, surface: &WlSurface) {
        if let Some(window) = self.window_store.find_toplevel(surface).cloned() {
            let initial_configure_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .initial_configure_sent
            });

            if !initial_configure_sent {
                let bounds = self.output_store
                    .outputs_for_window(&window)
                    .first()
                    .and_then(|output| self.output_store.output_geometry(output))
                    .map(|geo| geo.size);

                let toplevel = window.toplevel().unwrap();
                toplevel.with_pending_state(|state| {
                    state.bounds = bounds;
                    
                });
                toplevel.send_configure();
            }
        }

        self.popups.commit(surface);
        if let Some(popup) = self.popups.find_popup(surface) {
            match popup {
                PopupKind::Xdg(ref xdg) => {
                    if !xdg.is_initial_configure_sent() {
                        xdg.send_configure().expect("initial configure failed");
                    }
                }
                PopupKind::InputMethod(ref _input_method) => {}
            }
        }
    }
    fn unconstrain_popup(&self, _popup: &PopupSurface) {
        // TODO: reimplement
        // let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
        //     return;
        // };
        // let Some(window) = self.window_store.find_toplevel(&root) else {
        //     return;
        // };

        // let output = self.output_store.outputs().next().unwrap();
        // // The output's rectangle on the plane (output_geometry is in pointer space).
        // let mut output_geo = self.output_store.output_geometry(output).unwrap();
        // output_geo.loc -= self.window_store.pointer_to_plane_offset();
        // let window_geo = self.window_store.plane_geometry(window).unwrap();

        // let mut target = output_geo;
        // target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        // target.loc -= window_geo.loc;

        // popup.with_pending_state(|state| {
        //     state.geometry = state.positioner.get_unconstrained_geometry(target);
        // });
    }
}
