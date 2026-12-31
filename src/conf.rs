use confy;
use serde::{Serialize, Deserialize};

use smithay::output::Output;

#[derive(Debug, Serialize, Deserialize)]
pub struct XrcompConfig {
    pub compositor_modifier: ModifierKey,
    pub quit_focused_window_key: char,
    pub reload_config_key: char,
    pub quit_compositor_key: char,
    pub start_terminal_key: char,
    pub pan_left_key: char,
    pub pan_right_key: char,
    pub pan_up_key: char,
    pub pan_down_key: char,
    pub camera_pan_grab_key: char,
    pub toggle_fullscreen_key: char,
    pub quit_compositor_key_timeout_ms: u32,
    pub pan_scaling: f64,
    pub pan_step_fraction: f64,
    pub invert_camera_pan: bool,
    pub cursor_size: u32,
    pub cursor_color: String,
    pub camera_pan_status_color: String,
    pub status_glow_width: f32,
    pub focal_length_pixels: f32,
    pub far_to_focal_ratio: f32,
    pub near_to_focal_ratio: f32,
    pub start_terminal_command: String,
}

impl Default for XrcompConfig {
    fn default() -> Self {
        Self {
            compositor_modifier: ModifierKey::Super,
            quit_focused_window_key: 'q',
            reload_config_key: 'r',
            quit_compositor_key: 'x',
            start_terminal_key: 't',
            pan_left_key: 'a',
            pan_right_key: 'd',
            pan_up_key: 'w',
            pan_down_key: 's',
            camera_pan_grab_key: 'c',
            toggle_fullscreen_key: 'f',
            quit_compositor_key_timeout_ms: 1000,
            invert_camera_pan: false,
            cursor_size: 10,
            pan_scaling: std::f64::consts::TAU, // tau=2pi
            pan_step_fraction: 0.01,
            cursor_color: String::from("#E64C1AFF"),
            camera_pan_status_color: String::from("#0be68799"),
            status_glow_width: 16.0,
            focal_length_pixels: 1000.0,
            far_to_focal_ratio: 100.0,
            near_to_focal_ratio: 0.01,
            start_terminal_command: String::from("kitty"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ModifierKey {
    Ctrl,
    Alt,
    Shift,
    Super,
    CtrlSuper,
    AltSuper,
    ShiftSuper,
    Nomod
}

impl  ModifierKey {
    pub fn matches_state(&self, modifiers: &smithay::input::keyboard::ModifiersState) -> bool {
        match self {
            ModifierKey::Ctrl => modifiers.ctrl && !modifiers.alt && !modifiers.shift && !modifiers.logo,
            ModifierKey::Alt => !modifiers.ctrl && modifiers.alt && !modifiers.shift && !modifiers.logo,
            ModifierKey::Shift => !modifiers.ctrl && !modifiers.alt && modifiers.shift && !modifiers.logo,
            ModifierKey::Super => !modifiers.ctrl && !modifiers.alt && !modifiers.shift && modifiers.logo,
            ModifierKey::CtrlSuper => modifiers.ctrl && !modifiers.alt && !modifiers.shift && modifiers.logo,
            ModifierKey::AltSuper => !modifiers.ctrl && modifiers.alt && !modifiers.shift && modifiers.logo,
            ModifierKey::ShiftSuper => !modifiers.ctrl && !modifiers.alt && modifiers.shift && modifiers.logo,
            ModifierKey::Nomod => !modifiers.ctrl && !modifiers.alt && !modifiers.shift && !modifiers.logo,
        }
    }
}

pub fn load_config() -> Result<XrcompConfig, confy::ConfyError> {
    confy::load("xrcomp", None)
}

pub fn write_config(config: &XrcompConfig) -> Result<(), confy::ConfyError> {
    confy::store("xrcomp", None, &config)
}

pub fn get_config_path() -> Result<std::path::PathBuf, confy::ConfyError> {
    confy::get_configuration_file_path("xrcomp", None)
}


/// A unique key identifying an output based on its connector name and physical properties.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OutputKey {
    connectorname: String,
    make: String,
    model: String,
    serial_number: String,
}

impl From<&Output> for OutputKey {
    fn from(output: &Output) -> Self {
        let pps = output.physical_properties();
        OutputKey {
            connectorname: output.name(),
            make: pps.make,
            model: pps.model,
            serial_number: pps.serial_number,
        }
    }
}