//! A Writer selection is a pointer, never the text or the authority of a rule.
//! Publish from the revalidated capture before any Judge, copy or fact limit.
use super::*;
use crate::memory::store::items::validate_secondary_learning;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
mod backfill;
pub use backfill::run;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    // Omit on serialization to keep reviewed historical plan digests stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    prefix: String,
    subject: String,
    replaces: bool,
    lifetime: String,
    #[serde(default)]
    focus: String,
    /// EX-274: the Writer's reading of who the rule is for: "everywhere"
    /// (how agents work in any project) or "project". Older outputs and
    /// plans have none, which keeps the correction in its project.
    #[serde(default)]
    reach: String,
    /// EX-274: whether the words alone can be followed in an unrelated
    /// project. Both this and `reach` must agree before a rule leaves its
    /// project; older outputs and plans have neither.
    #[serde(default)]
    portable: bool,
}

fn normalized(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn hash(s: &str) -> String {
    Uuid::from_slice(&Sha256::digest(s.as_bytes())[..16])
        .expect("128-bit identity")
        .to_string()
}

/// A Writer fact keeps at most this much content. A longer owner turn is
/// mostly a pasted log or file, so it is not saved verbatim.
const MAX_TURN_BYTES: usize = 8192;
const USER: &str = "Earlier user: ";
const ASSISTANT: &str = "Earlier assistant: ";

fn fence(line: &str) -> bool {
    let line = line.strip_prefix("Result: ").unwrap_or(line).trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

// Captures made before the client quoted role labels in answers can hold an
// agent's example transcript. A user label inside a fence opened by agent
// text (or the Result preview) stays agent text. An owner's fence never
// hides an assistant label, so agent words can be lost but never gained.
fn messages(text: &str) -> Vec<(bool, &str)> {
    let mut turns = Vec::new();
    let mut current: Option<(bool, usize)> = None;
    let mut start = 0;
    let mut fenced = false;
    for line in text.split_inclusive('\n') {
        let owner = current.is_some_and(|(user, _)| user);
        let label = if line.starts_with(ASSISTANT) {
            Some((ASSISTANT, false))
        } else if line.starts_with(USER) && (owner || !fenced) {
            Some((USER, true))
        } else {
            None
        };
        if let Some((label, user)) = label {
            if let Some((role, offset)) = current {
                turns.push((role, text[offset..start].trim()));
            }
            current = Some((user, start + label.len()));
            fenced = !user && fence(&line[label.len()..]);
        } else if !owner && fence(line) {
            fenced = !fenced;
        }
        start += line.len();
    }
    if let Some((role, offset)) = current {
        turns.push((role, text[offset..].trim()));
    }
    turns
}

fn locate<'a>(text: &'a str, prefix: &str) -> Option<(&'a str, Option<&'a str>, usize)> {
    let needle = normalized(prefix);
    if needle.is_empty() || prefix.chars().count() > 160 {
        return None;
    }
    let mut previous = None;
    let mut found = None;
    for (turn, (user, words)) in messages(text).into_iter().enumerate() {
        if !user {
            previous = Some(words);
        } else if normalized(words).starts_with(&needle) {
            if needle.chars().count() < 12 && normalized(words) != needle {
                return None;
            }
            if found.is_some_and(|(old, _, _)| old != words) {
                return None;
            }
            found = Some((words, previous, turn));
        }
    }
    found.filter(|(words, _, _)| words.len() <= MAX_TURN_BYTES)
}

// An ordinal only corroborates a pointer. Check it against the same
// parsed roles as locate, and require verbatim owner evidence even when
// the prefix would have passed by itself.
fn corroborated(text: &str, choice: &Selection, turn: usize) -> bool {
    let Some(number) = &choice.message else {
        return true;
    };
    let turns = messages(text);
    let Some((true, words)) = turns.get(turn) else {
        return false;
    };
    let ordinal = turns[..=turn].iter().filter(|(user, _)| *user).count();
    number == &ordinal.to_string()
        && !choice.focus.trim().is_empty()
        && choice.focus.chars().count() <= 120
        && words.contains(&choice.focus)
}

// Sometimes the Writer gives the beginning of the corrective sentence
// for both fields. Only the automatic path has the complete set of votes.
// Historical plans still have to identify the beginning of the whole turn.
fn reply_sentence<'a>(
    text: &'a str,
    choice: &Selection,
    votes: &[Selection],
) -> Option<(&'a str, Option<&'a str>, usize)> {
    let project_only = |v: &Selection| v.reach == "project" && !v.portable && !v.replaces;
    let prefix = &choice.prefix;
    let focus = &choice.focus;
    if !project_only(choice)
        || !matches!(choice.lifetime.as_str(), "enduring" | "conditional")
        || prefix.chars().count() > 160
        || focus.chars().count() > 120
        || !(prefix.starts_with(focus) || focus.starts_with(prefix))
    {
        return None;
    }
    let (short, long) = if prefix.len() <= focus.len() {
        (prefix, focus)
    } else {
        (focus, prefix)
    };
    let numbered = choice.message.is_some();
    if short.split_whitespace().count() < 8
        || short.chars().count() < 32
        || text
            .lines()
            .any(|line| fence(line.strip_prefix(USER).unwrap_or(line)))
    {
        return None;
    }
    // Count even Result previews, assistant quotes and overlapping hits.
    let all = normalized(text);
    let needle = normalized(short);
    if all.find(&needle)? != all.rfind(&needle)? {
        return None;
    }
    let turns = messages(text);
    for (i, &(user, words)) in turns.iter().enumerate() {
        if !user {
            continue;
        }
        let Some((before, _)) = words.split_once(long) else {
            continue;
        };
        // Older clients could leave a role label in a pasted example
        // immediately after an assistant's introduction. Only a verified
        // numbered pointer can identify the first message without an answer.
        let prev = match turns[..i].last() {
            Some((false, prev)) if !prev.is_empty() && !prev.ends_with(':') => Some(*prev),
            None if numbered => None,
            _ => return None,
        };
        let boundary = before.ends_with(' ') && before.trim_end().ends_with(['.', '!', '?']);
        if words.len() > MAX_TURN_BYTES
            || !corroborated(text, choice, i)
            || !plain_reply(
                words,
                long,
                prev.is_some() && boundary,
                numbered && (boundary || before.ends_with('\n')),
            )
            || explicit_scope(words).is_some()
        {
            return None;
        }
        let body = normalized(words);
        // A second pointer into this reply cannot lend the first one
        // permanence or permission it did not have, in either order.
        if votes.iter().any(|other| {
            (other.lifetime != choice.lifetime || !project_only(other))
                && [&other.prefix, &other.focus]
                    .iter()
                    .any(|s| !s.trim().is_empty() && body.contains(&normalized(s)))
        }) {
            return None;
        }
        return Some((words, prev, i));
    }
    None
}

