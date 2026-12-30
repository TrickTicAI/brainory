//! EX-203: how one memory reads at a task start. The whole lesson with its
//! reason, cut only where a sentence ends, and a short handle in place of the
//! full ids. The task-start lines of task memories, owner rules and standing
//! instructions all use it.

/// About this many characters of a lesson are shown (title included).
pub const LESSON_CHARS: usize = 600;
/// Characters of a memory id a handle keeps, after its kind prefix.
const HANDLE_CHARS: usize = 6;

/// One line: every run of whitespace, newlines included, becomes one space.
pub fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove only the generated copy of a correction preview. Match against
/// the already filtered and clipped line, so no saved space can expose more
/// content. Leave the 81-character cutoff alone if it cuts through a word.
pub(in crate::memory::retrieval) fn compact_correction(
    record: &crate::memory::domain::Record,
    line: &str,
) -> Option<String> {
    if record.metadata["source"] != "owner_correction" {
        return None;
    }
    let preview = record.title.strip_prefix("Owner correction · ")?;
    if preview.is_empty()
        || preview.chars().count() > 81
        || !preview
            .split(' ')
            .eq(record.summary.split_whitespace().take(9))
    {
        return None;
    }
    let (lead, body) = line.split_once(&format!("{}: ", record.title))?;
    if !matches!(lead, "- " | "- [project] " | "- [global] ") {
        return None;
    }
    body.strip_prefix(preview)?.strip_prefix(' ')?;
    Some(format!("{lead}Owner correction: {body}"))
}

