use std::{ffi::OsString, sync::Arc, time::Instant, mem, error};

use smithay::{
    backend::renderer::{glow::GlowRenderer, Color32F},
    desktop::{PopupManager, Window, space::SpaceElement}, input::{Seat, SeatState, pointer::PointerHandle}, 
    output::Output,
    reexports::{
        wayland_server::protocol::wl_surface::WlSurface,
        calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, generic::Generic}, wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
        }, 
    }, wayland::{
        compositor::{CompositorClientState, CompositorState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::XdgShellState,
        shm::ShmState,
        socket::ListeningSocketSource,
    },
    utils::{Logical, Point},
};
use tracing::{info, warn, error};

use crate::render::Cursor;
use crate::scene_renderer::SceneRenderer;
use crate::status_glow::StatusGlow;
use crate::compositor_ipc::init_ipc_listener;
use crate::window_store::WindowStore;
use crate::output_store::OutputStore;
use crate::grabs::camera_grab::is_pointer_camera_panning;

use xrcomp::ipc::get_first_free_default_socket_name;
use xrcomp::conf;

/// Backend-specific hooks that the shared compositor state needs to call into.
///
/// Every backend (udev, x11, winit) implements this, which lets everything in
/// `handlers/`, `grabs/` and `input.rs` stay generic over `State<BackendData>`
/// instead of being duplicated per backend.
pub trait Backend {
    fn seat_name(&self) -> String;

    /// The renderer, the scene renderer and the edge glow. Returned together because they are
    /// used at the same time, which the borrow checker wouldn't allow with a separate `&mut self`
    /// method for each.
    fn renderers(&mut self) -> (&mut GlowRenderer, &mut SceneRenderer, &mut StatusGlow);
}

pub struct State<BackendData: Backend + 'static> {
    pub backend_data: BackendData,

    pub start_time: std::time::Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, State<BackendData>>,
    pub running: bool,

    pub output_store: OutputStore,
    pub window_store: WindowStore,
    pub popups: PopupManager,

    // Smithay protocol state
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    // Never read again after construction; kept alive so the xdg-output global it registers
    // stays valid for the lifetime of the compositor.
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,

    pub seat: Seat<Self>,
    /// Last position reported by an absolute pointer device, for working out relative motion.
    /// Unlike the pointer's location this keeps updating while a grab holds the pointer still.
    pub last_absolute_pos: Option<Point<f64, Logical>>,

    pub cursor: Cursor,

    #[allow(dead_code)]
    pub ipc_socket_name: String,

    pub config: conf::XrcompConfig,
    pub quit_key_lastpress: Option<Instant>,
}

