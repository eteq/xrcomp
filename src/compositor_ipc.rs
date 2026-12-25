/// The compositor side of IPC functionality.  This is distinct from ipc.rs
/// in that it is part of the xrcomp binary instead of the lib crate.

use interprocess::local_socket;
use interprocess::local_socket::{prelude::*, ListenerNonblockingMode, ListenerOptions};
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;

use std::io::{self, Read};

use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData};

use tracing::{warn, info};

use xrcomp::ipc::{Command, CommandResponse};
use xrcomp::conf::{write_config, get_config_path};

use glam::Vec3;

use crate::state::{Backend, State};
use crate::input::do_compositor_action;

pub(crate) fn init_ipc_listener<B: Backend + 'static>(loop_handle: &LoopHandle<'static, State<B>>, socket_name: &str) {
    let namespacename = socket_name.to_ns_name::<local_socket::GenericNamespaced>().expect("Failed to convert socket name to namespaced format");
    info!("Making IPC socket: {socket_name:?},{namespacename:?}");
    let listener = ListenerOptions::new().name(namespacename).nonblocking(ListenerNonblockingMode::Both).
                                 create_sync().expect("Failed to create local listener for comms socket");
    // The enum wrapper doesn't impl AsFd, but the platform-specific type inside it does,
    // so hand that to calloop directly and get it back in the callback.
    let listener_concrete = match listener {
        local_socket::Listener::UdSocket(l) => l,
    };

    loop_handle
        .insert_source(
            Generic::new(listener_concrete, Interest::READ, Mode::Level),
            move |_, listener, state| {
                loop {
                     match listener.accept() {
                        Ok(s) => add_ipc_client(state, s),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => {
                            warn!("IPC accept failed: {e}");
                            break;
                        }
                     }
                }
                Ok(PostAction::Continue)
            },
        )
        .expect("Failed to init the IPC event source.");
}

fn add_ipc_client<B: Backend + 'static>(state: &mut State<B>, stream: UdsStream) {
    info!("Client attempting to connect to IPC socket");

    let mut read_buffer = Vec::new();
    let _ = state.loop_handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, mut state| {
            // calloop only hands out &NoIoDrop<UdsStream> safely, but Read/Write are
            // implemented for &UdsStream, so read/write through a shared reference.
            let mut stream: &UdsStream = stream;

            // Ok means EOF: the client is done sending, so no more data will ever arrive.
            let eof = match stream.read_to_end(&mut read_buffer) {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
                Err(e) => {
                    warn!("IPC read failed: {e}");
                    return Ok(PostAction::Remove);
                }
            };

            match process_message(&read_buffer, &mut state) {
                Ok(response) => {
                    match serde_json::to_writer(stream, &response) {
                        Ok(_) => {},
                        Err(e) =>  warn!("IPC response write failed: {e}")
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !eof {
                        return Ok(PostAction::Continue); // wait for the rest of the message
                    }
                    // Empty connections are expected, from get_first_free_default_socket_name()
                    if !read_buffer.is_empty() {
                        warn!("IPC client disconnected before sending a complete command");
                    }
                }
                Err(e) => {
                    warn!("IPC message processing failed: {e}");
                }
            }

            Ok(PostAction::Remove) // one command per connection
        },
    );
}

