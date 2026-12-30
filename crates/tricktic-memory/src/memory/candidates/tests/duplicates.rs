//! EX-296: the shortlist of a save decides what the scan of the whole project
//! decided. The old scan lives on here, only to be compared with.
use super::*;
use crate::memory::{
    jobs::processing::consolidation::{formation, reconcile::similarity},
    quality::criteria,
    store::items::Access,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// `Access::duplicate_target_matching` as it was at 69ef2432.
async fn old_scan(a: &mut Access, r: &Record, exact_only: bool) -> Result<Option<Target>> {
    let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE binding_id=$1 AND tenant_id=$2 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=$3 AND payload->'applicability'=$4 AND payload->>'kind' IN ('semantic','note') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) ORDER BY (payload->>'content'=$5) DESC,ts_rank(to_tsvector('simple',payload->>'content'),plainto_tsquery('simple',$5)) DESC,id LIMIT 200")
        .bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(&r.sensitivity).bind(json!(r.applicability)).bind(&r.content).fetch_all(&mut *a.tx).await?;
    for value in values {
        let candidate: Record = serde_json::from_value(value)?;
        a.authorize_record(&candidate)?;
        let row = match a.stored(&candidate.id).await {
            Ok(row) => row,
            Err(Error::NotFound | Error::Denied) => continue,
            Err(error) => return Err(error),
        };
        match a.hydrate(row).await {
            Ok(_) => {}
            Err(Error::NotFound | Error::Denied) => continue,
            Err(error) => return Err(error),
        }
        if !formation::compatible(r, &candidate)
            || r.entity_id != candidate.entity_id
            || r.attribute_key != candidate.attribute_key
            || r.kind != candidate.kind
        {
            continue;
        }
        if !criteria::memory_duplicate_identifiers_match(&r.content, &candidate.content) {
            continue;
        }
        let exact = formation::exact(r, &candidate)
            && r.title == candidate.title
            && r.summary == candidate.summary
            && r.valid_until == candidate.valid_until
            && r.expires_at == candidate.expires_at
            && r.tags == candidate.tags;
        if exact
            || (!exact_only
                && similarity(&r.content, &candidate.content)
                    >= criteria::MEMORY_DUPLICATE_SIMILARITY_THRESHOLD)
        {
            return Ok(Some(Target {
                id: candidate.id,
                revision: candidate.revision,
            }));
        }
    }
    Ok(None)
}

fn stating(f: &Fixture, content: &str) -> Record {
    let mut r = f.record.clone();
    r.id = format!("mem_{}", Uuid::new_v4());
    r.lineage_id = Uuid::new_v4();
    r.content = content.into();
    r.provenance_completeness = Completeness::Verified;
    r
}
async fn store(f: &Fixture, records: &[Record]) {
    for page in records.chunks(200) {
        import(f, page.iter().cloned().map(version).collect())
            .await
            .unwrap();
    }
}
async fn reading(f: &Fixture) -> Access {
    f.store
        .access(&f.scope, &f.fence, "memory.inspect", false)
        .await
        .unwrap()
}
fn id(target: Option<Target>) -> Option<String> {
    target.map(|t| t.id)
}

const FACTS: [&str; 24] = [
    "The nightly export keeps compressed archives for thirty days before the cleanup removes them.",
    "Enable cache for reads and disable cache for writes.",
    "Use port 5433 for the scratch database on host-a, never the shared one.",
    "the owner prefers short answers with the result first and the reasons afterwards.",
    "Deploy only after the health check passed twice and the backup was verified by hand.",
    "EX-117 moved the worker queue into the database, so a restart loses no job.",
    "The settings page reads docs/ops/memory-clients.md, see `scripts/dev/agent-worktree.sh`.",
    "Don't merge on Fridays; the release team isn't there to roll back.",
    "Vectors use Vec<f32> with 256 places & signed weights, and the ranking reads them once.",
    "Tests must not sleep.",
    "Postgres",
    "The the the the memory service restarts the worker when the worker stops the queue.",
    "ייצוא הלילה שומר ארכיונים דחוסים במשך שלושים יום לפני שהניקוי מוחק אותם.",
    "דניאל מעדיף תשובות קצרות: קודם התוצאה ואחר כך הסיבות.",
    "יש להשתמש בפורט 5433 עבור מסד הנתונים הזמני, לעולם לא במסד המשותף.",
    "אין לפרוס גרסה חדשה לפני שבדיקת התקינות עברה פעמיים והגיבוי אומת ידנית.",
    "הבנק שולח דו״ח חודשי בכל ראשון לחודש, וצריך לשמור אותו בתיקיית החשבונות.",
    "שָׁלוֹם לכולם, הפגישה השבועית מתקיימת ביום שלישי בבוקר במשרד הראשי.",
    "בדיקות לא ישנות.",
    "The Hebrew label מכונת קפה belongs to the kitchen inventory list, not to the office one.",
    "When a customer asks for a refund, answer within one working day and copy the accounting team.",
    "Colours in charts follow the brand palette; red is reserved for failures and never for decoration.",
    "The scheduler wakes every 30 seconds, admits 8 jobs and leaves the rest for the next tick.",
    "Screenshots go into the report — not into the chat — because the owner reads on his phone…",
];

