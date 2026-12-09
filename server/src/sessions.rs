use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use tokio::sync::watch;

const HOST_AGE_SECONDS: i64 = 400 * 24 * 60 * 60;
const RENEW_WITHIN_SECONDS: i64 = 30 * 24 * 60 * 60;

pub fn session_id(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub struct HostSessions {
    path: PathBuf,
    entries: RwLock<HashMap<String, i64>>,
    changes: watch::Sender<()>,
}

impl HostSessions {
    pub fn load(root: &Path) -> io::Result<Self> {
        let path = root.join("config/host-sessions.json");
        let entries = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(error),
        };
        let (changes, _) = watch::channel(());
        Ok(Self {
            path,
            entries: RwLock::new(entries),
            changes,
        })
    }

    pub fn valid(&self, id: &str) -> bool {
        self.entries
            .read()
            .expect("host session lock poisoned")
            .get(id)
            .is_some_and(|&expires| expires > now())
    }

    pub fn create(&self) -> io::Result<String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let token = hex::encode(random);
        let mut entries = self.entries.write().expect("host session lock poisoned");
        let mut next = entries.clone();
        let now = now();
        next.retain(|_, expiration| *expiration > now);
        next.insert(session_id(&token), now + HOST_AGE_SECONDS);
        self.save(&next)?;
        *entries = next;
        Ok(token)
    }

    pub fn renew(&self, id: &str) -> io::Result<bool> {
        let mut entries = self.entries.write().expect("host session lock poisoned");
        let now = now();
        let Some(&expires) = entries.get(id) else {
            return Ok(false);
        };
        if expires <= now || expires - now > RENEW_WITHIN_SECONDS {
            return Ok(false);
        }
        let mut next = entries.clone();
        next.insert(id.to_owned(), now + HOST_AGE_SECONDS);
        self.save(&next)?;
        *entries = next;
        Ok(true)
    }

    pub fn revoke(&self, id: &str) -> io::Result<()> {
        let mut entries = self.entries.write().expect("host session lock poisoned");
        if !entries.contains_key(id) {
            return Ok(());
        }
        let mut next = entries.clone();
        next.remove(id);
        self.save(&next)?;
        *entries = next;
        self.changes.send_replace(());
        Ok(())
    }

    pub fn revoke_all(&self) -> io::Result<()> {
        let mut entries = self.entries.write().expect("host session lock poisoned");
        let next = HashMap::new();
        self.save(&next)?;
        *entries = next;
        self.changes.send_replace(());
        Ok(())
    }

    fn save(&self, entries: &HashMap<String, i64>) -> io::Result<()> {
        let bytes = serde_json::to_vec(entries).map_err(io::Error::other)?;
        let temp = self.path.with_extension("json.tmp");
        let mut file = File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temp, &self.path)
    }

    pub fn watch(self: &Arc<Self>, id: String) -> HostSession {
        HostSession {
            sessions: self.clone(),
            id,
            changes: self.changes.subscribe(),
        }
    }
}

pub struct HostSession {
    sessions: Arc<HostSessions>,
    id: String,
    changes: watch::Receiver<()>,
}

impl HostSession {
    pub fn valid(&self) -> bool {
        self.sessions.valid(&self.id)
    }
}

pub async fn wait_for_revocation(session: Option<&mut HostSession>) {
    let Some(session) = session else {
        return std::future::pending().await;
    };
    while session.valid() {
        if session.changes.changed().await.is_err() {
            break;
        }
    }
}

fn now() -> i64 {
    crate::schedule::now_ms() / 1000
}

pub const HOST_COOKIE_AGE: i64 = HOST_AGE_SECONDS;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn revoking_all_disconnects_every_host_session_and_survives_restart() {
        let root = crate::tests::scratch("sessions-all");
        let sessions = Arc::new(HostSessions::load(&root).unwrap());
        let first = session_id(&sessions.create().unwrap());
        let second = session_id(&sessions.create().unwrap());
        let mut first_session = sessions.watch(first.clone());
        let mut second_session = sessions.watch(second.clone());

        sessions.revoke_all().unwrap();

        for watched in [&mut first_session, &mut second_session] {
            tokio::time::timeout(Duration::from_secs(1), wait_for_revocation(Some(watched)))
                .await
                .unwrap();
        }
        let reloaded = HostSessions::load(&root).unwrap();
        assert!(!reloaded.valid(&first));
        assert!(!reloaded.valid(&second));
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn revocation_disconnects_only_the_logged_out_session_and_survives_restart() {
        let root = crate::tests::scratch("sessions");
        let sessions = Arc::new(HostSessions::load(&root).unwrap());
        let first = session_id(&sessions.create().unwrap());
        let second = session_id(&sessions.create().unwrap());
        assert_ne!(first, second);
        let mut first_session = sessions.watch(first.clone());
        let mut second_session = sessions.watch(second.clone());
        sessions.revoke(&first).unwrap();

        tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_revocation(Some(&mut first_session)),
        )
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(10),
                wait_for_revocation(Some(&mut second_session)),
            )
            .await
            .is_err()
        );

        let reloaded = HostSessions::load(&root).unwrap();
        assert!(!reloaded.valid(&first));
        assert!(reloaded.valid(&second));
        fs::remove_dir_all(root).unwrap();
    }
}
