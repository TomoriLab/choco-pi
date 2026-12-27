use crate::compositor::wlroots::capture_output_screencopy;
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::CapturedFrame;
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::pin::Pin;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[derive(Debug, Deserialize)]
struct NiriWindow {
    id: u64,
    title: Option<String>,
    app_id: Option<String>,
    pid: Option<i32>,
    workspace_id: Option<u64>,
    is_focused: bool,
}

#[derive(Debug, Deserialize)]
struct NiriResponse {
    #[serde(rename = "Ok")]
    ok: Option<Value>,
}

pub struct NiriAdapter {
    wayland_display: Option<String>,
}

impl NiriAdapter {
    pub fn new(wayland_display: Option<String>) -> Self {
        Self { wayland_display }
    }

    async fn ipc_request(req: Value) -> Result<Value, BridgeError> {
        let sock = std::env::var("NIRI_SOCKET")
            .map_err(|_| BridgeError::new("niri_unavailable", "Missing NIRI_SOCKET"))?;
        let stream = UnixStream::connect(&sock)
            .await
            .map_err(|e| BridgeError::new("niri_ipc_failed", e.to_string()))?;
        let (read_half, mut write_half) = stream.into_split();
        let mut line = serde_json::to_string(&req)
            .map_err(|e| BridgeError::new("niri_ipc_failed", e.to_string()))?;
        line.push('\n');
        write_half
            .write_all(line.as_bytes())
            .await
            .map_err(|e| BridgeError::new("niri_ipc_failed", e.to_string()))?;
        let mut reader = BufReader::new(read_half);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .await
            .map_err(|e| BridgeError::new("niri_ipc_failed", e.to_string()))?;
        let parsed: NiriResponse = serde_json::from_str(&resp_line)
            .map_err(|e| BridgeError::new("niri_parse_failed", e.to_string()))?;
        parsed
            .ok
            .ok_or_else(|| BridgeError::new("niri_ipc_error", resp_line))
    }

    pub fn parse_windows_response(raw: &Value) -> Result<Vec<WindowInfo>, String> {
        let list_val = raw
            .get("Windows")
            .ok_or_else(|| "missing Windows payload".to_string())?;
        let items: Vec<NiriWindow> =
            serde_json::from_value(list_val.clone()).map_err(|e| e.to_string())?;
        let focused_ws = items
            .iter()
            .find(|w| w.is_focused)
            .and_then(|w| w.workspace_id);
        Ok(items
            .into_iter()
            .enumerate()
            .map(|(idx, w)| {
                let on_active = focused_ws.is_none() || w.workspace_id == focused_ws;
                let wire_ref = format!("niri:{}", w.id);
                let mut metadata = Map::new();
                if let Some(ws) = w.workspace_id {
                    metadata.insert("workspaceId".to_string(), Value::from(ws));
                }
                WindowInfo {
                    kind: "window".to_string(),
                    root_ref: wire_ref.clone(),
                    window_ref: wire_ref,
                    window_id: w.id as i64,
                    pid: w.pid.unwrap_or(0),
                    app_name: w
                        .app_id
                        .clone()
                        .unwrap_or_else(|| format!("pid {}", w.pid.unwrap_or(0))),
                    bundle_id: w.app_id,
                    title: w.title.unwrap_or_default(),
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
                    is_onscreen: on_active,
                    is_focused: w.is_focused,
                    is_minimized: false,
                    is_main: w.is_focused,
                    is_modal: false,
                    off_space: !on_active,
                    off_space_access: if !on_active {
                        Some("resolved".to_string())
                    } else {
                        None
                    },
                    metadata,
                }
            })
            .collect())
    }
}

impl CompositorAdapter for NiriAdapter {
    fn name(&self) -> &'static str {
        "niri"
    }

    fn display_server(&self) -> DisplayServerKind {
        DisplayServerKind::Wayland
    }

    fn capabilities(&self) -> CompositorCapabilities {
        CompositorCapabilities {
            window_list: true,
            window_geometry: false,
            focus_window: true,
            restore_focus: true,
            off_space_detection: true,
            direct_capture: true,
            direct_input: false,
            virtual_input_protocols: false,
        }
    }

    fn list_windows<'a>(
        &'a self,
        _atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let resp = Self::ipc_request(Value::String("Windows".to_string())).await?;
            Self::parse_windows_response(&resp)
                .map_err(|e| BridgeError::new("niri_parse_failed", e))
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
                .ok_or_else(|| BridgeError::new("no_frontmost", "No active niri window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let windows = self.list_windows(None).await?;
            let found = windows.into_iter().find(|w| {
                window_ref.is_some_and(|r| w.window_ref == r)
                    || window_id.is_some_and(|id| w.window_id == id)
                    || pid.is_some_and(|p| w.pid == p)
            });
            let Some(win) = found else {
                return Ok(json!({ "focused": false, "reason": "window_not_found" }));
            };
            if win.off_space {
                return Err(BridgeError::new(
                    "off_space_foreground",
                    "Target window is on another niri workspace.",
                )
                .with_detail("inputSent", Value::Bool(false))
                .with_detail("activationAttempted", Value::Bool(false)));
            }
            let _ = Self::ipc_request(
                json!({ "Action": { "FocusWindow": { "id": win.window_id as u64 } } }),
            )
            .await?;
            Ok(json!({ "focused": true, "raised": true }))
        })
    }

    fn restore_user_focus<'a>(
        &'a self,
        pid: i32,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        _window_title: Option<&'a str>,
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
            let res = self.focus_window(window_id, window_ref, Some(pid)).await?;
            let ok = res.get("focused").and_then(Value::as_bool).unwrap_or(false);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_niri_windows_and_workspace_off_space() {
        let raw = json!({
            "Windows": [
                { "id": 10, "title": "Editor", "app_id": "code", "pid": 111, "workspace_id": 1, "is_focused": true },
                { "id": 20, "title": "Docs", "app_id": "firefox", "pid": 222, "workspace_id": 2, "is_focused": false }
            ]
        });
        let wins = NiriAdapter::parse_windows_response(&raw).unwrap();
        assert_eq!(wins.len(), 2);
        assert!(wins[0].is_focused);
        assert!(!wins[0].off_space);
        assert!(wins[1].off_space);
    }
}
