//! Move grab is the state of the compositor while a client window is being dragged around.
//!
//! e.g. Usually whenever a user clicks on the app's titlebar and starts dragging, the compositor
//! enters a MoveSurfaceGrab state.

use crate::state::{Backend, State};
use crate::window_store::{dragged_window_location, pointer_on_window_plane, pointer_ray};
use glam::Vec2;
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
        PointerInnerHandle, RelativeMotionEvent,
    },
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
};

/// Drags a window around the camera: it follows the pointer while staying at the same distance from
/// the camera and facing it.
pub struct MoveSurfaceGrab<BackendData: Backend + 'static> {
    start_data: PointerGrabStartData<State<BackendData>>,
    window: Window,

    /// The output the grab started on. Its camera is used for the whole grab, even if the pointer
    /// moves on to another output, since switching cameras would make the window jump.
    /// This is the output rather than a copy of its camera, so that panning or config changes during
    /// the grab are picked up.
    output: Output,
    /// The point on the window that was grabbed, in the window's local coordinates.
    grab_local: Vec2,
    /// Distance of the window's center from the camera when the grab started.
    radius: f32,
}

impl<BackendData: Backend + 'static> MoveSurfaceGrab<BackendData> {
    /// Sets up the grab, or returns None if the window can't be moved from where the pointer is.
    pub fn start(
        state: &State<BackendData>,
        start_data: PointerGrabStartData<State<BackendData>>,
        window: Window,
    ) -> Option<Self> {
        let model_matrix = state.window_store.get_entry(&window)?.model.model_matrix;
        let output = state.output_store.output_at_position(start_data.location)?.clone();
        let oe = state.output_store.output_entry(&output)?;
        let grab_local =
            pointer_on_window_plane(start_data.location, &oe.camera, oe.output_geometry()?, model_matrix)?;

        let radius = model_matrix.w_axis.truncate().distance(oe.camera.get_location());
        // There's no direction to face for a window that's at the camera
        if radius < 1.0 {
            return None;
        }

        Some(Self { start_data, window, output, grab_local, radius })
    }

    pub fn window(&self) -> &Window {
        &self.window
    }

    fn move_to_pointer(&self, state: &mut State<BackendData>, pos: Point<f64, Logical>) -> Option<()> {
        let oe = state.output_store.output_entry(&self.output)?;
        let (ray_near, ray_far) = pointer_ray(pos, &oe.camera, oe.output_geometry()?);
        let dir = (ray_far - ray_near).try_normalize()?;

        let camera_loc = oe.camera.get_location();
        let location = dragged_window_location(self.grab_local, self.radius, dir, camera_loc);
        state.window_store.get_entry_mut(&self.window)?.model.set_location(location, Some(camera_loc));
        Some(())
    }
}

impl<BackendData: Backend + 'static> PointerGrab<State<BackendData>> for MoveSurfaceGrab<BackendData> {
    fn motion(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        // None if the window or output is gone, in which case there's nothing to move
        let _ = self.move_to_pointer(data, event.location);
    }

    fn relative_motion(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        // The button is a button code as defined in the
        // Linux kernel's linux/input-event-codes.h header file, e.g. BTN_LEFT.
        const BTN_LEFT: u32 = 0x110;

        if !handle.current_pressed().contains(&BTN_LEFT) {
            // No more buttons are pressed, release the grab.
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut State<BackendData>, handle: &mut PointerInnerHandle<'_, State<BackendData>>) {
        handle.frame(data);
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

    fn start_data(&self) -> &PointerGrabStartData<State<BackendData>> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut State<BackendData>) {}
}
