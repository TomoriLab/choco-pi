use crate::atspi_engine::list_atspi_windows;
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::CapturedFrame;
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Command;

pub const GNOME_EXTENSION_UUID: &str = "computer-use@choco-pi.dev";
const GNOME_DBUS_DEST: &str = "org.gnome.Shell";
const GNOME_DBUS_PATH: &str = "/dev/choco_pi/ComputerUse";
const GNOME_DBUS_IFACE: &str = "dev.choco_pi.ComputerUse1";

pub const GNOME_EXTENSION_SOURCE: &str = include_str!("../../assets/gnome-extension/extension.gjs");
pub const GNOME_EXTENSION_METADATA: &str =
    include_str!("../../assets/gnome-extension/metadata.json");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GnomeWindowPayload {
    window_id: i64,
    pid: i32,
    title: String,
    wm_class: String,
    gtk_application_id: String,
    frame_points: FramePoints,
    scale_factor: f64,
    z_order: i64,
    is_focused: bool,
    is_minimized: bool,
    is_modal: bool,
    is_onscreen: bool,
    off_space: bool,
    workspace_index: i64,
    monitor: i64,
}

impl GnomeWindowPayload {
    fn into_window_info(self) -> WindowInfo {
        let bundle_id = if !self.gtk_application_id.trim().is_empty() {
            Some(self.gtk_application_id)
        } else if !self.wm_class.trim().is_empty() {
            Some(self.wm_class.clone())
        } else {
            crate::app_policy::read_process_identity(self.pid).and_then(|id| id.app_id)
        };
        let app_name = if !self.wm_class.trim().is_empty() {
            self.wm_class
        } else {
            bundle_id
                .clone()
                .unwrap_or_else(|| format!("pid {}", self.pid))
        };
        let mut metadata = Map::new();
        metadata.insert(
            "workspaceIndex".to_string(),
            Value::from(self.workspace_index),
        );
        metadata.insert("monitor".to_string(), Value::from(self.monitor));
        let wire_ref = format!("gnome-win:{}", self.window_id);
        WindowInfo {
            kind: if self.is_modal {
                "dialog".to_string()
            } else {
                "window".to_string()
            },
            root_ref: wire_ref.clone(),
            window_ref: wire_ref,
            window_id: self.window_id,
            pid: self.pid,
            app_name,
            bundle_id,
            title: self.title,
            role: Some("Window".to_string()),
            subrole: None,
            z_order: self.z_order,
            frame_points: self.frame_points,
            scale_factor: if self.scale_factor > 0.0 {
                self.scale_factor
            } else {
                1.0
            },
            is_onscreen: self.is_onscreen,
            is_focused: self.is_focused,
            is_minimized: self.is_minimized,
            is_main: self.is_focused,
            is_modal: self.is_modal,
            off_space: self.off_space,
            off_space_access: if self.off_space {
                Some("resolved".to_string())
            } else {
                None
            },
            metadata,
        }
    }
}

pub fn gnome_extension_dir() -> PathBuf {
    let data_home = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(home).join(".local").join("share")
        });
    data_home
        .join("gnome-shell")
        .join("extensions")
        .join(GNOME_EXTENSION_UUID)
}

pub async fn ping_gnome_extension() -> Result<(u32, String), String> {
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("session dbus: {e}"))?;
    let proxy = zbus::Proxy::new(&conn, GNOME_DBUS_DEST, GNOME_DBUS_PATH, GNOME_DBUS_IFACE)
        .await
        .map_err(|e| format!("gnome proxy: {e}"))?;
    let reply: (u32, String) = proxy
        .call("Ping", &())
        .await
        .map_err(|e| format!("gnome ping: {e}"))?;
    Ok(reply)
}

pub async fn gnome_extension_status_label() -> &'static str {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !desktop.contains("gnome") && ping_gnome_extension().await.is_err() {
        return "not_applicable";
    }
    if ping_gnome_extension().await.is_ok() {
        return "enabled";
    }
    let dir = gnome_extension_dir();
    if dir.join("extension.js").is_file() && dir.join("metadata.json").is_file() {
        "disabled"
    } else {
        "not_installed"
    }
}

