/// The compositor side of IPC functionality.  This is distinct from ipc.rs
/// in that it is part of the xrcomp binary instead of the lib crate.

use interprocess::local_socket;
use interprocess::local_socket::{prelude::*, ListenerNonblockingMode, ListenerOptions};
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;

use std::io::{self, Read};

use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData};

use tracing::{warn, info};

use glam::Mat4;

use xrcomp::ipc::{Command, CommandResponse};
use xrcomp::conf::{write_config, get_config_path};

use crate::state::{Backend, State, OutputKey};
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

    let mut read_buffer = Vec::new(); //TODO: FIX BUG
    let _ = state.loop_handle.insert_source(
        Generic::new(stream, Interest::READ, Mode::Level),
        move |_, stream, mut state| {
            // calloop only hands out &NoIoDrop<UdsStream> safely, but Read/Write are
            // implemented for &UdsStream, so read/write through a shared reference.
            let mut stream: &UdsStream = stream;

            match stream.read_to_end(&mut read_buffer) {
                Ok(_) => {},
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {},
                Err(e) => {
                    warn!("IPC read failed: {e}");
                    return Ok(PostAction::Remove);
                }
            }

            match process_message(&read_buffer, &mut state) {
                Ok(response) => {
                    match serde_json::to_writer(stream, &response) {
                        Ok(_) => {},
                        Err(e) =>  warn!("IPC response write failed: {e}")
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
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
            Command::RunClientCommand{cmd} => {
                let spawned = std::process::Command::new(cmd.clone()).spawn();
                (success, result) = match spawned {
                    Ok(c) => (true, Some(c.id().to_string())),
                    Err(e) => {
                        let errmsg = format!("Failed to run command \"{cmd}\" due to error: {e:?}");
                        warn!(errmsg);
                        (false, Some(errmsg.to_string()))
                    }
                };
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
                    if let (Some(camera), Some(output_geo)) = (
                        state.output_cameras.get(&OutputKey::from(&fop)),
                        state.window_store.output_geometry(&fop),
                    ) {
                        let v = &camera.view;
                        let p = &camera.projection(output_geo.size);
                        fn mat_info(mat: Mat4) -> String {
                            let (s, r, t) = mat.to_scale_rotation_translation();
                            let aa = r.to_axis_angle();
                            format!("scale={:?}, rotation={:?} (axis-angle={:?}), translation={:?}", s, r, aa, t)
                        }
                        success = true;
                        let vinfo = format!("Focused output view info: {}", mat_info(*v));
                        let pinfo = format!("Focused output proj info: {}", mat_info(*p));
                        let vpinfo = format!("Focused output vp info: {}", mat_info(*p * *v));
                        let finfo = format!("Focused output camera focal length: {} logical px", camera.focal_length);
                        result = Some(format!("{}\n{}\n{}\n{}", vinfo, pinfo, vpinfo, finfo));
                    }
                }
            }
            Command::GetWindowsInfo => {
                info!("IPC command: GetWindowsInfo");
                let mut infostring = String::new();
                for window in state.window_store.windows() {
                    
                    infostring.push_str(&format!("Window ID: {:?}\n", window.id()));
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

                    infostring.push_str("\n");
                }
                // Remove the last two newline characters or no-op if empty
                infostring.pop(); 
                infostring.pop();

                success = true;
                result = Some(infostring);
            }
        };        

        Ok(CommandResponse {command, success, result})
}
