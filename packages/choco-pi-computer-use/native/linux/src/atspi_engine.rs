use crate::protocol::{BridgeError, FramePoints, OutlineNodeWire, WindowInfo};
use crate::sessions::StoredElement;
use atspi::connection::AccessibilityConnection;
use atspi::proxy::accessible::AccessibleProxy;
use atspi::proxy::action::ActionProxy;
use atspi::proxy::component::ComponentProxy;
use atspi::proxy::editable_text::EditableTextProxy;
use atspi::proxy::text::TextProxy;
use atspi::proxy::value::ValueProxy;
use atspi::{CoordType, Interface, ObjectRef, ObjectRefOwned, Role, State};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const MAX_OUTLINE_NODES: usize = 600;
const MAX_OUTLINE_DEPTH: usize = 24;

pub async fn connect_atspi(bus_address: Option<&str>) -> Result<AccessibilityConnection, String> {
    if let Some(addr_str) = bus_address {
        let addr: zbus::Address = addr_str
            .parse()
            .map_err(|e| format!("invalid atspi bus address: {e}"))?;
        AccessibilityConnection::from_address(addr)
            .await
            .map_err(|e| format!("atspi connect from address: {e}"))
    } else {
        AccessibilityConnection::new()
            .await
            .map_err(|e| format!("atspi connect: {e}"))
    }
}

pub async fn is_atspi_available(bus_address: Option<&str>) -> bool {
    if bus_address.is_none() {
        if let Ok(enabled) = atspi::connection::read_session_accessibility().await {
            if !enabled {
                if connect_atspi(None).await.is_ok() {
                    return true;
                }
                return false;
            }
        }
    }
    connect_atspi(bus_address).await.is_ok()
}

pub async fn enable_session_accessibility() -> bool {
    atspi::connection::set_session_accessibility(true)
        .await
        .is_ok()
}

fn map_role(role: Role) -> (&'static str, bool, bool) {
    match role {
        Role::Button | Role::ToggleButton => ("Button", false, false),
        Role::Entry | Role::Text | Role::PasswordText | Role::SpinButton => {
            ("TextField", true, false)
        }
        Role::DocumentText | Role::Paragraph | Role::Terminal => ("TextArea", true, false),
        Role::CheckBox | Role::CheckMenuItem => ("CheckBox", false, false),
        Role::RadioButton | Role::RadioMenuItem => ("RadioButton", false, false),
        Role::ComboBox => ("ComboBox", false, false),
        Role::Menu | Role::MenuBar | Role::MenuItem | Role::PopupMenu | Role::TearoffMenuItem => {
            ("MenuItem", false, true)
        }
        Role::Link => ("Link", false, false),
        Role::Label | Role::Static | Role::Heading => ("StaticText", false, false),
        Role::ScrollPane | Role::ScrollBar => ("ScrollArea", false, false),
        Role::PageTab | Role::PageTabList => ("Tab", false, false),
        Role::ListItem | Role::TreeItem | Role::TableCell => ("ListItem", false, false),
        Role::Frame | Role::Window | Role::Application => ("Window", false, false),
        Role::Dialog | Role::Alert | Role::FileChooser | Role::ColorChooser => {
            ("Dialog", false, false)
        }
        Role::Slider => ("Slider", false, false),
        _ => ("Group", false, false),
    }
}

async fn bus_name_pid(conn: &zbus::Connection, bus_name: &str) -> Option<i32> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let name = zbus::names::BusName::try_from(bus_name.to_string()).ok()?;
    let pid = dbus.get_connection_unix_process_id(name).await.ok()?;
    Some(pid as i32)
}

