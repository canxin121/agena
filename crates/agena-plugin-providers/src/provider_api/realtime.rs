//! Bounded voice turns over the vendor WebSocket APIs. Inputs are explicit
//! files/text; this does not open microphones or execute returned tool calls.
use super::*;
use agena_domain::text::{MarkerPlacement, truncate_utf8_with_marker};
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub struct RealtimeInput {
    /// Defaults to current session model; explicitly pass a compatible OpenAI
    /// Realtime or Google Gemini Live model when the current model is unsuitable.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// Explicit raw signed 16-bit little-endian mono PCM file, not WAV/MP3.
    #[serde(default)]
    pub audio_path: Option<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// Input sample rate. OpenAI requires 24000; Gemini permits 16000 or 24000.
    #[serde(default = "sample_rate")]
    pub input_sample_rate: u32,
    /// Official session/setup fields. model and output audio format are managed.
    #[serde(default)]
    pub session: BTreeMap<String, Value>,
    #[serde(default)]
    pub output_path: Option<String>,
    /// Complete turn deadline, 1..50 seconds. Partial audio is retained on timeout.
    #[serde(default = "default_wait")]
    pub duration_seconds: u32,
}
fn sample_rate() -> u32 {
    24000
}

fn websocket_url(service: &Service<'_>, model: &str) -> Result<url::Url> {
    if let Some(override_url) = &service.connection.realtime_ws_url {
        let mut url = url::Url::parse(override_url)
            .map_err(|_| invalid("invalid configured realtime URL"))?;
        if !matches!(url.scheme(), "ws" | "wss")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid(
                "configured realtime URL must use WS/WSS and contain no userinfo, query or fragment",
            ));
        }
        if service.provider == "chatgpt" {
            url.query_pairs_mut().append_pair("model", model);
        }
        return Ok(url);
    }

    let mut url = url::Url::parse(&service.connection.base_url)
        .map_err(|_| invalid("invalid provider URL"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "provider URL must not contain credentials, a query or a fragment",
        ));
    }
    if service.provider == "gemini" {
        let path = url.path().trim_end_matches('/');
        let prefix = path
            .strip_suffix("/v1beta")
            .ok_or_else(|| invalid("Gemini Live requires a v1beta provider connection"))?;
        url.set_path(&format!(
            "{prefix}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
        ));
    } else {
        url = url::Url::parse(&official_service::endpoint(
            &service.connection.base_url,
            "realtime",
        )?)
        .map_err(|_| invalid("invalid provider URL"))?;
        url.query_pairs_mut().append_pair("model", model);
    }
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return Err(invalid("provider must use HTTP or HTTPS")),
    };
    url.set_scheme(scheme)
        .map_err(|_| invalid("invalid WebSocket scheme"))?;
    Ok(url)
}

