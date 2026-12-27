use crate::app_policy::self_attribution;
use crate::eis_input::EisClient;
use crate::pipewire_capture::{CapturedFrame, PipeWireBackend, PipeWireStreamHandle};
use crate::protocol::{BridgeError, HELPER_APP_ID};
use crate::sessions::SessionManager;
use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
use ashpd::desktop::remote_desktop::{DeviceType, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

const KILL_SWITCH_SHORTCUT_ID: &str = "choco-pi-stop";
const KILL_SWITCH_TRIGGER: &str = "<Super><Ctrl>Escape";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPortalToken {
    restore_token: String,
    persist_mode: u32,
}

#[derive(Debug, Clone)]
pub struct PortalStreamMeta {
    pub node_id: u32,
    pub mapping_id: Option<String>,
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    pub is_virtual: bool,
}

#[derive(Debug, Clone)]
pub struct PortalStatus {
    pub remote_desktop_available: bool,
    pub screencast_available: bool,
    pub capture_active: bool,
    pub eis_connected: bool,
    pub eis_pointer: bool,
    pub eis_keyboard: bool,
    pub ei_text: bool,
    pub persist_mode: u32,
    pub app_id: Option<String>,
    pub attribution_method: String,
    pub kill_switch_bound: bool,
    pub kill_switch_triggers: u64,
}

impl PortalStatus {
    pub fn input_active(&self) -> bool {
        self.eis_connected && self.eis_pointer && self.eis_keyboard
    }
}

struct ActivePortalSession {
    portal: Option<Session<RemoteDesktop>>,
    eis: Option<Arc<EisClient>>,
    pipewire: Option<Arc<dyn PipeWireBackend>>,
    stream: Option<PortalStreamMeta>,
    persist_mode: u32,
    kill_switch_task: Option<tokio::task::JoinHandle<()>>,
}

impl ActivePortalSession {
    fn capture_active(&self) -> bool {
        self.stream.is_some() && self.pipewire.as_ref().is_some_and(|pw| pw.connected())
    }

    async fn ready_for(&self, virtual_output: bool) -> bool {
        if !self.capture_active()
            || self
                .stream
                .as_ref()
                .is_none_or(|stream| stream.is_virtual != virtual_output)
        {
            return false;
        }
        let Some(eis) = self.eis.as_ref() else {
            return false;
        };
        eis.has_pointer().await && eis.has_keyboard().await
    }
}

pub struct PortalManager {
    token_path: PathBuf,
    app_id: Option<String>,
    attribution_method: String,
    active: Mutex<Option<ActivePortalSession>>,
    registration: Mutex<()>,
    probed: Mutex<Option<(bool, bool)>>,
    kill_switch_bound: Arc<AtomicBool>,
    kill_switch_triggers: Arc<AtomicU64>,
}

impl PortalManager {
    pub fn new(token_path: PathBuf) -> Self {
        let (app_id, attribution_method) = self_attribution();
        Self {
            token_path,
            app_id,
            attribution_method,
            active: Mutex::new(None),
            registration: Mutex::new(()),
            probed: Mutex::new(None),
            kill_switch_bound: Arc::new(AtomicBool::new(false)),
            kill_switch_triggers: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn default_token_path() -> PathBuf {
        if let Ok(explicit) = std::env::var("CHOCO_PI_PORTAL_TOKEN_PATH") {
            if !explicit.trim().is_empty() {
                return PathBuf::from(explicit);
            }
        }
        let state_home = std::env::var("XDG_STATE_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
                PathBuf::from(home).join(".local").join("state")
            });
        state_home
            .join("choco-pi")
            .join("computer-use-portal-token.json")
    }

    pub async fn ensure_host_app_registered(&self) -> (Option<String>, String) {
        if let Some(ref app_id) = self.app_id {
            return (Some(app_id.clone()), self.attribution_method.clone());
        }
        if let Ok(app_id) = ashpd::AppID::try_from(HELPER_APP_ID) {
            if ashpd::register_host_app(app_id).await.is_ok() {
                return (Some(HELPER_APP_ID.to_string()), "host_registry".to_string());
            }
        }
        (None, "unattributed".to_string())
    }

    pub async fn probe_portals(&self) -> (bool, bool) {
        {
            let guard = self.probed.lock().await;
            if let Some(cached) = *guard {
                return cached;
            }
        }
        let rd = match RemoteDesktop::new().await {
            Ok(proxy) => proxy.available_device_types().await.is_ok(),
            Err(_) => false,
        };
        let sc = match Screencast::new().await {
            Ok(proxy) => proxy.available_source_types().await.is_ok(),
            Err(_) => false,
        };
        *self.probed.lock().await = Some((rd, sc));
        (rd, sc)
    }

    pub async fn status(&self) -> PortalStatus {
        let (rd, sc) = self.probe_portals().await;
        let (app_id, attribution_method) = self.ensure_host_app_registered().await;
        let guard = self.active.lock().await;
        let kill_switch_bound = self.kill_switch_bound.load(Ordering::SeqCst);
        let kill_switch_triggers = self.kill_switch_triggers.load(Ordering::SeqCst);
        match guard.as_ref() {
            Some(sess) => {
                let (eis_pointer, eis_keyboard) = match sess.eis.as_ref() {
                    Some(e) => (e.has_pointer().await, e.has_keyboard().await),
                    None => (false, false),
                };
                PortalStatus {
                    remote_desktop_available: rd,
                    screencast_available: sc,
                    capture_active: sess.capture_active(),
                    eis_connected: sess.eis.as_ref().is_some_and(|eis| eis.connected()),
                    eis_pointer,
                    eis_keyboard,
                    ei_text: sess.eis.as_ref().is_some_and(|e| e.supports_ei_text()),
                    persist_mode: sess.persist_mode,
                    app_id,
                    attribution_method,
                    kill_switch_bound,
                    kill_switch_triggers,
                }
            }
            None => PortalStatus {
                remote_desktop_available: rd,
                screencast_available: sc,
                capture_active: false,
                eis_connected: false,
                eis_pointer: false,
                eis_keyboard: false,
                ei_text: false,
                persist_mode: self.load_token().map_or(0, |t| t.persist_mode),
                app_id,
                attribution_method,
                kill_switch_bound,
                kill_switch_triggers,
            },
        }
    }

    pub fn has_saved_token(&self) -> bool {
        self.load_token().is_some()
    }

    fn load_token(&self) -> Option<StoredPortalToken> {
        let content = fs::read_to_string(&self.token_path).ok()?;
        let parsed: StoredPortalToken = serde_json::from_str(&content).ok()?;
        if parsed.restore_token.trim().is_empty() {
            return None;
        }
        Some(parsed)
    }

    fn save_token(&self, token: &str, persist_mode: u32) {
        if let Some(parent) = self.token_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let payload = StoredPortalToken {
            restore_token: token.to_string(),
            persist_mode,
        };
        let Ok(serialized) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        let tmp = self.token_path.with_extension("tmp");
        if fs::write(&tmp, serialized).is_ok() {
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            let _ = fs::rename(&tmp, &self.token_path);
        }
    }

    pub async fn close_session(&self) -> bool {
        let _registration = self.registration.lock().await;
        self.close_active().await
    }

    async fn close_active(&self) -> bool {
        let Some(session) = self.active.lock().await.take() else {
            return false;
        };
        if let Some(pw) = session.pipewire {
            pw.stop();
        }
        if let Some(task) = session.kill_switch_task {
            task.abort();
        }
        if let Some(portal) = session.portal {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), portal.close()).await;
        }
        self.kill_switch_bound.store(false, Ordering::SeqCst);
        true
    }

    pub async fn reset_session(&self) -> Value {
        let _registration = self.registration.lock().await;
        let had_active = self.close_active().await;
        let token_removed = fs::remove_file(&self.token_path).is_ok();
        *self.probed.lock().await = None;
        json!({
            "sessionClosed": had_active,
            "tokenRemoved": token_removed,
        })
    }

    fn spawn_kill_switch(
        &self,
        sessions: Arc<SessionManager>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if matches!(
            std::env::var("CHOCO_PI_DISABLE_GLOBAL_SHORTCUTS")
                .ok()
                .as_deref(),
            Some("1" | "true" | "TRUE")
        ) {
            return None;
        }
        let bound_flag = Arc::clone(&self.kill_switch_bound);
        let triggers = Arc::clone(&self.kill_switch_triggers);
        Some(tokio::spawn(async move {
            let Ok(gs) = GlobalShortcuts::new().await else {
                return;
            };
            let Ok(session) = gs.create_session(Default::default()).await else {
                return;
            };
            let already_bound = match gs.list_shortcuts(&session, Default::default()).await {
                Ok(req) => req
                    .response()
                    .map(|r| {
                        r.shortcuts()
                            .iter()
                            .any(|s| s.id() == KILL_SWITCH_SHORTCUT_ID)
                    })
                    .unwrap_or(false),
                Err(_) => false,
            };
            if !already_bound {
                let shortcut = NewShortcut::new(
                    KILL_SWITCH_SHORTCUT_ID,
                    "Stop active choco-pi computer-use actions",
                )
                .preferred_trigger(KILL_SWITCH_TRIGGER);
                if gs
                    .bind_shortcuts(&session, &[shortcut], None, Default::default())
                    .await
                    .and_then(|req| req.response())
                    .is_err()
                {
                    return;
                }
            }
            bound_flag.store(true, Ordering::SeqCst);
            let Ok(mut activated) = gs.receive_activated().await else {
                return;
            };
            while let Some(ev) = activated.next().await {
                if ev.shortcut_id() == KILL_SWITCH_SHORTCUT_ID {
                    triggers.fetch_add(1, Ordering::SeqCst);
                    let _ = sessions.cancel_all_active().await;
                }
            }
            bound_flag.store(false, Ordering::SeqCst);
        }))
    }

    pub async fn ensure_session(
        &self,
        virtual_output: bool,
        sessions: Arc<SessionManager>,
    ) -> Result<(), BridgeError> {
        let _registration = self.registration.lock().await;
        {
            let guard = self.active.lock().await;
            if let Some(current) = guard.as_ref() {
                if current.ready_for(virtual_output).await {
                    return Ok(());
                }
            }
        }
        self.close_active().await;
        let _ = self.ensure_host_app_registered().await;
        let rd = RemoteDesktop::new().await.map_err(|e| {
            BridgeError::new("portal_unavailable", format!("RemoteDesktop portal: {e}"))
        })?;
        let sc = Screencast::new().await.ok();
        let session = rd.create_session(Default::default()).await.map_err(|e| {
            BridgeError::new("portal_session_failed", format!("create_session: {e}"))
        })?;

        let saved = self.load_token();
        let mut chosen_persist: u32 = 2;
        let modes = [
            (2u32, PersistMode::ExplicitlyRevoked),
            (1u32, PersistMode::Application),
            (0u32, PersistMode::DoNot),
        ];

        let mut selected_ok = false;
        let mut last_err = String::new();
        for (mode_num, persist_mode) in modes {
            let mut opts = SelectDevicesOptions::default()
                .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                .set_persist_mode(persist_mode);
            if let Some(ref tok) = saved {
                opts = opts.set_restore_token(tok.restore_token.as_str());
            }
            match rd.select_devices(&session, opts).await {
                Ok(_) => {
                    chosen_persist = mode_num;
                    selected_ok = true;
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        if !selected_ok {
            return Err(BridgeError::new(
                "portal_select_devices_failed",
                format!("RemoteDesktop.SelectDevices failed: {last_err}"),
            ));
        }

        if let Some(ref screencast) = sc {
            let source_types = if virtual_output {
                SourceType::VIRTUAL
            } else {
                SourceType::MONITOR | SourceType::WINDOW
            };
            let sc_opts = SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::METADATA)
                .set_sources(source_types)
                .set_multiple(false);
            let _ = screencast.select_sources(&session, sc_opts).await;
        }

        let response = rd
            .start(&session, None, Default::default())
            .await
            .map_err(|e| {
                BridgeError::new("portal_start_failed", format!("RemoteDesktop.Start: {e}"))
            })?
            .response()
            .map_err(|e| {
                BridgeError::new(
                    "portal_denied",
                    format!("User denied or cancelled portal consent: {e}"),
                )
            })?;

        if let Some(new_token) = response.restore_token() {
            self.save_token(new_token, chosen_persist);
        }

        let eis_client = match rd.connect_to_eis(&session, Default::default()).await {
            Ok(fd) => EisClient::connect_from_fd(fd).await.ok().map(Arc::new),
            Err(_) => None,
        };

        let mut pw_handle: Option<Arc<dyn PipeWireBackend>> = None;
        let mut stream_meta: Option<PortalStreamMeta> = None;
        if let (Some(ref screencast), Some(stream)) = (sc, response.streams().first()) {
            let meta = PortalStreamMeta {
                node_id: stream.pipe_wire_node_id(),
                mapping_id: stream.mapping_id().map(ToOwned::to_owned),
                position: stream.position(),
                size: stream.size(),
                is_virtual: virtual_output || stream.source_type() == Some(SourceType::VIRTUAL),
            };
            if let Ok(pw_fd) = screencast
                .open_pipe_wire_remote(&session, Default::default())
                .await
            {
                if let Ok(handle) = PipeWireStreamHandle::start(pw_fd, meta.node_id) {
                    pw_handle = Some(Arc::new(handle));
                }
            }
            stream_meta = Some(meta);
        }

        let kill_switch_task = self.spawn_kill_switch(sessions);
        if let Some(handle) = &pw_handle {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            while !handle.connected() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
        *self.active.lock().await = Some(ActivePortalSession {
            portal: Some(session),
            eis: eis_client,
            pipewire: pw_handle,
            stream: stream_meta,
            persist_mode: chosen_persist,
            kill_switch_task,
        });
        Ok(())
    }

    pub async fn eis_client(&self) -> Option<Arc<EisClient>> {
        self.active
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.eis.clone())
    }

    pub async fn stream_meta(&self) -> Option<PortalStreamMeta> {
        self.active
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.stream.clone())
    }

    pub async fn latest_frame(&self) -> Option<CapturedFrame> {
        let pw = self
            .active
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.pipewire.clone())?;
        pw.latest_frame()
    }
}

