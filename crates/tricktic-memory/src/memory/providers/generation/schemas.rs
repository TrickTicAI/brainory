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
    build_schema(mode, false)
}

pub(super) fn anthropic_schema(mode: Mode) -> Value {
    build_schema(mode, true)
}

fn build_schema(mode: Mode, compact_formation: bool) -> Value {
    match mode {
        // EX-185: at most three ids of the offered records, or none.
        Mode::TaskStartChoice => object(json!({"use":array(string(256),3)})),
        Mode::BoundedRecall => object(
            json!({"action":{"type":"string","enum":["search","read","follow","finish","abstain"]},"query":string(400),"id":string(256),"relation":{"type":"string","enum":["","decision_reason","resolution"]},"ids":array(string(256),6)}),
        ),
        // EX-202: a Writer part may hold several lessons; a reflection stays at three.
        Mode::Distill => object(json!({
            "owner_corrections": array(object(json!({
                "message": string(6), "prefix": string(160), "focus":string(120), "subject": string(120), "replaces":{"type":"boolean"},
                "lifetime":{"type":"string","enum":["enduring", "conditional", "temporary"]},
                "reach":{"type":"string","enum":["everywhere", "project"]},
                "portable":{"type":"boolean"}
            })), 64),
            "facts": array(fact_schema(compact_formation), DISTILL_FACTS)
        })),
        Mode::Guidance => {
            object(json!({"facts":array(fact_schema(compact_formation),DISTILL_FACTS)}))
        }
        Mode::Reflection => object(json!({"facts":array(fact_schema(compact_formation),3)})),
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

fn fact_schema(compact_formation: bool) -> Value {
    let mut properties = json!({
        "version":{"type":"string","enum":["memory.formation.v1"]},
        "subject":string(2000),"claim":string(2000),
        "reasons":array(string(2000),12),"alternatives":array(string(2000),12),
        "conditions":array(string(2000),12),"exceptions":array(string(2000),12),
        "steps":array(string(2000),12),
        "evidence":array(object(json!({"source_id":string(2000),"quote":string(2000)})),12)
    });
    let pairs: &[(&str, &[&str])] = &[
        ("decision", &["accepted", "proposed"]),
        ("cause_effect", &["supported", "uncertain"]),
        ("procedure", &["supported"]),
        ("fact", &["supported", "uncertain"]),
    ];
    let mut variants = Vec::new();
    if compact_formation {
        // Anthropic compiles the schema into a grammar. Give it one copy of
        // the evidence object and encode only valid pairs in a single enum.
        let labels: Vec<_> = pairs
            .iter()
            .flat_map(|(category, states)| {
                states
                    .iter()
                    .map(move |state| format!("{category}/{state}"))
            })
            .collect();
        properties["category_state"] = json!({"type":"string","enum":labels,
            "description":"The knowledge category and its state as one category/state label."});
        variants.push(object(properties));
    } else {
        for (category, states) in pairs {
            properties["category"] = json!({"type":"string","enum":[category]});
            properties["state"] = json!({"type":"string","enum":states});
            variants.push(object(properties.clone()));
        }
    }
    variants.push(json!({"type":"null"}));
    let mut fact = object(json!({
        "title":string(220),"content":string(20_000),"summary":string(2_000),
        "tags":array(string(60),8),"kind":{"type":"string","enum":["semantic","procedural"]}
    }));
    fact["properties"]["knowledge"] = json!({"anyOf":variants});
    fact["required"]
        .as_array_mut()
        .expect("fact fields")
        .push(json!("knowledge"));
    fact
}
