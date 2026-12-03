# Provider configuration, authentication, and API tools

The bundled `chatgpt`, `claude`, and `gemini` plugins use the **active session provider** for their connection, credentials, and network settings. They use the session's selected model by default. A native host callback reserved for these bundled tools resolves credentials for each invocation.

These plugins currently expose 71 tools: 27 OpenAI, 15 Claude, and 29 Gemini. The separate `provider` plugin exposes one unified `provider.models` discovery tool. The generated [tools reference](../crates/agena-bundled-plugins/generated/tools-reference.md) contains every action and input schema.

## Provider configuration

A Provider is a named connection under `providers.<provider_id>`. Use `endpoint` for the base URL and protocol paths, `network` for timeouts, and `adapters` for protocol-specific settings and model routes. Adapter keys are protocol IDs such as `openai_responses`, `anthropic`, or `gemini`.

`auth.method` selects a registered authentication method for the Provider. Use `auth.config` for non-secret settings from the method's schema, such as an environment variable name. `auth.credential_id` references a saved credential for that method. When `auth.method` is omitted, Agena uses `core.none` for Ollama-only providers and `core.api_key` elsewhere.

The effective AdapterDialect combines defaults supplied by the auth method with the optional `providers.<provider_id>.dialect` override (`AdapterDialectPatch`). It controls endpoint defaults, protocol and backend behavior, request rules, and model-list formatting. For example, `builtin.openai_chatgpt` supplies the `chatgpt_codex` backend, a locked base URL, and streaming rules for `openai_responses`.

This configuration uses the `OPENAI_API_KEY` environment variable from the Agena server process. See also [config.example.json](../config.example.json) and [config.full.json](../config.full.json).

```json
{
  "providers": {
    "openai": {
      "endpoint": { "base_url": "https://api.openai.com" },
      "auth": { "method": "core.api_key", "config": { "env_var": "OPENAI_API_KEY" } },
      "adapters": { "openai_responses": { "enabled": true } }
    }
  }
}
```

## Credential Vault and CLI

The Agena server stores login credentials in its Credential Vault, backed by the encrypted secret store in the instance's data directory. The public API exposes credential IDs and metadata, including the auth method, account summary, lifecycle state, and bound providers. Provider Studio can use an expiring staged credential for draft model discovery and promote it when saving the Provider.

- `agena auth methods` lists registered methods, compatible protocols, and advertised login flows. `agena auth list` (or `agena auth`) lists saved credentials and their provider bindings.
- `agena login <provider-or-method>` runs the chosen method's first advertised flow by default. Use `--method` to override method selection and `--flow` to choose a flow ID. The `--browser` and `--device` shortcuts select the corresponding OAuth flow when available.
- `agena auth refresh <credential-id-or-provider>` refreshes one saved credential when its method supports refresh. If the Provider matches multiple credentials, use the exact credential ID.
- `agena logout <provider-or-credential-id>` deletes the selected Vault credential or all credentials bound to the named Provider. Deleting a shared credential also affects the other Providers that reference it.

Run `agena login openai` with the saved `openai` Provider above to enter an API key and bind the resulting Vault credential. For a standalone ChatGPT login, run `agena login builtin.openai_chatgpt --browser` and select the resulting credential in Provider Studio for a compatible `openai_responses` Provider.

The CLI uses the server's `/api/v1/provider-auth/*` routes. See [REST routes](design/api-v1-routes.md#提供方认证) and [Operation API requests](api-operations.md#提供方认证).

## Connection and model selection

1. Use `provider.models` to discover models across every enabled adapter of the current provider. The selected session model does not restrict the list. Discovery checks network permission first, retains configured routes and reports per-adapter failures. Catalog metadata is not a guarantee that a gateway implements an API.
2. A model-based request defaults to the **actual current session model**. Pass `model` to select a model from the invoked vendor that supports the operation. Selecting `gemini.speech`, for example, does not implicitly switch a Claude session to a Google model.
3. The vendor tool chooses a protocol and uses the current Provider's connection and authentication method. A compatible configured adapter supplies protocol-specific path and header options. Claude honors a configured `messages_url`. Gemini Live honors a configured `realtime_ws_url`.
4. Model discovery and resource management operations such as list/get/delete/download do not need an inference model. Claude batch entries inherit the top-level/current model when their `params.model` is absent. OpenAI batch JSONL files retain their explicit per-request models. Existing managed agents retain their configuration; inline agent creation uses the current/explicit model if no nested model was provided.

No request silently falls back to an official endpoint or to local execution. The selected gateway and account must implement and authorize the actual vendor API.

