//! Model-visible vendor capabilities are hosted services, not a second local
//! executor. Only the current public cloud-tool identities are represented.

use serde_json::{Map, Value};

/// Public names make execution location explicit. API operation names stay
/// separate so renaming an Agena tool never renames a vendor protocol field.
#[derive(Debug, Clone, Copy)]
pub struct CloudProviderTool {
    pub name: &'static str,
    pub provider: &'static str,
    pub operation: &'static str,
    pub provider_label: &'static str,
    pub title: &'static str,
}

pub const CLOUD_TOOLS: &[CloudProviderTool] = &[
    CloudProviderTool {
        name: "chatgpt.web_search",
        provider: "chatgpt",
        operation: "web_search",
        provider_label: "OpenAI",
        title: "Search web in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.file_search",
        provider: "chatgpt",
        operation: "file_search",
        provider_label: "OpenAI",
        title: "Search files in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.code_interpreter",
        provider: "chatgpt",
        operation: "code_interpreter",
        provider_label: "OpenAI",
        title: "Run Python in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.responses_image_generation",
        provider: "chatgpt",
        operation: "image_generation",
        provider_label: "OpenAI",
        title: "Generate image via OpenAI Responses",
    },
    CloudProviderTool {
        name: "chatgpt.image_edit",
        provider: "chatgpt",
        operation: "image_edit",
        provider_label: "OpenAI",
        title: "Edit image via OpenAI Images API",
    },
    CloudProviderTool {
        name: "chatgpt.shell",
        provider: "chatgpt",
        operation: "shell",
        provider_label: "OpenAI",
        title: "Run shell in OpenAI cloud",
    },
    CloudProviderTool {
        name: "claude.web_search",
        provider: "claude",
        operation: "web_search",
        provider_label: "Anthropic",
        title: "Search web in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.web_fetch",
        provider: "claude",
        operation: "web_fetch",
        provider_label: "Anthropic",
        title: "Fetch web content in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.code_execution",
        provider: "claude",
        operation: "code_execution",
        provider_label: "Anthropic",
        title: "Run code in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.advisor",
        provider: "claude",
        operation: "advisor",
        provider_label: "Anthropic",
        title: "Consult advisor in Anthropic cloud",
    },
    CloudProviderTool {
        name: "gemini.code_execution",
        provider: "gemini",
        operation: "code_execution",
        provider_label: "Google",
        title: "Run code in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.url_context",
        provider: "gemini",
        operation: "url_context",
        provider_label: "Google",
        title: "Read URL context in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.google_search",
        provider: "gemini",
        operation: "google_search",
        provider_label: "Google",
        title: "Search web in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.file_search",
        provider: "gemini",
        operation: "file_search",
        provider_label: "Google",
        title: "Search files in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.google_maps",
        provider: "gemini",
        operation: "google_maps",
        provider_label: "Google",
        title: "Search maps in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.image_generation",
        provider: "gemini",
        operation: "image_generation",
        provider_label: "Google",
        title: "Generate image in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.image_edit",
        provider: "gemini",
        operation: "image_edit",
        provider_label: "Google",
        title: "Edit image in Google cloud",
    },
    CloudProviderTool {
        name: "chatgpt.image_understanding",
        provider: "chatgpt",
        operation: "image_understanding",
        provider_label: "OpenAI",
        title: "Analyze images in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.document_understanding",
        provider: "chatgpt",
        operation: "document_understanding",
        provider_label: "OpenAI",
        title: "Analyze documents in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.file_upload",
        provider: "chatgpt",
        operation: "file_upload",
        provider_label: "OpenAI",
        title: "Upload file in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.file_status",
        provider: "chatgpt",
        operation: "file_status",
        provider_label: "OpenAI",
        title: "Inspect uploaded file in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.file_delete",
        provider: "chatgpt",
        operation: "file_delete",
        provider_label: "OpenAI",
        title: "Delete uploaded file in OpenAI cloud",
    },
    CloudProviderTool {
        name: "claude.image_understanding",
        provider: "claude",
        operation: "image_understanding",
        provider_label: "Anthropic",
        title: "Analyze images in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.document_understanding",
        provider: "claude",
        operation: "document_understanding",
        provider_label: "Anthropic",
        title: "Analyze documents in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.file_upload",
        provider: "claude",
        operation: "file_upload",
        provider_label: "Anthropic",
        title: "Upload file in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.file_status",
        provider: "claude",
        operation: "file_status",
        provider_label: "Anthropic",
        title: "Inspect uploaded file in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.file_delete",
        provider: "claude",
        operation: "file_delete",
        provider_label: "Anthropic",
        title: "Delete uploaded file in Anthropic cloud",
    },
    CloudProviderTool {
        name: "gemini.image_understanding",
        provider: "gemini",
        operation: "image_understanding",
        provider_label: "Google",
        title: "Analyze images in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.document_understanding",
        provider: "gemini",
        operation: "document_understanding",
        provider_label: "Google",
        title: "Analyze documents in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.file_upload",
        provider: "gemini",
        operation: "file_upload",
        provider_label: "Google",
        title: "Upload file in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.file_status",
        provider: "gemini",
        operation: "file_status",
        provider_label: "Google",
        title: "Inspect uploaded file in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.file_delete",
        provider: "gemini",
        operation: "file_delete",
        provider_label: "Google",
        title: "Delete uploaded file in Google cloud",
    },
    CloudProviderTool {
        name: "chatgpt.files",
        provider: "chatgpt",
        operation: "files",
        provider_label: "OpenAI",
        title: "Manage files in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.inference",
        provider: "chatgpt",
        operation: "inference",
        provider_label: "OpenAI",
        title: "Run inference in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.batches",
        provider: "chatgpt",
        operation: "batches",
        provider_label: "OpenAI",
        title: "Manage batches in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.count_tokens",
        provider: "chatgpt",
        operation: "count_tokens",
        provider_label: "OpenAI",
        title: "Count tokens in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.agents",
        provider: "chatgpt",
        operation: "agents",
        provider_label: "OpenAI",
        title: "Manage hosted agents in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.knowledge",
        provider: "chatgpt",
        operation: "knowledge",
        provider_label: "OpenAI",
        title: "Manage knowledge stores in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.containers",
        provider: "chatgpt",
        operation: "containers",
        provider_label: "OpenAI",
        title: "Manage execution containers in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.responses",
        provider: "chatgpt",
        operation: "responses",
        provider_label: "OpenAI",
        title: "Manage background responses in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.image_generate",
        provider: "chatgpt",
        operation: "image_generate",
        provider_label: "OpenAI",
        title: "Generate images via OpenAI Images API",
    },
    CloudProviderTool {
        name: "chatgpt.transcription",
        provider: "chatgpt",
        operation: "transcription",
        provider_label: "OpenAI",
        title: "Transcribe audio in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.speech",
        provider: "chatgpt",
        operation: "speech",
        provider_label: "OpenAI",
        title: "Generate speech in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.embeddings",
        provider: "chatgpt",
        operation: "embeddings",
        provider_label: "OpenAI",
        title: "Create embeddings in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.moderation",
        provider: "chatgpt",
        operation: "moderation",
        provider_label: "OpenAI",
        title: "Moderate content in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.platform",
        provider: "chatgpt",
        operation: "platform",
        provider_label: "OpenAI",
        title: "Manage platform resources in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.audio_understanding",
        provider: "chatgpt",
        operation: "audio_understanding",
        provider_label: "OpenAI",
        title: "Analyze audio in OpenAI cloud",
    },
    CloudProviderTool {
        name: "chatgpt.realtime",
        provider: "chatgpt",
        operation: "realtime",
        provider_label: "OpenAI",
        title: "Run realtime voice in OpenAI cloud",
    },
    CloudProviderTool {
        name: "claude.files",
        provider: "claude",
        operation: "files",
        provider_label: "Anthropic",
        title: "Manage files in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.inference",
        provider: "claude",
        operation: "inference",
        provider_label: "Anthropic",
        title: "Run inference in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.batches",
        provider: "claude",
        operation: "batches",
        provider_label: "Anthropic",
        title: "Manage batches in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.count_tokens",
        provider: "claude",
        operation: "count_tokens",
        provider_label: "Anthropic",
        title: "Count tokens in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.agents",
        provider: "claude",
        operation: "agents",
        provider_label: "Anthropic",
        title: "Manage hosted agents in Anthropic cloud",
    },
    CloudProviderTool {
        name: "claude.skills",
        provider: "claude",
        operation: "skills",
        provider_label: "Anthropic",
        title: "Manage cloud Skills in Anthropic cloud",
    },
    CloudProviderTool {
        name: "gemini.files",
        provider: "gemini",
        operation: "files",
        provider_label: "Google",
        title: "Manage files in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.inference",
        provider: "gemini",
        operation: "inference",
        provider_label: "Google",
        title: "Run inference in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.batches",
        provider: "gemini",
        operation: "batches",
        provider_label: "Google",
        title: "Manage batches in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.count_tokens",
        provider: "gemini",
        operation: "count_tokens",
        provider_label: "Google",
        title: "Count tokens in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.agents",
        provider: "gemini",
        operation: "agents",
        provider_label: "Google",
        title: "Manage hosted agents in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.knowledge",
        provider: "gemini",
        operation: "knowledge",
        provider_label: "Google",
        title: "Manage knowledge stores in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.operations",
        provider: "gemini",
        operation: "operations",
        provider_label: "Google",
        title: "Inspect long-running operations in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.interactions",
        provider: "gemini",
        operation: "interactions",
        provider_label: "Google",
        title: "Manage background interactions in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.speech",
        provider: "gemini",
        operation: "speech",
        provider_label: "Google",
        title: "Generate speech in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.video_generation",
        provider: "gemini",
        operation: "video_generation",
        provider_label: "Google",
        title: "Generate video in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.video_edit",
        provider: "gemini",
        operation: "video_edit",
        provider_label: "Google",
        title: "Edit video in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.music_generation",
        provider: "gemini",
        operation: "music_generation",
        provider_label: "Google",
        title: "Generate music in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.embeddings",
        provider: "gemini",
        operation: "embeddings",
        provider_label: "Google",
        title: "Create embeddings in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.caches",
        provider: "gemini",
        operation: "caches",
        provider_label: "Google",
        title: "Manage context caches in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.audio_understanding",
        provider: "gemini",
        operation: "audio_understanding",
        provider_label: "Google",
        title: "Analyze audio in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.video_understanding",
        provider: "gemini",
        operation: "video_understanding",
        provider_label: "Google",
        title: "Analyze video in Google cloud",
    },
    CloudProviderTool {
        name: "gemini.realtime",
        provider: "gemini",
        operation: "realtime",
        provider_label: "Google",
        title: "Run realtime voice in Google cloud",
    },
];

