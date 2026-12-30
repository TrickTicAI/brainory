//! Opt-in standalone subscription worker configuration. Loading it neither
//! installs credentials nor changes a binding's assignments or authority.
use super::*;
use crate::memory::{
    providers::{
        catalog,
        credentials::Custody,
        embeddings, generation,
        registry::{adapters::Adapter, Providers},
        rerank,
    },
    retrieval::models,
};
use memory_protocol::memory::providers::Surface;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Host composition only: where the custody key and the pinned CLI live and
/// runtime directories. Writer and Judge models come from applied assignments:
/// they come from the release and from each provider's own list (EX-32).
/// No vendor and no price is named here (EX-45).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    contract: String,
    custody_key: PathBuf,
    /// Required while Claude subscription is offered.
    #[serde(default)]
    claude_executable: Option<PathBuf>,
    scratch_directory: PathBuf,
    /// Legacy host model pins are accepted but never used.
    #[serde(default, rename = "learning")]
    _learning: Option<serde_json::Value>,
    /// Hand-entered rates of profiles written before EX-32. Still accepted so
    /// an installed file keeps loading; never read, so nothing in it can expire.
    #[serde(default, rename = "rates")]
    _rates: Option<serde_json::Value>,
    #[serde(default, rename = "openrouter")]
    _openrouter: Option<serde_json::Value>,
    /// Vendors and hand-entered vendor prices of profiles written before
    /// EX-45. Still accepted so an installed file keeps loading; never read:
    /// every service installs the four vendors and keeps no price for their
    /// models (ADR 0004).
    #[serde(default, rename = "vendors")]
    _vendors: Option<serde_json::Value>,
    #[serde(default)]
    claude_subscription: ClaudeOffer,
    /// Installs the Codex subscription adapter and its device login (EX-33).
    #[serde(default)]
    codex_executable: Option<PathBuf>,
}
/// Claude subscription is for the owner's personal install only: Anthropic
/// does not permit a product to offer it to others. `off` removes the account
/// type; a release build removes it whatever the profile says. Codex
/// subscription is not affected.
#[derive(Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ClaudeOffer {
    #[default]
    Personal,
    Off,
}
/// The edition is fixed when the binary is built: `TRICKTIC_MEMORY_EDITION=release`
/// marks a build offered to others.
const EDITION: Option<&str> = option_env!("TRICKTIC_MEMORY_EDITION");
fn claude_offered(edition: Option<&str>, profile: ClaudeOffer) -> bool {
    edition != Some("release") && profile == ClaudeOffer::Personal
}
/// The provider lists every composed process reads prices from, and the
/// account lists (`accounts`) of the installed vendors and Codex.
fn price_book(accounts: BTreeMap<String, Arc<dyn catalog::Source>>) -> catalog::Book {
    // Unit tests never reach a provider; list fetching has its own tests
    // against a local server.
    #[cfg(test)]
    let sources = accounts;
    #[cfg(not(test))]
    let sources = {
        let mut sources = accounts;
        sources.insert(
            catalog::openrouter::SOURCE.to_owned(),
            Arc::new(catalog::openrouter::OpenRouter::default()) as Arc<dyn catalog::Source>,
        );
        sources
    };
    catalog::Book::new(sources)
}
/// Installs the release's Search and Ranking adapters and the adapters for
/// the account's own Writer and Judge models. Installing assigns nothing.
/// The release ships no price for any of them (ADR 0005): where the provider
/// lists the Search model, its listed price estimates a cost and no more.
fn install_adapters(
    adapters: &mut BTreeMap<String, Arc<dyn Adapter>>,
    book: &catalog::Book,
) -> Result<()> {
    install_search(adapters, book)?;
    adapters.insert(
        generation::LIVE_PROVIDER.into(),
        Arc::new(generation::OpenRouterLive::new(book.clone())),
    );
    Ok(())
}
fn install_search(
    adapters: &mut BTreeMap<String, Arc<dyn Adapter>>,
    book: &catalog::Book,
) -> Result<()> {
    let search =
        models::shipped(Surface::Embedding, embeddings::OPENROUTER_VOYAGE).ok_or(Error::Invalid)?;
    let mut embedding = embeddings::ApiEmbedding::openrouter_voyage(None);
    if let Some(listed_as) = search.listed_as {
        embedding = embedding.quoted(catalog::Quote::new(book.clone(), listed_as));
    }
    adapters.insert(embeddings::OPENROUTER_VOYAGE.into(), Arc::new(embedding));
    adapters.insert(
        rerank::OPENROUTER_PROVIDER.into(),
        Arc::new(rerank::RerankAdapter::openrouter_voyage(None)),
    );
    Ok(())
}
/// EX-274: the release's Search and Ranking adapters alone, opened with the
/// profile's custody, for indexing a disposable restored copy. No Writer,
/// Judge, subscription CLI, vendor or managed tool is installed, so nothing
/// built from these providers can call a generation model.
pub fn search_only_providers(context: RuntimeAuthority, path: &Path) -> Result<Providers> {
    if !context.enabled() {
        return Err(Error::Unavailable);
    }
    let profile = read_profile(path)?;
    let custody = Arc::new(Custody::load(&profile.custody_key).map_err(|_| Error::Unavailable)?);
    let book = price_book(BTreeMap::new());
    let mut adapters: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
    install_search(&mut adapters, &book)?;
    Ok(Providers::with_context(context, custody, adapters)
        .with_catalog(book)
        .with_shipped_search())
}
/// The OpenAI, Gemini, Grok and Anthropic model lists every service reads:
/// what a connected key lists is what that account is offered (ADR 0004).
/// No list is read until a key is connected.
fn vendor_lists() -> BTreeMap<String, Arc<dyn catalog::Source>> {
    let mut lists: BTreeMap<String, Arc<dyn catalog::Source>> = BTreeMap::new();
    for vendor in generation::Vendor::ALL {
        if let Some(list) = generation::VendorGeneration::models(vendor) {
            lists.insert(vendor.account().into(), Arc::new(list));
        }
    }
    lists
}
/// Installs the four vendor adapters. Installing assigns nothing and reaches
/// no vendor: one is used only once the owner connects its key and applies
/// one of its models. No price is installed with them.
fn install_vendors(adapters: &mut BTreeMap<String, Arc<dyn Adapter>>, book: &catalog::Book) {
    for vendor in generation::Vendor::ALL {
        adapters.insert(
            vendor.provider().into(),
            Arc::new(generation::VendorGeneration::new(vendor, book.clone())),
        );
    }
}
/// Use the same owner and filesystem checks as a service loading its provider profile.
pub fn repository_custody(path: &Path) -> Result<Arc<Custody>> {
    let profile = read_profile(path)?;
    Ok(Arc::new(
        Custody::load(&profile.custody_key).map_err(|_| Error::Unavailable)?,
    ))
}
fn read_profile(path: &Path) -> Result<Profile> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Unavailable)?;
    let meta = file.metadata().map_err(|_| Error::Unavailable)?;
    // SAFETY: geteuid has no arguments or preconditions.
    if !meta.is_file()
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > 65536
    {
        return Err(Error::Invalid);
    }
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() > 65536 {
        return Err(Error::Invalid);
    }
    let profile: Profile = serde_json::from_slice(&bytes)?;
    validate_profile(&profile, EDITION)?;
    Ok(profile)
}
/// Only host composition is validated here; applied models are checked per job.
fn validate_profile(profile: &Profile, _edition: Option<&str>) -> Result<()> {
    if profile.contract != "tricktic.memory.subscription-worker.v1"
        || !profile.custody_key.is_absolute()
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub async fn connect_learning(database_url: &str, path: &Path) -> Result<Worker> {
    connect_learning_with(database_url, path, false).await
}
pub async fn connect_learning_with(
    database_url: &str,
    path: &Path,
    serving: bool,
) -> Result<Worker> {
    let pool = connect_pool(database_url).await?;
    let context = authority(pool, serving);
    let (mut registry, providers) = configured_registry_with_context(context.clone(), path)?;
    super::bind_references(&mut registry)?;
    Ok(Worker::with_context(context, registry)?.with_safety(
        crate::memory::safety::Settings::from_env(Some(database_url), Some(providers.custody())),
    ))
}

/// API and worker load the same private configuration without provisioning any
/// assignment, credential, probe, policy or activation receipt.
pub fn configured_registry(pool: PgPool, path: &Path) -> Result<(registry::Registry, Providers)> {
    configured_registry_with_context(RuntimeAuthority::owned_fixture(pool), path)
}

pub fn configured_registry_with_context(
    context: RuntimeAuthority,
    path: &Path,
) -> Result<(registry::Registry, Providers)> {
    if !context.enabled() {
        return Err(Error::Unavailable);
    }
    let mut profile = read_profile(path)?;
    // Older consumer releases generated this exact bundle path. Adopt managed
    // maintenance in memory without rewriting host files, so old releases can
    // still read their original profile during recovery. Explicit paths stay.
    if profile.codex_executable.as_deref()
        == Some(Path::new("/opt/tricktic-memory/current/bin/codex"))
    {
        profile.codex_executable = None;
    }
    let custody = Arc::new(Custody::load(&profile.custody_key).map_err(|_| Error::Unavailable)?);
    // No rate card is installed and no call needs a price (ADR 0005).
    let mut adapters: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
    let mut claude_login = None;
    #[cfg(test)]
    let managed_root = profile.scratch_directory.join("managed-clis");
    #[cfg(not(test))]
    let managed_root = crate::memory::providers::managed::Manager::default_root()
        .map_err(|_| Error::Unavailable)?;
    let manager =
        crate::memory::providers::managed::Manager::new(managed_root, context.pool().clone())
            .map_err(|_| Error::Unavailable)?;
    let managed_codex = profile.codex_executable.is_none();
    let managed_claude =
        profile.claude_executable.is_none() && claude_offered(EDITION, profile.claude_subscription);
    // Unit fixtures only use injected release sources. Runtime composition
    // starts maintenance without a login or a model request.
    #[cfg(not(test))]
    {
        use crate::memory::providers::managed::Tool;
        let mut tools = vec![(Tool::Codex, managed_codex)];
        if claude_offered(EDITION, profile.claude_subscription) {
            tools.push((Tool::Claude, managed_claude));
        }
        manager.start(tools);
    }
    if claude_offered(EDITION, profile.claude_subscription) {
        let adapter = match profile.claude_executable {
            Some(executable) => {
                generation::ClaudeSubscription::new(executable, profile.scratch_directory.clone())
                    .map(|a| a.with_management(manager.clone()))
            }
            None => generation::ClaudeSubscription::managed(
                manager.clone(),
                profile.scratch_directory.clone(),
            ),
        }
        .map_err(|_| Error::Invalid)?;
        claude_login = Some(generation::ClaudeLogin::from_subscription(&adapter));
        adapters.insert(generation::SUBSCRIPTION_PROVIDER.into(), Arc::new(adapter));
    }
    let codex = Some(
        match profile.codex_executable {
            Some(executable) => generation::CodexSubscription::new(
                executable,
                profile.scratch_directory.clone(),
                context.pool().clone(),
                custody.clone(),
            )
            .map(|a| a.with_management(manager.clone())),
            None => generation::CodexSubscription::managed(
                manager.clone(),
                profile.scratch_directory.clone(),
                context.pool().clone(),
                custody.clone(),
            ),
        }
        .map_err(|_| Error::Invalid)?,
    );
    let mut lists = vendor_lists();
    if let Some(codex) = &codex {
        lists.insert(generation::CODEX_SOURCE.into(), Arc::new(codex.clone()));
    }
    let book = price_book(lists);
    let codex = codex.map(|c| c.with_catalog(book.clone()));
    if let Some(codex) = &codex {
        adapters.insert(generation::CODEX_PROVIDER.into(), Arc::new(codex.clone()));
    }
    install_adapters(&mut adapters, &book)?;
    install_vendors(&mut adapters, &book);
    let mut providers = Providers::with_context(context.clone(), custody, adapters)
        .with_catalog(book)
        .with_shipped_search()
        .with_managed_clis(manager, managed_codex, managed_claude);
    if let Some(codex) = codex {
        providers = providers.with_codex(codex);
    }
    if let Some(login) = claude_login {
        providers = providers.with_claude_login(login);
    }
    let (mut registry, providers) = learning_registry_with_context(context.clone(), providers)?;
    reindex::register_with(
        &mut registry,
        reindex::Reindex::with_context(context, providers.clone())
            .map_err(|_| Error::Unavailable)?,
    )?;
    Ok((registry, providers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    #[test]
    fn profile_requires_owned_private_bounded_regular_file_and_exact_contract() {
        let root = std::env::temp_dir().join(format!("memory-profile-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let path = root.join("profile.json");
        let model = serde_json::json!({
            "provider":"claude-subscription","model":"fixture-producer",
            "model_revision":"fixture-r1","catalog_revision":"fixture-c1",
            "parameters":{},"capability":"structured_generation","placement":"cloud",
            "endpoint":"https://fixture.invalid","region":"fixture","credential":null,"space":null
        });
        let rate = serde_json::json!({"model_revision":"fixture-r1",
            "input_microusd_per_million_tokens":1,"output_microusd_per_million_tokens":1,
            "expires_at":"2026-10-06T00:00:00Z"});
        let mut value = serde_json::json!({
            "contract":"tricktic.memory.subscription-worker.v1","custody_key":"/private/key",
            "claude_executable":"/private/claude","scratch_directory":"/private/scratch",
            "learning":{"producer":model,"judge":model},
            "rates":{"fixture-producer":rate,"fixture-judge":rate}
        });
        let write = |v: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(v).unwrap()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(&value);
        assert!(read_profile(&path).is_ok());
        let link = root.join("link");
        symlink(&path, &link).unwrap();
        assert!(read_profile(&link).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_profile(&path).is_err());
        value["contract"] = serde_json::json!("unknown");
        write(&value);
        assert!(read_profile(&path).is_err());
        std::fs::write(&path, vec![b' '; 65537]).unwrap();
        assert!(read_profile(&path).is_err());
        // Legacy pins never control adapter installation or model selection.
        value["contract"] = serde_json::json!("tricktic.memory.subscription-worker.v1");
        value["learning"]["judge"]["provider"] = serde_json::json!("anthropic-generation");
        write(&value);
        assert!(read_profile(&path).is_ok());
        // A vendor section written for EX-34 still loads and is not read:
        // an expired price or a vendor this release does not know refuses
        // nothing.
        value["vendors"] = serde_json::json!({"anthropic":{"rates":{"claude-haiku-5-5":{
            "model_revision":"anthropic.messages.2023-06-01.json-schema.v1",
            "input_microusd_per_million_tokens":100000,"output_microusd_per_million_tokens":500000,
            "expires_at":"2000-01-01T00:00:00Z"}}},"mistral":{"rates":{}}});
        write(&value);
        assert!(read_profile(&path).is_ok());
    }
    #[test]
    fn claude_subscription_is_personal_only_and_codex_is_not_affected() {
        let model = |provider: &str| {
            serde_json::json!({
                "provider":provider,"model":"fixture","model_revision":"r1","catalog_revision":"c1",
                "parameters":{},"capability":"structured_generation","placement":"cloud",
                "endpoint":"https://fixture.invalid","region":"fixture","credential":null,"space":null
            })
        };
        let profile = |producer: &str, judge: &str, extra: serde_json::Value| -> Profile {
            let mut value = serde_json::json!({
                "contract":"tricktic.memory.subscription-worker.v1","custody_key":"/private/key",
                "scratch_directory":"/private/scratch",
                "learning":{"producer":model(producer),"judge":model(judge)},
            });
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        };
        let (claude, codex) = (
            generation::SUBSCRIPTION_PROVIDER,
            generation::CODEX_PROVIDER,
        );
        let rate = serde_json::json!({"model_revision":"r1","input_microusd_per_million_tokens":1,
            "output_microusd_per_million_tokens":1,"expires_at":"2026-10-06T00:00:00Z"});
        let personal = serde_json::json!({"claude_executable":"/private/claude",
            "codex_executable":"/private/codex","rates":{"a":rate,"b":rate}});
        // A personal install offers both subscriptions, in any combination.
        assert!(claude_offered(None, ClaudeOffer::Personal));
        for (producer, judge) in [(claude, claude), (codex, codex), (claude, codex)] {
            assert!(validate_profile(&profile(producer, judge, personal.clone()), None).is_ok());
        }
        // A release build does not install Claude, regardless of ignored pins.
        assert!(!claude_offered(Some("release"), ClaudeOffer::Personal));
        for (producer, judge) in [(claude, claude), (claude, codex)] {
            let p = profile(producer, judge, personal.clone());
            assert!(validate_profile(&p, Some("release")).is_ok());
        }
        // The switch likewise controls installation, not legacy pin parsing.
        let mut off = personal.clone();
        off["claude_subscription"] = serde_json::json!("off");
        assert!(validate_profile(&profile(claude, codex, off.clone()), None).is_ok());
        // Codex is offered either way, with no Claude executable or rates.
        let codex_only = serde_json::json!({"codex_executable":"/private/codex"});
        for edition in [None, Some("release")] {
            assert!(validate_profile(&profile(codex, codex, off.clone()), edition).is_ok());
            assert!(validate_profile(&profile(codex, codex, codex_only.clone()), edition).is_ok());
        }
        // An absent adapter is checked at dispatch, never by a legacy pin.
        let claude_only = serde_json::json!({"claude_executable":"/private/claude",
            "rates":{"a":rate,"b":rate}});
        assert!(validate_profile(&profile(codex, codex, claude_only), None).is_ok());
    }
    #[test]
    fn every_service_installs_the_four_vendors_with_no_price_and_no_host_file_entry() {
        // No host file is read, and nothing here is a price.
        let book = price_book(vendor_lists());
        let mut adapters = BTreeMap::new();
        install_vendors(&mut adapters, &book);
        assert_eq!(
            adapters.keys().collect::<Vec<_>>(),
            [
                "anthropic-generation",
                "gemini-generation",
                "grok-generation",
                "openai-generation"
            ]
        );
        for vendor in generation::Vendor::ALL {
            let adapter = &adapters[vendor.provider()];
            // Each account's own list is where its models come from: none is
            // offered before a key is connected, and the account is known.
            assert!(adapter.catalog().is_empty(), "{vendor:?}");
            assert_eq!(adapter.listing(), Some(vendor.account()));
            assert_eq!(book.credential(vendor.account()), Some(vendor.account()));
            assert!(adapter.key_check(vendor.account()).is_some());
        }
    }
    #[test]
    fn rates_are_optional_and_an_expired_or_missing_rate_never_refuses_the_profile() {
        let root = std::env::temp_dir().join(format!("memory-profile-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let path = root.join("profile.json");
        let model = serde_json::json!({
            "provider":"claude-subscription","model":"fixture-producer",
            "model_revision":"fixture-r1","catalog_revision":"fixture-c1",
            "parameters":{},"capability":"structured_generation","placement":"cloud",
            "endpoint":"https://fixture.invalid","region":"fixture","credential":null,"space":null
        });
        let mut value = serde_json::json!({
            "contract":"tricktic.memory.subscription-worker.v1","custody_key":"/private/key",
            "claude_executable":"/private/claude","scratch_directory":"/private/scratch",
            "learning":{"producer":model,"judge":model}
        });
        let write = |v: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(v).unwrap()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(&value);
        assert!(read_profile(&path).is_ok());
        // The shape installed before EX-32, long past its 90 days.
        let stale = serde_json::json!({"model_revision":"fixture-r1","expires_at":"2000-01-01T00:00:00Z",
            "input_microusd_per_million_tokens":1,"output_microusd_per_million_tokens":1});
        value["rates"] = serde_json::json!({"fixture-producer":stale});
        value["openrouter"] = serde_json::json!({"embedding":{"model_revision":"old","microusd_per_million_tokens":1,"expires_at":"2000-01-01T00:00:00Z"}});
        write(&value);
        assert!(read_profile(&path).is_ok());
        value.as_object_mut().unwrap().remove("learning");
        write(&value);
        assert!(read_profile(&path).is_ok());
        value["unknown"] = serde_json::json!(true);
        write(&value);
        assert!(read_profile(&path).is_err());
    }
    #[test]
    fn release_adapters_run_without_any_price_rate_card_or_list() {
        let book = price_book(BTreeMap::new());
        let mut adapters = BTreeMap::new();
        install_adapters(&mut adapters, &book).unwrap();
        assert_eq!(adapters.len(), 3);
        let embedding = &adapters[embeddings::OPENROUTER_VOYAGE];
        assert_eq!(
            embedding.catalog()[0].model,
            embeddings::OPENROUTER_VOYAGE_MODEL
        );
        let rerank = &adapters[rerank::OPENROUTER_PROVIDER];
        assert_eq!(rerank.catalog()[0].model, rerank::OPENROUTER_MODEL);
        let m = memory_protocol::memory::providers::Model {
            provider: rerank::OPENROUTER_PROVIDER.into(),
            model: rerank::OPENROUTER_MODEL.into(),
            model_revision: rerank::OPENROUTER_REVISION.into(),
            catalog_revision: rerank::CATALOG.into(),
            parameters: Default::default(),
            capability: memory_protocol::memory::providers::Capability::Rerank,
            placement: memory_protocol::memory::providers::Placement::Cloud,
            endpoint: rerank::OPENROUTER_ENDPOINT.into(),
            region: rerank::REGION.into(),
            credential: None,
            space: None,
        };
        // No list was fetched and the release ships no price: Ranking and
        // Search still send, and neither has a cost to estimate.
        assert!(rerank.sends(&m, &rerank.synthetic_probe(&m)));
        assert_eq!(rerank.estimate(&m, &rerank.synthetic_probe(&m)), None);
        // EX-310: the cheaper model is installed beside it, after it.
        let lite = memory_protocol::memory::providers::Model {
            model: rerank::OPENROUTER_LITE_MODEL.into(),
            model_revision: rerank::OPENROUTER_LITE_REVISION.into(),
            ..m.clone()
        };
        assert_eq!(rerank.catalog()[1].model, lite.model);
        assert!(rerank.sends(&lite, &rerank.synthetic_probe(&lite)));
        assert_eq!(rerank.estimate(&lite, &rerank.synthetic_probe(&lite)), None);
        let search = embedding.catalog().remove(0);
        let mut s = memory_protocol::memory::providers::Model {
            provider: embeddings::OPENROUTER_VOYAGE.into(),
            model: search.model,
            model_revision: search.revision,
            catalog_revision: search.catalog_revision,
            parameters: [("dimensions".to_owned(), serde_json::json!(1024))].into(),
            capability: memory_protocol::memory::providers::Capability::Embedding,
            placement: memory_protocol::memory::providers::Placement::Cloud,
            endpoint: search.endpoints[0].url.clone(),
            region: search.endpoints[0].region.clone(),
            credential: None,
            space: None,
        };
        s.space = embeddings::space::identity(&s).ok();
        assert!(embedding.sends(&s, &embedding.synthetic_probe(&s)));
        assert_eq!(embedding.estimate(&s, &embedding.synthetic_probe(&s)), None);
        // A live Writer or Judge model is offered once the account lists it.
        assert!(adapters[generation::LIVE_PROVIDER].catalog().is_empty());
        assert_eq!(
            adapters[generation::LIVE_PROVIDER].listing(),
            Some("openrouter")
        );
    }
}
