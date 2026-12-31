use smithay::{
    backend::input::InputTime,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        find_popup_root_surface,
    },
    input::{
        Seat,
        pointer::{Focus, GrabStartData as PointerGrabStartData},
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Resource,
            protocol::{wl_seat, wl_surface::WlSurface, wl_output::WlOutput},
        },
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
        },
    },
};
use glam::{Mat4, Vec3};

use tracing::warn;

use crate::{
    grabs::{CameraPanGrab, MoveSurfaceGrab, ResizeSurfaceGrab, resize_grab::finish_resize_now},
    state::{Backend, State},
    output_store::FullscreenState,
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
        // `State::refresh` would also drop the window once it is dead, but doing it
        // here removes it right away instead of on the next refresh.
        if let Some(window) = self.window_store.find_toplevel(surface.wl_surface()).cloned() {
            self.output_store.take_fullscreen(&window);
            self.window_store.remove_window(&window);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        // The popup is deliberately left where the client asked for it, even if that's outside of the
        // output: the popup should appear in 3d so we let the user figure out how to make it visible for
        // themselves.
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // This would change the pose that the window goes back to after fullscreen
        if is_fullscreen(&surface) { return }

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
        // A fullscreen window has to stay the size of its output
        if is_fullscreen(&surface) { return }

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

    fn fullscreen_request(&mut self, surface: ToplevelSurface, wl_output: Option<WlOutput>) {
    // Use the output the client asked for, otherwise the focused one (which may or may not currently have the window, but that's ok)
    let output = wl_output
        .as_ref()
        .and_then(Output::from_resource)
        .or_else(|| self.get_focused_output());

    // Passing None on to set_fullscreen would unfullscreen the window instead
    let Some(output) = output else {
        warn!("Failed to set fullscreen: there are no outputs");
        // The protocol wants a reply even if we can't fulfill the request
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
        return;
    };

    match self.set_fullscreen(&surface, Some(&output)) {
        Ok(_) => {},
        Err(e) => warn!("Failed to set fullscreen: {}", e),
    }
}

fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
    match self.set_fullscreen(&surface, None) {
        Ok(_) => {},
        Err(e) => warn!("Failed to unset fullscreen: {}", e),
    }
}

}

