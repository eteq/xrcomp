//! The compositor's collection of windows: what windows exist, their locations,
//! the outputs that overlap with them.
//!

use smithay::{
    desktop::{Window, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point, Rectangle},
};
use glam::Mat4;

#[derive(Clone, Debug)]
struct WindowEntry {
    window: Window,
    pose: Mat4,
}

impl IsAlive for WindowEntry{
    #[inline]
    fn alive(&self) -> bool {
        self.window.alive()
    }
}

pub struct WindowStore {
    window_vec: Vec<WindowEntry>,
    output_vec: Vec<Output>,
}

impl Default for WindowStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowStore {
    pub fn new() -> Self {
        Self { window_vec: Vec::new(), output_vec: Vec::new() }
    }

    // --- Windows ---

    /// Adds a window on top of the stack, setting the location/orientation if one is given or using a default if not.
    /// Does not change which window is activated.
    pub fn add_window(&mut self, window: Window, pose: Option<Mat4>) {
        let entry_pose = match pose {
            Some(p) => p,
            None => Mat4::IDENTITY 
        };  
        self.window_vec.push(WindowEntry { window, pose: entry_pose });
    }

    /// Removes a window if it is present, does nothing if it is not
    pub fn remove_window(&mut self, window: &Window) {
        self.window_vec.retain(|entry| &entry.window != window);
    }

    /// All windows in stacking order, back to front.
    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.window_vec.iter().map(|entry| &entry.window)
    }

    /// The window whose toplevel has the given (root) `wl_surface`, if any.
    pub fn find_toplevel(&self, surface: &WlSurface) -> Option<&Window> {
        self.windows()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
    }

    /// Makes `window` the only activated window, or deactivates all windows if `None`.
    ///
    /// This only changes the pending state; callers still need to send configures.
    pub fn activate(&mut self, window: Option<&Window>) {
        for w in self.window_vec.iter().map(|entry| &entry.window) {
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
    // Note the location/geometry of outputs is to be interpreted as *pointer space* geometry, since
    // the "plane"/desktop idiom does not aplly to a 3d renderer.  That is, each output is put in a
    // location that purely cooresponds to how the pointer should move between the outputs, rather
    // than having any connection to where the windows are.

    /// Adds an output at the given location on the 2D pointer-space plane, or update the location if it already exists.
    pub fn add_output_at(&mut self, output: &Output, location: impl Into<Point<i32, Logical>>) {

        self.output_vec.push(output.clone());
        // TODO: store the location as well - for now we implicitly assume they're all at (0,0)
    }

    pub fn remove_output(&mut self, output: &Output){
        self.output_vec.retain(|o| o != output);
    }

    pub fn outputs(&self) -> impl Iterator<Item = &Output> {
        self.output_vec.iter()
    }

    /// The output's rectangle on the 2D plane, in logical pixels.
    pub fn output_geometry(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        if self.output_vec.contains(output) {
            let location: Point<i32, Logical> = Point::from((0, 0)); // TODO: update with location info
            match output.current_mode() {
                Some(mode) =>  {
                    Some(Rectangle::new(
                        location,
                        output.current_transform()
                            .transform_size(mode.size)
                            .to_f64()
                            .to_logical(output.current_scale().fractional_scale())
                            .to_i32_ceil(),
                    ))
                },
                None => None,
            }
        } else {
            None
        }
    }

    /// The outputs a window is currently shown on (as of the last [`Self::refresh`]).
    pub fn outputs_for_window(&self, window: &Window) -> Vec<Output> {
        // TODO: make this smarter and not just assume every window is in every output
        self.output_vec.clone()
    }

    // --- Maintenance ---

    /// Drops dead windows and sends output enter/leave events to clients.
    ///
    /// Should be called periodically, ideally before every flush of the wayland clients.
    pub fn refresh(&mut self) {
        self.window_vec.retain(|e| e.alive());

        // TODO: call Window.output_enter and Window.output_leave on relevant outputs or maybe just Output.enter(&surface)/Output.leave(&surface)

        for output in self.outputs() {
            output.cleanup();
        }
    }
}
