use crate::protocol::BridgeError;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{SystemTime, UNIX_EPOCH};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

const MINIMAL_US_XKB_KEYMAP: &str = r#"xkb_keymap {
  xkb_keycodes "(unnamed)" {
    minimum = 8;
    maximum = 255;
    <ESC> = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB> = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <LALT> = 64; <SPCE> = 65; <LWIN> = 133;
    <UP> = 111; <DOWN> = 116; <LEFT> = 113; <RGHT> = 114;
    <DELE> = 119; <HOME> = 110; <END> = 115; <PGUP> = 112; <PGDN> = 117;
  };
  xkb_types "(unnamed)" {
    virtual_modifiers Alt, Super;
    type "TWO_LEVEL" {
      modifiers = Shift;
      map[Shift] = Level2;
      level_name[Level1] = "Base";
      level_name[Level2] = "Shift";
    };
  };
  xkb_compatibility "(unnamed)" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods); };
  };
  xkb_symbols "(unnamed)" {
    key <ESC> { [ Escape ] };
    key <AE01> { [ 1, exclam ] }; key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] }; key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] }; key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] }; key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] }; key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] }; key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] }; key <TAB> { [ Tab ] };
    key <AD01> { [ q, Q ] }; key <AD02> { [ w, W ] }; key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] }; key <AD05> { [ t, T ] }; key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] }; key <AD08> { [ i, I ] }; key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] }; key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] }; key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] }; key <AC02> { [ s, S ] }; key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] }; key <AC05> { [ g, G ] }; key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] }; key <AC08> { [ k, K ] }; key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] }; key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] }; key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] }; key <AB02> { [ x, X ] }; key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] }; key <AB05> { [ b, B ] }; key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] }; key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] }; key <AB10> { [ slash, question ] };
    key <LALT> { [ Alt_L ] }; key <SPCE> { [ space ] }; key <LWIN> { [ Super_L ] };
    key <UP> { [ Up ] }; key <DOWN> { [ Down ] }; key <LEFT> { [ Left ] };
    key <RGHT> { [ Right ] }; key <DELE> { [ Delete ] }; key <HOME> { [ Home ] };
    key <END> { [ End ] }; key <PGUP> { [ Prior ] }; key <PGDN> { [ Next ] };
    modifier_map Shift { <LFSH> };
    modifier_map Control { <LCTL> };
    modifier_map Mod1 { <LALT> };
    modifier_map Mod4 { <LWIN> };
  };
};
"#;

