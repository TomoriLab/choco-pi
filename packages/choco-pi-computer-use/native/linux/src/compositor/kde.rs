use crate::atspi_engine::list_atspi_windows;
use crate::compositor::{CompositorAdapter, CompositorCapabilities, DisplayServerKind};
use crate::pipewire_capture::{crop_frame, CapturedFrame};
use crate::protocol::{BridgeError, FramePoints, WindowInfo};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Mutex};
use zbus::zvariant::OwnedFd as ZbusOwnedFd;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KWinWindowPayload {
    window_id: i64,
    internal_id: String,
    pid: i32,
    title: String,
    resource_class: String,
    desktop_file_name: String,
    frame_points: FramePoints,
    z_order: i64,
    is_focused: bool,
    is_minimized: bool,
    is_modal: bool,
    is_onscreen: bool,
    off_space: bool,
}

impl KWinWindowPayload {
    fn into_window_info(self) -> WindowInfo {
        let bundle_id = if !self.desktop_file_name.trim().is_empty() {
            Some(self.desktop_file_name)
        } else if !self.resource_class.trim().is_empty() {
            Some(self.resource_class.clone())
        } else {
            crate::app_policy::read_process_identity(self.pid).and_then(|id| id.app_id)
        };
        let app_name = if !self.resource_class.trim().is_empty() {
            self.resource_class
        } else {
            bundle_id
                .clone()
                .unwrap_or_else(|| format!("pid {}", self.pid))
        };
        let mut metadata = Map::new();
        metadata.insert(
            "kwinInternalId".to_string(),
            Value::String(self.internal_id.clone()),
        );
        let wire_ref = format!("kwin:{}", self.internal_id);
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
            scale_factor: 1.0,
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

struct KWinReplyReceiver {
    pending: Arc<Mutex<Option<oneshot::Sender<String>>>>,
}

#[zbus::interface(name = "dev.choco_pi.KWinReply")]
impl KWinReplyReceiver {
    async fn deliver(&self, payload: String) {
        if let Some(tx) = self.pending.lock().await.take() {
            let _ = tx.send(payload);
        }
    }
}

pub struct KdeAdapter {
    dbus_address: Option<String>,
    is_virtual: bool,
}

impl KdeAdapter {
    pub fn live() -> Self {
        Self {
            dbus_address: None,
            is_virtual: false,
        }
    }

    pub fn isolated_virtual(dbus_address: String) -> Self {
        Self {
            dbus_address: Some(dbus_address),
            is_virtual: true,
        }
    }

    async fn connect_bus(&self) -> Result<zbus::Connection, String> {
        if let Some(ref addr) = self.dbus_address {
            let parsed: zbus::Address = addr
                .parse()
                .map_err(|e| format!("parse virtual dbus address: {e}"))?;
            zbus::connection::Builder::address(parsed)
                .map_err(|e| format!("dbus builder: {e}"))?
                .build()
                .await
                .map_err(|e| format!("dbus build: {e}"))
        } else {
            zbus::Connection::session()
                .await
                .map_err(|e| format!("session dbus: {e}"))
        }
    }

    pub async fn connect_kwin_eis(&self) -> Result<(OwnedFd, zbus::Connection, i32), String> {
        let conn = self.connect_bus().await?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.kde.KWin",
            "/org/kde/KWin/EIS/RemoteDesktop",
            "org.kde.KWin.EIS.RemoteDesktop",
        )
        .await
        .map_err(|e| format!("kwin eis proxy: {e}"))?;
        let (fd, cookie): (ZbusOwnedFd, i32) = proxy
            .call("connectToEIS", &(7i32,))
            .await
            .map_err(|e| format!("kwin connectToEIS: {e}"))?;
        Ok((fd.into(), conn, cookie))
    }

    async fn run_kwin_script(&self, body_js: &str) -> Result<String, String> {
        let conn = self.connect_bus().await?;
        let (tx, rx) = oneshot::channel::<String>();
        let pending = Arc::new(Mutex::new(Some(tx)));
        let token = uuid::Uuid::new_v4().simple().to_string();
        let object_path = format!("/dev/choco_pi/KWinReply/{token}");
        conn.object_server()
            .at(object_path.as_str(), KWinReplyReceiver { pending })
            .await
            .map_err(|e| format!("register kwin reply object: {e}"))?;
        let unique_name = conn
            .unique_name()
            .map(|n| n.as_str().to_string())
            .ok_or_else(|| "missing dbus unique name".to_string())?;

        let wrapped = format!(
            "(() => {{\nconst __reply = (obj) => callDBus({:?}, {:?}, \"dev.choco_pi.KWinReply\", \"Deliver\", JSON.stringify(obj));\ntry {{\n{}\n}} catch (e) {{\n__reply({{ error: String(e) }});\n}}\n}})();\n",
            unique_name, object_path, body_js
        );
        let script_path = std::env::temp_dir().join(format!("choco-pi-kwin-{token}.js"));
        fs::write(&script_path, wrapped).map_err(|e| format!("write kwin script: {e}"))?;
        let plugin_name = format!("choco_pi_query_{token}");

        let scripting = zbus::Proxy::new(
            &conn,
            "org.kde.KWin",
            "/Scripting",
            "org.kde.kwin.Scripting",
        )
        .await
        .map_err(|e| format!("kwin scripting proxy: {e}"))?;
        let script_id: i32 = scripting
            .call(
                "loadScript",
                &(script_path.to_string_lossy().as_ref(), plugin_name.as_str()),
            )
            .await
            .map_err(|e| format!("kwin loadScript: {e}"))?;

        let run_res = async {
            if script_id < 0 {
                return Err("KWin refused to load query script".to_string());
            }
            let script_obj = format!("/Scripting/Script{script_id}");
            let script_proxy = zbus::Proxy::new(
                &conn,
                "org.kde.KWin",
                script_obj.as_str(),
                "org.kde.kwin.Script",
            )
            .await
            .map_err(|e| format!("kwin script proxy: {e}"))?;
            script_proxy
                .call::<_, _, ()>("run", &())
                .await
                .map_err(|e| format!("kwin script run: {e}"))?;
            tokio::time::timeout(Duration::from_secs(3), rx)
                .await
                .map_err(|_| "KWin script reply timed out".to_string())?
                .map_err(|_| "KWin script reply channel dropped".to_string())
        }
        .await;

        let _ = scripting
            .call::<_, _, bool>("unloadScript", &(plugin_name.as_str(),))
            .await;
        let _ = fs::remove_file(&script_path);
        let _ = conn
            .object_server()
            .remove::<KWinReplyReceiver, _>(object_path.as_str())
            .await;
        run_res
    }

    async fn call_screenshot2_method(
        proxy: &zbus::Proxy<'_>,
        kwin_internal_id: Option<&str>,
    ) -> Option<CapturedFrame> {
        let (mut reader, writer) = std::io::pipe().ok()?;
        let writer_fd: ZbusOwnedFd = OwnedFd::from(writer).into();
        let reader_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        });
        let mut options: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
        options.insert("include-decoration", zbus::zvariant::Value::Bool(true));
        options.insert("include-shadow", zbus::zvariant::Value::Bool(false));
        options.insert("include-cursor", zbus::zvariant::Value::Bool(false));
        options.insert("native-resolution", zbus::zvariant::Value::Bool(true));