pub async fn manage_gnome_extension(op: &str) -> Result<Value, BridgeError> {
    let dir = gnome_extension_dir();
    match op {
        "status" => {
            let status = gnome_extension_status_label().await;
            let ping = ping_gnome_extension().await.ok();
            Ok(json!({
                "uuid": GNOME_EXTENSION_UUID,
                "path": dir.to_string_lossy(),
                "status": status,
                "shellVersion": ping.as_ref().map(|(_, v)| v.clone()),
                "protocolVersion": ping.map(|(p, _)| p),
            }))
        }
        "install" => {
            fs::create_dir_all(&dir).map_err(|e| {
                BridgeError::new("gnome_extension_install_failed", format!("mkdir: {e}"))
            })?;
            fs::write(dir.join("extension.js"), GNOME_EXTENSION_SOURCE).map_err(|e| {
                BridgeError::new(
                    "gnome_extension_install_failed",
                    format!("write extension.js: {e}"),
                )
            })?;
            fs::write(dir.join("metadata.json"), GNOME_EXTENSION_METADATA).map_err(|e| {
                BridgeError::new(
                    "gnome_extension_install_failed",
                    format!("write metadata.json: {e}"),
                )
            })?;
            let enable_attempted = Command::new("gnome-extensions")
                .args(["enable", GNOME_EXTENSION_UUID])
                .status()
                .is_ok_and(|s| s.success());
            let active = ping_gnome_extension().await.is_ok();
            Ok(json!({
                "uuid": GNOME_EXTENSION_UUID,
                "path": dir.to_string_lossy(),
                "installed": true,
                "enableAttempted": enable_attempted,
                "active": active,
                "reloginMayBeRequired": !active,
            }))
        }
        "uninstall" => {
            let _ = Command::new("gnome-extensions")
                .args(["disable", GNOME_EXTENSION_UUID])
                .status();
            let removed = if dir.exists() {
                fs::remove_dir_all(&dir).is_ok()
            } else {
                false
            };
            Ok(json!({
                "uuid": GNOME_EXTENSION_UUID,
                "path": dir.to_string_lossy(),
                "removed": removed,
            }))
        }
        _ => Err(BridgeError::new(
            "invalid_args",
            format!("Unknown gnome-extension op '{op}'"),
        )),
    }
}

pub async fn set_gnome_activity_indicator(active: bool, label: &str) -> bool {
    let Ok(conn) = zbus::Connection::session().await else {
        return false;
    };
    let Ok(proxy) =
        zbus::Proxy::new(&conn, GNOME_DBUS_DEST, GNOME_DBUS_PATH, GNOME_DBUS_IFACE).await
    else {
        return false;
    };
    proxy
        .call::<_, _, bool>("SetActivityIndicator", &(active, label))
        .await
        .unwrap_or(false)
}

pub struct GnomeAdapter;

impl Default for GnomeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl GnomeAdapter {
    pub fn new() -> Self {
        Self
    }

    async fn extension_proxy() -> Result<zbus::Proxy<'static>, String> {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| format!("session dbus: {e}"))?;
        zbus::Proxy::new(&conn, GNOME_DBUS_DEST, GNOME_DBUS_PATH, GNOME_DBUS_IFACE)
            .await
            .map_err(|e| format!("gnome extension proxy: {e}"))
    }
}

