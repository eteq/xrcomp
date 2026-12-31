//! Resize grab is the state of the compositor while a client window is being resized.
//!
//! e.g. Usually whenever a user clicks on the app's border and starts dragging, the compositor
//! enters a ResizeSurfaceGrab state.

use crate::state::{Backend, State};
use crate::window_store::{WindowStore, pointer_on_window_plane};
use glam::{Mat4, Vec2, Vec3};
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
        PointerInnerHandle, RelativeMotionEvent,
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point, Serial, Size},
    wayland::{compositor, shell::xdg::SurfaceCachedState},
};
use std::cell::RefCell;

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct ResizeEdge: u32 {
        const TOP          = 0b0001;
        const BOTTOM       = 0b0010;
        const LEFT         = 0b0100;
        const RIGHT        = 0b1000;

        const TOP_LEFT     = Self::TOP.bits() | Self::LEFT.bits();
        const BOTTOM_LEFT  = Self::BOTTOM.bits() | Self::LEFT.bits();

        const TOP_RIGHT    = Self::TOP.bits() | Self::RIGHT.bits();
        const BOTTOM_RIGHT = Self::BOTTOM.bits() | Self::RIGHT.bits();
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdge {
    #[inline]
    fn from(x: xdg_toplevel::ResizeEdge) -> Self {
        Self::from_bits(x as u32).unwrap()
    }
}

/// Upper limit for either side of a window while resizing. When a window is seen nearly edge-on a
/// tiny pointer motion covers a huge distance on its plane, which clients can't allocate buffers for.
const MAX_WINDOW_SIDE: i32 = 8192;

pub struct ResizeSurfaceGrab<BackendData: Backend + 'static> {
    start_data: PointerGrabStartData<State<BackendData>>,
    window: Window,

    edges: ResizeEdge,

    /// The output the grab started on. Its camera is used for the whole grab, even if the pointer
    /// moves on to another output, since switching cameras would make the size jump.
    /// This is the output rather than a copy of its camera, so that panning or config changes during
    /// the grab are picked up.
    output: Output,
    /// Where the grab started on the window's plane, in the local coordinates of `initial.model_matrix`.
    start_local: Vec2,
    initial: InitialPlacement,
    last_window_size: Size<i32, Logical>,
}

impl<BackendData: Backend + 'static> ResizeSurfaceGrab<BackendData> {
    /// Sets up the grab, or returns None if the window can't be resized from where the pointer is.
    pub fn start(
        state: &State<BackendData>,
        start_data: PointerGrabStartData<State<BackendData>>,
        window: Window,
        edges: ResizeEdge,
    ) -> Option<Self> {
        let initial = InitialPlacement {
            model_matrix: state.window_store.get_entry(&window)?.model.model_matrix,
            size: window.geometry().size,
        };
        let output = state.output_store.output_at_position(start_data.location)?.clone();
        let start_local = pointer_local(state, &output, start_data.location, &initial)?;

        ResizeSurfaceState::with(window.toplevel()?.wl_surface(), |state| {
            *state = ResizeSurfaceState::Resizing { edges, initial };
        });

        Some(Self {
            start_data,
            window,
            edges,
            output,
            start_local,
            initial,
            last_window_size: initial.size,
        })
    }

    pub fn window(&self) -> &Window {
        &self.window
    }
}

/// The pointer-space point `pos` as seen through `output`, projected onto the plane the window was
/// on when the grab started.
fn pointer_local<BackendData: Backend + 'static>(
    state: &State<BackendData>,
    output: &Output,
    pos: Point<f64, Logical>,
    initial: &InitialPlacement,
) -> Option<Vec2> {
    let oe = state.output_store.output_entry(output)?;
    pointer_on_window_plane(pos, &oe.camera, oe.output_geometry()?, initial.model_matrix)
}