pub async fn list_atspi_windows(bus_address: Option<&str>) -> Result<Vec<WindowInfo>, String> {
    let a11y = connect_atspi(bus_address).await?;
    let conn = a11y.connection();
    let root = a11y
        .root_accessible_on_registry()
        .await
        .map_err(|e| format!("atspi root: {e}"))?;
    let apps = root
        .get_children()
        .await
        .map_err(|e| format!("atspi apps: {e}"))?;

    let mut windows = Vec::new();
    for app_ref in apps {
        let Some(app_bus_ref) = app_ref.name_as_str() else {
            continue;
        };
        let app_bus = app_bus_ref.to_string();
        let app_path = app_ref.path_as_str().to_string();
        let Some(pid) = bus_name_pid(conn, &app_bus).await else {
            continue;
        };
        let Ok(app_proxy) = AccessibleProxy::builder(conn)
            .destination(app_bus.clone())
            .and_then(|b| b.path(app_path.clone()))
        else {
            continue;
        };
        let Ok(app_proxy) = app_proxy.build().await else {
            continue;
        };
        let app_name = app_proxy
            .name()
            .await
            .unwrap_or_else(|_| format!("pid {pid}"));
        let Ok(children) = app_proxy.get_children().await else {
            continue;
        };
        for (idx, win_ref) in children.into_iter().enumerate() {
            let Some(win_bus_ref) = win_ref.name_as_str() else {
                continue;
            };
            let win_bus = win_bus_ref.to_string();
            let win_path = win_ref.path_as_str().to_string();
            let Ok(win_proxy) = AccessibleProxy::builder(conn)
                .destination(win_bus.clone())
                .and_then(|b| b.path(win_path.clone()))
            else {
                continue;
            };
            let Ok(win_proxy) = win_proxy.build().await else {
                continue;
            };
            let title = win_proxy.name().await.unwrap_or_default();
            let states = win_proxy.get_state().await.unwrap_or_default();
            let role = win_proxy.get_role().await.unwrap_or(Role::Frame);
            let is_modal = states.contains(State::Modal) || role == Role::Dialog;
            let is_focused = states.contains(State::Active) || states.contains(State::Focused);
            let is_minimized = states.contains(State::Iconified);
            let is_onscreen = states.contains(State::Showing) && !is_minimized;

            let rect = match ComponentProxy::builder(conn)
                .destination(win_bus.clone())
                .and_then(|b| b.path(win_path.clone()))
            {
                Ok(b) => match b.build().await {
                    Ok(comp) => match comp.get_extents(CoordType::Window).await {
                        Ok((x, y, w, h)) if w > 0 && h > 0 => FramePoints {
                            x: f64::from(x),
                            y: f64::from(y),
                            w: f64::from(w),
                            h: f64::from(h),
                        },
                        _ => FramePoints {
                            x: 0.0,
                            y: 0.0,
                            w: 800.0,
                            h: 600.0,
                        },
                    },
                    Err(_) => FramePoints {
                        x: 0.0,
                        y: 0.0,
                        w: 800.0,
                        h: 600.0,
                    },
                },
                Err(_) => FramePoints {
                    x: 0.0,
                    y: 0.0,
                    w: 800.0,
                    h: 600.0,
                },
            };

            let wire_ref = format!("atspi:{win_bus}|{win_path}");
            let window_id = (i64::from(pid) << 16) | ((idx as i64) + 1);
            let identity = crate::app_policy::read_process_identity(pid);
            windows.push(WindowInfo {
                kind: if is_modal {
                    "dialog".to_string()
                } else {
                    "window".to_string()
                },
                root_ref: wire_ref.clone(),
                window_ref: wire_ref,
                window_id,
                pid,
                app_name: app_name.clone(),
                bundle_id: identity.and_then(|id| id.app_id),
                title,
                role: Some("Window".to_string()),
                subrole: None,
                z_order: windows.len() as i64,
                frame_points: rect,
                scale_factor: 1.0,
                is_onscreen,
                is_focused,
                is_minimized,
                is_main: is_focused,
                is_modal,
                off_space: false,
                off_space_access: None,
                metadata: serde_json::Map::new(),
            });
        }
    }
    Ok(windows)
}

pub async fn build_window_outline(
    bus_address: Option<&str>,
    window: &WindowInfo,
) -> Result<(OutlineNodeWire, HashMap<String, StoredElement>), String> {
    let a11y = connect_atspi(bus_address).await?;
    let conn = a11y.connection();
    let target_ref = find_atspi_window_ref(&a11y, window).await?;
    let mut elements = HashMap::new();
    let mut counter: usize = 0;
    let node = crawl_node(conn, &target_ref, 0, &mut counter, &mut elements).await?;
    Ok((node, elements))
}

