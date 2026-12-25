//! The compositor's collection of windows: what windows exist, their locations,
//! the outputs that overlap with them.
//!
//! This module is arranged in multiple impl blocks for different aspects of
//!  window and output management. These might later become traints if there's 
//! need for more flexibility.

use smithay::{
    desktop::{Window, WindowSurfaceType}, 
    reexports::wayland_server::protocol::wl_surface::WlSurface, 
    utils::{IsAlive, Logical, Point, Rectangle},
};
use glam::{Mat4, Vec2,Vec3};

use crate::{scene_renderer::SceneVertex, output_store::Camera};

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
}

impl Default for WindowStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowStore {
    pub fn new() -> Self {
        Self { window_vec: Vec::new() }
    }

    // --- Windows ---

    /// Adds a window on top of the stack, setting the location/orientation if one is given or using a default if not.
    /// Does not change which window is activated.
    pub fn add_window(&mut self, window: Window, pose: Mat4) {
        let model = WindowModel { model_matrix: pose, shape: WindowModel::default().shape };
        self.window_vec.push(WindowEntry { window,  model });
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

    pub fn get_entry(&self, window: &Window) -> Option<&WindowEntry> {
        self.window_vec.iter().find(|e| &e.window == window)
    }

    pub fn get_entry_mut(&mut self, window: &Window) -> Option<&mut WindowEntry> {
        self.window_vec.iter_mut().find(|e| &e.window == window)
    }
}


impl WindowStore {
    // --- Maintenance ---

    /// Drops dead windows and sends output enter/leave events to clients.
    ///
    /// Should be called periodically, ideally before every flush of the wayland clients.
    pub fn refresh(&mut self) {
        self.window_vec.retain(|e| e.alive());

        // TODO: call Window.output_enter and Window.output_leave on relevant outputs or maybe just Output.enter(&surface)/Output.leave(&surface) or maybe in output_store
    }
}

impl WindowStore {
    // --- Locating ---
    // Window location, orientation, and hit testing

    /// The closest window whose input region contains the pointer-space point `pos`, together
    /// with the coordinates of the intersection point in local window pixel space. 
    /// None if there's no window under the pointer.
    pub fn cast_ray_to_first_window(&self, pos: Point<f64, Logical>, camera: &Camera, output_geo: Rectangle<i32, Logical>) -> Option<(&Window, Point<f64, Logical>)> {
        let mut closest_t = f32::INFINITY;
        let mut result = None;
        for we in self.window_entries() {
            match cast_ray_to_window(pos, camera, output_geo, we) {
                Some((tex_coords, t)) => {
                    // Entries are back to front, so on a tie the later one is drawn on top and wins.
                    // The tolerance is because coplanar windows don't give exactly equal t in f32.
                    if t <= closest_t * (1.0 + 1e-5) {
                        closest_t = t;
                        result = Some((&we.window, tex_coords));
                    }
                }
                None => {}
            }

            // TODO: fix the following problem: 
            // input regions aren't actually checked here, so the closest quad wins even where it
            // accepts no input (e.g. client-side shadows, or empty bbox space around a popup). Then
            // `surface_under` gives None instead of trying the window behind, and clicks activate the
            // wrong window (see PointerButton in input.rs). 
        }
        result.map(|(w, v)| {
            let bbox = w.bbox_with_popups().to_f64(); // MUST match the convention used in scene_renderer for texture coordinates
            let pt = Point::new(v.x as f64 * bbox.size.w, 
                                v.y as f64 * bbox.size.h);
            (w, pt)
        })
    }

