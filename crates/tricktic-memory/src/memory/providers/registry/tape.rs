//! EX-187: recorded provider answers for benchmark runs on a disposable copy.
//!
//! `TRICKTIC_PROVIDER_TAPE=record:<file>` answers embedding and rerank calls
//! from the provider and keeps each answer; `replay:<file>` answers them from
//! the file and sends nothing. Two passes over the same backup and case file
//! then see the same answers, so they give the same counts. An answer is found
//! by what was asked (surface, model and the exact input), so a changed prompt
//! or candidate list is a missing answer, reported as a failed call with the
//! subtype `not_recorded`, never a silent difference.
//!
//! The setting is refused unless the service's database is the disposable one
//! of `scripts/dev/with-test-database.py`: a serving install never answers
//! from a file.
use super::adapters::{Class, Failure, Reply, Report};
use super::*;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub const VARIABLE: &str = "TRICKTIC_PROVIDER_TAPE";
const FORMAT: &str = "memory.provider-tape/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Record,
    Replay,
}
pub struct Tape {
    mode: Mode,
    path: PathBuf,
    answers: Mutex<BTreeMap<String, Value>>,
}
static TAPE: OnceLock<Option<Arc<Tape>>> = OnceLock::new();

/// The process's recording, when the service was started with one.
pub(super) fn configured() -> Option<Arc<Tape>> {
    TAPE.get().cloned().flatten()
}

/// Reads the setting once at start. `Ok(None)` when it is not set.
pub fn configure(setting: Option<&str>, database_url: &str) -> anyhow::Result<Option<Mode>> {
    let tape = match setting.filter(|s| !s.is_empty()) {
        None => None,
        Some(value) => Some(Arc::new(open(value, database_url)?)),
    };
    let mode = tape.as_ref().map(|t| t.mode);
    TAPE.set(tape)
        .map_err(|_| anyhow::anyhow!("provider tape already configured"))?;
    Ok(mode)
}

fn open(value: &str, database_url: &str) -> anyhow::Result<Tape> {
    if !disposable(database_url) {
        anyhow::bail!("{VARIABLE} is accepted only on the disposable test database");
    }
    let (mode, path) = match value.split_once(':') {
        Some(("record", p)) => (Mode::Record, p),
        Some(("replay", p)) => (Mode::Replay, p),
        _ => anyhow::bail!("{VARIABLE} must be record:<file> or replay:<file>"),
    };
    Tape::new(mode, PathBuf::from(path))
}

impl Tape {
    /// A recording at `path`; the caller has checked the database.
    pub(in crate::memory) fn new(mode: Mode, path: PathBuf) -> anyhow::Result<Self> {
        Self::load(mode, path)
    }
}

impl Tape {
    fn load(mode: Mode, path: PathBuf) -> anyhow::Result<Tape> {
        if !path.is_absolute() {
            anyhow::bail!("{VARIABLE} needs an absolute file path");
        }
        let answers = match std::fs::read(&path) {
            Ok(bytes) => read(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && mode == Mode::Record => {
                BTreeMap::new()
            }
            Err(_) => anyhow::bail!("provider tape file is unreadable"),
        };
        Ok(Tape {
            mode,
            path,
            answers: Mutex::new(answers),
        })
    }
}

fn read(bytes: &[u8]) -> anyhow::Result<BTreeMap<String, Value>> {
    let v: Value =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("provider tape is not JSON"))?;
    if v["format_version"] != FORMAT {
        anyhow::bail!("provider tape has another format");
    }
    let answers = v["answers"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("provider tape has no answers"))?;
    Ok(answers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect())
}

/// The database of `with-test-database.py`: user and database `memory_test`
/// on the loopback port of its labelled container.
pub fn disposable(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    matches!(u.scheme(), "postgres" | "postgresql")
        && u.host_str() == Some("127.0.0.1")
        && u.username() == "memory_test"
        && u.path().trim_start_matches('/') == "memory_test"
}

/// What was asked, with object keys in a fixed order.
pub fn key(surface: Surface, model: &Model, input: &Value) -> String {
    fn canonical(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, v)| (k.clone(), canonical(v)))
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
            v => v.clone(),
        }
    }
    let asked = json!({"surface":surface,"provider":model.provider,"model":model.model,
        "model_revision":model.model_revision,"input":canonical(input)});
    hex::encode(Sha256::digest(asked.to_string().as_bytes()))
}

fn recorded(surface: Surface) -> bool {
    matches!(surface, Surface::Embedding | Surface::Rerank)
}

/// The adapter's call, or the tape's answer to it.
pub(super) async fn call(
    tape: Option<&Tape>,
    adapter: &dyn adapters::Adapter,
    permit: &crate::memory::ports::Permit<'_>,
    surface: Surface,
    model: &Model,
    credential: Option<&super::super::credentials::Material>,
    input: &Value,
) -> std::result::Result<Reply, Failure> {
    let tape = tape.filter(|_| recorded(surface));
    let Some(tape) = tape else {
        return adapter.call(permit, model, credential, input).await;
    };
    tape.answer(key(surface, model, input), || {
        adapter.call(permit, model, credential, input)
    })
    .await
}