pub async fn invoke(service: Service<'_>, input: RealtimeInput) -> Result<ToolInvokeOutput> {
    if !(1..=50).contains(&input.duration_seconds) {
        return Err(invalid("duration_seconds must be 1..50"));
    }
    if input.text.as_deref().is_none_or(|s| s.trim().is_empty()) && input.audio_path.is_none() {
        return Err(invalid("provide text or an explicit raw PCM audio_path"));
    }
    if input.session.contains_key("model") {
        return Err(invalid("use the top-level model override"));
    }
    if input.text.as_ref().is_some_and(|t| t.len() > 64000) {
        return Err(invalid("text exceeds 64000 bytes"));
    }
    if input.input_sample_rate != 24000
        && !(service.provider == "gemini" && input.input_sample_rate == 16000)
    {
        return Err(invalid("unsupported PCM input sample rate"));
    }
    let duration = Duration::from_secs(
        u64::from(input.duration_seconds).min(service.connection.timeout_secs.max(1)),
    );
    let deadline = Instant::now() + duration;
    // Leave time within the turn for the worker to return partial audio and
    // for the caller to publish it. The worker also receives the absolute
    // cutoff so launcher and IPC time are charged against the same turn.
    let worker_duration = duration - Duration::from_millis(250);
    let worker_deadline = deadline - Duration::from_millis(250);
    let deadline_unix_ms = (SystemTime::now() + worker_duration)
        .duration_since(UNIX_EPOCH)
        .map_err(|error| PluginError::internal_error(&error))?
        .as_millis() as u64;
    let (target, worker, worker_input) = timeout_at(worker_deadline, async {
        let target = OutputTarget::authorize(&service, input.output_path.as_deref()).await?;
        let model = official_service::configured_model(
            input.model,
            service.connection.model.as_deref(),
            "realtime",
        )?;
        let audio = if let Some(path) = &input.audio_path {
            let bytes = authorized_input(
                &service,
                path,
                input.expected_sha256.as_deref(),
                MAX_VOICE_INPUT as u64,
            )
            .await?;
            validate_raw_pcm(&bytes)?;
            Some(STANDARD.encode(bytes))
        } else {
            None
        };
        let url = websocket_url(&service, &model)?;
        let mut permission_url = url.clone();
        permission_url
            .set_scheme(if url.scheme() == "wss" {
                "https"
            } else {
                "http"
            })
            .map_err(|_| invalid("invalid permission URL"))?;
        let addresses = official_service::authorized_provider_addresses(
            service.host,
            permission_url.as_str(),
            Duration::from_secs(service.connection.connect_timeout_secs.clamp(1, 30)),
        )
        .await?;
        let headers = official_service::provider_headers(&service.connection)?;
        let worker = agena_plugin_support::worker::prepare_bundled_worker(
            service.host.as_ref(),
            agena_plugin_sdk::host_api::HostProcessResources {
                network: vec![permission_url.origin().ascii_serialization()],
                ..Default::default()
            },
        )
        .await?;
        Ok::<_, PluginError>((
            target,
            worker,
            RealtimeWorkerInput {
                provider: service.provider.to_owned(),
                url: url.to_string(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec()))
                    .collect(),
                addresses,
                model,
                text: input.text,
                audio_base64: audio,
                input_sample_rate: input.input_sample_rate,
                session: input.session,
                duration_seconds: duration.as_secs(),
                deadline_unix_ms: Some(deadline_unix_ms),
                connect_timeout_seconds: service.connection.connect_timeout_secs.clamp(1, 30),
            },
        ))
    })
    .await
    .map_err(|_| voice_timeout("Voice preparation exceeded the turn deadline."))??;
    let model = worker_input.model.clone();
    let value = timeout_at(deadline, agena_plugin_support::worker::execute_prepared_bundled_worker(
        worker, "provider.realtime",
        serde_json::to_value(worker_input).map_err(|error| PluginError::internal_error(&error))?,
    )).await.map_err(|_| ambiguous("Voice turn deadline exceeded. Retain any provider response ID before checking the turn."))??;
    let result: RealtimeWorkerOutput = serde_json::from_value(value)
        .map_err(|_| PluginError::internal("invalid voice worker response"))?;
    let pcm = result.validated_pcm()?;
    let RealtimeWorkerOutput {
        complete,
        submitted,
        transcripts,
        events,
        usage_response,
        mut warnings,
        request_id,
        response_id,
        ..
    } = result;
    let mut attachments = Vec::new();
    let mut persistence_warning = None;
    if !pcm.is_empty() {
        let stored = timeout_at(
            deadline,
            downloads::save_binary(&target, "audio/pcm;rate=24000", &pcm),
        )
        .await;
        match stored {
            Ok(Ok(attachment)) => attachments.push(attachment),
            Ok(Err(error)) => persistence_warning = Some(error.failure.user.fallback),
            Err(_) => {
                persistence_warning = Some("The voice deadline elapsed while saving audio.".into())
            }
        }
    }
    if let Some(warning) = &persistence_warning {
        warnings.push(format!("Provider audio was returned but could not be saved. {warning} Retain the request or response ID before checking the turn."));
    }
    let outcome = if persistence_warning.is_some() {
        "partial_success"
    } else if complete {
        "completed"
    } else {
        "incomplete"
    };
    let mut payload = json!({
        "provider": service.provider, "provider_id": service.connection.provider_id,
        "model": model, "completed": complete, "outcome": outcome, "execution_location": "vendor_cloud",
        "local_workspace_automatically_available": false, "input_submitted": submitted,
        "request_id": request_id, "response_id": response_id,
        "warnings": warnings, "persistence_warning": persistence_warning,
        "events": events, "local_actions_executed": false,
        "safe_to_reexecute_automatically": false
    });
    if !transcripts.is_empty() {
        payload["transcript"] = json!(&transcripts);
    }
    let mut usage = official_service::resource_usage(
        &service.connection,
        service.provider,
        "realtime",
        &model,
        &usage_response,
        true,
    );
    usage.request_id = response_id.or(request_id);
    let summary = match outcome {
        "partial_success" => "Voice turn returned audio with a local persistence warning",
        "completed" => "Voice turn completed",
        _ => "Voice turn incomplete",
    };
    Ok(ToolInvokeOutput::from_parts(
        "Realtime voice",
        summary,
        official_service::preview_with_header(&warnings.join("\n"), &transcripts, 32 * 1024),
        Some(payload),
        accounting::metadata(accounting::encode(&usage)?),
        attachments,
    ))
}