impl CompositorAdapter for GnomeAdapter {
    fn name(&self) -> &'static str {
        "gnome-mutter"
    }

    fn display_server(&self) -> DisplayServerKind {
        DisplayServerKind::Wayland
    }

    fn capabilities(&self) -> CompositorCapabilities {
        CompositorCapabilities {
            window_list: true,
            window_geometry: true,
            focus_window: true,
            restore_focus: true,
            off_space_detection: true,
            direct_capture: false,
            direct_input: false,
            virtual_input_protocols: false,
        }
    }

    fn list_windows<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            if let Ok(proxy) = Self::extension_proxy().await {
                if let Ok(raw_json) = proxy.call::<_, _, String>("ListWindows", &()).await {
                    if let Ok(parsed) = serde_json::from_str::<Vec<GnomeWindowPayload>>(&raw_json) {
                        return Ok(parsed
                            .into_iter()
                            .map(GnomeWindowPayload::into_window_info)
                            .collect());
                    }
                }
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
            if let Ok(proxy) = Self::extension_proxy().await {
                if let Ok(raw_json) = proxy.call::<_, _, String>("GetFocusedWindow", &()).await {
                    if let Ok(Some(parsed)) =
                        serde_json::from_str::<Option<GnomeWindowPayload>>(&raw_json)
                    {
                        return Ok(parsed.into_window_info());
                    }
                }
            }
            let windows = list_atspi_windows(atspi_bus)
                .await
                .map_err(|e| BridgeError::new("frontmost_failed", e))?;
            windows
                .iter()
                .find(|w| w.is_focused)
                .or_else(|| windows.first())
                .cloned()
                .ok_or_else(|| BridgeError::new("no_frontmost", "No focused GNOME window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        _window_ref: Option<&'a str>,
        _pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(wid) = window_id else {
                return Ok(json!({ "focused": false, "reason": "window_not_found" }));
            };
            let proxy = Self::extension_proxy().await.map_err(|_| {
                BridgeError::new(
                    "gnome_extension_required",
                    "Focus switching on GNOME Wayland requires the optional choco-pi GNOME Shell extension (`/computer-use gnome-extension install`).",
                )
            })?;
            let (ok, reason): (bool, String) = proxy
                .call("FocusWindow", &(wid as u32, false))
                .await
                .map_err(|e| BridgeError::new("focus_failed", e.to_string()))?;
            if !ok && reason == "off_space_foreground" {
                return Err(BridgeError::new(
                    "off_space_foreground",
                    "Target window is on another workspace; refusing to switch workspaces.",
                )
                .with_detail("inputSent", Value::Bool(false))
                .with_detail("activationAttempted", Value::Bool(false)));
            }
            Ok(json!({
                "focused": ok,
                "raised": ok,
                "reason": if ok { Value::Null } else { Value::String(reason) }
            }))
        })
    }

    fn restore_user_focus<'a>(
        &'a self,
        _pid: i32,
        window_id: Option<i64>,
        _window_ref: Option<&'a str>,
        _window_title: Option<&'a str>,
        expected_frontmost_pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(wid) = window_id else {
                return Ok(json!({
                    "restored": false,
                    "appRestored": false,
                    "windowRestored": false,
                    "reason": "window_not_found"
                }));
            };
            let Ok(proxy) = Self::extension_proxy().await else {
                return Ok(json!({
                    "restored": false,
                    "appRestored": false,
                    "windowRestored": false,
                    "reason": "gnome_extension_not_active"
                }));
            };
            let expected = expected_frontmost_pid.unwrap_or(0).max(0) as u32;
            let (app_restored, window_restored, reason): (bool, bool, String) = proxy
                .call("RestoreUserFocus", &(wid as u32, expected))
                .await
                .map_err(|e| BridgeError::new("restore_focus_failed", e.to_string()))?;
            Ok(json!({
                "restored": app_restored && window_restored,
                "appRestored": app_restored,
                "windowRestored": window_restored,
                "reason": reason,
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
            let proxy = Self::extension_proxy()
                .await
                .map_err(|e| BridgeError::new("gnome_extension_required", e))?;
            let ok: bool = proxy
                .call("SetWindowFrame", &(window_id as u32, x, y, w, h))
                .await
                .map_err(|e| BridgeError::new("set_window_frame_failed", e.to_string()))?;
            Ok(json!({ "ok": ok }))
        })
    }

    fn capture_window_rgba<'a>(
        &'a self,
        _window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>> {
        Box::pin(async { None })
    }
}