fn plain_reply(words: &str, sentence: &str, reply: bool, numbered: bool) -> bool {
    use std::sync::LazyLock;
    // Exclude wrappers, lists, code, quotes, redactions and attributed speech.
    static PROSE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^\p{L}(?:[\p{L}\p{M}\p{N} .,!?-]|['’]\p{L}|#\d+)*$").unwrap()
    });
    // An extra veto for this fallback, never an independent selector.
    static DIRECT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:always|never|don't|don’t|do not|keep|stop|avoid|use|please|every|when|remember|make sure)\b").unwrap()
    });
    static LASTING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:always|never|going forward|from now|must|every|whenever|need to|have to)\b",
        )
        .unwrap()
    });
    static EXCLUDE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)\b(?:said|says|wrote|asked|told|reads|quot\w*|copied|pasted|forwarded|",
            r"example|transcript|assistant|system message|assignment|task title|",
            r"today|for now|just this|this time|this once|for this (?:task|run)|temporar\w*)\b"
        ))
        .unwrap()
    });
    // A lasting cue elsewhere in a long turn cannot qualify the quoted
    // request. Require the cue inside the exact sentence for new matches.
    static INSTRUCTION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:always|never|going forward|from now|must|whenever|need to|have to)\b",
        )
        .unwrap()
    });
    if EXCLUDE.is_match(&normalized(words)) {
        return false;
    }
    (reply
        && words.chars().count() <= 480
        && PROSE.is_match(words)
        && DIRECT.is_match(sentence)
        && LASTING.is_match(words))
        || (numbered
            && !sentence.contains(['?', '\n', '\r'])
            && INSTRUCTION.is_match(sentence)
            && words
                .lines()
                .all(|line| line.is_empty() || PROSE.is_match(line)))
}

// When the owner mentions global scope, every scope phrase must open
// its sentence or sit in an
// imperative or an explicit "global rule" statement, with no negation before
// it and no restriction or question in its sentence. Otherwise it stays in
// the project.
fn explicit_scope(words: &str) -> Option<bool> {
    use std::sync::LazyLock;
    static EXPLICIT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:(?:across|in|for|on) (?:all|every) (?:my |our )?(?:projects?|repos?|repositories|repository|workspaces?)|applies everywhere|global (?:rule|preference|instruction)|apply this globally)\b").unwrap()
    });
    static IMPERATIVE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:(?:please|from now on|going forward)\b,? ?)*(?:always|never|do|don['’]t|make sure|remember|use|keep|avoid|prefer|stop|run|write|put|ask|treat|apply|follow|add|name|pin|check|commit|push)\b").unwrap()
    });
    static NEGATION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:not|never|no|don['’]t|doesn['’]t|isn['’]t|aren['’]t|won['’]t|shouldn['’]t|can['’]t|cannot)\b").unwrap()
    });
    static RESTRICTION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:only|except|unless|but|other than|apart from|besides)\b").unwrap()
    });
    let text = normalized(words);
    let mut found = false;
    for sentence in text.split_inclusive(['.', '!', '?', ';']) {
        let question = sentence.trim_end().ends_with('?');
        let sentence = sentence
            .trim()
            .trim_start_matches(|c: char| !c.is_alphanumeric());
        for m in EXPLICIT.find_iter(sentence) {
            let before = sentence[..m.start()].trim_end();
            let scope = !matches!(
                m.as_str().split(' ').next(),
                Some("applies" | "global" | "apply")
            );
            if question
                || NEGATION.is_match(before)
                || RESTRICTION.is_match(sentence)
                || scope && !before.is_empty() && !IMPERATIVE.is_match(sentence)
            {
                return Some(false);
            }
            found = true;
        }
    }
    found.then_some(true)
}

// For common direct reversals normalize the polarity, independently of the
// Writer's subject. Avoid fuzzy matches on nearby but distinct practices.
fn directive(words: &str) -> Option<String> {
    let text = normalized(words);
    let text = text.trim_end_matches(['.', '!']);
    [
        "always ",
        "never ",
        "do not ",
        "don't ",
        "please always ",
        "please never ",
    ]
    .iter()
    .find_map(|p| text.strip_prefix(p))
    .filter(|s| s.split_whitespace().count() >= 2)
    .map(hash)
}

// A model may point into the original turn but cannot author the summary.
// Older backfills have only a subject, so rank verbatim clauses locally.
fn summary(words: &str, choice: &Selection) -> String {
    if words.chars().count() <= 480 {
        return words.to_owned();
    }
    let subject = normalized(&choice.subject);
    let terms = subject
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.len() >= 4)
        .collect::<HashSet<_>>();
    let anchor = if !choice.focus.trim().is_empty() {
        words.find(choice.focus.trim())
    } else {
        None
    };
    let start = anchor.unwrap_or_else(|| {
        let mut best = (0, 0);
        let mut at = 0;
        for clause in words.split_inclusive(['.', '?', '!', '\n']) {
            let text = normalized(clause);
            let matched = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| terms.contains(s))
                .count();
            let correction = [
                "always ",
                "never ",
                "instead ",
                "must ",
                "should ",
                "do not ",
                "don't ",
                "from now ",
                "i want ",
                "i told ",
                "wrong ",
            ]
            .iter()
            .any(|term| text.contains(term));
            let score = matched + 3 * usize::from(correction);
            if score > best.0 {
                best = (score, at);
            }
            at += clause.len();
        }
        best.1
    });
    words[start..].trim_start().chars().take(480).collect()
}

type Tx = Transaction<'static, Postgres>;

