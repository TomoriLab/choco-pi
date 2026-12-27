use crate::compositor::wlroots::capture_output_screencopy;
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::{crop_frame, CapturedFrame};
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use crate::virtual_input::probe_wlr_virtual_input;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[derive(Debug, Deserialize)]
struct HyprWorkspaceRef {
    id: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HyprClient {
    address: String,
    mapped: bool,
    hidden: bool,
    at: [i32; 2],
    size: [i32; 2],
    workspace: HyprWorkspaceRef,
    class: String,
    title: String,
    pid: i32,
    #[serde(default, rename = "focusHistoryID")]
    focus_history_id: i64,
}

#[derive(Debug, Deserialize)]
struct HyprActiveWorkspace {
    id: i64,
}

pub struct HyprlandAdapter {
    wayland_display: Option<String>,
}

impl HyprlandAdapter {
    pub fn new(wayland_display: Option<String>) -> Self {
        Self { wayland_display }
    }

    fn socket_path() -> Result<PathBuf, BridgeError> {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").map_err(|_| {
            BridgeError::new(
                "hyprland_unavailable",
                "Missing HYPRLAND_INSTANCE_SIGNATURE",
            )
        })?;
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        Ok(PathBuf::from(runtime)
            .join("hypr")
            .join(sig)
            .join(".socket.sock"))
    }

    async fn ipc_command(command: &str) -> Result<String, BridgeError> {
        let path = Self::socket_path()?;
        let mut stream = UnixStream::connect(&path).await.map_err(|e| {
            BridgeError::new(
                "hyprland_ipc_failed",
                format!("connect {}: {e}", path.display()),
            )
        })?;
        stream
            .write_all(command.as_bytes())
            .await
            .map_err(|e| BridgeError::new("hyprland_ipc_failed", e.to_string()))?;
        let mut out = String::new();
        stream
            .read_to_string(&mut out)
            .await
            .map_err(|e| BridgeError::new("hyprland_ipc_failed", e.to_string()))?;
        Ok(out)
    }

    pub fn parse_clients_json(
        clients_json: &str,
        active_ws_id: i64,
    ) -> Result<Vec<WindowInfo>, String> {
        let clients: Vec<HyprClient> = serde_json::from_str(clients_json)
            .map_err(|e| format!("parse hyprland clients: {e}"))?;
        let mut windows = Vec::new();
        for client in clients {
            if !client.mapped {
                continue;
            }
            let addr_hex = client.address.trim_start_matches("0x");
            let window_id = i64::from_str_radix(addr_hex, 16).unwrap_or((windows.len() + 1) as i64);
            let on_active = client.workspace.id == active_ws_id && !client.hidden;
            let mut metadata = Map::new();
            metadata.insert(
                "hyprAddress".to_string(),
                Value::String(client.address.clone()),
            );
            metadata.insert("workspaceId".to_string(), Value::from(client.workspace.id));
            let wire_ref = format!("hypr:{}", client.address);
            windows.push(WindowInfo {
                kind: "window".to_string(),
                root_ref: wire_ref.clone(),
                window_ref: wire_ref,
                window_id,
                pid: client.pid,
                app_name: if client.class.is_empty() {
                    format!("pid {}", client.pid)
                } else {
                    client.class.clone()
                },
                bundle_id: if client.class.is_empty() {
                    None
                } else {
                    Some(client.class)
                },
                title: client.title,
                role: Some("Window".to_string()),
                subrole: None,
                z_order: client.focus_history_id.max(0),
                frame_points: FramePoints {
                    x: f64::from(client.at[0]),
                    y: f64::from(client.at[1]),
                    w: f64::from(client.size[0].max(1)),
                    h: f64::from(client.size[1].max(1)),
                },
                scale_factor: 1.0,
                is_onscreen: on_active,
                is_focused: client.focus_history_id == 0 && on_active,
                is_minimized: client.hidden,
                is_main: client.focus_history_id == 0,
                is_modal: false,
                off_space: !client.hidden && !on_active,
                off_space_access: if !client.hidden && !on_active {
                    Some("resolved".to_string())
                } else {
                    None
                },
                metadata,
            });
        }
        windows.sort_by_key(|w| w.z_order);
        Ok(windows)
    }
}