## HTTP User-Agent

Agena uses its own release version, `agena/<version>`, as the default User-Agent on provider HTTP requests. The ChatGPT Codex Responses route also defaults to `originator: agena`. These defaults are independent of third-party CLI identities and npm versions.

Set `providers.<provider_id>.adapters.<adapter_id>.user_agent` to send a custom value such as `example-app/1.0` on an OpenAI Responses, OpenAI Chat Completions, Anthropic, Gemini, or Gemini Interactions adapter. Agena trims the value. A custom value must contain only printable ASCII characters, spaces, or tabs. The HTTP header uses `user_agent` first, then a case-insensitive `User-Agent` entry in `extra_headers`, then `agena/<version>`.

In TUI Provider Studio, press `Enter` on an HTTP adapter row to edit its custom User-Agent. The editor displays literal tabs as `␉`. Submit an empty field, then save the adapter or provider to clear the saved `user_agent`. To clear an override in `extra_headers`, remove that header from the configuration layer where it is defined.

## Capability coverage

| Capability | OpenAI (`chatgpt`) | Anthropic (`claude`) | Google (`gemini`) |
| --- | --- | --- | --- |
| Provider models | Unified `provider.models` | Unified `provider.models` | Unified `provider.models` |
| Image/document understanding | `image_understanding`, `document_understanding` | Same | Same |
| Audio/video understanding | `audio_understanding` (local WAV/MP3) | No separate native audio/video endpoint | `audio_understanding`, `video_understanding` |
| Remote files and outputs | Signed `file_upload/status/delete`; `files` list/upload/get/wait/delete/download | Same; downloads require vendor-generated files | Signed uploads; `files` list/get/wait/delete/download |
| Knowledge stores | `knowledge`: vector-store CRUD, file indexing, file batches, direct search | No separate native vector-store API | `knowledge`: File Search Store CRUD, import, direct resumable upload, document management; `operations` |
| Hosted code and search | Existing web/file search, code interpreter, shell | Existing web search/fetch, code execution, advisor | Existing code execution, URL context, Google Search/Maps, file search |
| Native tool combinations and callbacks | `inference`: Responses, bounded SSE | `inference`: Messages, Skills/programmatic calling, bounded SSE | `inference`: Interactions, agents/Deep Research, bounded SSE |
| Async lifecycle | `responses` create/get/wait/cancel/delete/input items/compact | `batches` lifecycle/results | `interactions`, `operations`, `batches` |
| Batch inference | `batches`; result file through `files.download` | `batches`, including JSONL results | `batches`, generation/embedding create and update; result file through `files.download` |
| Images | Images API `image_generate`, `image_edit`; Responses-hosted `responses_image_generation` | No standalone image generation API | Existing `image_generation`, `image_edit` |
| Audio | `transcription` (also translations), `speech`, `realtime` | No standalone audio generation API | `speech`, `realtime`, `music_generation` |
| Video | No retired Sora API added | No standalone video generation API | `video_generation`, `video_edit` through current Interactions models |
| Embeddings/moderation | `embeddings`, `moderation` | No corresponding standalone endpoints | `embeddings` single/synchronous batch; asynchronous batches through `batches` |
| Token counting | `count_tokens` | `count_tokens` | `count_tokens` |
| Skills/context cache | Native tool combinations and provider caching options | `skills` CRUD/version uploads; execute via `inference` | `caches` CRUD for models supporting explicit caching |
| Managed agents | `agents`: reusable agents, sessions/events/items, artifacts/downloads, turns, subagents, traces, environments/files | `agents`: agents/versions, sessions/events/resources/threads, environments, deployments/runs | `agents`: create/list/get/delete; run through `inference` |
| Other platform workflows | `platform`: conversations/items, fine-tuning jobs/checkpoints/permissions/graders, evals/runs/outputs, multipart uploads, voice consents and voice creation/deletion | Official Messages fields through `inference` | Official Interactions fields through `inference` |

“Native tool combinations” means the vendor request accepts its documented tool definitions and request fields. Provider-returned local computer/browser/shell/editor/function calls are returned as **data**. They do not execute automatically on the host. The calling AI can explicitly use Agena tools under normal permissions, then submit the vendor-formatted result in another inference request. Cloud MCP and hosted execution run under the vendor's own configuration.

## Unified model discovery

`agena.provider.models` replaces `agena.session.models`, `agena.chatgpt.models`, `agena.claude.models`, and `agena.gemini.models`. Update saved tool references and allowlists to the new name. Querying models requires no inference model, API key, or endpoint input; the current session identifies the provider and its existing adapter connections supply authentication and custom model-list endpoints.