fn voice_timeout(message: &str) -> PluginError {
    PluginError::timeout_with_public_detail(message, message)
}

/// Only explicit target addresses, protocol fields and target request headers
/// cross this boundary. Host services and provider configuration stay outside.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RealtimeWorkerInput {
    provider: String,
    url: String,
    headers: Vec<(String, Vec<u8>)>,
    addresses: Vec<std::net::SocketAddr>,
    model: String,
    text: Option<String>,
    audio_base64: Option<String>,
    input_sample_rate: u32,
    session: BTreeMap<String, Value>,
    duration_seconds: u64,
    #[serde(default)]
    deadline_unix_ms: Option<u64>,
    connect_timeout_seconds: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RealtimeWorkerOutput {
    complete: bool,
    submitted: bool,
    request_id: Option<String>,
    response_id: Option<String>,
    pcm_base64: String,
    transcripts: String,
    events: Vec<Value>,
    usage_response: Value,
    warnings: Vec<String>,
}

impl RealtimeWorkerOutput {
    fn validated_pcm(&self) -> Result<Vec<u8>> {
        if self.pcm_base64.len() > MAX_INLINE_BINARY.div_ceil(3) * 4
            || self.transcripts.len() > 128 * 1024
            || self.events.len() > 256
            || self
                .events
                .iter()
                .map(|event| event.to_string().len())
                .sum::<usize>()
                > 128 * 1024
            || self.usage_response.to_string().len() > 8 * 1024 * 1024
            || self.warnings.len() > 16
            || self.warnings.iter().any(|warning| warning.len() > 4096)
        {
            return Err(PluginError::internal(
                "voice worker response exceeds limits",
            ));
        }
        let pcm = STANDARD
            .decode(&self.pcm_base64)
            .map_err(|_| PluginError::internal("invalid voice worker audio"))?;
        if pcm.len() > MAX_INLINE_BINARY || pcm.len() % 2 != 0 {
            return Err(PluginError::internal("invalid voice worker PCM length"));
        }
        Ok(pcm)
    }
}