impl<BackendData: Backend + 'static> PointerGrab<State<BackendData>> for ResizeSurfaceGrab<BackendData> {
    fn motion(
        &mut self,
        data: &mut State<BackendData>,
        handle: &mut PointerInnerHandle<'_, State<BackendData>>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        if !self.window.alive() {
            handle.unset_grab(self, data, event.serial, event.time, true);
            return;
        }

        // Keep the last size while the pointer is somewhere that doesn't hit the window's plane
        let Some(local) = pointer_local(data, &self.output, event.location, &self.initial) else {
            return;
        };
        // World units are logical pixels, so this is directly the change in window size
        let delta = local - self.start_local;

        let mut new_window_width = self.initial.size.w;
        let mut new_window_height = self.initial.size.h;

        // Note that y is up here, unlike in pointer space
        if self.edges.intersects(ResizeEdge::RIGHT) {
            new_window_width = (self.initial.size.w as f32 + delta.x).round() as i32;
        } else if self.edges.intersects(ResizeEdge::LEFT) {
            new_window_width = (self.initial.size.w as f32 - delta.x).round() as i32;
        }
        if self.edges.intersects(ResizeEdge::TOP) {
            new_window_height = (self.initial.size.h as f32 + delta.y).round() as i32;
        } else if self.edges.intersects(ResizeEdge::BOTTOM) {
            new_window_height = (self.initial.size.h as f32 - delta.y).round() as i32;
        }

        let (min_size, max_size) =
            compositor::with_states(self.window.toplevel().unwrap().wl_surface(), |states| {
                let mut guard = states.cached_state.get::<SurfaceCachedState>();
                let data = guard.current();
                (data.min_size, data.max_size)
            });

        // 0 means the client has no maximum
        let max_width = if max_size.w == 0 { MAX_WINDOW_SIDE } else { max_size.w.min(MAX_WINDOW_SIDE) };
        let max_height = if max_size.h == 0 { MAX_WINDOW_SIDE } else { max_size.h.min(MAX_WINDOW_SIDE) };

        // The client's minimum is applied last so that it always wins
        self.last_window_size = Size::from((
            new_window_width.min(max_width).max(min_size.w).max(1),
            new_window_height.min(max_height).max(min_size.h).max(1),
        ));

        let xdg = self.window.toplevel().unwrap();
        xdg.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(self.last_window_size);
        });

        xdg.send_pending_configure();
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

            if !self.window.alive() {
                return;
            }

            let xdg = self.window.toplevel().unwrap();
            xdg.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
                state.size = Some(self.last_window_size);
            });

            // Always send one, so that there is a serial to wait for
            let serial = xdg.send_configure();

            ResizeSurfaceState::with(xdg.wl_surface(), |state| {
                *state = ResizeSurfaceState::WaitingForLastCommit {
                    edges: self.edges,
                    initial: self.initial,
                    serial,
                };
            });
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

/// The window's size and placement when the resize started.
#[derive(Debug, Clone, Copy, PartialEq)]
struct InitialPlacement {
    model_matrix: Mat4,
    /// Size of the window's geometry, i.e. excluding shadows and popups.
    size: Size<i32, Logical>,
}

impl InitialPlacement {
    /// The model matrix that keeps the edges that aren't being dragged where they were, now that
    /// the window's geometry has size `size`.
    ///
    /// Model matrices place the *center* of the window, so without this a resize would grow the
    /// window in both directions, whichever edge is dragged.
    fn anchored_model_matrix(&self, edges: ResizeEdge, size: Size<i32, Logical>) -> Mat4 {
        // The center is at the integer half of the size, see `WindowModel::world_matrix`. So the
        // left/top edges are `size / 2` away from it, and the right/bottom ones `size - size / 2`.
        let near = |side: i32| side / 2;
        let far = |side: i32| side - side / 2;

        let mut shift = Vec3::ZERO;
        if edges.intersects(ResizeEdge::RIGHT) {
            shift.x = (near(size.w) - near(self.size.w)) as f32;
        } else if edges.intersects(ResizeEdge::LEFT) {
            shift.x = (far(self.size.w) - far(size.w)) as f32;
        }
        // y is up
        if edges.intersects(ResizeEdge::BOTTOM) {
            shift.y = (near(self.size.h) - near(size.h)) as f32;
        } else if edges.intersects(ResizeEdge::TOP) {
            shift.y = (far(size.h) - far(self.size.h)) as f32;
        }

        // Applied before the model matrix, so the shift is within the window's own plane
        self.model_matrix * Mat4::from_translation(shift)
    }
}

