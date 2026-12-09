use super::*;
use serde_json::json;
#[test]
fn jev_wire_is_typed_bounded_and_has_no_score_conversion() {
    let record = crate::memory::domain::tests::record();
    let candidates = vec![wire::Candidate::from_record(&record)];
    let body = wire::request("synthetic task", &candidates).unwrap();
    let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(request["model"], MODEL);
    assert_eq!(request["questions"]["candidate_0"]["type"], "choice");
    let reply = json!({"model":MODEL,"usage":{"input_tokens":20},"answers":{
        "candidate_0":{"type":"choice","choice":"include","confidence":0.98}}});
    let decode = |v: &serde_json::Value| {
        wire::response(
            &serde_json::to_vec(v).unwrap(),
            &candidates,
            body.len() as u64,
        )
    };
    let (answers, tokens) = decode(&reply).unwrap();
    assert_eq!(tokens, 20);
    assert_eq!(answers[0].id, record.id);
    assert_eq!(answers[0].revision, record.revision);
    assert_eq!(answers[0].decision, Decision::Include);
    for (path, value) in [
        (vec!["model"], json!("unknown-model")),
        (vec!["usage", "input_tokens"], json!(999999)),
        (
            vec!["answers", "candidate_0", "choice"],
            json!("grant_scope"),
        ),
        (vec!["answers", "candidate_0", "confidence"], json!(1.1)),
    ] {
        let mut bad = reply.clone();
        let mut target = &mut bad;
        for key in path {
            target = &mut target[key];
        }
        *target = value;
        assert!(decode(&bad).is_err());
    }
    let mut unknown = reply.clone();
    unknown["answers"]["foreign_id"] = reply["answers"]["candidate_0"].clone();
    assert!(decode(&unknown).is_err());
    assert!(wire::response(&vec![b' '; wire::MAX_OUTPUT + 1], &candidates, 100).is_err());
    let mut oversized = candidates.clone();
    oversized[0].content = "x".repeat(wire::MAX_DOCUMENT + 1);
    assert!(wire::request("task", &oversized).is_err());
    assert!(wire::request("task", &vec![candidates[0].clone(); 9]).is_err());
}
#[test]
fn jev_configuration_is_off_and_requires_explicit_limits() {
    let mut c = Config::default();
    assert_eq!(c.mode, Mode::Off);
    assert!(management::validate(&c).is_ok());
    c.mode = Mode::Enabled;
    assert_eq!(management::validate(&c), Err(Error::Invalid));
    c.mode = Mode::Off;
    c.confidence_floor = f64::NAN;
    assert_eq!(management::validate(&c), Err(Error::Invalid));
}

#[tokio::test(start_paused = true)]
async fn jev_deadline_drops_the_only_transport_without_retry() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Pending(Arc<AtomicBool>);
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    #[async_trait::async_trait]
    impl wire::Transport for Pending {
        async fn send(
            &self,
            _: Vec<u8>,
            _: &crate::memory::providers::credentials::Material,
            _: Instant,
        ) -> Result<Vec<u8>> {
            let _d = Dropped(self.0.clone());
            std::future::pending().await
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let key = crate::memory::providers::credentials::Material(b"synthetic-test-only".to_vec());
    let result = wire::send_bounded(
        &Pending(dropped.clone()),
        vec![],
        &key,
        Instant::now() + Duration::from_millis(50),
    )
    .await;
    assert_eq!(result, Err(Error::Timeout));
    assert!(dropped.load(Ordering::SeqCst));
}