- `action=list` returns compact model routes, with optional case-insensitive `query`, `adapter_id`, `limit` (1–200, default 100), and `cursor`. Continue using `next_cursor` with the same filters. A changed model list invalidates the cursor and requires restarting.
- `action=get` requires an exact `id` and returns the full metadata available from discovery and catalog enrichment. Specify `adapter_id` when the same ID has multiple routes. It does not make a separate vendor-specific model-detail request.
- Discovery queries all enabled adapters, honors configured-only policies, follows supported vendor pagination (at most 100 pages per adapter), and retains configured models absent from remote results. Same-ID routes on different adapters remain distinct. No chat/image/audio type classifier is applied.
- Each route has `source=provider_discovery` or `configured`. Catalog descriptions and capabilities enrich existing routes; catalog-only entries are not presented as discovered provider models.
- `adapters` reports `discovered`, `configured_only`, or `failed`, with safe warnings. `complete=false` signals a failed remote discovery, including pagination errors; successful adapters and configured routes remain available. `has_more` and `next_cursor` refer to the tool's own output pages. A successful empty remote list is distinct from a failed discovery.

AI tools and application provider-model queries share the runtime discovery report. Configured-only model selectors remain local and do not initiate network discovery.

## OpenAI image tool selection

Prefer `chatgpt.image_generate` for ordinary text-to-image requests and `chatgpt.image_edit` for local-image edits or reference-image composition. These call `POST images/generations` and `POST images/edits` directly. Their top-level `model` selects the GPT Image drawing model, for example `gpt-image-2` or `gpt-image-2.5-sunburst` when supported by the current provider. Set it explicitly when the session uses a chat model. To edit again, pass the previous output's local image path back to `image_edit`.

`chatgpt.responses_image_generation` (previously `chatgpt.image_generation`) instead submits an additional `POST responses` request. The current Agena AI supplies a request to a Responses chat model, which may rewrite the drawing prompt and calls the hosted GPT Image tool to produce the image. Top-level `model` selects this additional **chat model**; `tool_options.model` selects the **drawing model**. The OpenAI protocol tool type remains `image_generation`.

Use the Responses tool when you need provider-retained response context. `previous_response_id` refers to a prior OpenAI response, and `input_items` can explicitly provide history and image references. Agena conversation history and local project files are not automatically attached. Local images must first be uploaded or encoded for `input_items`; `image_edit` accepts their paths directly. All three tools retain the current provider connection, whose gateway and account must support the chosen API and models. Update stored tool references and allowlists to the renamed public tool where applicable.

## Common resource input

Resource tools accept `action`, `id`, `item_id`, `sub_item_id`, `resource`, `parameters`, `query`, and, when appropriate, `model`, `prompt`, `path`/`paths`, and `output_path`. Nested managed-agent collections are selected by documented names such as `sessions/artifacts` or `sessions/resources`; these are allowlisted collections, not caller-supplied endpoint paths.

- `parameters` contains the official request JSON, not connection settings. `parameters.model` and `parameters.stream` are rejected; use the top-level fields. Nested model fields in official batch/evaluation/agent schemas are retained where applicable. Multipart arrays become repeated bracketed fields and nested objects become bracketed keys, so transcription timestamps and diarization options can use their natural JSON shape.
- `query` carries pagination and filters. Credential query parameters and URL/path injection are rejected.
- `path`/`paths` are explicit authorized local inputs. Uploads accept binary datasets and archives as well as media, up to 512 MiB total. Voice samples and consent recordings accept one file of up to 10 MiB; multipart audio MIME types are inferred from the filename. Optional SHA-256 verification occurs before sending bytes.
- `output_path` creates a new file and never overwrites an existing file. Without it, downloads and generated media become managed attachments. Multiple outputs are saved separately.
- `beta_headers` contains official beta names only. It cannot replace authentication headers. Some Claude managed-agent/Skills APIs require account access and beta headers.
- `wait_seconds` is 1–50 seconds (default 20). `wait` only polls an existing ID, retains pending state on a deadline or later polling error, and never recreates a task. Event streams are also bounded and retain complete received events. Top-level `stream=true` opts inference/response creation into bounded SSE. `events` contains the provider data; `sse_events` retains `id`, `event`, `retry` and `event_index` into that array. `last_event_id` is the last retained cursor and can be supplied on a subsequent event request when the vendor supports resumption. A streamed create must never be automatically repeated to resume it.
- Complete response JSON is persisted as a receipt. Model-visible output has a bounded preview; image/audio/video base64 becomes files and is redacted from receipts. Remote URLs remain references, without an authenticated fetch to an arbitrary origin.
- Native inference usage is attributed through Agena's provider-tool usage metadata. Pending creates defer attribution until a completed observation reports usage. Atomic workspace markers prevent repeated or concurrent queries of the same completed task from emitting that usage again. OpenAI batch aggregate usage, Claude JSONL batch results (grouped by model), and Gemini inline batch results are also supported. File-backed Gemini batch outputs remain explicit downloads; their JSONL usage is not parsed automatically. Markers are written at the tool artifact boundary, not as a transaction with the runtime usage ledger; a process crash between those operations can still require reconciliation. Missing media/runtime/storage prices and batch discounts are marked incomplete. Polling without provider-reported usage does not invent token counts.

