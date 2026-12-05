//! The 3D scene: draws every window as a textured quad positioned in 3D space.
//!
//! Rendering happens in two stages:
//!
//! 1. [`Scene::prepare`] renders each window (including its subsurfaces and popups) flat into
//!    its own offscreen texture, using Smithay's normal 2D pipeline and damage tracking.
//! 2. The [`SceneElement`] it returns is a single full-output render element whose `draw`
//!    uses hand-written GL ES (via glow) to draw those textures as shapes with our own
//!    view/projection matrices. Drawing a window from several perspectives just means
//!    sampling its texture several times.
//!
//! The coordinate convention is that world units are logical pixels. The convergence plane
//! for a given output is set by that output's physical size scaled by the configuration item
//! for the `convergence_plane_to_pixel_ratio`.  Windows appear at the convergence plane for
//! the output they start on, but can be moved in 3D space thereafter. (TODO: actually make this true)

use std::{collections::HashMap, num::NonZeroU32, mem::offset_of, rc::Rc};

use glam::{
    Affine2, Mat4, Vec2, Vec3, Vec4, camera::rh::{proj::opengl::perspective, view::look_at_mat4},
};
use glow::HasContext;
use glow::NativeBuffer;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, Frame, Offscreen, Texture,
            damage::OutputDamageTracker,
            element::{
                AsRenderElements, Element, Id, RenderElement, surface::WaylandSurfaceRenderElement,
            },
            gles::{GlesError, GlesTexture},
            glow::{GlowFrame, GlowRenderer},
            utils::CommitCounter,
        },
    },
    desktop::Window,
    output::Output,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap},
};
use bytemuck;
use tracing::warn;

use crate::state::OutputKey;

const VERTEX_SHADER: &str = r#"#version 100
attribute vec3 a_pos;
attribute vec2 a_tex;
uniform mat4 u_mvp; 
varying vec2 v_st;
void main() {
    v_st = a_tex;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}
"#;

// Window textures hold premultiplied alpha, matching the blend function Smithay sets up
// at the start of every frame (`ONE, ONE_MINUS_SRC_ALPHA`).
const FRAGMENT_SHADER: &str = r#"#version 100
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_st;
void main() {
    gl_FragColor = texture2D(u_tex, v_st);
}
"#;

/// Initial vertical field of view of a new output camera (see `Camera::new_for_output`).
const FOV_Y: f32 = std::f32::consts::FRAC_PI_3;

/// Moves the centered unit quad so its top-left corner is at the origin, i.e. it spans
/// [0, 1] in x and [-1, 0] for y. Model matrices then place a window by its top-left corner.
const QUAD_ANCHOR: Mat4 = Mat4::from_cols(Vec4::X, Vec4::Y, Vec4::Z, Vec4::new(0.5, -0.5, 0.0, 1.0));

/// A perspective camera to view the scene: its pose (as a view matrix) plus a fixed 
/// "focal length".  In this context "focal length" means the distance at which one 
/// world unit maps to one logical pixel on the output.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub view: Mat4,
    /// Focal length in logical pixels: at distance `focal_length` along the view axis, one world
    /// unit maps to one logical pixel.
    pub focal_length: f32,
}

impl Camera {
    /// Looks at the world origin from the distance at which an output of `size` is exactly
    /// filled by an output-sized rectangle at z = 0 (i.e. 1 world unit = 1 logical pixel).
    // TODO: per-output camera placement once outputs have real 3D poses.
    pub fn new_for_output(size: Size<i32, Logical>) -> Self {
        let focal_length = (size.h as f32 / 2.0) / (FOV_Y / 2.0).tan();
        // The viewer is on the +z side of the screen, looking toward -z.
        let view = look_at_mat4(Vec3::new(0.0, 0.0, focal_length), Vec3::ZERO, Vec3::Y);
        Self { view, focal_length }
    }

    /// The projection for an output of the given logical size.
    pub fn projection(&self, size: Size<i32, Logical>) -> Mat4 {
        let (w, h) = (size.w as f32, size.h as f32);
        let fov_y = 2.0 * (h / (2.0 * self.focal_length)).atan();
        perspective(fov_y, w / h, self.focal_length / 100.0, self.focal_length * 100.0)
    }
}

