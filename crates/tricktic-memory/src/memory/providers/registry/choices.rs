//! What an owner can choose from (EX-32). Writer and Judge choices are the
//! connected account's own live model list; Search and Ranking choices ship
//! with the release. Listing a model neither tests nor selects it.
use super::*;
use crate::memory::{providers::catalog, retrieval::models};

impl Providers {
    pub(super) async fn catalogs(&self, a: &mut Access, force: bool) -> Result<Value> {
        let mut catalogs = Vec::new();
        for (id, adapter) in self.adapters.iter() {
            let live = adapter
                .listing()
                .and_then(|source| Some((source, self.catalog.as_ref()?)));
            let Some((source, book)) = live else {
                catalogs.push(json!({"provider":id,"source":"release","state":"listed",
                    "entries":adapter.catalog().iter().map(|e|self.entry(id, adapter.as_ref(), e, None)).collect::<Result<Vec<_>>>()?,
                    "message":"These models ship with this release."}));
                continue;
            };
            let account = book.credential(source);
            let key = self.listing_key(a, book, source).await?;
            let Some(key) = key else {
                catalogs.push(json!({"provider":id,"account":account,"source":"account","state":"no_account_key","entries":[],
                    "message":"Connect this account to see the models it offers."}));
                continue;
            };
            let listing = book.account(a.scope.tenant_id, source, &key, force).await;
            // The adapter decides what it can run (structured output); the
            // account decides what it may use. A price is not needed.
            let mut entries = Vec::new();
            for e in adapter.catalog() {
                if let Some(listed) = listing
                    .models
                    .iter()
                    .find(|l| l.model == e.model && l.revision == e.revision)
                {
                    entries.push(self.entry(id, adapter.as_ref(), &e, Some(listed))?);
                }
            }
            let message = match listing.state {
                catalog::State::Listed => "These are the structured-output models this account offers now. Test one before applying it.",
                catalog::State::Stale => "The provider's model list could not be fetched. This is the last list it returned.",
                catalog::State::Credentials => "The provider refused this account's key. Replace the key, then refresh.",
                catalog::State::Unavailable => "The provider's model list could not be fetched. Try again shortly; active models keep running.",
            };
            catalogs.push(json!({"provider":id,"account":account,"source":"account","state":listing.state,
                "listed_at":listing.listed_at.map(|t|t.to_string()),"entries":entries,"message":message}));
        }
        Ok(
            json!({"catalogs":catalogs,"message":"Only explicitly installed provider adapters are available."}),
        )
    }
    /// Refetches the provider price lists and this account's model lists now.
    pub(super) async fn refresh_catalogs(&self, a: &mut Access) -> Result<Value> {
        if let Some(book) = &self.catalog {
            book.refresh().await;
        }
        let body = self.catalogs(a, true).await?;
        let refreshed = body["catalogs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["source"] == "account")
            .map(|c| json!({"provider":c["provider"],"state":c["state"],"models":c["entries"].as_array().map_or(0, Vec::len)}))
            .collect::<Vec<_>>();
        Ok(json!({"refreshed":refreshed}))
    }
    fn entry(
        &self,
        provider: &str,
        adapter: &dyn adapters::Adapter,
        e: &adapters::CatalogEntry,
        listed: Option<&catalog::Listed>,
    ) -> Result<Value> {
        let mut value = serde_json::to_value(e)?;
        let surface = match e.capability {
            Capability::Embedding => Some(Surface::Embedding),
            Capability::Rerank => Some(Surface::Rerank),
            Capability::StructuredGeneration => None,
        };
        let model = e.endpoints.first().map(|endpoint| Model {
            provider: provider.into(),
            model: e.model.clone(),
            model_revision: e.revision.clone(),
            catalog_revision: e.catalog_revision.clone(),
            parameters: Default::default(),
            capability: e.capability,
            placement: endpoint.placement,
            endpoint: endpoint.url.clone(),
            region: endpoint.region.clone(),
            credential: None,
            space: None,
        });
        value["billing"] = json!(if model.as_ref().is_some_and(|m| adapter.flat_rate(m)) {
            "subscription"
        } else {
            "metered"
        });
        if let Some(listed) = listed {
            value["name"] = json!(listed.name);
            value["price"] = json!(listed.price);
        }
        if let Some(c) = surface
            .zip(model.as_ref())
            .and_then(|(s, m)| models::calibrated(s, m))
        {
            value["calibration"] = json!({"space_model":c.space_model,"noise_floor":c.calibration.noise_floor,
                "threshold":c.calibration.threshold,"keep_lexical":c.calibration.keep_lexical,"rerank_order":c.calibration.rerank_order});
        }
        Ok(value)
    }
}