pub async fn execute_worker(mut value: Value) -> Result<Value> {
    if let Some(object) = value.as_object_mut() {
        object.remove("_agena_permission_snapshot");
    }
    let started = Instant::now();
    let input: RealtimeWorkerInput =
        serde_json::from_value(value).map_err(|_| invalid("invalid voice worker request"))?;
    if !matches!(input.provider.as_str(), "chatgpt" | "gemini")
        || !(1..=50).contains(&input.duration_seconds)
        || !(1..=30).contains(&input.connect_timeout_seconds)
        || input.text.as_ref().is_some_and(|text| text.len() > 64000)
        || input.session.contains_key("model")
        || (input.input_sample_rate != 24000
            && !(input.provider == "gemini" && input.input_sample_rate == 16000))
        || input.headers.len() > 128
        || input
            .headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum::<usize>()
            > 64 * 1024
    {
        return Err(invalid("invalid voice worker protocol limits"));
    }
    let url = url::Url::parse(&input.url).map_err(|_| invalid("invalid voice worker URL"))?;
    let port = url.port_or_known_default();
    if !matches!(url.scheme(), "ws" | "wss")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || input.addresses.is_empty()
        || input
            .addresses
            .iter()
            .any(|address| Some(address.port()) != port)
    {
        return Err(invalid(
            "voice worker requires approved addresses for its WS/WSS target",
        ));
    }
    let audio = input.audio_base64.as_deref();
    if let Some(encoded) = audio {
        validate_audio_base64(encoded)?;
    }
    if input
        .text
        .as_deref()
        .is_none_or(|text| text.trim().is_empty())
        && audio.is_none()
    {
        return Err(invalid("voice worker requires text or PCM input"));
    }
    let model = input.model.clone();
    let gemini = input.provider == "gemini";
    let mut session = Value::Object(input.session.clone().into_iter().collect());
    for path in [
        "/generationConfig",
        "/audio",
        "/audio/input",
        "/audio/output",
    ] {
        if session
            .pointer(path)
            .is_some_and(|v| !v.is_object() && !v.is_null())
        {
            return Err(invalid(
                "session audio/generationConfig fields must be objects",
            ));
        }
    }
    if gemini {
        session["model"] = json!(format!(
            "models/{}",
            model.strip_prefix("models/").unwrap_or(&model)
        ));
        session["generationConfig"]["responseModalities"] = json!(["AUDIO"]);
        session["outputAudioTranscription"] = json!({});
    } else {
        session["type"] = json!("realtime");
        session["model"] = json!(model);
        session["output_modalities"] = json!(["audio"]);
        session["audio"]["input"]["format"] = json!({"type":"audio/pcm","rate":24000});
        session["audio"]["input"]["turn_detection"] = Value::Null;
        session["audio"]["output"]["format"] = json!({"type":"audio/pcm","rate":24000});
    }
    let setup = if gemini {
        json!({"setup":session})
    } else {
        json!({"type":"session.update","session":session})
    };
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| invalid("invalid voice worker request"))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in &input.headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid("invalid voice worker header"))?;
        let value = reqwest::header::HeaderValue::from_bytes(value)
            .map_err(|_| invalid("invalid voice worker header"))?;
        headers.append(name, value);
    }
    request.headers_mut().extend(headers);
    request.headers_mut().insert(
        "x-agena-provider-api",
        input
            .provider
            .parse()
            .map_err(|_| invalid("invalid provider protocol"))?,
    );
    let mut deadline = started + Duration::from_secs(input.duration_seconds);
    if let Some(cutoff) = input.deadline_unix_ms {
        let remaining = (UNIX_EPOCH + Duration::from_millis(cutoff))
            .duration_since(SystemTime::now())
            .map_err(|_| voice_timeout("Voice worker started after the turn deadline."))?;
        deadline = deadline.min(Instant::now() + remaining.min(Duration::from_secs(50)));
    }
    if deadline <= Instant::now() {
        return Err(voice_timeout(
            "Voice worker started after the turn deadline.",
        ));
    }
    let connect_deadline =
        deadline.min(Instant::now() + Duration::from_secs(input.connect_timeout_seconds));
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(8 * 1024 * 1024))
        .max_frame_size(Some(8 * 1024 * 1024));
    let (mut socket, handshake) = timeout_at(connect_deadline, async {
        let stream = tokio::net::TcpStream::connect(input.addresses.as_slice())
            .await
            .map_err(tokio_tungstenite::tungstenite::Error::Io)?;
        // The URL supplies Host and TLS SNI; all TCP destinations were approved
        // before this worker was started. No worker DNS lookup is performed.
        tokio_tungstenite::client_async_tls_with_config(request, stream, Some(config), None).await
    })
    .await
    .map_err(|_| voice_timeout("Voice connection deadline exceeded."))?
    .map_err(|_| PluginError::internal("voice WebSocket connection failed"))?;
    let identity_headers = input
        .headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.clone(), std::str::from_utf8(value).ok()?.to_owned()))
        })
        .collect();
    let request_id = official_service::response_request_id(handshake.headers(), &identity_headers);
    let mut response_id = None;
    send(&mut socket, setup.to_string().into(), deadline).await?;
    let mut submitted = false;
    let mut complete = false;
    let mut pcm = Vec::new();
    let mut transcripts = String::new();
    let mut events = Vec::new();
    let mut event_bytes = 0usize;
    let mut usage_response = Value::Null;
    let mut warnings = Vec::new();
    loop {
        let frame = match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(None) => break,
            Ok(Some(Err(_))) => {
                warnings.push("Voice connection closed before confirmed completion.");
                break;
            }
            Err(_) => {
                warnings.push("Turn deadline reached; returned audio/transcript may be partial. Do not automatically repeat the paid request.");
                break;
            }
        };
        let bytes = match &frame {
            Message::Text(text) => text.as_bytes(),
            Message::Binary(bytes) => bytes.as_ref(),
            Message::Close(_) => break,
            _ => continue,
        };
        let mut event: Value = serde_json::from_slice(bytes)
            .map_err(|_| PluginError::internal("invalid voice event JSON"))?;
        if let Some(id) = event
            .pointer("/response/id")
            .or_else(|| event.get("response_id"))
            .or_else(|| event.pointer("/setupComplete/sessionId"))
            .and_then(Value::as_str)
            .and_then(|id| official_service::public_provider_request_id(id, &identity_headers))
        {
            response_id = Some(id);
        }
        if let Some(error) = event.get("error") {
            return Err(PluginError::internal(format!(
                "provider voice error: {}",
                realtime_error_detail(error, &input.headers)
            )));
        }
        let kind = event["type"].as_str().unwrap_or("").to_owned();
        let ready = if gemini {
            event.get("setupComplete").is_some() || event.get("setup_complete").is_some()
        } else {
            kind == "session.updated"
        };
        if ready && !submitted {
            if let Some(audio) = &audio {
                for chunk in audio.as_bytes().chunks(VOICE_ENCODED_CHUNK) {
                    let data = std::str::from_utf8(chunk).expect("validated base64 ASCII");

                    let message = if gemini {
                        json!({"realtimeInput":{"audio":{"data":data,"mimeType":format!("audio/pcm;rate={}",input.input_sample_rate)}}})
                    } else {
                        json!({"type":"input_audio_buffer.append","audio":data})
                    };
                    send(&mut socket, message.to_string().into(), deadline).await?;
                }
                let message = if gemini {
                    json!({"realtimeInput":{"audioStreamEnd":true}})
                } else {
                    json!({"type":"input_audio_buffer.commit"})
                };
                send(&mut socket, message.to_string().into(), deadline).await?;
            }
            if let Some(text) = &input.text {
                let message = if gemini {
                    json!({"clientContent":{"turns":[{"role":"user","parts":[{"text":text}]}],"turnComplete":true}})
                } else {
                    json!({"type":"conversation.item.create","item":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
                };
                send(&mut socket, message.to_string().into(), deadline).await?;
            }
            if !gemini {
                send(
                    &mut socket,
                    json!({"type":"response.create"}).to_string().into(),
                    deadline,
                )
                .await?;
            }
            submitted = true;
        }
        if gemini {
            if let Some(parts) = event
                .pointer("/serverContent/modelTurn/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    if part
                        .pointer("/inlineData/mimeType")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m.starts_with("audio/pcm"))
                        && let Some(data) = part.pointer("/inlineData/data").and_then(Value::as_str)
                    {
                        append_pcm(&mut pcm, data)?;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        transcripts.push_str(text);
                    }
                }
            }
            if let Some(text) = event
                .pointer("/serverContent/outputTranscription/text")
                .and_then(Value::as_str)
            {
                transcripts.push_str(text);
            }
            complete = event
                .pointer("/serverContent/turnComplete")
                .and_then(Value::as_bool)
                == Some(true);
        } else {
            if matches!(
                kind.as_str(),
                "response.audio.delta" | "response.output_audio.delta"
            ) && let Some(delta) = event.get("delta").and_then(Value::as_str)
            {
                append_pcm(&mut pcm, delta)?;
                event["delta"] = json!("[binary payload omitted]");
            }
            if matches!(
                kind.as_str(),
                "response.audio_transcript.delta"
                    | "response.output_audio_transcript.delta"
                    | "response.text.delta"
                    | "response.output_text.delta"
            ) && let Some(delta) = event.get("delta").and_then(Value::as_str)
            {
                transcripts.push_str(delta);
            }
            if matches!(kind.as_str(), "response.done" | "response.completed") {
                let status = event
                    .pointer("/response/status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                complete = status == "completed";
                if !complete {
                    warnings
                        .push("Provider ended the voice response without successful completion.");
                }
                usage_response = event
                    .get("response")
                    .cloned()
                    .unwrap_or_else(|| event.clone());
            }
        }
        if gemini && let Some(usage) = event.get("usageMetadata") {
            usage_response = json!({"usageMetadata":usage});
        }
        let ended = matches!(kind.as_str(), "response.done" | "response.completed");
        let mut binary_fields = Vec::new();
        collect_binary(&mut event, &mut binary_fields);
        for (_, field) in binary_fields {
            *field = "[binary payload omitted]".into();
        }
        event_bytes = event_bytes.saturating_add(event.to_string().len());
        if events.len() < 256 && event_bytes <= 128 * 1024 {
            events.push(event);
        }
        if transcripts.len() > 128 * 1024 {
            return Err(invalid("voice transcript exceeds limit"));
        }
        if complete || ended {
            break;
        }
    }
    let _ = timeout_at(
        deadline.min(Instant::now() + Duration::from_millis(50)),
        socket.close(None),
    )
    .await;
    serde_json::to_value(RealtimeWorkerOutput {
        complete,
        submitted,
        request_id,
        response_id,
        pcm_base64: STANDARD.encode(pcm),
        transcripts,
        events,
        usage_response,
        warnings: warnings.into_iter().map(str::to_owned).collect(),
    })
    .map_err(|error| PluginError::internal_error(&error))
}