impl Tape {
    async fn answer<F, Fut>(&self, key: String, live: F) -> std::result::Result<Reply, Failure>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<Reply, Failure>>,
    {
        let held = self.answers.lock().unwrap().get(&key).cloned();
        if let Some(answer) = held {
            return replayed(&answer).ok_or_else(not_recorded);
        }
        if self.mode == Mode::Replay {
            return Err(not_recorded());
        }
        let reply = live().await?;
        let entry = json!({"value":reply.value,"observed_model":reply.observed_model,
            "observed_revision":reply.observed_revision});
        let snapshot = {
            let mut answers = self.answers.lock().unwrap();
            answers.insert(key, entry);
            answers.clone()
        };
        // A recording that cannot be written is a failed run, never a silent gap.
        write(&self.path, &snapshot).map_err(|_| {
            Failure::Reported(Report {
                class: Class::Unavailable,
                subtype: "tape_unwritable",
                terminal_reason: None,
                api_error: None,
                api_status: None,
                check: None,
                reset_at: None,
            })
        })?;
        Ok(reply)
    }
}

fn replayed(answer: &Value) -> Option<Reply> {
    Some(Reply {
        value: answer.get("value")?.clone(),
        observed_model: answer.get("observed_model")?.as_str()?.to_owned(),
        billed_tokens: None,
        observed_revision: answer.get("observed_revision")?.as_str()?.to_owned(),
        // Nothing was sent: the provider billed nothing for a replayed answer.
        cost: Cost::Observed { microusd: 0 },
    })
}

fn not_recorded() -> Failure {
    Failure::Reported(Report {
        class: Class::Unavailable,
        subtype: "not_recorded",
        terminal_reason: None,
        api_error: None,
        api_status: None,
        check: None,
        reset_at: None,
    })
}

fn write(path: &Path, answers: &BTreeMap<String, Value>) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let body = serde_json::to_vec(&json!({"format_version":FORMAT,"answers":answers}))?;
    let pending = path.with_extension("pending");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&pending)?;
    file.write_all(&body)?;
    file.sync_all()?;
    std::fs::rename(&pending, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> Model {
        serde_json::from_value(
            json!({"provider":"fixture","model":"m","model_revision":"r",
            "catalog_revision":"c","capability":"rerank","endpoint":"https://provider.invalid/v1",
            "region":"r","placement":"cloud","parameters":{},"credential":null,"space":null}),
        )
        .unwrap()
    }
    fn reply(score: f64) -> Reply {
        Reply {
            value: json!({"scores":[{"id":"a","score":score}]}),
            observed_model: "m".into(),
            billed_tokens: None,
            observed_revision: "r".into(),
            cost: Cost::Observed { microusd: 7 },
        }
    }

    #[test]
    fn only_the_disposable_test_database_accepts_a_tape() {
        assert!(disposable(
            "postgres://memory_test:x@127.0.0.1:55432/memory_test"
        ));
        for url in [
            "postgres://memory_service:x@127.0.0.1:5432/tricktic_memory",
            "postgres://memory_test:x@10.0.0.2:55432/memory_test",
            "postgres://memory_test:x@127.0.0.1:55432/tricktic_memory",
            "not a url",
        ] {
            assert!(!disposable(url), "{url}");
            assert!(open("record:/tmp/x.json", url).is_err());
        }
    }

    #[test]
    fn the_key_names_what_was_asked_not_how_it_was_written() {
        let m = model();
        let a = key(
            Surface::Rerank,
            &m,
            &json!({"query":"q","documents":[{"id":"a","text":"t"}]}),
        );
        let b = key(
            Surface::Rerank,
            &m,
            &json!({"documents":[{"text":"t","id":"a"}],"query":"q"}),
        );
        assert_eq!(a, b);
        let other = key(
            Surface::Rerank,
            &m,
            &json!({"query":"q2","documents":[{"id":"a","text":"t"}]}),
        );
        assert_ne!(a, other);
        assert_ne!(
            a,
            key(
                Surface::Embedding,
                &m,
                &json!({"query":"q","documents":[{"id":"a","text":"t"}]})
            )
        );
    }

    #[tokio::test]
    async fn a_recording_replays_the_same_answer_and_a_missing_one_fails_as_not_recorded() {
        let dir = std::env::temp_dir().join(format!("tape-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("tape.json");
        let url = "postgres://memory_test:x@127.0.0.1:1/memory_test";
        let recorder = open(&format!("record:{}", file.display()), url).unwrap();
        let first = recorder
            .answer("k1".into(), || async { Ok(reply(0.8)) })
            .await
            .unwrap();
        assert_eq!(first.value["scores"][0]["score"], 0.8);
        // Recorded once: a second ask is answered from the recording.
        let again = recorder
            .answer("k1".into(), || async { Ok(reply(0.1)) })
            .await
            .unwrap();
        assert_eq!(again.value["scores"][0]["score"], 0.8);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let replay = open(&format!("replay:{}", file.display()), url).unwrap();
        let live_called = std::sync::atomic::AtomicBool::new(false);
        let answer = replay
            .answer("k1".into(), || async {
                live_called.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(reply(0.2))
            })
            .await
            .unwrap();
        assert_eq!(answer.value["scores"][0]["score"], 0.8);
        assert!(matches!(answer.cost, Cost::Observed { microusd: 0 }));
        let missing = replay
            .answer("k2".into(), || async { Ok(reply(0.3)) })
            .await;
        assert!(matches!(missing, Err(Failure::Reported(r)) if r.subtype == "not_recorded"));
        assert!(!live_called.load(std::sync::atomic::Ordering::SeqCst));
        // A provider failure while recording is not recorded.
        let failed = recorder
            .answer("k3".into(), || async { Err(Failure::Quota) })
            .await;
        assert!(matches!(failed, Err(Failure::Quota)));
        assert!(!read(&std::fs::read(&file).unwrap())
            .unwrap()
            .contains_key("k3"));
        assert!(open(
            &format!("replay:{}", dir.join("absent.json").display()),
            url
        )
        .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