pub fn open_de_permission_pane(kind: &str) -> Result<Value, BridgeError> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (cmd, args): (&str, Vec<&str>) = if desktop.contains("kde") || desktop.contains("plasma") {
        let module = match kind {
            "accessibility" => "kcm_accessibility",
            _ => "kcm_flatpak",
        };
        ("systemsettings", vec![module])
    } else if desktop.contains("gnome") {
        let panel = match kind {
            "accessibility" => "universal-access",
            _ => "privacy",
        };
        ("gnome-control-center", vec![panel])
    } else {
        return Ok(json!({
            "opened": false,
            "reason": "no_standard_settings_gui",
            "hint": "Use `flatpak permission-show dev.choco-pi.computer-use` or `/computer-use portal reset`.",
        }));
    };
    let opened = std::process::Command::new(cmd)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok();
    Ok(json!({
        "opened": opened,
        "command": format!("{cmd} {}", args.join(" ")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn closing_a_session_preserves_the_restore_token_until_reset() {
        let dir = std::env::temp_dir().join(format!("cu-{}", Uuid::new_v4().simple()));
        let portal = PortalManager::new(dir.join("token.json"));
        portal.save_token("fixture", 2);
        assert!(portal.has_saved_token());
        *portal.active.lock().await = Some(ActivePortalSession {
            portal: None,
            eis: None,
            pipewire: None,
            stream: None,
            persist_mode: 2,
            kill_switch_task: None,
        });
        assert!(portal.close_session().await);
        assert!(!portal.close_session().await);
        assert_eq!(portal.load_token().unwrap().restore_token, "fixture");
        let result = portal.reset_session().await;
        assert_eq!(result["tokenRemoved"], true);
        assert!(!portal.has_saved_token());
        fs::remove_dir(dir).unwrap();
    }
}