/// GPU cache for drawing the scene: per-window textures and the GL objects for the quad
/// pass. Everything in here belongs to one renderer, so it lives next to that renderer in
/// each backend's data and can be dropped and rebuilt along with it.
#[derive(Debug)]
pub struct SceneRenderer {
    scenegl: Option<Rc<SceneGl>>,
    windows: HashMap<Window, WindowTexture>,
    id: Id,
    commit: CommitCounter,
}

/// A window rendered flat into an offscreen texture (stage 1).
#[derive(Debug)]
struct WindowTexture {
    texture: GlesTexture,
    damage_tracker: OutputDamageTracker,
    /// Whether the texture still holds a previous frame, i.e. the buffer age to render with.
    age: usize,
}

impl SceneRenderer {
    pub fn new() -> Self {
        Self {
            scenegl: None,
            windows: HashMap::new(),
            id: Id::new(),
            commit: CommitCounter::default(),
        }
    }

    /// Re-render any damaged window textures and build the element that draws the scene.
    ///
    /// `windows` are the windows to draw, back to front, each with the location of its
    /// geometry origin on the 2D plane (see `WindowStore::placed_windows`). `output_geo` is
    /// the output's rectangle on that same plane.
    ///
    /// Must be called outside of a frame, since it binds and renders into the window textures.
    pub fn prepare<'a>(
        &mut self,
        renderer: &mut GlowRenderer,
        windows: impl IntoIterator<Item = (&'a Window, Point<i32, Logical>)>,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        output_cameras: &mut HashMap<OutputKey, Camera>,
    ) -> Option<SceneElement> {
        if self.scenegl.is_none() {
            match renderer.with_context(|gl| unsafe { SceneGl::new(gl) }) {
                Ok(Ok(scenegl)) => self.scenegl = Some(Rc::new(scenegl)),
                Ok(Err(err)) => {
                    warn!("Failed to set up scene GL resources: {}", err);
                    return None;
                }
                Err(err) => {
                    warn!("Failed to make GL context current: {}", err);
                    return None;
                }
            }
        }

        let scale = Scale::from(output.current_scale().fractional_scale());

        let placed: Vec<(&Window, Point<i32, Logical>)> = windows.into_iter().collect();
        self.windows.retain(|window, _| placed.iter().any(|(w, _)| *w == window));

        // `placed` is back to front, which is the order to draw in while all
        // windows are on the same plane.
        let mut windowmodels = Vec::new();
        for &(window, location) in &placed {
            let bbox = window.bbox_with_popups();
            if bbox.is_empty() {
                continue;
            }
            let texture = match self.render_window_texture(renderer, window, bbox, scale) {
                Ok(texture) => texture,
                Err(err) => {
                    warn!("Failed to render window texture: {}", err);
                    continue;
                }
            };

            // World units are logical pixels, with x right, y up and z out of the screen
            // (toward the viewer); a right-handed system,
            // 2D plane coordinates are y-down, so a plane point (x, y) sits at world
            // (x, -y, 0).
            // The surface origin sits at the window's plane location minus its geometry
            // offset, and the texture covers `bbox` relative to that origin.
            let origin = location - window.geometry().loc + bbox.loc;
            // The unit quad (see `QUAD_ANCHOR`) hangs down from its top-left corner, so
            // translating it to the origin's world position puts the window's top-left there.
            let model_matrix = Mat4::IDENTITY // Later replace with a position?
                * Mat4::from_translation(Vec3::new(origin.x as f32, -origin.y as f32, 0.0))
                * Mat4::from_scale(Vec3::new(bbox.size.w as f32, bbox.size.h as f32, 1.0));

            windowmodels.push(WindowModel { texture, model_matrix, shape: ShapeType::Quad });
        }


        // TODO: replace this with the Scenegl initializer currently commented out if its better to just pre-populate all shape models whether used or not
        // Populate vbos for all shapes that actually appear in a window model
        let scenegl = self.scenegl.as_mut()?;
        // Rc::get_mut works because no SceneElement from the previous frame is still alive here.
        // If that ever stops being true, use RefCell for the vbos map instead.
        if let Some(gl_mut) = Rc::get_mut(scenegl) {
            renderer.with_context(|gl| {
                for wm in &windowmodels {
                    gl_mut.vbos.entry(wm.shape).or_insert_with(|| wm.shape.make_vbo(gl));
                }
            }).ok()?;
        }

        let camera = output_cameras
            .entry(OutputKey::from(output))
            .or_insert_with(|| Camera::new_for_output(output_geo.size));
        let view_proj = camera.projection(output_geo.size) * camera.view;

        self.commit.increment();
        Some(SceneElement {
            id: self.id.clone(),
            commit: self.commit,
            size: output_geo.size.to_physical_precise_round(scale),
            scenegl: Rc::clone(scenegl),
            view_proj,
            windowmodels,
        })
    }