/// State of the resize operation.
///
/// It is stored inside of WlSurface, and can be accessed using [`ResizeSurfaceState::with`]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum ResizeSurfaceState {
    #[default]
    Idle,
    Resizing {
        edges: ResizeEdge,
        initial: InitialPlacement,
    },
    /// Resize is done, we are now waiting for the client to commit the final size
    WaitingForLastCommit {
        edges: ResizeEdge,
        initial: InitialPlacement,
        /// The configure with the final size.
        serial: Serial,
    },
}

impl ResizeSurfaceState {
    fn with<F, T>(surface: &WlSurface, cb: F) -> T
    where
        F: FnOnce(&mut Self) -> T,
    {
        compositor::with_states(surface, |states| {
            states.data_map.insert_if_missing(RefCell::<Self>::default);
            let state = states.data_map.get::<RefCell<Self>>().unwrap();

            cb(&mut state.borrow_mut())
        })
    }

    /// `last_acked` is the last configure the client had acked as of this commit.
    fn commit(&mut self, last_acked: Option<Serial>) -> Option<(ResizeEdge, InitialPlacement)> {
        match *self {
            Self::Resizing { edges, initial } => Some((edges, initial)),
            Self::WaitingForLastCommit { edges, initial, serial } => {
                // Commits for earlier sizes can still arrive after the grab ended
                if last_acked.is_none_or(|acked| acked >= serial) {
                    *self = Self::Idle;
                }
                Some((edges, initial))
            }
            Self::Idle => None,
        }
    }
}

/// Ends the window's resize now, if there is one, rather than when the client commits the final size.
/// Leaves the window where it would have ended up, and stops later commits from moving it.
///
/// Only updates the pending state, and doesn't end the grab itself.
pub fn finish_resize_now(window_store: &mut WindowStore, window: &Window) -> Option<()> {
    let toplevel = window.toplevel()?;
    let (edges, initial) = ResizeSurfaceState::with(toplevel.wl_surface(), |state| match std::mem::take(state) {
        ResizeSurfaceState::Resizing { edges, initial }
        | ResizeSurfaceState::WaitingForLastCommit { edges, initial, .. } => Some((edges, initial)),
        ResizeSurfaceState::Idle => None,
    })?;

    let size = toplevel.with_pending_state(|state| {
        state.states.unset(xdg_toplevel::State::Resizing);
        state.size
    });
    let model_matrix = initial.anchored_model_matrix(edges, size.unwrap_or(initial.size));
    window_store.get_entry_mut(window)?.model.model_matrix = model_matrix;

    Some(())
}

/// Should be called on `WlSurface::commit`, after `Window::on_commit` has updated the window's size
pub fn handle_commit(window_store: &mut WindowStore, surface: &WlSurface) -> Option<()> {
    let window = window_store.find_toplevel(surface).cloned()?;

    let last_acked = window
        .toplevel()?
        .with_cached_state(|state| state.last_acked.as_ref().map(|configure| configure.serial));
    let (edges, initial) = ResizeSurfaceState::with(surface, |state| state.commit(last_acked))?;

    let model_matrix = initial.anchored_model_matrix(edges, window.geometry().size);
    window_store.get_entry_mut(&window)?.model.model_matrix = model_matrix;

    Some(())
}
