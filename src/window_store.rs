//! The compositor's collection of windows: what windows exist, their stacking order,
//! where they are placed, and which outputs exist.
//!
//! For now this is a thin wrapper around Smithay's [`Space`], so that the rest of the
//! compositor only talks to this API. The plan is to replace the internals with our own
//! data (windows placed in 3D) without touching the call sites again.
//!
//! The `*_plane_*` / `*_2d` methods are a temporary shim: they treat windows as lying on a
//! flat 2D plane, which is what Smithay's input stack and hit-testing currently assume.
//! They are meant to go away once hit-testing is done by ray casting in 3D.

use smithay::{
    desktop::{Space, Window, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle},
};

pub struct WindowStore {
    space: Space<Window>,
}

impl Default for WindowStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowStore {
    pub fn new() -> Self {
        Self { space: Space::default() }
    }

    // --- Windows ---

    /// Adds a window on top of the stack, at the given location on the 2D plane.
    /// Does not change which window is activated.
    pub fn map(&mut self, window: Window, location: impl Into<Point<i32, Logical>>) {
        self.space.map_element(window, location, false);
    }

    /// Removes a window. Does nothing if the window isn't mapped.
    pub fn unmap(&mut self, window: &Window) {
        self.space.unmap_elem(window);
    }

    /// All windows in stacking order, back to front.
    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.space.elements()
    }

    /// The window whose toplevel has the given (root) `wl_surface`, if any.
    pub fn find_toplevel(&self, surface: &WlSurface) -> Option<&Window> {
        self.space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    }

    /// Moves a window to the top of the stack. Does not change activation.
    pub fn raise(&mut self, window: &Window) {
        self.space.raise_element(window, false);
    }

    /// Makes `window` the only activated window, or deactivates all windows if `None`.
    ///
    /// This only changes the pending state; callers still need to send configures.
    pub fn activate(&mut self, window: Option<&Window>) {
        for w in self.space.elements() {
            w.set_activated(Some(w) == window);
        }
    }

    // --- Temporary 2D-plane shim (to be replaced by 3D placement / ray casting) ---

    /// Location of the window's geometry origin (i.e. excluding client-side decorations
    /// like shadows) on the 2D plane.
    pub fn plane_location(&self, window: &Window) -> Option<Point<i32, Logical>> {
        self.space.element_location(window)
    }

    /// The window's geometry, positioned on the 2D plane.
    pub fn plane_geometry(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        self.space.element_geometry(window)
    }

    /// Moves a window on the 2D plane. Does not change stacking or activation.
    pub fn set_plane_location(&mut self, window: &Window, location: impl Into<Point<i32, Logical>>) {
        self.space.relocate_element(window, location);
    }

    /// All windows in stacking order (back to front) together with their 2D plane location.
    pub fn placed_windows(&self) -> impl Iterator<Item = (&Window, Point<i32, Logical>)> {
        // O(n^2) because of the lookup, which is fine as a temporary measure.
        self.space
            .elements()
            .filter_map(|w| self.space.element_location(w).map(|loc| (w, loc)))
    }

    /// The topmost window whose input region contains `pos`, together with the location of
    /// the window's surface origin (not its geometry origin) on the 2D plane.
    pub fn window_under_2d(&self, pos: Point<f64, Logical>) -> Option<(&Window, Point<i32, Logical>)> {
        self.space.element_under(pos)
    }

    /// The surface under `pos`, together with that surface's origin on the 2D plane.
    pub fn surface_under_2d(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.window_under_2d(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + location).to_f64()))
        })
    }

    // --- Outputs ---

    /// Adds an output (or moves it, if already added) at the given location on the 2D plane.
    pub fn add_output(&mut self, output: &Output, location: impl Into<Point<i32, Logical>>) {
        self.space.map_output(output, location);
    }

    pub fn remove_output(&mut self, output: &Output) {
        self.space.unmap_output(output);
    }

    pub fn outputs(&self) -> impl Iterator<Item = &Output> {
        self.space.outputs()
    }

    /// The output's rectangle on the 2D plane, in logical pixels.
    pub fn output_geometry(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        self.space.output_geometry(output)
    }

    /// The outputs a window is currently shown on (as of the last [`Self::refresh`]).
    pub fn outputs_for_window(&self, window: &Window) -> Vec<Output> {
        self.space.outputs_for_element(window)
    }

    // --- Maintenance ---

    /// Drops dead windows and sends output enter/leave events to clients.
    ///
    /// Should be called periodically, ideally before every flush of the wayland clients.
    pub fn refresh(&mut self) {
        self.space.refresh();
    }
}