    fn render_window_texture(
        &mut self,
        renderer: &mut GlowRenderer,
        window: &Window,
        bbox: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> Result<GlesTexture, GlesError> {
        let size = bbox.size.to_physical_precise_round(scale);
        let buffer_size = (size.w, size.h).into();

        let needs_new_texture = self
            .windows
            .get(window)
            .is_none_or(|entry| entry.texture.size() != buffer_size);
        if needs_new_texture {
            let texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, buffer_size)?;
            renderer.with_context(|gl| unsafe { init_texture_params(gl, &texture) })?;
            self.windows.insert(
                window.clone(),
                WindowTexture {
                    texture,
                    damage_tracker: OutputDamageTracker::new(size, scale, Transform::Normal),
                    age: 0,
                },
            );
        }
        let entry = self.windows.get_mut(window).unwrap();

        // Place the bbox's top-left corner at the texture's origin.
        let location = Point::<i32, Logical>::from((-bbox.loc.x, -bbox.loc.y)).to_physical_precise_round(scale);
        let elements: Vec<WaylandSurfaceRenderElement<GlowRenderer>> =
            window.render_elements(renderer, location, scale, 1.0);

        let mut target = renderer.bind(&mut entry.texture)?;
        entry
            .damage_tracker
            .render_output(renderer, &mut target, entry.age, &elements, Color32F::TRANSPARENT)
            .map_err(|err| match err {
                smithay::backend::renderer::damage::Error::Rendering(err) => err,
                smithay::backend::renderer::damage::Error::OutputNoMode(_) => GlesError::UnknownSize,
            })?;
        drop(target);
        entry.age = 1;

        Ok(entry.texture.clone())
    }
}

impl Default for SceneRenderer {
    fn default() -> Self {
        Self::new()
    }
}

/// Sets the sampling state of a freshly created window texture, once.
///
/// As of this writing, Smithay doesn't override any of this, 
/// although that might change in the future so is something to
/// watch out for 
unsafe fn init_texture_params(gl: &glow::Context, texture: &GlesTexture) {
    let Some(tex_id) = NonZeroU32::new(texture.tex_id()) else {
        return;
    };
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(glow::NativeTexture(tex_id)));
        
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);

        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

/// Converts standard GL clip space (+y up) into what Smithay's frame expects for the bound
/// target and output transform. This mirrors the `flip180 * transform.matrix()` part of
/// the projection in `GlesRenderer::render`, where the y flip is called `flip180` even
/// though it is a reflection, not a rotation (so it also reverses triangle winding).
fn transform_matrix(transform: Transform) -> Mat4 {
    let flip_y = Affine2::from_cols_array(&[1.0, 0.0, 0.0, -1.0, 0.0, 0.0]);
    let m = flip_y * transform.matrix();
    Mat4::from_cols(
        Vec4::new(m.x_axis.x, m.x_axis.y, 0.0, 0.0),
        Vec4::new(m.y_axis.x, m.y_axis.y, 0.0, 0.0),
        Vec4::Z,
        Vec4::W,
    )
}

/// GL object for drawing the scene, created once per renderer.
#[derive(Debug, Clone)]
struct SceneGl {
    program: glow::Program,
    vbos: HashMap<ShapeType, (glow::Buffer, i32)>,
    a_pos: u32,
    a_tex: u32,
    u_mvp: glow::UniformLocation,
    u_tex: glow::UniformLocation,
    /// GLES 3+ supports instancing, which Smithay uses and leaves divisors set for.
    reset_divisor: bool,
}

