use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct InputSourceInfo {
    pub id: String,
    pub input_type: String,
    pub ascii_capable: bool,
    pub composes: bool,
}

impl Default for InputSourceInfo {
    fn default() -> Self {
        Self {
            id: "xkb:us".to_string(),
            input_type: "keyboard".to_string(),
            ascii_capable: true,
            composes: false,
        }
    }
}

impl InputSourceInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "type": self.input_type,
            "asciiCapable": self.ascii_capable,
            "composes": self.composes,
        })
    }
}

pub fn engine_name_composes(engine: &str) -> bool {
    let lower = engine.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.starts_with("xkb:")
        || lower.starts_with("keyboard-")
        || lower == "keyboard"
        || lower == "us"
    {
        return false;
    }
    const COMPOSING_MARKERS: &[&str] = &[
        "hangul",
        "kime",
        "nimf",
        "nabi",
        "mozc",
        "anthy",
        "kkc",
        "skk",
        "pinyin",
        "rime",
        "libpinyin",
        "chewing",
        "bopomofo",
        "wubi",
        "cangjie",
        "table:",
        "unikey",
        "bamboo",
        "m17n:",
    ];
    COMPOSING_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

pub async fn detect_input_source(dbus: Option<&zbus::Connection>) -> InputSourceInfo {
    let Some(conn) = dbus else {
        return InputSourceInfo::default();
    };
    if let Some(info) = query_fcitx5(conn).await {
        return info;
    }
    if let Some(info) = query_ibus(conn).await {
        return info;
    }
    InputSourceInfo::default()
}

async fn query_fcitx5(conn: &zbus::Connection) -> Option<InputSourceInfo> {
    let proxy = zbus::Proxy::new(
        conn,
        "org.fcitx.Fcitx5",
        "/controller",
        "org.fcitx.Fcitx.Controller1",
    )
    .await
    .ok()?;
    let current: String = proxy.call("CurrentInputMethod", &()).await.ok()?;
    let trimmed = current.trim();
    if trimmed.is_empty() {
        return None;
    }
    let composes = engine_name_composes(trimmed);
    Some(InputSourceInfo {
        id: format!("fcitx5:{trimmed}"),
        input_type: if composes {
            "input_method".to_string()
        } else {
            "keyboard".to_string()
        },
        ascii_capable: !composes,
        composes,
    })
}

async fn query_ibus(conn: &zbus::Connection) -> Option<InputSourceInfo> {
    let proxy = zbus::Proxy::new(
        conn,
        "org.freedesktop.IBus",
        "/org/freedesktop/IBus",
        "org.freedesktop.IBus",
    )
    .await
    .ok()?;
    let engine_var: zbus::zvariant::OwnedValue = proxy.get_property("GlobalEngine").await.ok()?;
    let rendered = format!("{engine_var:?}");
    let composes = engine_name_composes(&rendered);
    Some(InputSourceInfo {
        id: "ibus".to_string(),
        input_type: if composes {
            "input_method".to_string()
        } else {
            "keyboard".to_string()
        },
        ascii_capable: !composes,
        composes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_composing_and_non_composing_input_sources() {
        assert!(!engine_name_composes("keyboard-us"));
        assert!(!engine_name_composes("xkb:us::eng"));
        assert!(engine_name_composes("hangul"));
        assert!(engine_name_composes("fcitx5:kime"));
        assert!(engine_name_composes("mozc"));
        assert!(engine_name_composes("libpinyin"));
    }
}