pub const HOSTED_TOOLS: &[&str] = &[
    "chatgpt.web_search",
    "chatgpt.file_search",
    "chatgpt.code_interpreter",
    "chatgpt.responses_image_generation",
    "chatgpt.image_edit",
    "chatgpt.shell",
    "claude.web_search",
    "claude.web_fetch",
    "claude.code_execution",
    "claude.advisor",
    "gemini.code_execution",
    "gemini.url_context",
    "gemini.google_search",
    "gemini.file_search",
    "gemini.google_maps",
    "gemini.image_generation",
    "gemini.image_edit",
    "chatgpt.image_understanding",
    "chatgpt.document_understanding",
    "chatgpt.file_upload",
    "chatgpt.file_status",
    "chatgpt.file_delete",
    "claude.image_understanding",
    "claude.document_understanding",
    "claude.file_upload",
    "claude.file_status",
    "claude.file_delete",
    "gemini.image_understanding",
    "gemini.document_understanding",
    "gemini.file_upload",
    "gemini.file_status",
    "gemini.file_delete",
    "chatgpt.files",
    "chatgpt.inference",
    "chatgpt.batches",
    "chatgpt.count_tokens",
    "chatgpt.agents",
    "chatgpt.knowledge",
    "chatgpt.containers",
    "chatgpt.responses",
    "chatgpt.image_generate",
    "chatgpt.transcription",
    "chatgpt.speech",
    "chatgpt.embeddings",
    "chatgpt.moderation",
    "chatgpt.platform",
    "chatgpt.audio_understanding",
    "chatgpt.realtime",
    "claude.files",
    "claude.inference",
    "claude.batches",
    "claude.count_tokens",
    "claude.agents",
    "claude.skills",
    "gemini.files",
    "gemini.inference",
    "gemini.batches",
    "gemini.count_tokens",
    "gemini.agents",
    "gemini.knowledge",
    "gemini.operations",
    "gemini.interactions",
    "gemini.speech",
    "gemini.video_generation",
    "gemini.video_edit",
    "gemini.music_generation",
    "gemini.embeddings",
    "gemini.caches",
    "gemini.audio_understanding",
    "gemini.video_understanding",
    "gemini.realtime",
];