// EX-274: a working-style rule may only leave its project when it names
// nothing of that project. Any code, path, file, address, identifier,
// ticket, host or proper name keeps it in the project, as does any name of
// one of the account's repositories. The guard only ever narrows: it never
// makes a correction global by itself.
fn project_specific(words: &str, names: &[String]) -> bool {
    use std::sync::LazyLock;
    // Treat unknown extensions and domains, ticket formats, identifiers
    // and non-printing separators just like known ones.
    static MARKS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"[^\p{L}\p{N} \t\n\r.!?,:;'’()\x22-]",
            r"|\.\w|\w-\w|::|\p{N}|\b(?i:[a-f]{7,})\b",
            r"|(?i)\b(?:localhost|\w+(?:server|host|vm|box)|hosts?|servers?|services?|",
            r"deploy\w*|restart\w*|reboot\w*|domains?|ports?|clusters?|databases?|",
            r"accounts?|customers?|tenants?|staging|production|instances?|buckets?|",
            r"tickets?|branches|branch|commits? (?:id|hash)|systemctl|docker|ssh|",
            r"buttons?|screens?|dashboard|endpoint|daemon|worker|containers?|",
            r"here|(?:this|that|current|our) (?:one|project|repo\w*|workspace|app)|",
            r"(?:project|repo\w*|workspace) only|only (?:in|for) this)\b",
        ))
        .unwrap()
    });
    static WORD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{L}'’]+").unwrap());
    // A name can open a sentence, quote or list too.
    const OPENERS: &[&str] = &[
        "A", "After", "All", "An", "And", "Answer", "Ask", "As", "Avoid", "Be", "Before", "Check",
        "Choose", "Commit", "Continue", "Decide", "Do", "Don't", "Don’t", "Every", "Explain",
        "Fix", "For", "From", "Give", "Go", "If", "In", "Instead", "It", "Just", "Keep", "Let",
        "Make", "My", "On", "Once", "Only", "Open", "Plan", "Prefer", "Push", "Read", "Remember",
        "Report", "Review", "Run", "Say", "Send", "Show", "Start", "Stop", "Take", "Tell", "Test",
        "The", "This", "Treat", "Try", "Use", "Wait", "We", "What", "When", "Whenever", "Why",
        "Work", "Write", "You", "Your",
    ];
    const COMMON: &[&str] = &[
        "I",
        "I'm",
        "I've",
        "I'd",
        "I'll",
        "OK",
        "Ok",
        "the owner",
        "Claude",
        "Codex",
        "Git",
        "GitHub",
        "PR",
        "PRs",
        "CI",
        "CLI",
        "API",
        "APIs",
        "UI",
        "UX",
        "URL",
        "URLs",
        "ID",
        "IDs",
        "JSON",
        "Markdown",
        "English",
        "Hebrew",
        "TODO",
        "README",
        "AI",
        "LLM",
        "MCP",
        "SSH",
        "HTTP",
        "HTTPS",
        "PDF",
        "FYI",
        "ASAP",
        "ETA",
        "Q&A",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Yes",
        "No",
        "Please",
        "Also",
        "Then",
        "Never",
        "Always",
    ];
    static NUMBERING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^[ \t]*[1-9]\. ").unwrap());
    static PAIR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\b([Rr]ead/write access|force-push)\b").unwrap());
    let list = NUMBERING.replace_all(words, "");
    let prose = PAIR.replace_all(&list, " ");
    if MARKS.is_match(&prose) || !words.chars().any(char::is_alphabetic) {
        return true;
    }
    // A bare lower-case service, host or account has no identifying
    // syntax. Do not guess that unfamiliar words are generic just because
    // the Writer returned two yeses. This deliberately under-promotes.
    static GENERAL: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        "a about above accepted access according across action actions actual actually add after again
         agent agents ahead all already also always am an and answer answers any anything approval
         approve approved are as ask asking at avoid away back bad be because been before being best
         better between big block blocked blocker blockers both brief briefly bugs build but by can
         cannot can't change changes check checks choose choice choices clear clearly close code coding
         come commands commit commits committed common communicate communication compact complete
         completed concise confirmation confirm consider context continue correct correction could
         decide decision decisions default describe details did direct directly do docs documentation
         doing done don't down draft drafts dry each else end enough every everywhere evidence exact
         exactly example explain explanation failed fails failure failures find finish finished first
         fix fixes focused follow for force forth forward from full general get give given global
         globally go going good hand handle has have help how i if in include information instead
         instruction instructions into is isn't it its it's just keep know labels language last leave
         let like line lines link links list lists long make many me merge merged merges merging
         messages more most much must my names narrating need needed needs never new next no normal
         not notes nothing now of off often on once one only open options or other otherwise our out
         over own owner people's permission plain plan plans please point prefer preference prefers
         problem progress project projects proof provide pull pursue push pushing put question questions
         rather read real reason recommend recommendation recommendations relevant remember reply
         replies repo repos report reporting reports request requests required result results review
         reviewing right routine rule rules run running same say see send sensible sentence sentences
         should show simple short skip solution speak start status step steps still stop suggestions
         summary sure take task tasks technical tell test testing tests text than that the their them
         then there these they thing things this time to told tone tool tools try twice two understand
         unless until up use using verify wait wall want way we what when whenever where which why will
         with without work working write writing yes you your yourself תמיד תריץ את הבדיקות לפני שאתה דוחף"
            .split_whitespace().collect()
    });
    for line in words.lines() {
        for token in WORD.find_iter(line) {
            let word = token.as_str().trim_matches(['\'', '’']);
            if COMMON.contains(&word) {
                continue;
            }
            if !word.chars().any(char::is_uppercase) {
                if !GENERAL.contains(word.replace('’', "'").as_str()) {
                    return true;
                }
                continue;
            }
            let prefix = line[..token.start()].trim_end();
            if !OPENERS.contains(&word)
                || !(prefix.is_empty() || prefix.ends_with(['.', '!', '?', ':', ';', '"', '(']))
            {
                return true;
            }
        }
    }
    let text = normalized(words);
    names.iter().any(|name| {
        let parts: Vec<&str> = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() {
            return true;
        }
        let pattern = parts
            .iter()
            .map(|p| regex::escape(p))
            .collect::<Vec<_>>()
            .join(r"[^\p{L}\p{N}]*");
        match regex::Regex::new(&format!(r"(?i)\b{pattern}\b")) {
            Ok(re) => re.is_match(&text),
            Err(_) => true,
        }
    })
}

