//! One low-effort text turn for the task-start chooser. Local labels avoid
//! making the model copy long memory IDs under the lookup deadline.
use super::*;

pub(super) const FORMAT: &str = r#"Return only a JSON object of the form {"use":["n1"]}, or {"use":[]} for no match. Use only record labels supplied in this request."#;

pub(super) fn evidence(request: &Request) -> std::result::Result<Vec<u8>, Failure> {
    let mut evidence = request.evidence.clone();
    for (index, record) in evidence["records"]
        .as_array_mut()
        .ok_or(Failure::Unavailable)?
        .iter_mut()
        .enumerate()
    {
        if record["id"].as_str().is_none() {
            return Err(Failure::Unavailable);
        }
        record["id"] = json!(format!("n{}", index + 1));
    }
    serde_json::to_vec(&evidence).map_err(|_| Failure::Unavailable)
}

pub(super) fn output(input: &Value, result: &Value) -> std::result::Result<Value, &'static str> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Answer {
        #[serde(rename = "use")]
        labels: Vec<String>,
    }

    let text = result.as_str().ok_or("chooser_missing_answer")?;
    let answer: Answer = serde_json::from_str(text).map_err(|_| "chooser_answer_shape")?;
    if answer.labels.len() > 3 {
        return Err("chooser_answer_shape");
    }
    let offered = input["evidence"]["records"]
        .as_array()
        .ok_or("chooser_offer")?;
    let mut ids = Vec::new();
    for label in answer.labels {
        let index = (0..offered.len())
            .find(|i| label == format!("n{}", i + 1))
            .ok_or("chooser_unoffered_label")?;
        let id = offered[index]["id"].as_str().ok_or("chooser_offer")?;
        ids.push(id);
    }
    Ok(json!({"use":ids}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooser_translates_only_labels_from_this_offer() {
        let input = synthetic(Mode::TaskStartChoice);
        let wire: Value =
            serde_json::from_slice(&evidence(&request(&input).unwrap()).unwrap()).unwrap();
        assert_eq!(wire["records"][0]["id"], "n1");
        assert_eq!(
            wire["records"][0]["content"],
            input["evidence"]["records"][0]["content"]
        );
        assert_eq!(
            output(&input, &json!(r#"{"use":["n1"]}"#)),
            Ok(json!({"use":["setup"]}))
        );
        assert_eq!(
            output(&input, &json!(r#"{"use":[]}"#)),
            Ok(json!({"use":[]}))
        );
        for invalid in [
            r#"{"use":["setup"]}"#,
            r#"{"use":["n01"]}"#,
            r#"{"use":["n2"]}"#,
            r#"{"use":["n1","n1","n1","n1"]}"#,
            r#"{"use":[1]}"#,
            r#"{"use":[],"use":["n1"]}"#,
            r#"{"use":[],"reason":"extra"}"#,
            "no answer",
        ] {
            assert!(output(&input, &json!(invalid)).is_err());
        }
    }
}
