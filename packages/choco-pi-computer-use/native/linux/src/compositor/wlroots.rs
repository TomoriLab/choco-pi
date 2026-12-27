use crate::atspi_engine::list_atspi_windows;
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::{crop_frame, CapturedFrame};
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use crate::virtual_input::probe_wlr_virtual_input;
use serde_json::{json, Map, Value};
use std::fs::OpenOptions;
use std::future::Future;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::pin::Pin;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

const SWAY_IPC_MAGIC: &[u8; 6] = b"i3-ipc";
const SWAY_IPC_RUN_COMMAND: u32 = 0;
const SWAY_IPC_GET_TREE: u32 = 4;

fn connect_wl(wayland_display: Option<&str>) -> Option<Connection> {
    if let Some(display) = wayland_display {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let path = PathBuf::from(runtime).join(display);
        let stream = std::os::unix::net::UnixStream::connect(path).ok()?;
        Connection::from_socket(stream).ok()
    } else {
        Connection::connect_to_env().ok()
    }
}

#[derive(Default)]
struct ToplevelEntry {
    id: i64,
    title: String,
    app_id: String,
    focused: bool,
    minimized: bool,
    wlr_handle: Option<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1>,
}

#[derive(Default)]
struct ForeignToplevelState {
    ext_list: Option<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
    wlr_mgr: Option<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1>,
    seat: Option<wayland_client::protocol::wl_seat::WlSeat>,
    entries: Vec<ToplevelEntry>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ForeignToplevelState {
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
                "ext_foreign_toplevel_list_v1" => {
                    state.ext_list = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_foreign_toplevel_manager_v1" => {
                    state.wlr_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wayland_client::protocol::wl_seat::WlSeat, ()> for ForeignToplevelState {
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_seat::WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for ForeignToplevelState {
    fn event(
        state: &mut Self,
        _: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            let id = i64::from(toplevel.id().protocol_id());
            state.entries.push(ToplevelEntry {
                id,
                ..Default::default()
            });
        }
    }

    wayland_client::event_created_child!(ForeignToplevelState, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()>
    for ForeignToplevelState
{
    fn event(
        state: &mut Self,
        proxy: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = i64::from(proxy.id().protocol_id());
        if let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) {
            match event {
                ext_foreign_toplevel_handle_v1::Event::Title { title } => entry.title = title,
                ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => entry.app_id = app_id,
                _ => {}
            }
        }
    }
}

impl Dispatch<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, ()>
    for ForeignToplevelState
{
    fn event(
        state: &mut Self,
        _: &zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            let id = i64::from(toplevel.id().protocol_id()) + 100_000;
            state.entries.push(ToplevelEntry {
                id,
                wlr_handle: Some(toplevel),
                ..Default::default()
            });
        }
    }

    wayland_client::event_created_child!(ForeignToplevelState, zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ()>
    for ForeignToplevelState
{
    fn event(
        state: &mut Self,
        proxy: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = i64::from(proxy.id().protocol_id()) + 100_000;
        if let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) {
            match event {
                zwlr_foreign_toplevel_handle_v1::Event::Title { title } => entry.title = title,
                zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => entry.app_id = app_id,
                zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                    for chunk in raw.as_chunks::<4>().0 {
                        let code = u32::from_ne_bytes(*chunk);
                        if code == 2 {
                            entry.focused = true;
                        } else if code == 1 {
                            entry.minimized = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

pub fn list_wayland_foreign_toplevels(wayland_display: Option<&str>) -> Vec<WindowInfo> {
    let Some(conn) = connect_wl(wayland_display) else {
        return Vec::new();
    };
    let mut queue = conn.new_event_queue::<ForeignToplevelState>();
    let qh = queue.handle();
    let mut state = ForeignToplevelState::default();
    let _reg = conn.display().get_registry(&qh, ());
    let _ = queue.roundtrip(&mut state);
    let _ = queue.roundtrip(&mut state);

    let prefer_wlr = state.entries.iter().any(|e| e.wlr_handle.is_some());
    state
        .entries
        .into_iter()
        .filter(|e| !prefer_wlr || e.wlr_handle.is_some())
        .enumerate()
        .map(|(idx, entry)| {
            let wire_ref = format!("wl-toplevel:{}", entry.id);
            WindowInfo {
                kind: "window".to_string(),
                root_ref: wire_ref.clone(),
                window_ref: wire_ref,
                window_id: entry.id,
                pid: 0,
                app_name: if entry.app_id.is_empty() {
                    "Wayland Window".to_string()
                } else {
                    entry.app_id.clone()
                },
                bundle_id: if entry.app_id.is_empty() {
                    None
                } else {
                    Some(entry.app_id)
                },
                title: entry.title,
                role: Some("Window".to_string()),
                subrole: None,
                z_order: idx as i64,
                frame_points: FramePoints {
                    x: 0.0,
                    y: 0.0,
                    w: 1280.0,
                    h: 720.0,
                },
                scale_factor: 1.0,
                is_onscreen: !entry.minimized,
                is_focused: entry.focused,
                is_minimized: entry.minimized,
                is_main: entry.focused,
                is_modal: false,
                off_space: false,
                off_space_access: None,
                metadata: Map::new(),
            }
        })
        .collect()
}

fn activate_wlr_toplevel(
    wayland_display: Option<&str>,
    target_title: Option<&str>,
    target_app: Option<&str>,
) -> bool {
    let Some(conn) = connect_wl(wayland_display) else {
        return false;
    };
    let mut queue = conn.new_event_queue::<ForeignToplevelState>();
    let qh = queue.handle();
    let mut state = ForeignToplevelState::default();
    let _reg = conn.display().get_registry(&qh, ());
    let _ = queue.roundtrip(&mut state);
    let _ = queue.roundtrip(&mut state);
    let Some(seat) = state.seat.as_ref() else {
        return false;
    };
    for entry in &state.entries {
        let Some(ref handle) = entry.wlr_handle else {
            continue;
        };
        let title_ok = target_title.is_some_and(|t| !t.is_empty() && entry.title == t);
        let app_ok =
            target_app.is_some_and(|a| !a.is_empty() && entry.app_id.eq_ignore_ascii_case(a));
        if title_ok || app_ok {
            handle.activate(seat);
            let _ = queue.roundtrip(&mut state);
            return true;
        }
    }
    false
}

#[derive(Default)]
struct ScreencopyState {
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    screencopy: Option<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1>,
    width: u32,
    height: u32,
    stride: u32,
    format: Option<wl_shm::Format>,
    ready: bool,
    failed: bool,
    buffer_ready: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ScreencopyState {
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
                "wl_shm" => state.shm = Some(registry.bind(name, version.min(1), qh, ())),
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, ()> for ScreencopyState {
    fn event(
        _: &mut Self,
        _: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        _: zwlr_screencopy_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for ScreencopyState {
    fn event(
        state: &mut Self,
        _: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let wayland_client::WEnum::Value(fmt) = format {
                    state.format = Some(fmt);
                }
                state.width = width;
                state.height = height;
                state.stride = stride;
                state.buffer_ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => state.failed = true,
            _ => {}
        }
    }
}

pub fn capture_output_screencopy(wayland_display: Option<&str>) -> Option<CapturedFrame> {
    let conn = connect_wl(wayland_display)?;
    let mut queue = conn.new_event_queue::<ScreencopyState>();
    let qh = queue.handle();
    let mut state = ScreencopyState::default();
    let _reg = conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut state).ok()?;

    let (shm, output, mgr) = (
        state.shm.clone()?,
        state.output.clone()?,
        state.screencopy.clone()?,
    );
    let frame = mgr.capture_output(0, &output, &qh, ());
    queue.roundtrip(&mut state).ok()?;
    if !state.buffer_ready || state.width == 0 || state.height == 0 {
        frame.destroy();
        return None;
    }

    let size = (state.stride as usize) * (state.height as usize);
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let path = PathBuf::from(runtime).join(format!(
        "choco-pi-shm-{}-{}.bin",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .ok()?;
    let _ = std::fs::remove_file(&path);
    file.set_len(size as u64).ok()?;

    let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
    let fmt = state.format.unwrap_or(wl_shm::Format::Xrgb8888);
    let buffer = pool.create_buffer(
        0,
        state.width as i32,
        state.height as i32,
        state.stride as i32,
        fmt,
        &qh,
        (),
    );
    frame.copy(&buffer);

    for _ in 0..20 {
        queue.roundtrip(&mut state).ok()?;
        if state.ready || state.failed {
            break;
        }
    }
    buffer.destroy();
    pool.destroy();
    frame.destroy();
    if !state.ready {
        return None;
    }

    file.seek(SeekFrom::Start(0)).ok()?;
    let mut raw = vec![0u8; size];
    file.read_exact(&mut raw).ok()?;
    let w = state.width as usize;
    let h = state.height as usize;
    let stride = state.stride as usize;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let src = &raw[y * stride..y * stride + w * 4];
        let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let i = x * 4;
            match fmt {
                wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => {
                    dst[i] = src[i + 2];
                    dst[i + 1] = src[i + 1];
                    dst[i + 2] = src[i];
                    dst[i + 3] = if fmt == wl_shm::Format::Xrgb8888 {
                        255
                    } else {
                        src[i + 3]
                    };
                }
                _ => dst[i..i + 4].copy_from_slice(&src[i..i + 4]),
            }
        }
    }
    Some(CapturedFrame {
        width: state.width,
        height: state.height,
        rgba,
    })
}

async fn sway_ipc(sock_path: &str, msg_type: u32, payload: &str) -> Result<String, String> {
    let mut stream = UnixStream::connect(sock_path)
        .await
        .map_err(|e| format!("sway ipc connect: {e}"))?;
    let payload_bytes = payload.as_bytes();
    let mut header = Vec::with_capacity(14 + payload_bytes.len());
    header.extend_from_slice(SWAY_IPC_MAGIC);
    header.extend_from_slice(&(payload_bytes.len() as u32).to_ne_bytes());
    header.extend_from_slice(&msg_type.to_ne_bytes());
    header.extend_from_slice(payload_bytes);
    stream
        .write_all(&header)
        .await
        .map_err(|e| format!("sway ipc write: {e}"))?;
    let mut reply_hdr = [0u8; 14];
    stream
        .read_exact(&mut reply_hdr)
        .await
        .map_err(|e| format!("sway ipc read header: {e}"))?;
    let len = u32::from_ne_bytes([reply_hdr[6], reply_hdr[7], reply_hdr[8], reply_hdr[9]]) as usize;
    let mut body = vec![0u8; len];
    stream
        .read_exact(&mut body)
        .await
        .map_err(|e| format!("sway ipc read body: {e}"))?;
    String::from_utf8(body).map_err(|e| format!("sway ipc utf8: {e}"))
}

fn collect_sway_nodes(
    node: &Value,
    active_workspace: Option<&str>,
    current_ws: Option<&str>,
    out: &mut Vec<WindowInfo>,
) {
    let node_type = node.get("type").and_then(Value::as_str).unwrap_or("");
    let ws = if node_type == "workspace" {
        node.get("name").and_then(Value::as_str)
    } else {
        current_ws
    };
    if let Some(pid) = node.get("pid").and_then(Value::as_i64).filter(|&p| p > 0) {
        let id = node
            .get("id")
            .and_then(Value::as_i64)
            .unwrap_or((out.len() + 1) as i64);
        let title = node
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let app_id = node
            .get("app_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let focused = node
            .get("focused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let visible = node.get("visible").and_then(Value::as_bool).unwrap_or(true);
        let rect = node.get("rect");
        let frame = FramePoints {
            x: rect
                .and_then(|r| r.get("x"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            y: rect
                .and_then(|r| r.get("y"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            w: rect
                .and_then(|r| r.get("width"))
                .and_then(Value::as_f64)
                .unwrap_or(800.0)
                .max(1.0),
            h: rect
                .and_then(|r| r.get("height"))
                .and_then(Value::as_f64)
                .unwrap_or(600.0)
                .max(1.0),
        };
        let on_active = active_workspace.is_none() || ws == active_workspace;
        let wire_ref = format!("sway:{id}");
        out.push(WindowInfo {
            kind: "window".to_string(),
            root_ref: wire_ref.clone(),
            window_ref: wire_ref,
            window_id: id,
            pid: pid as i32,
            app_name: app_id.clone().unwrap_or_else(|| format!("pid {pid}")),
            bundle_id: app_id,
            title,
            role: Some("Window".to_string()),
            subrole: None,
            z_order: out.len() as i64,
            frame_points: frame,
            scale_factor: 1.0,
            is_onscreen: visible && on_active,
            is_focused: focused,
            is_minimized: !visible && on_active,
            is_main: focused,
            is_modal: false,
            off_space: !on_active,
            off_space_access: if !on_active {
                Some("resolved".to_string())
            } else {
                None
            },
            metadata: Map::new(),
        });
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                collect_sway_nodes(child, active_workspace, ws, out);
            }
        }
    }
}

pub struct WlrootsAdapter {
    wayland_display: Option<String>,
    sway_sock: Option<String>,
    is_virtual: bool,
}

impl WlrootsAdapter {
    pub fn new(wayland_display: Option<String>) -> Self {
        let sway_sock = std::env::var("SWAYSOCK")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Self {
            wayland_display,
            sway_sock,
            is_virtual: false,
        }
    }

    pub fn isolated_sway(wayland_display: String, sway_sock: Option<String>) -> Self {
        Self {
            wayland_display: Some(wayland_display),
            sway_sock,
            is_virtual: true,
        }
    }
}

impl CompositorAdapter for WlrootsAdapter {
    fn name(&self) -> &'static str {
        if self.sway_sock.is_some() {
            if self.is_virtual {
                "sway-virtual"
            } else {
                "sway"
            }
        } else {
            "wlroots"
        }
    }

    fn display_server(&self) -> DisplayServerKind {
        if self.is_virtual {
            DisplayServerKind::Virtual
        } else {
            DisplayServerKind::Wayland
        }
    }

    fn capabilities(&self) -> CompositorCapabilities {
        let (vp, vk) = probe_wlr_virtual_input(self.wayland_display.as_deref());
        CompositorCapabilities {
            window_list: true,
            window_geometry: self.sway_sock.is_some(),
            focus_window: true,
            restore_focus: true,
            off_space_detection: self.sway_sock.is_some(),
            direct_capture: true,
            direct_input: false,
            virtual_input_protocols: vp && vk,
        }
    }

    fn list_windows<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(ref sock) = self.sway_sock {
                if let Ok(raw) = sway_ipc(sock, SWAY_IPC_GET_TREE, "").await {
                    if let Ok(tree) = serde_json::from_str::<Value>(&raw) {
                        let mut out = Vec::new();
                        collect_sway_nodes(&tree, None, None, &mut out);
                        return Ok(out);
                    }
                }
            }
            let display = self.wayland_display.clone();
            let toplevels = tokio::task::spawn_blocking(move || {
                list_wayland_foreign_toplevels(display.as_deref())
            })
            .await
            .unwrap_or_default();
            if !toplevels.is_empty() {
                if let Ok(atspi_wins) = list_atspi_windows(atspi_bus).await {
                    let enriched: Vec<WindowInfo> = toplevels
                        .into_iter()
                        .map(|mut w| {
                            if let Some(matched) = atspi_wins
                                .iter()
                                .find(|a| !w.title.is_empty() && a.title == w.title)
                            {
                                w.pid = matched.pid;
                                if w.bundle_id.is_none() {
                                    w.bundle_id = matched.bundle_id.clone();
                                }
                            }
                            w
                        })
                        .collect();
                    return Ok(enriched);
                }
                return Ok(toplevels);
            }
            list_atspi_windows(atspi_bus)
                .await
                .map_err(|e| BridgeError::new("window_list_failed", e))
        })
    }

    fn get_frontmost<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<WindowInfo, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let windows = self.list_windows(atspi_bus).await?;
            windows
                .iter()
                .find(|w| w.is_focused)
                .or_else(|| windows.first())
                .cloned()
                .ok_or_else(|| BridgeError::new("no_frontmost", "No focused wlroots window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(ref sock) = self.sway_sock {
                if let Some(wid) = window_id {
                    let cmd = format!("[con_id={wid}] focus");
                    let ok = sway_ipc(sock, SWAY_IPC_RUN_COMMAND, &cmd).await.is_ok();
                    return Ok(json!({ "focused": ok, "raised": ok }));
                }
            }
            let windows = self.list_windows(None).await.unwrap_or_default();
            let target = windows.into_iter().find(|w| {
                window_ref.is_some_and(|r| w.window_ref == r)
                    || window_id.is_some_and(|id| w.window_id == id)
                    || pid.is_some_and(|p| w.pid == p)
            });
            let Some(win) = target else {
                return Ok(json!({ "focused": false, "reason": "window_not_found" }));
            };
            let display = self.wayland_display.clone();
            let title = win.title.clone();
            let app = win.bundle_id.clone();
            let ok = tokio::task::spawn_blocking(move || {
                activate_wlr_toplevel(display.as_deref(), Some(&title), app.as_deref())
            })
            .await
            .unwrap_or(false);
            Ok(json!({ "focused": ok, "raised": ok }))
        })
    }

    fn restore_user_focus<'a>(
        &'a self,
        pid: i32,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        window_title: Option<&'a str>,
        expected_frontmost_pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(expected) = expected_frontmost_pid {
                if let Ok(cur) = self.get_frontmost(None).await {
                    if cur.pid > 0 && cur.pid != expected {
                        return Ok(json!({
                            "restored": false,
                            "appRestored": false,
                            "windowRestored": false,
                            "reason": "frontmost_changed",
                            "frontmostBefore": cur.pid,
                        }));
                    }
                }
            }
            let res = self.focus_window(window_id, window_ref, Some(pid)).await?;
            let ok = res.get("focused").and_then(Value::as_bool).unwrap_or(false);
            let _ = window_title;
            Ok(json!({
                "restored": ok,
                "appRestored": ok,
                "windowRestored": ok,
                "reason": if ok { "restored" } else { "focus_failed" }
            }))
        })
    }

    fn set_window_frame<'a>(
        &'a self,
        _window_id: i64,
        _x: i32,
        _y: i32,
        _w: i32,
        _h: i32,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(json!({ "ok": false })) })
    }

    fn capture_window_rgba<'a>(
        &'a self,
        window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>> {
        Box::pin(async move {
            let display = self.wayland_display.clone();
            let frame =
                tokio::task::spawn_blocking(move || capture_output_screencopy(display.as_deref()))
                    .await
                    .ok()??;
            if self.sway_sock.is_some() {
                Some(crop_frame(
                    &frame,
                    Some(&window.frame_points),
                    window.scale_factor,
                ))
            } else {
                Some(frame)
            }
        })
    }
}
