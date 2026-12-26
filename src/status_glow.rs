//! A glow around the edge of an output, drawn on top of the scene but below the cursor.
//!
//! This is a screen-space overlay, not part of the 3D scene. It is only included in the frame
//! while `State::edge_glow_active` returns true.

use std::{borrow::BorrowMut, collections::HashMap};

use smithay::{
    backend::renderer::{
        element::Kind,
        gles::{
            GlesError, GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType,
            element::PixelShaderElement,
        },
        glow::GlowRenderer,
        Color32F,
    },
    output::Output,
    utils::{Logical, Rectangle},
};

use crate::output_store::OutputStore;

// Smithay adds the `#version 100` line itself, so it must not be in here. It also provides
// `v_coords`, `size` and `alpha`; the `glow_*` uniforms are ours.
// The output is expected to have premultiplied alpha.
const GLOW_SHADER: &str = r#"
precision highp float;
varying vec2 v_coords;     // 0 to 1 across the element
uniform vec2 size;         // size of the element in logical pixels
uniform float alpha;
uniform vec4 glow_color;   // premultiplied alpha
uniform float glow_width;  // logical pixels

void main() {
    float x_edge = min(v_coords.x, 1.0 - v_coords.x);
    float glow_dist_x = max(1.0 - x_edge * (size.x / glow_width), 0.0);
    float y_edge = min(v_coords.y, 1.0 - v_coords.y);
    float glow_dist_y = max(1.0 - y_edge * (size.y / glow_width), 0.0);

    //float glow_dist = max(glow_dist_x, glow_dist_y);
    //float glow_dist = sqrt((glow_dist_x*glow_dist_x + glow_dist_y*glow_dist_y)/2.0);
    float glow_dist = 1.0 - exp(-0.5*(glow_dist_x*glow_dist_x + glow_dist_y*glow_dist_y));
    gl_FragColor = glow_color * glow_dist * alpha;
}
"#;

/// The compiled glow shader and the per-output elements that use it. Belongs to one renderer,
/// like `SceneRenderer`, and must be dropped and rebuilt along with it.
#[derive(Debug)]
pub struct StatusGlow {
    program: GlesPixelProgram,
    /// Kept between frames so that each element's id stays the same for damage tracking.
    elements: HashMap<Output, PixelShaderElement>,
}

impl StatusGlow {
    pub fn new(renderer: &mut GlowRenderer) -> Result<Self, GlesError> {
        let gles: &mut GlesRenderer = renderer.borrow_mut();
        let program = gles.compile_custom_pixel_shader(
            GLOW_SHADER,
            &[
                UniformName::new("glow_color", UniformType::_4f),
                UniformName::new("glow_width", UniformType::_1f),
            ],
        )?;
        Ok(Self {
            program,
            elements: HashMap::new(),
        })
    }

    /// The element that draws the glow on `output`, or None if the output has no geometry.
    pub fn prepare(&mut self, color: Option<impl Into<Color32F>>, glow_width:f32, output_store: &OutputStore, output: &Output) -> Option<PixelShaderElement> {
        let mut color_components_premultiplied = color?.into().components();
        // premultiply the alpha
        for i in 0..3 {
            color_components_premultiplied[i] *= color_components_premultiplied[3];
        }
        if glow_width <= 0.0 {
            return None;
        }

        self.elements.retain(|output, _| output_store.outputs().any(|o| o == output));

        // Elements are positioned relative to the output's top-left, so only the size matters.
        let size = output_store.output_geometry(output)?.size;
        let area = Rectangle::<i32, Logical>::from_size(size);

        let program = &self.program;
        let element = self.elements.entry(output.clone()).or_insert_with(|| {
            PixelShaderElement::new(
                program.clone(),
                area,
                None,
                1.0,
                vec![
                    Uniform::new("glow_color", color_components_premultiplied),
                    Uniform::new("glow_width", glow_width),
                ],
                Kind::Unspecified,
            )
        });
        // Does nothing if the size hasn't changed
        element.resize(area, None);
        Some(element.clone())
    }
}
