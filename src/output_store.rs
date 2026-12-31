//! The compositor's collection of outputs and the camera/view associated with them.

use smithay::{
    output::Output, 
    desktop::Window,
    utils::{IsAlive, Logical, Point, Rectangle, Size},
};
use glam::{Mat4, Vec3, Vec4,
           camera::rh::{proj::opengl::perspective, view::look_at_mat4},
};

use tracing::warn;

use xrcomp::conf::XrcompConfig;

use crate::window_store::{ShapeType, WindowEntry};

#[derive(Clone, Debug)]
pub struct FullscreenState {
    pub window: Window,
    pub original_size: Option<Size<i32, Logical>>,
    pub original_model_matrix: Mat4
}

#[derive(Clone, Debug)]
pub struct OutputEntry {
    pub output: Output,
    pub location: Point<i32, Logical>,
    pub camera: Camera,
    pub fullscreen: Option<FullscreenState>,
}

impl OutputEntry {
    /// The output's rectangle on the 2D plane, in logical pixels.
    pub fn output_geometry(&self) -> Option<Rectangle<i32, Logical>> {
        let mode = self.output.current_mode()?;

        Some(Rectangle::new(self.location,
                        self.output.current_transform()
                            .transform_size(mode.size)
                            .to_f64()
                            .to_logical(self.output.current_scale().fractional_scale())
                            .to_i32_ceil()))
    }
}

#[derive(Debug, Clone)]
pub enum OutputError {
    NotFound,
}


pub struct OutputStore {
    output_vec: Vec<OutputEntry>,
}

impl Default for OutputStore {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputStore {
    pub fn new() -> Self {
        Self { output_vec: Vec::new() }
    }
    
    // --- Outputs ---
    // Note the location/geometry of outputs is to be interpreted as *pointer space* geometry 
    // (logical pixels in smithay's language), since
    // the "plane"/desktop idiom does not apply to a 3d renderer.  That is, each output is put in a
    // location that purely cooresponds to how the pointer should move between the outputs, rather
    // than having any connection to where the windows are.

    // By default a new output is added to the right of the right-most output.
    pub fn add_output(&mut self, output: &Output, config: &XrcompConfig) {
        let output = output.clone();

        let mut rightmost = 0;
        for oe in &self.output_vec {
            let geo = oe.output_geometry();
            if let Some(rect) = geo {
                let right = rect.loc.x + rect.size.w;
                if right > rightmost {
                    rightmost = right;
                }
            }
        }
            
        let location = Point::from((rightmost, 0));
        let mut oe = OutputEntry { output, location, camera: Camera::default(), fullscreen: None };
        match  oe.output_geometry() {
            Some(rect) => {
                oe.camera = Camera::new_for_output_size(rect.size, config);
            }
            None => {
                warn!("Output geometry could not be calculated for output {:?} using default camera", oe.output);
            }
        }

        // Advertize the location to clients too, so it matches the pointer space
        oe.output.change_current_state(None, None, None, Some(location));

        self.output_vec.push(oe);
    }

    #[allow(dead_code)]  // TODO: remove this when setting output locations is possible in UI
    pub fn set_output_location(&mut self, output: &Output, location: impl Into<Point<i32, Logical>>) -> Result<(), OutputError> {
        let oe = self.output_vec.iter_mut().find(|e| &e.output == output)
            .ok_or(OutputError::NotFound)?;
        oe.location = location.into();
        oe.output.change_current_state(None, None, None, Some(oe.location));
        Ok(())
    }

    /// Updates the output's camera projection to match its current size, keeping the view as is.
    ///
    /// Use `State::output_resized` when the output's mode, scale, or transform changes, since that
    /// also updates the window that is fullscreen on it.
    pub fn update_camera_proj(&mut self, output: &Output, config: &XrcompConfig) {
        let Some(oe) = self.output_entry_mut(output) else { return };
        let Some(geo) = oe.output_geometry() else { return };
        // e.g. a minimized host window, which would give a degenerate projection
        if geo.size.is_empty() { return; }
        oe.camera.update_proj(geo.size, config);
    }