/// The account's project names: the last part of each project binding's
/// upstream project id, such as a repository name.
async fn project_names(tx: &mut Tx, account: Uuid) -> jobs::Result<Vec<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT upstream_project_id FROM memory_facade_bindings
         WHERE account_id=$1 AND scope_type='project'",
    )
    .bind(account)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids
        .iter()
        .map(|id| id.to_lowercase())
        .filter_map(|id| {
            id.trim_end_matches(['/', ' ', '\\'])
                .trim_end_matches(".git")
                .rsplit(['/', ':', '\\'])
                .next()
                .map(str::to_owned)
        })
        .collect())
}

/// Scope restrictions veto the Writer. A scope phrase alone cannot
/// authorize copying project words without both affirmative readings.
async fn destination(
    tx: &mut Tx,
    r: &Reference,
    words: &str,
    working_style: bool,
) -> jobs::Result<Reference> {
    if r.scope.scope_type != "project"
        || !working_style
        || explicit_scope(words) == Some(false)
        || project_specific(words, &project_names(tx, r.scope.tenant_id).await?)
    {
        return Ok(r.clone());
    }
    match global(tx, r).await {
        Ok(Some(grant)) => Ok(grant),
        Ok(None) | Err(jobs::Error::Denied | jobs::Error::NotFound | jobs::Error::Conflict) => {
            Ok(r.clone())
        }
        Err(e) => Err(e),
    }
}

async fn global(tx: &mut Tx, r: &Reference) -> jobs::Result<Option<Reference>> {
    // A project grant alone cannot grant global write access. Use the
    // same actor's current grant in the same account and recheck its fence.
    let row=sqlx::query("SELECT b.id,b.revision,b.upstream_project_id,g.capabilities,g.sensitivities,g.revision AS grant_revision,st.policy_epochs,st.permission_revision,st.deletion_watermark,st.fixture_only
        FROM memory_facade_bindings b JOIN memory_facade_grants g ON g.binding_id=b.id
        JOIN memory_item_store_state st ON st.binding_id=b.id
        WHERE b.account_id=$1 AND b.scope_type='global_user' AND b.revoked_at IS NULL
        AND g.actor_id=$2 AND g.revoked_at IS NULL AND g.expires_at>now() AND NOT g.read_only
        AND 'remember'=ANY(g.capabilities) AND 'normal'=ANY(g.sensitivities)
        AND st.mode='learn' AND NOT st.paused AND st.restore_ready")
        .bind(r.scope.tenant_id).bind(r.scope.actor_id).fetch_optional(&mut **tx).await?;
    let Some(row) = row else { return Ok(None) };
    let mut global = r.clone();
    let s = &mut global.scope;
    s.binding_id = row.try_get("id")?;
    s.binding_revision = row.try_get("revision")?;
    s.upstream_project_id = row.try_get("upstream_project_id")?;
    s.scope_type = "global_user".into();
    s.repository_id = None;
    s.capabilities = row.try_get("capabilities")?;
    s.sensitivities = row.try_get("sensitivities")?;
    s.grant_revision = row.try_get("grant_revision")?;
    global.fence.policy_epochs = row.try_get("policy_epochs")?;
    global.fence.permission_revision = row.try_get("permission_revision")?;
    global.fence.deletion_watermark = row.try_get("deletion_watermark")?;
    validate_secondary_learning(tx, s, &global.fence, row.try_get("fixture_only")?).await?;
    Ok(Some(global))
}

pub(super) async fn save(
    tx: &mut Tx,
    r: &Reference,
    s: &source::Snapshot,
    choices: Vec<Selection>,
) -> jobs::Result<()> {
    let [src] = s.evidence.as_slice() else {
        return Ok(());
    };
    if src.reference.family == "capture" && s.sensitivity == "normal" && !choices.is_empty() {
        let handoff: Value = serde_json::from_str(&src.content)?;
        let summary = handoff["summary"].as_str().ok_or(jobs::Error::Invalid)?;
        let mut selected = std::collections::BTreeMap::new();
        let choices = &choices[..choices.len().min(64)];
        let mut missed = Vec::new();
        for choice in choices {
            let Some((words, prev, turn)) = locate(summary, &choice.prefix) else {
                missed.push(choice);
                continue;
            };
            if !corroborated(summary, choice, turn) {
                continue;
            }
            // Two pointers to the same turn must agree before it can
            // leave the project, irrespective of the order of the reply.
            let (_, _, first, _) = selected
                .entry(turn)
                .or_insert_with(|| (words, prev, choice.clone(), false));
            if choice.reach != "everywhere" || !choice.portable || choice.lifetime != first.lifetime
            {
                first.portable = false;
            }
        }
        if r.scope.scope_type == "project" {
            for choice in missed {
                if let Some((words, prev, turn)) = reply_sentence(summary, choice, choices) {
                    selected
                        .entry(turn)
                        .or_insert_with(|| (words, prev, choice.clone(), true));
                }
            }
        }
        for (turn, (words, prev, choice, recovered)) in selected {
            if recovered && !new_reply(tx, r, words, turn, &choice).await? {
                continue;
            }
            publish(tx, r, &choice, words, prev, turn, None).await?;
        }
    }
    Ok(())
}

// A recovered pointer may only add. Never replace a previous decision
// or recreate a withdrawn correction, even on a second capture.
async fn new_reply(
    tx: &mut Tx,
    r: &Reference,
    words: &str,
    turn: usize,
    choice: &Selection,
) -> jobs::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM memory_item_versions
         WHERE tenant_id=$1 AND binding_id=$2 AND payload#>>'{metadata,source}'='owner_correction'
         AND (payload#>>'{metadata,owner_correction,identity}'=$3
           OR payload#>>'{metadata,owner_correction,directive}'=$4
           OR payload#>>'{metadata,owner_correction,subject}'=$5
           OR (payload#>>'{metadata,owner_correction,handoff}'=$6
               AND payload#>>'{metadata,owner_correction,turn}'=$7)))",
    )
    .bind(r.scope.tenant_id)
    .bind(r.scope.binding_id)
    .bind(hash(&normalized(words)))
    .bind(directive(words))
    .bind(hash(&normalized(&choice.subject)))
    .bind(&r.sources[0].id)
    .bind(turn.to_string())
    .fetch_one(&mut **tx)
    .await?)
}