impl<BackendData: Backend + 'static> State<BackendData> {
    /// Should be called on `WlSurface::commit`
    pub fn handle_commit(self: &mut State<BackendData>, surface: &WlSurface) {
        if let Some(window) = self.window_store.find_toplevel(surface).cloned() {
            let toplevel = window.toplevel().unwrap();

            if !toplevel.is_initial_configure_sent() {
                // The window isn't mapped yet, so it's not visible on any output to take the size from
                let bounds = self.get_focused_output()
                    .and_then(|output| self.output_store.output_geometry(&output))
                    .map(|geo| geo.size);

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

    /// Sets the fullscreen state of the given toplevel surface.
    /// If outputop is None, the surface will be unfullscreened.  If it is Some it will be fullscreened on that output,
    /// replacing any other window that is fullscreen there.
    pub fn set_fullscreen(&mut self, surface: &ToplevelSurface, outputop: Option<&Output>) -> Result<(), &'static str> {
        let result = match outputop {
            Some(output) => self.enter_fullscreen(surface, output),
            None => self.exit_fullscreen(surface),
        };

        // The protocol demands us to always send a configure at a fullscreen
        // request, regardless of we fulfilled or not.  This may not apply
        // for maually triggered changes, but still just in case.
        if surface.is_initial_configure_sent() {
            surface.send_configure();
        }

        result
    }

    /// Only updates the pending state, use `set_fullscreen` to also send it to the client.
    fn enter_fullscreen(&mut self, surface: &ToplevelSurface, output: &Output) -> Result<(), &'static str> {
        // Look up everything that can fail first, so that a failure leaves the current state alone
        let window = self.window_store.find_toplevel(surface.wl_surface()).cloned()
            .ok_or("Window not found for the given surface")?;
        let camera = self.output_store.output_entry(output)
            .ok_or("Output entry not found for fullscreen output")?
            .camera;
        let output_size = self.output_store.output_geometry(output)
            .ok_or("Output geometry not found for fullscreen output")?
            .size;

        // Has to be before getting the window's current size and pose, since it can change them
        self.end_grabs_for_fullscreen(&window, output);

        let window_model = self.window_store.get_entry(&window)
            .ok_or("Window entry not found for fullscreen window")?.model;

        // If the window is already fullscreen (here or on another output), its current size is the
        // fullscreen one, so hold on to the size from before that.
        let (original_size, original_model_matrix) = match self.output_store.take_fullscreen(&window) {
            Some(previous) => (previous.original_size, previous.original_model_matrix),
            None => {
                // If the client picked its own size, save what it picked, since it might not remember it.
                // The geometry is empty if the window hasn't been drawn yet, so then still let the client pick.
                let original_size = surface.with_pending_state(|state| state.size)
                    .or_else(|| Some(window.geometry().size).filter(|size| !size.is_empty()));
                (original_size, window_model.model_matrix)
            },
        };

        // The window itself was taken out above, so anything still here is a different window
        let displaced = self.output_store.output_entry(output)
            .and_then(|oe| oe.fullscreen.as_ref())
            .and_then(|fss| fss.window.toplevel().cloned());
        if let Some(displaced) = displaced {
            // Not fatal: its entry gets replaced below either way
            if let Err(e) = self.set_fullscreen(&displaced, None) {
                warn!("Failed to unfullscreen the previous window: {}", e);
            }
        }

        self.output_store.output_entry_mut(output)
            .ok_or("Output entry not found for fullscreen output")?
            .fullscreen = Some(FullscreenState { window:window.clone(), original_size, original_model_matrix });

        surface.with_pending_state(|state| {
            state.size = Some(output_size);
            state.states.set(xdg_toplevel::State::Fullscreen);
        });
        // set the model matrix to be at the right spot for the fullscreen window
        let focal_length = camera.get_projection_focal_length(output_size.to_f64());
        let window_entry_mut = self.window_store.get_entry_mut(&window)
            .ok_or("Window entry not found for fullscreen window")?;
        let trans_mat = Mat4::from_translation(Vec3::new(0.0, 0.0, -focal_length));
        window_entry_mut.model.model_matrix = camera.get_view().inverse() * trans_mat;

        Ok(())
    }

    /// Ends anything in progress that would move or resize the window, or move the output's camera.
    fn end_grabs_for_fullscreen(&mut self, window: &Window, output: &Output) {
        let pointer = self.pointer();
        let conflicts = pointer.with_grab(|_, grab| {
            grab.downcast_ref::<MoveSurfaceGrab<BackendData>>().is_some_and(|g| g.window() == window)
                || grab.downcast_ref::<ResizeSurfaceGrab<BackendData>>().is_some_and(|g| g.window() == window)
                || grab.downcast_ref::<CameraPanGrab<BackendData>>().is_some_and(|g| g.output() == output)
        }).unwrap_or(false);
        if conflicts {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
            pointer.frame(self);
        }

        // Also needed without a grab, as the client may not have committed the final size yet
        finish_resize_now(&mut self.window_store, window);
    }

    /// Only updates the pending state, use `set_fullscreen` to also send it to the client.
    fn exit_fullscreen(&mut self, surface: &ToplevelSurface) -> Result<(), &'static str> {
        let windowc = self.window_store.find_toplevel(surface.wl_surface())
            .ok_or("Window not found for the given surface")?.clone();
        let window_entry = self.window_store.get_entry_mut(&windowc)
            .ok_or("Window entry not found for fullscreen window")?;
        
        let previous = self.output_store.take_fullscreen(&windowc);

        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            if let Some(fss) = &previous {
                state.size = fss.original_size;
            }
        });
        if let Some(fss) = &previous {
            window_entry.model.model_matrix = fss.original_model_matrix;
        }

        previous.map(|_| ()).ok_or("Failed to find fullscreen output for window")
    }
}


// Private utility functions

/// Whether we last decided that the window is fullscreen, even if the client hasn't caught up yet.
fn is_fullscreen(surface: &ToplevelSurface) -> bool {
    surface.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Fullscreen))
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