## Examples

These are execution-tool names for `tools_help` / `tools_call`, not additional top-level model functions.

Discover a suitable model:

```json
{"tool":"provider.models","input":{"action":"list","query":"embedding"}}
```

Create an OpenAI vector store, then index an already uploaded file:

```json
{"tool":"chatgpt.knowledge","input":{"action":"create","parameters":{"name":"Project docs"}}}
{"tool":"chatgpt.knowledge","input":{"action":"add_file","id":"vs_example","parameters":{"file_id":"file_example"}}}
{"tool":"chatgpt.knowledge","input":{"action":"get_file","id":"vs_example","item_id":"file_example"}}
{"tool":"chatgpt.knowledge","input":{"action":"search","id":"vs_example","parameters":{"query":"How does the provider connection work?"}}}
```

Import a Gemini uploaded file into a store and poll the returned operation:

```json
{"tool":"gemini.knowledge","input":{"action":"import_file","id":"fileSearchStores/example","parameters":{"fileName":"files/example"}}}
{"tool":"gemini.operations","input":{"action":"wait","id":"fileSearchStores/example/operations/import_example","wait_seconds":20}}
```

Run a background Responses request using an explicitly selected available model:

```json
{"tool":"chatgpt.responses","input":{"action":"create","model":"<available OpenAI model>","prompt":"Research this question","parameters":{"background":true,"tools":[{"type":"web_search"}]}}}
{"tool":"chatgpt.responses","input":{"action":"wait","id":"resp_example","wait_seconds":20}}
```

Generate Gemini speech without adding connection settings:

```json
{"tool":"gemini.speech","input":{"model":"<available Gemini TTS model>","prompt":"Hello!","parameters":{"generation_config":{"speech_config":[{"voice":"Kore"}]}},"output_path":"speech.wav"}}
```

## Realtime voice

`chatgpt.realtime` and `gemini.realtime` perform one bounded WebSocket voice turn using text and/or an explicit raw signed 16-bit little-endian mono PCM file. OpenAI input is 24 kHz; Gemini permits 16 or 24 kHz. They wait for the provider's setup acknowledgement before sending input, save returned PCM as WAV, and retain partial received audio/transcripts when the receive deadline expires. `duration_seconds` is 1–50 seconds.

These tools do not access a microphone, run background audio capture, or execute returned local tool calls. WAV/MP3 input must be explicitly converted to raw PCM before using the realtime tool. A timed-out request may already have incurred charges and must not be automatically repeated.

## CLIProxyAPI gateway

The companion CLIProxyAPI implementation adds authenticated resource forwarding for these workflows, Gemini model embedding/batch actions, resumable Google Files/File Search uploads, Gemini Live, and opt-in native OpenAI Realtime WebSocket forwarding. Resource requests reuse the gateway's existing native API credentials, proxy settings, and final payload policy; gateway credentials are not forwarded upstream.

`X-Agena-Provider-API` disambiguates vendor protocols sharing `/v1` paths. Native OpenAI speech and Realtime forwarding are opt-in with `X-Agena-Provider-API: chatgpt`, so existing xAI speech and Codex OAuth realtime clients retain their dispatch. Native Realtime honors the configured OpenAI API-key endpoint and proxy, and applies final payload policy to session/response configuration frames. SSE resource forwarding preserves `Last-Event-ID`. Existing completion/Images/Interactions routes retain their normal model dispatch.

A chat subscription/OAuth account does not automatically provide Files, vector-store, Skills, platform, or native Live access. If no eligible native credential exists, the new resource routes return an explicit unsupported error. This implementation does **not** add multi-account resource ownership, sticky routing, failover, or credential affinity. Use a single eligible upstream credential for workflows requiring a resource to stay on the account that created it.


