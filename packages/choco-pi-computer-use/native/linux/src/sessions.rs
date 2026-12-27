use crate::app_policy::pid_is_alive;
use crate::protocol::{BridgeError, FramePoints, RequestSession, WindowInfo};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify};

pub const OWNER_TTL: Duration = Duration::from_secs(30);
pub const TOMBSTONE_TTL: Duration = Duration::from_secs(60);
pub const TOMBSTONE_LIMIT: usize = 256;
pub const MAX_LOOKS_PER_SESSION: usize = 8;
pub const MAX_LOOK_SESSIONS: usize = 64;
pub const LOOK_RETENTION_WITHOUT_CLIENT: Duration = Duration::from_secs(3600);
pub const FOREGROUND_IDLE_TTL: Duration = Duration::from_secs(10);
pub const TARGET_WAIT_BOUND: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct StoredElement {
    pub wire_ref: String,
    pub bus_name: String,
    pub object_path: String,
    pub role: String,
    pub title: String,
    pub value: String,
    pub actions: Vec<String>,
    pub rect: Option<FramePoints>,
    pub is_text_input: bool,
    pub is_password: bool,
    pub is_menu: bool,
}

#[derive(Debug, Clone)]
pub struct StoredLook {
    pub look_id: String,
    pub window: WindowInfo,
    pub elements: HashMap<String, StoredElement>,
    pub created_at: Instant,
    pub image_rgba: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Debug, Clone)]
struct SessionRecord {
    generation: u64,
    last_seen: Instant,
    in_flight_gated: usize,
    client_pid: Option<i32>,
}

#[derive(Debug, Clone)]
struct LookSessionBucket {
    generation: u64,
    client_pid: Option<i32>,
    last_used: Instant,
    order: VecDeque<String>,
    looks: HashMap<String, StoredLook>,
}

#[derive(Debug)]
pub struct ActiveRequestHandle {
    pub request_ids: Vec<String>,
    pub session_id: Option<String>,
    pub deadline: Instant,
    pub cancelled: AtomicBool,
    pub events_posted: AtomicU64,
    pub stopped_at: Mutex<Option<usize>>,
}

impl ActiveRequestHandle {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn record_event_posted(&self) {
        self.events_posted.fetch_add(1, Ordering::SeqCst);
    }

    pub fn input_sent(&self) -> bool {
        self.events_posted.load(Ordering::SeqCst) > 0
    }
}

#[derive(Debug, Clone)]
struct Tombstone {
    request_id: String,
    session_id: Option<String>,
    state: String,
    stopped_at: Option<usize>,
    effect_possible: bool,
    created_at: Instant,
}

#[derive(Debug, Clone)]
pub struct ForegroundFocusSnapshot {
    pub pid: i32,
    pub window_id: i64,
    pub window_ref: Option<String>,
    pub window_title: Option<String>,
}

#[derive(Debug)]
struct ForegroundSectionState {
    holder_session: Option<String>,
    holder_acquire_id: Option<String>,
    last_activity: Instant,
    saved_focus: Option<ForegroundFocusSnapshot>,
    driven_pids: HashSet<i32>,
    cancelled_acquire_ids: HashSet<String>,
    restoring: bool,
}

#[derive(Debug, Default)]
struct InnerState {
    sessions: HashMap<String, SessionRecord>,
    look_buckets: HashMap<String, LookSessionBucket>,
    look_owner: HashMap<String, String>,
    active_requests: HashMap<String, Arc<ActiveRequestHandle>>,
    tombstones: VecDeque<Tombstone>,
    completed_ids: VecDeque<String>,
    target_locks: HashMap<i32, String>,
    shutting_down: bool,
    last_look_sweep: Option<Instant>,
}