fn matches_identity(requested: &str, compact: &str) -> bool {
    if requested.strip_prefix("agena.").unwrap_or(requested) == compact {
        return true;
    }
    let Some(wire) = requested.strip_prefix("agena_") else {
        return false;
    };
    let Some((provider, action)) = compact.split_once('.') else {
        return false;
    };
    wire.strip_prefix(provider)
        .and_then(|value| value.strip_prefix('_'))
        == Some(action)
}

pub fn cloud_tool(name: &str) -> Option<&'static CloudProviderTool> {
    CLOUD_TOOLS
        .iter()
        .find(|tool| matches_identity(name, tool.name))
}

pub fn cloud_operation(provider: &str, operation: &str) -> Option<&'static CloudProviderTool> {
    CLOUD_TOOLS
        .iter()
        .find(|tool| tool.provider == provider && tool.operation == operation)
}

/// Normalize any current registered identity spelling to the compact public name.
pub fn canonical_cloud_identity(name: &str) -> &str {
    cloud_tool(name).map(|tool| tool.name).unwrap_or(name)
}

/// The resource API stores the vendor result inside a shared receipt. Some
/// receipts also wrap the HTTP response in a second `response` field.
pub fn vendor_response(receipt: &Map<String, Value>) -> Option<&Value> {
    let response = receipt.get("response")?;
    response
        .get("response")
        .or(Some(response))
        .filter(|value| !value.is_null())
}