    /// The surface under the pointer-space point `pos`, together with the surface's origin in
    /// pointer space, as expected by `PointerHandle::motion`.
    ///
    /// Windows can be arbitrarily transformed, so the origin is only valid for this exact `pos`:
    /// it must be paired with an event at the same location.
    pub fn surface_under(&self, pos: Point<f64, Logical>, camera: &Camera, output_geo: Rectangle<i32, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (window, window_tl_corner) = self.cast_ray_to_first_window(pos, camera, output_geo)?;
        // The ray cast is relative to the bbox's top-left, but `Window::surface_under` works
        // relative to the root surface's (0, 0).
        let window_pos = window_tl_corner + window.bbox_with_popups().loc.to_f64();

        let (wlsurface, surfaceloc) = window.surface_under(window_pos, WindowSurfaceType::ALL)?;
        let surface_local = window_pos - surfaceloc.to_f64();

        // Smithay sends clients `event.location - origin`, so return the origin that makes that
        // come out to `surface_local`.
        Some((wlsurface, pos - surface_local))
    }
}

/// The world-space points where the ray through the pointer-space point `pos` crosses the
/// camera's near and far planes. `pos` may be outside of the output, the ray is then outside of
/// the view frustum.
pub fn pointer_ray(pos: Point<f64, Logical>, camera: &Camera, output_geo: Rectangle<i32, Logical>) -> (Vec3, Vec3) {
    let inv_viewproj = camera.get_inv_viewproj();
    let output_pxpoint: Point<f64, Logical> = pos - output_geo.loc.to_f64();

    let x_ndc = 2.0 * output_pxpoint.x / output_geo.size.to_f64().w - 1.0;
    // pointer space is y-down but NDC is y-up
    let y_ndc = 1.0 - 2.0 * output_pxpoint.y / output_geo.size.to_f64().h;
    let ray_near = inv_viewproj.project_point3(Vec3::new(x_ndc as f32, y_ndc as f32, -1.0));
    let ray_far = inv_viewproj.project_point3(Vec3::new(x_ndc as f32, y_ndc as f32, 1.0));
    (ray_near, ray_far)
}

/// Where the ray through the pointer-space point `pos` hits the plane of a window with the given
/// `model_matrix`, in the window's local coordinates: logical pixels relative to the center of its
/// geometry, with y up. None if the plane is parallel to the ray or behind the camera.
///
/// Unlike `cast_ray_to_window` the plane is infinite, so this keeps working when the pointer is
/// off the window, e.g. while resizing it.
// TODO: this assumes a flat window, so other shapes will need their own version
pub fn pointer_on_window_plane(pos: Point<f64, Logical>,
                               camera: &Camera,
                               output_geo: Rectangle<i32, Logical>,
                               model_matrix: Mat4)
                               -> Option<Vec2> {
    let (ray_near, ray_far) = pointer_ray(pos, camera, output_geo);
    let to_local = model_matrix.inverse();
    let near = to_local.transform_point3(ray_near);
    let far = to_local.transform_point3(ray_far);

    // The window is the z = 0 plane in local coordinates
    let t = near.z / (near.z - far.z);
    let local = near + (far - near) * t;
    (t > 0.0 && local.is_finite()).then(|| local.truncate())
}

/// How close to straight up/down `dragged_window_location` lets the center of a window get. Exactly
/// at the poles there's no way to tell which way is up for a window that faces the origin.
const MAX_DRAG_PITCH_DEG: f32 = 85.0;

/// Where the center of a window has to be for the point `grab_local` on it to be in the direction
/// `dir` (normalized) from the origin, for a window that is `radius` away from the origin and faces
/// it the way `WindowModel::set_location` does without `preserve_orientation`.
///
/// `grab_local` is in the window's local coordinates, see `pointer_on_window_plane`.
// TODO: this assumes that the camera is at the origin. If cameras can move, `dir` has to be the
// direction to where the pointer's ray hits the sphere the grabbed point is on.
pub fn dragged_window_location(grab_local: Vec2, radius: f32, dir: Vec3) -> Vec3 {
    // A window facing the origin without any roll is one straight ahead at (0, 0, -radius) that's
    // been pitched and then yawed around the origin, so find the angles that take v to dir.
    let v = grab_local.extend(-radius).normalize();

    // Yaw doesn't change y, so the pitch alone has to get y right
    let v_elevation = v.y.atan2(-v.z);
    let rho = v.y.hypot(v.z);
    let max_pitch = MAX_DRAG_PITCH_DEG.to_radians();
    let pitch = ((dir.y / rho).clamp(-1.0, 1.0).asin() - v_elevation).clamp(-max_pitch, max_pitch);

    // Then the yaw lines up x and z
    let pitched_z = -rho * (pitch + v_elevation).cos();
    let yaw = dir.x.atan2(dir.z) - v.x.atan2(pitched_z);

    Mat4::from_rotation_y(yaw).transform_point3(
        Mat4::from_rotation_x(pitch).transform_point3(Vec3::new(0.0, 0.0, -radius)))
}

/// For a given pixel position in NDC, cast a ray and find where it intersects the window model and 
/// return the intersection point in *texture* coordinates (i.e. 0-1 spans the window) 
/// and the normalized distance along the ray ( 0 is near plane and 1 is far plane), 
/// or None if it doesn't intersect.
/// Implementation uses the Möller–Trumbore triangle intersection algorithm.
// (Erik, a real human typed a "ö" due to that being a person's name that I wanted to respect, not an AI)
fn cast_ray_to_window(pos: Point<f64, Logical>, 
                      camera: &Camera, 
                      output_geo: Rectangle<i32, Logical>, 
                      window_entry: &WindowEntry) 
                      -> Option<(Vec2, f32)> {
    let (ray_near, ray_far) = pointer_ray(pos, camera, output_geo);
    let mut ray_dir = ray_far - ray_near;
    let nearfar_length = ray_dir.length();
    ray_dir /= nearfar_length; // normalize the ray direction

    let world_matrix = window_entry.model.world_matrix(&window_entry.window);

    let mut point = None;
    for (v0, v1, v2) in window_entry.model.shape.iter_triangles() {
        let p0 = world_matrix.transform_point3(v0.pos);
        let edge1 = world_matrix.transform_point3(v1.pos) - p0;
        let edge2 = world_matrix.transform_point3(v2.pos) - p0;

        let rxe2 = ray_dir.cross(edge2);
        let det = edge1.dot(rxe2);

        // check if the ray is parallel to triangle, in which case we ignore it 
        if det < f32::EPSILON && det > -f32::EPSILON { continue; }


        let inv_det = 1.0 / det; // for speed because division is slower than multiplication

        let s = ray_near - p0;
        let u = s.dot(rxe2) * inv_det;
        if u < 0.0 || u > 1.0 { continue; }  // off plane in e2 direction

        let sxe1 = s.cross(edge1);
        let v = ray_dir.dot(sxe1) * inv_det;
        if v < 0.0 || (u + v) > 1.0 { continue; } // off plane in e1 direction

        // now it should be on the triangle, so we can find the intersection point
        let ti = edge2.dot(sxe1) * inv_det;

        //only accept intersections that are between the near (t=0) and far planes
        if ti > f32::EPSILON && ti <= nearfar_length {
            let stcoo = v0.st + (v1.st - v0.st)*u + (v2.st - v0.st)*v;
            //let point3d = ray_near + ray_dir * ti;
            point = Some((stcoo, ti/nearfar_length));
            break; // we found an intersection, no need to check other triangles
        }
    } 
    point
}

/// Where a window is in the world and what shape it is drawn as: pure scene geometry, with
/// no GPU resources, so it can be shared with hit testing (see `WindowStore`).
#[derive(Debug, Clone, Copy)]
pub struct WindowModel {
    /// Places the window in world space, with the center of its geometry (i.e. excluding
    /// shadows and popups) at the origin. Does not include the window's size, see `world_matrix`.
    pub model_matrix: Mat4,
    pub shape: ShapeType,
}

impl WindowModel {
    /// Takes the unit shape to world space, where 1 world unit is 1 logical pixel. Used for both
    /// drawing and hit testing, so that they always agree.
    ///
    /// The shape is scaled to cover the window's whole bbox, but positioned relative to the center
    /// of the window's geometry so that the window doesn't move when e.g. a popup grows the bbox.
    pub fn world_matrix(&self, window: &Window) -> Mat4 {
        let bbox = window.bbox_with_popups().to_f64();
        let geo = window.geometry();
        // Integer division on purpose: keeps the window's edges on whole pixels when its size is
        // odd, since text gets blurry if they land on half pixels.
        let center_x = (geo.loc.x + geo.size.w / 2) as f64;
        let center_y = (geo.loc.y + geo.size.h / 2) as f64;
        let dx = (bbox.loc.x + bbox.size.w / 2.0) - center_x;
        let dy = (bbox.loc.y + bbox.size.h / 2.0) - center_y;

        self.model_matrix
            * Mat4::from_translation(Vec3::new(dx as f32, -dy as f32, 0.0)) // surface y is down, world y is up
            * Mat4::from_scale(Vec3::new(bbox.size.w as f32, bbox.size.h as f32, 1.0))
    }

