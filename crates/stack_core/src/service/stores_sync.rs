//! Persists Stores records through the host [`BlobStore`] and prunes the ones
//! the store no longer returns. Used by the `sync_store_*` methods of
//! [`crate::service::sync::SyncService`].
//!
//! A record is saved under its type's [`crate::domain::stores::blob_type`]
//! and its `id` (`"{accountId}.{externalId}"`). After the writes, every blob
//! of that type that
//! - deserializes as that record type (a blob of another Stores type, a
//!   legacy or unreadable blob is never a candidate),
//! - has `id == "{origin.accountId}.{origin.externalId}"`,
//! - belongs to the same account (`origin.accountId`, since `fetch_all`
//!   returns every account's blobs), and to the same app for per-app types,
//! - and was not just written,
//!
//! is deleted. Blobs the core cannot read as a record of the synced type are
//! left alone.
//!
//! # Concurrency
//!
//! Persist and prune run as one critical section per
//! `(blob type, account id, scope)`, behind a process-wide lock: two syncs of
//! the same type and scope (from the same or different `SyncService`s) never
//! interleave their saves with the other's `fetch_all` + deletes, so a run
//! that fetched earlier can no longer delete a record a later run just
//! saved. The runs still apply in lock order: the last run to persist
//! decides which records stay. The lock covers the core's calls into the
//! [`BlobStore`] only; a host that replays the writes later (the FRB
//! binding's replay store) must serialize the replays of the same type and
//! scope itself.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use crate::domain::stores::StoreRecord;
use crate::error::StackError;
use crate::ports::BlobStore;

/// Which stored blobs a sync run is the full truth for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PruneScope<'a> {
    /// Every blob of the type for the account (apps, team members).
    Account,
    /// Only the blobs of one app (`appExternalId`): releases, builds, tester
    /// groups, listings.
    App(&'a str),
}

