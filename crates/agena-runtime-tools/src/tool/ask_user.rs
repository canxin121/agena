use std::collections::BTreeMap;

use crate::part::AskUserToolInput;

use super::{ToolError, ToolExecutionView, ToolPayloadExecution, ToolPayloadOutput};

/// Validates `input` and returns `ToolError::UserInputRequired` so the session suspends for user answers.
pub fn execute(input: &AskUserToolInput) -> Result<super::ToolPayloadExecution, ToolError> {
    let normalized = normalize(input)?;
    Err(ToolError::UserInputRequired(Box::new(normalized)))
}

/// Validates and normalizes an `AskUserToolInput` payload without executing it.
pub fn validate(input: &AskUserToolInput) -> Result<(), ToolError> {
    normalize(input).map(|_| ())
}

fn normalize(input: &AskUserToolInput) -> Result<AskUserToolInput, ToolError> {
    AskUserToolInput::parse_input(
        serde_json::to_value(input).map_err(|err| ToolError::invalid_input_error(&err))?,
    )
    .map_err(|err| ToolError::invalid_input_error(&err))
}

/// Builds the completed `ToolPayloadExecution` for a user-answered `ask_user` call.
pub fn execution_from_answers(
    input: &AskUserToolInput,
    answers: BTreeMap<String, Vec<String>>,
) -> ToolPayloadExecution {
    let mut lines = vec!["Answers:".to_string()];
    let mut answered = 0;
    let mut selections = 0;
    for (index, question) in input.questions.iter().enumerate() {
        if let Some(answer) = answers
            .get(&index.to_string())
            .filter(|answer| !answer.is_empty())
        {
            answered += 1;
            selections += answer.len();
            let label = if question.header.is_empty() {
                question.question.clone()
            } else {
                format!("{} · {}", question.header, question.question)
            };
            lines.push(format!("- {label} — {}", answer.join(", ")));
        }
    }

    let mut view = ToolExecutionView::simple(
        "Ask user",
        format!("{answered} of {} questions answered", input.questions.len()),
        lines.join("\n"),
    );
    view.metadata
        .insert("answer_count".into(), answered.to_string());
    view.metadata
        .insert("answered_question_count".into(), answered.to_string());
    view.metadata
        .insert("selection_count".into(), selections.to_string());
    view.metadata.insert(
        "question_count".to_string(),
        input.questions.len().to_string(),
    );

    ToolPayloadExecution::new(
        ToolPayloadOutput::AskUser {
            answers,
            timed_out: false,
        },
        view,
    )
}

/// Builds the completed `ToolPayloadExecution` when an `ask_user` prompt times out without a reply.
pub fn execution_from_timeout(input: &AskUserToolInput) -> ToolPayloadExecution {
    let mut view = ToolExecutionView::simple(
        "Ask user",
        "Timed out",
        "No user response before the deadline. A timeout is not approval. Continue only independent, already-authorized work; do not perform actions that required this answer.",
    );
    view.metadata
        .insert("timed_out".to_string(), "true".to_string());
    view.metadata.insert(
        "question_count".to_string(),
        input.questions.len().to_string(),
    );
    ToolPayloadExecution::new(
        ToolPayloadOutput::AskUser {
            answers: BTreeMap::new(),
            timed_out: true,
        },
        view,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_select_answers_one_question_and_labels_the_receipt() {
        let input: AskUserToolInput = serde_json::from_value(serde_json::json!({"questions": [
            {"header": "Colors", "question": "Which colors?", "multiple": true,
             "options": [{"label":"Blue"}, {"label":"Red"}]},
            {"header": "Size", "question": "Which size?", "options": [{"label":"Small"}]}
        ]}))
        .unwrap();
        let response = execution_from_answers(
            &input,
            BTreeMap::from([("0".into(), vec!["Blue".into(), "Red".into()])]),
        );
        assert_eq!(response.view.metadata["answered_question_count"], "1");
        assert_eq!(response.view.metadata["selection_count"], "2");
        assert!(
            response
                .view
                .output_text
                .contains("Colors · Which colors? — Blue, Red")
        );
        assert!(!response.view.output_text.contains("Which size?"));
    }
}
