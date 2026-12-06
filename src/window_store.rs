//! The compositor's collection of windows: what windows exist, their locations,
//! the outputs that overlap with them.
//!
//! This module is arranged in multiple impl blocks for different aspects of
//!  window and output management. These might later become traints if there's 
//! need for more flexibility.

use smithay::{
    desktop::{Window, WindowSurfaceType}, 
    output::Output, 
    reexports::wayland_server::protocol::wl_surface::WlSurface, 
    utils::{IsAlive, Logical, Point, Rectangle},
};
use std::collections::HashMap;
use glam::{Mat4, Vec2,Vec3};

use crate::{state::OutputKey, scene_renderer::{SceneVertex, Camera}};

#[derive(Clone, Debug)]
pub struct WindowEntry {
    pub window: Window,
    pub model: WindowModel,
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
        let model = match pose {
            Some(p) => WindowModel { model_matrix: p, shape: WindowModel::default().shape },
            None => WindowModel::default(),
        };
        self.window_vec.push(WindowEntry { window, model });
    }

    /// Removes a window if it is present, does nothing if it is not
    pub fn remove_window(&mut self, window: &Window) {
        self.window_vec.retain(|entry| &entry.window != window);
    }

    /// All windows in stacking order, back to front.
    pub fn windows(&self) -> impl DoubleEndedIterator<Item = &Window> + ExactSizeIterator {
        self.window_vec.iter().map(|entry| &entry.window)
    }

    /// All windows in stacking order, back to front, with their associated models.
    pub fn window_entries(&self) -> impl DoubleEndedIterator<Item = &WindowEntry> + ExactSizeIterator {
        self.window_vec.iter()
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
}

impl WindowStore {
    // --- Outputs ---
    // Note the location/geometry of outputs is to be interpreted as *pointer space* geometry 
    // (logical pixels in smithay's language), since
    // the "plane"/desktop idiom does not aplly to a 3d renderer.  That is, each output is put in a
    // location that purely cooresponds to how the pointer should move between the outputs, rather
    // than having any connection to where the windows are.

    /// Adds an output at the given location on the 2D pointer-space plane, or update the location if it already exists.
    pub fn add_output_at(&mut self, output: &Output, _location: impl Into<Point<i32, Logical>>) {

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
    pub fn outputs_for_window(&self, _window: &Window) -> Vec<Output> {
        // TODO: make this smarter and not just assume every window is in every output
        self.output_vec.clone()
    }
}

impl WindowStore {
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


impl WindowStore {
    // --- Temporary 2D-plane shim (to be replaced by 3D placement / ray casting) ---
    // For now every window is treated as a flat quad of its geometry size (in logical pixels),
    // centered on the 2D plane at the x/y translation of its pose (so an identity pose means
    // centered on (0,0)). The plane is y-down while the world is y-up, so a world center
    // (x, y, _) is the plane point (x, -y). Rotation, scale and z of the pose are ignored.
    //
    // The plane is *not* pointer space: plane (0,0) is where the camera looks, i.e. the
    // center of the output, while pointer space has the output's top-left at (0,0).
    // `window_under_2d`/`surface_under_2d` take and return pointer-space coordinates.

    /// Offset such that `plane = pointer - offset`: the center of the output in pointer space.
    // TODO: per-output once outputs have their own locations/cameras; for now the first output.
    pub fn pointer_to_plane_offset(&self) -> Point<i32, Logical> {
        self.outputs()
            .next()
            .and_then(|o| self.output_geometry(o))
            .map(|g| g.loc + Point::from((g.size.w / 2, g.size.h / 2)))
            .unwrap_or_default()
    }

    fn entry(&self, window: &Window) -> Option<&WindowEntry> {
        self.window_vec.iter().find(|e| &e.window == window)
    }

    /// The plane location of the entry's geometry origin (see [`Self::plane_location`]).
    fn entry_plane_location(entry: &WindowEntry) -> Point<i32, Logical> {
        let t = entry.model.model_matrix.w_axis;
        let size = entry.window.geometry().size;
        Point::from((
            t.x.round() as i32 - size.w / 2,
            (-t.y).round() as i32 - size.h / 2,
        ))
    }

    /// Location of the window's geometry origin (i.e. excluding client-side decorations
    /// like shadows) on the 2D plane.
    pub fn plane_location(&self, window: &Window) -> Option<Point<i32, Logical>> {
        self.entry(window).map(Self::entry_plane_location)
    }

    /// The window's geometry, positioned on the 2D plane.
    pub fn plane_geometry(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        self.entry(window)
            .map(|e| Rectangle::new(Self::entry_plane_location(e), e.window.geometry().size))
    }

    /// Moves a window on the 2D plane. Does not change stacking or activation.
    ///
    /// Currently a no-op: windows stay where their pose puts them.
    // TODO: move windows in 3D instead.
    pub fn set_plane_location(&mut self, _window: &Window, _location: impl Into<Point<i32, Logical>>) {}