/// Lower-case words only, to see whether one text already says another.
fn plain(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Byte offsets just after each sentence end: `.`, `!` or `?` followed by
/// whitespace or the end of the text.
fn sentence_ends(text: &str) -> Vec<usize> {
    let mut ends = vec![];
    for (i, c) in text.char_indices() {
        if matches!(c, '.' | '!' | '?') {
            let after = i + c.len_utf8();
            if text[after..].chars().next().is_none_or(char::is_whitespace) {
                ends.push(after);
            }
        }
    }
    ends
}

/// `text` on one line within `max` characters. Whole when it fits; else up
/// to the last sentence end that keeps at least half of `max`; else up to the
/// last whole word, marked with "…". Never cut inside a word.
pub fn clip(text: &str, max: usize) -> String {
    let text = flat(text);
    if text.chars().count() <= max {
        return text;
    }
    let head_end = text.char_indices().nth(max).map_or(text.len(), |(i, _)| i);
    if let Some(end) = sentence_ends(&text)
        .into_iter()
        .take_while(|e| *e <= head_end)
        .last()
        .filter(|e| text[..*e].chars().count() >= max / 2)
    {
        return text[..end].to_owned();
    }
    // Room for the mark; the word that crosses the limit is left out whole.
    let room_end = text
        .char_indices()
        .nth(max.saturating_sub(1))
        .map_or(text.len(), |(i, _)| i);
    let room = &text[..room_end];
    let cut = if text[room_end..].starts_with(' ') {
        room_end
    } else {
        room.rfind(' ').unwrap_or(room_end)
    };
    format!(
        "{}…",
        text[..cut].trim_end_matches([' ', ',', ';', ':', '-'])
    )
}

/// The lesson after its title: the summary, then the sentences of the
/// content that the title and summary do not already say, within `max`
/// characters and cut at a sentence end. Content that looks like a secret is
/// never shown.
pub fn lesson(title: &str, summary: &str, content: &str, max: usize) -> String {
    let mut body = flat(summary);
    if plain(&body) == plain(title) {
        body.clear();
    }
    let content = flat(content);
    if body.chars().count() < max
        && !content.is_empty()
        && crate::memory::domain::raw_secret_signal(&content).is_none()
    {
        let mut said = plain(&format!("{title} {body}"));
        let mut start = 0;
        let mut ends = sentence_ends(&content);
        if ends.last() != Some(&content.len()) {
            ends.push(content.len());
        }
        for end in ends {
            let sentence = content[start..end].trim();
            start = end;
            let words = plain(sentence);
            if words.is_empty() || said.contains(&words) {
                continue;
            }
            if body.chars().count() >= max {
                break;
            }
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(sentence);
            said.push(' ');
            said.push_str(&words);
        }
    }
    clip(&body, max)
}

/// The short form of a memory id shown at a task start: its kind prefix and
/// the last few letters or digits (`mem_0f320fe8-…-41592339c4ff` reads
/// `mem_39c4ff`). The client resolves it back through the recall receipt it
/// kept for that delivery. A short id is shown whole.
pub fn handle(id: &str) -> String {
    let Some((kind, rest)) = id.split_once('_') else {
        return id.to_owned();
    };
    let tail: Vec<char> = rest.chars().filter(char::is_ascii_alphanumeric).collect();
    if tail.len() <= HANDLE_CHARS + 2 {
        return id.to_owned();
    }
    let kept: String = tail[tail.len() - HANDLE_CHARS..].iter().collect();
    format!("{kind}_{kept}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_keeps_whole_text_or_ends_at_a_sentence_or_a_whole_word() {
        assert_eq!(clip("Short.\n  Two lines.", 600), "Short. Two lines.");
        let text = format!(
            "{} Second sentence runs past the limit here.",
            "a".repeat(30) + "."
        );
        assert_eq!(clip(&text, 50), "a".repeat(30) + ".");
        // No sentence end in the first half: the last whole word and a mark.
        let words = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let cut = clip(words, 24);
        assert_eq!(cut, "alpha beta gamma delta…");
        assert!(cut.chars().count() <= 24);
        // A version number or a path is not a sentence end.
        let dotted = "Use v1.2 of the tool and keep notes in docs/a.b with care always";
        assert_eq!(clip(dotted, 30), "Use v1.2 of the tool and keep…");
        let greek = "λόγος ".repeat(40);
        let cut = clip(&greek, 40);
        assert!(cut.chars().count() <= 40 && cut.ends_with('…') && !cut.contains("λόγ…"));
    }

    #[test]
    fn lesson_adds_the_reason_from_the_content_once() {
        let body = lesson(
            "Worktrees",
            "Use one worktree per task.",
            "Use one worktree per task. Why: two agents in one checkout overwrite each other. \
             Applies when several agents run.",
            600,
        );
        assert_eq!(
            body,
            "Use one worktree per task. Why: two agents in one checkout overwrite each other. \
             Applies when several agents run."
        );
        // A summary that only repeats the title gives way to the content.
        assert_eq!(
            lesson("Deploy", "deploy", "Run the release script.", 600),
            "Run the release script."
        );
        // Content that looks like a secret is never shown.
        assert_eq!(
            lesson(
                "Deploy",
                "Checklist",
                "token ghp_0123456789abcdefghijklmnop",
                600
            ),
            "Checklist"
        );
        let long: String = (0..30)
            .map(|n| format!("Sentence number {n} is long enough to matter. "))
            .collect();
        let shown = lesson("T", "", &long, 600);
        assert!(shown.chars().count() <= 600 && shown.ends_with('.'));
    }

    #[test]
    fn handles_keep_the_kind_and_the_last_characters() {
        assert_eq!(
            handle("mem_0f320fe8-26ea-4ee2-94e6-41592339c4ff"),
            "mem_39c4ff"
        );
        assert_eq!(handle("mem_01a10cefd84b7d72b1cef8ce4ab0f62c"), "mem_b0f62c");
        assert_eq!(
            handle("memcand_0f320fe8-26ea-4ee2-94e6-41592339c4ff"),
            "memcand_39c4ff"
        );
        assert_eq!(handle("mem_rule_0"), "mem_rule_0");
        assert_eq!(handle("fixture"), "fixture");
    }
}