pub fn process_message<B: Backend + 'static>(message_bytes: &[u8], state: &mut State<B>) -> Result<CommandResponse, std::io::Error> {

        //let command = Command::deserialize(deserializer)
        let command: Command = match serde_json::from_slice(message_bytes) {
            Ok(cmd) => cmd,
            Err(e) if e.is_eof() => return Err(io::Error::new(io::ErrorKind::WouldBlock, "Incomplete JSON object")),
            Err(e) => {
                warn!("Failed to deserialize IPC message: {e}");
                return Err(io::Error::new(io::ErrorKind::InvalidData, 
                    "Failed to deserialize IPC message"));
            }
        };

        let mut result = None;
        let mut success = false;

        match &command {
            Command::Exit => {
                info!("IPC command: Exit");
                state.running = false;
            }
            Command::GetWaylandSocket => {
                info!("IPC command: GetWaylandSocket");
                let socket_name = state.socket_name.clone();

                success = true;
                result = Some(socket_name.to_string_lossy().to_string());
            }
            Command::GetConfigPath => {
                info!("IPC command: GetConfigPath");
                match get_config_path() {
                    Ok(path) => {
                        success = true;
                        result = Some(path.to_string_lossy().to_string());
                    }
                    Err(e) => {
                        success = false;
                        result = Some(format!("Failed to get configuration path: {e}"));
                    }
                }
            }
            Command::SaveConfigFile => {
                info!("IPC command: SaveConfigFile");
                match write_config(&state.config) {
                    Ok(_) => {
                        success = true;
                    }
                    Err(e) => {
                        success = false;
                        result = Some(format!("Failed to write current configuration: {e}"));
                    }
                }
            }
            Command::ReloadConfigFile => {
                info!("IPC command: ReloadConfigFile");
                match state.reload_config() {
                    Ok(_) => {
                        success = true;
                    }
                    Err(e) => {
                        success = false;
                        result = Some(format!("Failed to reload configuration: {e}"));
                    }
                }
            }
            Command::DoCompositorAction { action } => {
                match do_compositor_action(&action, state) {
                    Ok(_) => success = true,
                    Err(_) => {
                        success = false;
                        result = Some(format!("Failed to perform compositor action {:?}", action));
                    }
                }
            }
            Command::GetCameraInfo => {
                info!("IPC command: GetCameraInfo");

                result = Some(format!("Failed to get camera information"));
                if let Some(fop) = state.get_focused_output() {
                    if let Some(oe) = state.output_store.output_entry(&fop) {
                        success = true;
                        let vinfo = format!("Focused output camera location: {:?}", oe.camera.get_location());
                        let oinfo = format!("Focused output camera orientation: {:?}", oe.camera.get_orientation());
                        let vpinfo = format!("Focused output camera vp mat: {:?}", oe.camera.get_viewproj());
                        let vpinfosrt = format!("Focused output camera vp (scale,rot,trans)={:?}", oe.camera.get_viewproj().to_scale_rotation_translation());
                        result = Some(format!("{}\n{}\n{}\n{}\n", vinfo, oinfo, vpinfo, vpinfosrt));
                    }
                } else {
                    result = Some(format!("Failed to get camera information because there is no focused output"));
                }
            }
            Command::GetWindowsInfo => {
                info!("IPC command: GetWindowsInfo");
                let mut infostring = String::new();
                let focwin = state.get_focused_window();
                for window in state.window_store.windows() {
                    
                    infostring.push_str(&format!("Window ID #{:?}", window.id()));
                    match focwin {
                        Some(ref w) if w == window => infostring.push_str(" (focused):\n"),
                        _ => infostring.push_str(":\n"),
                    }
                    
                    if let Some(toplevel) = window.toplevel() {
                        with_states(toplevel.wl_surface(), |states| {
                            let role = states
                                .data_map
                                .get::<XdgToplevelSurfaceData>()
                                .unwrap()
                                .lock()
                                .unwrap();
                            infostring.push_str(&format!("Wayland top-level role info: {:?}\n", role));
                        });
                    }
                    // For if in the future we implement xwayland
                    // if let Some(x11) = window.x11_surface() {
                    //     infostring.push_str(&format!("X11 window.  title: {:?}, class: {:?}\n", x11.title(), x11.class()));
                    // };

                    if let Some(we) = state.window_store.get_entry(window) {
                        let model = &we.model;
                        let world_model = model.world_matrix(&we.window);
                        
                        infostring.push_str(&format!("Window model info: {:?}  World model matrix (scale,rot,trans)={:?}\n", model, world_model.to_scale_rotation_translation()));
                    }

                    infostring.push_str("\n");
                }
                // Remove the last two newline characters or no-op if empty
                infostring.pop(); 
                infostring.pop();

                success = true;
                result = Some(infostring);
            }
            Command::GetOutputInfo => {
                info!("IPC command: GetOutputInfo");

                result = Some(format!("Failed to get output information"));
                let mut infostring = String::new();
                let focout = state.get_focused_output();
                for (index, output) in state.output_store.outputs().enumerate() {
                    infostring.push_str(&format!("Ouput {:?}", index));
                    match focout {
                        Some(ref o) if o == output => infostring.push_str(" (focused):\n"),
                        _ => infostring.push_str(":\n"),
                    }
                    if let Some(oe) = state.output_store.output_entry(&output) {
                        infostring.push_str(&format!("Output entry: {:?}\n", oe));
                        success = true;
                    }
                    infostring.push_str("\n\n");
                }
                // Remove the last two newline characters or no-op if empty
                infostring.pop(); 
                infostring.pop();

                if success {
                    result = Some(infostring);
                }
            }
            Command::MoveWindowTo { x, y, z, windowid , preserve_orientation } => {
                info!("IPC command: MoveWindowTo");

                let windowop = match windowid {
                    Some(id) => {
                        let mut res = None;
                        result = Some(format!("Window with ID {} not found", id));
                        for w in state.window_store.windows() {
                            if w.id() == *id {
                                res = Some(w.clone());
                                break;
                            }
                        }
                        res
                    }
                    None => {
                        match state.get_focused_window() {
                            Some(w) => Some(w),
                            None =>  {
                                result = Some(format!("No focused window and no specific window ID provided"));
                                None
                            },
                        }
                    }
                };
                if let Some(window) = windowop {
                    result = Some(format!("Moved window ID {} to position ({}, {}, {})", window.id(), x, y, z));
                    if let Some(we) = state.window_store.get_entry_mut(&window) {
                        let orient_at = if *preserve_orientation {
                            None
                        } else {
                            let output = state.output_store.outputs_for_window(we).into_iter().next()
                                // The window may not be visible on any output, so fall back to the first one
                                .or_else(|| state.output_store.outputs().next().cloned());
                            output.and_then(|o| state.output_store.output_entry(&o))
                                .map(|oe| oe.camera.get_location())
                        };
                        we.model.set_location(Vec3::new(*x as f32, *y as f32, *z as f32), orient_at);
                        success = true;
                    } else {
                        result = Some(format!("Window ID {} not found in window store", window.id()));
                    }
                }
            }
        };        

        Ok(CommandResponse {command, success, result})
}
