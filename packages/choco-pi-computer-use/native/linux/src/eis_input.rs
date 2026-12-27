use crate::protocol::BridgeError;
use futures_util::StreamExt;
use reis::ei;
use reis::event::{Device, EiEvent};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone)]
pub struct EisRegionInfo {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub mapping_id: Option<String>,
}

struct EisDevices {
    pointer_abs: Option<Device>,
    keyboard: Option<Device>,
    text_device: Option<Device>,
    regions: Vec<EisRegionInfo>,
}

pub struct EisClient {
    connection: reis::event::Connection,
    devices: Arc<Mutex<EisDevices>>,
    serial: Arc<AtomicU32>,
    sequence: AtomicU32,
    has_ei_text: Arc<AtomicBool>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
}

impl EisClient {
    pub async fn connect_from_fd(fd: OwnedFd) -> Result<Self, String> {
        let stream = StdUnixStream::from(fd);
        stream
            .set_nonblocking(true)
            .map_err(|e| format!("eis set_nonblocking: {e}"))?;

        let devices = Arc::new(Mutex::new(EisDevices {
            pointer_abs: None,
            keyboard: None,
            text_device: None,
            regions: Vec::new(),
        }));
        let serial = Arc::new(AtomicU32::new(0));
        let has_ei_text = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let (ready_tx, ready_rx) =
            tokio::sync::oneshot::channel::<Result<reis::event::Connection, String>>();

        let dev_clone = Arc::clone(&devices);
        let serial_clone = Arc::clone(&serial);
        let text_clone = Arc::clone(&has_ei_text);

        let reader_thread = std::thread::Builder::new()
            .name("choco-pi-eis".to_string())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready_tx.send(Err("eis runtime build failed".to_string()));
                    return;
                };
                rt.block_on(async move {
                    let context = match ei::Context::new(stream) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("eis context: {e}")));
                            return;
                        }
                    };
                    let (connection, mut events) = match context
                        .handshake_tokio(
                            "choco-pi-computer-use",
                            ei::handshake::ContextType::Sender,
                        )
                        .await
                    {
                        Ok(pair) => pair,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("eis handshake: {e}")));
                            return;
                        }
                    };
                    let conn_clone = connection.clone();
                    if ready_tx.send(Ok(connection)).is_err() {
                        return;
                    }
                    loop {
                        tokio::select! {
                            _ = shutdown_rx.changed() => {
                                if *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            next_ev = events.next() => {
                                let Some(Ok(ev)) = next_ev else {
                                    break;
                                };
                                match ev {
                                    EiEvent::SeatAdded(seat_ev) => {
                                        let seat = seat_ev.seat;
                                        use reis::event::DeviceCapability;
                                        let caps = DeviceCapability::Pointer
                                            | DeviceCapability::PointerAbsolute
                                            | DeviceCapability::Keyboard
                                            | DeviceCapability::Button
                                            | DeviceCapability::Scroll
                                            | DeviceCapability::Text;
                                        seat.bind_capabilities(caps);
                                        let _ = conn_clone.flush();
                                    }
                                    EiEvent::DeviceAdded(dev_ev) => {
                                        let dev = dev_ev.device;
                                        let mut guard = dev_clone.lock().await;
                                        if dev.interface::<ei::PointerAbsolute>().is_some() {
                                            guard.regions = dev
                                                .regions()
                                                .iter()
                                                .map(|r| EisRegionInfo {
                                                    x: r.x,
                                                    y: r.y,
                                                    width: r.width,
                                                    height: r.height,
                                                    scale: r.scale,
                                                    mapping_id: r.mapping_id.clone(),
                                                })
                                                .collect();
                                            guard.pointer_abs = Some(dev.clone());
                                        }
                                        if dev.interface::<ei::Keyboard>().is_some() {
                                            guard.keyboard = Some(dev.clone());
                                        }
                                        if dev.interface::<ei::Text>().is_some() {
                                            text_clone.store(true, Ordering::SeqCst);
                                            guard.text_device = Some(dev);
                                        }
                                    }
                                    EiEvent::DeviceResumed(resumed) => {
                                        serial_clone.store(resumed.serial, Ordering::SeqCst);
                                    }
                                    EiEvent::DevicePaused(paused) => {
                                        serial_clone.store(paused.serial, Ordering::SeqCst);
                                    }
                                    EiEvent::DeviceRemoved(removed) => {
                                        let mut guard = dev_clone.lock().await;
                                        if guard.pointer_abs.as_ref() == Some(&removed.device) {
                                            guard.pointer_abs = None;
                                        }
                                        if guard.keyboard.as_ref() == Some(&removed.device) {
                                            guard.keyboard = None;
                                        }
                                        if guard.text_device.as_ref() == Some(&removed.device) {
                                            guard.text_device = None;
                                        }
                                    }
                                    EiEvent::Disconnected(_) => break,
                                    _ => {}
                                }
                            }
                        }
                    }
                });
            })
            .map_err(|e| format!("eis thread spawn: {e}"))?;

        let connection = ready_rx
            .await
            .map_err(|_| "eis handshake channel closed".to_string())??;

        let wait_until = tokio::time::Instant::now() + Duration::from_millis(800);
        while tokio::time::Instant::now() < wait_until {
            let ready = {
                let guard = devices.lock().await;
                guard.pointer_abs.is_some() && guard.keyboard.is_some()
            };
            if ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        Ok(Self {
            connection,
            devices,
            serial,
            sequence: AtomicU32::new(1),
            has_ei_text,
            shutdown_tx,
            reader_thread: Some(reader_thread),
        })
    }

    pub fn supports_ei_text(&self) -> bool {
        self.has_ei_text.load(Ordering::SeqCst)
    }

    pub fn connected(&self) -> bool {
        !self.shutdown_tx.is_closed()
    }

    pub async fn has_pointer(&self) -> bool {
        self.connected() && self.devices.lock().await.pointer_abs.is_some()
    }

    pub async fn has_keyboard(&self) -> bool {
        self.connected() && self.devices.lock().await.keyboard.is_some()
    }

    fn timestamp_us() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as u64)
    }

    fn map_point(
        &self,
        regions: &[EisRegionInfo],
        mapping_id: Option<&str>,
        x: f64,
        y: f64,
    ) -> (f32, f32) {
        if let Some(mid) = mapping_id {
            if let Some(region) = regions
                .iter()
                .find(|r| r.mapping_id.as_deref() == Some(mid))
            {
                let scale = if region.scale > 0.0 {
                    f64::from(region.scale)
                } else {
                    1.0
                };
                let max_x = if region.width > 0 {
                    f64::from(region.width)
                } else {
                    f64::MAX
                };
                let max_y = if region.height > 0 {
                    f64::from(region.height)
                } else {
                    f64::MAX
                };
                let local_x = (x * scale).clamp(0.0, max_x);
                let local_y = (y * scale).clamp(0.0, max_y);
                let rx = f64::from(region.x) + local_x;
                let ry = f64::from(region.y) + local_y;
                return (rx as f32, ry as f32);
            }
        }
        (x as f32, y as f32)
    }

    pub async fn move_absolute(
        &self,
        mapping_id: Option<&str>,
        x: f64,
        y: f64,
    ) -> Result<(), BridgeError> {
        let guard = self.devices.lock().await;
        let Some(dev) = guard.pointer_abs.as_ref() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "EIS server did not advertise an absolute pointer device.",
            ));
        };
        let Some(ptr) = dev.interface::<ei::PointerAbsolute>() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing ei_pointer_absolute.",
            ));
        };
        let (mx, my) = self.map_point(&guard.regions, mapping_id, x, y);
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        dev.device().start_emulating(ser, seq);
        ptr.motion_absolute(mx, my);
        dev.device().frame(ser, Self::timestamp_us());
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(())
    }

    pub async fn click_absolute(
        &self,
        mapping_id: Option<&str>,
        x: f64,
        y: f64,
        button: u32,
        click_count: u32,
        on_event: &(dyn Fn() + Send + Sync),
    ) -> Result<(), BridgeError> {
        let guard = self.devices.lock().await;
        let Some(dev) = guard.pointer_abs.as_ref() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing EIS pointer device.",
            ));
        };
        let Some(ptr) = dev.interface::<ei::PointerAbsolute>() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing ei_pointer_absolute.",
            ));
        };
        let Some(btn) = dev.interface::<ei::Button>() else {
            return Err(BridgeError::new("eis_no_button", "Missing ei_button."));
        };
        let (mx, my) = self.map_point(&guard.regions, mapping_id, x, y);
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        dev.device().start_emulating(ser, seq);
        ptr.motion_absolute(mx, my);
        dev.device().frame(ser, Self::timestamp_us());
        for _ in 0..click_count.max(1) {
            btn.button(button, ei::button::ButtonState::Press);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
            btn.button(button, ei::button::ButtonState::Released);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
        }
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(())
    }

    pub async fn scroll_at(
        &self,
        mapping_id: Option<&str>,
        x: f64,
        y: f64,
        scroll_x: f64,
        scroll_y: f64,
        on_event: &(dyn Fn() + Send + Sync),
    ) -> Result<(), BridgeError> {
        let guard = self.devices.lock().await;
        let Some(dev) = guard.pointer_abs.as_ref() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing EIS pointer device.",
            ));
        };
        let Some(ptr) = dev.interface::<ei::PointerAbsolute>() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing ei_pointer_absolute.",
            ));
        };
        let Some(scroll) = dev.interface::<ei::Scroll>() else {
            return Err(BridgeError::new("eis_no_scroll", "Missing ei_scroll."));
        };
        let (mx, my) = self.map_point(&guard.regions, mapping_id, x, y);
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        dev.device().start_emulating(ser, seq);
        ptr.motion_absolute(mx, my);
        dev.device().frame(ser, Self::timestamp_us());
        scroll.scroll(scroll_x as f32, scroll_y as f32);
        dev.device().frame(ser, Self::timestamp_us());
        on_event();
        scroll.scroll_stop(1, 1, 0);
        dev.device().frame(ser, Self::timestamp_us());
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(())
    }

    pub async fn drag_path(
        &self,
        mapping_id: Option<&str>,
        path: &[(f64, f64)],
        button: u32,
        on_event: &(dyn Fn() + Send + Sync),
    ) -> Result<(), BridgeError> {
        if path.len() < 2 {
            return Err(BridgeError::new(
                "invalid_args",
                "drag requires at least 2 points",
            ));
        }
        let guard = self.devices.lock().await;
        let Some(dev) = guard.pointer_abs.as_ref() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing EIS pointer device.",
            ));
        };
        let Some(ptr) = dev.interface::<ei::PointerAbsolute>() else {
            return Err(BridgeError::new(
                "eis_no_pointer",
                "Missing ei_pointer_absolute.",
            ));
        };
        let Some(btn) = dev.interface::<ei::Button>() else {
            return Err(BridgeError::new("eis_no_button", "Missing ei_button."));
        };
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        let (sx, sy) = self.map_point(&guard.regions, mapping_id, path[0].0, path[0].1);
        dev.device().start_emulating(ser, seq);
        ptr.motion_absolute(sx, sy);
        dev.device().frame(ser, Self::timestamp_us());
        btn.button(button, ei::button::ButtonState::Press);
        dev.device().frame(ser, Self::timestamp_us());
        on_event();
        for &(px, py) in &path[1..] {
            let (mx, my) = self.map_point(&guard.regions, mapping_id, px, py);
            ptr.motion_absolute(mx, my);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
        }
        btn.button(button, ei::button::ButtonState::Released);
        dev.device().frame(ser, Self::timestamp_us());
        on_event();
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(())
    }

    pub async fn send_utf8_text(
        &self,
        text: &str,
        on_event: &(dyn Fn() + Send + Sync),
    ) -> Result<bool, BridgeError> {
        let guard = self.devices.lock().await;
        let Some(dev) = guard.text_device.as_ref() else {
            return Ok(false);
        };
        let Some(text_iface) = dev.interface::<ei::Text>() else {
            return Ok(false);
        };
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        dev.device().start_emulating(ser, seq);
        text_iface.utf8(text);
        dev.device().frame(ser, Self::timestamp_us());
        on_event();
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(true)
    }

    pub async fn send_keycode_chord(
        &self,
        modifiers: &[u32],
        keys: &[u32],
        on_event: &(dyn Fn() + Send + Sync),
    ) -> Result<(), BridgeError> {
        let guard = self.devices.lock().await;
        let Some(dev) = guard.keyboard.as_ref() else {
            return Err(BridgeError::new(
                "eis_no_keyboard",
                "EIS server did not advertise a keyboard device.",
            ));
        };
        let Some(kbd) = dev.interface::<ei::Keyboard>() else {
            return Err(BridgeError::new("eis_no_keyboard", "Missing ei_keyboard."));
        };
        let ser = self.serial.load(Ordering::SeqCst);
        let seq = self.sequence.fetch_add(1, Ordering::SeqCst);
        dev.device().start_emulating(ser, seq);
        for &m in modifiers {
            kbd.key(m, ei::keyboard::KeyState::Press);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
        }
        for &k in keys {
            kbd.key(k, ei::keyboard::KeyState::Press);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
            kbd.key(k, ei::keyboard::KeyState::Released);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
        }
        for &m in modifiers.iter().rev() {
            kbd.key(m, ei::keyboard::KeyState::Released);
            dev.device().frame(ser, Self::timestamp_us());
            on_event();
        }
        dev.device().stop_emulating(ser);
        self.connection
            .flush()
            .map_err(|e| BridgeError::new("eis_flush_failed", e.to_string()))?;
        Ok(())
    }
}