        let call_result: Result<HashMap<String, zbus::zvariant::OwnedValue>, zbus::Error> =
            if let Some(wid) = kwin_internal_id {
                proxy
                    .call("CaptureWindow", &(wid, options, writer_fd))
                    .await
            } else {
                proxy.call("CaptureWorkspace", &(options, writer_fd)).await
            };
        let Ok(meta) = call_result else {
            let _ = reader_thread.join();
            return None;
        };

        let width = meta.get("width").and_then(|v| u32::try_from(v).ok())?;
        let height = meta.get("height").and_then(|v| u32::try_from(v).ok())?;
        let stride = meta
            .get("stride")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(width * 4) as usize;
        let format = meta
            .get("format")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(5);

        let raw = reader_thread.join().ok()?;
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 || raw.len() < stride * h {
            return None;
        }
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            let src = &raw[y * stride..y * stride + w * 4];
            let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
            for x in 0..w {
                let i = x * 4;
                if format == 4 || format == 5 || format == 6 {
                    dst[i] = src[i + 2];
                    dst[i + 1] = src[i + 1];
                    dst[i + 2] = src[i];
                    dst[i + 3] = if format == 4 { 255 } else { src[i + 3] };
                } else {
                    dst[i..i + 4].copy_from_slice(&src[i..i + 4]);
                }
            }
        }
        Some(CapturedFrame {
            width,
            height,
            rgba,
        })
    }

    async fn capture_via_screenshot2(
        &self,
        kwin_internal_id: Option<&str>,
        window_frame: Option<&FramePoints>,
        scale_factor: f64,
    ) -> Option<CapturedFrame> {
        let conn = self.connect_bus().await.ok()?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.kde.KWin",
            "/org/kde/KWin/ScreenShot2",
            "org.kde.KWin.ScreenShot2",
        )
        .await
        .ok()?;
        if let Some(wid) = kwin_internal_id {
            if let Some(frame) = Self::call_screenshot2_method(&proxy, Some(wid)).await {
                return Some(frame);
            }
        }
        let workspace = Self::call_screenshot2_method(&proxy, None).await?;
        Some(crop_frame(&workspace, window_frame, scale_factor))
    }
}

