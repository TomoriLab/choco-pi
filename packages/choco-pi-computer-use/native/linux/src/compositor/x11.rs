use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::eis_input::{BTN_MIDDLE, BTN_RIGHT};
use crate::pipewire_capture::CapturedFrame;
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use serde_json::{json, Map, Value};
use std::future::Future;
use std::pin::Pin;
use x11rb::connection::Connection as X11Connection;
use x11rb::protocol::composite::ConnectionExt as CompositeExt;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as XprotoExt, EventMask,
    ImageFormat, Window,
};
use x11rb::protocol::xtest::ConnectionExt as XtestExt;
use x11rb::rust_connection::RustConnection;

pub struct X11Adapter;

impl Default for X11Adapter {
    fn default() -> Self {
        Self::new()
    }
}

impl X11Adapter {
    pub fn new() -> Self {
        Self
    }

    fn connect() -> Result<(RustConnection, usize), BridgeError> {
        RustConnection::connect(None)
            .map_err(|e| BridgeError::new("x11_unavailable", format!("X11 connect: {e}")))
    }

    fn intern(conn: &RustConnection, name: &str) -> Result<u32, BridgeError> {
        let reply = conn
            .intern_atom(false, name.as_bytes())
            .map_err(|e| BridgeError::new("x11_error", e.to_string()))?
            .reply()
            .map_err(|e| BridgeError::new("x11_error", e.to_string()))?;
        Ok(reply.atom)
    }

