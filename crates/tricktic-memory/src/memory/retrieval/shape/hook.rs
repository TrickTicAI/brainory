use super::text;
use super::*;

/// EX-203: one task memory as an agent reads it at a task start: its title
/// and the whole lesson (summary, then what the content adds, up to about
/// `LESSON_CHARS`, cut where a sentence ends), then its short handle. The
/// block header names the recall receipt once; the item carries no other id.
/// Returns whether content beyond the summary was shown; that part draws on
/// `remaining`, the summary is counted with the item's other strings.
pub(super) fn render(
    item: &mut Value,
    scope: &str,
    content: Option<&str>,
    remaining: &mut usize,
) -> bool {
    let title = item["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| item["summary"].as_str())
        .unwrap_or("Memory");
    let title = text::flat(title);
    let summary = item["summary"].as_str().unwrap_or("");
    let room = text::LESSON_CHARS
        .saturating_sub(title.chars().count() + 2)
        .max(text::LESSON_CHARS / 2);
    let short = text::lesson(&title, summary, "", room);
    let full = content.map_or_else(|| short.clone(), |c| text::lesson(&title, summary, c, room));
    let added = full.chars().count().saturating_sub(short.chars().count());
    let included = added > 0 && added <= *remaining;
    let body = if included {
        *remaining -= added;
        full
    } else {
        short
    };
    let label = if scope == "global_user" {
        "global"
    } else {
        "project"
    };
    let mut line = format!("- [{label}] {title}");
    if !body.is_empty() {
        line.push_str(": ");
        line.push_str(&body);
    }
    line.push_str(&format!(
        " ({})",
        text::handle(item["id"].as_str().unwrap_or_default())
    ));
    item["injection_text"] = json!(line);
    included
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(item: &Value, content: Option<&str>, budget: usize) -> (String, bool, usize) {
        let mut row = item.clone();
        let mut remaining = budget;
        let shown = render(&mut row, "project", content, &mut remaining);
        (
            row["injection_text"].as_str().unwrap().to_owned(),
            shown,
            remaining,
        )
    }

    #[test]
    fn a_task_memory_shows_its_whole_lesson_and_a_short_handle() {
        let item = json!({"id":"mem_0f320fe8-26ea-4ee2-94e6-41592339c4ff","title":"Deploy",
            "summary":"Use the release script.","content":null});
        let content = "Use the release script. Why: the old copy skips the migration. \
                       Applies when a schema changed.";
        let (text, shown, remaining) = line(&item, Some(content), 1000);
        assert_eq!(
            text,
            "- [project] Deploy: Use the release script. Why: the old copy skips the migration. \
             Applies when a schema changed. (mem_39c4ff)"
        );
        assert!(shown);
        assert_eq!(remaining, 1000 - 70);
        // Without room, the summary alone; the item never carries the full ids.
        let (text, shown, remaining) = line(&item, Some(content), 10);
        assert_eq!(
            text,
            "- [project] Deploy: Use the release script. (mem_39c4ff)"
        );
        assert!(!shown && remaining == 10);
        assert!(!text.contains("recall_id") && !text.contains("memory_item_id"));
    }

    #[test]
    fn a_long_lesson_ends_at_a_sentence_and_never_mid_word() {
        let summary: String = (0..40)
            .map(|n| format!("Step {n} keeps the backup safe before the restore. "))
            .collect();
        let item = json!({"id":"mem_01a10cefd84b7d72b1cef8ce4ab0f62c","title":"Restore order",
            "summary":summary});
        let (text, _, _) = line(&item, None, 0);
        let body = text
            .strip_prefix("- [project] Restore order: ")
            .and_then(|t| t.strip_suffix(" (mem_b0f62c)"))
            .unwrap();
        assert!(body.ends_with("restore.") && body.chars().count() <= text::LESSON_CHARS);
        assert!(body.chars().count() > text::LESSON_CHARS / 2);
    }
}