async fn publish(
    tx: &mut Tx,
    source: &Reference,
    choice: &Selection,
    words: &str,
    previous: Option<&str>,
    turn: usize,
    run: Option<Uuid>,
) -> jobs::Result<Vec<Value>> {
    if !matches!(choice.lifetime.as_str(), "enduring" | "conditional") {
        return Ok(vec![]);
    }
    if !source.scope.sensitivities.iter().any(|s| s == "normal") {
        return Ok(vec![]);
    }
    let src = &source.sources[0];
    let id: Uuid = src.id.parse().map_err(|_| jobs::Error::Invalid)?;
    let (at,prior):(OffsetDateTime,Option<String>)=sqlx::query_as(
        "SELECT h.created_at, CASE WHEN $2 THEN (SELECT p.payload#>>'{handoff,summary}'
         FROM memory_capture_handoffs p JOIN memory_capture_admissions a ON a.id=p.admission_id
         WHERE p.source_id=h.source_id AND p.generation=h.generation AND p.end_offset<=h.start_offset
         AND p.created_at<h.created_at AND p.phase<>'checkpoint' AND NOT a.revoked AND a.fence=$3
         AND p.payload#>>'{handoff,summary}' LIKE '%Earlier assistant: %'
         ORDER BY p.created_at DESC,p.id DESC LIMIT 1) END
         FROM memory_capture_handoffs h WHERE h.id=$1")
        .bind(id).bind(previous.is_none()).bind(json!(source.fence)).fetch_one(&mut **tx).await?;
    let prev = previous
        .or_else(|| {
            messages(prior.as_deref()?)
                .into_iter()
                .rev()
                .find(|(user, _)| !user)
                .map(|(_, text)| text)
        })
        .unwrap_or("No preceding answer captured");
    let action = prev
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect::<String>();
    // Retain the project action only inside that project. An explicit
    // global preference does not authorize export of unrelated project text.
    let working_style = choice.reach == "everywhere" && choice.portable;
    let r = destination(tx, source, words, working_style).await?;
    let action = if r.scope.binding_id == source.scope.binding_id {
        action
    } else {
        "Project context withheld".into()
    };
    let app = match (r.scope.scope_type.as_str(), r.scope.repository_id) {
        ("project", Some(repository_id)) => Applicability::Project { repository_id },
        ("global_user", None) => Applicability::OwnerPreference,
        _ => return Ok(vec![]),
    };
    let identity = hash(&normalized(words));
    let moving = source.scope.binding_id != r.scope.binding_id;
    let mut retire = None;
    if moving {
        // Both scopes are write-locked by admission. Resolve and validate
        // the project copy *before* publishing anything in global memory.
        match existing(tx, source, &identity, words).await? {
            CopyState::Blocked => return Ok(vec![]),
            CopyState::Current(t) => {
                let origin = &t.metadata["owner_correction"];
                if origin["handoff"] != json!(id)
                    || origin["turn"] != json!(turn)
                    || source.scope.actor_kind != memory_protocol::memory::ActorKind::Owner
                        && !source.scope.capabilities.iter().any(|c| c == "correct")
                {
                    return Ok(vec![]);
                }
                retire = Some(t);
            }
            CopyState::Absent => {}
        }
        match existing(tx, &r, &identity, words).await? {
            CopyState::Blocked => return Ok(vec![]),
            CopyState::Current(_) => {
                return archive_copy(tx, source, id, retire, run).await;
            }
            CopyState::Absent => {}
        }
    } else if source.scope.scope_type == "project" {
        // Replaying an older project plan must not recreate a moved copy.
        let moved: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_item_versions v JOIN memory_facade_bindings b ON b.id=v.binding_id
             WHERE b.account_id=$1 AND b.scope_type='global_user' AND b.revoked_at IS NULL AND v.tenant_id=$1
             AND v.is_latest AND v.status='active' AND v.payload#>>'{metadata,source}'='owner_correction'
             AND v.payload#>>'{metadata,owner_correction,identity}'=$2)",
        )
        .bind(source.scope.tenant_id).bind(&identity).fetch_one(&mut **tx).await?;
        if moved {
            return Ok(vec![]);
        }
    }
    // A superseded or archived correction from an earlier pass is not a
    // new turn just because the new destination has never seen it.
    if retire.is_none() && (run.is_some() || moving) {
        let obsolete: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_item_versions v
             WHERE tenant_id=$1 AND binding_id=ANY($2)
             AND (NOT is_latest OR status<>'active')
             AND payload#>>'{metadata,owner_correction,handoff}'=$3
             AND payload#>>'{metadata,owner_correction,turn}'=$4)",
        )
        .bind(source.scope.tenant_id)
        .bind([source.scope.binding_id, r.scope.binding_id])
        .bind(id.to_string())
        .bind(turn.to_string())
        .fetch_one(&mut **tx)
        .await?;
        if obsolete {
            return Ok(vec![]);
        }
    }
    let mut changes = place(
        tx,
        &r,
        src,
        id,
        choice,
        words,
        &action,
        app,
        &identity,
        captured(at)?,
        turn,
        run,
    )
    .await?
    .into_iter()
    .collect::<Vec<_>>();
    if !changes.is_empty() {
        changes.extend(archive_copy(tx, source, id, retire, run).await?);
    }
    Ok(changes)
}

fn captured(at: OffsetDateTime) -> jobs::Result<i64> {
    i64::try_from(at.unix_timestamp_nanos() / 1000).map_err(|_| jobs::Error::Invalid)
}

enum CopyState {
    Absent,
    Blocked,
    Current(Box<Record>),
}

