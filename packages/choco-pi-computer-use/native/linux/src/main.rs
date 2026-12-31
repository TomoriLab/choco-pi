mod app_policy;
mod atspi_engine;
mod compositor;
mod eis_input;
mod ime;
mod overlay;
mod pipewire_capture;
mod portal;
mod portal_tokens;
mod protocol;
mod server;
mod sessions;
mod virtual_input;
mod virtual_session;

use crate::app_policy::{check_target_allowed, read_process_identity, self_attribution};
use crate::atspi_engine::{
    atspi_focus, atspi_insert_text, atspi_press, atspi_read_text, atspi_set_text, atspi_wait_for,
    build_window_outline, enable_session_accessibility, is_atspi_available,
};
use crate::compositor::gnome::{gnome_extension_status_label, manage_gnome_extension};
use crate::compositor::{detect_live_compositor, CompositorAdapter, DisplayServerKind};
use crate::eis_input::{evdev_keycode_for_char, evdev_keycode_for_named_key, mouse_button_code};
use crate::ime::detect_input_source;
use crate::overlay::OverlayManager;
use crate::pipewire_capture::{
    compare_target_regions, crop_frame, drag_region_rects, encode_look_image, CapturedFrame,
};
use crate::portal::{open_de_permission_pane, PortalManager};
use crate::protocol::{
    empty_outline, int_arg, is_granted_hid_act, optional_f64_arg, optional_int_arg,
    optional_string_arg, parse_blocklist, parse_session, pointer_restore_unreadable, string_arg,
    BridgeError, FramePoints, LookResponseWire, LookWindowWire, RequestSession, WindowInfo,
    ARCHITECTURE_VERSION, HELPER_APP_ID, INVARIANTS, PROTOCOL_VERSION,
};
use crate::server::{run_uds_server, RequestDispatcher};
use crate::sessions::{
    ActiveRequestHandle, ForegroundFocusSnapshot, SessionManager, StoredElement, StoredLook,
    OWNER_TTL,
};
use crate::virtual_input::{
    probe_wlr_virtual_input, wlr_click_absolute, wlr_send_keys, WlrPointerClick,
};
use crate::virtual_session::VirtualSessionManager;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OWNER_GATED_COMMANDS: &[&str] = &[
    "act",
    "actBatch",
    "focusWindow",
    "setWindowFrame",
    "restoreUserFocus",
];

struct ForegroundActContext<'a> {
    request: &'a Map<String, Value>,
    session: Option<&'a RequestSession>,
    handle: &'a Arc<ActiveRequestHandle>,
    look: &'a StoredLook,
    action: &'a str,
    target_obj: &'a Map<String, Value>,
    params: &'a Map<String, Value>,
    element: Option<&'a StoredElement>,
}

struct LinuxBridge {
    started_at: f64,
    executable_path: String,
    sessions: Arc<SessionManager>,
    portal: Arc<PortalManager>,
    overlay: Arc<OverlayManager>,
    virtual_session: Arc<VirtualSessionManager>,
    live_adapter: Arc<dyn CompositorAdapter>,
}

impl LinuxBridge {
    async fn new() -> Self {
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let executable_path = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let live_adapter = detect_live_compositor().await;
        Self {
            started_at,
            executable_path,
            sessions: Arc::new(SessionManager::new()),
            portal: Arc::new(PortalManager::new(PortalManager::default_token_path())),
            overlay: Arc::new(OverlayManager::new()),
            virtual_session: Arc::new(VirtualSessionManager::new()),
            live_adapter,
        }
    }

    fn virtual_session_missing() -> BridgeError {
        BridgeError::new(
            "virtual_session_missing",
            "No virtual compositor is running.",
        )
    }

    async fn default_adapter(&self) -> Arc<dyn CompositorAdapter> {
        self.virtual_session
            .active_adapter()
            .await
            .unwrap_or_else(|| Arc::clone(&self.live_adapter))
    }

    async fn active_adapter(
        &self,
        request: &Map<String, Value>,
    ) -> Result<Arc<dyn CompositorAdapter>, BridgeError> {
        match optional_string_arg(request, "sessionMode").as_deref() {
            Some("virtual_compositor") => self
                .virtual_session
                .active_adapter()
                .await
                .ok_or_else(Self::virtual_session_missing),
            None => Ok(self.default_adapter().await),
            _ => Ok(Arc::clone(&self.live_adapter)),
        }
    }

    async fn active_atspi_bus(
        &self,
        request: &Map<String, Value>,
    ) -> Result<Option<String>, BridgeError> {
        match optional_string_arg(request, "sessionMode").as_deref() {
            Some("virtual_compositor") => self
                .virtual_session
                .active_atspi_address()
                .await
                .map(Some)
                .ok_or_else(Self::virtual_session_missing),
            None => Ok(self.virtual_session.active_atspi_address().await),
            _ => Ok(None),
        }
    }

    async fn capture_window_frame(
        &self,
        adapter: &Arc<dyn CompositorAdapter>,
        window: &WindowInfo,
    ) -> Option<CapturedFrame> {
        if let Some(direct) = adapter.capture_window_rgba(window).await {
            return Some(direct);
        }
        if adapter.display_server() == DisplayServerKind::Virtual {
            return None;
        }
        if let Some(frame) = self.portal.latest_frame().await {
            let meta = self.portal.stream_meta().await;
            let offset_x = meta
                .as_ref()
                .and_then(|m| m.position)
                .map_or(0.0, |(x, _)| f64::from(x));
            let offset_y = meta
                .as_ref()
                .and_then(|m| m.position)
                .map_or(0.0, |(_, y)| f64::from(y));
            let rel = FramePoints {
                x: window.frame_points.x - offset_x,
                y: window.frame_points.y - offset_y,
                w: window.frame_points.w,
                h: window.frame_points.h,
            };
            return Some(crop_frame(&frame, Some(&rel), window.scale_factor));
        }
        None
    }

    fn request_deadline(
        request: &Map<String, Value>,
        actions: Option<&[&Map<String, Value>]>,
        received_at: Instant,
    ) -> Result<Instant, BridgeError> {
        if request.contains_key("deadlineMs") {
            return Err(BridgeError::new(
                "invalid_args",
                "Absolute deadlineMs is refused; send relative budgetMs.",
            ));
        }
        let budget = optional_int_arg(request, "budgetMs").or_else(|| {
            actions.and_then(|list| {
                list.iter()
                    .filter_map(|a| optional_int_arg(a, "budgetMs"))
                    .max()
            })
        });
        let ms = budget.unwrap_or(15_000).clamp(50, 300_000) as u64;
        Ok(received_at + Duration::from_millis(ms))
    }