async fn find_atspi_window_ref(
    a11y: &AccessibilityConnection,
    window: &WindowInfo,
) -> Result<ObjectRefOwned, String> {
    if let Some(rest) = window.window_ref.strip_prefix("atspi:") {
        if let Some((bus, path)) = rest.split_once('|') {
            if let (Ok(unique), Ok(obj_path)) = (
                zbus::names::OwnedUniqueName::try_from(bus.to_string()),
                zbus::zvariant::OwnedObjectPath::try_from(path.to_string()),
            ) {
                return Ok(ObjectRef::new_owned(
                    zbus::names::UniqueName::from(unique),
                    zbus::zvariant::ObjectPath::from(obj_path),
                ));
            }
        }
    }
    let conn = a11y.connection();
    let root = a11y
        .root_accessible_on_registry()
        .await
        .map_err(|e| format!("atspi root: {e}"))?;
    let apps = root
        .get_children()
        .await
        .map_err(|e| format!("atspi apps: {e}"))?;
    let mut fallback: Option<ObjectRefOwned> = None;
    for app_ref in apps {
        let Some(app_bus_ref) = app_ref.name_as_str() else {
            continue;
        };
        let app_bus = app_bus_ref.to_string();
        if bus_name_pid(conn, &app_bus).await != Some(window.pid) {
            continue;
        }
        let app_path = app_ref.path_as_str().to_string();
        let Ok(builder) = AccessibleProxy::builder(conn)
            .destination(app_bus)
            .and_then(|b| b.path(app_path))
        else {
            continue;
        };
        let Ok(app_proxy) = builder.build().await else {
            continue;
        };
        let Ok(children) = app_proxy.get_children().await else {
            continue;
        };
        for child in children {
            if fallback.is_none() {
                fallback = Some(child.clone());
            }
            let Some(c_bus_ref) = child.name_as_str() else {
                continue;
            };
            let c_bus = c_bus_ref.to_string();
            let c_path = child.path_as_str().to_string();
            if let Ok(b) = AccessibleProxy::builder(conn)
                .destination(c_bus)
                .and_then(|b| b.path(c_path))
            {
                if let Ok(proxy) = b.build().await {
                    let title = proxy.name().await.unwrap_or_default();
                    if !window.title.is_empty() && title == window.title {
                        return Ok(child);
                    }
                }
            }
        }
    }
    fallback.ok_or_else(|| format!("No AT-SPI window found for pid {}", window.pid))
}

