use clap::{CommandFactory, Parser};
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::PathBuf;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
    seat::{SeatState, SeatHandler, Capability,
        pointer::{PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT}},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface, wl_pointer, wl_seat},
    Connection, QueueHandle,
};

#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    xwindow: usize,
    ywindow: usize,
    #[arg(long, num_args = 4, value_names = ["r", "g", "b", "a"])]
    click_color: Option<Vec<u8>>,

    /// A byte stream of the repeating pattern (r,g,b,a,term) where "term" is 0 if the row is continuing and 1 if it is the last pixel of the row
    input: Option<PathBuf>
}

#[derive(Debug, Clone, Copy)]
struct Pixel {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

fn main()  -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    let mut buffer: Vec<u8> = Vec::new();
    
    match cli.input.as_deref() {
        Some(path) if path.as_os_str() != "-" => {
            println!("Read from file \"{:?}\"", path);
            buffer = fs::read(path)?;
        }
        _ => {
            if io::stdin().is_terminal() {
                Cli::command().print_help()?;
                std::process::exit(2);
            }
            println!("Read from stdin");
            io::stdin().read_to_end(&mut buffer)?;
            println!("Read {} bytes from stdin", buffer.len());
        }
    }

    let (pixels, imwidth, imheight) = match parse_input_bytes(&buffer) {
        Ok((pixels, imwidth, imheight)) => (pixels, imwidth, imheight),
        Err(_) => {
            eprintln!("Failed to parse input bytes");
            std::process::exit(1);
        }
    };

    let conn = Connection::connect_to_env().unwrap();

    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap();
    let qh = event_queue.handle();

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor_state: CompositorState::bind(&globals, &qh)
            .expect("wl_compositor not available"),
        shm_state: Shm::bind(&globals, &qh).expect("wl_shm not available"),
        xdg_shell_state: XdgShell::bind(&globals, &qh).expect("xdg shell not available"),
        seat_state: SeatState::new(&globals, &qh),

        pool: None,
        windows: Vec::new(),
        pointer: None,
    };

    let mut pool_size = 0;

    let surface = state.compositor_state.create_surface(&qh);

    pool_size += imwidth * imheight * 4;

    let window =
        state.xdg_shell_state.create_window(surface, WindowDecorations::ServerDefault, &qh);
    window.set_title("Image Viewer");
    // GitHub does not let projects use the `org.github` domain but the `io.github` domain is fine.
    window.set_app_id("io.github.eteq.xrcomp.image_viewer");

    // In order for the window to be mapped, we need to perform an initial commit with no attached buffer.
    // For more info, see WaylandSurface::commit
    //
    // The compositor will respond with an initial configure that we can then use to present to the window with
    // the correct options.
    window.commit();

    let click_color = match cli.click_color {
        Some(color) => {
            Pixel{ r: color[0], g: color[1], b: color[2], a: color[3] }
        }
        None => { Pixel{ r: 255, g: 0, b: 0, a: 255 } }
    };

    state.windows.push(ImageViewer {
        width: cli.xwindow as u32,
        height: cli.ywindow as u32,
        window,
        pixels,
        imwidth,
        imheight,
        first_configure: true,
        damaged: true,
        buffer: None,
        click_color,
    });

    println!("Image size: {}x{}", imwidth, imheight);
    let pool = SlotPool::new(pool_size as usize, &state.shm_state).expect("Failed to create pool");
    state.pool = Some(pool);

    // We don't draw immediately, the configure will notify us when to first draw.

    loop {
        event_queue.blocking_dispatch(&mut state).unwrap();

        if state.windows.is_empty() {
            break;
        }
    }

    Ok(())
}

fn parse_input_bytes(buffer: &[u8]) -> Result<(Vec<Vec<Pixel>>, usize, usize), ()> {
    println!("Parsing input, total bytes: {}", buffer.len());
    let (chunks, remainder) = buffer.as_chunks::<5>();
    if remainder.len() != 0 {
        eprintln!("Invalid input length - must be a multiple of 5");
        return Err(());
    }

    let mut pixels: Vec<Vec<Pixel>> = Vec::new();
    let mut row: Vec<Pixel> = Vec::new();
    let mut imwidth = 0;
    for &[r, g,b, a, term] in chunks {
        row.push(Pixel { r, g, b, a });
        
        match term  {
            1 => {
                // End of row
                if imwidth == 0 {
                    imwidth = row.len();
                } else {
                    if row.len() != imwidth {
                        eprintln!("Inconsistent row length in row {}", pixels.len()+1);
                        return Err(());
                    }
                }

                pixels.push(row);
                row = Vec::new();
            }
            0 => {} // continue the row
            _ => {
                eprintln!("Invalid term value - must be 0 or 1");
                return Err(());
            }
        }
    }
    let imheight = pixels.len();

    Ok((pixels, imwidth, imheight))
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    compositor_state: CompositorState,
    shm_state: Shm,
    xdg_shell_state: XdgShell,
    seat_state: SeatState,

    pool: Option<SlotPool>,
    windows: Vec<ImageViewer>,
    pointer: Option<wl_pointer::WlPointer>,
}

