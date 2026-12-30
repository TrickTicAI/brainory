//! What a briefing rests on, kept until its reply is out (EX-295). A write in
//! the project moves its snapshot number. That alone neither repeats nor ends a
//! briefing: only a change of what it rests on does, by the rule of a recall.
use super::*;

pub(super) struct Kept {
    pub request: ComposeRequest,
    pub published: Option<reference::Published>,
    /// The board unit or task this briefing is about, as its adapter gave it.
    pub adapted: Option<SourceRef>,
    pub recall: crate::memory::retrieval::Kept,
}
impl Context {
    /// `a` holds the project's shared lock, so the answer holds until it ends.
    /// The sources themselves are checked by `sources::validate`, as always.
    /// Only a plain briefing is kept. One with a composition or a researcher carries
    /// standing rules, the rulebook or the finds, which the direct recall does
    /// not compare; it still needs the exact number.
    pub(super) async fn still(&self, a: &mut Access, kept: &mut Kept) -> Result<bool> {
        let q = &kept.request;
        let adapter = adapters::resolve(a, &q.subject, &q.allowed_sensitivities).await?;
        Ok(adapter.map(|(_, source)| source) == kept.adapted
            && reference::published(a, q).await? == kept.published
            && self.retrieval.still(a, &mut kept.recall).await?)
    }
}

/// Tests write at these points of a briefing, without sleeps.
pub(super) async fn point(_name: &'static str) {
    #[cfg(test)]
    if let Ok(step) = POINT.try_with(Clone::clone) {
        step(_name).await;
    }
}
#[cfg(test)]
type Step = Arc<
    dyn Fn(&'static str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;
#[cfg(test)]
tokio::task_local! { pub(super) static POINT: Step; }
