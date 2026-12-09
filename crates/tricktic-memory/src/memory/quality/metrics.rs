use super::*;
/// EXUSE-39 denominators include abstentions and unjudged returned items.
#[derive(Default, Serialize)]
pub struct Counts {
    pub cases: usize,
    pub empty_cases: usize,
    pub positive_at_1: usize,
    pub negative_top3_cases: usize,
    pub unjudged_at_3: usize,
    pub positive_at_3: usize,
    pub negative_at_3: usize,
    pub mixed_at_3: usize,
    pub returned_at_3: usize,
    pub positive_hit_cases: usize,
}
impl Counts {
    pub fn add(&mut self, labels: &Value, ids: &[String]) {
        self.cases += 1;
        self.empty_cases += usize::from(ids.is_empty());
        self.positive_at_1 += usize::from(ids.first().is_some_and(|id| labels[id] == "positive"));
        self.negative_top3_cases +=
            usize::from(ids.iter().take(3).any(|id| labels[id] == "negative"));
        self.positive_at_3 += ids
            .iter()
            .take(3)
            .filter(|id| labels[*id] == "positive")
            .count();
        self.negative_at_3 += ids
            .iter()
            .take(3)
            .filter(|id| labels[*id] == "negative")
            .count();
        self.mixed_at_3 += ids
            .iter()
            .take(3)
            .filter(|id| labels[*id] == "mixed")
            .count();
        self.returned_at_3 += ids.len().min(3);
        self.positive_hit_cases +=
            usize::from(ids.iter().take(3).any(|id| labels[id] == "positive"));
        self.unjudged_at_3 += ids
            .iter()
            .take(3)
            .filter(|id| {
                !["positive", "negative", "mixed"]
                    .contains(&labels[*id].as_str().unwrap_or("unknown"))
            })
            .count();
    }
    pub fn report(&self) -> Value {
        let mut v = json!(self);
        v["p_at_1"] =
            json!((self.cases > 0).then(|| self.positive_at_1 as f64 / self.cases as f64));
        v["judged_negative_in_top3_rate"] =
            json!((self.cases > 0).then(|| self.negative_top3_cases as f64 / self.cases as f64));
        v["p_at_3"] =
            json!((self.cases > 0).then(|| self.positive_at_3 as f64 / (self.cases * 3) as f64));
        v["empty_rate"] =
            json!((self.cases > 0).then(|| self.empty_cases as f64 / self.cases as f64));
        v["positive_hit_rate"] =
            json!((self.cases > 0).then(|| self.positive_hit_cases as f64 / self.cases as f64));
        v["judged_coverage_at_3"] = json!((self.returned_at_3 > 0)
            .then(|| (self.returned_at_3 - self.unjudged_at_3) as f64 / self.returned_at_3 as f64));
        v
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn judged_denominators_include_empty_and_unknown() {
        let mut c = Counts::default();
        assert!(c.report()["p_at_1"].is_null());
        let l = json!({"good":"positive","bad":"negative"});
        c.add(&l, &["good".into(), "bad".into()]);
        c.add(&l, &[]);
        c.add(&l, &["unknown".into()]);
        assert_eq!(c.report()["p_at_1"], 1.0 / 3.0);
        assert_eq!(c.report()["judged_negative_in_top3_rate"], 1.0 / 3.0);
    }
}
