use crate::compositor::kde::KdeAdapter;
use crate::compositor::wlroots::WlrootsAdapter;
use crate::compositor::CompositorAdapter;
use crate::eis_input::EisClient;
use crate::protocol::BridgeError;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualCompositorBackend {
    Kwin,
    Mutter,
    Sway,
}

impl VirtualCompositorBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Kwin => "kwin",
            Self::Mutter => "mutter",
            Self::Sway => "sway",
        }
    }
}

type EisDbusGuard = (zbus::Connection, i32);

pub struct ActiveVirtualSession {
    pub mode: String,
    pub backend: VirtualCompositorBackend,
    pub wayland_display: String,
    pub dbus_address: String,
    pub atspi_address: Option<String>,
    pub adapter: Arc<dyn CompositorAdapter>,
    pub eis: Option<Arc<EisClient>>,
    _eis_dbus_guard: Option<EisDbusGuard>,
    resources: SessionResources,
}

impl ActiveVirtualSession {
    fn status(&self) -> Value {
        json!({
            "active": true,
            "mode": self.mode,
            "compositor": self.backend.as_str(),
            "waylandDisplay": self.wayland_display,
            "dbusAddress": self.dbus_address,
            "atspiAddress": self.atspi_address,
            "eisConnected": self.eis.is_some(),
        })
    }
}

struct SessionResources {
    directory: PathBuf,
    children: Vec<Child>,
}

fn start_error(error: std::io::Error) -> BridgeError {
    BridgeError::new("virtual_session_failed", error.to_string())
}

impl SessionResources {
    fn create() -> Result<Self, BridgeError> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| Path::new(dir).is_absolute())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let directory = runtime.join(format!("choco-pi-virt-{}", uuid::Uuid::new_v4().simple()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(start_error)?;
        Ok(Self {
            directory,
            children: Vec::new(),
        })
    }

    fn spawn(&mut self, command: &mut Command) -> Result<&mut Child, BridgeError> {
        let child = command
            .env("XDG_RUNTIME_DIR", &self.directory)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| {
                BridgeError::new(
                    "virtual_session_failed",
                    format!(
                        "spawn {}: {err}",
                        command.as_std().get_program().to_string_lossy()
                    ),
                )
            })?;
        self.children.push(child);
        Ok(self.children.last_mut().expect("a child was just added"))
    }

    fn signal(&self, signal: Signal) {
        for pid in self.children.iter().rev().filter_map(Child::id) {
            let _ = killpg(Pid::from_raw(pid as i32), signal);
        }
    }

    async fn stop(&mut self) {
        self.signal(Signal::SIGTERM);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        for child in self.children.iter_mut().rev() {
            if tokio::time::timeout_at(deadline, child.wait())
                .await
                .is_err()
            {
                if let Some(pid) = child.id() {
                    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
                }
                let _ = child.kill().await;
            }
        }
    }

    fn configure_kwin(&self, command: &mut Command) -> Result<(), BridgeError> {
        let data = self.directory.join("data");
        let apps = data.join("applications");
        fs::create_dir_all(&apps).map_err(start_error)?;
        let helper = std::env::current_exe().map_err(start_error)?;
        let executable = helper
            .to_str()
            .filter(|path| !path.contains(['\n', '\r', '"', '\\']))
            .ok_or_else(|| {
                BridgeError::new(
                    "virtual_session_failed",
                    "Unsupported helper path for KWin capture.",
                )
            })?;
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=choco-pi Virtual Display\nExec=\"{}\" serve\nNoDisplay=true\nX-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n",
            executable
        );
        fs::write(apps.join("dev.choco-pi.computer-use.desktop"), desktop).map_err(start_error)?;
        command
            .env("XDG_DATA_HOME", data)
            .env("XDG_CACHE_HOME", self.directory.join("cache"))
            .env("XDG_CONFIG_HOME", self.directory.join("config"));
        Ok(())
    }
}

impl Drop for SessionResources {
    fn drop(&mut self) {
        self.signal(Signal::SIGKILL);
        let _ = fs::remove_dir_all(&self.directory);
    }
}

pub struct VirtualSessionManager {
    active: Mutex<Option<ActiveVirtualSession>>,
}

