pub mod cosmic;
pub mod gnome;
pub mod hyprland;
pub mod kde;
pub mod niri;
pub mod wlroots;
pub mod x11;

use crate::pipewire_capture::CapturedFrame;
use crate::protocol::{BridgeError, WindowInfo};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServerKind {
    Wayland,
    X11,
    Virtual,
}

impl DisplayServerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Wayland => "wayland",
            Self::X11 => "x11",
            Self::Virtual => "virtual",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CompositorCapabilities {
    pub window_list: bool,
    pub window_geometry: bool,
    pub focus_window: bool,
    pub restore_focus: bool,
    pub off_space_detection: bool,
    pub direct_capture: bool,
    pub direct_input: bool,
    pub virtual_input_protocols: bool,
}

pub trait CompositorAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn display_server(&self) -> DisplayServerKind;
    fn capabilities(&self) -> CompositorCapabilities;

    fn list_windows<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>>;

    fn get_frontmost<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<WindowInfo, BridgeError>> + Send + 'a>>;

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>>;

    fn restore_user_focus<'a>(
        &'a self,
        pid: i32,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        window_title: Option<&'a str>,
        expected_frontmost_pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>>;

    fn set_window_frame<'a>(
        &'a self,
        window_id: i64,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>>;

    fn capture_window_rgba<'a>(
        &'a self,
        window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>>;

    fn send_direct_click<'a>(
        &'a self,
        _x: f64,
        _y: f64,
        _button: u32,
        _click_count: u32,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    fn send_direct_move<'a>(
        &'a self,
        _x: f64,
        _y: f64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    fn send_direct_scroll<'a>(
        &'a self,
        _x: f64,
        _y: f64,
        _scroll_x: f64,
        _scroll_y: f64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    fn send_direct_drag<'a>(
        &'a self,
        _path: &'a [(f64, f64)],
        _button: u32,
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    fn send_direct_keys<'a>(
        &'a self,
        _modifiers: &'a [u32],
        _keys: &'a [u32],
    ) -> Pin<Box<dyn Future<Output = Result<bool, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }
}

pub async fn detect_live_compositor() -> Arc<dyn CompositorAdapter> {
    let wayland = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let x11_display = std::env::var("DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();

    if wayland.is_some() {
        if std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Arc::new(hyprland::HyprlandAdapter::new(wayland.clone()));
        }
        if std::env::var("NIRI_SOCKET")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Arc::new(niri::NiriAdapter::new(wayland.clone()));
        }
        if desktop.contains("kde") || desktop.contains("plasma") {
            return Arc::new(kde::KdeAdapter::live());
        }
        if desktop.contains("gnome") || gnome::ping_gnome_extension().await.is_ok() {
            return Arc::new(gnome::GnomeAdapter::new());
        }
        if desktop.contains("cosmic") {
            return Arc::new(cosmic::CosmicAdapter::new(wayland.clone()));
        }
        return Arc::new(wlroots::WlrootsAdapter::new(wayland));
    }

    if x11_display.is_some() {
        return Arc::new(x11::X11Adapter::new());
    }

    Arc::new(wlroots::WlrootsAdapter::new(None))
}