    /// Updates every output's camera projection, for when the config changes.
    pub fn update_all_camera_projs(&mut self, config: &XrcompConfig) {
        let outputs: Vec<Output> = self.outputs().cloned().collect();
        for output in &outputs {
            self.update_camera_proj(output, config);
        }
    }

    /// Only forgets the output. Use `State::remove_output` if windows may have already entered it, so
    /// that clients are told that they left.
    pub fn remove_output(&mut self, output: &Output) {
        self.output_vec.retain(|o| o.output != *output);
    }

    pub fn outputs(&self) -> impl Iterator<Item = &Output> {
        self.output_vec.iter().map(|e| &e.output)
    }

    /// Clears and returns the window's fullscreen state, or None if it isn't fullscreen on any output.
    ///
    /// Only updates our own records. Use `State::set_fullscreen` to also tell the client.
    pub fn take_fullscreen(&mut self, window: &Window) -> Option<FullscreenState> {
        self.output_vec.iter_mut()
            .find_map(|oe| oe.fullscreen.take_if(|fss| &fss.window == window))
    }

    /// Clears the fullscreen state of windows whose client surface is gone.
    pub fn remove_dead_fullscreen(&mut self) {
        for oe in &mut self.output_vec {
            if oe.fullscreen.as_ref().is_some_and(|fss| !fss.window.alive()) {
                oe.fullscreen = None;
            }
        }
    }

    pub fn output_entry(&self, output: &Output) -> Option<&OutputEntry> {
        self.output_vec.iter().find(|e| &e.output == output)
    }

    pub fn output_entry_mut(&mut self, output: &Output) -> Option<&mut OutputEntry> {
        self.output_vec.iter_mut().find(|e| &e.output == output)
    }

    /// The output's rectangle on the 2D plane, in logical pixels.
    pub fn output_geometry(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        self.output_entry(output)?.output_geometry()
    }

    /// The outputs whose cameras can currently see the window, which may be none of them.
    ///
    /// Ignores windows covering each other, and see [`Camera::may_see`] for its false positives.
    pub fn outputs_for_window(&self, window_entry: &WindowEntry) -> Vec<Output> {
        // Walks the window's surface tree, so only do it once rather than for each output
        let world_matrix = window_entry.model.world_matrix(&window_entry.window);

        self.output_vec.iter()
            .filter(|oe| oe.camera.may_see(&world_matrix, window_entry.model.shape))
            .map(|oe| oe.output.clone())
            .collect()
    }

    pub fn output_at_position(&self, pos: Point<f64, Logical>) -> Option<&Output> {
        self.output_vec.iter()
            .find(|oe| oe.output_geometry().is_some_and(|geo| geo.to_f64().contains(pos)))
            .map(|oe| &oe.output)
    }

    /// The smallest rectangle containing all of the outputs, or None if there aren't any.
    pub fn output_bbox(&self) -> Option<Rectangle<i32, Logical>> {
        let mut x_min = i32::MAX;
        let mut y_min = i32::MAX;
        let mut x_max = i32::MIN;
        let mut y_max = i32::MIN;

        for geo in self.output_vec.iter().filter_map(|oe| oe.output_geometry()) {
            x_min = x_min.min(geo.loc.x);
            y_min = y_min.min(geo.loc.y);
            x_max = x_max.max(geo.loc.x + geo.size.w);
            y_max = y_max.max(geo.loc.y + geo.size.h);
        }

        if x_min <= x_max && y_min <= y_max {
            let loc = Point::new(x_min, y_min);
            let size = Size::new(x_max - x_min, y_max - y_min);
            let rect = Rectangle::new(loc, size);
            Some(rect)
        } else {
            None
        }
    }
}

