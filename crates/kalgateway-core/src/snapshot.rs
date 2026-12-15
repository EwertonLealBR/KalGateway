use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use arc_swap::ArcSwap;

use crate::resource::{Resource, ResourceKind};

/// An immutable view of every resource at one store revision.
#[derive(Debug, Default, Clone)]
pub struct Snapshot {
    revision: u64,
    loaded_at: String,
    by_kind: HashMap<ResourceKind, Vec<Arc<Resource>>>,
}

impl Snapshot {
    pub fn new(revision: u64, loaded_at: impl Into<String>, resources: Vec<Resource>) -> Self {
        let mut by_kind: HashMap<ResourceKind, Vec<Arc<Resource>>> = HashMap::new();
        for resource in resources {
            by_kind
                .entry(resource.kind)
                .or_default()
                .push(Arc::new(resource));
        }
        Self {
            revision,
            loaded_at: loaded_at.into(),
            by_kind,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn loaded_at(&self) -> &str {
        &self.loaded_at
    }

    pub fn of_kind(&self, kind: ResourceKind) -> &[Arc<Resource>] {
        self.by_kind.get(&kind).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn get(&self, kind: ResourceKind, name: &str) -> Option<&Arc<Resource>> {
        self.of_kind(kind)
            .iter()
            .find(|resource| resource.name == name)
    }

    pub fn count(&self, kind: ResourceKind) -> usize {
        self.of_kind(kind).len()
    }

    pub fn total(&self) -> usize {
        self.by_kind.values().map(Vec::len).sum()
    }
}

/// Lock-free holder for the snapshot the request path reads.
#[derive(Clone)]
pub struct SnapshotHandle {
    inner: Arc<ArcSwap<Snapshot>>,
}

impl SnapshotHandle {
    pub fn new(snapshot: Snapshot) -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(snapshot)),
        }
    }

    /// Wait-free read of the current snapshot.
    pub fn load(&self) -> Arc<Snapshot> {
        self.inner.load_full()
    }

    /// Publish a new snapshot; readers keep the previous one until they reload.
    pub fn store(&self, snapshot: Snapshot) {
        self.inner.store(Arc::new(snapshot));
    }
}

impl Default for SnapshotHandle {
    fn default() -> Self {
        Self::new(Snapshot::default())
    }
}

impl fmt::Debug for SnapshotHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snapshot = self.load();
        f.debug_struct("SnapshotHandle")
            .field("revision", &snapshot.revision())
            .field("resources", &snapshot.total())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Snapshot, SnapshotHandle};
    use crate::resource::{Resource, ResourceKind};

    fn resource(kind: ResourceKind, name: &str) -> Resource {
        Resource {
            id: format!("id-{name}"),
            kind,
            name: name.to_string(),
            spec: json!({}),
            revision: 1,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            updated_at: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn groups_resources_by_kind() {
        let snapshot = Snapshot::new(
            7,
            "2026-01-01T00:00:00.000Z",
            vec![
                resource(ResourceKind::Model, "alpha"),
                resource(ResourceKind::Model, "beta"),
                resource(ResourceKind::ApiKey, "dev"),
            ],
        );

        assert_eq!(snapshot.revision(), 7);
        assert_eq!(snapshot.count(ResourceKind::Model), 2);
        assert_eq!(snapshot.count(ResourceKind::Guardrail), 0);
        assert_eq!(snapshot.total(), 3);
        assert_eq!(
            snapshot
                .get(ResourceKind::Model, "beta")
                .map(|r| r.id.as_str()),
            Some("id-beta")
        );
        assert!(snapshot.get(ResourceKind::Model, "missing").is_none());
    }

    #[test]
    fn handle_swaps_snapshots_atomically() {
        let handle = SnapshotHandle::new(Snapshot::new(
            1,
            "t1",
            vec![resource(ResourceKind::Model, "alpha")],
        ));
        let before = handle.load();
        assert_eq!(before.revision(), 1);

        handle.store(Snapshot::new(2, "t2", vec![]));

        assert_eq!(
            before.revision(),
            1,
            "previously loaded snapshot is unchanged"
        );
        assert_eq!(handle.load().revision(), 2);
        assert_eq!(handle.load().total(), 0);
    }
}
