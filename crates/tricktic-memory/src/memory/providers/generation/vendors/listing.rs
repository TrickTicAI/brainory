//! The models a vendor key can use right now (EX-37): the vendor's own
//! model list, which the key check already requests, read this time. It
//! is what the connected account is offered, each with the vendor's name for
//! it. Vendors publish no price there and the service keeps none (ADR 0004):
//! a listed model has no price.
use super::*;
use crate::memory::providers::catalog::{Listed, Source, Unlisted};

const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_MODELS: usize = 2000;

pub struct VendorModels {
    pub(super) vendor: Vendor,
    pub(super) url: String,
    pub(super) placement: Placement,
}
/// Model IDs that name another kind of service than text generation, where
/// the vendor's list does not say what a model does. It only keeps the page
/// short: a model that slips through fails its live test, and nothing that
/// can write is named like these.
fn other_service(vendor: Vendor, id: &str) -> bool {
    let (starts, contains): (&[&str], &[&str]) = match vendor {
        Vendor::OpenAi => (
            &[
                "text-embedding",
                "tts",
                "whisper",
                "dall-e",
                "gpt-image",
                "omni-moderation",
                "sora",
                "babbage",
                "davinci",
            ],
            &[
                "-tts",
                "-transcribe",
                "-realtime",
                "-embedding",
                "-moderation",
            ],
        ),
        Vendor::Grok => (&[], &["imagine", "-image", "-video"]),
        // Gemini says which models generate text; Anthropic lists only those.
        Vendor::Gemini | Vendor::Anthropic => (&[], &[]),
    };
    starts.iter().any(|p| id.starts_with(p)) || contains.iter().any(|p| id.contains(p))
}
impl Vendor {
    /// The largest page each vendor serves, so one request holds the list.
    fn page(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Gemini => Some(("pageSize", "1000")),
            Self::Anthropic => Some(("limit", "1000")),
            Self::OpenAi | Self::Grok => None,
        }
    }
    /// Model ID and display name of each listed model that can generate.
    fn listed(self, v: &Value) -> Option<Vec<(String, String)>> {
        let entries = match self {
            Self::Gemini => v["models"].as_array()?,
            _ => v["data"].as_array()?,
        };
        if entries.len() > MAX_MODELS {
            return None;
        }
        Some(
            entries
                .iter()
                .filter_map(|e| {
                    let (id, name) = match self {
                        Self::OpenAi | Self::Grok => (e["id"].as_str()?, None),
                        Self::Anthropic => (e["id"].as_str()?, e["display_name"].as_str()),
                        Self::Gemini => {
                            let methods = e["supportedGenerationMethods"].as_array()?;
                            if !methods.iter().any(|m| m == "generateContent") {
                                return None;
                            }
                            (
                                e["name"].as_str()?.strip_prefix("models/")?,
                                e["displayName"].as_str(),
                            )
                        }
                    };
                    let name = name
                        .filter(|n| {
                            !n.is_empty() && n.len() <= 80 && n.chars().all(|c| !c.is_control())
                        })
                        .unwrap_or(id);
                    (well_formed(id) && !other_service(self, id))
                        .then(|| (id.to_owned(), name.to_owned()))
                })
                .collect(),
        )
    }
}
#[async_trait::async_trait]
impl Source for VendorModels {
    fn credential(&self) -> &'static str {
        self.vendor.account()
    }
    /// Vendors publish no price list this service reads.
    async fn prices(&self) -> std::result::Result<Vec<Listed>, Unlisted> {
        Ok(vec![])
    }
    async fn account(&self, key: &Material) -> std::result::Result<Vec<Listed>, Unlisted> {
        let client = adapters::client_at(&self.url, self.placement, Duration::from_secs(8))
            .await
            .map_err(|_| Unlisted::Unavailable)?;
        let mut request = self
            .vendor
            .authorize(client.get(&self.url), key)
            .map_err(|_| Unlisted::Credentials)?;
        if let Some(page) = self.vendor.page() {
            request = request.query(&[page]);
        }
        let mut response = request.send().await.map_err(|_| Unlisted::Unavailable)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Unlisted::Credentials),
            _ => return Err(Unlisted::Unavailable),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Unlisted::Unavailable)? {
            if body.len() + chunk.len() > MAX_LIST_BYTES {
                return Err(Unlisted::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body).map_err(|_| Unlisted::Unavailable)?;
        let listed = self.vendor.listed(&value).ok_or(Unlisted::Unavailable)?;
        Ok(listed
            .into_iter()
            .map(|(model, name)| Listed {
                kind: crate::memory::providers::catalog::Kind::Generation,
                price: None,
                model,
                // The request contract, as the adapter's catalog names it.
                revision: self.vendor.revision().into(),
                name,
                structured_output: true,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(vendor: Vendor, list: Value) -> Vec<(String, String)> {
        vendor.listed(&list).unwrap()
    }
    #[test]
    fn each_vendors_own_list_is_read_into_model_ids_and_names() {
        let open = json!({"object":"list","data":[{"id":"gpt-4.1-mini","object":"model"},{"id":"bad id"}]});
        assert_eq!(
            names(Vendor::OpenAi, open.clone()),
            [("gpt-4.1-mini".to_owned(), "gpt-4.1-mini".to_owned())]
        );
        assert_eq!(names(Vendor::Grok, open).len(), 1);
        let anthropic = json!({"data":[{"type":"model","id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5"}],"has_more":false});
        assert_eq!(
            names(Vendor::Anthropic, anthropic),
            [("claude-haiku-5-5".to_owned(), "Claude Haiku 5.5".to_owned())]
        );
        // Gemini names a model by its path and lists models that cannot
        // generate; those are left out.
        let gemini = json!({"models":[
            {"name":"models/gemini-3.8-flash","displayName":"Gemini 3.8 Flash","supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-embedding-9","displayName":"Embedding","supportedGenerationMethods":["embedContent"]},
            {"name":"tunedModels/other","supportedGenerationMethods":["generateContent"]}]});
        assert_eq!(
            names(Vendor::Gemini, gemini),
            [("gemini-3.8-flash".to_owned(), "Gemini 3.8 Flash".to_owned())]
        );
        // Other kinds of service on the same list are not offered for writing.
        let mixed = json!({"data":[{"id":"gpt-4.1-mini"},{"id":"text-embedding-9-small"},
            {"id":"gpt-5.6-luna-tts"},{"id":"whisper-2"},{"id":"o9"}]});
        assert_eq!(
            names(Vendor::OpenAi, mixed)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            ["gpt-4.1-mini", "o9"]
        );
        let grok = json!({"data":[{"id":"grok-4.7"},{"id":"grok-imagine-image-2"}]});
        assert_eq!(names(Vendor::Grok, grok).len(), 1);
        // Something that is not a list is no list, never an empty one.
        for vendor in Vendor::ALL {
            assert!(vendor.listed(&json!({"error":{"message":"x"}})).is_none());
        }
    }
    #[test]
    fn a_stand_in_vendor_is_only_ever_on_this_computer() {
        let adapter = || {
            VendorGeneration::new(
                Vendor::OpenAi,
                crate::memory::providers::catalog::Book::new(Default::default()),
            )
        };
        for refused in [
            "http://192.0.2.1:8080/v1/responses",
            "https://127.0.0.1:8080/v1/responses",
            "http://example.com/v1/responses",
            "http://localhost.example.com/v1/responses",
        ] {
            assert!(adapter().local(refused).is_err(), "{refused}");
        }
        let address = "http://127.0.0.1:8080/openai/v1/responses";
        assert!(adapter().local(address).is_ok());
        for refused in [
            "http://192.0.2.1:8080/v1/responses",
            "https://127.0.0.1:8080/v1/responses",
        ] {
            assert!(VendorGeneration::local_models(Vendor::OpenAi, refused).is_err());
        }
        let list = VendorGeneration::local_models(Vendor::OpenAi, address).unwrap();
        assert_eq!(list.url, "http://127.0.0.1:8080/openai/v1/models");
        assert_eq!(list.credential(), "openai");
        // The real list is read from the vendor's own address.
        assert_eq!(
            VendorGeneration::models(Vendor::OpenAi).unwrap().url,
            "https://api.openai.com/v1/models"
        );
    }
}