/// The ways in which a second save can differ from the first, by name.
fn variants(r: &Record, other: &Record) -> Vec<(&'static str, Record)> {
    let words: Vec<&str> = r.content.split_whitespace().collect();
    let text = |name, content: String| {
        let mut changed = r.clone();
        changed.content = content;
        (name, changed)
    };
    let swapped = |at: usize, new: &str| {
        let mut w = words.clone();
        w[at] = new;
        w.join(" ")
    };
    let middle = words.len() / 2;
    let mut turned = words.clone();
    turned.reverse();
    let digits: String = r
        .content
        .chars()
        .map(|c| match c.to_digit(10) {
            Some(n) => char::from_digit((n + 1) % 10, 10).unwrap(),
            None => c,
        })
        .collect();
    let mut found = vec![
        text("the same text", r.content.clone()),
        text("other order", turned.join(" ")),
        text("one other word", swapped(middle, "harbour")),
        text("one other Hebrew word", swapped(middle, "נמל")),
        text("another name first", swapped(0, "Rebecca")),
        text("two other words", {
            let mut w = words.clone();
            w[0] = "Usually";
            *w.last_mut().unwrap() = "elsewhere.";
            w.join(" ")
        }),
        text("a word less", words[..words.len().max(2) - 1].join(" ")),
        text("a word more", format!("{} Always.", r.content)),
        text(
            "a sentence more",
            format!("{} {}", r.content, other.content),
        ),
        text("only the second half", words[middle..].join(" ")),
        text("other numbers", digits),
        text("a number more", format!("{} 17", r.content)),
        text("capitals", r.content.to_uppercase()),
        text("other punctuation", r.content.replace(['.', ','], ";")),
        text("quoted", format!("\"({})\"", r.content)),
        text("other spaces", r.content.replace(' ', "\n   ")),
        text("said twice", format!("{0} {0}", r.content)),
        text("in a tag", format!("<b>{}</b>", r.content)),
        text("another memory", other.content.clone()),
    ];
    let mut with = |name, change: &dyn Fn(&mut Record)| {
        let mut changed = r.clone();
        change(&mut changed);
        found.push((name, changed));
    };
    with("other title", &|r| r.title = "Another title".into());
    with("title with an open tag", &|r| r.title = "Vec<T".into());
    with("other tags", &|r| r.tags = json!(["elsewhere"]));
    with("other sensitivity", &|r| r.sensitivity = "normal".into());
    with("other kind", &|r| r.kind = "note".into());
    with("other entity", &|r| {
        r.entity_id = Some("elsewhere".into());
        r.attribute_key = Some("place".into());
    });
    with("ends", &|r| {
        r.valid_until = Some("2099-01-01T00:00:00Z".into())
    });
    found
}

