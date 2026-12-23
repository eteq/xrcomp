use std::time::Instant;

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    }, input::{
        keyboard::{FilterResult, Keysym},
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::SERIAL_COUNTER,
};

use crate::state::{Backend, State};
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
                let output = self.output_store.outputs().next().unwrap();

                let output_geo = self.output_store.output_geometry(output).unwrap();

                let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();

                let serial = SERIAL_COUNTER.next_serial();

                let pointer = self.seat.get_pointer().unwrap();

                let under = self.surface_under(pos);

                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let keyboard = self.seat.get_keyboard().unwrap();

                let serial = SERIAL_COUNTER.next_serial();

                let button = event.button_code();

                let button_state = event.state();

                if ButtonState::Pressed == button_state && !pointer.is_grabbed() {
                    if let Some(output) = self.output_store.output_at_position(pointer.current_location()) {
                        if let Some(oe) = self.output_store.output_entry(output) {
                            if let Some(window) = self.window_store.cast_ray_to_first_window(pointer.current_location(), 
                                &oe.camera, oe.output_geometry().unwrap())
                                .map(|(w, _)| w.clone()) {
                                self.window_store.activate(Some(&window));
                                keyboard.set_focus(
                                    self,
                                    Some(window.toplevel().unwrap().wl_surface().clone()),
                                    serial,
                                );
                                self.window_store.windows().for_each(|window| {
                                    window.toplevel().unwrap().send_pending_configure();
                                });
                            } else {
                                self.window_store.activate(None);
                                self.window_store.windows().for_each(|window| {
                                    window.toplevel().unwrap().send_pending_configure();
                                });
                                keyboard.set_focus(self, Option::<WlSurface>::None, serial);
                            }
                        }
                    }
                };

                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time(),
                    },
                );
                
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
}

pub fn do_compositor_action<B: Backend>(action: &CompositorAction, state: &mut State<B>) -> Result<(), ()> {
    match action {
        CompositorAction::QuitFocusedWindow => { quit_focused_window(state) },
        CompositorAction::QuitCompositor => { quit_compositor(state) },
        CompositorAction::ReloadConfig => { 
            let res = state.reload_config();
            if res.is_ok() { Ok(()) } else { Err(()) }  
         },
        CompositorAction::PanLeft => { pan_camera_vp(state, PanDirection::Left, state.config.pan_step_deg) },
        CompositorAction::PanRight => { pan_camera_vp(state, PanDirection::Right, state.config.pan_step_deg) },
        CompositorAction::PanUp => { pan_camera_vp(state, PanDirection::Up, state.config.pan_step_deg) },
        CompositorAction::PanDown => { pan_camera_vp(state, PanDirection::Down, state.config.pan_step_deg) },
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

fn pan_camera_vp<B: Backend>(state: &mut State<B>, direction: PanDirection, degs: f32) -> Result<(), ()> {
    if let Some(output) = state.get_focused_output() {
        if let Some(oe) = state.output_store.output_entry_mut(&output) {
            let rads = degs.to_radians();
            match direction {
                PanDirection::Left => { oe.camera.yaw(-rads); },
                PanDirection::Right => { oe.camera.yaw(rads); },
                PanDirection::Up => { oe.camera.pitch(rads); },
                PanDirection::Down => { oe.camera.pitch(-rads); },
            }
            return Ok(());
        }
    }
    Err(())
}