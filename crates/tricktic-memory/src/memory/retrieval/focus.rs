//! EX-215: a task start asks the reranker the way a focused question does.
//!
//! On the copy of the 30 November 2026 backup the same store answered a short
//! asked question well and the whole task text badly: a focused question
//! scored the needed lesson 0.72 to 0.84 at the reranker, the task text 0.40 to
//! 0.57. The task text the client sends carries a launch phrase ("Work on board
//! card X:") and labelled lines (repository, task, title, branch, files) that
//! name where the work happens, not what it is about.
//!
//! Compared on that copy (docs/ops/memory-today.md, EX-215), the reranker
//! reads the task itself, identifiers in words, asked as a question about
//! earlier lessons. Task starts that delivered the needed lesson went from 4 to
//! 6 of 18, and unrelated tasks that received a memory from 3 to 0 of 15, at
//! no added time. Scoring against several parts of the task and keeping the
//! best score let unrelated memories through instead (silence 12 to 8 of 15).
//!
//! Only the reranker's query changes. The candidates (lexical and similarity
//! search on the full text), the delivery floors, the number of places and
//! every scope, trust and erasure check are those of any task start.

/// Recorded in the reranking report of a task start that asked this way.
pub const POLICY: &str = "task-question/v1";
/// A task shorter than this many words is asked as it is.
const MIN_WORDS: usize = 3;
/// The labelled lines the client adds after the prompt
/// (clients/agent/automatic_context.py `context_query`).
const LABELS: [&str; 6] = [
    "Repository:",
    "Task:",
    "Title:",
    "Branch:",
    "Files:",
    "Tool context:",
];

/// The reranker's question for a task start's text, or `None` to ask the
/// text as it is.
pub fn task_question(query: &str) -> Option<String> {
    let task = expand(strip_launch(prompt_text(query)));
    (task.split_whitespace().count() >= MIN_WORDS).then(|| {
        format!(
            "Which lessons, rules or gotchas from earlier work apply to this task? Task: {task}"
        )
    })
}

/// Remove the host's checkout metadata and keep the actual task. Card launches
/// start with the title followed by board workflow boilerplate.
pub(super) fn task_text(query: &str) -> &str {
    let prompt = prompt_text(query);
    let stripped = strip_launch(prompt);
    if stripped != prompt {
        stripped.lines().next().unwrap_or_default()
    } else {
        prompt
    }
}

fn prompt_text(query: &str) -> &str {
    let mut offset = 0;
    for line in query.split_inclusive('\n') {
        if LABELS
            .iter()
            .any(|label| line.trim_start().starts_with(label))
        {
            break;
        }
        offset += line.len();
    }
    query[..offset].trim()
}

/// "Work on board card EX-215: Title" is about its title.
fn strip_launch(prompt: &str) -> &str {
    let lower = prompt.to_ascii_lowercase();
    for start in ["work on board card ", "work on card "] {
        if let Some(rest) = lower.strip_prefix(start) {
            if let Some(colon) = rest.find(": ") {
                let unit = &rest[..colon];
                if !unit.is_empty() && !unit.contains(char::is_whitespace) {
                    return prompt[start.len() + colon + 2..].trim();
                }
            }
        }
    }
    prompt
}

/// Words a reranker reads: `service_test.Fixture::test_96_real_browser`
/// becomes `service test Fixture test 96 real browser`. Ordinary words stay.
fn expand(text: &str) -> String {
    text.split_whitespace()
        .map(|token| {
            let identifier = token
                .trim_matches(|c: char| !c.is_alphanumeric())
                .contains(['_', '.', ':', '/', '\\']);
            if identifier {
                token
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                token.to_string()
            }
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(question: Option<String>) -> String {
        question
            .expect("a question")
            .split_once("Task: ")
            .expect("the task part")
            .1
            .to_string()
    }

    #[test]
    fn a_launch_is_asked_about_its_title_with_identifiers_in_words() {
        let q = task_question(
            "Work on board card AB-12: Fix failing test validate.sh:apps.api.tests.unit_test.Case::test_7_login_flow\nRepository: demo\nTask: AB-12\nTitle: Fix failing test validate.sh:apps.api.tests.unit_test.Case::test_7_login_flow\nBranch: agent/ab-12",
        );
        assert!(q
            .as_deref()
            .unwrap()
            .starts_with("Which lessons, rules or gotchas"));
        assert_eq!(
            task(q),
            "Fix failing test validate sh apps api tests unit test Case test 7 login flow"
        );
    }

    #[test]
    fn labelled_lines_are_left_out_and_sentences_kept() {
        let q = task_question(
            "Redesign the Settings screen: it is hard to read on the phone.\nShow me the result.\nRepository: demo\nFiles: a.rs b.rs",
        );
        assert_eq!(
            task(q),
            "Redesign the Settings screen: it is hard to read on the phone. Show me the result."
        );
    }

    #[test]
    fn versions_ordinary_words_and_unit_names_stay_readable() {
        let q = task_question(
            "Merge EXR-504 and bump the web version to 1.2.3 in apps/web/package.json",
        );
        assert_eq!(
            task(q),
            "Merge EXR-504 and bump the web version to 1 2 3 in apps web package json"
        );
        // A launch phrase without a unit, or with spaces in it, is ordinary text.
        assert_eq!(
            task(task_question("Work on board card: tidy the login form")),
            "Work on board card: tidy the login form"
        );
    }

    #[test]
    fn a_task_too_short_to_ask_is_left_as_it_is() {
        assert_eq!(task_question("fix auth"), None);
        assert_eq!(task_question(""), None);
        assert_eq!(task_question("Repository: demo\nTask: AB-12"), None);
        assert_eq!(
            task_question("Work on board card AB-12: fix auth\nRepository: demo"),
            None
        );
    }

    #[test]
    fn non_ascii_text_is_handled() {
        let q = task_question("Work on board card AB-12: תקן את מסך הכניסה שלנו 🧠");
        assert_eq!(task(q), "תקן את מסך הכניסה שלנו 🧠");
    }
}