/// A long text, and the same one with every `step`th word replaced.
fn long(words: usize, step: usize) -> String {
    let stems: Vec<&str> = FACTS.iter().flat_map(|f| f.split_whitespace()).collect();
    (0..words)
        .map(|n| match step {
            0 => format!("{}{}", stems[n % stems.len()].trim_matches('.'), letters(n)),
            step if n % step == 0 => format!("changed{}", letters(n)),
            _ => format!("{}{}", stems[n % stems.len()].trim_matches('.'), letters(n)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
/// Makes words different without a digit: a digit would make them identifiers.
fn letters(mut n: usize) -> String {
    let mut out = String::new();
    while n > 0 {
        out.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    out
}

/// A workspace of its own: only memories of the same one are compared.
fn workspace(f: &Fixture) -> Applicability {
    Applicability::Workspace {
        observation: Observation {
            id: Uuid::new_v4(),
            repository_id: f.scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            commit_oid: None,
            branch_ref: None,
            dirty: true,
            source_sequence: 1,
        },
    }
}

/// Old and new decision for every save, and the names of those that differ.
async fn compared(f: &Fixture, saves: &[(String, Record)]) -> (usize, usize, Vec<String>) {
    compared_as(f, saves, &[false, true]).await
}
async fn compared_as(
    f: &Fixture,
    saves: &[(String, Record)],
    ways: &[bool],
) -> (usize, usize, Vec<String>) {
    let (mut decisions, mut duplicates, mut differences) = (0, 0, vec![]);
    let mut a = reading(f).await;
    for (name, comes) in saves {
        for &exact_only in ways {
            let old = id(old_scan(&mut a, comes, exact_only).await.unwrap());
            let new = id(if exact_only {
                a.exact_duplicate_target(comes).await.unwrap()
            } else {
                a.duplicate_target(comes).await.unwrap()
            });
            decisions += 1;
            duplicates += usize::from(old.is_some());
            if old != new {
                // The save stays a memory of its own. Never the other way round.
                assert_eq!(new, None, "{name}");
                differences.push(format!("{name}, exact {exact_only}"));
            }
        }
    }
    differences.sort();
    (decisions, duplicates, differences)
}

#[tokio::test]
async fn the_shortlist_decides_what_the_whole_scan_decided() {
    let f = empty_fixture().await;
    let facts: Vec<Record> = FACTS.iter().map(|content| stating(&f, content)).collect();
    let (mut stored, mut saves) = (vec![], vec![]);
    for (n, fact) in facts.iter().enumerate() {
        let other = &facts[(n + 1) % facts.len()];
        let mut twins = variants(fact, other);
        twins.push(("other scope", fact.clone()));
        for (name, twin) in twins {
            // Both ways round, each pair alone in a workspace.
            for (way, saved, comes) in [("then", fact, &twin), ("before", &twin, fact)] {
                let mut saved = saved.clone();
                saved.id = format!("mem_{}", Uuid::new_v4());
                saved.lineage_id = Uuid::new_v4();
                saved.applicability = workspace(&f);
                let mut comes = comes.clone();
                comes.applicability = if name == "other scope" {
                    workspace(&f)
                } else {
                    saved.applicability.clone()
                };
                stored.push(saved);
                saves.push((format!("{n} {way} {name}"), comes));
            }
        }
    }
    store(&f, &stored).await;
    let (decisions, duplicates, differences) = compared(&f, &saves).await;
    println!(
        "{} pairs, {decisions} decisions, {duplicates} duplicates",
        saves.len()
    );
    println!("{differences:#?}");
    assert!(saves.len() >= 1000 && duplicates >= 500);
    assert_eq!(differences, Vec::<String>::new());
}

/// Hundreds of memories in one project, several of them good answers: the first
/// one in the old order wins, and what the old limit of 200 cut off stays cut off.
#[tokio::test]
async fn the_first_of_several_matches_and_the_old_limit_stay_the_same() {
    let f = empty_fixture().await;
    let facts: Vec<Record> = FACTS.iter().map(|content| stating(&f, content)).collect();
    let (mut stored, mut saves) = (vec![], vec![]);
    for (n, fact) in facts.iter().enumerate() {
        for (name, twin) in variants(fact, &facts[(n + 1) % facts.len()]) {
            // One memory per entity is allowed, so those few stay out of the store.
            if twin.entity_id.is_none() {
                stored.push(stating(&f, &twin.content));
                let last = stored.last_mut().unwrap();
                (last.title, last.kind) = (twin.title.clone(), twin.kind.clone());
                (last.tags, last.sensitivity) = (twin.tags.clone(), twin.sensitivity.clone());
                last.valid_until = twin.valid_until.clone();
            }
            saves.push((format!("{n} {name}"), twin));
        }
    }
    // A short text, and more than 200 others that say its words more often. The
    // note's number is an identifier, so none of them is a duplicate.
    let short = "Restart the worker after every release.";
    for n in 0..230 {
        stored.push(stating(
            &f,
            &format!("{short} {short} {short} See note {n}."),
        ));
    }
    stored.push(stating(&f, "Restart the worker after every release!"));
    saves.push(("short among many".into(), stating(&f, short)));
    store(&f, &stored).await;
    let (_, duplicates, differences) = compared(&f, &saves).await;
    println!(
        "{} memories, {duplicates} duplicates, {differences:#?}",
        stored.len()
    );
    assert!(stored.len() > 600 && duplicates > 300);
    assert_eq!(differences, Vec::<String>::new());
    let mut a = reading(&f).await;
    let last = &saves.last().unwrap().1;
    // The near twin exists, and the ranking puts it behind the first 200.
    assert_eq!(id(a.duplicate_target(last).await.unwrap()), None);
}

#[tokio::test]
async fn long_texts_are_recognised_with_a_few_other_words() {
    let f = empty_fixture().await;
    let mut lines = vec![];
    for words in [30, 60, 120, 300, 900] {
        let first = stating(&f, &long(words, 0));
        for step in [0, 50, 20, 14, 10, 6, 4, 3] {
            let (mut saved, mut comes) = (first.clone(), stating(&f, &long(words, step)));
            saved.id = format!("mem_{}", Uuid::new_v4());
            saved.lineage_id = Uuid::new_v4();
            saved.applicability = workspace(&f);
            comes.applicability = saved.applicability.clone();
            store(&f, &[saved]).await;
            lines.push((format!("{words} words, every {step}th another"), comes));
        }
    }
    let (_, duplicates, differences) = compared(&f, &lines).await;
    println!("{duplicates} duplicates, {differences:#?}");
    assert!(duplicates >= 15);
    assert_eq!(differences, Vec::<String>::new());
}

/// Texts around the border of 0.92, from a fixed seed: words of one text changed,
/// left out, added or repeated until some pairs pass and some do not.
#[tokio::test]
async fn texts_near_the_border_are_decided_the_same() {
    let f = empty_fixture().await;
    let vocabulary: Vec<&str> = FACTS.iter().flat_map(|f| f.split_whitespace()).collect();
    let mut seed = 296u64;
    let mut below = |limit: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % limit
    };
    let (mut stored, mut saves, mut near) = (vec![], vec![], 0);
    for n in 0..600 {
        let length = 3 + below(70);
        let first: Vec<&str> = (0..length)
            .map(|_| vocabulary[below(vocabulary.len())])
            .collect();
        let mut second = first.clone();
        for _ in 0..=below(2 + length / 8) {
            let (at, word) = (below(second.len()), vocabulary[below(vocabulary.len())]);
            match below(4) {
                0 => second.insert(at, word),
                1 if second.len() > 1 => drop(second.remove(at)),
                2 => second.insert(at, second[at]),
                _ => second[at] = word,
            }
        }
        let mut saved = stating(&f, &first.join(" "));
        saved.applicability = workspace(&f);
        let mut comes = stating(&f, &second.join(" "));
        comes.applicability = saved.applicability.clone();
        near += usize::from((0.85..0.99).contains(&similarity(&saved.content, &comes.content)));
        stored.push(saved);
        saves.push((format!("{n}: {length} words"), comes));
    }
    store(&f, &stored).await;
    let (_, duplicates, differences) = compared(&f, &saves).await;
    println!("{near} near the border, {duplicates} duplicates, {differences:#?}");
    assert!(near > 200 && duplicates > 100);
    assert_eq!(differences, Vec::<String>::new());
}

/// The cases in which the shortlist misses what the whole scan found. Each one
/// keeps the save as a memory of its own (docs/ops/speed/saving.md, Differences).
#[tokio::test]
async fn the_known_differences_keep_the_save() {
    use crate::memory::jobs::processing::consolidation::reconcile::place;
    let f = empty_fixture().await;
    // Other words that fall into the same places with nearly the same weight.
    let twin = |word: &str| {
        let (at, weight) = place(word);
        (0..)
            .map(|n| format!("x{}", letters(n)))
            .find(|other| {
                let (there, other) = place(other);
                there == at && (other - weight).abs() < 0.04
            })
            .unwrap()
    };
    let words = [
        "pump", "crane", "kiln", "siren", "drill", "winch", "valve", "press",
    ];
    let text = words.join(" ");
    let others: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(n, word)| {
            if n % 2 == 0 {
                twin(word)
            } else {
                (*word).into()
            }
        })
        .collect();
    let same_places = (stating(&f, &text), stating(&f, &others.join(" ")));
    // PostgreSQL leaves out what stands in a tag, here from title to content.
    let mut open = stating(&f, "keep the pump list closed>");
    open.title = "How to read <lists".into();
    let in_a_tag = (open.clone(), stating(&f, &open.content));
    let pair = |saved: &str, comes: &str| (stating(&f, saved), stating(&f, comes));
    let placeholder = pair(
        "Run <command> before every push",
        "Run command before every push",
    );
    // A mark without a width, which PostgreSQL stores as part of the word.
    let marked = pair("גיבוי מלא רץ בכל לילה\u{200f}", "גיבוי מלא רץ בכל לילה");
    // 60 words, half of them others, and the same 20 paths that outweigh them.
    let paths: Vec<_> = (0..20)
        .map(|n| format!("docs/ops/{}.md", letters(n + 26)))
        .collect();
    let half = |others: usize| {
        // In the order in which `words.rs` deals them, so every group lacks one.
        let mut words: Vec<_> = (0..60)
            .map(|n| format!("lamp{}", letters(n + 26)))
            .collect();
        words.sort();
        for word in &mut words[..others] {
            word.replace_range(..4, "kiln");
        }
        format!("{} {}", words.join(" "), paths.join(" "))
    };
    let repeated = pair(&half(0), &half(30));
    let mut a = reading(&f).await;
    for (name, (saved, comes)) in [
        ("places", same_places),
        ("tag", in_a_tag),
        ("placeholder", placeholder),
        ("marked", marked),
        ("repeated", repeated),
    ] {
        a.commit().await.unwrap();
        store(&f, std::slice::from_ref(&saved)).await;
        a = reading(&f).await;
        let old = old_scan(&mut a, &comes, false).await.unwrap();
        assert_eq!(id(old), Some(saved.id), "{name}");
        let new = a.duplicate_target(&comes).await.unwrap();
        assert_eq!(id(new), None, "{name}");
    }
}

/// The old scan ended a save with an error for a memory this session may not see, only
/// because it was among the 200. Now it must be on the shortlist for that.
#[tokio::test]
async fn a_memory_out_of_sight_stops_only_a_save_like_it() {
    let f = empty_fixture().await;
    let seen = stating(&f, "Restart the worker after every release.");
    store(&f, std::slice::from_ref(&seen)).await;
    let mut foreign = stating(&f, "The lamp needs a warm bulb.");
    foreign.scope_id = "another-project".into();
    let mut a = f
        .store
        .access(&f.scope, &f.fence, "memory.manage_content", true)
        .await
        .unwrap();
    arrive(&mut a, &seen, std::slice::from_ref(&foreign)).await;
    a.commit().await.unwrap();
    let mut a = reading(&f).await;
    let other = stating(&f, "Rotate the keys every quarter.");
    assert!(old_scan(&mut a, &other, false).await.is_err());
    assert_eq!(id(a.duplicate_target(&other).await.unwrap()), None);
    let like_it = stating(&f, &foreign.content);
    assert!(old_scan(&mut a, &like_it, false).await.is_err());
    assert!(a.duplicate_target(&like_it).await.is_err());
}

/// An owner's approval asks for the very same text, of up to 100,000 characters.
#[tokio::test]
async fn the_same_text_of_many_thousand_words_is_found() {
    let f = empty_fixture().await;
    let text = "word ".repeat(19_000);
    let saved = stating(&f, &text);
    store(&f, std::slice::from_ref(&saved)).await;
    let comes = stating(&f, &text);
    let mut a = reading(&f).await;
    let old = old_scan(&mut a, &comes, true).await.map(id);
    let mut a = reading(&f).await;
    let new = a.exact_duplicate_target(&comes).await.map(id);
    println!("old {old:?}, new {new:?}");
    assert_eq!(old.unwrap(), Some(saved.id.clone()));
    assert_eq!(new.unwrap(), Some(saved.id));
}

/// The save and the stored memory have the very same text, or the stored one lacks
/// only a sign of the save. PostgreSQL leaves out tags, comments and scripts.
#[tokio::test]
async fn the_same_text_is_found_whatever_the_index_leaves_out() {
    let f = empty_fixture().await;
    let texts = [
        "<li>pump<a crane kiln> closed",
        "Keep <a title=\"pump > crane\" kiln> closed at night",
        "Keep <!-- pump > crane kiln --> closed at night",
        "Keep <script> pump crane </script> kiln closed",
        "Keep <style> pump crane kiln closed",
        "Keep pump < crane and kiln > drill closed",
        "Return Vec<f32> or HashMap<K, V> from the pump reader",
        "Keep Q&amp;A pump &crane; kiln closed",
        "גיבוי מלא רץ בכל לילה\u{200f}",
        "Le cafe\u{301} du port reste ferme\u{301} la nuit",
        "~crane ~kiln pump",
        "Keep the pump.. closed and the crane~kiln open",
        "ΟΔΟΣ ΛΟΓΟΣ",
        "½ ² ①",
        "!!!",
    ];
    let (mut stored, mut saves) = (vec![], vec![]);
    for text in texts {
        let mut saved = stating(&f, text);
        saved.applicability = workspace(&f);
        let mut comes = stating(&f, text);
        comes.applicability = saved.applicability.clone();
        stored.push(saved);
        saves.push((text.to_owned(), comes));
    }
    store(&f, &stored).await;
    let (_, duplicates, differences) = compared(&f, &saves).await;
    assert_eq!(differences, Vec::<String>::new());
    assert_eq!(duplicates, 2 * texts.len());
}

/// One word of five with a sign before it, behind it, behind its full stop or glued to
/// the next word, once in the save and once in the stored memory. Every sign of the
/// keyboard, and others that texts carry without anybody seeing them.
#[tokio::test]
async fn signs_at_a_word_make_only_the_listed_differences() {
    const SEEN: &str = "\u{a0}\u{5be}\u{5f3}\u{5f4}\u{202f}\u{2009}–—‘’“”„…•·°€™×→✓✅👍²½\u{5b0}";
    // Without a width of their own: direction marks, loose accents, joiners.
    const UNSEEN: &str = "\u{ad}\u{300}\u{301}\u{591}\u{61c}\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{2060}\u{2066}\u{2067}\u{2068}\u{2069}\u{fe0f}\u{feff}";
    let f = empty_fixture().await;
    let keyboard = ('!'..='~').filter(|c| !c.is_ascii_alphanumeric());
    let signs = keyboard.chain(SEEN.chars()).chain(UNSEEN.chars());
    let (mut stored, mut saves) = (vec![], vec![]);
    for sign in signs {
        for word in ["crane", if sign.is_ascii() { "5433" } else { "לילה" }] {
            for (form, with, plain) in [
                ("before", format!("{sign}{word}"), word.to_owned()),
                ("behind", format!("{word}{sign}"), word.to_owned()),
                ("stop", format!("{word}.{sign}"), word.to_owned()),
                (
                    "glued",
                    format!("{word}{sign}harbour"),
                    format!("{word} harbour"),
                ),
            ] {
                let text = |word: &str| format!("Keep the {word} closed always");
                let (with, plain) = (text(&with), text(&plain));
                for (way, saved, comes) in [("stored", &with, &plain), ("save", &plain, &with)] {
                    let mut saved = stating(&f, saved);
                    saved.applicability = workspace(&f);
                    let mut comes = stating(&f, comes);
                    comes.applicability = saved.applicability.clone();
                    stored.push(saved);
                    let code = u32::from(sign);
                    saves.push((format!("{way} U+{code:04X} {form}"), comes));
                }
            }
        }
    }
    store(&f, &stored).await;
    let (_, duplicates, mut differences) = compared_as(&f, &saves, &[false]).await;
    println!("{} pairs, {duplicates} duplicates", saves.len());
    assert!(duplicates > 500);
    differences.dedup();
    let mut known: Vec<String> = UNSEEN
        .chars()
        .flat_map(|c| ["behind", "glued"].map(|form| (c, form)))
        .chain([('~', "glued")])
        .map(|(c, form)| format!("stored U+{:04X} {form}, exact false", u32::from(c)))
        .collect();
    known.sort();
    assert_eq!(differences, known);
}

/// Counts the statements whose text contains this, or the notices of the database.
struct Statements(&'static str, Arc<AtomicUsize>);
const ANY: &str = "";
/// Only the ranking of the whole project asks this (`RANKED`).
const RANKING: &str = "$7=ANY(ARRAY(";
/// Only the search for the shortlist asks this (`duplicates.sql`).
const SEARCH: &str = "wanted AS MATERIALIZED";
const NOTICES: &str = "sqlx::postgres::notice";
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_str(&mut self, _: &tracing::field::Field, value: &str) {
                self.0.push_str(value);
            }
            fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{value:?}"));
            }
        }
        if event.metadata().target() == NOTICES && self.0 == NOTICES {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
        if event.metadata().target() == "sqlx::query" {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            if fields.0.contains(self.0) {
                self.1.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

/// Counts on this thread until the guard is dropped. While only one subscriber lives,
/// `tracing` asks the thread that first reaches a log line whether anybody listens, and
/// keeps its answer for all. A test on another thread would say no. Two that stay make it
/// ask every subscriber.
fn listen(such: &'static str, count: &Arc<AtomicUsize>) -> tracing::subscriber::DefaultGuard {
    use tracing_subscriber::layer::SubscriberExt;
    static STAY: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
    STAY.get_or_init(|| [(); 2].map(|()| tracing::Dispatch::new(tracing_subscriber::registry())));
    let seen = tracing_subscriber::registry().with(Statements(such, count.clone()));
    tracing::subscriber::set_default(seen)
}

/// The save, how many such statements it asked and what it was held to repeat.
async fn counted(
    f: &Fixture,
    agent: &Scope,
    key: &str,
    p: Proposal,
    such: &'static str,
) -> (usize, Option<String>) {
    // The pool of the product logs no statements, so this one counts its own.
    let logging = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("REMOTE_SESSION_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let store = ItemStore::new(logging, AuthoritySelection::OwnedFixture);
    let asked = Arc::new(AtomicUsize::new(0));
    let watch = listen(such, &asked);
    let reply = store
        .create_candidate(agent, &f.fence, key, p)
        .await
        .unwrap();
    drop(watch);
    let repeats = reply["candidate"]["proposal"]["target"]["id"].as_str();
    (asked.load(Ordering::SeqCst), repeats.map(str::to_owned))
}

#[tokio::test]
async fn a_save_asks_as_much_with_10_as_with_200_similar_memories() {
    let mut asked = vec![];
    for similar in [10, 200] {
        let (f, agent, admission) = agents::agent_fixture().await;
        let name = |n: usize| format!("gateway{}", letters(n + 26));
        let text = |n: usize| format!("Rotate the signing keys of the {} every quarter.", name(n));
        let stored: Vec<_> = (0..similar).map(|n| stating(&f, &text(n))).collect();
        store(&f, &stored).await;
        // One word differs from all of them, so it repeats none.
        let new = saying(&f, admission, &text(5000));
        let (new, target) = counted(&f, &agent, "new", new, ANY).await;
        assert_eq!(target, None);
        // The very same text, and the same words in another order.
        let same = saying(&f, admission, &text(3));
        let (same, target) = counted(&f, &agent, "same", same, ANY).await;
        assert_eq!(target.as_ref(), Some(&stored[3].id));
        let turned = format!("Every quarter rotate the signing keys of the {}.", name(5));
        let turned = saying(&f, admission, &turned);
        let (turned, target) = counted(&f, &agent, "turned", turned, ANY).await;
        assert_eq!(target.as_ref(), Some(&stored[5].id));
        asked.push((new, same, turned));
    }
    println!("statements of a save: {asked:?}");
    assert!(asked[0].0 > 10, "nothing was counted: {asked:?}");
    assert_eq!(asked[0], asked[1]);
}

/// Memories of the project that were read, whole scan and shortlist. In a database of
/// its own: which index PostgreSQL takes depends on everything else in the table, and
/// the other tests store there at the same time.
#[tokio::test]
async fn a_save_reads_few_memories_of_a_large_project() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("duplicates").await;
    let f = empty_fixture_on(pool).await;
    let things = "pump boiler crane lamp siren press drill kiln valve winch";
    let places = "harbour library kitchen quarry station museum";
    let values = "amber violet copper silver indigo crimson ivory turquoise scarlet olive";
    let mut stored = vec![];
    for thing in things.split(' ') {
        for place in places.split(' ') {
            for value in values.split(' ') {
                let text = format!(
                    "The {thing} at the {place} was painted {value} after the last inspection."
                );
                stored.push(stating(&f, &text));
            }
        }
    }
    store(&f, &stored).await;
    sqlx::query("ANALYZE memory_item_versions")
        .execute(&f.pool)
        .await
        .unwrap();
    let comes = stating(
        &f,
        "The ladder at the museum was painted silver before the last inspection.",
    );
    let mut read = vec![];
    for new in [false, true] {
        let mut a = reading(&f).await;
        // So small a table would be read as a whole for its size alone.
        sqlx::query("SET LOCAL enable_seqscan=off")
            .execute(&mut *a.tx)
            .await
            .unwrap();
        let rows = "SELECT seq_tup_read+idx_tup_fetch FROM pg_stat_xact_user_tables WHERE relname='memory_item_versions'";
        let before: i64 = sqlx::query_scalar(rows)
            .fetch_one(&mut *a.tx)
            .await
            .unwrap();
        if new {
            a.duplicate_target(&comes).await.unwrap();
        } else {
            old_scan(&mut a, &comes, false).await.unwrap();
        }
        let after: i64 = sqlx::query_scalar(rows)
            .fetch_one(&mut *a.tx)
            .await
            .unwrap();
        read.push(after - before);
    }
    println!("memories read, old and new: {read:?}");
    assert!(read[0] >= 600 && read[1] * 3 < read[0], "{read:?}");
}

/// Sessions that wait for the one that holds the project, directly or in a row.
async fn waiting_behind(pool: &crate::db::PgPool, holder: i32) -> i64 {
    sqlx::query_scalar("WITH RECURSIVE w(pid) AS (SELECT $1::int UNION SELECT a.pid FROM pg_stat_activity a JOIN w ON w.pid=ANY(pg_blocking_pids(a.pid)) WHERE a.datname=current_database()) SELECT count(*)-1 FROM w")
        .bind(holder)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs the saves while somebody else holds the project. They have done all they
/// do before the lock when they wait for it; then `meanwhile` happens and is
/// committed, and only then they go on. It raises the project's snapshot number, as
/// everything does that stores a memory.
async fn saved_after(
    f: &Fixture,
    agent: &Scope,
    saves: Vec<Proposal>,
    meanwhile: impl AsyncFnOnce(&mut Access),
) -> Vec<Value> {
    let written = async |a: &mut Access| {
        meanwhile(a).await;
        a.advance().await.unwrap();
    };
    let replies = saved_while(f, agent, saves, written).await;
    replies.into_iter().map(|r| r.unwrap()).collect()
}
/// The same, and the number rises only when `meanwhile` raises it.
async fn saved_while(
    f: &Fixture,
    agent: &Scope,
    saves: Vec<Proposal>,
    meanwhile: impl AsyncFnOnce(&mut Access),
) -> Vec<Result<Value>> {
    let mut holder = f
        .store
        .access(&f.scope, &f.fence, "memory.manage_content", true)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let count = saves.len();
    let tasks: Vec<_> = saves
        .into_iter()
        .enumerate()
        .map(|(n, p)| {
            let (store, agent, fence) = (f.store.clone(), agent.clone(), f.fence.clone());
            tokio::spawn(async move {
                store
                    .create_candidate(&agent, &fence, &format!("waits-{n}"), p)
                    .await
            })
        })
        .collect();
    while waiting_behind(&f.pool, pid).await < count as i64 {
        assert!(
            !tasks.iter().any(|t| t.is_finished()),
            "a save did not wait"
        );
        tokio::task::yield_now().await;
    }
    meanwhile(&mut holder).await;
    holder.commit().await.unwrap();
    let mut replies = vec![];
    for task in tasks {
        replies.push(task.await.unwrap());
    }
    replies
}

async fn promoting() -> (Fixture, Scope, Uuid) {
    let (f, agent, admission) = agents::agent_fixture().await;
    sqlx::query("UPDATE memory_write_admissions SET auto_promote=true WHERE id=$1")
        .bind(admission)
        .execute(&f.pool)
        .await
        .unwrap();
    (f, agent, admission)
}
fn saying(f: &Fixture, admission: Uuid, content: &str) -> Proposal {
    let mut p = proposal(f);
    p.admission_id = Some(admission);
    p.record.content = content.into();
    p
}
fn repeats(reply: &Value) -> Option<&str> {
    reply["candidate"]["proposal"]["target"]["id"].as_str()
}

#[tokio::test]
async fn two_saves_of_one_fact_at_one_moment_give_one_memory() {
    for (one, two) in [
        (
            "Rotate the keys every quarter.",
            "Rotate the keys every quarter.",
        ),
        ("The lamp needs a warm bulb.", "The lamp needs a warm bulb!"),
        (
            "גיבוי מלא רץ בכל לילה בחצות.",
            "גיבוי מלא רץ בכל לילה בחצות.",
        ),
    ] {
        let (f, agent, admission) = promoting().await;
        let saves = vec![saying(&f, admission, one), saying(&f, admission, two)];
        // Before the lock neither can see the other one.
        let replies = saved_after(&f, &agent, saves, async |_| {}).await;
        let made: Vec<_> = replies
            .iter()
            .filter_map(|r| r["candidate"]["result_id"].as_str())
            .collect();
        assert_eq!(made.len(), 1, "{replies:?}");
        assert_eq!(replies.iter().filter_map(repeats).collect::<Vec<_>>(), made);
        let memories: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND status='active' AND payload->>'content'=ANY($2)")
            .bind(f.scope.binding_id)
            .bind([one, two].map(str::to_owned).to_vec())
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(memories, 1);
    }
}

/// Stores memories in the transaction of the holder, with the columns of `like`.
async fn arrive(a: &mut Access, like: &Record, records: &[Record]) {
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload) SELECT tenant_id,binding_id,p->>'id',(p->>'lineage_id')::uuid,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,p FROM memory_item_versions,jsonb_array_elements($3) p WHERE tenant_id=$1 AND id=$2")
        .bind(a.scope.tenant_id)
        .bind(&like.id)
        .bind(json!(records))
        .execute(&mut *a.tx)
        .await
        .unwrap();
}

/// PostgreSQL gives a notice about a search without words. No save causes one: not
/// with only paths, not with a tag, and not for a text it must have word by word.
#[tokio::test]
async fn a_save_without_usable_words_causes_no_notice() {
    let f = empty_fixture().await;
    let mut a = reading(&f).await;
    let heard = Arc::new(AtomicUsize::new(0));
    let _watch = listen(NOTICES, &heard);
    for text in [
        "docs/ops/a.md docs/ops/b.md",
        "Keep <the lamp> &amp; the ½ kiln",
        "Restart the worker after every release.",
        "EX-117",
    ] {
        let comes = stating(&f, text);
        a.duplicate_target(&comes).await.unwrap();
        a.exact_duplicate_target(&comes).await.unwrap();
    }
    assert_eq!(heard.load(Ordering::SeqCst), 0);
    sqlx::query("SELECT plainto_tsquery('simple','')")
        .execute(&mut *a.tx)
        .await
        .unwrap();
    assert_eq!(heard.load(Ordering::SeqCst), 1, "this test hears nothing");
}

#[tokio::test]
async fn the_ranking_made_before_the_lock_is_not_made_again() {
    let (f, agent, admission) = promoting().await;
    let near = stating(&f, "Every quarter rotate the signing keys of the gateway.");
    store(&f, std::slice::from_ref(&near)).await;
    let text = "Rotate the signing keys of the gateway every quarter.";
    let save = saying(&f, admission, text);
    let (rankings, target) = counted(&f, &agent, "near", save, RANKING).await;
    assert_eq!(target, Some(near.id));
    assert_eq!(rankings, 1);
}

/// Nobody writes, so the search before the lock is the only one, also when it found
/// nothing and when it had to rank the whole project.
#[tokio::test]
async fn what_was_found_before_the_lock_is_not_searched_again() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let turned = "Every quarter rotate the signing keys of the gateway.";
    for (stored, comes, repeats) in [
        ("The lamp needs a warm bulb.", text, false),
        (text, text, true),
        (turned, text, true),
        (
            "The lamp needs a warm bulb.",
            "docs/ops/a.md docs/ops/b.md",
            false,
        ),
    ] {
        let (f, agent, admission) = promoting().await;
        let stored = stating(&f, stored);
        store(&f, std::slice::from_ref(&stored)).await;
        let save = saying(&f, admission, comes);
        let (searches, target) = counted(&f, &agent, "once", save, SEARCH).await;
        assert_eq!(target, repeats.then_some(stored.id), "{comes}");
        assert_eq!(searches, 1, "{comes}");
    }
}

/// "Nothing found" is kept too, and somebody else saves the same fact meanwhile.
#[tokio::test]
async fn nothing_found_before_a_write_is_not_believed() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let turned = "Every quarter rotate the signing keys of the gateway.";
    for arrives in [text, turned] {
        let (f, agent, admission) = promoting().await;
        let other = stating(&f, "The lamp needs a warm bulb.");
        store(&f, std::slice::from_ref(&other)).await;
        let fact = stating(&f, arrives);
        let new = std::slice::from_ref(&fact);
        let save = vec![saying(&f, admission, text)];
        let reply = saved_after(&f, &agent, save, async |a| arrive(a, &other, new).await).await;
        assert_eq!(repeats(&reply[0]), Some(fact.id.as_str()));
    }
}

/// The project's number now, and the one the holder of the project started with.
async fn numbers(a: &mut Access) -> (i64, i64) {
    let now = "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1";
    let now = sqlx::query_scalar(now)
        .bind(a.scope.binding_id)
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    (now, a.snapshot)
}

/// An erasure counts for the whole tenant, but raises only the number of the project
/// it was made in. A memory that was promoted to all projects keeps its lineage, so
/// this happens. The kept shortlist still names the memory, and must not bring it.
#[tokio::test]
async fn a_kept_memory_that_was_erased_elsewhere_is_not_used() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let turned = "Every quarter rotate the signing keys of the gateway.";
    for stored in [text, turned] {
        let (f, agent, admission) = promoting().await;
        let gone = stating(&f, stored);
        store(&f, std::slice::from_ref(&gone)).await;
        let elsewhere = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','another-project')")
            .bind(elsewhere).bind(f.scope.tenant_id).bind(Uuid::new_v4()).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready) VALUES($1,true,ARRAY[1,1,1],1,true)")
            .bind(elsewhere).execute(&f.pool).await.unwrap();
        let save = vec![saying(&f, admission, text)];
        let reply = saved_while(&f, &agent, save, async |a| {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
                .bind(a.scope.tenant_id).bind(elsewhere).bind(Uuid::new_v4()).bind(gone.lineage_id).bind(Uuid::new_v4())
                .execute(&mut *a.tx).await.unwrap();
            let (now, before) = numbers(a).await;
            assert_eq!(now, before, "the number tells it, so this proves nothing");
        })
        .await;
        let reply = reply[0].as_ref().unwrap();
        assert_eq!(repeats(reply), None);
        assert!(reply["candidate"]["result_id"].is_string());
    }
}

/// Taking away the right to save does not raise the number either: the lock asks.
#[tokio::test]
async fn a_right_revoked_while_a_save_waits_ends_it() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let (f, agent, admission) = promoting().await;
    store(&f, &[stating(&f, text)]).await;
    let save = vec![saying(&f, admission, text)];
    let reply = saved_while(&f, &agent, save, async |a| {
        sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2")
            .bind(a.scope.binding_id).bind(agent.actor_id).execute(&mut *a.tx).await.unwrap();
        let (now, before) = numbers(a).await;
        assert_eq!(now, before, "the number tells it, so this proves nothing");
    })
    .await;
    assert_eq!(reply[0].as_ref().unwrap_err(), &Error::NotFound);
}