impl SceneGl {
    unsafe fn new(gl: &glow::Context) -> Result<Self, String> {
        unsafe {
            let program = gl.create_program()?;
            let mut shaders = Vec::new();
            for (kind, source) in [
                (glow::VERTEX_SHADER, VERTEX_SHADER),
                (glow::FRAGMENT_SHADER, FRAGMENT_SHADER),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                shaders.push(shader);
            }
            gl.link_program(program);
            for shader in shaders {
                gl.detach_shader(program, shader);
                gl.delete_shader(shader);
            }
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }

            let a_pos = gl
                .get_attrib_location(program, "a_pos")
                .ok_or("missing attribute a_pos")?;
            let a_tex = gl
                .get_attrib_location(program, "a_tex")
                .ok_or("missing attribute a_tex")?;
            let u_mvp = gl
                .get_uniform_location(program, "u_mvp")
                .ok_or("missing uniform u_mvp")?;
            let u_tex = gl
                .get_uniform_location(program, "u_tex")
                .ok_or("missing uniform u_tex")?;

            let vbos = HashMap::new();

            // TODO: switch to this if its better than the lazy creation in SceneRenderer that currently happens
            // requires adding strum to cargo.toml, use strum::{EnumIter, IntoEnumIterator};, and making ShapeType derive EnumIter
            //Initialize VBOs for all the shapes here since we cant in draw as it needs to take a non-mut ref to self
            // for shape in ShapeType::iter() {
            //     let vbo = shape.make_vbo(gl);
            //     vbos.insert(shape, vbo);
            // }

            Ok(Self {
                program,
                vbos,
                a_pos,
                a_tex,
                u_mvp,
                u_tex,
                reset_divisor: gl.version().major >= 3,
            })
        }
    }

    /// Draws `windowmodels` in order. Leaves the GL state the way Smithay expects it: blending and
    /// viewport untouched, and no program, buffer or texture bound.
    unsafe fn draw(&self, gl: &glow::Context, view_proj: Mat4, windowmodels: &[WindowModel]) {
        unsafe {
            gl.use_program(Some(self.program));
            

            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(Some(&self.u_tex), 0);

            for model in windowmodels {
                let (vbo, nverts) = self.vbos[&model.shape];
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
                SceneVertex::setup_attribs(gl, self.a_pos, self.a_tex, self.reset_divisor);
                let Some(tex_id) = NonZeroU32::new(model.texture.tex_id()) else {
                    continue;
                };
                gl.bind_texture(glow::TEXTURE_2D, Some(glow::NativeTexture(tex_id)));

                let mvp = view_proj * model.model_matrix * QUAD_ANCHOR;
                gl.uniform_matrix_4_f32_slice(Some(&self.u_mvp), false, &mvp.to_cols_array());

                gl.draw_arrays(SceneVertex::DRAW_MODE, 0, nverts);
            }

            // Reset GL state to what Smithay expects: no texture bound, vertex attrib array disabled, buffer unbound, no program used.
            gl.bind_texture(glow::TEXTURE_2D, None);
            SceneVertex::cleanup_attribs(gl, self.a_pos, self.a_tex);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.use_program(None);
        }
    }
}

/// A full-output element that draws the whole 3D scene (stage 2).
///
/// It reports a new commit every frame, so the damage tracker always redraws all of it.
#[derive(Debug)]
pub struct SceneElement {
    id: Id,
    commit: CommitCounter,
    size: Size<i32, Physical>,
    scenegl: Rc<SceneGl>,
    view_proj: Mat4,
    windowmodels: Vec<WindowModel>,
}

impl Element for SceneElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((self.size.w as f64, self.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        Rectangle::from_size(self.size)
    }
}

impl RenderElement<GlowRenderer> for SceneElement {
    fn draw(
        &self,
        frame: &mut GlowFrame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        _dst: Rectangle<i32, Physical>,
        _damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        let transed_view_proj = transform_matrix(frame.transformation()) * self.view_proj;
        frame.with_context(|gl| unsafe { self.scenegl.draw(gl, transed_view_proj, &self.windowmodels) })
        // When implementing SBS stereo which likely will change the viewport, 
        // need to do viewport cleanup like so:
        // let mut vp = [0i32; 4];
        // gl.get_parameter_i32_slice(glow::VIEWPORT, &mut vp);
        //  let [x, y, w, h] = vp;
        // ... 
        // gl.viewport(x, y, w, h);
    }
}

// Structs for various opengl shapes to render

/// A vertex in the scene, consisting of a position and texture coordinates.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SceneVertex {
    pos: Vec3,
    st: Vec2,
}