impl Default for VirtualSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualSessionManager {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }

    fn command_exists(name: &str) -> bool {
        let Ok(path_env) = std::env::var("PATH") else {
            return false;
        };
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return true;
            }
        }
        false
    }

    fn resolve_backend(requested: &str) -> Result<VirtualCompositorBackend, BridgeError> {
        match requested {
            "kwin" => {
                if Self::command_exists("kwin_wayland") {
                    Ok(VirtualCompositorBackend::Kwin)
                } else {
                    Err(BridgeError::new(
                        "virtual_compositor_missing",
                        "Requested virtual_compositor 'kwin' requires kwin_wayland.",
                    ))
                }
            }
            "mutter" => {
                if Self::command_exists("mutter") {
                    Ok(VirtualCompositorBackend::Mutter)
                } else {
                    Err(BridgeError::new(
                        "virtual_compositor_missing",
                        "Requested virtual_compositor 'mutter' requires mutter.",
                    ))
                }
            }
            "sway" => {
                if Self::command_exists("sway") {
                    Ok(VirtualCompositorBackend::Sway)
                } else {
                    Err(BridgeError::new(
                        "virtual_compositor_missing",
                        "Requested virtual_compositor 'sway' requires sway.",
                    ))
                }
            }
            _ => {
                if Self::command_exists("kwin_wayland") {
                    Ok(VirtualCompositorBackend::Kwin)
                } else if Self::command_exists("mutter") {
                    Ok(VirtualCompositorBackend::Mutter)
                } else if Self::command_exists("sway") {
                    Ok(VirtualCompositorBackend::Sway)
                } else {
                    Err(BridgeError::new(
                        "virtual_compositor_missing",
                        "No supported virtual Wayland compositor found (checked kwin_wayland, mutter, sway).",
                    ))
                }
            }
        }
    }

    pub async fn start_compositor(&self, requested: &str) -> Result<Value, BridgeError> {
        let mut active = self.active.lock().await;
        if let Some(session) = active.as_ref() {
            return Ok(session.status());
        }
        let backend = Self::resolve_backend(requested)?;
        let mut resources = SessionResources::create()?;
        let scratch_dir = resources.directory.clone();
        let dbus_sock = scratch_dir.join("bus");
        let dbus_addr = format!("unix:path={}", dbus_sock.display());
        let mut dbus_cmd = Command::new("dbus-daemon");
        dbus_cmd
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                &format!("--address={dbus_addr}"),
                "--print-address=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let dbus_child = resources.spawn(&mut dbus_cmd)?;
        if let Some(stdout) = dbus_child.stdout.take() {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            if !matches!(tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line)).await, Ok(Ok(n)) if n > 0)
            {
                return Err(BridgeError::new(
                    "virtual_session_failed",
                    "Private D-Bus failed to start.",
                ));
            }
        }

        let socket_name = "wayland-0";
        let sway_sock = scratch_dir.join("sway-ipc.sock");

        let mut comp_cmd = match backend {
            VirtualCompositorBackend::Kwin => {
                let mut c = Command::new("kwin_wayland");
                resources.configure_kwin(&mut c)?;
                c.args([
                    "--virtual",
                    "--width",
                    "1440",
                    "--height",
                    "900",
                    "--socket",
                    socket_name,
                    "--no-lockscreen",
                    "--no-global-shortcuts",
                ]);
                c
            }
            VirtualCompositorBackend::Mutter => {
                let mut c = Command::new("mutter");
                c.args([
                    "--headless",
                    "--wayland",
                    "--wayland-display",
                    socket_name,
                    "--virtual-monitor",
                    "1440x900",
                ]);
                c
            }
            VirtualCompositorBackend::Sway => {
                let cfg_path = scratch_dir.join("sway.conf");
                let _ = fs::write(&cfg_path, "output HEADLESS-1 resolution 1440x900\n");
                let mut c = Command::new("sway");
                c.args(["-c", &cfg_path.to_string_lossy()]);
                c.env("WLR_BACKENDS", "headless");
                c.env("WLR_LIBINPUT_NO_DEVICES", "1");
                c.env("SWAYSOCK", &sway_sock);
                c
            }
        };
        comp_cmd
            .env("DBUS_SESSION_BUS_ADDRESS", &dbus_addr)
            .env("QT_QPA_PLATFORM", "wayland")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        resources.spawn(&mut comp_cmd)?;
        let mut wayland_path = scratch_dir.join(socket_name);
        let mut ready = false;
        for _ in 0..80 {
            if backend == VirtualCompositorBackend::Sway {
                if let Some(path) = fs::read_dir(&scratch_dir)
                    .map_err(start_error)?
                    .flatten()
                    .find(|entry| {
                        entry.file_name().to_string_lossy().starts_with("wayland-")
                            && entry.file_type().is_ok_and(|kind| kind.is_socket())
                    })
                {
                    wayland_path = path.path();
                }
            }
            if wayland_path
                .symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_socket())
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !ready {
            return Err(BridgeError::new(
                "virtual_session_timeout",
                "Virtual Wayland compositor did not create its socket in time.",
            ));
        }
        let wayland_display = wayland_path.to_string_lossy().into_owned();
        let atspi_address = Self::spawn_private_atspi(&dbus_addr, &mut resources).await?;

        let (adapter, eis, eis_dbus_guard): (
            Arc<dyn CompositorAdapter>,
            Option<Arc<EisClient>>,
            Option<EisDbusGuard>,
        ) = match backend {
            VirtualCompositorBackend::Kwin => {
                let kde = KdeAdapter::isolated_virtual(dbus_addr.clone());
                let mut eis_opt = None;
                let mut guard_opt = None;
                for _ in 0..20 {
                    if let Ok((fd, dbus_conn, cookie)) = kde.connect_kwin_eis().await {
                        if let Ok(client) = EisClient::connect_from_fd(fd).await {
                            eis_opt = Some(Arc::new(client));
                            guard_opt = Some((dbus_conn, cookie));
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                (Arc::new(kde), eis_opt, guard_opt)
            }
            VirtualCompositorBackend::Mutter => (
                Arc::new(WlrootsAdapter::isolated_sway(wayland_display.clone(), None)),
                None,
                None,
            ),
            VirtualCompositorBackend::Sway => (
                Arc::new(WlrootsAdapter::isolated_sway(
                    wayland_display.clone(),
                    Some(sway_sock.to_string_lossy().into_owned()),
                )),
                None,
                None,
            ),
        };

        let session = ActiveVirtualSession {
            mode: "virtual_compositor".to_string(),
            backend,
            wayland_display,
            dbus_address: dbus_addr,
            atspi_address,
            adapter,
            eis,
            _eis_dbus_guard: eis_dbus_guard,
            resources,
        };
        let status = session.status();
        *active = Some(session);
        Ok(status)
    }

    async fn spawn_private_atspi(
        dbus_addr: &str,
        resources: &mut SessionResources,
    ) -> Result<Option<String>, BridgeError> {
        let a11y_sock = resources.directory.join("atspi-bus");
        let a11y_addr = format!("unix:path={}", a11y_sock.display());
        let conf_candidates = [
            "/usr/share/defaults/at-spi2/accessibility.conf",
            "/etc/at-spi2/accessibility.conf",
        ];
        let mut cmd = Command::new("dbus-daemon");
        cmd.args(["--nofork", "--nopidfile"]);
        if let Some(conf) = conf_candidates.iter().find(|p| Path::new(p).is_file()) {
            cmd.arg(format!("--config-file={conf}"));
        } else {
            cmd.arg("--session");
        }
        cmd.arg(format!("--address={a11y_addr}"))
            .env("DBUS_SESSION_BUS_ADDRESS", dbus_addr)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        resources.spawn(&mut cmd)?;
        let mut ready = false;
        for _ in 0..30 {
            if a11y_sock.exists() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !ready {
            return Err(BridgeError::new(
                "virtual_session_failed",
                "Private AT-SPI bus failed to start.",
            ));
        }

        let registry_candidates = [
            "/usr/libexec/at-spi2-registryd",
            "/usr/lib/at-spi2-core/at-spi2-registryd",
            "/usr/lib/at-spi2-registryd",
        ];
        if let Some(bin) = registry_candidates.iter().find(|p| Path::new(p).is_file()) {
            let mut reg = Command::new(bin);
            reg.args(["--dbus-name=org.a11y.atspi.Registry"])
                .env("AT_SPI_BUS_ADDRESS", &a11y_addr)
                .env("DBUS_SESSION_BUS_ADDRESS", dbus_addr)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            resources.spawn(&mut reg)?;
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        Ok(Some(a11y_addr))
    }

    pub async fn stop(&self) -> Value {
        let stopped = {
            let mut guard = self.active.lock().await;
            if let Some(mut sess) = guard.take() {
                sess.resources.stop().await;
                true
            } else {
                false
            }
        };
        json!({ "stopped": stopped })
    }

    pub async fn active_adapter(&self) -> Option<Arc<dyn CompositorAdapter>> {
        self.active
            .lock()
            .await
            .as_ref()
            .map(|s| Arc::clone(&s.adapter))
    }

    pub async fn active_eis(&self) -> Option<Arc<EisClient>> {
        self.active
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.eis.clone())
    }

    pub async fn active_atspi_address(&self) -> Option<String> {
        self.active
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.atspi_address.clone())
    }

    pub async fn active_wayland_display(&self) -> Option<String> {
        self.active
            .lock()
            .await
            .as_ref()
            .map(|s| s.wayland_display.clone())
    }

    pub async fn status(&self) -> Value {
        let guard = self.active.lock().await;
        match guard.as_ref() {
            Some(sess) => sess.status(),
            None => json!({ "active": false }),
        }
    }
}