fn crawl_node<'a>(
    conn: &'a zbus::Connection,
    obj_ref: &'a ObjectRefOwned,
    depth: usize,
    counter: &'a mut usize,
    elements: &'a mut HashMap<String, StoredElement>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<OutlineNodeWire, String>> + Send + 'a>>
{
    Box::pin(async move {
        *counter += 1;
        let wire_ref = format!("w{}", *counter);
        let bus_name = obj_ref
            .name_as_str()
            .ok_or_else(|| "atspi object has null bus name".to_string())?
            .to_string();
        let object_path = obj_ref.path_as_str().to_string();
        let proxy = AccessibleProxy::builder(conn)
            .destination(bus_name.clone())
            .and_then(|b| b.path(object_path.clone()))
            .map_err(|e| format!("atspi builder: {e}"))?
            .build()
            .await
            .map_err(|e| format!("atspi proxy: {e}"))?;

        let role_enum = proxy.get_role().await.unwrap_or(Role::Unknown);
        let (role_name, role_is_text_input, is_menu) = map_role(role_enum);
        let is_password = role_enum == Role::PasswordText;
        let title = proxy.name().await.unwrap_or_default();
        let description = proxy.description().await.unwrap_or_default();
        let identifier = proxy.accessible_id().await.unwrap_or_default();
        let states = proxy.get_state().await.unwrap_or_default();
        let interfaces = proxy.get_interfaces().await.unwrap_or_default();

        let focused = states.contains(State::Focused);
        let offscreen = !states.contains(State::Showing);
        let editable =
            states.contains(State::Editable) || interfaces.contains(Interface::EditableText);
        let is_text_input = role_is_text_input || editable;

        let mut actions = Vec::new();
        if interfaces.contains(Interface::Action) {
            if let Ok(b) = ActionProxy::builder(conn)
                .destination(bus_name.clone())
                .and_then(|b| b.path(object_path.clone()))
            {
                if let Ok(action_proxy) = b.build().await {
                    if let Ok(list) = action_proxy.get_actions().await {
                        for item in list {
                            if !item.name.trim().is_empty() {
                                actions.push(item.name);
                            }
                        }
                    }
                }
            }
        }

        let mut value = String::new();
        if !is_password && interfaces.contains(Interface::Text) {
            if let Ok(b) = TextProxy::builder(conn)
                .destination(bus_name.clone())
                .and_then(|b| b.path(object_path.clone()))
            {
                if let Ok(text_proxy) = b.build().await {
                    if let Ok(t) = text_proxy.get_text(0, 512).await {
                        value = t;
                    }
                }
            }
        } else if interfaces.contains(Interface::Value) {
            if let Ok(b) = ValueProxy::builder(conn)
                .destination(bus_name.clone())
                .and_then(|b| b.path(object_path.clone()))
            {
                if let Ok(val_proxy) = b.build().await {
                    if let Ok(v) = val_proxy.current_value().await {
                        value = format!("{v}");
                    }
                }
            }
        }

        let rect = if interfaces.contains(Interface::Component) {
            match ComponentProxy::builder(conn)
                .destination(bus_name.clone())
                .and_then(|b| b.path(object_path.clone()))
            {
                Ok(b) => match b.build().await {
                    Ok(comp) => match comp.get_extents(CoordType::Window).await {
                        Ok((x, y, w, h)) if w > 0 && h > 0 => Some(FramePoints {
                            x: f64::from(x),
                            y: f64::from(y),
                            w: f64::from(w),
                            h: f64::from(h),
                        }),
                        _ => None,
                    },
                    Err(_) => None,
                },
                Err(_) => None,
            }
        } else {
            None
        };

        let can_press = !actions.is_empty()
            && (matches!(
                role_name,
                "Button" | "CheckBox" | "RadioButton" | "Link" | "MenuItem" | "Tab" | "ListItem"
            ) || actions.iter().any(|a| {
                let lower = a.to_ascii_lowercase();
                matches!(
                    lower.as_str(),
                    "click" | "press" | "activate" | "toggle" | "open"
                )
            }));
        let can_focus = states.contains(State::Focusable);
        let can_set_value = editable && !is_password;
        let can_scroll = role_name == "ScrollArea";

        elements.insert(
            wire_ref.clone(),
            StoredElement {
                wire_ref: wire_ref.clone(),
                bus_name: bus_name.clone(),
                object_path: object_path.clone(),
                role: role_name.to_string(),
                title: title.clone(),
                value: value.clone(),
                actions: actions.clone(),
                rect: rect.clone(),
                is_text_input,
                is_password,
                is_menu,
            },
        );

        let mut children_out = Vec::new();
        let mut truncated = false;
        if depth < MAX_OUTLINE_DEPTH && *counter < MAX_OUTLINE_NODES {
            if let Ok(children) = proxy.get_children().await {
                for child_ref in children {
                    if *counter >= MAX_OUTLINE_NODES {
                        truncated = true;
                        break;
                    }
                    if let Ok(child_node) =
                        crawl_node(conn, &child_ref, depth + 1, counter, elements).await
                    {
                        children_out.push(child_node);
                    }
                }
            }
        } else {
            truncated = proxy.child_count().await.unwrap_or(0) > 0;
        }

        Ok(OutlineNodeWire {
            wire_ref,
            role: role_name.to_string(),
            subrole: if is_password {
                "SecureTextField".to_string()
            } else {
                String::new()
            },
            identifier,
            title,
            description,
            value,
            actions,
            can_press,
            can_focus,
            can_set_value,
            can_scroll,
            can_increment: false,
            can_decrement: false,
            is_text_input,
            rect,
            focused,
            offscreen,
            picture_only: false,
            truncated,
            text: Vec::new(),
            children: children_out,
        })
    })
}

pub async fn atspi_press(
    bus_address: Option<&str>,
    element: &StoredElement,
) -> Result<bool, BridgeError> {
    let a11y = connect_atspi(bus_address)
        .await
        .map_err(|e| BridgeError::new("atspi_unavailable", e))?;
    let conn = a11y.connection();
    let proxy = ActionProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?
        .build()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let actions = proxy
        .get_actions()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let preferred = ["click", "press", "activate", "toggle", "open"];
    for wanted in preferred {
        if let Some((idx, _)) = actions
            .iter()
            .enumerate()
            .find(|(_, a)| a.name.eq_ignore_ascii_case(wanted))
        {
            let ok = proxy
                .do_action(idx as i32)
                .await
                .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
            return Ok(ok);
        }
    }
    if !actions.is_empty() {
        let ok = proxy
            .do_action(0)
            .await
            .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
        return Ok(ok);
    }
    Ok(false)
}

pub async fn atspi_focus(
    bus_address: Option<&str>,
    element: &StoredElement,
) -> Result<bool, BridgeError> {
    let a11y = connect_atspi(bus_address)
        .await
        .map_err(|e| BridgeError::new("atspi_unavailable", e))?;
    let conn = a11y.connection();
    let comp = ComponentProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?
        .build()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    comp.grab_focus()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))
}