impl SceneVertex {
    fn setup_attribs(gl: &glow::Context, pos: u32, tex: u32, reset_divisor: bool) {
        let stride = size_of::<SceneVertex>() as i32;
        let offset_pos = offset_of!(SceneVertex, pos) as i32;
        let offset_st = offset_of!(SceneVertex, st) as i32;
        let size_pos = size_of::<Vec3>() as i32 / size_of::<f32>() as i32;
        let size_st = size_of::<Vec2>() as i32 / size_of::<f32>() as i32;
        unsafe {
            gl.enable_vertex_attrib_array(pos);
            gl.vertex_attrib_pointer_f32(pos, size_pos, glow::FLOAT, false, stride, offset_pos);
            gl.enable_vertex_attrib_array(tex);
            gl.vertex_attrib_pointer_f32(tex, size_st, glow::FLOAT, false, stride, offset_st);
            if reset_divisor {
                gl.vertex_attrib_divisor(pos, 0);
                gl.vertex_attrib_divisor(tex, 0);
            }
        }
    }

    fn cleanup_attribs(gl: &glow::Context, pos: u32, tex: u32) {
        unsafe {
            gl.disable_vertex_attrib_array(pos);
            gl.disable_vertex_attrib_array(tex);
        }
    }

    const DRAW_MODE: u32 = glow::TRIANGLE_STRIP;
}



#[derive(Debug, Clone)]
pub struct WindowModel {
    texture: GlesTexture,
    model_matrix: Mat4,
    shape: ShapeType,
}


#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
enum ShapeType {
    Quad,
}

impl ShapeType {
    /// Returns the vertices for the given shape type. 
    /// The convention is that the shape be centered at the origin.
    /// x/y should be of size 1, and will be scaled by the window size.
    /// z might or might not be size 1 depending on the shape details.
    fn get_vertices(&self) -> Vec<SceneVertex> {
        match self {
            // Window textures have the window's top row at t = 0, so the top (+y) vertices
            // get t = 0. Order is top-left, top-right, bottom-left, bottom-right.
            ShapeType::Quad => vec![
                SceneVertex { pos: Vec3::new(-0.5,  0.5, 0.0), st: Vec2::new(0.0, 0.0) },
                SceneVertex { pos: Vec3::new( 0.5,  0.5, 0.0), st: Vec2::new(1.0, 0.0) },
                SceneVertex { pos: Vec3::new(-0.5, -0.5, 0.0), st: Vec2::new(0.0, 1.0) },
                SceneVertex { pos: Vec3::new( 0.5, -0.5, 0.0), st: Vec2::new(1.0, 1.0) },
            ],
        }
    }

    fn make_vbo(&self, gl: &glow::Context) -> (NativeBuffer, i32) {
        let vertices = self.get_vertices();
        let vbo = unsafe {
            let vbo = gl.create_buffer().unwrap();
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck::cast_slice(&vertices), glow::STATIC_DRAW);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            vbo
        };
        
        (vbo, vertices.len() as i32)
    }
}

// These helpers serve two purposes: 1) defaulting to opengl conventions, 2) interface these functions that are new in glam 0.34 to smithay's required glam
#[allow(dead_code)]
fn look_at_model(position: Vec3, target: Vec3, up: Vec3) -> Mat4 {
    let positionn = glam_newer::Vec3::from_array(position.to_array());
    let targetn = glam_newer::Vec3::from_array(target.to_array());
    let upn = glam_newer::Vec3::from_array(up.to_array());
    let newmat4 = glam_newer::camera::model::look_at_mat4(positionn, targetn, upn,
        glam_newer::Vec3::NEG_Z, glam_newer::Vec3::Y);

    Mat4::from_cols_array(&newmat4.to_cols_array())
}

#[allow(dead_code)]
fn look_to_model(position: Vec3, dir: Vec3, up: Vec3) -> Mat4 {
    let positionn = glam_newer::Vec3::from_array(position.to_array());
    let dirn = glam_newer::Vec3::from_array(dir.to_array());
    let upn = glam_newer::Vec3::from_array(up.to_array());
    let newmat4 = glam_newer::camera::model::look_to_mat4(positionn, dirn, upn,
        glam_newer::Vec3::NEG_Z, glam_newer::Vec3::Y);

    Mat4::from_cols_array(&newmat4.to_cols_array())
}