pub fn receipt_error(receipt: &Map<String, Value>) -> Option<&Value> {
    let response = receipt.get("response");
    [
        Some(receipt),
        response.and_then(Value::as_object),
        vendor_response(receipt).and_then(Value::as_object),
    ]
    .into_iter()
    .flatten()
    .find_map(|object| {
        ["error", "errors"].iter().find_map(|key| {
            object
                .get(*key)
                .filter(|error| super::has_error_value(error))
        })
    })
}

pub fn receipt_failure(receipt: &Map<String, Value>) -> Option<&'static str> {
    if let Some(status) = receipt
        .get("provider_status")
        .and_then(Value::as_str)
        .or_else(|| {
            vendor_response(receipt)
                .and_then(|response| response.get("status").and_then(Value::as_str))
        })
    {
        match status.trim().to_ascii_lowercase().as_str() {
            "failed" | "error" | "expired" | "errored" => return Some("failed"),
            "cancelled" | "canceled" => return Some("cancelled"),
            "timed_out" | "timeout" => return Some("timed out"),
            _ => {}
        }
    }
    if let Some(failure) = vendor_response(receipt)
        .and_then(Value::as_object)
        .and_then(super::terminal_failure)
    {
        return Some(failure);
    }
    receipt_error(receipt).map(|_| "failed")
}