    /// Move this window to the specified location in world space.
    /// If `preserve_orientation` is true, the window's current orientation will be maintained, otherwise 
    /// the window will be pointed at the origin.
    pub fn set_location(&mut self, location: Vec3, preserve_orientation: bool) {
        let (scale, mut orientation, _) = self.model_matrix.to_scale_rotation_translation();
        if !preserve_orientation {
            // TODO: replace with glam::camera::model::look_at_quat or similar once available in glam.
            let loc = glam_newer::Vec3::new(location.x, location.y, location.z);
            let center = glam_newer::Vec3::ZERO;
            let up = glam_newer::Vec3::Y;
            // Forward is +z rather than the usual OpenGL -z, because that puts the window texture facing the origin
            let quat = glam_newer::camera::model::look_at_quat(loc, center, up, glam_newer::Vec3::Z, glam_newer::Vec3::Y);
            orientation.w = quat.w;
            orientation.x = quat.x;
            orientation.y = quat.y;
            orientation.z = quat.z;
        }
        self.model_matrix = Mat4::from_scale_rotation_translation(scale, orientation, location);
    }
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

    pub fn iter_triangles(&self) -> 
        impl DoubleEndedIterator<Item = (SceneVertex, SceneVertex, SceneVertex)> + 
             ExactSizeIterator {
        let verts = self.get_vertices();
        let iter = (0..(verts.len()-2)).map(move |i|
            if i % 2 == 0 {
                (verts[i], verts[i+1], verts[i+2])
            } else {
                (verts[i+1], verts[i], verts[i+2])
            }
        );
        iter
    }
    // GL-specific helpers are in scene_renderer.rs
}