    async fn cmd_diagnostics(&self) -> Value {
        let adapter = self.default_adapter().await;
        let atspi_bus = self.virtual_session.active_atspi_address().await;
        let accessibility = is_atspi_available(atspi_bus.as_deref()).await;
        let portal_status = self.portal.status().await;
        let gnome_ext = gnome_extension_status_label().await;
        let session_bus = zbus::Connection::session().await.ok();
        let input_source = detect_input_source(session_bus.as_ref()).await;
        let parent_pid = nix::unistd::getppid().as_raw();
        let parent_id = read_process_identity(parent_pid);
        let caps = adapter.capabilities();
        let screen_recording = caps.direct_capture || portal_status.capture_active;
        let remote_desktop = caps.direct_input || portal_status.input_active();

        let stream_meta = self.portal.stream_meta().await;
        let mut out = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "architectureVersion": ARCHITECTURE_VERSION,
            "invariants": INVARIANTS,
            "pid": std::process::id(),
            "parentPid": parent_pid,
            "executablePath": self.executable_path,
            "startedAt": self.started_at,
            "shuttingDown": self.sessions.is_shutting_down().await,
            "os": format!("Linux {}", std::env::consts::ARCH),
            "arch": std::env::consts::ARCH,
            "accessibility": accessibility,
            "screenRecording": screen_recording,
            "remoteDesktop": remote_desktop,
            "displayServer": adapter.display_server().as_str(),
            "compositor": adapter.name(),
            "compositorCapabilities": {
                "windowList": caps.window_list,
                "windowGeometry": caps.window_geometry,
                "focusWindow": caps.focus_window,
                "restoreFocus": caps.restore_focus,
                "offSpaceDetection": caps.off_space_detection,
                "directCapture": caps.direct_capture,
                "directInput": caps.direct_input,
                "virtualInputProtocols": caps.virtual_input_protocols,
            },
            "portal": {
                "remoteDesktop": portal_status.remote_desktop_available,
                "screenCast": portal_status.screencast_available,
                "captureActive": portal_status.capture_active,
                "eis": portal_status.eis_connected,
                "eisPointer": portal_status.eis_pointer,
                "eisKeyboard": portal_status.eis_keyboard,
                "eiText": portal_status.ei_text,
                "persistMode": portal_status.persist_mode,
                "restoreWarning": self.portal.restore_warning(),
                "appId": portal_status.app_id,
                "attributionMethod": portal_status.attribution_method,
                "virtualOutput": stream_meta.as_ref().is_some_and(|m| m.is_virtual),
                "streamSize": stream_meta.as_ref().and_then(|m| m.size).map(|(w, h)| json!([w, h])),
            },
            "killSwitch": {
                "bound": portal_status.kill_switch_bound,
                "triggers": portal_status.kill_switch_triggers,
                "shortcut": "<Super><Ctrl>Escape",
            },
            "gnomeExtension": gnome_ext,
            "virtualInputProtocols": caps.virtual_input_protocols,
            "virtualSession": self.virtual_session.status().await,
            "recentCompletedRequestIds": self.sessions.completed_request_ids().await,
            "extendedDelivery": {
                "available": false,
                "reason": "unsupported_on_linux_wayland",
            },
            "offSpace": {
                "available": caps.off_space_detection,
                "discoveryAvailable": false,
                "reason": if caps.off_space_detection { "compositor_metadata" } else { "compositor_unsupported" },
            },
            "sessions": self.sessions.diagnostics().await,
            "inputSource": input_source.to_json(),
        });
        if let Some(parent) = parent_id {
            out["parentAppName"] = Value::String(parent.comm);
            if let Some(p) = parent.exe_path {
                out["parentPath"] = Value::String(p);
            }
            if let Some(b) = parent.app_id {
                out["parentBundleId"] = Value::String(b);
            }
        }
        out
    }

    async fn cmd_check_permissions(
        &self,
        request: &Map<String, Value>,
    ) -> Result<Value, BridgeError> {
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let accessibility = is_atspi_available(atspi_bus.as_deref()).await;
        let portal_status = self.portal.status().await;
        let gnome_ext = gnome_extension_status_label().await;
        let opt_in =
            optional_string_arg(request, "waylandVirtualInput").as_deref() == Some("opt_in");
        let caps = adapter.capabilities();
        let (app_id, attr_method) = self_attribution();
        let effective_app_id = app_id.as_deref().or(portal_status.app_id.as_deref());
        let attribution = if effective_app_id == Some(HELPER_APP_ID) {
            "helper-app"
        } else {
            "caller"
        };

        let is_x11_or_virt = matches!(
            adapter.display_server(),
            DisplayServerKind::X11 | DisplayServerKind::Virtual
        );
        let screen_capturable =
            is_x11_or_virt || caps.direct_capture || portal_status.capture_active;
        let remote_desktop_ok = is_x11_or_virt
            || caps.direct_input
            || portal_status.input_active()
            || (opt_in && caps.virtual_input_protocols);

        Ok(json!({
            "accessibility": accessibility,
            "screenRecording": screen_capturable,
            "screenRecordingPreflight": portal_status.screencast_available || caps.direct_capture,
            "screenRecordingCapturable": screen_capturable,
            "remoteDesktop": remote_desktop_ok,
            "portalRestoreAvailable": !is_x11_or_virt && self.portal.has_saved_token().await,
            "portalRestoreWarning": self.portal.restore_warning(),
            "gnomeExtension": gnome_ext,
            "source": {
                "attribution": attribution,
                "attributionMethod": attr_method,
                "appId": effective_app_id,
                "pid": std::process::id(),
                "parentPid": nix::unistd::getppid().as_raw(),
                "executablePath": self.executable_path,
                "os": format!("Linux {}", std::env::consts::ARCH),
            }
        }))
    }

    async fn cmd_register_permissions(
        &self,
        request: &Map<String, Value>,
    ) -> Result<Value, BridgeError> {
        let mode =
            optional_string_arg(request, "sessionMode").unwrap_or_else(|| "live".to_string());
        if mode == "virtual_compositor" {
            let comp = optional_string_arg(request, "virtualCompositor")
                .unwrap_or_else(|| "auto".to_string());
            let _ = self.virtual_session.start_compositor(&comp).await?;
            return self.cmd_check_permissions(request).await;
        }
        if !is_atspi_available(None).await {
            let _ = enable_session_accessibility().await;
        }
        let adapter = self.active_adapter(request).await?;
        if adapter.display_server() == DisplayServerKind::Wayland {
            let virtual_output = mode == "virtual_output";
            let _ = self
                .portal
                .ensure_session(virtual_output, Arc::clone(&self.sessions))
                .await;
        }
        self.cmd_check_permissions(request).await
    }

    async fn cmd_list_roots(&self, request: &Map<String, Value>) -> Result<Value, BridgeError> {
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let pid_filter = optional_int_arg(request, "pid").map(|v| v as i32);
        let title_filter = optional_string_arg(request, "title").map(|t| t.to_ascii_lowercase());
        let mut windows = adapter.list_windows(atspi_bus.as_deref()).await?;
        if let Some(pid) = pid_filter {
            windows.retain(|w| w.pid == pid);
        }
        if let Some(ref title) = title_filter {
            windows.retain(|w| w.title.to_ascii_lowercase().contains(title));
        }
        Ok(json!({ "roots": windows }))
    }

    async fn cmd_list_apps(&self, request: &Map<String, Value>) -> Result<Value, BridgeError> {
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let windows = adapter.list_windows(atspi_bus.as_deref()).await?;
        let mut seen = HashMap::<i32, Value>::new();
        for w in windows {
            if w.pid <= 0 {
                continue;
            }
            seen.entry(w.pid).or_insert_with(|| {
                json!({
                    "appName": w.app_name,
                    "bundleId": w.bundle_id,
                    "pid": w.pid,
                    "isFrontmost": w.is_focused,
                })
            });
        }
        let apps: Vec<Value> = seen.into_values().collect();
        Ok(json!({ "apps": apps }))
    }

    async fn cmd_get_frontmost(&self, request: &Map<String, Value>) -> Result<Value, BridgeError> {
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let win = adapter.get_frontmost(atspi_bus.as_deref()).await?;
        Ok(json!({
            "appName": win.app_name,
            "pid": win.pid,
            "bundleId": win.bundle_id,
            "windowSource": if win.is_focused { "focused" } else { "main" },
            "windowTitle": win.title,
            "windowRef": win.window_ref,
            "windowId": win.window_id,
        }))
    }

    async fn resolve_target_window(
        &self,
        request: &Map<String, Value>,
    ) -> Result<WindowInfo, BridgeError> {
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let windows = adapter.list_windows(atspi_bus.as_deref()).await?;
        let want_id = optional_int_arg(request, "windowId");
        let want_ref = optional_string_arg(request, "windowRef")
            .or_else(|| optional_string_arg(request, "rootRef"));
        let want_pid = optional_int_arg(request, "pid").map(|v| v as i32);

        if let Some(ref r) = want_ref {
            if let Some(w) = windows
                .iter()
                .find(|cand| cand.window_ref == *r || cand.root_ref == *r)
            {
                return Ok(w.clone());
            }
        }
        if let Some(id) = want_id {
            if let Some(w) = windows.iter().find(|cand| cand.window_id == id) {
                return Ok(w.clone());
            }
        }
        if let Some(pid) = want_pid {
            if let Some(w) = windows
                .iter()
                .find(|cand| cand.pid == pid && cand.is_focused)
                .or_else(|| windows.iter().find(|cand| cand.pid == pid))
            {
                return Ok(w.clone());
            }
        }
        windows
            .iter()
            .find(|w| w.is_focused)
            .or_else(|| windows.first())
            .cloned()
            .ok_or_else(|| BridgeError::new("window_not_found", "Target window was not found."))
    }

    async fn cmd_look(
        &self,
        request: &Map<String, Value>,
        session: Option<&RequestSession>,
    ) -> Result<Value, BridgeError> {
        let start = Instant::now();
        let blocklist = parse_blocklist(request);
        let window = self.resolve_target_window(request).await?;
        check_target_allowed(
            window.pid,
            Some(&window.app_name),
            window.bundle_id.as_deref(),
            blocklist.as_ref(),
        )?;

        let atspi_bus = self.active_atspi_bus(request).await?;
        let t_ax = Instant::now();
        let (outline, elements) = match build_window_outline(atspi_bus.as_deref(), &window).await {
            Ok(pair) => pair,
            Err(_) => (
                empty_outline(&window.window_ref, &window.title, &window.frame_points),
                HashMap::new(),
            ),
        };
        let ax_ms = t_ax.elapsed().as_millis() as u64;

        let include_image = request
            .get("includeImage")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let max_dim = optional_int_arg(request, "maxDimension").map(|v| v.max(64) as u32);
        let adapter = self.active_adapter(request).await?;
        let t_img = Instant::now();
        let captured_frame = if include_image {
            self.capture_window_frame(&adapter, &window).await
        } else {
            None
        };
        let image_wire = captured_frame
            .as_ref()
            .and_then(|f| encode_look_image(f, max_dim).ok());
        let img_ms = t_img.elapsed().as_millis() as u64;

        let look_id = format!("look-{}", uuid::Uuid::new_v4().simple());
        let client_pid = blocklist.as_ref().and_then(|b| b.client_pid);
        self.sessions
            .store_look(
                session,
                client_pid,
                StoredLook {
                    look_id: look_id.clone(),
                    window: window.clone(),
                    elements,
                    created_at: Instant::now(),
                    image_rgba: captured_frame.map(|f| (f.width, f.height, f.rgba)),
                },
            )
            .await;

        let mut timings = Map::new();
        timings.insert("atspiMs".to_string(), Value::from(ax_ms));
        timings.insert("captureMs".to_string(), Value::from(img_ms));
        timings.insert(
            "totalMs".to_string(),
            Value::from(start.elapsed().as_millis() as u64),
        );

        let off_space = if window.off_space {
            Some(json!({
                "discoveryActivation": false,
                "resolvedBy": "compositor_metadata",
                "spacesUnchanged": true,
            }))
        } else {
            None
        };

        let response = LookResponseWire {
            look_id,
            captured_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64()),
            window: LookWindowWire {
                window_id: window.window_id,
                root_ref: Some(window.window_ref.clone()),
                kind: window.kind.clone(),
                frame_points: window.frame_points.clone(),
                scale_factor: window.scale_factor,
                is_modal: window.is_modal,
                metadata: window.metadata.clone(),
                role: window.role.clone().unwrap_or_else(|| "Window".to_string()),
                subrole: window.subrole.clone().unwrap_or_default(),
            },
            image: image_wire,
            outline,
            timings,
            read_text: Some(json!({
                "requested": optional_string_arg(request, "readText").unwrap_or_else(|| "auto".to_string()),
                "executed": false,
            })),
            off_space,
        };
        serde_json::to_value(response)
            .map_err(|e| BridgeError::new("serialize_error", e.to_string()))
    }

    async fn execute_single_act(
        &self,
        request: &Map<String, Value>,
        session: Option<&RequestSession>,
        handle: &Arc<ActiveRequestHandle>,
    ) -> Result<Value, BridgeError> {
        if handle.is_cancelled() || handle.is_expired() {
            return Err(self.cancelled_error(handle, 0, false));
        }
        let blocklist = parse_blocklist(request);
        let look_id = string_arg(request, "lookId")?;
        let look = self.sessions.get_look(&look_id, session).await?;
        let target_pid = optional_int_arg(request, "pid")
            .map(|v| v as i32)
            .unwrap_or(look.window.pid);
        check_target_allowed(
            target_pid,
            Some(&look.window.app_name),
            look.window.bundle_id.as_deref(),
            blocklist.as_ref(),
        )?;

        let action = string_arg(request, "action")?;
        let policy =
            optional_string_arg(request, "policy").unwrap_or_else(|| "background".to_string());
        let granted_hid = is_granted_hid_act(request);
        if policy == "foreground" && look.window.off_space {
            return Err(BridgeError::new(
                "off_space_foreground",
                "Refusing foreground input on a window located on another workspace.",
            )
            .with_effect_possible(false)
            .with_detail("inputSent", Value::Bool(false))
            .with_detail("activationAttempted", Value::Bool(false)));
        }

        let target_obj = request
            .get("target")
            .and_then(Value::as_object)
            .ok_or_else(|| BridgeError::new("invalid_args", "Missing target object"))?;
        let params = request
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let ref_id = target_obj.get("ref").and_then(Value::as_str);
        let element = ref_id.and_then(|r| look.elements.get(r));
        let atspi_bus = self.active_atspi_bus(request).await?;

        if matches!(action.as_str(), "press" | "click") {
            if let Some(el) = element {
                if !el.actions.is_empty() && policy != "foreground" && !el.is_menu {
                    let ok = atspi_press(atspi_bus.as_deref(), el).await?;
                    return Ok(json!({
                        "outcome": if ok { "worked" } else { "didnt" },
                        "performed": {
                            "grounding": "description",
                            "delivery": "ax",
                            "targetRef": el.wire_ref,
                        }
                    }));
                }
            }
        }

        if action == "setText" {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| BridgeError::new("invalid_args", "setText requires params.text"))?;
            if let Some(el) = element {
                let _ = atspi_focus(atspi_bus.as_deref(), el).await;
                let (wrote, read_back) = atspi_set_text(atspi_bus.as_deref(), el, text).await?;
                let matches = read_back.as_deref() == Some(text);
                return Ok(json!({
                    "outcome": if wrote && matches { "worked" } else if wrote { "unknown" } else { "didnt" },
                    "performed": {
                        "grounding": "description",
                        "delivery": "ax",
                        "textCommit": "selected_text",
                    },
                    "evidence": {
                        "valueMatches": matches,
                        "valueReadable": read_back.is_some(),
                    }
                }));
            }
        }

        if action == "typeText" {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| BridgeError::new("invalid_args", "typeText requires params.text"))?;
            if let Some(el) = element {
                if el.is_text_input && policy != "foreground" {
                    let _ = atspi_focus(atspi_bus.as_deref(), el).await;
                    let (ok, before, after) =
                        atspi_insert_text(atspi_bus.as_deref(), el, text).await?;
                    let expected = format!("{}{}", before.unwrap_or_default(), text);
                    let matches = after.as_deref() == Some(expected.as_str());
                    return Ok(json!({
                        "outcome": if ok && matches { "worked" } else if ok { "unknown" } else { "didnt" },
                        "performed": {
                            "grounding": "description",
                            "delivery": "ax",
                            "textEntry": "selected_text",
                        },
                        "evidence": {
                            "valueMatches": matches,
                            "valueReadable": after.is_some(),
                        }
                    }));
                }
            }
        }

        if !granted_hid {
            return Err(BridgeError::new(
                "foreground_required",
                format!("Action '{action}' requires foreground delivery on Linux Wayland/X11."),
            )
            .with_effect_possible(false)
            .with_detail("inputSent", Value::Bool(false))
            .with_detail(
                "evidence",
                json!({
                    "pidPointerAttempted": false,
                    "observableChange": false,
                }),
            ));
        }

        self.execute_foreground_act(ForegroundActContext {
            request,
            session,
            handle,
            look: &look,
            action: &action,
            target_obj,
            params: &params,
            element,
        })
        .await
    }

    async fn execute_foreground_act(
        &self,
        ctx: ForegroundActContext<'_>,
    ) -> Result<Value, BridgeError> {
        let ForegroundActContext {
            request,
            session,
            handle,
            look,
            action,
            target_obj,
            params,
            element,
        } = ctx;
        let adapter = self.active_adapter(request).await?;
        let atspi_bus = self.active_atspi_bus(request).await?;
        let frontmost_before = adapter
            .get_frontmost(atspi_bus.as_deref())
            .await
            .ok()
            .map(|w| w.pid);

        if let Some(sess) = session {
            self.sessions
                .touch_foreground_activity(&sess.id, Some(look.window.pid))
                .await;
        }

        let _ = adapter
            .focus_window(
                Some(look.window.window_id),
                Some(&look.window.window_ref),
                Some(look.window.pid),
            )
            .await?;

        let verify_deadline = Instant::now() + Duration::from_millis(400);
        let mut acquired = false;
        while Instant::now() < verify_deadline {
            if handle.is_cancelled() || handle.is_expired() {
                return Err(self.cancelled_error(handle, 0, false));
            }
            if let Ok(front) = adapter.get_frontmost(atspi_bus.as_deref()).await {
                if front.pid == look.window.pid {
                    acquired = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !acquired {
            return Err(BridgeError::new(
                "foreground_not_acquired",
                format!(
                    "Target '{}' did not become frontmost within 400ms.",
                    look.window.app_name
                ),
            )
            .with_effect_possible(true)
            .with_detail("inputSent", Value::Bool(false))
            .with_detail("activationAttempted", Value::Bool(true))
            .with_detail(
                "destinationReason",
                Value::String("window_not_focused".to_string()),
            ));
        }

        let before_frame = match self.capture_window_frame(&adapter, &look.window).await {
            Some(frame) => Some(frame),
            None => look.image_rgba.as_ref().map(|(w, h, rgba)| CapturedFrame {
                width: *w,
                height: *h,
                rgba: rgba.clone(),
            }),
        };
        let session_id = session.map_or("anon", |s| s.id.as_str());
        let display = if adapter.display_server() == DisplayServerKind::Virtual {
            Some(
                self.virtual_session
                    .active_wayland_display()
                    .await
                    .ok_or_else(Self::virtual_session_missing)?,
            )
        } else {
            None
        };
        let cursor_overlay = request
            .get("cursorOverlay")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let opt_in =
            optional_string_arg(request, "waylandVirtualInput").as_deref() == Some("opt_in");
        let (eis, stream_meta) = if display.is_some() {
            (self.virtual_session.active_eis().await, None)
        } else {
            (
                self.portal.eis_client().await,
                self.portal.stream_meta().await,
            )
        };
        let mapping_id = stream_meta.as_ref().and_then(|m| m.mapping_id.clone());

        let (local_x, local_y) = resolve_action_point(target_obj, element);
        let global_x = look.window.frame_points.x + local_x;
        let global_y = look.window.frame_points.y + local_y;
        let on_event = || handle.record_event_posted();

        let mut region_rects: Vec<FramePoints> = Vec::new();
        let mut posted_point: Option<(f64, f64)> = None;
        let mut input_backend = "eis";

        match action {
            "press" | "click" => {
                let button = mouse_button_code(params.get("button").and_then(Value::as_str));
                let click_count = params
                    .get("clickCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(1) as u32;
                if let Some(el_rect) = element.and_then(|e| e.rect.clone()) {
                    region_rects.push(FramePoints {
                        x: el_rect.x - 8.0,
                        y: el_rect.y - 8.0,
                        w: el_rect.w + 16.0,
                        h: el_rect.h + 16.0,
                    });
                } else {
                    region_rects.push(FramePoints {
                        x: local_x - 32.0,
                        y: local_y - 32.0,
                        w: 64.0,
                        h: 64.0,
                    });
                }
                if adapter
                    .send_direct_click(global_x, global_y, button, click_count)
                    .await?
                {
                    on_event();
                    input_backend = "x11_xtest";
                } else if let Some(ref client) = eis {
                    client
                        .click_absolute(
                            mapping_id.as_deref(),
                            global_x,
                            global_y,
                            button,
                            click_count,
                            &on_event,
                        )
                        .await?;
                } else if opt_in {
                    let w = (look.window.frame_points.x + look.window.frame_points.w).max(1920.0)
                        as u32;
                    let h = (look.window.frame_points.y + look.window.frame_points.h).max(1080.0)
                        as u32;
                    wlr_click_absolute(
                        display.as_deref(),
                        WlrPointerClick {
                            x: global_x,
                            y: global_y,
                            extent_w: w,
                            extent_h: h,
                            button,
                            click_count,
                        },
                        &on_event,
                    )?;
                    input_backend = "wlr_virtual_input";
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
                posted_point = Some((global_x, global_y));
            }
            "moveMouse" => {
                if adapter.send_direct_move(global_x, global_y).await? {
                    on_event();
                    input_backend = "x11_xtest";
                } else if let Some(ref client) = eis {
                    client
                        .move_absolute(mapping_id.as_deref(), global_x, global_y)
                        .await?;
                    on_event();
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
                posted_point = Some((global_x, global_y));
            }
            "scroll" => {
                let sx = params.get("scrollX").and_then(Value::as_f64).unwrap_or(0.0);
                let sy = params.get("scrollY").and_then(Value::as_f64).unwrap_or(0.0);
                region_rects.push(FramePoints {
                    x: local_x - 32.0,
                    y: local_y - 32.0,
                    w: 64.0,
                    h: 64.0,
                });
                if adapter
                    .send_direct_scroll(global_x, global_y, sx, sy)
                    .await?
                {
                    on_event();
                    input_backend = "x11_xtest";
                } else if let Some(ref client) = eis {
                    client
                        .scroll_at(mapping_id.as_deref(), global_x, global_y, sx, sy, &on_event)
                        .await?;
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
                posted_point = Some((global_x, global_y));
            }
            "drag" => {
                let path_vals = params
                    .get("path")
                    .and_then(Value::as_array)
                    .ok_or_else(|| BridgeError::new("invalid_args", "drag requires params.path"))?;
                let local_path: Vec<(f64, f64)> = path_vals
                    .iter()
                    .filter_map(|p| {
                        let x = p.get("x")?.as_f64()?;
                        let y = p.get("y")?.as_f64()?;
                        Some((x, y))
                    })
                    .collect();
                let global_path: Vec<(f64, f64)> = local_path
                    .iter()
                    .map(|&(x, y)| {
                        (
                            look.window.frame_points.x + x,
                            look.window.frame_points.y + y,
                        )
                    })
                    .collect();
                region_rects = drag_region_rects(&local_path);
                let button = mouse_button_code(params.get("button").and_then(Value::as_str));
                if adapter.send_direct_drag(&global_path, button).await? {
                    on_event();
                    input_backend = "x11_xtest";
                } else if let Some(ref client) = eis {
                    client
                        .drag_path(mapping_id.as_deref(), &global_path, button, &on_event)
                        .await?;
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
                if let Some(&(dx, dy)) = global_path.last() {
                    posted_point = Some((dx, dy));
                }
            }
            "typeText" | "setText" => {
                let text = params.get("text").and_then(Value::as_str).ok_or_else(|| {
                    BridgeError::new("invalid_args", "text action requires params.text")
                })?;
                if let Some(el) = element {
                    let _ = atspi_focus(atspi_bus.as_deref(), el).await;
                }
                let session_bus = zbus::Connection::session().await.ok();
                let input_source = detect_input_source(session_bus.as_ref()).await;
                let use_ei_text = eis.as_ref().is_some_and(|c| c.supports_ei_text());
                if input_source.composes && !use_ei_text {
                    return Err(BridgeError::new(
                        "input_source_composes",
                        format!(
                            "Active input method '{}' composes text and EIS server lacks ei_text; refusing foreground key typing.",
                            input_source.id
                        ),
                    )
                    .with_effect_possible(false)
                    .with_detail("inputSent", Value::Bool(false)));
                }
                if let Some(ref client) = eis {
                    if client.send_utf8_text(text, &on_event).await? {
                        input_backend = "eis_ei_text";
                    } else {
                        let mut sent = 0usize;
                        for ch in text.chars() {
                            if handle.is_cancelled() || handle.is_expired() {
                                return Err(self.cancelled_error(handle, 0, sent > 0));
                            }
                            if sent % 8 == 0 {
                                if let Ok(front) = adapter.get_frontmost(atspi_bus.as_deref()).await
                                {
                                    if front.pid != look.window.pid {
                                        return Err(BridgeError::new(
                                            "foreground_lost",
                                            "Target lost focus while typing.",
                                        )
                                        .with_effect_possible(true)
                                        .with_detail("inputSent", Value::Bool(sent > 0))
                                        .with_detail("charactersSent", Value::from(sent as u64)));
                                    }
                                }
                            }
                            if let Some((shift, kc)) = evdev_keycode_for_char(ch) {
                                let mods: &[u32] = if shift { &[42] } else { &[] };
                                client.send_keycode_chord(mods, &[kc], &on_event).await?;
                                sent += 1;
                            }
                        }
                    }
                } else if adapter.capabilities().direct_input {
                    for ch in text.chars() {
                        if let Some((shift, kc)) = evdev_keycode_for_char(ch) {
                            let mods: &[u32] = if shift { &[42] } else { &[] };
                            let _ = adapter.send_direct_keys(mods, &[kc]).await?;
                            on_event();
                        }
                    }
                    input_backend = "x11_xtest";
                } else if opt_in {
                    for ch in text.chars() {
                        if let Some((shift, kc)) = evdev_keycode_for_char(ch) {
                            let mods: &[u32] = if shift { &[42] } else { &[] };
                            wlr_send_keys(display.as_deref(), mods, &[kc], &on_event)?;
                        }
                    }
                    input_backend = "wlr_virtual_input";
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
            }
            "keypress" => {
                let raw_keys = params
                    .get("keys")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        BridgeError::new("invalid_args", "keypress requires params.keys")
                    })?;
                let mut modifiers = Vec::new();
                let mut keys = Vec::new();
                for item in raw_keys.iter().filter_map(Value::as_str) {
                    for token in item.split('+') {
                        if let Some((is_mod, kc)) = evdev_keycode_for_named_key(token) {
                            if is_mod {
                                modifiers.push(kc);
                            } else {
                                keys.push(kc);
                            }
                        }
                    }
                }
                if adapter.send_direct_keys(&modifiers, &keys).await? {
                    on_event();
                    input_backend = "x11_xtest";
                } else if let Some(ref client) = eis {
                    client
                        .send_keycode_chord(&modifiers, &keys, &on_event)
                        .await?;
                } else if opt_in {
                    wlr_send_keys(display.as_deref(), &modifiers, &keys, &on_event)?;
                    input_backend = "wlr_virtual_input";
                } else {
                    return Err(portal_input_missing_error(adapter.name()));
                }
            }
            _ => {
                return Err(BridgeError::new(
                    "invalid_args",
                    format!("Unsupported action '{action}'"),
                ));
            }
        }

        let frontmost_after = adapter
            .get_frontmost(atspi_bus.as_deref())
            .await
            .ok()
            .map(|w| w.pid);
        if frontmost_after.is_some_and(|p| p != look.window.pid) {
            return Err(BridgeError::new(
                "foreground_lost",
                "Target window lost foreground focus after input release.",
            )
            .with_effect_possible(true)
            .with_detail("inputSent", Value::Bool(handle.input_sent())));
        }

        let mut outcome = "unknown";
        let mut evidence = json!({ "inputBackend": input_backend });
        if let Some(before) = before_frame {
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Some(after) = self.capture_window_frame(&adapter, &look.window).await {
                if !region_rects.is_empty() {
                    let diff = compare_target_regions(
                        &before,
                        &after,
                        &region_rects,
                        look.window.scale_factor,
                    );
                    if diff["pixelChange"] == Value::Bool(true) {
                        outcome = "worked";
                    }
                    if let (Some(ev_map), Some(diff_map)) =
                        (evidence.as_object_mut(), diff.as_object())
                    {
                        for (k, v) in diff_map {
                            ev_map.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }

        let mut performed = json!({
            "grounding": if element.is_some() { "description" } else { "coordinates" },
            "delivery": "hid",
            "activated": true,
            "destinationWindow": "verified",
        });
        if let Some((px, py)) = posted_point {
            performed["pointerRestore"] = pointer_restore_unreadable(px, py);
            if adapter.display_server() != DisplayServerKind::X11 {
                self.overlay
                    .notify_pointer_act(
                        cursor_overlay,
                        session_id,
                        look.window.window_id,
                        px,
                        py,
                        display.as_deref(),
                    )
                    .await;
            }
        }

        Ok(json!({
            "outcome": outcome,
            "performed": performed,
            "evidence": evidence,
            "frontmostBefore": frontmost_before,
            "frontmostAfter": frontmost_after,
        }))
    }

    fn cancelled_error(
        &self,
        handle: &Arc<ActiveRequestHandle>,
        stopped_at: usize,
        effect_possible: bool,
    ) -> BridgeError {
        let reason = if handle.is_cancelled() {
            "cancelled"
        } else {
            "deadline"
        };
        let outcome = if effect_possible || handle.input_sent() {
            "partial"
        } else {
            "rejected_before_delivery"
        };
        BridgeError::new("cancelled", format!("Request stopped ({reason})."))
            .with_effect_possible(effect_possible || handle.input_sent())
            .with_detail("inputSent", Value::Bool(handle.input_sent()))
            .with_result(json!({
                "outcome": outcome,
                "stoppedAt": stopped_at,
                "reason": reason,
            }))
    }
}

fn resolve_action_point(
    target: &Map<String, Value>,
    element: Option<&StoredElement>,
) -> (f64, f64) {
    if let (Some(x), Some(y)) = (optional_f64_arg(target, "x"), optional_f64_arg(target, "y")) {
        return (x, y);
    }
    if let Some(rect) = element.and_then(|e| e.rect.as_ref()) {
        return (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
    }
    (0.0, 0.0)
}

fn portal_input_missing_error(compositor: &str) -> BridgeError {
    BridgeError::new(
        "foreground_required",
        format!(
            "No XDG RemoteDesktop/EIS input channel is active on '{compositor}'. Approve the portal consent prompt or set wayland_virtual_input to \"opt_in\" on supported wlroots/Hyprland compositors."
        ),
    )
    .with_effect_possible(false)
    .with_detail("inputSent", Value::Bool(false))
    .with_detail("portalRemoteDesktopUnavailable", Value::Bool(true))
}

impl RequestDispatcher for LinuxBridge {
    fn handle<'a>(
        &'a self,
        request: Map<String, Value>,
        received_at: Instant,
    ) -> Pin<Box<dyn Future<Output = Result<Value, BridgeError>> + Send + 'a>> {
        Box::pin(async move {
            let cmd = string_arg(&request, "cmd")?;
            let session = parse_session(request.get("session")).or_else(|| {
                request
                    .get("actions")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|first| parse_session(first.get("session")))
            });
            let blocklist = parse_blocklist(&request);
            let client_pid = blocklist.as_ref().and_then(|b| b.client_pid);
            let gated = OWNER_GATED_COMMANDS.contains(&cmd.as_str());

            if cmd != "shutdown" && cmd != "diagnostics" && cmd != "cancel" {
                self.sessions
                    .authorize_owner(session.as_ref(), gated, client_pid)
                    .await?;
            }

            let outcome = self
                .dispatch_inner(&cmd, &request, session.as_ref(), received_at)
                .await;

            if gated {
                self.sessions.end_owned_request(session.as_ref()).await;
            }
            outcome
        })
    }

    fn expire_tick<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            if let Some((snap, driven)) = self.sessions.expire_stale_foreground().await {
                let adapter = self.default_adapter().await;
                if let Ok(front) = adapter.get_frontmost(None).await {
                    if driven.contains(&front.pid) {
                        let _ = adapter
                            .restore_user_focus(
                                snap.pid,
                                Some(snap.window_id),
                                snap.window_ref.as_deref(),
                                snap.window_title.as_deref(),
                                Some(front.pid),
                            )
                            .await;
                    }
                }
                self.sessions.finish_foreground_restore().await;
            }
        })
    }

    fn on_shutdown<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.sessions.cancel_all_active().await;
            tokio::join!(
                self.overlay.clear_all(),
                self.virtual_session.stop(),
                self.portal.close_session()
            );
        })
    }
}

impl LinuxBridge {
    async fn dispatch_inner(
        &self,
        cmd: &str,
        request: &Map<String, Value>,
        session: Option<&RequestSession>,
        received_at: Instant,
    ) -> Result<Value, BridgeError> {
        match cmd {
            "claim" => {
                let sess = session.ok_or_else(|| {
                    BridgeError::new("invalid_args", "claim requires session {id, generation}")
                })?;
                Ok(json!({
                    "claimed": true,
                    "owner": { "id": sess.id, "generation": sess.generation },
                    "ttlMs": OWNER_TTL.as_millis() as u64,
                }))
            }
            "release" => {
                let released = self.sessions.release_owner(session).await?;
                if let Some(sess) = session {
                    self.overlay.clear_session(&sess.id).await;
                }
                Ok(json!({ "released": released }))
            }
            "cancel" => {
                let target = string_arg(request, "target")?;
                self.sessions.cancel_request(&target, session).await
            }
            "foregroundSection" => {
                let sess = session.ok_or_else(|| {
                    BridgeError::new("invalid_args", "foregroundSection requires session")
                })?;
                let op = string_arg(request, "op")?;
                let acquire_id = optional_string_arg(request, "acquireId");
                match op.as_str() {
                    "acquire" => {
                        let wait_ms =
                            optional_int_arg(request, "waitMs").unwrap_or(10_000).max(0) as u64;
                        let adapter = self.active_adapter(request).await?;
                        let snap = adapter.get_frontmost(None).await.ok().map(|w| {
                            ForegroundFocusSnapshot {
                                pid: w.pid,
                                window_id: w.window_id,
                                window_ref: Some(w.window_ref),
                                window_title: Some(w.title),
                            }
                        });
                        self.sessions
                            .foreground_section_acquire(
                                &sess.id,
                                wait_ms,
                                acquire_id.as_deref(),
                                snap,
                            )
                            .await
                    }
                    "release" => Ok(self
                        .sessions
                        .foreground_section_release(&sess.id, acquire_id.as_deref())
                        .await),
                    _ => Err(BridgeError::new(
                        "invalid_args",
                        format!("Unknown foregroundSection op '{op}'"),
                    )),
                }
            }
            "diagnostics" => Ok(self.cmd_diagnostics().await),
            "checkPermissions" => self.cmd_check_permissions(request).await,
            "registerPermissions" => self.cmd_register_permissions(request).await,
            "openPermissionPane" => {
                let kind = string_arg(request, "kind")?;
                open_de_permission_pane(&kind)
            }
            "resetPortalSession" => Ok(self.portal.reset_session().await),
            "gnomeExtension" => {
                let op = string_arg(request, "op")?;
                manage_gnome_extension(&op).await
            }
            "virtualSession" => {
                let op = string_arg(request, "op")?;
                match op.as_str() {
                    "status" => Ok(self.virtual_session.status().await),
                    "stop" => {
                        self.overlay.clear_all().await;
                        Ok(self.virtual_session.stop().await)
                    }
                    "start" => {
                        let mode = optional_string_arg(request, "mode")
                            .unwrap_or_else(|| "virtual_compositor".to_string());
                        if mode == "virtual_output" {
                            self.portal
                                .ensure_session(true, Arc::clone(&self.sessions))
                                .await?;
                            Ok(json!({ "active": true, "mode": "virtual_output" }))
                        } else {
                            let comp = optional_string_arg(request, "compositor")
                                .unwrap_or_else(|| "auto".to_string());
                            self.virtual_session.start_compositor(&comp).await
                        }
                    }
                    _ => Err(BridgeError::new(
                        "invalid_args",
                        format!("Unknown virtualSession op '{op}'"),
                    )),
                }
            }
            "shutdown" => {
                self.sessions.begin_shutdown(session).await?;
                Ok(json!({ "shuttingDown": true }))
            }
            "listApps" => self.cmd_list_apps(request).await,
            "listRoots" | "listWindows" => self.cmd_list_roots(request).await,
            "getFrontmost" => self.cmd_get_frontmost(request).await,
            "focusWindow" => {
                let blocklist = parse_blocklist(request);
                let pid = optional_int_arg(request, "pid").map(|v| v as i32);
                if let Some(p) = pid {
                    check_target_allowed(p, None, None, blocklist.as_ref())?;
                }
                let adapter = self.active_adapter(request).await?;
                let wid = optional_int_arg(request, "windowId");
                let wref = optional_string_arg(request, "windowRef")
                    .or_else(|| optional_string_arg(request, "rootRef"));
                adapter.focus_window(wid, wref.as_deref(), pid).await
            }
            "restoreUserFocus" => {
                let pid = int_arg(request, "pid")? as i32;
                let wid = optional_int_arg(request, "windowId");
                let wref = optional_string_arg(request, "windowRef");
                let title = optional_string_arg(request, "windowTitle");
                let expected = optional_int_arg(request, "expectedFrontmostPid").map(|v| v as i32);
                let adapter = self.active_adapter(request).await?;
                adapter
                    .restore_user_focus(pid, wid, wref.as_deref(), title.as_deref(), expected)
                    .await
            }
            "setWindowFrame" => {
                let blocklist = parse_blocklist(request);
                let pid = int_arg(request, "pid")? as i32;
                check_target_allowed(pid, None, None, blocklist.as_ref())?;
                let wid = int_arg(request, "windowId")?;
                let x = int_arg(request, "x")? as i32;
                let y = int_arg(request, "y")? as i32;
                let w = int_arg(request, "w")? as i32;
                let h = int_arg(request, "h")? as i32;
                let adapter = self.active_adapter(request).await?;
                adapter.set_window_frame(wid, x, y, w, h).await
            }
            "look" => self.cmd_look(request, session).await,
            "act" => {
                let deadline = Self::request_deadline(request, None, received_at)?;
                let req_ids: Vec<String> = optional_string_arg(request, "requestId")
                    .into_iter()
                    .collect();
                let handle = self
                    .sessions
                    .register_request(req_ids, deadline, session)
                    .await?;
                let target_pid = optional_int_arg(request, "pid")
                    .map(|v| v as i32)
                    .unwrap_or(0);
                let lock_owner = format!("req:{}", uuid::Uuid::new_v4().simple());
                if target_pid > 0 {
                    if let Err(err) = self
                        .sessions
                        .acquire_target_lock(target_pid, &lock_owner, deadline)
                        .await
                    {
                        self.sessions.finish_request(&handle, None).await;
                        return Err(err);
                    }
                }
                let res = self.execute_single_act(request, session, &handle).await;
                if target_pid > 0 {
                    self.sessions
                        .release_target_lock(target_pid, &lock_owner)
                        .await;
                }
                match &res {
                    Err(e) if e.code == "cancelled" => {
                        self.sessions
                            .finish_request(
                                &handle,
                                Some(("stopped", Some(0), e.effect_possible.unwrap_or(false))),
                            )
                            .await;
                    }
                    _ => self.sessions.finish_request(&handle, None).await,
                }
                res
            }
            "actBatch" => {
                let raw_actions = request
                    .get("actions")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        BridgeError::new("invalid_args", "actBatch requires actions array")
                    })?;
                let action_objs: Vec<&Map<String, Value>> =
                    raw_actions.iter().filter_map(Value::as_object).collect();
                let deadline = Self::request_deadline(request, Some(&action_objs), received_at)?;
                let mut req_ids: Vec<String> = optional_string_arg(request, "requestId")
                    .into_iter()
                    .collect();
                for a in &action_objs {
                    if let Some(rid) = optional_string_arg(a, "requestId") {
                        req_ids.push(rid);
                    }
                }
                let handle = self
                    .sessions
                    .register_request(req_ids, deadline, session)
                    .await?;
                let target_pid = action_objs
                    .first()
                    .and_then(|a| optional_int_arg(a, "pid"))
                    .map(|v| v as i32)
                    .unwrap_or(0);
                let lock_owner = format!("batch:{}", uuid::Uuid::new_v4().simple());
                if target_pid > 0 {
                    if let Err(err) = self
                        .sessions
                        .acquire_target_lock(target_pid, &lock_owner, deadline)
                        .await
                    {
                        self.sessions.finish_request(&handle, None).await;
                        return Err(err);
                    }
                }
                let mut steps = Vec::new();
                let mut stopped_at: Option<usize> = None;
                let mut overall = "worked";
                for (idx, step) in action_objs.iter().enumerate() {
                    let mut merged = (*step).clone();
                    if !merged.contains_key("appBlocklist") {
                        if let Some(bl) = request.get("appBlocklist") {
                            merged.insert("appBlocklist".to_string(), bl.clone());
                        }
                    }
                    match self.execute_single_act(&merged, session, &handle).await {
                        Ok(step_res) => {
                            let step_outcome = step_res
                                .get("outcome")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            if step_outcome == "didnt" {
                                overall = "didnt";
                                stopped_at = Some(idx);
                                steps.push(step_res);
                                break;
                            }
                            if step_outcome == "unknown" && overall == "worked" {
                                overall = "unknown";
                            }
                            steps.push(step_res);
                        }
                        Err(err) => {
                            if target_pid > 0 {
                                self.sessions
                                    .release_target_lock(target_pid, &lock_owner)
                                    .await;
                            }
                            self.sessions
                                .finish_request(
                                    &handle,
                                    if err.code == "cancelled" {
                                        Some((
                                            "stopped",
                                            Some(idx),
                                            err.effect_possible.unwrap_or(false),
                                        ))
                                    } else {
                                        None
                                    },
                                )
                                .await;
                            return Err(err);
                        }
                    }
                }
                if target_pid > 0 {
                    self.sessions
                        .release_target_lock(target_pid, &lock_owner)
                        .await;
                }
                self.sessions.finish_request(&handle, None).await;
                Ok(json!({
                    "outcome": overall,
                    "performed": {
                        "transaction": true,
                        "actionCount": steps.len(),
                    },
                    "steps": steps,
                    "stoppedAt": stopped_at,
                }))
            }
            "axReadText" | "atspiReadText" => {
                let blocklist = parse_blocklist(request);
                let look_id = string_arg(request, "lookId")?;
                let element_ref = string_arg(request, "elementRef")?;
                let offset = optional_int_arg(request, "offset").unwrap_or(0).max(0) as usize;
                let limit = optional_int_arg(request, "limit")
                    .unwrap_or(4096)
                    .clamp(1, 65536) as usize;
                let look = self.sessions.get_look(&look_id, session).await?;
                check_target_allowed(
                    look.window.pid,
                    Some(&look.window.app_name),
                    look.window.bundle_id.as_deref(),
                    blocklist.as_ref(),
                )?;
                let el = look.elements.get(&element_ref).ok_or_else(|| {
                    BridgeError::new(
                        "stale_ref",
                        format!("Element ref '{element_ref}' not found in look."),
                    )
                })?;
                let atspi_bus = self.active_atspi_bus(request).await?;
                atspi_read_text(atspi_bus.as_deref(), el, offset, limit).await
            }
            "axWaitFor" | "atspiWaitFor" => {
                let blocklist = parse_blocklist(request);
                let window = if let Some(lid) = optional_string_arg(request, "lookId") {
                    self.sessions.get_look(&lid, session).await?.window
                } else {
                    self.resolve_target_window(request).await?
                };
                check_target_allowed(
                    window.pid,
                    Some(&window.app_name),
                    window.bundle_id.as_deref(),
                    blocklist.as_ref(),
                )?;
                let atspi_bus = self.active_atspi_bus(request).await?;
                atspi_wait_for(
                    atspi_bus.as_deref(),
                    &window,
                    optional_string_arg(request, "text").as_deref(),
                    optional_string_arg(request, "role").as_deref(),
                    optional_string_arg(request, "value").as_deref(),
                    request
                        .get("gone")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    optional_int_arg(request, "timeoutMs")
                        .unwrap_or(10_000)
                        .max(100) as u64,
                )
                .await
            }
            "agentCursorState" => Ok(self.overlay.diagnostics().await),
            "getMousePosition" => {
                Ok(json!({ "available": false, "reason": "pointer_unreadable_on_wayland" }))
            }
            _ => Err(BridgeError::new(
                "unknown_command",
                format!("Unknown command '{cmd}'"),
            )),
        }
    }
}

fn default_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("PI_CU_SOCKET_PATH") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(runtime)
        .join("choco-pi-computer-use")
        .join("bridge.sock")
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "gnome-extension" {
        let op = args.get(2).map(String::as_str).unwrap_or("status");
        match manage_gnome_extension(op).await {
            Ok(val) => {
                println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
                return;
            }
            Err(err) => {
                eprintln!("{}: {}", err.code, err.message);
                std::process::exit(1);
            }
        }
    }
    if args.len() >= 2 && args[1] == "self-check" {
        let bridge = LinuxBridge::new().await;
        let diag = bridge.cmd_diagnostics().await;
        let (vp, vk) = probe_wlr_virtual_input(None);
        let mut out = diag;
        out["wlrVirtualPointer"] = Value::Bool(vp);
        out["wlrVirtualKeyboard"] = Value::Bool(vk);
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return;
    }

    let mut socket_path = default_socket_path();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--socket" && i + 1 < args.len() {
            socket_path = PathBuf::from(&args[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }

    let bridge = Arc::new(LinuxBridge::new().await);
    if let Err(err) = run_uds_server(&socket_path, bridge).await {
        eprintln!("linux-bridge error: {err}");
        std::process::exit(1);
    }
}