fn realtime_error_detail(error: &Value, headers: &[(String, Vec<u8>)]) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str());
    let headers: Option<Vec<_>> = headers
        .iter()
        .map(|(key, value)| Some((key.as_str(), std::str::from_utf8(value).ok()?)))
        .collect();
    let detail = message
        .zip(headers)
        .map(|(message, headers)| official_service::provider_error_text(message, headers))
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| "The provider did not return a safe error message.".into());
    truncate_utf8_with_marker(
        &detail,
        2048,
        "\n…[truncated]",
        MarkerPlacement::InsideBudget,
    )
    .text
}

fn append_pcm(output: &mut Vec<u8>, data: &str) -> Result<()> {
    if data.len() > 12 * 1024 * 1024 {
        return Err(invalid("voice audio frame exceeds limit"));
    }
    let length = output.len();
    let decoded = base64::decoded_len_estimate(data.len());
    if length.saturating_add(decoded) > MAX_INLINE_BINARY + 2 {
        return Err(invalid("voice audio output exceeds limit"));
    }
    STANDARD
        .decode_vec(data, output)
        .map_err(|_| invalid("invalid voice audio base64"))?;
    if output.len() > MAX_INLINE_BINARY {
        output.truncate(length);
        return Err(invalid("voice audio output exceeds limit"));
    }
    Ok(())
}
const MAX_VOICE_INPUT: usize = 10 * 1024 * 1024;
// A multiple of six bytes preserves both PCM samples and base64 quartets.
const VOICE_PCM_CHUNK: usize = 32_766;
const VOICE_ENCODED_CHUNK: usize = VOICE_PCM_CHUNK / 3 * 4;