impl CompositorAdapter for KdeAdapter {
    fn name(&self) -> &'static str {
        if self.is_virtual {
            "kde-kwin-virtual"
        } else {
            "kde-kwin"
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
        CompositorCapabilities {
            window_list: true,
            window_geometry: true,
            focus_window: true,
            restore_focus: true,
            off_space_detection: true,
            direct_capture: self.is_virtual,
            direct_input: self.is_virtual,
            virtual_input_protocols: false,
        }
    }

    fn list_windows<'a>(
        &'a self,
        atspi_bus: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WindowInfo>, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let script = r#"
const active = workspace.activeWindow;
const curDesktop = workspace.currentDesktop;
const list = workspace.stackingOrder || workspace.windowList();
const out = [];
for (let i = list.length - 1; i >= 0; i--) {
  const w = list[i];
  if (!w || w.skipTaskbar || !w.normalWindow && !w.dialog) continue;
  const g = w.frameGeometry;
  const onDesktop = w.onAllDesktops || !w.desktops || w.desktops.indexOf(curDesktop) >= 0;
  const minimized = Boolean(w.minimized);
  const idStr = String(w.internalId);
  let hash = 0;
  for (let j = 0; j < idStr.length; j++) hash = ((hash * 31) + idStr.charCodeAt(j)) & 0x7fffffff;
  out.push({
    windowId: hash || (out.length + 1),
    internalId: idStr,
    pid: Number(w.pid) || 0,
    title: String(w.caption || ""),
    resourceClass: String(w.resourceClass || w.resourceName || ""),
    desktopFileName: String(w.desktopFileName || ""),
    framePoints: { x: Number(g.x), y: Number(g.y), w: Math.max(1, Number(g.width)), h: Math.max(1, Number(g.height)) },
    zOrder: out.length,
    isFocused: Boolean(active && w.internalId === active.internalId),
    isMinimized: minimized,
    isModal: Boolean(w.modal || w.dialog),
    isOnscreen: !minimized && onDesktop,
    offSpace: !minimized && !onDesktop
  });
}
__reply(out);
"#;
            if let Ok(raw) = self.run_kwin_script(script).await {
                if let Ok(parsed) = serde_json::from_str::<Vec<KWinWindowPayload>>(&raw) {
                    return Ok(parsed
                        .into_iter()
                        .map(KWinWindowPayload::into_window_info)
                        .collect());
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
            let windows = self.list_windows(atspi_bus).await?;
            windows
                .iter()
                .find(|w| w.is_focused)
                .or_else(|| windows.first())
                .cloned()
                .ok_or_else(|| BridgeError::new("no_frontmost", "No active KDE window found."))
        })
    }

    fn focus_window<'a>(
        &'a self,
        window_id: Option<i64>,
        window_ref: Option<&'a str>,
        pid: Option<i32>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let internal_id = window_ref
                .and_then(|r| r.strip_prefix("kwin:"))
                .unwrap_or("");
            let target_pid = pid.unwrap_or(0);
            let target_wid = window_id.unwrap_or(0);
            let script = format!(
                r#"
const targetInternal = {:?};
const targetPid = {};
const targetWid = {};
const curDesktop = workspace.currentDesktop;
const list = workspace.windowList();
let found = null;
for (const w of list) {{
  if (!w) continue;
  const idStr = String(w.internalId);
  let hash = 0;
  for (let j = 0; j < idStr.length; j++) hash = ((hash * 31) + idStr.charCodeAt(j)) & 0x7fffffff;
  if ((targetInternal && idStr === targetInternal) || (targetWid > 0 && hash === targetWid) || (targetPid > 0 && Number(w.pid) === targetPid)) {{
    found = w;
    break;
  }}
}}
if (!found) {{
  __reply({{ focused: false, reason: "window_not_found" }});
}} else {{
  const onDesktop = found.onAllDesktops || !found.desktops || found.desktops.indexOf(curDesktop) >= 0;
  if (!onDesktop) {{
    __reply({{ focused: false, reason: "off_space_foreground" }});
  }} else {{
    if (found.minimized) found.minimized = false;
    workspace.activeWindow = found;
    __reply({{ focused: true, raised: true }});
  }}
}}
"#,
                internal_id, target_pid, target_wid
            );
            let raw = self
                .run_kwin_script(&script)
                .await
                .map_err(|e| BridgeError::new("focus_failed", e))?;
            let parsed: Value =
                serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "focused": false }));
            if parsed.get("reason").and_then(Value::as_str) == Some("off_space_foreground") {
                return Err(BridgeError::new(
                    "off_space_foreground",
                    "Target window is on another virtual desktop.",
                )
                .with_detail("inputSent", Value::Bool(false))
                .with_detail("activationAttempted", Value::Bool(false)));
            }
            Ok(parsed)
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
            let internal_id = window_ref
                .and_then(|r| r.strip_prefix("kwin:"))
                .unwrap_or("");
            let expected = expected_frontmost_pid.unwrap_or(0);
            let title = window_title.unwrap_or("");
            let wid = window_id.unwrap_or(0);
            let script = format!(
                r#"
const cur = workspace.activeWindow;
const expected = {};
if (expected > 0 && cur && Number(cur.pid) !== expected) {{
  __reply({{ restored: false, appRestored: false, windowRestored: false, reason: "frontmost_changed", frontmostBefore: Number(cur.pid) }});
}} else {{
  const targetInternal = {:?};
  const targetPid = {};
  const targetWid = {};
  const targetTitle = {:?};
  let found = null;
  for (const w of workspace.windowList()) {{
    if (!w) continue;
    const idStr = String(w.internalId);
    let hash = 0;
    for (let j = 0; j < idStr.length; j++) hash = ((hash * 31) + idStr.charCodeAt(j)) & 0x7fffffff;
    if ((targetInternal && idStr === targetInternal) || (targetWid > 0 && hash === targetWid)) {{
      found = w;
      break;
    }}
  }}
  if (!found && targetTitle) {{
    found = workspace.windowList().find(w => w && Number(w.pid) === targetPid && String(w.caption) === targetTitle) || null;
  }}
  if (!found) {{
    found = workspace.windowList().find(w => w && Number(w.pid) === targetPid) || null;
  }}
  if (!found) {{
    __reply({{ restored: false, appRestored: false, windowRestored: false, reason: "window_not_found" }});
  }} else {{
    workspace.activeWindow = found;
    const after = workspace.activeWindow;
    const winOk = Boolean(after && String(after.internalId) === String(found.internalId));
    const appOk = Boolean(after && Number(after.pid) === Number(found.pid));
    __reply({{ restored: appOk && winOk, appRestored: appOk, windowRestored: winOk, reason: winOk ? "restored" : "app_restored" }});
  }}
}}
"#,
                expected, internal_id, pid, wid, title
            );
            let raw = self
                .run_kwin_script(&script)
                .await
                .map_err(|e| BridgeError::new("restore_focus_failed", e))?;
            Ok(serde_json::from_str(&raw).unwrap_or_else(|_| {
                json!({
                    "restored": false,
                    "appRestored": false,
                    "windowRestored": false,
                    "reason": "parse_failed"
                })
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
            let script = format!(
                r#"
const targetWid = {};
let found = null;
for (const w of workspace.windowList()) {{
  const idStr = String(w.internalId);
  let hash = 0;
  for (let j = 0; j < idStr.length; j++) hash = ((hash * 31) + idStr.charCodeAt(j)) & 0x7fffffff;
  if (hash === targetWid) {{ found = w; break; }}
}}
if (!found) {{ __reply({{ ok: false }}); }}
else {{
  found.frameGeometry = {{ x: {}, y: {}, width: {}, height: {} }};
  __reply({{ ok: true }});
}}
"#,
                window_id,
                x,
                y,
                w.max(1),
                h.max(1)
            );
            let raw = self
                .run_kwin_script(&script)
                .await
                .map_err(|e| BridgeError::new("set_window_frame_failed", e))?;
            Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "ok": false })))
        })
    }

    fn capture_window_rgba<'a>(
        &'a self,
        window: &'a WindowInfo,
    ) -> Pin<Box<dyn Future<Output = Option<CapturedFrame>> + Send + 'a>> {
        Box::pin(async move {
            if !self.is_virtual {
                return None;
            }
            let kwin_id = window
                .metadata
                .get("kwinInternalId")
                .and_then(Value::as_str);
            self.capture_via_screenshot2(kwin_id, Some(&window.frame_points), window.scale_factor)
                .await
        })
    }
}