/// A memory that gets a successor or is put away raises the number by itself.
#[tokio::test]
async fn a_kept_memory_that_was_replaced_is_not_used() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let (f, agent, admission) = promoting().await;
    let old = stating(&f, text);
    store(&f, std::slice::from_ref(&old)).await;
    let next = stating(&f, "The lamp needs a warm bulb.");
    let save = vec![saying(&f, admission, text)];
    let reply = saved_while(&f, &agent, save, async |a| {
        arrive(a, &old, std::slice::from_ref(&next)).await;
        let (arrived, _) = numbers(a).await;
        sqlx::query("UPDATE memory_item_versions SET recorded_until=greatest(clock_timestamp(),recorded_from),is_latest=false,successor_id=$3 WHERE tenant_id=$1 AND id=$2")
            .bind(a.scope.tenant_id).bind(&old.id).bind(&next.id).execute(&mut *a.tx).await.unwrap();
        assert!(numbers(a).await.0 > arrived);
    })
    .await;
    assert_eq!(repeats(reply[0].as_ref().unwrap()), None);
}

/// 200 memories arrive that are no duplicates, not even on the shortlist, but are
/// ranked before the near twin. It is now behind the first 200, where the old scan
/// did not look, and the ranking made before the lock does not know that.
#[tokio::test]
async fn a_ranking_from_before_a_write_is_not_believed() {
    let (f, agent, admission) = promoting().await;
    let near = stating(&f, "Every quarter rotate the signing keys of the gateway.");
    store(&f, std::slice::from_ref(&near)).await;
    let text = "Rotate the signing keys of the gateway every quarter.";
    let better: Vec<_> = (0..200)
        .map(|n| {
            let words = "the signing keys of the gateway ".repeat(6);
            stating(&f, &format!("{words} See note {n}."))
        })
        .collect();
    let save = vec![saying(&f, admission, text)];
    let reply = saved_after(&f, &agent, save, async |a| arrive(a, &near, &better).await).await;
    assert_eq!(repeats(&reply[0]), None);
    // The near twin is still there and still the only one that is similar enough.
    let comes = stating(&f, text);
    let mut a = reading(&f).await;
    let found =
        crate::memory::candidates::duplicates::likely(&mut *a.tx, &f.scope, &comes, false).await;
    let found = found.unwrap().found.into_iter();
    let found: Vec<_> = found.map(|c| c.record.id).collect();
    assert!(found.contains(&near.id) && !better.iter().any(|b| found.contains(&b.id)));
}