impl<BackendData: Backend + 'static> State<BackendData> {
    pub fn new(
        event_loop: &mut EventLoop<'static, Self>,
        display: Display<Self>,
        backend_data: BackendData,
        ipc_socket_name : Option<String>,
    ) -> Self {
        let start_time = Instant::now();

        let config = match conf::load_config() {
            Ok(cfg) => cfg,
            Err(e) => {
                error!("Failed to load config, using default version.  Loading error: {:?}", e);
                conf::XrcompConfig::default()
            }
        };

        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let popups = PopupManager::default();

        let mut seat_state = SeatState::new();
        let seat_name = backend_data.seat_name();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, seat_name);
        seat.add_keyboard(Default::default(), 200, 25).unwrap();
        seat.add_pointer();

        let mut cursor = Cursor::new();
        cursor.set_color_str(&config.cursor_color).expect("Failed to set cursor color from config");
        cursor.set_size(config.cursor_size);

        let output_store = OutputStore::new();
        let window_store = WindowStore::new();

        let socket_name = Self::init_wayland_listener(display, event_loop);
        let ipc_socket_name = match ipc_socket_name{
            Some(n) => n,
            None => get_first_free_default_socket_name()
        };
        init_ipc_listener(&event_loop.handle(), &ipc_socket_name);

        // try to save the config file if it is missing, but don't crash if we can't
        match conf::get_config_path() {
            Ok(path) => {
                match path.as_path().try_exists() {
                    Ok(exists) => {
                        if !exists {
                            if let Err(e) = conf::write_config(&config) {
                                warn!("Failed to write missing config file: {}", e);
                            } else {
                                info!("Successfully wrote missing config file to {}", path.display());
                            }
                        }
                    },
                    Err(e) => warn!("Failed to check if config path exists: {}", e)
                }
            },
            Err(e) => warn!("Failed to get config path so couldn't auto-save config: {}", e),
        }

        Self {
            backend_data,

            start_time,
            socket_name,
            display_handle: dh,
            loop_handle: event_loop.handle(),
            running: true,

            output_store,
            window_store,
            popups,

            compositor_state,
            xdg_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,

            seat,
            last_absolute_pos: None,

            cursor,

            ipc_socket_name,
            config,
            quit_key_lastpress: None,
        }
    }

    fn init_wayland_listener(display: Display<Self>, event_loop: &mut EventLoop<'static, Self>) -> OsString {
        let listening_socket = ListeningSocketSource::new_auto().unwrap();
        let socket_name = listening_socket.socket_name().to_os_string();
        let loop_handle = event_loop.handle();

        loop_handle
            .insert_source(listening_socket, move |client_stream, _, state| {
                state
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                    .unwrap();
            })
            .expect("Failed to init the wayland event source.");

        loop_handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: we don't drop the display
                    unsafe {
                        display.get_mut().dispatch_clients(state).unwrap();
                    }
                    Ok(PostAction::Continue)
                },
            )
            .unwrap();

        socket_name
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.output_store.output_at_position(pos)?;
        let oe = self.output_store.output_entry(output).unwrap();
        self.window_store.surface_under(pos, &oe.camera, oe.output_geometry()?)
    }

    pub fn pointer(&self) -> PointerHandle<Self> {
        self.seat.get_pointer().unwrap()
    }

    /// Clamp a logical position so the pointer can never leave the bounding
    /// box of the all the outputs. Does nothing if there are no outputs.
    pub fn clamp_coords(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        // e.g. the only monitor got unplugged
        let Some(bbox) = self.output_store.output_bbox() else { return pos };
        let x_min = bbox.loc.x as f64;
        let y_min = bbox.loc.y as f64;
        // The far edges are exclusive (see `OutputStore::output_at_position`), so stop at the last
        // pixel. The `max` is because `clamp` panics if an empty output makes max < min.
        let x_max = ((bbox.loc.x + bbox.size.w - 1) as f64).max(x_min);
        let y_max = ((bbox.loc.y + bbox.size.h - 1) as f64).max(y_min);

        let x = pos.x.clamp(x_min, x_max);
        let y = pos.y.clamp(y_min, y_max);
        (x, y).into()
    }

    /// Reload the configuration from the configuration file and apply it.
    pub fn reload_config(&mut self)  -> Result<(), Box<dyn error::Error>> {
        let new_config = conf::load_config()?;
        match self.update_config(new_config) {
            Ok(_) => {
                // Uses self.config, so only do this once the new config has been accepted
                self.output_store.update_all_camera_projs(&self.config);
                Ok(())
            }
            Err(mut errs) => Err(errs.remove(0)) // just return the first
        }
    }

    /// This updates the current configuration with the new configuration,
    /// and does any state-jiggering that's needed to apply it
    fn update_config(&mut self, new_config: conf::XrcompConfig) -> Result<(), Vec<Box<dyn error::Error>>>{
        let mut errs: Vec<Box<dyn error::Error>> = Vec::new();
        let old_config = mem::replace(&mut self.config, new_config);
        if old_config.cursor_size != self.config.cursor_size {
            self.cursor.set_size(self.config.cursor_size);
        }

        if old_config.cursor_color != self.config.cursor_color {
            if let Err(e) = self.cursor.set_color_str(&self.config.cursor_color) {
                errs.push(Box::new(e));
            }
        }

        if errs.len() > 0 {
            warn!("Failed to apply some configuration changes! Attempting to revert");
            if let Err(_) = self.update_config(old_config) {
                panic!("Failed to revert configuration changes!");
            }
            Err(errs) // shows only the top error right now
        } else {
            Ok(())
        }
    }


    pub fn get_focused_window(self: &mut Self) -> Option<Window> {
        let keyboard = self.seat.get_keyboard().unwrap();
        // While a popup has grabbed the keyboard the focus is the popup's surface, but the grab's
        // start data has the toplevel that the popup belongs to.
        let focused = keyboard.grab_start_data()
            .and_then(|start_data| start_data.focus)
            .or_else(|| keyboard.current_focus())?;
        self.window_store.find_toplevel(&focused).cloned()
    }

    /// The output the pointer is on, or the first output if it isn't on any (e.g. in a gap between
    /// outputs). None only if there are no outputs.
    ///
    /// Deliberately independent of the focused window, which might not be visible on any output.
    pub fn get_focused_output(&self) -> Option<Output> {
        self.output_store
            .output_at_position(self.pointer().current_location())
            .or_else(|| self.output_store.outputs().next())
            .cloned()
    }

    /// Drops dead windows and popups, and sends output enter/leave events to clients.
    ///
    /// Should be called periodically, ideally before every flush of the wayland clients.
    pub fn refresh(&mut self) {
        self.window_store.remove_dead_windows();
        self.output_store.remove_dead_fullscreen();

        // Smithay only sends events for surfaces whose state changed, so repeating this is fine, and
        // needed to pick up new popups and subsurfaces.
        for window_entry in self.window_store.window_entries() {
            let window = &window_entry.window;
            let visible_on = self.output_store.outputs_for_window(window_entry);
            for output in self.output_store.outputs() {
                if visible_on.contains(output) {
                    // The overlap is relative to the window, so this counts all of the window as
                    // visible if any of it is.
                    window.output_enter(output, window.bbox_with_popups());
                } else {
                    window.output_leave(output);
                }
            }
        }

        for output in self.output_store.outputs() {
            output.cleanup();
        }
        self.popups.cleanup();
    }

    /// Updates everything that depends on the output's size: its camera, and the window that is
    /// fullscreen on it, if any.
    ///
    /// Must be called whenever the output's mode, scale, or transform changes.
    pub fn output_resized(&mut self, output: &Output) {
        self.output_store.update_camera_proj(output, &self.config);

        let Some(oe) = self.output_store.output_entry(output) else { return };
        let Some(geo) = oe.output_geometry() else { return };
        // e.g. a minimized host window. A size of 0 would tell the client to pick its own size.
        if geo.size.is_empty() { return; }
        let Some(toplevel) = oe.fullscreen.as_ref().and_then(|fss| fss.window.toplevel()) else { return };

        toplevel.with_pending_state(|state| state.size = Some(geo.size));
        // Otherwise this will be sent with the initial configure
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    /// Removes an output, telling clients that their windows have left it.
    pub fn remove_output(&mut self, output: &Output) {
        // The original size is stored with the output, so this has to happen before it is removed
        let fullscreen = self.output_store.output_entry(output)
            .and_then(|oe| oe.fullscreen.as_ref())
            .and_then(|fss| fss.window.toplevel().cloned());
        if let Some(toplevel) = fullscreen {
            if let Err(e) = self.set_fullscreen(&toplevel, None) {
                warn!("Failed to unfullscreen the window on a removed output: {}", e);
            }
        }

        // `refresh` only looks at outputs that are in the store, so it can't do this afterwards
        for window in self.window_store.windows() {
            window.output_leave(output);
        }
        self.output_store.remove_output(output);
    }

    /// What color to draw the glow around the edge of the outputs (see `status_glow.rs`).
    /// None if the glow should not be drawn.
    pub fn status_glow_color(&self) -> Option<Color32F> {
        if is_pointer_camera_panning(&self.pointer()) {
            let color = csscolorparser::parse(&self.config.camera_pan_status_color).expect("Invalid camera_pan_status_color");
            return Some(color.to_linear_rgba().into());
        }
        None
    }

}

/// Data associated with a wayland client that connects to xrcomp.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
