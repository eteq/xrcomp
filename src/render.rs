//! Decides what goes into each output's frame, for all backends.
//!
//! [`build_output_elements`] puts together the 3D scene (see `scene_renderer.rs`) and the
//! cursor; the backends then only have to draw the result to their output.
//!
//! xrcomp does not render a themed/client cursor image; it just draws a
//! small solid-colored square at the pointer location so there is visual
//! feedback of where the pointer is on backends that don't get
//! a cursor drawn for them by a host compositor.

use smithay::{
    backend::renderer::{
        Color32F,
        element::{Kind, solid::SolidColorRenderElement},
        glow::GlowRenderer,
    },
    output::Output,
    utils::{Physical, Point},
};
use crate::{
    scene_renderer::SceneElement,
    state::{Backend, State},
};

pub const CLEAR_COLOR: Color32F = Color32F::new(0.1, 0.1, 0.1, 1.0);

// The set of render elements used for all backends: the 3D scene (see `scene_renderer.rs`), which
// draws every window, plus our software cursor square. All backends only ever use
// `GlowRenderer`, so this is tied to that concrete type rather than being generic.
smithay::backend::renderer::element::render_elements! {
    pub OutputElement<=GlowRenderer>;
    Scene=SceneElement,
    Cursor=SolidColorRenderElement,
}

/// Builds the elements for one output frame, front to back: the cursor on top of the scene.
///
/// Must be called outside of a frame and before binding the output's framebuffer, since it
/// renders into the window textures. That can also leave the output's EGL surface no longer
/// current, so a backend that needs the surface's buffer age has to query it before this.
pub fn build_output_elements<BackendData: Backend + 'static>(
    state: &mut State<BackendData>,
    output: &Output,
) -> Vec<OutputElement> {
    // In the pointer space shared by all outputs.
    let pointer_loc = state.pointer().current_location();

    // This only borrows `backend_data`, so the other fields of the state are still available.
    let (renderer, scene_renderer) = state.backend_data.renderers();
    let output_store = &state.output_store;
    let window_store = &state.window_store;
    let cursor = &state.cursor;
    let scale = smithay::utils::Scale::from(output.current_scale().fractional_scale());
    // Elements are drawn relative to this output's top-left.
    let output_loc = output_store
        .output_geometry(output)
        .map(|geo| geo.loc)
        .unwrap_or_default();
    let cursor_pos = (pointer_loc - output_loc.to_f64())
        .to_physical(scale)
        .to_i32_round();

    let cursor = cursor.build_render_element(cursor_pos, scale);
    let scene = scene_renderer.prepare(renderer, output_store, window_store, output);

    std::iter::once(OutputElement::Cursor(cursor))
        .chain(scene.map(OutputElement::Scene))
        .collect()
}

pub struct Cursor {
    buffer: smithay::backend::renderer::element::solid::SolidColorBuffer,
}

impl Cursor {
    pub fn new() -> Self {
        Self {
            buffer: smithay::backend::renderer::element::solid::SolidColorBuffer::new(
                (1, 1),
                [1.0, 0.0, 0.0, 1.0],
            ),
        }
    }

    pub fn build_render_element(
        &self,
        location: Point<i32, Physical>,
        scale: impl Into<smithay::utils::Scale<f64>>,
    ) -> SolidColorRenderElement {
        SolidColorRenderElement::from_buffer(&self.buffer, location, scale, 1.0, Kind::Cursor)
    }

    pub fn set_color_str(&mut self, colorstr: &String) -> Result<(), csscolorparser::ParseColorError> {
        match csscolorparser::parse(colorstr) {
            Ok(parsed_color) => {
                self.set_color(parsed_color.to_linear_rgba());
                Ok(())
            },
            Err(e) => Err(e)
        }
    }

    pub fn set_color(&mut self, color: impl Into<Color32F>) {
        self.buffer.set_color(color);
    }

    pub fn set_size(&mut self, size: u32) {
        let isize = (size as i32, size as i32);
        self.buffer.update(isize, self.buffer.color());
    }
}

impl Default for Cursor {
    fn default() -> Self {
        Self::new()
    }
}