    /// All windows in stacking order (back to front) together with their 2D plane location.
    pub fn placed_windows(&self) -> impl Iterator<Item = (&Window, Point<i32, Logical>)> {
        self.window_vec
            .iter()
            .map(|e| (&e.window, Self::entry_plane_location(e)))
    }

    /// The topmost window whose input region contains the pointer-space point `pos`, together
    /// with the pointer-space location of the window's surface origin (not its geometry origin).
    pub fn window_under_2d(&self, pos: Point<f64, Logical>) -> Option<(&Window, Point<i32, Logical>)> {
        let offset = self.pointer_to_plane_offset();
        let plane_pos = pos - offset.to_f64();
        self.window_vec.iter().rev().find_map(|e| {
            let surface_origin = Self::entry_plane_location(e) - e.window.geometry().loc;
            e.window
                .surface_under(plane_pos - surface_origin.to_f64(), WindowSurfaceType::ALL)
                .map(|_| (&e.window, surface_origin + offset))
        })
    }

    /// The surface under the pointer-space point `pos`, together with that surface's origin
    /// in pointer space.
    pub fn surface_under_2d(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.window_under_2d(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + location).to_f64()))
        })
    }
}

impl WindowStore {
    // --- Locating ---
    // Window location, orientation, and hit testing

    /// Casts a ray from a pixel location in NDC and returns the window it hits and where
    /// it hits in texture coordinates.
    pub fn cast_ray_to_window(&self, 
                              pxpoint: Point<f64, Logical>, 
                              output_cameras: &HashMap<OutputKey, Camera>,
                              window_model: &WindowModel) -> Option<(&Window)> {
        // we find the first output that contains the point because there really should be only one.
        let pxpoint_i32 = pxpoint.to_i32_round();
        let output = self.output_vec.iter().find(|o| { 
            match self.output_geometry(o) {
                Some(g) => g.contains(pxpoint_i32),
                None => false,
            }
        })?;
        let output_geo = self.output_geometry(output)?;

        let camera = output_cameras.get(&OutputKey::from(output))?;

        let vp_mat = camera.projection(output_geo.size) * camera.view;
        let vp_inv = vp_mat.inverse();

        let output_pxpoint = pxpoint - output_geo.loc.to_f64();
        let x_ndc = 2.0 * output_pxpoint.x / output_geo.size.to_f64().w - 1.0;
        let y_ndc = 2.0 * output_pxpoint.y / output_geo.size.to_f64().h - 1.0;

        let ray_near = vp_inv.project_point3(Vec3::new(x_ndc as f32, y_ndc as f32, -1.0));
        let ray_far = vp_inv.project_point3(Vec3::new(x_ndc as f32, y_ndc as f32, 1.0));
        let ray_dir = (ray_far - ray_near).normalize();


        //Some(&self.window_vec.first()?.window)
        None
    }

}

/// Where a window is in the world and what shape it is drawn as: pure scene geometry, with
/// no GPU resources, so it can be shared with hit testing (see `WindowStore`).
#[derive(Debug, Clone, Copy)]
pub struct WindowModel {
    /// Places the unit shape (anchored by `QUAD_ANCHOR`) in world space.
    pub model_matrix: Mat4,
    pub shape: ShapeType,
}

impl Default for WindowModel {
    fn default() -> Self {
        Self {
            model_matrix: Mat4::IDENTITY,
            shape: ShapeType::Quad,
        }
    }
}


#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub enum ShapeType {
    Quad,
}

impl ShapeType {
    /// Every shape type. Keep in sync with the enum: `SceneGl::new` makes a VBO for each.
    pub const ALL: &'static [ShapeType] = &[ShapeType::Quad];

    /// Returns the vertices for the given shape type. 
    /// The convention is that the shape be centered at the origin.
    /// x/y should be of size 1, and will be scaled by the window size.
    /// z might or might not be size 1 depending on the shape details.
    pub fn get_vertices(&self) -> Vec<SceneVertex> {
        match self {
            // Window textures have the window's top row at t = 0, so the top (+y) vertices
            // get t = 0. Order is top-left, top-right, bottom-left, bottom-right.
            ShapeType::Quad => vec![
                SceneVertex::new(Vec3::new(-0.5,  0.5, 0.0), Vec2::new(0.0, 0.0)),
                SceneVertex::new(Vec3::new( 0.5,  0.5, 0.0), Vec2::new(1.0, 0.0)),
                SceneVertex::new(Vec3::new(-0.5, -0.5, 0.0), Vec2::new(0.0, 1.0)),
                SceneVertex::new(Vec3::new( 0.5, -0.5, 0.0), Vec2::new(1.0, 1.0)),
            ],
        }
    }
    // GL-specific helpers are in scene_renderer.rs
}