    fn get_u32_prop(conn: &RustConnection, win: Window, atom: u32) -> Option<u32> {
        let reply = conn
            .get_property(false, win, atom, AtomEnum::ANY, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        let val = reply.value32()?.next();
        val
    }

    fn get_u32_list(conn: &RustConnection, win: Window, atom: u32) -> Vec<u32> {
        conn.get_property(false, win, atom, AtomEnum::ANY, 0, 4096)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|it| it.collect()))
            .unwrap_or_default()
    }

    fn get_string_prop(conn: &RustConnection, win: Window, atom: u32) -> Option<String> {
        let reply = conn
            .get_property(false, win, atom, AtomEnum::ANY, 0, 2048)
            .ok()?
            .reply()
            .ok()?;
        if reply.value.is_empty() {
            return None;
        }
        String::from_utf8(reply.value).ok()
    }

    fn x11_button(evdev_btn: u32) -> u8 {
        match evdev_btn {
            BTN_RIGHT => 3,
            BTN_MIDDLE => 2,
            _ => 1,
        }
    }

    fn list_windows_sync() -> Result<Vec<WindowInfo>, BridgeError> {
        let (conn, screen_num) = Self::connect()?;
        let root = conn.setup().roots[screen_num].root;
        let a_stacking = Self::intern(&conn, "_NET_CLIENT_LIST_STACKING")?;
        let a_active = Self::intern(&conn, "_NET_ACTIVE_WINDOW")?;
        let a_pid = Self::intern(&conn, "_NET_WM_PID")?;
        let a_name = Self::intern(&conn, "_NET_WM_NAME")?;
        let a_state = Self::intern(&conn, "_NET_WM_STATE")?;
        let a_hidden = Self::intern(&conn, "_NET_WM_STATE_HIDDEN")?;
        let a_modal = Self::intern(&conn, "_NET_WM_STATE_MODAL")?;
        let a_desktop = Self::intern(&conn, "_NET_WM_DESKTOP")?;
        let a_current_desktop = Self::intern(&conn, "_NET_CURRENT_DESKTOP")?;

        let active_win = Self::get_u32_prop(&conn, root, a_active).unwrap_or(0);
        let cur_desktop = Self::get_u32_prop(&conn, root, a_current_desktop);
        let list = Self::get_u32_list(&conn, root, a_stacking);
        let mut windows = Vec::new();
        for (idx, win) in list.into_iter().rev().enumerate() {
            let pid = Self::get_u32_prop(&conn, win, a_pid).unwrap_or(0) as i32;
            let title = Self::get_string_prop(&conn, win, a_name)
                .or_else(|| Self::get_string_prop(&conn, win, AtomEnum::WM_NAME.into()))
                .unwrap_or_default();
            let wm_class_raw =
                Self::get_string_prop(&conn, win, AtomEnum::WM_CLASS.into()).unwrap_or_default();
            let class_parts: Vec<&str> =
                wm_class_raw.split('\0').filter(|s| !s.is_empty()).collect();
            let bundle_id = class_parts
                .last()
                .map(|s| (*s).to_string())
                .or_else(|| crate::app_policy::read_process_identity(pid).and_then(|id| id.app_id));
            let app_name = bundle_id.clone().unwrap_or_else(|| format!("pid {pid}"));

            let geom = conn.get_geometry(win).ok().and_then(|c| c.reply().ok());
            let translated = conn
                .translate_coordinates(win, root, 0, 0)
                .ok()
                .and_then(|c| c.reply().ok());
            let frame = FramePoints {
                x: f64::from(translated.as_ref().map_or(0, |t| t.dst_x)),
                y: f64::from(translated.as_ref().map_or(0, |t| t.dst_y)),
                w: f64::from(geom.as_ref().map_or(1, |g| g.width).max(1)),
                h: f64::from(geom.as_ref().map_or(1, |g| g.height).max(1)),
            };
            let states = Self::get_u32_list(&conn, win, a_state);
            let is_minimized = states.contains(&a_hidden);
            let is_modal = states.contains(&a_modal);
            let win_desktop = Self::get_u32_prop(&conn, win, a_desktop);
            let on_active = match (cur_desktop, win_desktop) {
                (Some(cur), Some(wd)) => wd == 0xFFFF_FFFF || wd == cur,
                _ => true,
            };
            let wire_ref = format!("x11:{win}");
            windows.push(WindowInfo {
                kind: if is_modal {
                    "dialog".to_string()
                } else {
                    "window".to_string()
                },
                root_ref: wire_ref.clone(),
                window_ref: wire_ref,
                window_id: i64::from(win),
                pid,
                app_name,
                bundle_id,
                title,
                role: Some("Window".to_string()),
                subrole: None,
                z_order: idx as i64,
                frame_points: frame,
                scale_factor: 1.0,
                is_onscreen: !is_minimized && on_active,
                is_focused: win == active_win,
                is_minimized,
                is_main: win == active_win,
                is_modal,
                off_space: !is_minimized && !on_active,
                off_space_access: if !is_minimized && !on_active {
                    Some("resolved".to_string())
                } else {
                    None
                },
                metadata: Map::new(),
            });
        }
        Ok(windows)
    }

    fn activate_window_sync(win: Window) -> Result<bool, BridgeError> {
        let (conn, screen_num) = Self::connect()?;
        let root = conn.setup().roots[screen_num].root;
        let a_active = Self::intern(&conn, "_NET_ACTIVE_WINDOW")?;
        let event = ClientMessageEvent::new(32, win, a_active, [1u32, 0, 0, 0, 0]);
        conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(|e| BridgeError::new("x11_error", e.to_string()))?;
        conn.flush()
            .map_err(|e| BridgeError::new("x11_error", e.to_string()))?;
        Ok(true)
    }

    fn capture_window_sync(win: Window) -> Option<CapturedFrame> {
        let (conn, _) = Self::connect().ok()?;
        let _ =
            conn.composite_redirect_window(win, x11rb::protocol::composite::Redirect::AUTOMATIC);
        let geom = conn.get_geometry(win).ok()?.reply().ok()?;
        if geom.width == 0 || geom.height == 0 {
            return None;
        }
        let img = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                win,
                0,
                0,
                geom.width,
                geom.height,
                u32::MAX,
            )
            .ok()?
            .reply()
            .ok()?;
        let w = usize::from(geom.width);
        let h = usize::from(geom.height);
        if img.data.len() < w * h * 4 {
            return None;
        }
        let mut rgba = vec![0u8; w * h * 4];
        for i in 0..(w * h) {
            let o = i * 4;
            rgba[o] = img.data[o + 2];
            rgba[o + 1] = img.data[o + 1];
            rgba[o + 2] = img.data[o];
            rgba[o + 3] = 255;
        }
        Some(CapturedFrame {
            width: u32::from(geom.width),
            height: u32::from(geom.height),
            rgba,
        })
    }
}

