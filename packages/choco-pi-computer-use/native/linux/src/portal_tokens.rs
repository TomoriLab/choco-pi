use nix::unistd::Uid;
use serde::{Deserialize, Serialize};
use std::fs::{File, TryLockError};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const LIMIT: u64 = 16384;
const SECRET_TIMEOUT: Duration = Duration::from_secs(15);
const CLEANUP_WARNING: &str = "Could not remove the previous portal restore token. Unlock the system keyring and retry portal access or reset.";
const WARNING: &str = "Portal restore storage unavailable. Unlock the system keyring and check secret-tool. New grants are session-only.";

#[derive(Deserialize, PartialEq)]
#[serde(untagged)]
enum Entry {
    Reference(Reference),
    Legacy(Token),
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Reference {
    keyring: String,
    persist_mode: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Token {
    pub restore_token: String,
    pub persist_mode: u32,
}

fn invalid() -> Error {
    Error::other("Portal restore storage unavailable")
}

fn valid_token(token: &str) -> bool {
    !token.trim().is_empty() && !token.contains('\0') && token.len() <= LIMIT as usize
}

async fn secret_tool(action: &str, id: &str, value: Option<&str>) -> Result<String> {
    let mut command = Command::new("/usr/bin/secret-tool");
    command.env_clear().env("LC_ALL", "C.UTF-8").arg(action);
    for name in ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    if action == "store" {
        command.arg("--label=choco-pi portal restore");
    }
    let mut child = command
        .args([
            "application",
            "choco-pi",
            "kind",
            "portal-restore",
            "id",
            id,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(value) = value {
        child
            .stdin
            .take()
            .ok_or_else(invalid)?
            .write_all(value.as_bytes())
            .await?;
    }
    drop(child.stdin.take());
    let mut output = String::new();
    child
        .stdout
        .take()
        .ok_or_else(invalid)?
        .take(LIMIT + 1)
        .read_to_string(&mut output)
        .await?;
    if output.len() > LIMIT as usize || !child.wait().await?.success() {
        return Err(invalid());
    }
    Ok(output)
}

pub struct PortalTokens {
    path: PathBuf,
    session: Mutex<Option<Token>>,
    unavailable: AtomicBool,
    cleanup_pending: AtomicBool,
    #[cfg(test)]
    fake: Option<tests::FakeKeyring>,
}

impl PortalTokens {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            session: Mutex::new(None),
            unavailable: AtomicBool::new(false),
            cleanup_pending: AtomicBool::new(false),
            #[cfg(test)]
            fake: Some(Default::default()),
        }
    }

    pub fn warning(&self) -> Option<&'static str> {
        if self.unavailable.load(Ordering::Relaxed) {
            return Some(WARNING);
        }
        self.cleanup_pending
            .load(Ordering::Relaxed)
            .then_some(CLEANUP_WARNING)
    }

    fn warn(&self) {
        if !self.unavailable.swap(true, Ordering::Relaxed) {
            eprintln!("{WARNING}");
        }
    }

    async fn secret(&self, action: &str, id: &str, value: Option<&str>) -> Result<String> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake.run(action, id, value);
        }
        timeout(SECRET_TIMEOUT, secret_tool(action, id, value)).await?
    }

    async fn read(&self) -> Result<Option<Entry>> {
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&self.path)
            .await
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let meta = file.metadata().await?;
        if !meta.is_file()
            || meta.uid() != Uid::effective().as_raw()
            || meta.nlink() != 1
            || meta.len() > LIMIT * 2
        {
            return Err(invalid());
        }
        let mut data = Vec::new();
        file.take(LIMIT * 2 + 1).read_to_end(&mut data).await?;
        if data.len() as u64 > LIMIT * 2 {
            return Err(invalid());
        }
        let entry: Entry = serde_json::from_slice(&data).map_err(|_| invalid())?;
        match &entry {
            Entry::Reference(r) => {
                if r.retired.as_ref() == Some(&r.keyring) {
                    return Err(invalid());
                }
                for value in std::iter::once(&r.keyring).chain(r.retired.iter()) {
                    let id = Uuid::parse_str(value).map_err(|_| invalid())?;
                    if id.get_version_num() != 4 || id.to_string() != *value {
                        return Err(invalid());
                    }
                }
            }
            Entry::Legacy(t) if !valid_token(&t.restore_token) => return Err(invalid()),
            _ => {}
        }
        Ok(Some(entry))
    }

    async fn lock_current(&self, expected: Option<&Entry>) -> Result<File> {
        let parent = self.path.parent().ok_or_else(invalid)?;
        fs::create_dir_all(parent).await?;
        let lock = fs::File::open(parent).await?.into_std().await;
        let mut delays = [5, 10, 20, 40, 80, 160].into_iter();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    sleep(Duration::from_millis(delays.next().ok_or_else(invalid)?)).await;
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
        if self.read().await?.as_ref() != expected {
            return Err(invalid());
        }
        Ok(lock)
    }

    async fn publish(&self, old: Option<&Entry>, reference: &Reference) -> Result<()> {
        let _lock = self.lock_current(old).await?;
        self.write_reference(reference).await
    }

    async fn write_reference(&self, reference: &Reference) -> Result<()> {
        let tmp = self.path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .await?;
        let result = async {
            file.write_all(&serde_json::to_vec(reference)?).await?;
            file.sync_all().await?;
            fs::rename(&tmp, &self.path).await
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(tmp).await;
        }
        result
    }

    async fn retire(&self, reference: &mut Reference) -> Result<()> {
        let Some(retired) = &reference.retired else {
            return Ok(());
        };
        let _lock = self
            .lock_current(Some(&Entry::Reference(reference.clone())))
            .await?;
        self.secret("clear", retired, None).await?;
        reference.retired = None;
        self.write_reference(reference).await
    }

    async fn complete_retirement(&self, reference: &mut Reference) {
        let pending = self.retire(reference).await.is_err();
        if self.cleanup_pending.swap(pending, Ordering::Relaxed) != pending && pending {
            eprintln!("{CLEANUP_WARNING}");
        }
    }

    async fn persist(&self, token: &Token, old: Option<&Entry>) -> Result<()> {
        let mut reference = Reference {
            keyring: Uuid::new_v4().to_string(),
            persist_mode: token.persist_mode,
            retired: match old {
                Some(Entry::Reference(previous)) => Some(previous.keyring.clone()),
                _ => None,
            },
        };
        let id = &reference.keyring;
        self.secret("store", id, Some(&token.restore_token)).await?;
        let verified = self
            .secret("lookup", id, None)
            .await
            .is_ok_and(|value| value == token.restore_token);
        if !verified || self.publish(old, &reference).await.is_err() {
            let _ = self.secret("clear", id, None).await;
            return Err(invalid());
        }
        self.unavailable.store(false, Ordering::Relaxed);
        self.complete_retirement(&mut reference).await;
        Ok(())
    }

    pub async fn mode(&self) -> u32 {
        match self.read().await {
            Ok(Some(Entry::Reference(r))) if !self.unavailable.load(Ordering::Relaxed) => {
                r.persist_mode
            }
            Ok(Some(Entry::Legacy(t))) if !self.unavailable.load(Ordering::Relaxed) => {
                t.persist_mode
            }
            _ => 0,
        }
    }

    pub async fn load(&self) -> Option<Token> {
        let session = self.session.lock().await;
        if let Some(t) = session.as_ref() {
            return Some(Token {
                restore_token: t.restore_token.clone(),
                persist_mode: 0,
            });
        }
        match self.read().await {
            Ok(None) => return None,
            Ok(Some(Entry::Reference(mut r))) => {
                if let Ok(value) = self.secret("lookup", &r.keyring, None).await {
                    if valid_token(&value) {
                        self.unavailable.store(false, Ordering::Relaxed);
                        self.complete_retirement(&mut r).await;
                        return Some(Token {
                            restore_token: value,
                            persist_mode: r.persist_mode,
                        });
                    }
                }
            }
            Ok(Some(entry)) => {
                if let Entry::Legacy(token) = &entry {
                    if self.persist(token, Some(&entry)).await.is_ok() {
                        return Some(token.clone());
                    }
                }
            }
            Err(_) => {}
        }
        self.warn();
        None
    }

    async fn replace(&self, token: &Token) -> Result<()> {
        let mut old = self.read().await?;
        if let Some(Entry::Reference(r)) = &mut old {
            self.retire(r).await?;
        }
        self.persist(token, old.as_ref()).await
    }

    pub async fn save(&self, value: &str, persist_mode: u32) -> bool {
        if !valid_token(value) {
            return false;
        }
        let mut session = self.session.lock().await;
        let token = Token {
            restore_token: value.to_owned(),
            persist_mode,
        };
        if self.replace(&token).await.is_ok() {
            *session = None;
            return true;
        }
        *session = Some(token);
        self.warn();
        false
    }

    pub async fn reset(&self) -> bool {
        let mut session = self.session.lock().await;
        let in_memory = session.take().is_some();
        match self.clear().await {
            Ok(removed) => {
                self.unavailable.store(false, Ordering::Relaxed);
                self.cleanup_pending.store(false, Ordering::Relaxed);
                removed || in_memory
            }
            Err(_) => {
                self.warn();
                false
            }
        }
    }

    async fn clear(&self) -> Result<bool> {
        let Some(mut entry) = self.read().await? else {
            return Ok(false);
        };
        if let Entry::Reference(r) = &mut entry {
            self.retire(r).await?;
        }
        let _lock = self.lock_current(Some(&entry)).await?;
        if let Entry::Reference(r) = entry {
            self.secret("clear", &r.keyring, None).await?;
        }
        fs::remove_file(&self.path).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as Store;

    #[derive(Default)]
    pub(super) struct FakeKeyring {
        items: Store<HashMap<String, String>>,
        locked: AtomicBool,
        wrong_value: AtomicBool,
        fail_clear: AtomicBool,
    }

    impl FakeKeyring {
        pub(super) fn run(&self, action: &str, id: &str, value: Option<&str>) -> Result<String> {
            if self.locked.load(Ordering::Relaxed) {
                return Err(invalid());
            }
            let mut items = self.items.lock().unwrap();
            match action {
                "store" => {
                    items.insert(id.to_owned(), value.unwrap().to_owned());
                    Ok(String::new())
                }
                "lookup" if self.wrong_value.load(Ordering::Relaxed) => Ok("wrong".into()),
                "lookup" => items.get(id).cloned().ok_or_else(invalid),
                "clear" if self.fail_clear.load(Ordering::Relaxed) => Err(invalid()),
                "clear" => items.remove(id).map(|_| String::new()).ok_or_else(invalid),
                _ => Err(invalid()),
            }
        }
    }

    async fn fixture() -> (PathBuf, PortalTokens) {
        let dir = std::env::temp_dir().join(format!("cu-{}", Uuid::new_v4()));
        fs::create_dir(&dir).await.unwrap();
        let tokens = PortalTokens::new(dir.join("portal.json"));
        (dir, tokens)
    }

    #[tokio::test]
    async fn migrate_only_after_readback_and_remove_only_the_current_item() {
        let (dir, tokens) = fixture().await;
        let keyring = tokens.fake.as_ref().unwrap();
        let legacy = r#"{"restore_token":"legacy-fixture","persist_mode":2}"#;
        fs::write(&tokens.path, legacy).await.unwrap();
        keyring.wrong_value.store(true, Ordering::Relaxed);
        assert!(tokens.load().await.is_none());
        assert!(tokens.warning().is_some());
        assert!(keyring.items.lock().unwrap().is_empty());
        assert_eq!(fs::read_to_string(&tokens.path).await.unwrap(), legacy);
        keyring.wrong_value.store(false, Ordering::Relaxed);
        assert_eq!(tokens.load().await.unwrap().restore_token, "legacy-fixture");
        assert_eq!(tokens.mode().await, 2);
        assert!(tokens.warning().is_none());
        assert!(!fs::read_to_string(&tokens.path)
            .await
            .unwrap()
            .contains("legacy-fixture"));
        assert_eq!(
            fs::metadata(&tokens.path).await.unwrap().mode() & 0o777,
            0o600
        );
        keyring.run("store", "other", Some("unrelated")).unwrap();
        assert!(tokens.save("rotated-fixture", 1).await);
        assert_eq!(
            tokens.load().await.unwrap().restore_token,
            "rotated-fixture"
        );
        assert_eq!(keyring.items.lock().unwrap().len(), 2);
        keyring.locked.store(true, Ordering::Relaxed);
        assert!(!tokens.reset().await);
        assert!(fs::try_exists(&tokens.path).await.unwrap());
        keyring.locked.store(false, Ordering::Relaxed);
        assert!(tokens.reset().await);
        assert_eq!(keyring.items.lock().unwrap().len(), 1);
        assert_eq!(keyring.run("lookup", "other", None).unwrap(), "unrelated");
        fs::remove_dir(dir).await.unwrap();
    }

    #[tokio::test]
    async fn locked_keyring_keeps_new_grants_only_for_the_session() {
        let (dir, tokens) = fixture().await;
        tokens
            .fake
            .as_ref()
            .unwrap()
            .locked
            .store(true, Ordering::Relaxed);
        assert!(!tokens.save("ephemeral-fixture", 2).await);
        assert!(tokens.warning().is_some());
        assert_eq!(tokens.mode().await, 0);
        assert_eq!(
            tokens.load().await.unwrap().restore_token,
            "ephemeral-fixture"
        );
        assert!(!fs::try_exists(&tokens.path).await.unwrap());
        assert!(tokens.reset().await);
        assert!(tokens.load().await.is_none());
        fs::remove_dir(dir).await.unwrap();
    }

    #[tokio::test]
    async fn diagnostics_do_not_migrate_or_unlock_legacy_restore_tokens() {
        let (dir, tokens) = fixture().await;
        let legacy = r#"{"restore_token":"legacy-fixture","persist_mode":2}"#;
        fs::write(&tokens.path, legacy).await.unwrap();
        let mode = tokens.mode().await;
        let untouched = fs::read_to_string(&tokens.path).await.unwrap() == legacy;
        let empty = tokens
            .fake
            .as_ref()
            .unwrap()
            .items
            .lock()
            .unwrap()
            .is_empty();
        assert!(tokens.reset().await);
        fs::remove_dir(dir).await.unwrap();
        assert_eq!(mode, 2);
        assert!(untouched && empty);
    }

    #[tokio::test]
    async fn short_directory_lock_contention_does_not_lose_a_grant_or_reset() {
        let (dir, tokens) = fixture().await;
        let lock = fs::File::open(&dir).await.unwrap().into_std().await;
        lock.try_lock().unwrap();
        let (saved, ()) = tokio::join!(tokens.save("retry-fixture", 2), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(lock);
        });
        let lock = fs::File::open(&dir).await.unwrap().into_std().await;
        lock.try_lock().unwrap();
        let (reset, ()) = tokio::join!(tokens.reset(), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(lock);
        });
        if !reset {
            tokens.reset().await;
        }
        fs::remove_dir(dir).await.unwrap();
        assert!(saved && reset);
    }

    #[tokio::test]
    async fn reset_retries_retired_key_cleanup_after_a_restart() {
        let (dir, mut tokens) = fixture().await;
        assert!(tokens.save("first-fixture", 2).await);
        let keyring = tokens.fake.as_ref().unwrap();
        keyring.fail_clear.store(true, Ordering::Relaxed);
        assert!(tokens.save("next-fixture", 2).await);
        assert!(tokens.warning().is_some());
        keyring.fail_clear.store(false, Ordering::Relaxed);
        let mut reopened = PortalTokens::new(tokens.path.clone());
        reopened.fake = tokens.fake.take();
        assert!(reopened.reset().await);
        fs::remove_dir(dir).await.unwrap();
        assert!(reopened.fake.unwrap().items.lock().unwrap().is_empty());
    }
}
