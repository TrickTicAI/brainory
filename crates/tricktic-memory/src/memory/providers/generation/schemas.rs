use super::*;
fn string(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
fn array(items: Value, max: usize) -> Value {
    json!({"type":"array","items":items,"maxItems":max})
}
fn object(properties: Value) -> Value {
    json!({"type":"object","required":properties.as_object().expect("fixed schema").keys().collect::<Vec<_>>(),"properties":properties,"additionalProperties":false})
}
/// EX-228: the Judge's reasons not to save a candidate ("" saves it).
pub const QUALITY_REJECTIONS: [&str; 4] = ["", "already_known", "not_lasting", "not_supported"];
/// The most facts one Writer call may return.
pub const DISTILL_FACTS: usize = 10;
pub(super) fn schema(mode: Mode) -> Value {
    match mode {
        // EX-185: at most three ids of the offered records, or none.
        Mode::TaskStartChoice => object(json!({"use":array(string(256),3)})),
        Mode::BoundedRecall => object(
            json!({"action":{"type":"string","enum":["search","read","follow","finish","abstain"]},"query":string(400),"id":string(256),"relation":{"type":"string","enum":["","decision_reason","resolution"]},"ids":array(string(256),6)}),
        ),
        // EX-202: a Writer part may hold several lessons; a reflection stays at three.
        Mode::Distill | Mode::Guidance => {
            object(json!({"facts":array(fact_schema(),DISTILL_FACTS)}))
        }
        Mode::Reflection => object(json!({"facts":array(fact_schema(),3)})),
        Mode::Entities => object(json!({"items":array(object(json!({"id":string(200),
            "entities":array(object(json!({"name":string(200),"kind":{"type":["string","null"],"enum":[null,"concept","project","feature","host","resource","repository","service","task","profile","skill","prompt","file","workflow","person"]},"aliases":array(string(200),8)})),5)
        })),50)})),
        Mode::Usefulness => object(
            json!({"verdict":{"type":"string","enum":["positive","negative","mixed","unknown"]},"score":{"type":"number","minimum":-1,"maximum":1},"reason":string(200)}),
        ),
        mode => {
            let mut properties = json!({"id":string(200),"score":{"type":"number","minimum":0,"maximum":1},"reason":string(200)});
            if mode == Mode::PromotionAudit {
                properties["approved"] = json!({"type":"boolean"});
            }
            if mode == Mode::Correction {
                properties["relationship"] = json!({"type":"string","enum":["contradicts","refines","equivalent","resolves","supersedes","unrelated","unsure"]});
            }
            let mut item = object(properties);
            if mode == Mode::Quality {
                // EX-228: whose words the lesson is, and Cognee's three
                // rejection reasons. Optional: earlier answers have neither.
                item["properties"]["owner_words"] = json!({"type":"boolean"});
                item["properties"]["rejection"] =
                    json!({"type":"string","enum":QUALITY_REJECTIONS});
            }
            object(json!({"results":array(item,BATCH_SIZE)}))
        }
    }
}

fn fact_schema() -> Value {
    let mut schema = object(json!({
        "title":string(220),"content":string(20_000),"summary":string(2_000),
        "tags":array(string(60),8),"kind":{"type":"string","enum":["semantic","procedural"]}
    }));
    // Strict transports require every field; null preserves legacy facts.
    let knowledge = object(json!({
        "version":{"type":"string","enum":["memory.formation.v1"]},
        "category":{"type":"string","enum":["decision","cause_effect","procedure","fact"]},
        "state":{"type":"string","enum":["accepted","proposed","supported","uncertain"]},
        "subject":string(2000),"claim":string(2000),
        "reasons":array(string(2000),12),"alternatives":array(string(2000),12),
        "conditions":array(string(2000),12),"exceptions":array(string(2000),12),
        "steps":array(string(2000),12),
        "evidence":array(object(json!({"source_id":string(2000),"quote":string(2000)})),12)
    }));
    // Constrain category/state pairs at generation time, not only after a
    // paid/subscription result reaches the worker. The recorded development
    // probe emitted cause_effect/accepted, which Knowledge correctly refused.
    let mut variants = Vec::new();
    for (category, states) in [
        ("decision", vec!["accepted", "proposed"]),
        ("cause_effect", vec!["supported", "uncertain"]),
        ("procedure", vec!["supported"]),
        ("fact", vec!["supported", "uncertain"]),
    ] {
        let mut variant = knowledge.clone();
        variant["properties"]["category"]["enum"] = json!([category]);
        variant["properties"]["state"]["enum"] = json!(states);
        variants.push(variant);
    }
    variants.push(json!({"type":"null"}));
    schema["properties"]["knowledge"] = json!({"anyOf":variants});
    schema["required"]
        .as_array_mut()
        .expect("fact fields")
        .push(json!("knowledge"));
    schema
}