impl CompositorAdapter for X11Adapter {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn display_server(&self) -> DisplayServerKind {
        DisplayServerKind::X11
    }

    fn capabilities(&self) -> CompositorCapabilities {
        CompositorCapabilities {
            window_list: true,
            window_geometry: true,
            focus_window: true,
            restore_focus: true,
            off_space_detection: true,
            direct_capture: true,
            direct_input: true,
            virtual_input_protocols: false,
        }
    }

    fn list_windows<'a>(
        &'a self,
        _atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(Self::list_windows_sync)
                .await
                .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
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
                .ok_or_else(|| BridgeError::new("no_frontmost", "No active X11 window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        _window_ref: Option<&'a str>,
        pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let windows = self.list_windows(None).await?;
            let found = windows.into_iter().find(|w| {
                window_id.is_some_and(|id| w.window_id == id) || pid.is_some_and(|p| w.pid == p)
            });
            let Some(win) = found else {
                return Ok(json!({ "focused": false, "reason": "window_not_found" }));
            };
            if win.off_space {
                return Err(BridgeError::new(
                    "off_space_foreground",
                    "Target X11 window is on another desktop.",
                )
                .with_detail("inputSent", Value::Bool(false))
                .with_detail("activationAttempted", Value::Bool(false)));
            }
            let xwin = win.window_id as Window;
            let ok = tokio::task::spawn_blocking(move || Self::activate_window_sync(xwin))
                .await
                .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))??;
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
                    if cur.pid != expected {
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
            let windows = self.list_windows(None).await?;
            let target = windows
                .iter()
                .find(|w| {
                    window_id.is_some_and(|id| w.window_id == id)
                        || window_ref.is_some_and(|r| w.window_ref == r)
                })
                .or_else(|| {
                    window_title.and_then(|t| windows.iter().find(|w| w.pid == pid && w.title == t))
                })
                .or_else(|| windows.iter().find(|w| w.pid == pid));
            let Some(win) = target else {
                return Ok(json!({
                    "restored": false,
                    "appRestored": false,
                    "windowRestored": false,
                    "reason": "window_not_found"
                }));
            };
            let xwin = win.window_id as Window;
            let _ = tokio::task::spawn_blocking(move || Self::activate_window_sync(xwin)).await;
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            let after = self.get_frontmost(None).await.ok();
            let win_ok = after.as_ref().is_some_and(|a| a.window_id == win.window_id);
            let app_ok = after.as_ref().is_some_and(|a| a.pid == win.pid);
            Ok(json!({
                "restored": app_ok && win_ok,
                "appRestored": app_ok,
                "windowRestored": win_ok,
                "reason": if win_ok { "restored" } else { "app_restored" }
            }))
        })
    }

    fn set_window_frame<'a>(
        &'a self,
        window_id: i64,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let xwin = window_id as Window;
            let ok = tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                let (conn, _) = Self::connect()?;
                let aux = ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(w.max(1) as u32)
                    .height(h.max(1) as u32);
                conn.configure_window(xwin, &aux)
                    .map_err(|e| BridgeError::new("x11_error", e.to_string()))?;
                conn.flush()
                    .map_err(|e| BridgeError::new("x11_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))??;
            Ok(json!({ "ok": ok }))
        })
    }

    fn capture_window_rgba<'a>(
        &'a self,
        window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>> {
        Box::pin(async move {
            let xwin = window.window_id as Window;
            tokio::task::spawn_blocking(move || Self::capture_window_sync(xwin))
                .await
                .ok()?
        })
    }

    fn send_direct_click<'a>(
        &'a self,
        x: f64,
        y: f64,
        button: u32,
        click_count: u32,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let btn = Self::x11_button(button);
            let rx = x.round() as i16;
            let ry = y.round() as i16;
            tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                let (conn, screen_num) = Self::connect()?;
                let root = conn.setup().roots[screen_num].root;
                conn.xtest_fake_input(6, 0, 0, root, rx, ry, 0)
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                for _ in 0..click_count.max(1) {
                    conn.xtest_fake_input(4, btn, 0, root, 0, 0, 0)
                        .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                    conn.xtest_fake_input(5, btn, 0, root, 0, 0, 0)
                        .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                }
                conn.flush()
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
        })
    }

    fn send_direct_move<'a>(
        &'a self,
        x: f64,
        y: f64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let rx = x.round() as i16;
            let ry = y.round() as i16;
            tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                let (conn, screen_num) = Self::connect()?;
                let root = conn.setup().roots[screen_num].root;
                conn.xtest_fake_input(6, 0, 0, root, rx, ry, 0)
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                conn.flush()
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
        })
    }

    fn send_direct_scroll<'a>(
        &'a self,
        x: f64,
        y: f64,
        scroll_x: f64,
        scroll_y: f64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let rx = x.round() as i16;
            let ry = y.round() as i16;
            tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                let (conn, screen_num) = Self::connect()?;
                let root = conn.setup().roots[screen_num].root;
                conn.xtest_fake_input(6, 0, 0, root, rx, ry, 0)
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                let v_steps = (scroll_y.abs().round() as usize).clamp(0, 20);
                let v_btn: u8 = if scroll_y < 0.0 { 4 } else { 5 };
                for _ in 0..v_steps {
                    let _ = conn.xtest_fake_input(4, v_btn, 0, root, 0, 0, 0);
                    let _ = conn.xtest_fake_input(5, v_btn, 0, root, 0, 0, 0);
                }
                let h_steps = (scroll_x.abs().round() as usize).clamp(0, 20);
                let h_btn: u8 = if scroll_x < 0.0 { 6 } else { 7 };
                for _ in 0..h_steps {
                    let _ = conn.xtest_fake_input(4, h_btn, 0, root, 0, 0, 0);
                    let _ = conn.xtest_fake_input(5, h_btn, 0, root, 0, 0, 0);
                }
                conn.flush()
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
        })
    }

    fn send_direct_drag<'a>(
        &'a self,
        path: &'a [(f64, f64)],
        button: u32,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let pts: Vec<(i16, i16)> = path
                .iter()
                .map(|&(x, y)| (x.round() as i16, y.round() as i16))
                .collect();
            let btn = Self::x11_button(button);
            tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                if pts.len() < 2 {
                    return Ok(false);
                }
                let (conn, screen_num) = Self::connect()?;
                let root = conn.setup().roots[screen_num].root;
                let _ = conn.xtest_fake_input(6, 0, 0, root, pts[0].0, pts[0].1, 0);
                let _ = conn.xtest_fake_input(4, btn, 0, root, 0, 0, 0);
                for &(px, py) in &pts[1..] {
                    let _ = conn.xtest_fake_input(6, 0, 0, root, px, py, 0);
                }
                let _ = conn.xtest_fake_input(5, btn, 0, root, 0, 0, 0);
                conn.flush()
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
        })
    }

    fn send_direct_keys<'a>(
        &'a self,
        modifiers: &'a [u32],
        keys: &'a [u32],
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let mods: Vec<u8> = modifiers.iter().map(|&k| (k + 8) as u8).collect();
            let ks: Vec<u8> = keys.iter().map(|&k| (k + 8) as u8).collect();
            tokio::task::spawn_blocking(move || -> Result<bool, BridgeError> {
                let (conn, screen_num) = Self::connect()?;
                let root = conn.setup().roots[screen_num].root;
                for &m in &mods {
                    let _ = conn.xtest_fake_input(2, m, 0, root, 0, 0, 0);
                }
                for &k in &ks {
                    let _ = conn.xtest_fake_input(2, k, 0, root, 0, 0, 0);
                    let _ = conn.xtest_fake_input(3, k, 0, root, 0, 0, 0);
                }
                for &m in mods.iter().rev() {
                    let _ = conn.xtest_fake_input(3, m, 0, root, 0, 0, 0);
                }
                conn.flush()
                    .map_err(|e| BridgeError::new("xtest_error", e.to_string()))?;
                Ok(true)
            })
            .await
            .map_err(|e| BridgeError::new("x11_task_failed", e.to_string()))?
        })
    }
}