fn validate_raw_pcm(bytes: &[u8]) -> Result<()> {
    if !bytes.len().is_multiple_of(2)
        || [b"RIFF".as_slice(), b"ID3", b"OggS"]
            .iter()
            .any(|magic| bytes.starts_with(magic))
    {
        return Err(invalid(
            "audio_path must contain raw 16-bit mono PCM; convert containers explicitly",
        ));
    }
    Ok(())
}

fn validate_audio_base64(encoded: &str) -> Result<()> {
    if encoded.len() > MAX_VOICE_INPUT.div_ceil(3) * 4 {
        return Err(invalid("voice worker audio exceeds limit"));
    }
    let mut buffer = vec![0; VOICE_PCM_CHUNK];
    let mut total = 0;
    let mut chunks = encoded.as_bytes().chunks(VOICE_ENCODED_CHUNK).peekable();
    while let Some(chunk) = chunks.next() {
        let count = STANDARD
            .decode_slice(chunk, &mut buffer)
            .map_err(|_| invalid("invalid voice worker audio"))?;
        if chunks.peek().is_some() && count != VOICE_PCM_CHUNK {
            return Err(invalid("invalid voice worker audio chunk length"));
        }
        if total == 0 {
            validate_raw_pcm(&buffer[..count])?;
        }
        total += count;
    }
    if total > MAX_VOICE_INPUT || !total.is_multiple_of(2) {
        return Err(invalid(
            "voice worker audio exceeded limits or was not raw PCM",
        ));
    }
    Ok(())
}

