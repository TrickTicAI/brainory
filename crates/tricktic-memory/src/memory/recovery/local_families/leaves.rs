use super::*;
use crate::memory::{
    jobs::family::Family,
    ports::{Model, Permit},
};
use serde_json::Value;
use std::sync::Arc;

struct NoModel;
#[async_trait::async_trait]
impl Model for NoModel {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, jobs::registry::Failure> {
        Err(jobs::registry::Failure::Unavailable)
    }
}
impl LocalFamilies {
    fn port(&self, family: &str) -> Option<Arc<dyn Family>> {
        let store = self.store.clone();
        Some(match family {
            capture::family::FAMILY => Arc::new(capture::Capture::new(store)),
            documents::family::FAMILY => Arc::new(documents::Documents::new(store)),
            local_sync::family::FAMILY => Arc::new(local_sync::LocalSync::new(store)),
            consolidation::family::FAMILY => Arc::new(consolidation::Consolidation::new(
                self.pool.clone(),
                self.selection,
                Arc::new(NoModel),
                Arc::new(NoModel),
            )),
            graph::family::FAMILY => Arc::new(graph::Graph::from_store(store)),
            reference::family::FAMILY => Arc::new(reference::References::from_store(store)),
            context::family::FAMILY => Arc::new(context::Context::new(store)),
            "D6.operational" => Arc::new(Evidence::new(store, true)),
            "D7.quality" => Arc::new(Evidence::new(store, false)),
            clients::family::FAMILY => Arc::new(clients::Fleet::new(store)),
            jobs::family::FAMILY => Arc::new(jobs::Worker::new(
                self.pool.clone(),
                self.selection,
                jobs::registry::Registry::default(),
            )),
            _ => return None,
        })
    }
    pub(super) async fn verify_leaf(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        family: &str,
    ) -> jobs::Result<State> {
        // D8's leaf requires count>0. Only an authenticated count can prove the
        // selected local database client set is empty; missing ack stays pending.
        if family == clients::family::FAMILY {
            let mut a = self.store.access(s, f, "memory.erase", true).await?;
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_clients c JOIN memory_item_erasure_fences e ON e.binding_id=c.binding_id AND e.lineage_id=c.id WHERE e.tenant_id=$1 AND e.binding_id=$2 AND e.job_id=$3")
                .bind(s.tenant_id).bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
            a.commit().await?;
            if count == 0 {
                return Ok(State::NoSelectedClients);
            }
        }
        let absent = match family {
            "D1.items_versions_sources" => self.store.verify_absent(s, f, job).await?,
            "D1.retrieval_derived" => {
                retrieval::Retrieval {
                    store: self.store.clone(),
                    provider: None,
                }
                .verify_derived_absent(s, f)
                .await?
            }
            "D2.candidates_reviews_approvals" => self.store.verify_write_absent(s, f, job).await?,
            registry::family::FAMILY => registry::family::verify_absent(&self.store, s, f, job)
                .await
                .map_err(provider_error)?,
            "D10.embeddings" => jobs::reindex::family::verify_absent(&self.store, s, f, job)
                .await
                .map_err(embedding_error)?,
            rerank::family::FAMILY => rerank::family::verify_absent(&self.store, s, f, job)
                .await
                .map_err(provider_error)?,
            _ => {
                self.port(family)
                    .ok_or(jobs::Error::Unavailable)?
                    .verify_absent(s, f, job)
                    .await?
            }
        };
        Ok(if absent {
            State::Absent
        } else {
            State::Pending
        })
    }
    /// false means no safe repair hook exists; never erase/reinsert a fence to
    /// retrigger D2 or fake a host cleanup acknowledgement.
    pub(super) async fn erase_leaf(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        family: &str,
    ) -> jobs::Result<bool> {
        match family {
            "D1.items_versions_sources" => {
                self.store.erase_batch(s, f, job, 100).await?;
            }
            "D1.retrieval_derived" => {
                retrieval::Retrieval {
                    store: self.store.clone(),
                    provider: None,
                }
                .invalidate(s, f)
                .await?;
            }
            "D2.candidates_reviews_approvals" => return Ok(false),
            registry::family::FAMILY => {
                registry::family::erase_batch(&self.store, s, f, job)
                    .await
                    .map_err(provider_error)?;
            }
            "D10.embeddings" => {
                jobs::reindex::family::erase_batch(&self.store, s, f, job)
                    .await
                    .map_err(embedding_error)?;
            }
            rerank::family::FAMILY => {
                rerank::family::erase_batch(&self.store, s, f, job)
                    .await
                    .map_err(provider_error)?;
            }
            _ => {
                self.port(family)
                    .ok_or(jobs::Error::Unavailable)?
                    .erase_batch(s, f, job)
                    .await?;
            }
        }
        Ok(true)
    }
}

fn provider_error(error: registry::Error) -> jobs::Error {
    match error {
        registry::Error::Denied => jobs::Error::Denied,
        registry::Error::NotFound => jobs::Error::NotFound,
        registry::Error::Conflict => jobs::Error::Conflict,
        registry::Error::Invalid => jobs::Error::Invalid,
        _ => jobs::Error::Unavailable,
    }
}
fn embedding_error(error: jobs::reindex::Error) -> jobs::Error {
    match error {
        jobs::reindex::Error::Denied => jobs::Error::Denied,
        jobs::reindex::Error::NotFound => jobs::Error::NotFound,
        jobs::reindex::Error::Conflict => jobs::Error::Conflict,
        jobs::reindex::Error::Invalid => jobs::Error::Invalid,
        _ => jobs::Error::Unavailable,
    }
}