impl Drop for EisClient {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

pub fn mouse_button_code(name: Option<&str>) -> u32 {
    match name {
        Some("right") => BTN_RIGHT,
        Some("middle") => BTN_MIDDLE,
        _ => BTN_LEFT,
    }
}

pub fn evdev_keycode_for_char(ch: char) -> Option<(bool, u32)> {
    match ch {
        'a'..='z' => Some((false, letter_keycode(ch))),
        'A'..='Z' => Some((true, letter_keycode(ch.to_ascii_lowercase()))),
        '1' => Some((false, 2)),
        '2' => Some((false, 3)),
        '3' => Some((false, 4)),
        '4' => Some((false, 5)),
        '5' => Some((false, 6)),
        '6' => Some((false, 7)),
        '7' => Some((false, 8)),
        '8' => Some((false, 9)),
        '9' => Some((false, 10)),
        '0' => Some((false, 11)),
        '!' => Some((true, 2)),
        '@' => Some((true, 3)),
        '#' => Some((true, 4)),
        '$' => Some((true, 5)),
        '%' => Some((true, 6)),
        '^' => Some((true, 7)),
        '&' => Some((true, 8)),
        '*' => Some((true, 9)),
        '(' => Some((true, 10)),
        ')' => Some((true, 11)),
        '-' => Some((false, 12)),
        '_' => Some((true, 12)),
        '=' => Some((false, 13)),
        '+' => Some((true, 13)),
        '[' => Some((false, 26)),
        '{' => Some((true, 26)),
        ']' => Some((false, 27)),
        '}' => Some((true, 27)),
        ';' => Some((false, 39)),
        ':' => Some((true, 39)),
        '\'' => Some((false, 40)),
        '"' => Some((true, 40)),
        '`' => Some((false, 41)),
        '~' => Some((true, 41)),
        '\\' => Some((false, 43)),
        '|' => Some((true, 43)),
        ',' => Some((false, 51)),
        '<' => Some((true, 51)),
        '.' => Some((false, 52)),
        '>' => Some((true, 52)),
        '/' => Some((false, 53)),
        '?' => Some((true, 53)),
        ' ' => Some((false, 57)),
        '\n' | '\r' => Some((false, 28)),
        '\t' => Some((false, 15)),
        _ => None,
    }
}

fn letter_keycode(ch: char) -> u32 {
    match ch {
        'q' => 16,
        'w' => 17,
        'e' => 18,
        'r' => 19,
        't' => 20,
        'y' => 21,
        'u' => 22,
        'i' => 23,
        'o' => 24,
        'p' => 25,
        'a' => 30,
        's' => 31,
        'd' => 32,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        'z' => 44,
        'x' => 45,
        'c' => 46,
        'v' => 47,
        'b' => 48,
        'n' => 49,
        'm' => 50,
        _ => 57,
    }
}

pub fn evdev_keycode_for_named_key(name: &str) -> Option<(bool, u32)> {
    let lower = name.trim().to_ascii_lowercase();
    let code = match lower.as_str() {
        "shift" | "lshift" => return Some((true, 42)),
        "ctrl" | "control" | "lctrl" => return Some((true, 29)),
        "alt" | "option" | "lalt" => return Some((true, 56)),
        "meta" | "super" | "cmd" | "command" | "lmeta" => return Some((true, 125)),
        "enter" | "return" => 28,
        "escape" | "esc" => 1,
        "backspace" => 14,
        "tab" => 15,
        "space" => 57,
        "delete" | "del" => 111,
        "home" => 102,
        "end" => 107,
        "pageup" => 104,
        "pagedown" => 109,
        "arrowup" | "up" => 103,
        "arrowdown" | "down" => 108,
        "arrowleft" | "left" => 105,
        "arrowright" | "right" => 106,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        _ => {
            let mut chars = name.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return evdev_keycode_for_char(ch).map(|(_, kc)| (false, kc));
            }
            return None;
        }
    };
    Some((false, code))
}