#[tokio::test]
async fn what_changes_while_a_save_waits_decides() {
    let text = "Rotate the signing keys of the gateway every quarter.";
    let turned = "Every quarter rotate the signing keys of the gateway.";
    // Something else is written meanwhile: the ranking is made again under the lock
    // and names the same memory.
    let (f, agent, admission) = promoting().await;
    let near = stating(&f, turned);
    store(&f, std::slice::from_ref(&near)).await;
    let save = || vec![saying(&f, admission, text)];
    let reply = saved_after(&f, &agent, save(), async |_| {}).await;
    assert_eq!(repeats(&reply[0]), Some(near.id.as_str()));

    // The very same text arrives meanwhile, and comes before the similar one.
    let (f, agent, admission) = promoting().await;
    let near = stating(&f, turned);
    store(&f, std::slice::from_ref(&near)).await;
    let same = stating(&f, text);
    let arrives = std::slice::from_ref(&same);
    let reply = saved_after(&f, &agent, vec![saying(&f, admission, text)], async |a| {
        arrive(a, &near, arrives).await
    })
    .await;
    assert_eq!(repeats(&reply[0]), Some(same.id.as_str()));

    // The memory is erased meanwhile: the save must not lean on it.
    let (f, agent, admission) = promoting().await;
    let gone = stating(&f, turned);
    store(&f, std::slice::from_ref(&gone)).await;
    let reply = saved_after(&f, &agent, vec![saying(&f, admission, text)], async |a| {
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
            .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(Uuid::new_v4()).bind(gone.lineage_id).bind(Uuid::new_v4())
            .execute(&mut *a.tx).await.unwrap();
    })
    .await;
    assert_eq!(repeats(&reply[0]), None);
    assert!(reply[0]["candidate"]["result_id"].is_string());
}
