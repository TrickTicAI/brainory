//! Which words must a memory contain to be a duplicate of a save? The answer
//! lets the text index bring the few memories worth comparing, instead of
//! ranking the whole project.
//!
//! `reconcile::similarity` compares the words of two texts as vectors with 256
//! places. A text without some of the save's words has nothing in their places,
//! so it can reach at most `sqrt(1 - their share)`. For 0.92 it may miss words
//! with 15.4% of the squared length. If at most `m` words can be missing, then of
//! `m + 1` groups of words at least one is there completely.
use crate::memory::{
    jobs::processing::consolidation::reconcile::place,
    quality::criteria::{duplicate_identifiers, MEMORY_DUPLICATE_SIMILARITY_THRESHOLD},
};
use std::collections::{BTreeMap, BTreeSet};

/// Up to this many usable words the groups are exact. In longer texts words share
/// places so often that no group could be asked for.
const EXACT_WORDS: usize = 48;
const REQUIRED: usize = 8;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Words {
    /// Every duplicate contains all of these.
    pub required: Vec<String>,
    /// Every duplicate contains all words of at least one of these.
    pub groups: Vec<String>,
}

struct Word<'a> {
    text: Option<&'a str>,
    usable: bool,
    place: usize,
}

pub(super) fn of(content: &str) -> Words {
    let mut words = BTreeMap::<String, Word>::new();
    let mut length = [0.0f64; 256];
    let mut required = BTreeSet::new();
    let mut tag = false;
    for word in content.split_whitespace() {
        // The text index drops <tags>, together with the words inside. This only
        // looks for the usual ones: duplicates.sql asks PostgreSQL itself.
        tag |= word.contains('<');
        let identifiers = duplicate_identifiers(word);
        if !tag {
            // Identifiers are the same in both texts. Only plain ones: around a
            // path or an address a full stop can change what the index stores.
            required.extend(identifiers.iter().filter(|i| plain(i)).copied());
        }
        let tokens: Vec<_> = word
            .split(|c: char| !c.is_alphanumeric())
            .filter(|token| !token.is_empty())
            .collect();
        for token in &tokens {
            let (place, weight) = place(token);
            length[place] += f64::from(weight);
            let known = words.entry(token.to_lowercase()).or_insert(Word {
                text: None,
                usable: true,
                place,
            });
            known.usable &= !tag && identifiers.is_empty() && indexed_alone(word);
            // Without the signs around it: of `pump..` the index stores `pump` and `..`.
            if tokens.len() == 1 {
                known.text.get_or_insert(token);
            }
        }
        if word.contains(['<', '>']) {
            tag = word.rfind('<') > word.rfind('>');
        }
    }
    let mut shared = [0usize; 256];
    for word in words.values() {
        shared[word.place] += 1;
    }
    // The heaviest words first: the fewest of them can be missing.
    let mut usable: Vec<_> = words
        .values()
        .filter(|word| word.usable)
        .filter_map(|word| Some((length[word.place].powi(2), word.text?, shared[word.place])))
        .collect();
    usable.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    // A little more than the threshold allows, for the rounding of f32.
    let spare = (1.0 - MEMORY_DUPLICATE_SIMILARITY_THRESHOLD.powi(2) + 0.001)
        * length.iter().map(|n| n * n).sum::<f64>();
    // Two words in one place can stand in for each other, so neither counts.
    let alone: Vec<_> = usable.iter().filter(|word| word.2 == 1).collect();
    let (mut size, mut count, mut take) = (0, 0, 0);
    for n in 1..=alone.len() {
        let (mut left, mut missing) = (spare, 0);
        for word in alone[..n].iter().rev() {
            left -= word.0;
            if left < 0.0 {
                break;
            }
            missing += 1;
        }
        if n / (missing + 1) > size {
            (size, count, take) = (n / (missing + 1), missing + 1, n);
        }
    }
    let mut chosen: Vec<&str> = alone[..take].iter().map(|word| word.1).collect();
    if size < 2 && usable.len() > EXACT_WORDS {
        // A long text: up to a quarter of its different words may be missing. The
        // old scan could still call such a text a duplicate: its repeated words
        // outweigh the others, or other words fell into the same places. The save
        // then stays its own.
        chosen = usable.iter().map(|word| word.1).collect();
        count = usable.len() / 4 + 1;
    }
    // Long words are rare ones, so every group gets some of them.
    chosen.sort_by_key(|word| (std::cmp::Reverse(word.chars().count()), *word));
    let mut groups = vec![Vec::new(); count];
    for (n, word) in chosen.into_iter().enumerate() {
        groups[n % count].push(word);
    }
    let mut required: Vec<_> = required.into_iter().collect();
    required.sort_by_key(|word| (std::cmp::Reverse(word.len()), *word));
    required.truncate(REQUIRED);
    Words {
        required: required.into_iter().map(str::to_owned).collect(),
        groups: groups.into_iter().map(|group| group.join(" ")).collect(),
    }
}

/// Whether the index of a text with this word has the word without the signs around
/// it. PostgreSQL reads `&word;` as a sign, and keeps marks without a width (a Hebrew
/// direction mark, a loose accent) as part of the word. It also writes the last
/// sigma of a Greek word in capitals in another way.
fn indexed_alone(word: &str) -> bool {
    word.chars().all(|c| {
        if c.is_ascii() {
            c != '&'
        } else {
            c.is_alphanumeric()
        }
    }) && !word.to_lowercase().contains('ς')
}

/// Letters, digits and single `-` or `_` between them.
fn plain(identifier: &str) -> bool {
    identifier
        .split(['-', '_'])
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}
