use super::ade_routes_tests::owner;
use super::*;
#[tokio::test]
async fn benchmark_routes_and_scorecard_expose_only_aggregate_results() {
    let o = owner("project").await;
    let (status, empty) = o
        .dispatch("GET", "/api/v1/memory/scorecard/report", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty["projects"][0]["benchmarks"]["latest"].is_null());
    assert!(empty["projects"][0]["benchmarks"]["reason"]
        .as_str()
        .unwrap()
        .contains("on demand"));
    let set = Uuid::new_v4();
    let (status, frozen) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/benchmarks",
            None,
            json!({"version_id":set}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    assert_eq!(frozen["cases"], 0);
    let path = format!("/api/v1/memory/quality/benchmarks/{set}/runs");
    let (status, result) = o
        .dispatch(
            "POST",
            &path,
            None,
            json!({"run_id":Uuid::new_v4(),"setting":"lexical_v1"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["status"], "no_cases");
    assert_eq!(
        o.dispatch(
            "POST",
            &path,
            None,
            json!({"run_id":Uuid::new_v4(),"setting":"lexical_v1","release_commit":"invented"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, list) = o
        .dispatch(
            "GET",
            "/api/v1/memory/quality/benchmarks",
            None,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["sets"][0]["runs"][0]["id"], result["id"]);
    let (status, report) = o
        .dispatch("GET", "/api/v1/memory/scorecard/report", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["projects"][0]["benchmarks"], list);
}