#[derive(Default)]
struct WlrInputState {
    seat: Option<wl_seat::WlSeat>,
    pointer_mgr: Option<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1>,
    keyboard_mgr: Option<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlrInputState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.pointer_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.keyboard_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlrInputState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, ()> for WlrInputState {
    fn event(
        _: &mut Self,
        _: &zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        _: zwlr_virtual_pointer_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1, ()> for WlrInputState {
    fn event(
        _: &mut Self,
        _: &zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
        _: zwlr_virtual_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, ()> for WlrInputState {
    fn event(
        _: &mut Self,
        _: &zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        _: zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1, ()> for WlrInputState {
    fn event(
        _: &mut Self,
        _: &zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        _: zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn timestamp_ms() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| (d.as_millis() & 0xFFFF_FFFF) as u32)
}

pub fn probe_wlr_virtual_input(wayland_display: Option<&str>) -> (bool, bool) {
    let conn = match connect_wayland(wayland_display) {
        Ok(c) => c,
        Err(_) => return (false, false),
    };
    let mut queue = conn.new_event_queue::<WlrInputState>();
    let qh = queue.handle();
    let mut state = WlrInputState::default();
    let _reg = conn.display().get_registry(&qh, ());
    let _ = queue.roundtrip(&mut state);
    (state.pointer_mgr.is_some(), state.keyboard_mgr.is_some())
}

fn connect_wayland(wayland_display: Option<&str>) -> Result<Connection, String> {
    if let Some(display) = wayland_display {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
        let sock_path = std::path::PathBuf::from(runtime_dir).join(display);
        let stream = std::os::unix::net::UnixStream::connect(&sock_path)
            .map_err(|e| format!("connect wayland {}: {e}", sock_path.display()))?;
        Connection::from_socket(stream).map_err(|e| format!("wayland from_socket: {e}"))
    } else {
        Connection::connect_to_env().map_err(|e| format!("wayland connect_to_env: {e}"))
    }
}

pub struct WlrPointerClick {
    pub x: f64,
    pub y: f64,
    pub extent_w: u32,
    pub extent_h: u32,
    pub button: u32,
    pub click_count: u32,
}

pub fn wlr_click_absolute(
    wayland_display: Option<&str>,
    click: WlrPointerClick,
    on_event: &dyn Fn(),
) -> Result<(), BridgeError> {
    let conn = connect_wayland(wayland_display)
        .map_err(|e| BridgeError::new("wayland_connect_failed", e))?;
    let mut queue = conn.new_event_queue::<WlrInputState>();
    let qh = queue.handle();
    let mut state = WlrInputState::default();
    let _reg = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| BridgeError::new("wayland_roundtrip_failed", e.to_string()))?;
    let Some(mgr) = state.pointer_mgr.as_ref() else {
        return Err(BridgeError::new(
            "wlr_virtual_pointer_unavailable",
            "Compositor does not expose zwlr_virtual_pointer_manager_v1.",
        ));
    };
    let pointer = mgr.create_virtual_pointer(state.seat.as_ref(), &qh, ());
    let ts = timestamp_ms();
    let ux = click.x.round().max(0.0) as u32;
    let uy = click.y.round().max(0.0) as u32;
    pointer.motion_absolute(ts, ux, uy, click.extent_w.max(1), click.extent_h.max(1));
    pointer.frame();
    for _ in 0..click.click_count.max(1) {
        pointer.button(ts, click.button, wl_pointer::ButtonState::Pressed);
        pointer.frame();
        on_event();
        pointer.button(ts, click.button, wl_pointer::ButtonState::Released);
        pointer.frame();
        on_event();
    }
    queue
        .roundtrip(&mut state)
        .map_err(|e| BridgeError::new("wayland_roundtrip_failed", e.to_string()))?;
    pointer.destroy();
    Ok(())
}

pub fn wlr_send_keys(
    wayland_display: Option<&str>,
    modifiers: &[u32],
    keys: &[u32],
    on_event: &dyn Fn(),
) -> Result<(), BridgeError> {
    let conn = connect_wayland(wayland_display)
        .map_err(|e| BridgeError::new("wayland_connect_failed", e))?;
    let mut queue = conn.new_event_queue::<WlrInputState>();
    let qh = queue.handle();
    let mut state = WlrInputState::default();
    let _reg = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| BridgeError::new("wayland_roundtrip_failed", e.to_string()))?;
    let (Some(seat), Some(mgr)) = (state.seat.as_ref(), state.keyboard_mgr.as_ref()) else {
        return Err(BridgeError::new(
            "wlr_virtual_keyboard_unavailable",
            "Compositor does not expose zwp_virtual_keyboard_manager_v1.",
        ));
    };
    let kbd = mgr.create_virtual_keyboard(seat, &qh, ());
    let mut tmp_file = create_keymap_file()?;
    let bytes = MINIMAL_US_XKB_KEYMAP.as_bytes();
    tmp_file
        .write_all(bytes)
        .map_err(|e| BridgeError::new("keymap_write_failed", e.to_string()))?;
    kbd.keymap(
        wl_keyboard::KeymapFormat::XkbV1.into(),
        tmp_file.as_fd(),
        bytes.len() as u32,
    );
    let ts = timestamp_ms();
    let mut mod_mask: u32 = 0;
    for &m in modifiers {
        mod_mask |= modifier_bit(m);
        kbd.key(ts, m, 1);
        on_event();
    }
    if mod_mask != 0 {
        kbd.modifiers(mod_mask, 0, 0, 0);
    }
    for &k in keys {
        kbd.key(ts, k, 1);
        on_event();
        kbd.key(ts, k, 0);
        on_event();
    }
    if mod_mask != 0 {
        kbd.modifiers(0, 0, 0, 0);
    }
    for &m in modifiers.iter().rev() {
        kbd.key(ts, m, 0);
        on_event();
    }
    queue
        .roundtrip(&mut state)
        .map_err(|e| BridgeError::new("wayland_roundtrip_failed", e.to_string()))?;
    kbd.destroy();
    Ok(())
}

fn modifier_bit(evdev: u32) -> u32 {
    match evdev {
        42 | 54 => 1,
        29 | 97 => 4,
        56 | 100 => 8,
        125 | 126 => 64,
        _ => 0,
    }
}

fn create_keymap_file() -> Result<File, BridgeError> {
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let path = std::path::PathBuf::from(runtime_dir).join(format!(
        "choco-pi-keymap-{}-{}.xkb",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| BridgeError::new("keymap_open_failed", e.to_string()))?;
    let _ = std::fs::remove_file(&path);
    Ok(file)
}