pub async fn atspi_set_text(
    bus_address: Option<&str>,
    element: &StoredElement,
    text: &str,
) -> Result<(bool, Option<String>), BridgeError> {
    if element.is_password {
        return Err(BridgeError::new(
            "secure_text",
            "Refusing to write into a password field.",
        ));
    }
    let a11y = connect_atspi(bus_address)
        .await
        .map_err(|e| BridgeError::new("atspi_unavailable", e))?;
    let conn = a11y.connection();
    let editable = EditableTextProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?
        .build()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let wrote = editable
        .set_text_contents(text)
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let read_back = match TextProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
    {
        Ok(b) => match b.build().await {
            Ok(tp) => tp
                .get_text(0, (text.chars().count() as i32) + 256)
                .await
                .ok(),
            Err(_) => None,
        },
        Err(_) => None,
    };
    Ok((wrote, read_back))
}

pub async fn atspi_insert_text(
    bus_address: Option<&str>,
    element: &StoredElement,
    text: &str,
) -> Result<(bool, Option<String>, Option<String>), BridgeError> {
    if element.is_password {
        return Err(BridgeError::new(
            "secure_text",
            "Refusing to type into a password field.",
        ));
    }
    let a11y = connect_atspi(bus_address)
        .await
        .map_err(|e| BridgeError::new("atspi_unavailable", e))?;
    let conn = a11y.connection();
    let text_proxy = TextProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?
        .build()
        .await
        .ok();
    let before = if let Some(ref tp) = text_proxy {
        tp.get_text(0, 65536).await.ok()
    } else {
        None
    };
    let editable = EditableTextProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?
        .build()
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let pos = before.as_ref().map_or(0, |s| s.chars().count() as i32);
    let len = text.chars().count() as i32;
    let ok = editable
        .insert_text(pos, text, len)
        .await
        .map_err(|e| BridgeError::new("atspi_error", e.to_string()))?;
    let after = if let Some(ref tp) = text_proxy {
        tp.get_text(0, 65536).await.ok()
    } else {
        None
    };
    Ok((ok, before, after))
}

pub async fn atspi_read_text(
    bus_address: Option<&str>,
    element: &StoredElement,
    offset: usize,
    limit: usize,
) -> Result<Value, BridgeError> {
    if element.is_password {
        return Err(BridgeError::new(
            "secure_text",
            "Refusing to read text from a password field.",
        ));
    }
    let a11y = connect_atspi(bus_address)
        .await
        .map_err(|e| BridgeError::new("atspi_unavailable", e))?;
    let conn = a11y.connection();
    let full = match TextProxy::builder(conn)
        .destination(element.bus_name.clone())
        .and_then(|b| b.path(element.object_path.clone()))
    {
        Ok(b) => match b.build().await {
            Ok(tp) => tp
                .get_text(0, i32::MAX / 2)
                .await
                .unwrap_or_else(|_| element.value.clone()),
            Err(_) => element.value.clone(),
        },
        Err(_) => element.value.clone(),
    };
    let chars: Vec<char> = full.chars().collect();
    let total_chars = chars.len();
    let start = offset.min(total_chars);
    let end = start.saturating_add(limit).min(total_chars);
    let slice: String = chars[start..end].iter().collect();
    Ok(json!({
        "text": slice,
        "offset": start,
        "limit": limit,
        "totalChars": total_chars,
        "hasMore": end < total_chars,
    }))
}

pub async fn atspi_wait_for(
    bus_address: Option<&str>,
    window: &WindowInfo,
    text: Option<&str>,
    role: Option<&str>,
    value: Option<&str>,
    gone: bool,
    timeout_ms: u64,
) -> Result<Value, BridgeError> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(100, 60_000));
    loop {
        match build_window_outline(bus_address, window).await {
            Ok((_, elements)) => {
                let matched = elements.values().any(|el| {
                    let text_ok = text.is_none_or(|t| {
                        let lower = t.to_ascii_lowercase();
                        el.title.to_ascii_lowercase().contains(&lower)
                            || el.value.to_ascii_lowercase().contains(&lower)
                    });
                    let role_ok = role.is_none_or(|r| el.role.eq_ignore_ascii_case(r));
                    let val_ok = value.is_none_or(|v| el.value == v);
                    text_ok && role_ok && val_ok
                });
                if (!gone && matched) || (gone && !matched) {
                    return Ok(json!({
                        "found": !gone,
                        "gone": gone,
                        "timedOut": false,
                        "nodeCount": elements.len(),
                    }));
                }
            }
            Err(_) if gone => {
                return Ok(json!({
                    "found": false,
                    "gone": true,
                    "timedOut": false,
                    "reason": "window_not_found",
                }));
            }
            Err(_) => {}
        }
        if Instant::now() >= deadline {
            return Ok(json!({
                "found": false,
                "gone": gone,
                "timedOut": true,
            }));
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}