struct ImageViewer {
    window: Window,
    width: u32,
    height: u32,
    pixels: Vec<Vec<Pixel>>,
    imwidth: usize,
    imheight: usize,
    buffer: Option<Buffer>,
    first_configure: bool,
    damaged: bool,
    click_color: Pixel,
}

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
        // Not needed for this example.
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
        // Not needed for this example.
    }

    fn frame(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        self.draw(conn, qh);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
        // Not needed for this example.
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
        // Not needed for this example.
    }
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        self.windows.retain(|v| v.window != *window);
    }

    fn configure(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        for viewer in &mut self.windows {
            if viewer.window != *window {
                continue;
            }

            viewer.buffer = None;
            viewer.width = configure.new_size.0.map(|v| v.get()).unwrap_or(viewer.width);
            viewer.height = configure.new_size.1.map(|v| v.get()).unwrap_or(viewer.height);
            viewer.damaged = true;

            // Initiate the first draw.
            viewer.first_configure = false;
        }
        self.draw(conn, qh);
    }
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm_state
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            let pointer = self
                .seat_state
                .get_pointer(qh, &seat)
                .expect("Failed to create pointer");
            self.pointer = Some(pointer);
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for State {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let mut needs_redraw = false;
        for event in events {
            let windowop = self.windows.iter_mut().find(|v| v.window.wl_surface() == &event.surface);
            let viewer = if windowop.is_none() {
                continue;
            } else {
                windowop.unwrap()
            };
            match event.kind {
                PointerEventKind::Release { time: _, button, serial: _ } if button == BTN_LEFT => {
                    let (x,y) = event.position;

                    let (i_image_x, i_image_y) = get_image_coords(x, y, 
                        viewer.imwidth, viewer.imheight, viewer.width, viewer.height);

                    viewer.pixels[i_image_y][i_image_x] = viewer.click_color;
                    viewer.damaged = true;
                    needs_redraw = true;
                }
                _ => {}
            }
        }
        if needs_redraw {
            self.draw(conn, qh);
        }
    }
}

impl State {
    pub fn draw(&mut self, _conn: &Connection, qh: &QueueHandle<Self>) {
        for viewer in &mut self.windows {
            if viewer.first_configure || !viewer.damaged {
                continue;
            }
            let window = &viewer.window;
            let width = viewer.width;
            let height = viewer.height;
            let imwidth = viewer.imwidth;
            let imheight = viewer.imheight;
            let stride = viewer.width as i32 * 4;
            let pool = self.pool.as_mut().unwrap();

            let buffer = viewer.buffer.get_or_insert_with(|| {
                pool.create_buffer(width as i32, height as i32, stride, wl_shm::Format::Argb8888)
                    .expect("create buffer")
                    .0
            });

            let canvas = match pool.canvas(buffer) {
                Some(canvas) => canvas,
                None => {
                    // This should be rare, but if the compositor has not released the previous
                    // buffer, we need double-buffering.
                    let (second_buffer, canvas) = pool
                        .create_buffer(
                            viewer.width as i32,
                            viewer.height as i32,
                            stride,
                            wl_shm::Format::Argb8888,
                        )
                        .expect("create buffer");
                    *buffer = second_buffer;
                    canvas
                }
            };

            // Draw to the window:
            {
                // Nearest neighbor interpolation
                for (i, argb) in canvas.chunks_exact_mut(4).enumerate() {
                    let i_x = i % width as usize;
                    let i_y = i / width as usize;
                    let (i_image_x, i_image_y) = get_image_coords(i_x as f64, i_y as f64, imwidth, imheight, width, height);
                    // let i_x = i % width as usize;
                    // let i_y = i / width as usize;
                    // let frac_i_image_x = (i_x as f32 - 0.5) * imwidth as f32 / width as f32 - 0.5;
                    // let frac_i_image_y = (i_y as f32 - 0.5) * imheight as f32 / height as f32 - 0.5;
                    // let i_image_x = (frac_i_image_x.round() as usize).clamp(0, imwidth - 1);
                    // let i_image_y = (frac_i_image_y.round() as usize).clamp(0, imheight - 1);

                    let pixel = &viewer.pixels[i_image_y][i_image_x];
                    argb[3] = pixel.a;
                    argb[2] = pixel.r;
                    argb[1] = pixel.g;
                    argb[0] = pixel.b;
                }
            }

            // Damage the entire window
            window.wl_surface().damage_buffer(0, 0, viewer.width as i32, viewer.height as i32);
            viewer.damaged = false;

            // Request our next frame
            window.wl_surface().frame(qh, FrameCallbackData(window.wl_surface().clone()));

            // Attach and commit to present.
            buffer.attach_to(window.wl_surface()).expect("buffer attach");
            window.wl_surface().commit();
        }
    }
}

delegate_registry!(State);

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers!(OutputState);
}

fn get_image_coords(i_x: f64, i_y:f64 , 
                    imwidth: usize, imheight: usize, 
                    width: u32, height: u32) -> (usize, usize) {
                    let frac_i_image_x = (i_x - 0.5) * imwidth as f64 / width as f64 - 0.5;
                    let frac_i_image_y = (i_y - 0.5) * imheight as f64 / height as f64 - 0.5;
                    let i_image_x = (frac_i_image_x.round() as usize).clamp(0, imwidth - 1);
                    let i_image_y = (frac_i_image_y.round() as usize).clamp(0, imheight - 1);

                    return (i_image_x, i_image_y);
}


smithay_client_toolkit::delegate_dispatch2!(State);