async fn send<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    text: tokio_tungstenite::tungstenite::Utf8Bytes,
    deadline: Instant,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    timeout_at(deadline,socket.send(Message::Text(text))).await
        .map_err(|_|ambiguous("Voice send deadline exceeded; acceptance may be unknown. Do not automatically repeat."))?
        .map_err(|_|ambiguous("Voice send failed; acceptance may be unknown. Do not automatically repeat."))
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[test]
    fn realtime_error_uses_only_sanitized_message_before_byte_clipping() {
        let secret = "opaque-private-voice-token";
        let error = json!({
            "message": format!("{} {secret} {}", "x".repeat(2022), "界".repeat(100)),
            "details": {"authorization": "nested-credential-canary"},
        });
        let headers = [(
            "Authorization".into(),
            format!("Bearer {secret}").into_bytes(),
        )];
        let detail = realtime_error_detail(&error, &headers);
        assert!(detail.len() <= 2048);
        assert!(detail.ends_with("…[truncated]"));
        assert!(detail.contains("[redacted]"));
        assert!(!detail.contains("opaque-private"));
        assert!(!detail.contains("nested-credential-canary"));
        assert_eq!(
            realtime_error_detail(&json!({"details":error}), &headers),
            "The provider did not return a safe error message."
        );
    }

    #[tokio::test]
    async fn realtime_worker_rejects_unpinned_target_before_connecting() {
        let input = json!({
            "provider":"chatgpt", "url":"wss://example.invalid/realtime?model=fixture",
            "headers":[["authorization", b"Bearer private-fixture".to_vec()]],
            "addresses":[], "model":"fixture", "text":"hello", "audio_base64":null,
            "input_sample_rate":24000, "session":{}, "duration_seconds":1,
            "connect_timeout_seconds":1,
            "_agena_permission_snapshot":null
        });
        let error = execute_worker(input).await.unwrap_err();
        assert!(error.to_string().contains("approved addresses"));
        assert!(!error.to_string().contains("private-fixture"));
    }

    #[test]
    fn realtime_worker_audio_is_validated_before_host_publication() {
        let mut output = RealtimeWorkerOutput {
            complete: true,
            submitted: true,
            request_id: None,
            response_id: None,
            pcm_base64: STANDARD.encode([0, 0]),
            transcripts: String::new(),
            events: Vec::new(),
            usage_response: Value::Null,
            warnings: Vec::new(),
        };
        assert_eq!(output.validated_pcm().unwrap(), [0, 0]);
        output.pcm_base64 = STANDARD.encode([0]);
        assert!(output.validated_pcm().is_err());
        output.pcm_base64 = "invalid base64".into();
        assert!(output.validated_pcm().is_err());
    }
}
