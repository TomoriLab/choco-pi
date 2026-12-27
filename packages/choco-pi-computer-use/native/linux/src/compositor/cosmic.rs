use crate::atspi_engine::list_atspi_windows;
use crate::compositor::wlroots::{capture_output_screencopy, list_wayland_foreign_toplevels};
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::CapturedFrame;
use crate::protocol::{BridgeError, WindowInfo};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;

pub struct CosmicAdapter {
    wayland_display: Option<String>,
}

impl CosmicAdapter {
    pub fn new(wayland_display: Option<String>) -> Self {
        Self { wayland_display }
    }
}

impl CompositorAdapter for CosmicAdapter {
    fn name(&self) -> &'static str {
        "cosmic-comp"
    }

    fn display_server(&self) -> DisplayServerKind {
        DisplayServerKind::Wayland
    }

    fn capabilities(&self) -> CompositorCapabilities {
        CompositorCapabilities {
            window_list: true,
            window_geometry: false,
            focus_window: false,
            restore_focus: false,
            off_space_detection: false,
            direct_capture: true,
            direct_input: false,
            virtual_input_protocols: false,
        }
    }

    fn list_windows<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let display = self.wayland_display.clone();
            let toplevels = tokio::task::spawn_blocking(move || {
                list_wayland_foreign_toplevels(display.as_deref())
            })
            .await
            .unwrap_or_default();
            if !toplevels.is_empty() {
                if let Ok(atspi_wins) = list_atspi_windows(atspi_bus).await {
                    let merged = toplevels
                        .into_iter()
                        .map(|mut w| {
                            if let Some(a) = atspi_wins
                                .iter()
                                .find(|cand| !w.title.is_empty() && cand.title == w.title)
                            {
                                w.pid = a.pid;
                                if w.bundle_id.is_none() {
                                    w.bundle_id = a.bundle_id.clone();
                                }
                            }
                            w
                        })
                        .collect();
                    return Ok(merged);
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
                .ok_or_else(|| BridgeError::new("no_frontmost", "No active COSMIC window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        _window_id: Option<i64>,
        _window_ref: Option<&'a str>,
        _pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async { Ok(json!({ "focused": false, "reason": "focus_failed" })) })
    }

    fn restore_user_focus<'a>(
        &'a self,
        _pid: i32,
        _window_id: Option<i64>,
        _window_ref: Option<&'a str>,
        _window_title: Option<&'a str>,
        _expected_frontmost_pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async {
            Ok(json!({
                "restored": false,
                "appRestored": false,
                "windowRestored": false,
                "reason": "unsupported_on_cosmic"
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
        _window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>> {
        Box::pin(async move {
            let display = self.wayland_display.clone();
            tokio::task::spawn_blocking(move || capture_output_screencopy(display.as_deref()))
                .await
                .ok()?
        })
    }
}
