//! A grab for the state of the compositor when the user is interactively 
//! moving the camera via a pointer.

use crate::state::{Backend, State};
use smithay::{
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, MotionEvent, PointerGrab,
        PointerInnerHandle, RelativeMotionEvent, PointerHandle, GrabStartData as PointerGrabStartData,
    },
    backend::input::InputTime,
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

pub struct CameraPanGrab<BackendData: Backend + 'static> {
    start_data: PointerGrabStartData<State<BackendData>>,
    /// The output the grab started on. That's the camera that gets updated.
    output: Output,
    /// The scaling factor for converting pointer movement (in fractions of the screen size) to camera rotation in radians.
    pan_scaling: f64,
}

impl<BackendData: Backend + 'static> CameraPanGrab<BackendData> {
    /// Sets up the grab, or returns None if the grab cannot be started.
    pub fn start(
        pointer: &PointerHandle<State<BackendData>>,
        output: Output,
        pan_scaling: f64,
    ) -> Option<Self> {
        let start_data = PointerGrabStartData {
            focus: None,
            button: 0,
            location: pointer.current_location(),
        };
        Some(Self { start_data, output, pan_scaling })
    }

    /// Pan the camera based on the relative movement deltas.
    ///
    /// `delta_x` and `delta_y` are the normalized movement deltas relative to the output size.
    fn do_pan(&self, state: &mut State<BackendData>, delta_x: f64, delta_y: f64) {
        if let Some(oe) = state.output_store.output_entry_mut(&self.output) {
            let mut xrad = -delta_x * self.pan_scaling;
            let mut yrad = delta_y * self.pan_scaling;
            if state.config.invert_camera_pan {
                xrad *= -1.0;
                yrad *= -1.0;
            }
            oe.camera.yaw(xrad as f32);
            oe.camera.pitch(yrad as f32);
        }
    }

    fn finish_grab(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        serial: Serial,
        time: InputTime,
    ) {
        let location = self.start_data.location;
        handle.unset_grab(self, data, serial, time, false);
        let focus = data.surface_under(location);
        handle.motion(data, focus, &MotionEvent { location, serial, time });
    }
}

impl<BackendData: Backend + 'static> PointerGrab<State<BackendData>> for CameraPanGrab<BackendData> {
    fn frame(&mut self, data: &mut State<BackendData>, handle: &mut PointerInnerHandle<'_, State<BackendData>>) {
        handle.frame(data);
    }

    fn start_data(&self) -> &PointerGrabStartData<State<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut State<BackendData>) {}

    fn motion(
        &mut self,
        _data: &mut State<BackendData>,
        _handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        _event: &MotionEvent,
    ) {
        // Do not handle motion at all since all panning is relative motion
    }

    fn relative_motion(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        let Some(ogeo) = data.output_store.output_geometry(&self.output) else {
            // The output is gone (e.g. unplugged), so there's no camera left to pan
            self.finish_grab(data, handle, SERIAL_COUNTER.next_serial(), event.time);
            return;
        };
        let dx = event.delta.x / ogeo.size.w as f64;
        let dy = event.delta.y / ogeo.size.h as f64;
        self.do_pan(data, dx, dy);

        //don't forward on relative_motion since the grab should be handling it anyway
    }

    fn button(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &ButtonEvent,
    ) {
        // Do *not* forward the button event to the underlying pointer, since the grab is active.
        // But all the buttons released means a click finished, which we use to trigger an end to the grab.
        if handle.current_pressed().is_empty() {
            self.finish_grab(data, handle, event.serial, event.time);
        }
    }

    // The handlers below just forward on the events to the underlying pointer.

    fn axis(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }
}
    
pub fn is_pointer_camera_panning<B: Backend + 'static>(pointer: &PointerHandle<State<B>>) -> bool {
    pointer
    .with_grab(|_, g| g.is::<CameraPanGrab<B>>())
    .unwrap_or(false)
}
