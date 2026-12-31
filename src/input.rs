use std::{time::Instant, process::{Child, Command}};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    }, input::{
        keyboard::{FilterResult, Keysym},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent, Focus},
    },
    desktop::Window,
    utils::{SERIAL_COUNTER, Serial},
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
};

use tracing::{info, warn};

use crate::{
    state::{Backend, State},
    grabs::CameraPanGrab,
};
use xrcomp::ipc::CompositorAction;

impl<BackendData: Backend + 'static> State<BackendData> {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time(&event);
                let press_state = event.state();

                let action = self.seat.get_keyboard().unwrap().input::<CompositorAction, _>(
                    self,
                    event.key_code(),
                    press_state,
                    serial,
                    time,
                    |state, modifiers, handle| {
                        if press_state == KeyState::Pressed && state.config.compositor_modifier.matches_state(modifiers) {
                            if handle.raw_syms().contains(&Keysym::from_char(state.config.quit_focused_window_key)) {
                                FilterResult::Intercept(CompositorAction::QuitFocusedWindow)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.quit_compositor_key)) {
                                FilterResult::Intercept(CompositorAction::QuitCompositor)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.reload_config_key)) {
                                FilterResult::Intercept(CompositorAction::ReloadConfig)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.pan_left_key)) {
                                FilterResult::Intercept(CompositorAction::PanLeft)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.pan_right_key)) {
                                FilterResult::Intercept(CompositorAction::PanRight)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.pan_up_key)) {
                                FilterResult::Intercept(CompositorAction::PanUp)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.pan_down_key)) {
                                FilterResult::Intercept(CompositorAction::PanDown)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.camera_pan_grab_key)) {
                                FilterResult::Intercept(CompositorAction::CameraPanGrab)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.start_terminal_key)) {
                                FilterResult::Intercept(CompositorAction::StartTerminal)
                            } else if handle.raw_syms().contains(&Keysym::from_char(state.config.toggle_fullscreen_key)) {
                                FilterResult::Intercept(CompositorAction::ToggleFullscreen)
                            } else {
                                FilterResult::Forward
                            }
                        } else {
                                FilterResult::Forward

                        }
                    },
                );

                if let Some(action) = action {
                    let _ = do_compositor_action(&action, self);
                }
            }
            // Relative motion: emitted by real pointer devices (mice, trackpads) through
            // libinput on the udev backend. There is no absolute position, so we accumulate
            // a delta on top of the pointer's current location.
            InputEvent::PointerMotion { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();

                let location = self.clamp_coords(pointer.current_location() + event.delta());

                let serial = SERIAL_COUNTER.next_serial();
                let under = self.surface_under(location);

                pointer.motion(
                    self,
                    under.clone(),
                    &MotionEvent {
                        location,
                        serial,
                        time: event.time(),
                    },
                );
                pointer.relative_motion(
                    self,
                    under,
                    &RelativeMotionEvent {
                        delta: event.delta(),
                        delta_unaccel: event.delta_unaccel(),
                        time: event.time(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                // There's nothing to be relative to without an output, e.g. the only monitor got unplugged
                let Some(output_geo) = self.output_store.outputs().next()
                    .and_then(|output| self.output_store.output_geometry(output)) else { return };

                let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();

                let serial = SERIAL_COUNTER.next_serial();

                let pointer = self.seat.get_pointer().unwrap();

                let under = self.surface_under(pos);

                // The nested backends never send relative motion, so work it out for the grabs that
                // need it. This can't use the pointer's location, since a grab may hold that still.
                let delta = self.last_absolute_pos.replace(pos)
                    .map(|last| pos - last)
                    .unwrap_or_default();

                pointer.motion(
                    self,
                    under.clone(),
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time(),
                    },
                );
                pointer.relative_motion(
                    self,
                    under,
                    &RelativeMotionEvent {
                        delta,
                        // The host only gives us the accelerated motion
                        delta_unaccel: delta,
                        time: event.time(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();

                let serial = SERIAL_COUNTER.next_serial();

                let button = event.button_code();

                let button_state = event.state();

                let pressed = button_state == ButtonState::Pressed;
                let was_grabbed = pointer.is_grabbed();

                if pressed && !was_grabbed {
                    self.focus_window_under_pointer(serial);
                }

                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time(),
                    },
                );

                // The press ended a grab, i.e. it was a click outside of a popup that dismissed it.
                // It should still focus what was clicked on, like any other click.
                if pressed && was_grabbed && !pointer.is_grabbed() {
                    self.focus_window_under_pointer(serial);
                }

                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                let source = event.source();

                let horizontal_amount = event
                    .amount(Axis::Horizontal)
                    .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
                let vertical_amount = event
                    .amount(Axis::Vertical)
                    .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
                let horizontal_amount_discrete = event.amount_v120(Axis::Horizontal);
                let vertical_amount_discrete = event.amount_v120(Axis::Vertical);

                let mut frame = AxisFrame::new(event.time()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(discrete) = horizontal_amount_discrete {
                        frame = frame.v120(Axis::Horizontal, discrete as i32);
                    }
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(discrete) = vertical_amount_discrete {
                        frame = frame.v120(Axis::Vertical, discrete as i32);
                    }
                }

                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }

                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }

    /// Activates the window under the pointer and gives it the keyboard focus, or clears both if
    /// there's no window there.
    fn focus_window_under_pointer(&mut self, serial: Serial) {
        let pos = self.pointer().current_location();
        let Some(output) = self.output_store.output_at_position(pos) else { return };
        let Some(oe) = self.output_store.output_entry(output) else { return };
        let Some(output_geo) = oe.output_geometry() else { return };

        let window = self.window_store
            .cast_ray_to_first_window(pos, &oe, output_geo)
            .map(|(w, _)| w.clone());

        self.window_store.activate(window.as_ref());
        let focus = window.map(|w| w.toplevel().unwrap().wl_surface().clone());
        self.seat.get_keyboard().unwrap().set_focus(self, focus, serial);
        self.window_store.windows().for_each(|window| {
            window.toplevel().unwrap().send_pending_configure();
        });
    }
}

pub fn do_compositor_action<B: Backend>(action: &CompositorAction, state: &mut State<B>) -> Result<(), ()> {
    match action {
        CompositorAction::QuitFocusedWindow => { quit_focused_window(state) },
        CompositorAction::QuitCompositor => { quit_compositor(state) },
        CompositorAction::ReloadConfig => { 
            let res = state.reload_config();
            if res.is_ok() { Ok(()) } else { Err(()) }  
         },
        CompositorAction::PanLeft => { pan_camera_vp(state, PanDirection::Left, state.config.pan_scaling * state.config.pan_step_fraction) },
        CompositorAction::PanRight => { pan_camera_vp(state, PanDirection::Right, state.config.pan_scaling * state.config.pan_step_fraction) },
        CompositorAction::PanUp => { pan_camera_vp(state, PanDirection::Up, state.config.pan_scaling * state.config.pan_step_fraction) },
        CompositorAction::PanDown => { pan_camera_vp(state, PanDirection::Down, state.config.pan_scaling * state.config.pan_step_fraction) },
        CompositorAction::CameraPanGrab => { camera_pan_grab(state) },
        CompositorAction::StartTerminal => { match start_terminal(state) {
            Ok(c) => {
                info!("Started terminal with PID: {}", c.id());
                Ok(())
            },
            Err(e) => {
                warn!("Failed to start terminal: {:?}", e);
                Err(())
            }
        } },
        CompositorAction::ToggleFullscreen => { 
            if let Some(fwin) = state.get_focused_window() {
                toggle_fullscreen_window(state, &fwin)
            } else {
                Err(())
            }
        },
    }
}

fn quit_focused_window<B: Backend>(state: &mut State<B>) -> Result<(), ()> {
    if let Some(foucused) = state.get_focused_window() {
        if let Some(toplevel) = foucused.toplevel() {
            toplevel.send_close();
            return Ok(());
        }
    }
    Err(())
}

fn quit_compositor<B: Backend>(state: &mut State<B>) -> Result<(), ()> {
    if state.config.quit_compositor_key_timeout_ms == 0 {
        state.running = false;
        return Ok(());
    }

    if let Some(lastpress) = state.quit_key_lastpress {
        if lastpress.elapsed().as_millis() < state.config.quit_compositor_key_timeout_ms as u128 {
            state.running = false;
        }
    }

    state.quit_key_lastpress = Some(Instant::now());

    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub enum PanDirection {
    Left,
    Right,
    Up,
    Down,
}

fn pan_camera_vp<B: Backend>(state: &mut State<B>, direction: PanDirection, rads: f64) -> Result<(), ()> {
    if let Some(output) = state.get_focused_output() {
        if let Some(oe) = state.output_store.output_entry_mut(&output) {
            // The fullscreen window is placed in front of where the camera is now, so it can't move
            if oe.fullscreen.is_some() { return Err(()); }

            match direction {
                PanDirection::Left => { oe.camera.yaw(-rads as f32); },
                PanDirection::Right => { oe.camera.yaw(rads as f32); },
                PanDirection::Up => { oe.camera.pitch(rads as f32); },
                PanDirection::Down => { oe.camera.pitch(-rads as f32); },
            }
            return Ok(());
        }
    }
    Err(())
}

fn camera_pan_grab<B: Backend>(state: &mut State<B>) -> Result<(), ()> {
    if let Some(output) = state.get_focused_output() {
        let pointer = state.pointer();
        let Some(output_entry) = state.output_store.output_entry(&output) else {
            return Err(());
        };

        if let Some(grab) = CameraPanGrab::start(&pointer, output_entry, state.config.pan_scaling) {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.set_grab(state, grab, serial, Focus::Clear);
            return Ok(());
        };
    }
    Err(())
}

fn start_terminal<B: Backend>(state: &mut State<B>) -> std::io::Result<Child> {
    let cmd_args: Vec<&str> = state.config.start_terminal_command.split_whitespace().collect();
    let mut cmd = Command::new(cmd_args[0]);
    for arg in &cmd_args[1..] {
        cmd.arg(arg);
    }
    cmd.spawn()
}

fn toggle_fullscreen_window<B: Backend>(state: &mut State<B>, window: &Window) -> Result<(), ()> {
    if let Some(toplevel) = window.toplevel() {
        let is_fullscreen = toplevel.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Fullscreen));

        let res = if is_fullscreen {
            state.set_fullscreen(&toplevel, None)
        } else {
            // Without any outputs there's nothing to fullscreen on, and None would mean unfullscreen
            let output = state.get_focused_output().ok_or(())?;
            state.set_fullscreen(&toplevel, Some(&output))
        };
        return res.map_err(|_e| { () });
    }
    Err(())
}