use nix::libc::O_TMPFILE;
use std::fs::OpenOptions;
use std::io::{Error, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use tokio::io::Interest;
use tokio::net::UnixStream;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_output, wl_region, wl_registry, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

const SIZE: i32 = 33;

struct Output {
    handle: wl_output::WlOutput,
    origin: (i32, i32),
    size: Option<(i32, i32)>,
}

#[derive(Default)]
struct State {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    outputs: Vec<Output>,
    manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    configured: bool,
    closed: bool,
    done: bool,
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "zwlr_layer_shell_v1" => state.shell = Some(registry.bind(name, 1, qh, ())),
                "zxdg_output_manager_v1" => state.manager = Some(registry.bind(name, 1, qh, ())),
                "wl_output" => state.outputs.push(Output {
                    handle: registry.bind(name, version.min(2), qh, ()),
                    origin: (0, 0),
                    size: None,
                }),
                _ => {}
            }
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[*index];
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => output.origin = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                output.size = Some((width, height))
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.done = true;
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                state.configured = true;
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

fn marker_pixels(center_x: i32, center_y: i32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let distance_squared = (x - center_x).pow(2) + (y - center_y).pow(2);
            let color: u32 = match distance_squared {
                0..=4 | 81..=144 => 0xff00d4ff,
                5..=9 | 64..=80 => 0xffffffff,
                145..=196 => 0xff102030,
                _ => 0,
            };
            pixels.extend(color.to_ne_bytes());
        }
    }
    pixels
}

fn placement(coordinate: f64, origin: i32, length: i32) -> Option<(i32, i32)> {
    let local = coordinate - f64::from(origin);
    if !(0.0..f64::from(length)).contains(&local) {
        return None;
    }
    let pixel = (local.round() as i32).min(length - 1);
    let offset = (pixel - SIZE / 2).clamp(0, (length - SIZE).max(0));
    Some((offset, pixel - offset))
}

pub(super) struct CursorLayer {
    state: State,
    queue: EventQueue<State>,
    socket: UnixStream,
}

impl CursorLayer {
    async fn dispatch_until(&mut self, complete: fn(&State) -> bool) -> Option<()> {
        loop {
            self.queue.dispatch_pending(&mut self.state).ok()?;
            if self.state.closed {
                return None;
            }
            self.queue.flush().ok()?;
            if complete(&self.state) {
                return Some(());
            }
            self.socket
                .async_io(Interest::READABLE, || {
                    let Some(reader) = self.queue.prepare_read() else {
                        return Ok(());
                    };
                    reader.read().map_err(|error| match error {
                        WaylandError::Io(error) => error,
                        other => Error::other(other),
                    })?;
                    Ok(())
                })
                .await
                .ok()?;
        }
    }

    async fn sync(&mut self, conn: &Connection) -> Option<()> {
        self.state.done = false;
        conn.display().sync(&self.queue.handle(), ());
        self.dispatch_until(|state| state.done).await
    }

    pub(super) async fn present(display: Option<&str>, x: f64, y: f64) -> Option<Self> {
        let mut path = PathBuf::from(
            display
                .map(Into::into)
                .or_else(|| std::env::var_os("WAYLAND_DISPLAY"))?,
        );
        if !path.is_absolute() {
            path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(path);
        }
        let stream = UnixStream::connect(path).await.ok()?.into_std().ok()?;
        let conn = Connection::from_socket(stream.try_clone().ok()?).ok()?;
        let mut client = Self {
            state: State::default(),
            queue: conn.new_event_queue(),
            socket: UnixStream::from_std(stream).ok()?,
        };
        let qh = client.queue.handle();
        conn.display().get_registry(&qh, ());
        client.sync(&conn).await?;
        let shell = client.state.shell.as_ref()?.clone();
        if let Some(manager) = &client.state.manager {
            for (index, output) in client.state.outputs.iter().enumerate() {
                manager.get_xdg_output(&output.handle, &qh, index);
            }
            client.sync(&conn).await?;
        }

        let (output, (left, center_x), (top, center_y)) =
            client.state.outputs.iter().find_map(|output| {
                let (width, height) = output.size.or_else(|| {
                    (client.state.outputs.len() == 1).then_some((i32::MAX, i32::MAX))
                })?;
                Some((
                    &output.handle,
                    placement(x, output.origin.0, width)?,
                    placement(y, output.origin.1, height)?,
                ))
            })?;
        let compositor = client.state.compositor.as_ref()?;
        let surface = compositor.create_surface(&qh, ());
        let layer = shell.get_layer_surface(
            &surface,
            Some(output),
            zwlr_layer_shell_v1::Layer::Overlay,
            "choco-pi-agent-cursor".into(),
            &qh,
            (),
        );
        layer.set_size(SIZE as u32, SIZE as u32);
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left);
        layer.set_margin(top, 0, 0, left);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        let empty = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        surface.commit();
        client.dispatch_until(|state| state.configured).await?;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_TMPFILE)
            .mode(0o600)
            .open("/dev/shm")
            .ok()?;
        file.write_all(&marker_pixels(center_x, center_y)).ok()?;
        let pool = client
            .state
            .shm
            .as_ref()?
            .create_pool(file.as_fd(), SIZE * SIZE * 4, &qh, ());
        let buffer = pool.create_buffer(0, SIZE, SIZE, SIZE * 4, wl_shm::Format::Argb8888, &qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, SIZE, SIZE);
        client.state.done = false;
        surface.frame(&qh, ());
        surface.commit();
        client.dispatch_until(|state| state.done).await?;
        Some(client)
    }

    pub(super) async fn wait_closed(&mut self) {
        self.dispatch_until(|_| false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{marker_pixels, placement, SIZE};

    #[test]
    fn marker_stays_on_the_acted_output_at_shared_edges() {
        for (x, y) in [(-1920, 0), (-1, 1079), (-720, 120)] {
            assert!(placement(x.into(), 0, 1920).is_none());
            let (left, center_x) = placement(x.into(), -1920, 1920).unwrap();
            let (top, center_y) = placement(y.into(), 0, 1080).unwrap();
            assert!(left >= 0 && left + SIZE <= 1920);
            assert!(top >= 0 && top + SIZE <= 1080);
            let pixels = marker_pixels(center_x, center_y);
            for (index, &pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                let global_x = -1920 + left + index as i32 % SIZE;
                let global_y = top + index as i32 / SIZE;
                let distance = (global_x - x).pow(2) + (global_y - y).pow(2);
                if distance == 0 {
                    assert_ne!(pixel, [0; 4]);
                } else if distance > 16 * 16 {
                    assert_eq!(pixel, [0; 4]);
                }
            }
        }
        assert!(placement(0.0, -1920, 1920).is_none());
    }
}
