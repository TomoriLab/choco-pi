use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const PROTOCOL_VERSION: u32 = 8;
pub const ARCHITECTURE_VERSION: u32 = 1;
pub const HELPER_APP_ID: &str = "dev.choco-pi.computer-use";

pub const INVARIANTS: &[&str] = &[
    "state-scoped-observations",
    "bounded-observation-history",
    "multi-root-forest",
    "progressive-disclosure",
    "atomic-physical-input",
    "concurrent-requests",
    "transactional-batching",
    "foreground-grant-enforced",
    "request-cancellation",
    "session-ownership",
    "owner-checked-cancel",
    "monotonic-deadlines",
    "verified-focus-restore",
    "owner-checked-app-blocklist",
    "local-pointer-evidence",
    "client-ancestry-blocklist",
    "hid-input-sent-on-every-error",
    "observed-window-destination",
    "post-release-destination-check",
    "path-segment-pointer-evidence",
    "editor-text-commit",
    "multi-session",
    "per-target-serialization",
    "exclusive-foreground-section",
    "session-scoped-looks",
    "layout-independent-text",
    "verified-text-entry",
    "looks-outlive-liveness",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSession {
    pub id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBlocklist {
    #[serde(default)]
    pub bundle_ids: Vec<String>,
    #[serde(default)]
    pub pids: Vec<i32>,
    #[serde(default)]
    pub client_pid: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FramePoints {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub kind: String,
    pub root_ref: String,
    pub window_ref: String,
    pub window_id: i64,
    pub pid: i32,
    pub app_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    pub z_order: i64,
    pub frame_points: FramePoints,
    pub scale_factor: f64,
    pub is_onscreen: bool,
    pub is_focused: bool,
    pub is_minimized: bool,
    pub is_main: bool,
    pub is_modal: bool,
    #[serde(default)]
    pub off_space: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_space_access: Option<String>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineTextWire {
    pub string: String,
    pub confidence: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<FramePoints>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineNodeWire {
    #[serde(rename = "ref")]
    pub wire_ref: String,
    pub role: String,
    pub subrole: String,
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub value: String,
    pub actions: Vec<String>,
    pub can_press: bool,
    pub can_focus: bool,
    pub can_set_value: bool,
    pub can_scroll: bool,
    pub can_increment: bool,
    pub can_decrement: bool,
    pub is_text_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<FramePoints>,
    pub focused: bool,
    pub offscreen: bool,
    pub picture_only: bool,
    pub truncated: bool,
    pub text: Vec<OutlineTextWire>,
    pub children: Vec<OutlineNodeWire>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookImageWire {
    pub jpeg_base64: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookWindowWire {
    pub window_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_ref: Option<String>,
    pub kind: String,
    pub frame_points: FramePoints,
    pub scale_factor: f64,
    pub is_modal: bool,
    pub metadata: Map<String, Value>,
    pub role: String,
    pub subrole: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookResponseWire {
    pub look_id: String,
    pub captured_at: f64,
    pub window: LookWindowWire,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<LookImageWire>,
    pub outline: OutlineNodeWire,
    pub timings: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_text: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_space: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct BridgeError {
    pub code: String,
    pub message: String,
    pub effect_possible: Option<bool>,
    pub details: Map<String, Value>,
    pub result: Option<Value>,
}

impl BridgeError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            effect_possible: Some(false),
            details: Map::new(),
            result: None,
        }
    }

    pub fn with_effect_possible(mut self, effect_possible: bool) -> Self {
        self.effect_possible = Some(effect_possible);
        self
    }

    pub fn with_detail(mut self, key: impl Into<String>, value: Value) -> Self {
        self.details.insert(key.into(), value);
        self
    }

    pub fn with_result(mut self, result: Value) -> Self {
        self.result = Some(result);
        self
    }

    pub fn into_envelope(mut self, id: Option<&str>, granted_hid: bool) -> Value {
        if granted_hid && !self.details.contains_key("inputSent") {
            self.details
                .insert("inputSent".to_string(), Value::Bool(false));
        }
        let mut error_obj = self.details;
        error_obj.insert("code".to_string(), Value::String(self.code));
        error_obj.insert("message".to_string(), Value::String(self.message));
        if let Some(effect) = self.effect_possible {
            error_obj.insert("effectPossible".to_string(), Value::Bool(effect));
        }
        let mut envelope = Map::new();
        if let Some(req_id) = id {
            envelope.insert("id".to_string(), Value::String(req_id.to_string()));
        }
        envelope.insert("ok".to_string(), Value::Bool(false));
        envelope.insert("error".to_string(), Value::Object(error_obj));
        if let Some(result) = self.result {
            envelope.insert("result".to_string(), result);
        }
        Value::Object(envelope)
    }
}

pub fn ok_envelope(id: Option<&str>, result: Value) -> Value {
    let mut envelope = Map::new();
    if let Some(req_id) = id {
        envelope.insert("id".to_string(), Value::String(req_id.to_string()));
    }
    envelope.insert("ok".to_string(), Value::Bool(true));
    envelope.insert("result".to_string(), result);
    Value::Object(envelope)
}

pub fn is_granted_hid_act(request: &Map<String, Value>) -> bool {
    let is_foreground = request.get("policy").and_then(Value::as_str) == Some("foreground");
    let granted = request.get("foregroundGrant").and_then(Value::as_bool) == Some(true);
    is_foreground && granted
}

pub fn is_granted_hid_request(request: &Map<String, Value>) -> bool {
    match request.get("cmd").and_then(Value::as_str) {
        Some("act") => is_granted_hid_act(request),
        Some("actBatch") => request
            .get("actions")
            .and_then(Value::as_array)
            .is_some_and(|actions| {
                actions
                    .iter()
                    .filter_map(Value::as_object)
                    .any(is_granted_hid_act)
            }),
        _ => false,
    }
}

pub fn parse_session(value: Option<&Value>) -> Option<RequestSession> {
    let obj = value?.as_object()?;
    let id = obj.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let generation = obj.get("generation").and_then(Value::as_u64).unwrap_or(0);
    Some(RequestSession {
        id: id.to_string(),
        generation,
    })
}

pub fn parse_blocklist(request: &Map<String, Value>) -> Option<AppBlocklist> {
    let raw = request.get("appBlocklist")?;
    serde_json::from_value::<AppBlocklist>(raw.clone()).ok()
}

pub fn string_arg(request: &Map<String, Value>, key: &str) -> Result<String, BridgeError> {
    request
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| BridgeError::new("invalid_args", format!("Missing string argument '{key}'")))
}

pub fn optional_string_arg(request: &Map<String, Value>, key: &str) -> Option<String> {
    request
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn int_arg(request: &Map<String, Value>, key: &str) -> Result<i64, BridgeError> {
    optional_int_arg(request, key).ok_or_else(|| {
        BridgeError::new("invalid_args", format!("Missing integer argument '{key}'"))
    })
}

pub fn optional_int_arg(request: &Map<String, Value>, key: &str) -> Option<i64> {
    let value = request.get(key)?;
    if let Some(i) = value.as_i64() {
        return Some(i);
    }
    value.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)
}

pub fn optional_f64_arg(request: &Map<String, Value>, key: &str) -> Option<f64> {
    request
        .get(key)
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite())
}

pub fn empty_outline(root_ref: &str, title: &str, frame: &FramePoints) -> OutlineNodeWire {
    OutlineNodeWire {
        wire_ref: root_ref.to_string(),
        role: "Window".to_string(),
        subrole: String::new(),
        identifier: String::new(),
        title: title.to_string(),
        description: String::new(),
        value: String::new(),
        actions: Vec::new(),
        can_press: false,
        can_focus: true,
        can_set_value: false,
        can_scroll: false,
        can_increment: false,
        can_decrement: false,
        is_text_input: false,
        rect: Some(FramePoints {
            x: 0.0,
            y: 0.0,
            w: frame.w,
            h: frame.h,
        }),
        focused: false,
        offscreen: false,
        picture_only: false,
        truncated: false,
        text: Vec::new(),
        children: Vec::new(),
    }
}

pub fn pointer_restore_unreadable(x: f64, y: f64) -> Value {
    json!({
        "lastPosted": { "x": x, "y": y },
        "restored": false,
        "reason": "pointer_unreadable"
    })
}
