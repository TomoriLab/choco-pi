mod layer;

use crate::compositor::gnome::set_gnome_activity_indicator;
use layer::CursorLayer;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Mutex};
use tokio::time::timeout;

const CURSOR_LIFETIME: Duration = Duration::from_secs(8);
const PRESENT_TIMEOUT: Duration = Duration::from_millis(400);

struct Cursor {
    generation: u64,
    session_id: String,
    window_id: i64,
    x: f64,
    y: f64,
    rendered: bool,
    needs_indicator: bool,
    _lifetime: oneshot::Sender<()>,
}

#[derive(Default)]
struct OverlayInner {
    cursors: Vec<Cursor>,
    created: u64,
    active_indicator: bool,
    layer_shell_available: bool,
}

impl OverlayInner {
    async fn sync_indicator(&mut self) {
        let desired = self.cursors.iter().any(|cursor| cursor.needs_indicator);
        if desired == self.active_indicator {
            return;
        }
        let label = if desired { "choco-pi active" } else { "" };
        if timeout(
            PRESENT_TIMEOUT,
            set_gnome_activity_indicator(desired, label),
        )
        .await
        .unwrap_or(false)
        {
            self.active_indicator = desired;
        }
    }
}

#[derive(Default)]
pub struct OverlayManager {
    inner: Arc<Mutex<OverlayInner>>,
}

impl OverlayManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn notify_pointer_act(
        &self,
        enabled: bool,
        session_id: &str,
        window_id: i64,
        x: f64,
        y: f64,
        display: Option<&str>,
    ) {
        if !enabled {
            self.clear_session(session_id).await;
            return;
        }
        let mut guard = self.inner.lock().await;
        guard.cursors.retain(|c| c.session_id != session_id);
        if guard.cursors.len() >= 8 {
            guard.cursors.remove(0);
        }
        let layer = timeout(PRESENT_TIMEOUT, CursorLayer::present(display, x, y))
            .await
            .ok()
            .flatten();
        let rendered = layer.is_some();
        let needs_indicator = !rendered && display.is_none();
        guard.layer_shell_available = rendered;
        guard.created += 1;
        let generation = guard.created;
        let (lifetime, cancelled) = oneshot::channel();
        guard.cursors.push(Cursor {
            generation,
            session_id: session_id.to_string(),
            window_id,
            x,
            y,
            rendered,
            needs_indicator,
            _lifetime: lifetime,
        });
        let inner = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancelled => return,
                _ = tokio::time::sleep(CURSOR_LIFETIME) => (),
                _ = async {
                    if let Some(mut layer) = layer {
                        layer.wait_closed().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => (),
            }
            if let Some(inner) = inner.upgrade() {
                let mut guard = inner.lock().await;
                guard.cursors.retain(|c| c.generation != generation);
                guard.sync_indicator().await;
            }
        });
        guard.sync_indicator().await;
    }

    pub async fn clear_session(&self, session_id: &str) {
        let mut guard = self.inner.lock().await;
        guard.cursors.retain(|c| c.session_id != session_id);
        guard.sync_indicator().await;
    }

    pub async fn clear_all(&self) {
        let mut guard = self.inner.lock().await;
        guard.cursors.clear();
        guard.layer_shell_available = false;
        guard.sync_indicator().await;
    }

    pub async fn diagnostics(&self) -> Value {
        let guard = self.inner.lock().await;
        let cursors: Vec<Value> = guard
            .cursors
            .iter()
            .map(|c| {
                json!({
                    "session": c.session_id,
                    "windowId": c.window_id,
                    "requested": { "x": c.x, "y": c.y },
                    "rendered": c.rendered,
                })
            })
            .collect();
        json!({
            "cursors": cursors,
            "created": guard.created,
            "activeIndicator": guard.active_indicator,
            "layerShellAvailable": guard.layer_shell_available,
        })
    }
}