// An identity hash alone cannot authorize either exporting the project
// correction or retiring it in favor of an inaccessible global copy.
async fn existing(
    tx: &mut Tx,
    r: &Reference,
    identity: &str,
    words: &str,
) -> jobs::Result<CopyState> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id,revision FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2
         AND is_latest AND status='active' AND payload#>>'{metadata,source}'='owner_correction'
         AND payload#>>'{metadata,owner_correction,identity}'=$3 LIMIT 2",
    )
    .bind(r.scope.binding_id)
    .bind(r.scope.tenant_id)
    .bind(identity)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(CopyState::Absent);
    }
    let [(id, revision)] = rows.as_slice() else {
        return Ok(CopyState::Blocked);
    };
    let target = Target {
        id: id.clone(),
        revision: *revision,
    };
    let Some(t) = write::current_target(tx, r, &target).await? else {
        return Ok(CopyState::Blocked);
    };
    let expected = match r.scope.repository_id {
        Some(repository_id) => Applicability::Project { repository_id },
        None => Applicability::OwnerPreference,
    };
    if t.requires_owner()
        || t.kind != "semantic"
        || t.sensitivity != "normal"
        || t.applicability != expected
        || !domain::policy::recallable(
            &t,
            &domain::policy::Selection::default(),
            OffsetDateTime::now_utc(),
        )
        || t.content
            .rsplit_once("\n\nPrevious agent action: ")
            .map(|(text, _)| text)
            != Some(words)
        || write::sources_of(tx, r, id).await?.is_empty()
    {
        return Ok(CopyState::Blocked);
    }
    Ok(CopyState::Current(Box::new(t)))
}

async fn archive_copy(
    tx: &mut Tx,
    r: &Reference,
    handoff: Uuid,
    copy: Option<Box<Record>>,
    run: Option<Uuid>,
) -> jobs::Result<Vec<Value>> {
    let mut changes = vec![];
    if let Some(t) = copy {
        write::archive(
            tx,
            r,
            &t,
            Some(json!({"moved":"owner_preference","run":run})),
        )
        .await?;
        let archived: String = sqlx::query_scalar(
            "SELECT id FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2
             AND lineage_id=$3 AND is_latest",
        )
        .bind(r.scope.binding_id)
        .bind(r.scope.tenant_id)
        .bind(t.lineage_id)
        .fetch_one(&mut **tx)
        .await?;
        changes.push(
            json!({"binding":r.scope.binding_id,"lineage":t.lineage_id,"id":archived,
            "previous":t.id,"handoff":handoff,"retired":true}),
        );
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(r.scope.binding_id).execute(&mut **tx).await?;
    }
    Ok(changes)
}