 #[derive(Default, Clone, Copy, Debug)]
pub struct Camera {
    view: Mat4,
    proj: Mat4,
    pv : Mat4,
    inv_pv : Mat4,
}

/// World space always has the property that 1 world unit equals 1 logical pixel.
/// The Camera is built for a specific output rectangle and focal length combination, starting at the origin
impl Camera {
    /// Constructs a new camera for the given output rectangle and focal length.
    pub fn new_for_output_size(size: Size<i32, Logical>, config: &XrcompConfig) -> Self {
        let mut new = Self::default();
        new.view = look_at_mat4(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        new.update_proj(size, config);
        new
    }

    pub fn update_proj(&mut self, size: Size<i32, Logical>, config: &XrcompConfig) {
        self.do_update_proj(size, config.focal_length_pixels, config.near_to_focal_ratio, config.far_to_focal_ratio);
    }

    fn do_update_proj(&mut self, size: Size<i32, Logical>, focal_length: f32, near_multiplier: f32, far_multiplier: f32) {
        let fovy = ((size.h as f32 / 2.0) / focal_length).atan() * 2.0;
        let proj = perspective(fovy, size.w as f32 / size.h as f32, 
            focal_length*near_multiplier, 
            focal_length*far_multiplier);
        self.set_view_proj(None, Some(proj));
    }
    fn set_view_proj(&mut self, view: Option<Mat4>, proj: Option<Mat4>) {
        if let Some(v) = view {
            self.view = v;
        }
        if let Some(p) = proj {
            self.proj = p;
        }
        self.pv = self.proj * self.view;
        self.inv_pv = self.pv.inverse();
    }

    pub fn get_viewproj(&self) -> Mat4 {
        self.pv
    }

    pub fn get_inv_viewproj(&self) -> Mat4 {
        self.inv_pv
    }

    pub fn get_view(&self) -> Mat4 {
        self.view
    }

    /// this returns the focal length in pixels for the given output size 
    /// based on the current projection matrix.
    /// The returned focal length is an average of the x and y components,
    /// which should be similar but might not be if there is a mismatch 
    /// between the design size and the provided size.
    pub fn get_projection_focal_length(&self, size: Size<f64, Logical>) -> f32 {
        let f1  = self.proj.x_axis[0]*size.w as f32/2.0;
        let f2 = self.proj.y_axis[1]*size.h as f32/2.0;
        (f1 + f2) / 2.0
    }


    /// Whether any of a shape placed by `world_matrix` might be in the camera's view.
    ///
    /// Never misses a visible shape, but a shape that's just outside of a corner of the view can be
    /// reported as visible.
    pub fn may_see(&self, world_matrix: &Mat4, shape: ShapeType) -> bool {
        let mvp = self.pv * *world_matrix;
        // Stay in clip space instead of dividing by w, which would flip vertices behind the camera
        let verts: Vec<Vec4> = shape.get_vertices().iter()
            .map(|v| mvp * v.pos.extend(1.0))
            .collect();

        // The view is -w <= x, y, z <= w. If all vertices are on the outer side of the same plane
        // then so is everything between them.
        !(0..3).any(|axis| {
            verts.iter().all(|v| v[axis] > v.w) || verts.iter().all(|v| v[axis] < -v.w)
        })
    }

    pub fn yaw(&mut self, anglerad: f32) {
        let anglerot = glam::Mat4::from_rotation_y(-anglerad);
        let newview = anglerot * self.view;
        self.set_view_proj(Some(newview), None);
    }

    pub fn pitch(&mut self, anglerad: f32) {
        let anglerot = glam::Mat4::from_rotation_x(anglerad);
        let newview = anglerot * self.view;
        self.set_view_proj(Some(newview), None);
    }

    pub fn roll(&mut self, anglerad: f32) {
        let anglerot = glam::Mat4::from_rotation_z(anglerad);
        let newview = anglerot * self.view;
        self.set_view_proj(Some(newview), None);
    }

    /// The camera's position in world space.
    pub fn get_location(&self) -> Vec3 {
        // The view matrix is world -> camera, so the camera's position is in its inverse
        self.view.inverse().w_axis.truncate()
    }

    pub fn get_orientation(&self) -> glam::Quat {
        let (_, rotation, _) = self.view.to_scale_rotation_translation();
        rotation
    }

    pub fn roll_to_y_up(&mut self) {
        let up = self.view.inverse() * Vec4::Y;
        let roll = up.x.atan2(up.y);
        self.roll(-roll);
    }
}
