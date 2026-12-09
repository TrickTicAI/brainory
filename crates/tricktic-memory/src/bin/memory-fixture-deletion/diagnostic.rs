//! Static codes only; never forward SQL diagnostics, paths or input contents.
use anyhow::Result;

#[derive(Debug, thiserror::Error)]
#[error("fixture_deletion:{stage}:{cause}")]
struct Diagnostic {
    stage: &'static str,
    cause: &'static str,
}

pub(super) trait At<T> {
    fn at(self, stage: &'static str) -> Result<T>;
}
impl<T, E: Into<anyhow::Error>> At<T> for std::result::Result<T, E> {
    fn at(self, stage: &'static str) -> Result<T> {
        self.map_err(|error| {
            let error = error.into();
            if error.is::<Diagnostic>() {
                return error;
            }
            let cause = match error.downcast_ref::<sqlx::Error>() {
                Some(sqlx::Error::Database(db)) if db.code().as_deref() == Some("42501") => {
                    "database_permission"
                }
                Some(sqlx::Error::RowNotFound) => "missing_row",
                Some(_) => "database",
                None => "failed",
            };
            anyhow::Error::new(Diagnostic { stage, cause })
        })
    }
}

pub(super) fn render(error: anyhow::Error) -> String {
    match error.downcast_ref::<Diagnostic>() {
        Some(diagnostic) => diagnostic.to_string(),
        None => "fixture_deletion:guard:failed".into(),
    }
}

pub(super) fn failed(stage: &'static str) -> anyhow::Error {
    anyhow::Error::new(Diagnostic {
        stage,
        cause: "failed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_drops_raw_values_and_keeps_only_static_stage_and_class() {
        let result: Result<()> = Err(anyhow::anyhow!("private synthetic path and row body"));
        assert_eq!(
            render(result.at("receipt_write").unwrap_err()),
            "fixture_deletion:receipt_write:failed"
        );
        assert_eq!(
            render(anyhow::anyhow!("postgres://private.example/fixture")),
            "fixture_deletion:guard:failed"
        );
        let result: std::result::Result<(), sqlx::Error> = Err(sqlx::Error::RowNotFound);
        assert_eq!(
            render(result.at("item_lookup").unwrap_err()),
            "fixture_deletion:item_lookup:missing_row"
        );
    }

    #[test]
    fn outer_context_does_not_hide_precise_inner_static_stage() {
        let result: Result<()> = Err(anyhow::anyhow!("discarded"));
        assert_eq!(
            render(result.at("family_graph").at("cleanup").unwrap_err()),
            "fixture_deletion:family_graph:failed"
        );
    }
}