impl CompositorAdapter for HyprlandAdapter {
    fn name(&self) -> &'static str {
        "hyprland"
    }

    fn display_server(&self) -> DisplayServerKind {
        DisplayServerKind::Wayland
    }

    fn capabilities(&self) -> CompositorCapabilities {
        let (vp, vk) = probe_wlr_virtual_input(self.wayland_display.as_deref());
        CompositorCapabilities {
            window_list: true,
            window_geometry: true,
            focus_window: true,
            restore_focus: true,
            off_space_detection: true,
            direct_capture: true,
            direct_input: false,
            virtual_input_protocols: vp && vk,
        }
    }

    fn list_windows<'a>(
        &'a self,
        _atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let active_raw = Self::ipc_command("j/activeworkspace").await?;
            let active_ws: HyprActiveWorkspace =
                serde_json::from_str(&active_raw).unwrap_or(HyprActiveWorkspace { id: 1 });
            let clients_raw = Self::ipc_command("j/clients").await?;
            Self::parse_clients_json(&clients_raw, active_ws.id)
                .map_err(|e| BridgeError::new("hyprland_parse_failed", e))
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
                .ok_or_else(|| BridgeError::new("no_frontmost", "No active Hyprland window found."))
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
                    "Target window is on another Hyprland workspace.",
                )
                .with_detail("inputSent", Value::Bool(false))
                .with_detail("activationAttempted", Value::Bool(false)));
            }
            let addr = win
                .metadata
                .get("hyprAddress")
                .and_then(Value::as_str)
                .unwrap_or("");
            let cmd = format!("dispatch focuswindow address:{addr}");
            let reply = Self::ipc_command(&cmd).await?;
            let ok = reply.trim() == "ok";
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
            let current = self.get_frontmost(None).await.ok();
            if let (Some(expected), Some(ref cur)) = (expected_frontmost_pid, &current) {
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
            let windows = self.list_windows(None).await?;
            let target = windows
                .iter()
                .find(|w| {
                    window_ref.is_some_and(|r| w.window_ref == r)
                        || window_id.is_some_and(|id| w.window_id == id)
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
            let addr = win
                .metadata
                .get("hyprAddress")
                .and_then(Value::as_str)
                .unwrap_or("");
            let _ = Self::ipc_command(&format!("dispatch focuswindow address:{addr}")).await;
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
            let windows = self.list_windows(None).await?;
            let Some(win) = windows.into_iter().find(|cand| cand.window_id == window_id) else {
                return Ok(json!({ "ok": false }));
            };
            let addr = win
                .metadata
                .get("hyprAddress")
                .and_then(Value::as_str)
                .unwrap_or("");
            let _ = Self::ipc_command(&format!(
                "dispatch movewindowpixel exact {x} {y},address:{addr}"
            ))
            .await;
            let _ = Self::ipc_command(&format!(
                "dispatch resizewindowpixel exact {} {},address:{addr}",
                w.max(1),
                h.max(1)
            ))
            .await;
            Ok(json!({ "ok": true }))
        })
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
            Some(crop_frame(
                &frame,
                Some(&window.frame_points),
                window.scale_factor,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprland_clients_and_off_space_flag() {
        let sample = r#"[
          {"address":"0x12ab","mapped":true,"hidden":false,"at":[10,20],"size":[800,600],"workspace":{"id":1},"class":"org.example.App","title":"Active","pid":123,"focusHistoryID":0},
          {"address":"0x34cd","mapped":true,"hidden":false,"at":[0,0],"size":[500,400],"workspace":{"id":2},"class":"org.example.Other","title":"OffSpace","pid":456,"focusHistoryID":1}
        ]"#;
        let wins = HyprlandAdapter::parse_clients_json(sample, 1).unwrap();
        assert_eq!(wins.len(), 2);
        assert!(wins[0].is_focused);
        assert!(!wins[0].off_space);
        assert!(wins[1].off_space);
        assert!(!wins[1].is_onscreen);
    }
}
