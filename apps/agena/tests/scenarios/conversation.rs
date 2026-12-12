use super::fixture;
use agena_testkit::{FunctionCall, Reply, RequestMatch, TestResult, Usage};
use anyhow::ensure;
use serde_json::json;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_uses_real_provider_and_preserves_conversation_context() -> TestResult {
    fixture()
        .run(|case| async move {
            let model = case.model();
            let first = model
                .expect(RequestMatch::user_text("first-user-marker").streaming(true))
                .named("initial user request")
                .check(|request| {
                    ensure!(
                        request.model() == Some("fake-model"),
                        "wrong configured model"
                    );
                    ensure!(
                        request.path == "/v1/responses",
                        "provider bypassed Responses endpoint"
                    );
                    Ok(())
                })
                .reply(Reply::text("first-local-answer").usage(Usage::tokens(21, 5)));
            let second = model
                .expect(RequestMatch::user_text("second-user-marker"))
                .after(&first)
                .check(|request| {
                    let body = request.body.to_string();
                    ensure!(
                        body.contains("first-user-marker"),
                        "history lost first user message"
                    );
                    ensure!(
                        body.contains("first-local-answer"),
                        "history lost real assistant output"
                    );
                    Ok(())
                })
                .reply(Reply::text("second-local-answer"));

            let user = case.user().new_session().await?;
            let first_run = user.send("first-user-marker").await?;
            let first_result = first_run.wait_settled().await?;
            first_result.assert_succeeded()?;
            first_result.assert_assistant_text("first-local-answer")?;
            let second_run = user.send("second-user-marker").await?;
            let result = second_run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("second-local-answer")?;
            ensure!(first_run.receipt().execution_id != second_run.receipt().execution_id);
            ensure!(first_run.receipt().message_id != second_run.receipt().message_id);
            second.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_partial_text_can_be_cancelled_at_the_real_http_boundary() -> TestResult {
    fixture()
        .run(|case| async move {
            let reply = case
                .model()
                .expect(RequestMatch::user_text("cancel-stream-marker"))
                .reply(
                    Reply::text_chunks(["visible-part可取消", "must-not-appear"])
                        .with_thinking_chunks(["reasoning before visible text"])
                        .fragment_bytes(3)
                        .hold_after_text_chunks(1),
                );
            let user = case.user().new_session().await?;
            let run = user.send("cancel-stream-marker").await?;
            reply.observed().await?;
            run.wait_text_contains("visible-part可取消").await?;
            run.cancel().await?;
            let result = run.wait_settled().await?;
            result.assert_cancelled()?;
            ensure!(
                !result.assistant_text.contains("must-not-appear"),
                "held bytes leaked"
            );
            reply.disconnected().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_text_gate_releases_a_complete_fragmented_response() -> TestResult {
    fixture()
        .run(|case| async move {
            let reply = case
                .model()
                .expect(RequestMatch::user_text("release-text-gate-marker"))
                .reply(
                    Reply::text_chunks(["可见开头", "，随后完成"])
                        .with_thinking_chunks(["first thought", "second thought"])
                        .hold_after_text_chunks(1)
                        .fragment_bytes(2),
                );
            let user = case.user().new_session().await?;
            let run = user.send("release-text-gate-marker").await?;
            run.wait_text_contains("可见开头").await?;
            ensure!(
                !run.status().await?.phase.is_terminal(),
                "text gate failed to keep the real execution in progress"
            );
            reply.release();
            let result = run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("可见开头，随后完成")?;
            reply.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_sessions_match_by_content_instead_of_arrival_order() -> TestResult {
    fixture()
        .run(|case| async move {
            let model = case.model();
            let left = model
                .expect(RequestMatch::user_text("parallel-left-marker"))
                .reply(Reply::text("left-answer").held());
            let right = model
                .expect(RequestMatch::user_text("parallel-right-marker"))
                .reply(Reply::text("right-answer"));
            let left_user = case.user().new_session().await?;
            let right_user = case.user().new_session().await?;
            let (left_run, right_run) = tokio::try_join!(
                left_user.send("parallel-left-marker"),
                right_user.send("parallel-right-marker")
            )?;
            left.observed().await?;
            let right_result = right_run.wait_settled().await?;
            right_result.assert_succeeded()?;
            right_result.assert_assistant_text("right-answer")?;
            ensure!(!left_run.status().await?.phase.is_terminal());
            left.release();
            let left_result = left_run.wait_settled().await?;
            left_result.assert_succeeded()?;
            left_result.assert_assistant_text("left-answer")?;
            right.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_responses_stream_survives_past_request_timeout_secs() -> TestResult {
    fixture()
        .configure_global(|config| {
            config["providers"]["testkit"]["network"] =
                json!({"request_timeout_secs": 2, "connect_timeout_secs": 2});
        })
        .run(|case| async move {
            let model = case.model();
            // 4 reasoning chunks + 1 item.added + 7 argument deltas + done + item.done + completed
            // = 15 SSE frames * 350ms ~= 4.9s total (> 2x request_timeout_secs), including > 2.8s
            // of buffered `function_call_arguments.delta` frames before `response.completed`.
            let call = FunctionCall::new("call_slow_args", "tools_list", json!({}))
                .arguments_chunks(["{", " ", " ", " ", " ", " ", "}"]);
            let first = model
                .expect(RequestMatch::user_text("slow-active-stream-marker").streaming(true))
                .named("slow active responses stream")
                .reply(
                    Reply::function_calls([call])
                        .with_thinking_chunks(["plan-1 ", "plan-2 ", "plan-3 ", "plan-4 "])
                        .chunk_delay(Duration::from_millis(350)),
                );
            let second = model
                .expect(RequestMatch::tool_output("call_slow_args").streaming(true))
                .after(&first)
                .named("post-tool final answer")
                .reply(Reply::text("stream-survived-request-timeout"));

            let user = case.user().new_session().await?;
            let result = user
                .send("slow-active-stream-marker")
                .await?
                .wait_settled()
                .await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("stream-survived-request-timeout")?;
            second.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_responses_stream_fails_with_provider_timeout() -> TestResult {
    fixture()
        .configure_global(|config| {
            config["providers"]["testkit"]["network"] =
                json!({"request_timeout_secs": 1, "connect_timeout_secs": 1});
        })
        .run(|case| async move {
            let stalled = case
                .model()
                .expect(RequestMatch::user_text("stalled-stream-marker").streaming(true))
                .named("stalled responses stream")
                .reply(
                    Reply::text("never-arrives")
                        .with_thinking_chunks(["partial thought before stall"])
                        .hold_after_chunks(1),
                );

            let user = case.user().new_session().await?;
            let started = Instant::now();
            let result = user
                .send("stalled-stream-marker")
                .await?
                .wait_settled()
                .await?;
            let elapsed = started.elapsed();
            result.assert_failed()?;
            ensure!(
                elapsed < Duration::from_secs(10),
                "stalled stream took too long to time out: {elapsed:?}"
            );
            let parts = user.parts().await?;
            ensure!(
                parts.iter().any(|part| part.kind == "error"
                    && part.message_id == Some(result.status.message_id)
                    && part.content["problem"]["code"] == "provider.connection_failed"
                    && part.content["problem"]["category"] == "timeout"
                    && part.content["problem"]["retry"] == "backoff"
                    && part.content["problem"]["recovery"] == "retry"),
                "expected provider.connection_failed timeout problem, got: {parts:?}"
            );
            stalled.disconnected().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_not_found_http_400_reports_invalid_request_without_retry_backoff() -> TestResult {
    fixture()
        .run(|case| async move {
            let rejected = case
                .model()
                .expect(RequestMatch::user_text("missing-model-marker").streaming(true))
                .named("upstream model_not_found 400")
                .reply(Reply::raw_json(
                    400,
                    json!({
                        "error": {
                            "code": "model_not_found",
                            "message": "unknown provider for model fake-model",
                            "param": "model",
                            "type": "invalid_request_error"
                        }
                    }),
                ));

            let user = case.user().new_session().await?;
            let result = user
                .send("missing-model-marker")
                .await?
                .wait_settled()
                .await?;
            result.assert_failed()?;
            rejected.finished().await?;
            ensure!(
                case.model().requests().len() == 1,
                "non-retryable model_not_found must not be retried"
            );
            let parts = user.parts().await?;
            ensure!(
                parts.iter().any(|part| {
                    let problem = &part.content["problem"];
                    part.kind == "error"
                        && part.message_id == Some(result.status.message_id)
                        && problem["code"] == "provider.invalid_request"
                        && problem["category"] == "invalid_input"
                        && problem["responsibility"] == "caller"
                        && problem["retry"] == "after_user_action"
                        && problem["recovery"] == "choose_alternative"
                        && problem["user"]["fallback"].as_str().is_some_and(|text| {
                            text.contains("selected model is not available on this provider")
                        })
                }),
                "expected actionable provider.invalid_request problem, got: {parts:?}"
            );
            Ok(())
        })
        .await
}