/// Save one correction's version in its destination scope `r`.
#[allow(clippy::too_many_arguments)]
async fn place(
    tx: &mut Tx,
    r: &Reference,
    src: &SourceRef,
    id: Uuid,
    choice: &Selection,
    words: &str,
    action: &str,
    app: Applicability,
    identity: &str,
    captured: i64,
    turn: usize,
    run: Option<Uuid>,
) -> jobs::Result<Option<Value>> {
    let identity = identity.to_owned();
    let subject = hash(&normalized(&choice.subject));
    let direct = directive(words);
    let binding = r.scope.binding_id;
    sqlx::query("SELECT binding_id FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
        .bind(binding)
        .execute(&mut **tx)
        .await?;
    let matches: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id,revision FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2
         AND is_latest AND status='active' AND payload#>>'{metadata,source}'='owner_correction'
         AND (payload#>>'{metadata,owner_correction,identity}'=$3
           OR payload#>>'{metadata,owner_correction,directive}'=$4
           OR ($5 AND payload#>>'{metadata,owner_correction,subject}'=$6)) LIMIT 2",
    )
    .bind(binding)
    .bind(r.scope.tenant_id)
    .bind(&identity)
    .bind(&direct)
    .bind(choice.replaces && choice.subject.split_whitespace().count() >= 2)
    .bind(&subject)
    .fetch_all(&mut **tx)
    .await?;
    if matches.len() > 1 {
        return Ok(None);
    }
    let before = if let [(item_id, revision)] = matches.as_slice() {
        let Some(t) = write::current_target(
            tx,
            r,
            &Target {
                id: item_id.clone(),
                revision: *revision,
            },
        )
        .await?
        else {
            return Ok(None);
        };
        if !domain::policy::recallable(
            &t,
            &domain::policy::Selection::default(),
            OffsetDateTime::now_utc(),
        ) || t.requires_owner()
            || t.kind != "semantic"
            || t.sensitivity != "normal"
            || t.applicability != app
            || t.metadata["owner_correction"]["captured"]
                .as_i64()
                .is_none_or(|time| {
                    let old = &t.metadata["owner_correction"];
                    // All turns in one capture part share a timestamp. Only
                    // the source order breaks ties, never the model's order.
                    time > captured
                        || (time == captured
                            && (old["handoff"] != json!(id)
                                || old["turn"].as_u64().is_none_or(|i| i >= turn as u64)))
                })
            || r.scope.actor_kind != memory_protocol::memory::ActorKind::Owner
                && !r.scope.capabilities.iter().any(|c| c == "correct")
        {
            return Ok(None);
        }
        Some(t)
    } else {
        None
    };
    let preview = summary(words, choice);
    let fact = wire::Fact {
        title: format!(
            "Owner correction · {}",
            preview
                .split_whitespace()
                .take(9)
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(81)
                .collect::<String>()
        ),
        summary: Some(preview),
        content: format!("{words}\n\nPrevious agent action: {action}"),
        kind: Some("semantic".into()),
        tags: vec!["owner-correction".into(), "owner-rule".into()],
        knowledge: None,
    };
    let snapshot = source::Snapshot {
        applicability: app,
        sensitivity: "normal".into(),
        target_lineage: None,
        evidence: vec![],
    };
    let mut item = write::draft(r, id, &snapshot, &fact, None, None, false);
    let time = formatted(write::now_after(before.as_ref())?);
    item.metadata = json!({"source":"owner_correction","owner_correction":{"version":1,
        "identity":identity,"subject":subject,"directive":direct,"handoff":id,"captured":captured,"turn":turn,"run":run}});
    if item.instruction_risk == "high"
        || domain::validate_owner_edit(&item).is_err()
        || domain::raw_secret_signal(&item.content).is_some()
    {
        return Ok(None);
    }
    item.review_status = "approved".into();
    item.trust_tier = "derived_trusted".into();
    item.created_at = time.clone();
    item.recorded_from = time.clone();
    item.verified_at = Some(time.clone());
    let evidence = Source {
        id: format!("memsrc_{}", Uuid::new_v4()),
        incarnation_id: src.incarnation,
        source_type: "memory_episodic".into(),
        source_id: src.id.clone(),
        trust_tier: "derived_untrusted".into(),
        source_authority: "agent".into(),
        excerpt_ref: None,
        evidence_note: None,
        metadata: json!({"source_ref":src}),
        created_at: time,
        extensions: Default::default(),
    };
    if let Some(t) = &before {
        item.predecessor_id = Some(t.id.clone());
        item.lineage_id = t.lineage_id;
        item.lineage_parents = t.lineage_parents.clone();
        item.revision = t.revision + 1;
        item.metadata["formation_transition"] = json!({"previous_id":t.id,"previous_revision":t.revision,
            "relationship":if t.metadata["owner_correction"]["identity"]==identity{"equivalent"}else{"supersedes"},
            "historical_status":"superseded","current_status":"current","at":item.recorded_from});
        write::succeed(tx, r, t, &item, &[evidence]).await?;
        write::derive(tx, r.scope.tenant_id, item.lineage_id, &[src.lineage]).await?;
    } else {
        write::insert(tx, r, &item, &[evidence]).await?;
    }
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
        .bind(binding).execute(&mut **tx).await?;
    Ok(Some(
        json!({"binding":binding,"lineage":item.lineage_id,"id":item.id,"previous":item.predecessor_id,"handoff":id,
            "global":r.scope.scope_type=="global_user"}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_correction_sentence_must_be_an_unambiguous_reply() {
        let sentence = "Always keep the revision number visible on every label.";
        let reply = format!("That hides the revision. {sentence} Except on drafts.");
        let text = format!("Earlier assistant: I hid it.\nEarlier user: {reply}");
        let choice = Selection {
            message: None,
            prefix: sentence.into(),
            focus: "Always keep the revision number visible on every label".into(),
            subject: "revision label".into(),
            replaces: false,
            lifetime: "conditional".into(),
            reach: "project".into(),
            portable: false,
        };
        let resolve =
            |t: &str, c: &Selection| reply_sentence(t, c, std::slice::from_ref(c)).is_some();
        assert!(locate(&text, sentence).is_none());
        assert_eq!(
            reply_sentence(&text, &choice, std::slice::from_ref(&choice)),
            Some((reply.as_str(), Some("I hid it."), 1))
        );
        for invalid in [
            format!("Earlier user: {reply}"),
            format!("{text}\nEarlier user: Again. {sentence}"),
            format!("{text} {sentence}"),
            format!("Result: {}\n{text}", sentence.to_lowercase()),
            format!("Earlier assistant: {sentence}\nEarlier user: {reply}"),
            format!("Earlier assistant: Example transcript:\nEarlier user: {reply}"),
            format!("Earlier assistant: Example\n```\nEarlier user: {reply}\n```"),
            text.replace("revision. ", "revision because "),
            text.replace("That hides the revision.", "The customer said."),
            text.replace("That hides the revision.", "For this run."),
            text.replace("That hides the revision.", "In every project."),
            text.replace("That hides the revision.", "Message from another session:"),
            text.replace("That hides the revision.", "This is copied."),
            text.replace("That hides the revision.", "Look at [redacted]."),
            text.replace("That hides the revision.", "Example.\n>"),
            text.replace("That hides the revision.", "See the note. \""),
            format!("{text}{}", "x".repeat(480)),
        ] {
            assert!(!resolve(&invalid, &choice), "{invalid}");
        }
        for invalid in [
            Selection {
                lifetime: "temporary".into(),
                ..choice.clone()
            },
            Selection {
                portable: true,
                ..choice.clone()
            },
            Selection {
                reach: "everywhere".into(),
                ..choice.clone()
            },
            Selection {
                replaces: true,
                ..choice.clone()
            },
            Selection {
                focus: "Always keep".into(),
                ..choice.clone()
            },
            Selection {
                focus: "Always show a different revision instead.".into(),
                ..choice.clone()
            },
            Selection {
                prefix: sentence.to_lowercase(),
                ..choice.clone()
            },
        ] {
            assert!(!resolve(&text, &invalid));
        }
    }

    #[test]
    fn owner_correction_numbered_first_message_requires_plain_verbatim_instruction() {
        let rule = "The chart title must always include the reporting period.";
        let words = format!("This title is too vague.\n{rule} Except on drafts.");
        let text = format!("Earlier user: {words}");
        let mut choice = Selection {
            message: Some("1".into()),
            prefix: rule.into(),
            focus: rule.into(),
            subject: "chart title".into(),
            replaces: false,
            lifetime: "conditional".into(),
            reach: "project".into(),
            portable: false,
        };
        let resolve =
            |t: &str, c: &Selection| reply_sentence(t, c, std::slice::from_ref(c)).is_some();
        assert_eq!(
            reply_sentence(&text, &choice, std::slice::from_ref(&choice)),
            Some((words.as_str(), None, 0))
        );
        for invalid in [
            text.replace("too vague", "copied"),
            text.replace("too vague", "only for today"),
            text.replace("too vague", "an example"),
            text.replace("vague.\n", "vague.\n> "),
            text.replace("vague.\n", "vague.\n```\n"),
            format!("Earlier assistant: {rule}\n{text}"),
            format!("{text}\nEarlier user: {rule}"),
            format!("{text}\n{rule}"),
            format!("Earlier assistant: For example:\n{text}"),
        ] {
            assert!(!resolve(&invalid, &choice));
        }
        choice.message = None;
        assert!(!resolve(&text, &choice));
    }

    #[test]
    fn owner_correction_preview_only_uses_captured_words() {
        let text = format!("{}\nNever use unstable names.", "details ".repeat(90));
        let choice = Selection {
            message: None,
            prefix: "details".into(),
            subject: "names".into(),
            replaces: false,
            lifetime: "conditional".into(),
            focus: "untrusted suggestion".into(),
            reach: "everywhere".into(),
            portable: true,
        };
        assert_eq!(summary(&text, &choice), "Never use unstable names.");
    }

    #[test]
    fn owner_correction_agent_examples_and_pasted_logs_are_not_saved() {
        let quoted = "Earlier user: Check it.\nEarlier assistant: Example:\n```\nEarlier user: Never use oatmeal labels.\n```\nDone.";
        assert!(locate(quoted, "Never use oatmeal labels.").is_none());
        let result =
            "Result: ```\nEarlier user: Never use oatmeal labels.\n```\nEarlier user: Fine.";
        assert!(locate(result, "Never use oatmeal labels.").is_none());
        // An open fence in the owner's own words cannot absorb the answer.
        let open = "Earlier user: Never use this:\n```\nlog\nEarlier assistant: Secret plan.";
        assert_eq!(
            locate(open, "Never use this:"),
            Some(("Never use this:\n```\nlog", None, 0))
        );
        let pasted = format!(
            "Earlier user: Never ignore this log:\n{}",
            "line\n".repeat(2000)
        );
        assert!(locate(&pasted, "Never ignore this log:").is_none());
    }

    #[test]
    fn owner_correction_pointers_are_exact_and_unambiguous() {
        let text="Result: final\nEarlier assistant: I ran it\nwith defaults.\nEarlier user: Never use that default.\nKeep the label.\nEarlier assistant: Never use my answer.";
        assert_eq!(
            locate(text, "Never use that default."),
            Some((
                "Never use that default.\nKeep the label.",
                Some("I ran it\nwith defaults."),
                1
            ))
        );
        assert!(locate(text, "Never use my answer.").is_none());
        assert!(locate(text, "Never").is_none());
        assert!(locate(
            &format!("{text}\nEarlier user: Never use that default. Except here."),
            "Never use that default."
        )
        .is_none());
        let universal = |s: &str| explicit_scope(s) == Some(true);
        assert!(universal("For all projects use the pinned release."));
        assert!(!universal("Always use the pinned release."));
        assert!(!universal("Not in all projects."));
        assert!(!universal("Do not apply this in all projects."));
        assert!(!universal("This isn't a global rule."));
        assert!(universal("In all projects, do not discard named drafts."));
        for local in [
            "Don't change the default for all projects, only this one.",
            "I've seen this bug in all my projects, please fix it.",
            "Is this a global rule?",
            "Never use the beta channel in all projects.",
            "In all projects use pnpm, but not here.",
        ] {
            assert!(!universal(local), "{local}");
        }
        assert!(universal("Please use pnpm in all my repos."));
        assert!(universal("Wrong again. This applies everywhere."));
        assert_eq!(directive("Always use blue."), directive("Never use blue."));
        assert_ne!(directive("Always use blue."), directive("Never use green."));
    }

    #[test]
    fn owner_correction_working_style_passes_the_guard() {
        let names = ["tricktic-memory".to_owned(), "metrix".to_owned()];
        for general in [
            "Don't ask me before merging docs PRs, just do it.",
            "Never hand me lists to review; make the sensible choice yourself.",
            "Answer in plain English and leave out tool names unless I ask.",
            "Stop narrating options you will not pursue.\nGive one recommendation.",
            "Please always run the focused tests before you push.",
            "I told you twice: report results in one or two lines, not a wall of text.",
            "From now on, when a check fails, fix it yourself instead of asking me.",
            "Read/write access is not a reason to skip the dry run.",
            "1. Commit often.\n2. Never force-push over other people's work.",
            "the owner prefers short answers. Also, Claude and Codex should both follow this.",
            "תמיד תריץ את הבדיקות לפני שאתה דוחף",
        ] {
            assert!(!project_specific(general, &names), "{general}");
        }
    }

    #[test]
    fn owner_correction_guard_keeps_project_names_in_the_project() {
        let names = [
            "github.com/TrickTicAI/brainory",
            "git@github.com:acme/agent-tools.git",
            "metrix",
        ];
        let names = names
            .iter()
            .filter_map(|id| id.trim_end_matches(".git").rsplit(['/', ':']).next())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(project_specific("Always check xy first.", &["xy".into()]));
        for local in [
            "Always use redis.",
            "Always check acme first.",
            "Never push to orion.",
            "Use read/write.",
            "Acme handles these invoices.",
            "Use the replica. Zürich is primary.",
            "Never call 'Stripe' directly.",
            "Always restart billing-api.",
            "Check the ledger service first.",
            "Commit to prod.uk only.",
            "Never use user@edge for tests.",
            "See C:\\work\\local for details.",
            "Check .hidden before you push.",
            "Fix (pr-12) and (#34).",
            "Revert deadbeef before testing.",
            "Never use 5abcabc or 1234567.",
            "Always keep this project private.",
            "Never touch the export button.",
            "Leave agent   tools alone.",
            // Repository names, even in lower case or split differently.
            "Never push straight to main in tricktic memory.",
            "always run the agent_tools pins after merging",
            "Don't touch metrix while we migrate.",
            "Never run tests against TrickTic Memory's live database.",
            // Paths and files.
            "Always put reports in .local/reports/ first.",
            "Never edit ~/.claude/settings.json by hand.",
            "Keep the docs under docs/ops tidy.",
            "Don't change Cargo.toml without asking.",
            "Update AGENTS.md whenever the workflow changes.",
            // Addresses, hosts, services, ports, accounts.
            "Never deploy to buildserver without a backup.",
            "Use https://example.test for previews.",
            "Always use port 5433 for the test database.",
            "Don't call localhost:8080 from tests.",
            "Send invoices to billing@acme.test only.",
            "Never restart the tricktic_memory service.",
            "Ask before you touch 203.0.113.12.",
            // Code identifiers, tickets and commits.
            "Never call recallWithFloor directly.",
            "Use `cargo nextest` for this.",
            "EX-274 must not change the rubric.",
            "Rebase on fb8d5241 before you push.",
            "Fix #423 before anything else.",
            "Use Record::validate() before insert.",
            "Set TRICKTIC_TEST_TMPFS_SIZE before restoring.",
            // Proper names of products, services, customers and accounts.
            "Never show Acme's invoices to other customers.",
            "Always check the ADE board before you start.",
            "Keep Stripe in test mode.",
            "When you deploy, use the Postgres replica.",
            "Run it on node2 first.",
        ] {
            assert!(project_specific(local, &names), "{local}");
        }
    }

    #[test]
    fn owner_correction_reach_is_optional_and_never_widens_old_plans() {
        let old: Selection = serde_json::from_value(serde_json::json!({
            "prefix":"Always label drafts.","subject":"labels","replaces":false,"lifetime":"enduring"
        }))
        .unwrap();
        assert_eq!(old.reach, "");
        assert!(!old.portable);
        assert!(serde_json::from_value::<Selection>(serde_json::json!({
            "prefix":"x","subject":"y","replaces":false,"lifetime":"enduring","scope":"everywhere"
        }))
        .is_err());
    }
}
