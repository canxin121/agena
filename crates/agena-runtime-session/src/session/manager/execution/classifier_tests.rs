use super::*;

fn user(text: impl Into<String>) -> ClassifierHistoryEntry {
    let payload = EntryPayload::User {
        document: ComposerDocument(vec![ComposerNode::Text { text: text.into() }]),
        author: None,
        origin: None,
        model_context: Vec::new(),
    };
    ClassifierHistoryEntry {
        user: true,
        text: classifier_user_text(&payload).unwrap(),
    }
}

fn context(text: String) -> ClassifierHistoryEntry {
    ClassifierHistoryEntry { user: false, text }
}

#[test]
fn classifier_renders_retained_user_notices_and_checkpoint_in_chronological_order() {
    let transcript = classifier_transcript(
        vec![
            user("Correction: keep the draft."),
            context("The draft is still open.\n".into()),
            context(classifier_checkpoint_text("Working on a draft.").unwrap()),
            user("Open the draft."),
        ],
        false,
    );
    assert_eq!(
        transcript,
        "Open the draft.\n[Conversation checkpoint]\nWorking on a draft.\n[/Conversation checkpoint]\nThe draft is still open.\nCorrection: keep the draft.\n"
    );
}

#[test]
fn classifier_keeps_recent_complete_entries_when_history_exceeds_16_kib() {
    let recent = "draft details ".repeat(900);
    let old = "obsolete instruction ".repeat(500);
    let transcript = classifier_transcript(
        vec![
            user("Correction: do not publish."),
            context("A draft was prepared.\n".into()),
            user(&recent),
            user(old),
            user("oldest"),
        ],
        false,
    );
    assert_eq!(
        transcript,
        format!(
            "{CLASSIFIER_HISTORY_OMISSION}{recent}\nA draft was prepared.\nCorrection: do not publish.\n"
        )
    );
    assert!(transcript.len() <= CLASSIFIER_HISTORY_BYTES);
}

#[test]
fn classifier_preserves_both_ends_of_an_oversized_newest_user_entry() {
    let message = format!(
        "Keep the draft. {}\nCorrection: archive it locally.",
        "界".repeat(7_000)
    );
    let transcript = classifier_transcript(vec![user(message), user("old instruction")], false);
    assert!(transcript.starts_with(&format!("{CLASSIFIER_HISTORY_OMISSION}Keep the draft. ")));
    assert!(transcript.contains(CLASSIFIER_ENTRY_OMISSION));
    assert!(transcript.ends_with("\nCorrection: archive it locally.\n"));
    assert!(!transcript.contains("old instruction"));
    assert!(transcript.len() <= CLASSIFIER_HISTORY_BYTES);
}

#[test]
fn classifier_reserves_the_latest_user_text_when_a_newer_notice_fills_the_budget() {
    let notice = format!("Notice start {} Notice end.\n", "🙂".repeat(6_000));
    let transcript = classifier_transcript(
        vec![
            context(notice),
            user("Do not send."),
            user("Unneeded earlier instruction."),
        ],
        true,
    );
    assert!(transcript.starts_with(&format!(
        "{CLASSIFIER_HISTORY_OMISSION}Do not send.\nNotice start "
    )));
    assert!(transcript.contains(CLASSIFIER_ENTRY_OMISSION));
    assert!(transcript.ends_with(" Notice end.\n"));
    assert!(transcript.len() <= CLASSIFIER_HISTORY_BYTES);
}
