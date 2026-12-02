//! Full member syncs: page through a server's members and report each page as one chunk.
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use uuid::Uuid;

use crate::backend_client::{Backend, BackendError, MemberReport, SyncChunk};

/// Discord's maximum page size for listing guild members.
pub const PAGE_SIZE: usize = 1000;

/// Where member pages come from: Discord's REST API in production, a list in tests.
pub trait MemberSource: Send + Sync {
    /// Members with user ids above `after`, in ascending id order, at most `PAGE_SIZE`.
    fn page(
        &self,
        guild_id: u64,
        after: Option<u64>,
    ) -> impl Future<Output = Result<Vec<(u64, MemberReport)>, String>> + Send;
}

#[derive(Debug)]
pub enum SyncError {
    Discord(String),
    Backend(BackendError),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discord(reason) => write!(formatter, "listing members failed: {reason}"),
            Self::Backend(error) => write!(formatter, "{error}"),
        }
    }
}

/// Sends every page under one sync id. The last chunk is flagged `complete`, which tells the
/// backend that anyone this sync did not see has left. A sync that fails part-way never sends
/// `complete`, so it cannot mark anyone as gone.
pub async fn full_sync<S: MemberSource, B: Backend>(
    source: &S,
    backend: &B,
    guild_id: u64,
) -> Result<usize, SyncError> {
    let sync_id = Uuid::new_v4();
    let mut after = None;
    let mut total = 0;
    loop {
        let page = source
            .page(guild_id, after)
            .await
            .map_err(SyncError::Discord)?;
        let complete = page.len() < PAGE_SIZE;
        after = page.last().map(|(id, _)| *id);
        total += page.len();
        let chunk = SyncChunk {
            sync_id,
            complete,
            members: page.into_iter().map(|(_, member)| member).collect(),
        };
        backend
            .sync_chunk(guild_id, &chunk)
            .await
            .map_err(SyncError::Backend)?;
        if complete {
            return Ok(total);
        }
    }
}

/// Runs at most one full sync per server at a time; extra requests while one runs are dropped,
/// because the running sync already covers them.
pub struct Syncer<S, B> {
    source: Arc<S>,
    backend: Arc<B>,
    running: Arc<Mutex<HashSet<u64>>>,
}

impl<S, B> Clone for Syncer<S, B> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            backend: self.backend.clone(),
            running: self.running.clone(),
        }
    }
}

impl<S: MemberSource + 'static, B: Backend + 'static> Syncer<S, B> {
    pub fn new(source: Arc<S>, backend: Arc<B>) -> Self {
        Self {
            source,
            backend,
            running: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Starts a full sync in the background; returns false if one is already running.
    pub fn queue(&self, guild_id: u64) -> bool {
        if !self.running.lock().expect("sync set lock").insert(guild_id) {
            return false;
        }
        let this = self.clone();
        tokio::spawn(async move {
            match full_sync(this.source.as_ref(), this.backend.as_ref(), guild_id).await {
                Ok(total) => log::info!("full sync of {guild_id}: {total} members"),
                Err(error) => log::warn!("full sync of {guild_id} failed: {error}"),
            }
            this.running
                .lock()
                .expect("sync set lock")
                .remove(&guild_id);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::backend_client::ServerReport;

    struct Members(Vec<u64>, Option<usize>);

    impl MemberSource for Members {
        async fn page(
            &self,
            _guild_id: u64,
            after: Option<u64>,
        ) -> Result<Vec<(u64, MemberReport)>, String> {
            if let Some(fail_after) = self.1
                && after.is_some_and(|after| after as usize >= fail_after)
            {
                return Err("boom".to_string());
            }
            Ok(self
                .0
                .iter()
                .copied()
                .filter(|id| after.is_none_or(|after| *id > after))
                .take(PAGE_SIZE)
                .map(|id| (id, member(id)))
                .collect())
        }
    }

    fn member(id: u64) -> MemberReport {
        MemberReport {
            user_id: id.to_string(),
            username: None,
            global_name: None,
            avatar: None,
            bot: false,
            nick: None,
            guild_avatar: None,
            joined_at: None,
        }
    }

    #[derive(Default)]
    struct Recorder(Mutex<Vec<SyncChunk>>);

    impl Backend for Recorder {
        async fn put_server(&self, _: u64, _: &ServerReport) -> Result<(), BackendError> {
            Ok(())
        }
        async fn sync_chunk(&self, _: u64, chunk: &SyncChunk) -> Result<(), BackendError> {
            self.0.lock().unwrap().push(chunk.clone());
            Ok(())
        }
        async fn put_member(&self, _: u64, _: &MemberReport) -> Result<(), BackendError> {
            Ok(())
        }
        async fn delete_member(&self, _: u64, _: u64) -> Result<(), BackendError> {
            Ok(())
        }
    }

    fn shape(recorder: &Recorder) -> Vec<(usize, bool)> {
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|chunk| (chunk.members.len(), chunk.complete))
            .collect()
    }

    #[tokio::test]
    async fn pages_until_a_short_page_and_marks_only_it_complete() {
        let recorder = Recorder::default();
        let source = Members((1..=2500).collect(), None);
        assert_eq!(full_sync(&source, &recorder, 1).await.unwrap(), 2500);
        assert_eq!(
            shape(&recorder),
            vec![(1000, false), (1000, false), (500, true)]
        );
        let chunks = recorder.0.lock().unwrap();
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.sync_id == chunks[0].sync_id)
        );
        assert_eq!(chunks[1].members[0].user_id, "1001");
    }

    #[tokio::test]
    async fn an_exact_multiple_ends_with_an_empty_complete_chunk() {
        let recorder = Recorder::default();
        let source = Members((1..=2000).collect(), None);
        full_sync(&source, &recorder, 1).await.unwrap();
        assert_eq!(
            shape(&recorder),
            vec![(1000, false), (1000, false), (0, true)]
        );
    }

    #[tokio::test]
    async fn a_failed_page_never_sends_complete() {
        let recorder = Recorder::default();
        let source = Members((1..=2500).collect(), Some(1000));
        assert!(matches!(
            full_sync(&source, &recorder, 1).await,
            Err(SyncError::Discord(_))
        ));
        assert_eq!(shape(&recorder), vec![(1000, false)]);
    }

    #[tokio::test]
    async fn only_one_sync_per_server_runs_at_a_time() {
        let syncer = Syncer::new(
            Arc::new(Members((1..=10).collect(), None)),
            Arc::new(Recorder::default()),
        );
        assert!(syncer.queue(7));
        assert!(!syncer.queue(7));
        assert!(syncer.queue(8));
        for _ in 0..100 {
            if syncer.running.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(syncer.queue(7), "a finished sync frees the server");
    }
}
