//! Process-local authority composition, not production activation evidence.
//! Scope/Fence, fixture-only state and live revocation are still checked in SQL.
use super::control_plane::cutover_roster::{Head, Identity, Root};
use super::store::items::{metrix::operator::ClosedImport, AuthoritySelection, ItemStore};
use memory_protocol::Uuid;
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

/// Operator/process configuration only, never a deserialized request or serving
/// permit. Every admission revalidates the independently retained publication.
pub struct ClosedPreparation {
    pub root: Arc<Root>,
    pub identity: Identity,
    pub head: Head,
    pub api_component_id: Uuid,
    pub service_component_id: Uuid,
    pub implementation_sha256: String,
    pub configuration_sha256: String,
}

#[derive(Clone)]
pub struct RuntimeAuthority {
    composition: Arc<Composition>,
}
// Retain the full immutable composition through nested stores. A future
// request principal/purpose must extend this context, never an enum-only path.
struct Composition {
    pool: PgPool,
    selection: AuthoritySelection,
    import: Option<Arc<ClosedImport>>,
    preparation: Option<Arc<BTreeMap<Uuid, ClosedPreparation>>>,
}
impl RuntimeAuthority {
    /// Explicit fixture root. This cannot admit a non-fixture binding.
    pub fn owned_fixture(pool: PgPool) -> Self {
        Self::selected(pool, AuthoritySelection::OwnedFixture)
    }
    /// Real serving root. Only non-fixture bindings an operator enabled
    /// (restore_ready) are admitted; every grant/Scope/Fence check still runs.
    pub fn serving(pool: PgPool) -> Self {
        Self::selected(pool, AuthoritySelection::Serving)
    }
    /// Disabled root: no fallback or production authority can be selected.
    pub fn unavailable(pool: PgPool) -> Self {
        Self::selected(pool, AuthoritySelection::Metrix)
    }
    pub(crate) fn selected(pool: PgPool, selection: AuthoritySelection) -> Self {
        Self {
            composition: Arc::new(Composition {
                pool,
                selection,
                import: None,
                preparation: None,
            }),
        }
    }
    /// Closed Fleet metadata only. Ordinary service/worker admission remains
    /// disabled; no provider, restore or capture authority comes from this.
    pub fn closed_preparation(pool: PgPool, preparation: ClosedPreparation) -> Self {
        Self {
            composition: Arc::new(Composition {
                pool,
                selection: AuthoritySelection::Metrix,
                import: None,
                preparation: Some(Arc::new(BTreeMap::from([(
                    preparation.identity.binding_id,
                    preparation,
                )]))),
            }),
        }
    }
    /// Explicit binding profiles for one owner/account and installation. This
    /// is trusted process configuration, not a browser-selected binding list.
    /// Each root/head is checked only when that exact binding is admitted; a
    /// stale unrelated profile must not silently select or block another one.
    pub fn closed_preparation_set(
        pool: PgPool,
        preparations: Vec<ClosedPreparation>,
    ) -> super::control_plane::cutover_roster::Result<Self> {
        use super::control_plane::cutover_roster::Error;
        if preparations.is_empty() || preparations.len() > 32 {
            return Err(Error::Invalid);
        }
        let identity = &preparations[0].identity;
        if preparations.iter().any(|p| {
            p.identity.tenant_id != identity.tenant_id
                || p.identity.installation_id != identity.installation_id
                || p.identity.authority_id != identity.authority_id
                || p.identity.authority_epoch != identity.authority_epoch
                || p.identity.origin != identity.origin
        }) {
            return Err(Error::Invalid);
        }
        let mut profiles = BTreeMap::new();
        for preparation in preparations {
            if profiles
                .insert(preparation.identity.binding_id, preparation)
                .is_some()
            {
                return Err(Error::Invalid);
            }
        }
        Ok(Self {
            composition: Arc::new(Composition {
                pool,
                selection: AuthoritySelection::Metrix,
                import: None,
                preparation: Some(Arc::new(profiles)),
            }),
        })
    }
    /// Operator-only inactive import; never enables HTTP, workers or serving.
    pub fn closed_import(pool: PgPool, import: ClosedImport) -> Self {
        Self {
            composition: Arc::new(Composition {
                pool,
                selection: AuthoritySelection::Metrix,
                preparation: None,
                import: Some(Arc::new(import)),
            }),
        }
    }
    pub(in crate::memory) fn import(&self) -> Option<&ClosedImport> {
        self.composition.import.as_deref()
    }
    pub(in crate::memory) fn preparation(&self, binding_id: Uuid) -> Option<&ClosedPreparation> {
        self.composition.preparation.as_ref()?.get(&binding_id)
    }
    pub(in crate::memory) fn is_closed_preparation(&self) -> bool {
        self.composition.preparation.is_some()
    }
    /// A routing hint only. Preparation admission must independently recheck the
    /// publication and attested home before changing any metadata.
    pub(in crate::memory) fn home_component(
        &self,
        binding_id: Uuid,
        host: Option<Uuid>,
        client: Option<Uuid>,
    ) -> super::control_plane::cutover_roster::Result<Uuid> {
        use super::control_plane::cutover_roster::{runtime::RuntimePin, Error};
        let config = self.preparation(binding_id).ok_or(Error::Unavailable)?;
        RuntimePin::acquire(&config.root, &config.identity, &config.head)?
            .home_component(host, client)
    }
    pub(crate) fn pool(&self) -> &PgPool {
        &self.composition.pool
    }
    pub(crate) fn enabled(&self) -> bool {
        matches!(
            self.composition.selection,
            AuthoritySelection::OwnedFixture | AuthoritySelection::Serving
        )
    }
    pub(crate) fn is_serving(&self) -> bool {
        self.composition.selection == AuthoritySelection::Serving
    }
    /// The fixture_only value an enabled root admits; fixture and real
    /// bindings never cross between a fixture and a serving process.
    pub(crate) fn fixture(&self) -> bool {
        self.composition.selection == AuthoritySelection::OwnedFixture
    }
    pub(crate) fn selection(&self) -> AuthoritySelection {
        self.composition.selection
    }
    pub(crate) fn store(&self) -> ItemStore {
        ItemStore::with_context(self.clone())
    }
    /// Pool clones share the same SQLx allocation; identical URLs or caller IDs
    /// do not establish identity. Never compare or expose connection secrets.
    pub(crate) fn same_context(&self, other: &Self) -> bool {
        self.composition.selection == other.composition.selection
            && std::ptr::eq(self.pool().options(), other.pool().options())
            && match (&self.composition.import, &other.composition.import) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
            && match (
                &self.composition.preparation,
                &other.composition.preparation,
            ) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preparation_tests;