/// `(blob type, account id, app of the scope)`: what one persist critical
/// section covers.
type LockKey = (&'static str, String, Option<String>);

/// The per-key persist locks. Entries are weak so a key's lock is freed once
/// no run holds it; dead entries are swept when a new key is inserted.
static PERSIST_LOCKS: LazyLock<Mutex<HashMap<LockKey, Weak<Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The lock of one `(type, account, scope)`.
fn persist_lock(key: LockKey) -> Arc<Mutex<()>> {
    let mut locks = PERSIST_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// `json` read as an `R` whose `id` is its origin's record id, else `None`.
fn read_record<R: StoreRecord>(json: &str) -> Option<R> {
    let record: R = serde_json::from_str(json).ok()?;
    (record.record_id() == record.origin().record_id()).then_some(record)
}

/// Whether `json` is a well-formed Stores record of `type_name` (it
/// deserializes as that type's record and its `id` is
/// `"{accountId}.{externalId}"`). `None` when `type_name` is not a Stores
/// blob type. Used by the FRB binding's replay store to filter the blobs the
/// Dart host passes in.
#[cfg(any(test, feature = "frb"))]
pub(crate) fn is_record_of_type(type_name: &str, json: &str) -> Option<bool> {
    use crate::domain::stores::{
        blob_type, StoreApp, StoreBuild, StoreListing, StoreRelease, TeamMember, TesterGroup,
    };
    Some(match type_name {
        blob_type::APP => read_record::<StoreApp>(json).is_some(),
        blob_type::RELEASE => read_record::<StoreRelease>(json).is_some(),
        blob_type::BUILD => read_record::<StoreBuild>(json).is_some(),
        blob_type::TEAM_MEMBER => read_record::<TeamMember>(json).is_some(),
        blob_type::TESTER_GROUP => read_record::<TesterGroup>(json).is_some(),
        blob_type::LISTING => read_record::<StoreListing>(json).is_some(),
        _ => return None,
    })
}

/// Saves `records`, then deletes the stale blobs of `account_id` in `scope`
/// (see the module docs), as one critical section per type and scope.
///
/// # Errors
/// [`StackError::Decode`] if a record fails to serialize; nothing is saved or
/// deleted then.
pub(crate) fn persist<R: StoreRecord>(
    store: &dyn BlobStore,
    account_id: &str,
    records: &[R],
    scope: PruneScope<'_>,
) -> Result<(), StackError> {
    let mut encoded = Vec::with_capacity(records.len());
    for record in records {
        let json = serde_json::to_string(record).map_err(|e| {
            StackError::decode(format!(
                "serialize {} {}: {e}",
                R::BLOB_TYPE,
                record.record_id()
            ))
        })?;
        encoded.push((record.record_id(), json));
    }

    let scope_app = match scope {
        PruneScope::Account => None,
        PruneScope::App(app) => Some(app.to_string()),
    };
    let lock = persist_lock((R::BLOB_TYPE, account_id.to_string(), scope_app));
    let _section = lock.lock().unwrap_or_else(PoisonError::into_inner);

    let mut kept = HashSet::with_capacity(encoded.len());
    for (id, json) in encoded {
        store.save(R::BLOB_TYPE.to_string(), id.to_string(), json);
        kept.insert(id);
    }

    for json in store.fetch_all(R::BLOB_TYPE.to_string()) {
        let Some(stored) = read_record::<R>(&json) else {
            continue;
        };
        let in_scope = stored.origin().account_id == account_id
            && match scope {
                PruneScope::Account => true,
                PruneScope::App(app) => stored.app_external_id() == Some(app),
            };
        if in_scope && !kept.contains(stored.record_id()) {
            store.delete(R::BLOB_TYPE.to_string(), stored.record_id().to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;
    use crate::domain::stores::{
        blob_type, BuildState, StoreApp, StoreBuild, StoreProvider, StoreRecordOrigin,
        STORES_SCHEMA_VERSION,
    };

    /// In-memory [`BlobStore`] keyed by `(type, id)` that also logs deletes.
    #[derive(Default)]
    pub(crate) struct MemoryStore {
        pub(crate) blobs: Mutex<BTreeMap<(String, String), String>>,
        pub(crate) deleted: Mutex<Vec<(String, String)>>,
    }

    impl MemoryStore {
        pub(crate) fn ids(&self, type_name: &str) -> Vec<String> {
            self.blobs
                .lock()
                .unwrap()
                .keys()
                .filter(|(t, _)| t == type_name)
                .map(|(_, id)| id.clone())
                .collect()
        }

        pub(crate) fn get(&self, type_name: &str, id: &str) -> Option<String> {
            self.blobs
                .lock()
                .unwrap()
                .get(&(type_name.to_string(), id.to_string()))
                .cloned()
        }
    }

    impl BlobStore for MemoryStore {
        fn save(&self, type_name: String, id: String, json: String) {
            self.blobs.lock().unwrap().insert((type_name, id), json);
        }

        fn fetch(&self, type_name: String, id: String) -> Option<String> {
            self.blobs.lock().unwrap().get(&(type_name, id)).cloned()
        }

        fn fetch_all(&self, type_name: String) -> Vec<String> {
            self.blobs
                .lock()
                .unwrap()
                .iter()
                .filter(|((t, _), _)| *t == type_name)
                .map(|(_, json)| json.clone())
                .collect()
        }

        fn delete(&self, type_name: String, id: String) {
            self.deleted
                .lock()
                .unwrap()
                .push((type_name.clone(), id.clone()));
            self.blobs.lock().unwrap().remove(&(type_name, id));
        }
    }

    fn app(account: &str, external_id: &str) -> StoreApp {
        let origin = StoreRecordOrigin::new(account, StoreProvider::Apple, external_id);
        StoreApp {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            name: external_id.into(),
            identifier: format!("com.{external_id}"),
            platforms: vec![],
            details: None,
        }
    }

    fn build(account: &str, app: &str, number: &str) -> StoreBuild {
        let origin = StoreRecordOrigin::new(
            account,
            StoreProvider::GooglePlay,
            format!("{app}/{number}"),
        );
        StoreBuild {
            id: origin.record_id(),
            origin,
            schema_version: STORES_SCHEMA_VERSION,
            app_external_id: app.into(),
            build_number: number.into(),
            version_name: None,
            platform: None,
            uploaded_at: None,
            expires_at: None,
            state: BuildState::Valid,
            icon_url: None,
            details: None,
        }
    }

    #[test]
    fn saves_every_record_under_its_type_and_id() {
        let store = MemoryStore::default();
        persist(
            &store,
            "a",
            &[app("a", "1"), app("a", "2")],
            PruneScope::Account,
        )
        .unwrap();
        assert_eq!(store.ids(blob_type::APP), ["a.1", "a.2"]);
        let json: serde_json::Value =
            serde_json::from_str(&store.get(blob_type::APP, "a.1").unwrap()).unwrap();
        assert_eq!(json["origin"]["accountId"], "a");
    }

    #[test]
    fn stale_deletion_is_scoped_to_one_account() {
        let store = MemoryStore::default();
        persist(
            &store,
            "a",
            &[app("a", "1"), app("a", "2")],
            PruneScope::Account,
        )
        .unwrap();
        persist(
            &store,
            "b",
            &[app("b", "1"), app("b", "2")],
            PruneScope::Account,
        )
        .unwrap();

        // Account `a` now only has app 2.
        persist(&store, "a", &[app("a", "2")], PruneScope::Account).unwrap();

        assert_eq!(store.ids(blob_type::APP), ["a.2", "b.1", "b.2"]);
        assert_eq!(
            *store.deleted.lock().unwrap(),
            [(blob_type::APP.to_string(), "a.1".to_string())]
        );
    }

    #[test]
    fn empty_result_deletes_all_of_the_account_only() {
        let store = MemoryStore::default();
        persist(&store, "a", &[app("a", "1")], PruneScope::Account).unwrap();
        persist(&store, "b", &[app("b", "1")], PruneScope::Account).unwrap();
        persist::<StoreApp>(&store, "a", &[], PruneScope::Account).unwrap();
        assert_eq!(store.ids(blob_type::APP), ["b.1"]);
    }

    #[test]
    fn per_app_deletion_leaves_other_apps_and_accounts() {
        let store = MemoryStore::default();
        persist(
            &store,
            "a",
            &[build("a", "x", "1"), build("a", "x", "2")],
            PruneScope::App("x"),
        )
        .unwrap();
        persist(&store, "a", &[build("a", "y", "1")], PruneScope::App("y")).unwrap();
        persist(&store, "b", &[build("b", "x", "1")], PruneScope::App("x")).unwrap();

        persist(&store, "a", &[build("a", "x", "2")], PruneScope::App("x")).unwrap();

        assert_eq!(store.ids(blob_type::BUILD), ["a.x/2", "a.y/1", "b.x/1"]);
    }

    #[test]
    fn foreign_or_unreadable_blobs_are_left_alone() {
        let store = MemoryStore::default();
        store.save(blob_type::APP.into(), "legacy".into(), "{\"id\":1}".into());
        store.save(blob_type::APP.into(), "junk".into(), "not json".into());
        persist::<StoreApp>(&store, "a", &[], PruneScope::Account).unwrap();
        assert_eq!(store.ids(blob_type::APP), ["junk", "legacy"]);
    }

    /// Finding: `BlobHead` only needed `id` + `origin.accountId`, so a blob
    /// of another Stores type (or a host-written blob with a mismatched id)
    /// stored under this type was a pruning candidate.
    #[test]
    fn only_well_formed_records_of_the_synced_type_are_pruned() {
        let store = MemoryStore::default();
        // A build blob (same account) misfiled under `stores.app`.
        let misfiled = serde_json::to_string(&build("a", "x", "1")).unwrap();
        store.save(blob_type::APP.into(), "a.x/1".into(), misfiled);
        // A well-formed app whose `id` is not `"{accountId}.{externalId}"`.
        let mut renamed = app("a", "9");
        renamed.id = "custom-id".into();
        store.save(
            blob_type::APP.into(),
            "custom-id".into(),
            serde_json::to_string(&renamed).unwrap(),
        );
        // A stale, well-formed app of the account: the only candidate.
        persist(&store, "a", &[app("a", "1")], PruneScope::Account).unwrap();

        persist::<StoreApp>(&store, "a", &[], PruneScope::Account).unwrap();

        assert_eq!(store.ids(blob_type::APP), ["a.x/1", "custom-id"]);
        assert_eq!(
            *store.deleted.lock().unwrap(),
            [(blob_type::APP.to_string(), "a.1".to_string())]
        );
    }

    #[test]
    fn is_record_of_type_checks_type_and_id() {
        let app_json = serde_json::to_string(&app("a", "1")).unwrap();
        let build_json = serde_json::to_string(&build("a", "x", "1")).unwrap();
        let mut renamed = app("a", "1");
        renamed.id = "other".into();
        let renamed_json = serde_json::to_string(&renamed).unwrap();

        assert_eq!(is_record_of_type(blob_type::APP, &app_json), Some(true));
        assert_eq!(is_record_of_type(blob_type::APP, &build_json), Some(false));
        assert_eq!(is_record_of_type(blob_type::BUILD, &build_json), Some(true));
        assert_eq!(is_record_of_type(blob_type::BUILD, &app_json), Some(false));
        assert_eq!(
            is_record_of_type(blob_type::APP, &renamed_json),
            Some(false)
        );
        assert_eq!(is_record_of_type(blob_type::APP, "not json"), Some(false));
        assert_eq!(is_record_of_type("app", &app_json), None);
    }

    /// A store whose first `save` runs a hook (outside its own data lock).
    struct HookStore {
        inner: Arc<MemoryStore>,
        hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl BlobStore for HookStore {
        fn save(&self, type_name: String, id: String, json: String) {
            self.inner.save(type_name, id, json);
            let hook = self.hook.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }

        fn fetch(&self, type_name: String, id: String) -> Option<String> {
            self.inner.fetch(type_name, id)
        }

        fn fetch_all(&self, type_name: String) -> Vec<String> {
            self.inner.fetch_all(type_name)
        }

        fn delete(&self, type_name: String, id: String) {
            self.inner.delete(type_name, id);
        }
    }

    /// Finding: run 1 (fetched earlier) saved, run 2 saved + pruned, then run
    /// 1's `fetch_all` + prune deleted the record run 2 had just saved. Run 2
    /// is started from inside run 1's first save and given time to finish; the
    /// per-(type, account, scope) lock makes it wait for run 1 instead.
    #[test]
    fn concurrent_runs_of_one_scope_never_delete_each_others_fresh_saves() {
        // A unique account so no other test shares the lock key.
        const ACCOUNT: &str = "concurrency-acct";
        let inner = Arc::new(MemoryStore::default());
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let run2_store = Arc::clone(&inner);
        let run2_slot: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
        let run2_handle = Arc::clone(&run2_slot);
        let store = HookStore {
            inner: Arc::clone(&inner),
            hook: Mutex::new(Some(Box::new(move || {
                let handle = std::thread::spawn(move || {
                    persist(
                        run2_store.as_ref(),
                        ACCOUNT,
                        &[app(ACCOUNT, "1"), app(ACCOUNT, "2")],
                        PruneScope::Account,
                    )
                    .unwrap();
                    let _ = done_tx.send(());
                });
                // Without the lock run 2 completes here, in the middle of
                // run 1; with it, it is still waiting when this times out.
                let _ = done_rx.recv_timeout(std::time::Duration::from_millis(300));
                *run2_handle.lock().unwrap() = Some(handle);
            }))),
        };

        // Run 1: an older read that only knew app 1.
        persist(&store, ACCOUNT, &[app(ACCOUNT, "1")], PruneScope::Account).unwrap();
        let handle = run2_slot.lock().unwrap().take().unwrap();
        handle.join().unwrap();

        let ids = inner.ids(blob_type::APP);
        assert_eq!(
            ids,
            [format!("{ACCOUNT}.1"), format!("{ACCOUNT}.2")],
            "run 2's fresh save survived"
        );
    }

    #[test]
    fn persist_locks_are_per_type_account_and_scope() {
        let a = persist_lock((blob_type::APP, "lock-a".into(), None));
        let same = persist_lock((blob_type::APP, "lock-a".into(), None));
        let other_account = persist_lock((blob_type::APP, "lock-b".into(), None));
        let other_scope = persist_lock((blob_type::APP, "lock-a".into(), Some("x".into())));
        let other_type = persist_lock((blob_type::BUILD, "lock-a".into(), None));
        assert!(Arc::ptr_eq(&a, &same));
        assert!(!Arc::ptr_eq(&a, &other_account));
        assert!(!Arc::ptr_eq(&a, &other_scope));
        assert!(!Arc::ptr_eq(&a, &other_type));
        // Held by another key: never blocks this one.
        let _held = other_account.lock().unwrap();
        assert!(a.try_lock().is_ok());
    }

    #[test]
    fn other_blob_types_are_untouched() {
        let store = MemoryStore::default();
        store.save("app".into(), "1".into(), "{}".into());
        persist::<StoreApp>(&store, "a", &[], PruneScope::Account).unwrap();
        assert_eq!(store.ids("app"), ["1"]);
        assert!(store.deleted.lock().unwrap().is_empty());
    }
}