## Additional resource workflows

OpenAI voices and consent recordings do not need a model. Create a consent recording before creating a voice from an audio sample:

```json
{"tool":"chatgpt.platform","input":{"resource":"audio/voice_consents","action":"create","path":"consent.wav","parameters":{"name":"Speaker consent","language":"zh"}}}
{"tool":"chatgpt.platform","input":{"resource":"audio/voices","action":"create","path":"sample.wav","parameters":{"name":"Speaker","consent":"cons_example"}}}
```

`audio/voice_consents` supports create/list/get/update/delete; `audio/voices` supports create/delete. Prompt-based voices use `parameters.type=prompt`, `parameters.name` and `parameters.prompt`, without a file. Vendor account access and the voice's supported output APIs still apply.

Download an OpenAI agent artifact, inspect a Claude session resource, or list its threads:

```json
{"tool":"chatgpt.agents","input":{"resource":"sessions/artifacts","action":"download","id":"session_example","item_id":"artifact_example","output_path":"result.csv"}}
{"tool":"claude.agents","input":{"resource":"sessions/resources","action":"get","id":"session_example","item_id":"resource_example"}}
{"tool":"claude.agents","input":{"resource":"sessions/threads","action":"list","id":"session_example"}}
```

OpenAI also supports `sessions/turns` and `sessions/subagents` list/get/items, `sessions/subagents/turns` list/get/items, and `sessions/traces` list. Subagent turns use `id=session`, `item_id=subagent`, `sub_item_id=turn`. Claude session resources support create/list/get/update/delete; threads support list/get/archive/events/stream_events. `deployment_runs` supports list/get. Required Claude beta names belong in `beta_headers`.

OpenAI `platform` collections also include `fine_tuning/jobs/checkpoints` (list), `fine_tuning/checkpoints/permissions` (create/list/delete), `fine_tuning/alpha/graders` (run/validate), and `evals/runs/output_items` (list/get). Eval outputs use `id=eval`, `item_id=run`, and `sub_item_id=output` for get. `evals` also supports `delete_run`. Checkpoint model IDs containing colons are safely encoded as a single segment.

Use Gemini synchronous batch embeddings or asynchronous embedding batches:

```json
{"tool":"gemini.embeddings","input":{"action":"create_batch","model":"<available Google embedding model>","parameters":{"requests":[{"content":{"parts":[{"text":"First document"}]}},{"content":{"parts":[{"text":"Second document"}]}}]}}}
{"tool":"gemini.batches","input":{"action":"create","resource":"embeddings","model":"<available Google embedding model>","parameters":{"batch":{"displayName":"Embedding dataset","inputConfig":{"fileName":"files/example"}}}}}
```

Synchronous entries inherit the selected model if absent; an explicit top-level model overrides their models. Gemini `batches.update` selects `updateGenerateContentBatch` by default or `updateEmbedContentBatch` with `resource=embeddings`. Supply the official update body in `parameters`, the selected top-level model, and optional `query.updateMask`.

Upload directly to a File Search store and poll the returned operation:

```json
{"tool":"gemini.knowledge","input":{"action":"upload","id":"fileSearchStores/example","path":"document.txt","parameters":{"displayName":"Project documentation","customMetadata":[{"key":"source","stringValue":"project"}]}}}
{"tool":"gemini.operations","input":{"action":"wait","id":"fileSearchStores/example/upload/operations/upload_example"}}
```

The upload uses the current provider origin for both initialization and finalization, and checks network permission for each target. `parameters` can also include `mimeType` and `chunkingConfig`. The separate Files-then-import workflow remains available.

## Remaining boundaries

The realtime tools still perform a bounded voice turn, rather than holding a persistent session for video input, reconnect/resume, or tool-result continuation. Responses WebSocket inference is not exposed by these plugin tools. Managed-agent automations/templates/vaults and Claude memory stores/dreams are not included in the resource allowlist. Administrative API keys, organization membership and billing APIs are outside these tools.

## Official references

- [OpenAI API reference](https://developers.openai.com/api/reference/overview), [Agents API](https://developers.openai.com/api/docs/guides/agents-api/overview)
- [Claude API reference](https://platform.claude.com/docs/en/api/overview), [Skills](https://platform.claude.com/docs/en/build-with-claude/skills-guide)
- [Gemini Files](https://ai.google.dev/api/files), [File Search](https://ai.google.dev/gemini-api/docs/file-search), [Live](https://ai.google.dev/api/live), [Interactions](https://ai.google.dev/gemini-api/docs/interactions-overview)