pub struct SessionManager {
    inner: Mutex<InnerState>,
    foreground: Mutex<ForegroundSectionState>,
    target_notify: Notify,
    foreground_notify: Notify,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(InnerState::default()),
            foreground: Mutex::new(ForegroundSectionState {
                holder_session: None,
                holder_acquire_id: None,
                last_activity: Instant::now(),
                saved_focus: None,
                driven_pids: HashSet::new(),
                cancelled_acquire_ids: HashSet::new(),
                restoring: false,
            }),
            target_notify: Notify::new(),
            foreground_notify: Notify::new(),
        }
    }

    pub async fn is_shutting_down(&self) -> bool {
        self.inner.lock().await.shutting_down
    }

    pub async fn begin_shutdown(&self, caller: Option<&RequestSession>) -> Result<(), BridgeError> {
        let mut guard = self.inner.lock().await;
        Self::prune_expired_sessions_locked(&mut guard);
        let caller_id = caller.map(|s| s.id.as_str());
        let busy: usize = guard
            .sessions
            .iter()
            .filter(|(id, _)| Some(id.as_str()) != caller_id)
            .map(|(_, rec)| rec.in_flight_gated)
            .sum();
        if busy > 0 {
            return Err(BridgeError::new(
                "helper_busy",
                format!("shutdown refused: other sessions have {busy} request(s) in flight"),
            )
            .with_effect_possible(false)
            .with_detail("activeRequests", Value::from(busy as u64)));
        }
        guard.shutting_down = true;
        Ok(())
    }

    fn prune_expired_sessions_locked(state: &mut InnerState) -> Vec<String> {
        let now = Instant::now();
        let expired: Vec<String> = state
            .sessions
            .iter()
            .filter(|(_, rec)| {
                rec.in_flight_gated == 0 && now.saturating_duration_since(rec.last_seen) > OWNER_TTL
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            state.sessions.remove(id);
        }
        while let Some(front) = state.tombstones.front() {
            if now.saturating_duration_since(front.created_at) > TOMBSTONE_TTL {
                state.tombstones.pop_front();
            } else {
                break;
            }
        }
        if state
            .last_look_sweep
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(5))
        {
            state.last_look_sweep = Some(now);
            let live_ids: HashSet<String> = state.sessions.keys().cloned().collect();
            let dead_buckets: Vec<String> = state
                .look_buckets
                .iter()
                .filter(|(id, bucket)| {
                    if live_ids.contains(*id) {
                        return false;
                    }
                    if let Some(pid) = bucket.client_pid {
                        return !pid_is_alive(pid);
                    }
                    now.saturating_duration_since(bucket.last_used) > LOOK_RETENTION_WITHOUT_CLIENT
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in dead_buckets {
                Self::drop_look_bucket_locked(state, &id);
            }
        }
        expired
    }

    fn drop_look_bucket_locked(state: &mut InnerState, session_id: &str) {
        if let Some(bucket) = state.look_buckets.remove(session_id) {
            for look_id in bucket.looks.keys() {
                state.look_owner.remove(look_id);
            }
        }
    }

    pub async fn expire_stale_foreground(&self) -> Option<(ForegroundFocusSnapshot, HashSet<i32>)> {
        let expired_sessions = {
            let mut guard = self.inner.lock().await;
            Self::prune_expired_sessions_locked(&mut guard)
        };
        let mut fg = self.foreground.lock().await;
        let holder = fg.holder_session.clone()?;
        let session_gone = expired_sessions.contains(&holder);
        let idle_expired =
            Instant::now().saturating_duration_since(fg.last_activity) > FOREGROUND_IDLE_TTL;
        if !session_gone && !idle_expired {
            return None;
        }
        let saved = fg.saved_focus.take();
        let driven = std::mem::take(&mut fg.driven_pids);
        fg.holder_session = None;
        fg.holder_acquire_id = None;
        if saved.is_some() {
            fg.restoring = true;
            return saved.map(|snap| (snap, driven));
        }
        self.foreground_notify.notify_waiters();
        None
    }

    pub async fn finish_foreground_restore(&self) {
        let mut fg = self.foreground.lock().await;
        fg.restoring = false;
        self.foreground_notify.notify_waiters();
    }

    pub async fn authorize_owner(
        &self,
        session: Option<&RequestSession>,
        pin: bool,
        client_pid: Option<i32>,
    ) -> Result<(), BridgeError> {
        let mut guard = self.inner.lock().await;
        if guard.shutting_down {
            return Err(BridgeError::new(
                "helper_shutting_down",
                "Helper is shutting down.",
            ));
        }
        Self::prune_expired_sessions_locked(&mut guard);
        let Some(sess) = session else {
            return Ok(());
        };
        let now = Instant::now();
        let mut should_drop_bucket = false;
        if let Some(existing) = guard.sessions.get_mut(&sess.id) {
            if sess.generation < existing.generation {
                return Err(BridgeError::new(
                    "owned_by_other_session",
                    format!(
                        "Session '{}' generation {} is older than active generation {}",
                        sess.id, sess.generation, existing.generation
                    ),
                ));
            }
            if sess.generation > existing.generation {
                if existing.in_flight_gated > 0 {
                    return Err(BridgeError::new(
                        "owned_by_other_session",
                        format!(
                            "Session '{}' generation {} still has in-flight requests",
                            sess.id, existing.generation
                        ),
                    ));
                }
                existing.generation = sess.generation;
                should_drop_bucket = true;
            }
            existing.last_seen = now;
            if pin {
                existing.in_flight_gated += 1;
            }
            if client_pid.is_some() {
                existing.client_pid = client_pid;
            }
        } else {
            if let Some(bucket) = guard.look_buckets.get(&sess.id) {
                if sess.generation != bucket.generation {
                    should_drop_bucket = true;
                }
            }
            guard.sessions.insert(
                sess.id.clone(),
                SessionRecord {
                    generation: sess.generation,
                    last_seen: now,
                    in_flight_gated: usize::from(pin),
                    client_pid,
                },
            );
        }
        if should_drop_bucket {
            Self::drop_look_bucket_locked(&mut guard, &sess.id);
        }
        if let Some(bucket) = guard.look_buckets.get_mut(&sess.id) {
            bucket.last_used = now;
            if client_pid.is_some() {
                bucket.client_pid = client_pid;
            }
        }
        Ok(())
    }

    pub async fn end_owned_request(&self, session: Option<&RequestSession>) {
        let Some(sess) = session else {
            return;
        };
        let mut guard = self.inner.lock().await;
        if let Some(rec) = guard.sessions.get_mut(&sess.id) {
            rec.in_flight_gated = rec.in_flight_gated.saturating_sub(1);
            rec.last_seen = Instant::now();
        }
    }

    pub async fn release_owner(
        &self,
        session: Option<&RequestSession>,
    ) -> Result<bool, BridgeError> {
        let Some(sess) = session else {
            return Ok(false);
        };
        {
            let mut guard = self.inner.lock().await;
            Self::prune_expired_sessions_locked(&mut guard);
            if let Some(rec) = guard.sessions.get(&sess.id) {
                if rec.in_flight_gated > 0 {
                    return Err(BridgeError::new(
                        "owner_busy",
                        format!(
                            "Session '{}' has {} request(s) in flight",
                            sess.id, rec.in_flight_gated
                        ),
                    )
                    .with_detail("activeRequests", Value::from(rec.in_flight_gated as u64)));
                }
            }
            let removed_session = guard.sessions.remove(&sess.id).is_some();
            let had_looks = guard.look_buckets.contains_key(&sess.id);
            Self::drop_look_bucket_locked(&mut guard, &sess.id);
            let released_fg = self.release_foreground_for_session(&sess.id).await;
            Ok(removed_session || had_looks || released_fg)
        }
    }

    async fn release_foreground_for_session(&self, session_id: &str) -> bool {
        let mut fg = self.foreground.lock().await;
        if fg.holder_session.as_deref() == Some(session_id) {
            fg.holder_session = None;
            fg.holder_acquire_id = None;
            fg.saved_focus = None;
            fg.driven_pids.clear();
            self.foreground_notify.notify_waiters();
            return true;
        }
        false
    }

    pub async fn store_look(
        &self,
        session: Option<&RequestSession>,
        client_pid: Option<i32>,
        look: StoredLook,
    ) {
        let mut guard = self.inner.lock().await;
        let session_id = session
            .map(|s| s.id.clone())
            .unwrap_or_else(|| "__anonymous__".to_string());
        let generation = session.map_or(0, |s| s.generation);
        let now = Instant::now();

        if !guard.look_buckets.contains_key(&session_id)
            && guard.look_buckets.len() >= MAX_LOOK_SESSIONS
        {
            if let Some(oldest_id) = guard
                .look_buckets
                .iter()
                .min_by_key(|(_, b)| b.last_used)
                .map(|(k, _)| k.clone())
            {
                Self::drop_look_bucket_locked(&mut guard, &oldest_id);
            }
        }

        let evicted = {
            let bucket = guard
                .look_buckets
                .entry(session_id.clone())
                .or_insert_with(|| LookSessionBucket {
                    generation,
                    client_pid,
                    last_used: now,
                    order: VecDeque::new(),
                    looks: HashMap::new(),
                });
            bucket.generation = generation;
            bucket.last_used = now;
            if client_pid.is_some() {
                bucket.client_pid = client_pid;
            }
            bucket.order.push_back(look.look_id.clone());
            bucket.looks.insert(look.look_id.clone(), look.clone());
            let mut dropped = Vec::new();
            while bucket.order.len() > MAX_LOOKS_PER_SESSION {
                if let Some(old_id) = bucket.order.pop_front() {
                    bucket.looks.remove(&old_id);
                    dropped.push(old_id);
                }
            }
            dropped
        };
        for old in evicted {
            guard.look_owner.remove(&old);
        }
        guard.look_owner.insert(look.look_id, session_id);
    }

    pub async fn get_look(
        &self,
        look_id: &str,
        session: Option<&RequestSession>,
    ) -> Result<StoredLook, BridgeError> {
        let mut guard = self.inner.lock().await;
        Self::prune_expired_sessions_locked(&mut guard);
        let Some(owner_id) = guard.look_owner.get(look_id).cloned() else {
            return Err(BridgeError::new(
                "stale_look",
                format!("Look '{look_id}' is no longer available; observe again."),
            ));
        };
        if let Some(sess) = session {
            if owner_id != sess.id {
                return Err(BridgeError::new(
                    "not_look_owner",
                    format!("Look '{look_id}' belongs to another session."),
                ));
            }
            if let Some(bucket) = guard.look_buckets.get_mut(&owner_id) {
                if bucket.generation != sess.generation {
                    return Err(BridgeError::new(
                        "stale_look",
                        format!("Look '{look_id}' belongs to an older generation."),
                    ));
                }
                bucket.last_used = Instant::now();
                if let Some(look) = bucket.looks.get(look_id) {
                    return Ok(look.clone());
                }
            }
        } else if let Some(bucket) = guard.look_buckets.get_mut(&owner_id) {
            bucket.last_used = Instant::now();
            if let Some(look) = bucket.looks.get(look_id) {
                return Ok(look.clone());
            }
        }
        Err(BridgeError::new(
            "stale_look",
            format!("Look '{look_id}' was reclaimed; observe again."),
        ))
    }

    pub async fn register_request(
        &self,
        request_ids: Vec<String>,
        deadline: Instant,
        session: Option<&RequestSession>,
    ) -> Result<Arc<ActiveRequestHandle>, BridgeError> {
        let mut guard = self.inner.lock().await;
        for id in &request_ids {
            if guard.active_requests.contains_key(id) {
                return Err(BridgeError::new(
                    "invalid_args",
                    format!("Duplicate requestId '{id}'"),
                ));
            }
        }
        let handle = Arc::new(ActiveRequestHandle {
            request_ids: request_ids.clone(),
            session_id: session.map(|s| s.id.clone()),
            deadline,
            cancelled: AtomicBool::new(false),
            events_posted: AtomicU64::new(0),
            stopped_at: Mutex::new(None),
        });
        for id in request_ids {
            guard.active_requests.insert(id, Arc::clone(&handle));
        }
        Ok(handle)
    }

    pub async fn finish_request(
        &self,
        handle: &Arc<ActiveRequestHandle>,
        cancelled_state: Option<(&str, Option<usize>, bool)>,
    ) {
        let mut guard = self.inner.lock().await;
        let now = Instant::now();
        for id in &handle.request_ids {
            guard.active_requests.remove(id);
            if let Some((state, stopped_at, effect_possible)) = cancelled_state {
                guard.tombstones.push_back(Tombstone {
                    request_id: id.clone(),
                    session_id: handle.session_id.clone(),
                    state: state.to_string(),
                    stopped_at,
                    effect_possible,
                    created_at: now,
                });
                while guard.tombstones.len() > TOMBSTONE_LIMIT {
                    guard.tombstones.pop_front();
                }
            } else {
                guard.completed_ids.push_back(id.clone());
                while guard.completed_ids.len() > TOMBSTONE_LIMIT {
                    guard.completed_ids.pop_front();
                }
            }
        }
    }

    pub async fn cancel_request(
        &self,
        target: &str,
        session: Option<&RequestSession>,
    ) -> Result<Value, BridgeError> {
        let mut guard = self.inner.lock().await;
        Self::prune_expired_sessions_locked(&mut guard);
        let caller_id = session.map(|s| s.id.as_str());

        if let Some(active) = guard.active_requests.get(target).cloned() {
            if active.session_id.is_some() && active.session_id.as_deref() != caller_id {
                return Err(BridgeError::new(
                    "not_request_owner",
                    format!("Request '{target}' belongs to another session."),
                ));
            }
            active.cancelled.store(true, Ordering::SeqCst);
            let stopped_at = *active.stopped_at.lock().await;
            let mut reply = json!({
                "acknowledged": true,
                "state": "stopping",
                "effectPossible": true,
            });
            if let Some(idx) = stopped_at {
                reply["stoppedAt"] = Value::from(idx as u64);
            }
            return Ok(reply);
        }

        if let Some(tomb) = guard
            .tombstones
            .iter()
            .rev()
            .find(|t| t.request_id == target)
        {
            if tomb.session_id.is_some() && tomb.session_id.as_deref() != caller_id {
                return Err(BridgeError::new(
                    "not_request_owner",
                    format!("Request '{target}' belongs to another session."),
                ));
            }
            let mut reply = json!({
                "acknowledged": true,
                "state": tomb.state,
                "effectPossible": tomb.effect_possible,
            });
            if let Some(idx) = tomb.stopped_at {
                reply["stoppedAt"] = Value::from(idx as u64);
            }
            return Ok(reply);
        }

        if guard.completed_ids.iter().any(|id| id == target) {
            return Ok(json!({
                "acknowledged": true,
                "state": "completed",
                "effectPossible": true,
            }));
        }

        Ok(json!({
            "acknowledged": true,
            "state": "not_found",
            "effectPossible": false,
        }))
    }

    pub async fn cancel_all_active(&self) -> usize {
        let guard = self.inner.lock().await;
        let mut count = 0;
        for active in guard.active_requests.values() {
            if !active.cancelled.swap(true, Ordering::SeqCst) {
                count += 1;
            }
        }
        count
    }

    pub async fn acquire_target_lock(
        &self,
        pid: i32,
        owner_key: &str,
        deadline: Instant,
    ) -> Result<(), BridgeError> {
        let bound = std::cmp::min(deadline, Instant::now() + TARGET_WAIT_BOUND);
        loop {
            {
                let mut guard = self.inner.lock().await;
                let busy_by_other = guard
                    .target_locks
                    .get(&pid)
                    .is_some_and(|holder| holder != owner_key);
                if !busy_by_other {
                    guard.target_locks.insert(pid, owner_key.to_string());
                    return Ok(());
                }
            }
            let now = Instant::now();
            if now >= bound {
                return Err(BridgeError::new(
                    "target_busy",
                    format!("Another session is acting on pid {pid}; retry later."),
                )
                .with_effect_possible(false)
                .with_detail("inputSent", Value::Bool(false)));
            }
            let _ = tokio::time::timeout(bound - now, self.target_notify.notified()).await;
        }
    }

    pub async fn release_target_lock(&self, pid: i32, owner_key: &str) {
        let mut guard = self.inner.lock().await;
        if guard.target_locks.get(&pid).map(String::as_str) == Some(owner_key) {
            guard.target_locks.remove(&pid);
            self.target_notify.notify_waiters();
        }
    }

    pub async fn foreground_section_acquire(
        &self,
        session_id: &str,
        wait_ms: u64,
        acquire_id: Option<&str>,
        saved_focus: Option<ForegroundFocusSnapshot>,
    ) -> Result<Value, BridgeError> {
        let deadline = Instant::now() + Duration::from_millis(wait_ms.min(60_000));
        loop {
            {
                let mut fg = self.foreground.lock().await;
                if let Some(aid) = acquire_id {
                    if fg.cancelled_acquire_ids.remove(aid) {
                        return Ok(json!({ "acquired": false, "cancelled": true }));
                    }
                }
                let can_take = !fg.restoring
                    && (fg.holder_session.is_none()
                        || fg.holder_session.as_deref() == Some(session_id));
                if can_take {
                    fg.holder_session = Some(session_id.to_string());
                    fg.holder_acquire_id = acquire_id.map(ToOwned::to_owned);
                    fg.last_activity = Instant::now();
                    if fg.saved_focus.is_none() {
                        fg.saved_focus = saved_focus;
                    }
                    return Ok(json!({ "acquired": true }));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(BridgeError::new(
                    "foreground_busy",
                    "Another session holds the foreground section; retry later.",
                )
                .with_effect_possible(false)
                .with_detail("inputSent", Value::Bool(false)));
            }
            let _ = tokio::time::timeout(deadline - now, self.foreground_notify.notified()).await;
        }
    }

    pub async fn foreground_section_release(
        &self,
        session_id: &str,
        acquire_id: Option<&str>,
    ) -> Value {
        let mut fg = self.foreground.lock().await;
        if let Some(aid) = acquire_id {
            if fg.holder_acquire_id.as_deref() == Some(aid) {
                fg.holder_session = None;
                fg.holder_acquire_id = None;
                fg.saved_focus = None;
                fg.driven_pids.clear();
                self.foreground_notify.notify_waiters();
                return json!({ "released": true });
            }
            if fg.holder_session.as_deref() != Some(session_id) {
                fg.cancelled_acquire_ids.insert(aid.to_string());
                self.foreground_notify.notify_waiters();
                return json!({ "released": false, "cancelled": true });
            }
            return json!({ "released": false });
        }
        if fg.holder_session.as_deref() == Some(session_id) {
            fg.holder_session = None;
            fg.holder_acquire_id = None;
            fg.saved_focus = None;
            fg.driven_pids.clear();
            self.foreground_notify.notify_waiters();
            return json!({ "released": true });
        }
        json!({ "released": false })
    }

    pub async fn touch_foreground_activity(&self, session_id: &str, pid: Option<i32>) {
        let mut fg = self.foreground.lock().await;
        if fg.holder_session.as_deref() == Some(session_id) {
            fg.last_activity = Instant::now();
            if let Some(target_pid) = pid {
                fg.driven_pids.insert(target_pid);
            }
        }
    }

    pub async fn completed_request_ids(&self) -> Vec<String> {
        self.inner
            .lock()
            .await
            .completed_ids
            .iter()
            .cloned()
            .collect()
    }

    pub async fn diagnostics(&self) -> Value {
        let guard = self.inner.lock().await;
        let fg = self.foreground.lock().await;
        let live_sessions = guard.sessions.len();
        let in_flight: usize = guard.sessions.values().map(|s| s.in_flight_gated).sum();
        let look_records: usize = guard.look_buckets.values().map(|b| b.looks.len()).sum();
        let oldest_look_age_ms = guard
            .look_buckets
            .values()
            .flat_map(|b| b.looks.values())
            .map(|l| l.created_at.elapsed().as_millis() as u64)
            .max();
        let busy_targets: Vec<i32> = guard.target_locks.keys().copied().collect();
        json!({
            "liveSessions": live_sessions,
            "inFlightRequests": in_flight,
            "foregroundSectionHeld": fg.holder_session.is_some(),
            "busyTargets": busy_targets,
            "looks": {
                "sessions": guard.look_buckets.len(),
                "records": look_records,
                "oldestAgeMs": oldest_look_age_ms,
                "perSession": MAX_LOOKS_PER_SESSION,
                "maxSessions": MAX_LOOK_SESSIONS,
                "retentionWithoutClientMs": LOOK_RETENTION_WITHOUT_CLIENT.as_millis() as u64,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_look(id: &str) -> StoredLook {
        StoredLook {
            look_id: id.to_string(),
            window: WindowInfo {
                kind: "window".to_string(),
                root_ref: "win-1".to_string(),
                window_ref: "win-1".to_string(),
                window_id: 1,
                pid: 4242,
                app_name: "Fixture".to_string(),
                bundle_id: Some("com.example.Fixture".to_string()),
                title: "Main".to_string(),
                role: Some("Window".to_string()),
                subrole: None,
                z_order: 0,
                frame_points: FramePoints {
                    x: 0.0,
                    y: 0.0,
                    w: 640.0,
                    h: 480.0,
                },
                scale_factor: 1.0,
                is_onscreen: true,
                is_focused: true,
                is_minimized: false,
                is_main: true,
                is_modal: false,
                off_space: false,
                off_space_access: None,
                metadata: serde_json::Map::new(),
            },
            elements: HashMap::new(),
            created_at: Instant::now(),
            image_rgba: None,
        }
    }

    #[tokio::test]
    async fn enforces_look_ownership_and_generation_reclamation() {
        let mgr = SessionManager::new();
        let s1 = RequestSession {
            id: "sess-a".to_string(),
            generation: 1,
        };
        let s2 = RequestSession {
            id: "sess-b".to_string(),
            generation: 1,
        };
        mgr.authorize_owner(Some(&s1), false, None).await.unwrap();
        mgr.store_look(Some(&s1), None, sample_look("look-1")).await;

        let err = mgr.get_look("look-1", Some(&s2)).await.unwrap_err();
        assert_eq!(err.code, "not_look_owner");

        assert!(mgr.get_look("look-1", Some(&s1)).await.is_ok());

        let s1_gen2 = RequestSession {
            id: "sess-a".to_string(),
            generation: 2,
        };
        mgr.authorize_owner(Some(&s1_gen2), false, None)
            .await
            .unwrap();
        let stale = mgr.get_look("look-1", Some(&s1_gen2)).await.unwrap_err();
        assert_eq!(stale.code, "stale_look");
    }

    #[tokio::test]
    async fn foreground_section_serializes_and_honors_acquire_id_cancel() {
        let mgr = Arc::new(SessionManager::new());
        let first = mgr
            .foreground_section_acquire("sess-a", 1000, Some("acq-1"), None)
            .await
            .unwrap();
        assert_eq!(first["acquired"], true);

        let busy = mgr
            .foreground_section_acquire("sess-b", 30, Some("acq-2"), None)
            .await
            .unwrap_err();
        assert_eq!(busy.code, "foreground_busy");

        let rel_other = mgr
            .foreground_section_release("sess-b", Some("acq-other"))
            .await;
        assert_eq!(rel_other["cancelled"], true);

        let cancelled_acq = mgr
            .foreground_section_acquire("sess-b", 1000, Some("acq-other"), None)
            .await
            .unwrap();
        assert_eq!(cancelled_acq["cancelled"], true);

        let rel = mgr
            .foreground_section_release("sess-a", Some("acq-1"))
            .await;
        assert_eq!(rel["released"], true);
    }

    #[tokio::test]
    async fn owner_checked_cancel_and_shutdown_busy() {
        let mgr = SessionManager::new();
        let s1 = RequestSession {
            id: "sess-1".to_string(),
            generation: 0,
        };
        let s2 = RequestSession {
            id: "sess-2".to_string(),
            generation: 0,
        };
        mgr.authorize_owner(Some(&s1), true, None).await.unwrap();
        let handle = mgr
            .register_request(
                vec!["req-1".to_string()],
                Instant::now() + Duration::from_secs(10),
                Some(&s1),
            )
            .await
            .unwrap();

        let err = mgr.cancel_request("req-1", Some(&s2)).await.unwrap_err();
        assert_eq!(err.code, "not_request_owner");

        let busy = mgr.begin_shutdown(Some(&s2)).await.unwrap_err();
        assert_eq!(busy.code, "helper_busy");

        let ack = mgr.cancel_request("req-1", Some(&s1)).await.unwrap();
        assert_eq!(ack["state"], "stopping");
        assert!(handle.is_cancelled());
        mgr.finish_request(&handle, Some(("stopped", Some(0), false)))
            .await;
        mgr.end_owned_request(Some(&s1)).await;
    }
}
