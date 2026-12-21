//! Single-call core guide and versioned inline reply publication.
mod errors;
use agena_domain::{
    InlineDocument, InlinePhase, InlineSnapshot, PreparedInlineUi, UiKind, ui_supported_operators,
};
use agena_macros::ToolInput;
use agena_plugin_host::sdk::{
    PluginError, Result as SdkResult, ToolInvokeContext, ToolInvokeOutput,
};
use errors::{invalid_document, invalid_update};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Canonical plugin ID for the bundled inline generative UI plugin (`agena.inline_ui`).
pub const INLINE_UI_PLUGIN_ID: &str = "agena.inline_ui";

/// Built-in plugin providing inline generative UI authoring guides and
/// versioned interactive reply publication tools.
pub struct InlineUiPlugin {
    store: agena_runtime_plugins::plugins::inline_ui::InlineUiStore,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
enum GuideSection {
    Schema,
    Dashboard,
    Expressions,
    Updates,
    Chart,
    Paragraph,
    Callout,
    Steps,
    Comparison,
    Metrics,
    Table,
    Details,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
struct GuideInput {
    /// Empty/default: complete core guide and tested 7-node example.
    /// Nonempty: only these supplemental sections in one call.
    #[serde(default)]
    sections: Vec<GuideSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
struct PrepareInput {
    /// Bounded semantic document: version=1, optional title, ordered blocks.
    /// Document v1; guide() covers the common contract. No executable code.
    document: Value,
    /// Complete by default; working when the agent will publish later updates.
    #[serde(default)]
    phase: Option<InlinePhase>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    reference: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
struct UpdateInput {
    update: agena_domain::InlineUpdate,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena", name = "inline_ui", version = env!("CARGO_PKG_VERSION"),
    display_name = "Interactive UI",
    icon = agena_plugin_support::icons::inline_ui(),
    authors = ["canxin121"],
    help = "Use when a rich, interactive, or live-updating UI inside the reply (dashboards, interactive calculators, tables, forms, or progress views) communicates better than plain Markdown. Workflow: call guide() once to learn the core contract (request extra sections only for advanced features), then use prepare, read, and update and embed the returned reference in your reply. Prefer plain Markdown for simple answers, or agena.interaction when you only need a quick blocking user choice.",
    tags(agena_plugin_host::sdk::ToolTag::Interactive, agena_plugin_host::sdk::ToolTag::Custom("ui".to_owned())),
    summary = "Build interactive, stateful inline UI widgets and live progress cards inside answers (call guide() first, then prepare/read/update).",
    translations(
        locale("zh-CN", summary = "在回复内构建可交互、有状态的内嵌 UI 组件与实时进度卡片（先调用 guide()，再 prepare/read/update）。", help = "适用于纯 Markdown 难以表达的交互式界面（仪表盘、计算器、表单、实时进展卡片）。工作流：先调用一次 guide() 获取核心规范（高级章节按需批量查阅），再用 prepare/read/update 创建更新并在正文嵌入引用。普通文本回答直接用 Markdown，简单阻塞式提问请用 agena.interaction。"),
        locale("zh-TW", summary = "內嵌式生成 UI：guide() 一次說明核心用法，進階章節可批量查閱；在正文嵌入引用。"),
        locale("ja-JP", summary = "回答内のインタラクティブ UI。guide() 一回で基本を学び、追加資料は複数章まとめて取得できます。"),
        locale("ko-KR", summary = "답변 안의 인터랙티브 UI. guide() 한 번으로 핵심을 배우고 추가 자료는 여러 장을 함께 조회합니다."),
        locale("fr-FR", summary = "Interface intégrée aux réponses. guide() enseigne le flux essentiel en un appel ; les annexes sont groupables."),
        locale("de-DE", summary = "Interaktive UI direkt in Antworten. guide() erklärt den Kern in einem Aufruf; Zusatzkapitel sind bündelbar."),
        locale("es-ES", summary = "UI integrada en respuestas. guide() explica lo esencial de una vez; los anexos pueden solicitarse en lote."),
        locale("hi-IN", summary = "उत्तर के भीतर इंटरैक्टिव UI। guide() एक बार में मूल अनुबंध सिखाता है; अतिरिक्त अनुभाग साथ मँगाएँ।"),
        locale("ar-SA", summary = "واجهات تفاعلية داخل الإجابات. يشرح guide() الأساسيات مرة واحدة، وتُطلب الأقسام الإضافية دفعة واحدة."),
        locale("pt-BR", summary = "UI integrada às respostas. guide() explica o essencial de uma vez; seções extras podem vir em lote.")
    )
)]
impl InlineUiPlugin {
    /// Creates a new `InlineUiPlugin` instance.
    pub fn new() -> Self {
        Self {
            store: Default::default(),
        }
    }

    #[tool(
        tags(read_only, discovery),
        name = "guide",
        summary = "Learn the complete core panel, state, action and live-update workflow in one call; batch optional advanced sections.",
        help = "guide() is a self-contained first-use manual with a small tested panel and update. guide({sections:[\"chart\",\"expressions\"]}) fetches optional references without repeating the core. Once learned, call prepare directly. The embed must be placed in the answer.",
        translations(
            locale(
                "zh-CN",
                summary = "guide() 一次提供交互面板、状态、动作和更新核心说明；补充章节支持批量读取。"
            ),
            locale(
                "zh-TW",
                summary = "guide() 一次提供面板、狀態、動作和更新核心說明；額外章節可批量讀取。"
            ),
            locale(
                "ja-JP",
                summary = "一回で基本のパネル・状態・更新を学び、補足章はまとめて取得します。"
            ),
            locale(
                "ko-KR",
                summary = "한 번에 패널·상태·업데이트 핵심을 배우고 추가 장은 일괄 조회합니다."
            ),
            locale(
                "fr-FR",
                summary = "Apprendre tout le flux de base en un appel ; obtenir les annexes en lot."
            ),
            locale(
                "de-DE",
                summary = "Kernvertrag in einem Aufruf lernen; Zusatzkapitel gesammelt lesen."
            ),
            locale(
                "es-ES",
                summary = "Aprende el flujo básico en una llamada; consulta anexos en lote."
            ),
            locale("hi-IN", summary = "पूरा मूल प्रवाह एक कॉल में सीखें; अतिरिक्त अनुभाग साथ लें।"),
            locale(
                "ar-SA",
                summary = "تعرّف إلى العقد الأساسي بمكالمة واحدة؛ واحصل على الملاحق دفعة واحدة."
            ),
            locale(
                "pt-BR",
                summary = "Aprenda o fluxo essencial numa chamada; obtenha anexos em lote."
            )
        )
    )]
    async fn guide(&self, input: &GuideInput) -> SdkResult<ToolInvokeOutput> {
        const MAX_SECTIONS: usize = 6;
        const MAX_GUIDE_BYTES: usize = 160 * 1024;
        if input.sections.is_empty() {
            return Ok(ToolInvokeOutput::text(core_guide()?));
        }
        let mut selected = std::collections::BTreeSet::new();
        let mut result = String::new();
        for section in &input.sections {
            if !selected.insert(*section) {
                continue;
            }
            if selected.len() > MAX_SECTIONS {
                return Err(PluginError::invalid_params_with_public_detail(
                    "too many guide sections",
                    "guide.sections: request up to 6 distinct supplemental sections per call.",
                ));
            }
            let text = supplemental_section(*section)?;
            if result.len() + text.len() + 2 > MAX_GUIDE_BYTES {
                return Err(PluginError::invalid_params_with_public_detail(
                    "guide output budget exceeded",
                    "guide.sections: references exceed 160 KiB; request fewer sections. No partial guide was returned.",
                ));
            }
            result.push_str(&text);
            result.push_str("\n\n");
        }
        Ok(ToolInvokeOutput::text(result))
    }

    #[tool(
        tags(read_only),
        name = "prepare",
        summary = "Prepare immutable rich content and return an embed reference. Insert it at the desired position in your normal answer; this tool does not display the content.",
        help = "Learn via guide() if needed; no pre-validation call is required. Prepares one versioned passage without displaying it. Paste the entire returned inline-ui fenced block at its intended position between normal Markdown paragraphs. Keep only the reference ID inside; do not add an outer code fence. All text is plain text; no HTML/JS, services, callbacks, or side effects. Use supplied facts, label examples, and keep sources/uncertainty. Do include the returned embed in the final answer; do not print the document JSON. Invalid input creates no reference.",
        translations(
            locale(
                "zh-CN",
                summary = "准备富内容并返回引用；将引用插入正常回答的所需位置。工具本身不展示内容。"
            ),
            locale(
                "zh-TW",
                summary = "準備富內容並回傳引用；將引用放入正常回答的指定位置。工具本身不展示內容。"
            ),
            locale(
                "ja-JP",
                summary = "Web と TUI の向けの内容を準備して参照を返します。参照を回答本文に挿入してください。"
            ),
            locale(
                "ko-KR",
                summary = "내용을 준비하고 참조를 반환합니다. 참조를 답변 본문에 삽입하세요."
            ),
            locale(
                "fr-FR",
                summary = "Préparer un contenu et retourner une référence à insérer dans la réponse."
            ),
            locale(
                "de-DE",
                summary = "Inhalt vorbereiten und eine Referenz zum Einfügen in die Antwort zurückgeben."
            ),
            locale(
                "es-ES",
                summary = "Prepara contenido y devuelve una referencia para insertarla en la respuesta."
            ),
            locale("hi-IN", summary = "सामग्री तैयार करें और उत्तर में डालने के लिए संदर्भ लौटाएँ।"),
            locale("ar-SA", summary = "جهّز المحتوى وأعد مرجعاً لإدراجه في نص الإجابة."),
            locale(
                "pt-BR",
                summary = "Prepare conteúdo e retorne uma referência para inserir na resposta."
            )
        )
    )]
    async fn prepare(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &PrepareInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let document = InlineDocument::from_value(input.document.clone())
            .map_err(|error| invalid_document(&input.document, &error))?;
        if context.call_id <= 0 {
            return Err(PluginError::invalid_params(
                "prepare requires a durable tool invocation",
            ));
        }
        let prepared = PreparedInlineUi {
            reference: format!("ui_{}_{}", context.call_id, uuid::Uuid::new_v4().simple()),
            document,
        };
        let store = self.store.clone();
        let session = context.session_id;
        let call = context.call_id;
        let reference = prepared.reference.clone();
        let document = prepared.document.clone();
        let input_phase = input.phase.unwrap_or(InlinePhase::Complete);
        let snapshot = tokio::task::spawn_blocking(move || {
            store.create(session, &reference, document, call, input_phase)
        })
        .await
        .map_err(|error| PluginError::internal_error(&error))?
        .map_err(|error| PluginError::internal_error(&error))?;
        Ok(prepare_receipt(prepared, &snapshot))
    }
    #[tool(
        tags(read_only),
        name = "read",
        summary = "Inspect the current UI for context recovery or revision-conflict reconciliation; not required before normal sequential updates. User-local selections are not agent data.",
        translations(
            locale("zh-CN", summary = "读取当前界面的版本、数据与结构。"),
            locale("zh-TW", summary = "讀取目前介面的版本、資料與結構。"),
            locale("ja-JP", summary = "現在のUIリビジョンと内容を読み取ります。"),
            locale("ko-KR", summary = "현재 UI 버전과 내용을 읽습니다."),
            locale("fr-FR", summary = "Lire la révision et le contenu de l’interface."),
            locale("de-DE", summary = "Aktuelle UI-Version und Inhalte lesen."),
            locale("es-ES", summary = "Lee la revisión y contenido de la interfaz."),
            locale("hi-IN", summary = "वर्तमान UI संस्करण और सामग्री पढ़ें।"),
            locale("ar-SA", summary = "اقرأ إصدار الواجهة ومحتواها الحالي."),
            locale("pt-BR", summary = "Leia a revisão e o conteúdo da interface.")
        )
    )]
    async fn read(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &ReadInput,
    ) -> SdkResult<ToolInvokeOutput> {
        if agena_domain::inline_reference_tool_id(&input.reference).is_none() {
            return Err(PluginError::invalid_params_with_public_detail(
                "invalid inline reference",
                "read.reference: use the exact reference returned by prepare in this session.",
            ));
        }
        let store = self.store.clone();
        let session = context.session_id;
        let reference = input.reference.clone();
        let snapshot = tokio::task::spawn_blocking(move || store.read(session, &reference))
            .await
            .map_err(|error| PluginError::internal_error(&error))?
            .map_err(|error| PluginError::internal_error(&error))?
            .ok_or_else(|| PluginError::invalid_params("UI not found in the current session"))?;
        Ok(ToolInvokeOutput::text(
            serde_json::to_string(&snapshot)
                .map_err(|error| PluginError::internal_error(&error))?,
        ))
    }

    #[tool(
        tags(mutate),
        name = "update",
        summary = "Atomically update the same inline UI while working: data, nodes, complete document or phase. Requires expected_revision; conflicts apply nothing. Existing user input is preserved.",
        help = "Display the prepared reference early in the answer, then call update after actual work changes. Prefer a panel patch with block_id and changed data or whole-node upserts. Never invent progress. Use phase=complete when finished. This changes only agent-authored UI content, not the user's local selections or external services.",
        translations(
            locale(
                "zh-CN",
                summary = "按预期版本原子更新已显示界面；保留用户的本地输入。"
            ),
            locale("zh-TW", summary = "依預期版本原子更新介面，保留使用者的本地輸入。"),
            locale("ja-JP", summary = "表示中のUIをリビジョン確認付きで更新します。"),
            locale("ko-KR", summary = "버전을 확인하고 표시된 UI를 갱신합니다."),
            locale(
                "fr-FR",
                summary = "Mettre à jour l’interface avec contrôle de révision."
            ),
            locale(
                "de-DE",
                summary = "Die angezeigte Oberfläche revisionsgeprüft aktualisieren."
            ),
            locale("es-ES", summary = "Actualiza la interfaz comprobando su revisión."),
            locale("hi-IN", summary = "संस्करण जाँचकर दिखाई दे रही UI अपडेट करें।"),
            locale("ar-SA", summary = "حدّث الواجهة مع التحقق من الإصدار."),
            locale("pt-BR", summary = "Atualize a interface com controle de revisão.")
        )
    )]
    async fn update(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &UpdateInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.store.clone();
        let session = context.session_id;
        let call = context.call_id;
        let update = input.update.clone();
        let snapshot = tokio::task::spawn_blocking(move || store.update(session, &update, call))
            .await
            .map_err(|error| PluginError::internal_error(&error))?
            .map_err(|error| invalid_update(&input.update, error))?;
        Ok(update_receipt(&snapshot))
    }
}

fn prepare_receipt(prepared: PreparedInlineUi, snapshot: &InlineSnapshot) -> ToolInvokeOutput {
    let embed = prepared.marker();
    ToolInvokeOutput::from_parts(
        "Prepared inline content",
        "Ready to embed in the answer; not displayed here.",
        format!(
            "Insert this entire inline-ui fenced block unchanged between prose paragraphs in your normal answer:\n{embed}\nThis preparation has not displayed the content. Do not print the document JSON or wrap the block in another fence."
        ),
        Some(json!({
            "reference": prepared.reference,
            "embed": embed,
            "revision": snapshot.revision,
            "phase": snapshot.phase,
            "inline_ui_prepared": prepared,
        })),
        Default::default(),
        Vec::new(),
    )
}

fn update_receipt(snapshot: &InlineSnapshot) -> ToolInvokeOutput {
    crate::reply::value_reply(json!({
        "reference": snapshot.reference,
        "revision": snapshot.revision,
        "phase": snapshot.phase,
    }))
}

const MAX_CORE_GUIDE_BYTES: usize = 24 * 1024;

fn core_guide() -> SdkResult<String> {
    let catalog = UiKind::all()
        .iter()
        .map(|kind| {
            let name = serde_json::to_value(kind).expect("kind serializes");
            format!(
                "- {}: {}",
                name.as_str().expect("kind string"),
                kind.allowed_props().join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = include_str!("inline_ui/core.md")
        .replace("{COMPONENT_CATALOG}", &catalog)
        .replace("{OPERATORS}", &ui_supported_operators().join(", "))
        .replace(
            "{EXAMPLE}",
            include_str!("../../../examples/inline-ui/quick-start.json").trim(),
        )
        .replace(
            "{UPDATE}",
            include_str!("../../../examples/inline-ui/quick-start-update.json").trim(),
        );
    if text.len() > MAX_CORE_GUIDE_BYTES {
        return Err(PluginError::internal(
            "core guide exceeds 24 KiB; fix the source rather than truncating it",
        ));
    }
    Ok(text)
}

fn supplemental_section(section: GuideSection) -> SdkResult<String> {
    match section {
        GuideSection::Schema => Ok(format!(
            "# Full document JSON Schema (on demand)\n\n\x60\x60\x60json\n{}\n\x60\x60\x60",
            serde_json::to_string_pretty(&schemars::schema_for!(InlineDocument))
                .map_err(|error| PluginError::internal_error(&error))?
        )),
        GuideSection::Dashboard => Ok(format!(
            "# Large dashboard reference (on demand)\n\n\x60\x60\x60json\n{}\n\x60\x60\x60",
            include_str!("../../../examples/inline-ui/live-dashboard.json")
        )),
        GuideSection::Expressions => Ok(format!(
            "# Advanced expressions and evaluation\n\n{}",
            include_str!("inline_ui/state.md")
        )),
        GuideSection::Updates => Ok(format!(
            "# Advanced live updates\n\n{}",
            include_str!("inline_ui/live.md")
        )),
        other => {
            let kind =
                serde_json::to_value(other).map_err(|error| PluginError::internal_error(&error))?;
            let kind = kind.as_str().expect("section kind string");
            let sample: Value =
                serde_json::from_str(include_str!("../../../examples/inline-ui/reply.json"))
                    .map_err(|error| PluginError::internal_error(&error))?;
            let block = sample["blocks"]
                .as_array()
                .and_then(|blocks| blocks.iter().find(|b| b["type"] == kind))
                .ok_or_else(|| PluginError::internal("missing static block example"))?;
            Ok(format!(
                "# {kind}: static block schema and reference\n\n\x60\x60\x60json\n{}\n\x60\x60\x60\n\n## Example\n\n\x60\x60\x60json\n{}\n\x60\x60\x60",
                serde_json::to_string_pretty(&topic_schema(kind)?)
                    .map_err(|error| PluginError::internal_error(&error))?,
                serde_json::to_string_pretty(&json!({"version":1,"blocks":[block]}))
                    .map_err(|error| PluginError::internal_error(&error))?
            ))
        }
    }
}

/// Narrow the generated schema to the requested kind and its reachable definitions.
/// Discovery and publication share Rust types, not separately maintained schemas.
fn topic_schema(kind: &str) -> SdkResult<Value> {
    let mut schema = serde_json::to_value(schemars::schema_for!(InlineDocument))
        .map_err(|error| PluginError::internal_error(&error))?;
    let variants = schema.pointer_mut("/$defs/InlineBlock/oneOf");
    if let Some(Value::Array(variants)) = variants {
        variants
            .retain(|v| v.pointer("/properties/type/const").and_then(Value::as_str) == Some(kind));
    } else if let Some(Value::Array(variants)) = schema.pointer_mut("/$defs/InlineBlock/anyOf") {
        variants
            .retain(|v| v.pointer("/properties/type/const").and_then(Value::as_str) == Some(kind));
    }
    let all = schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    schema
        .as_object_mut()
        .expect("schema object")
        .remove("$defs");
    let mut needed = std::collections::BTreeSet::new();
    fn visit(value: &Value, found: &mut std::collections::BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                if let Some(name) = map
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|s| s.strip_prefix("#/$defs/"))
                {
                    found.insert(name.to_owned());
                }
                for v in map.values() {
                    visit(v, found);
                }
            }
            Value::Array(items) => {
                for v in items {
                    visit(v, found);
                }
            }
            _ => {}
        }
    }
    visit(&schema, &mut needed);
    loop {
        let previous = needed.clone();
        for name in &previous {
            if let Some(definition) = all.get(name) {
                visit(definition, &mut needed);
            }
        }
        if previous == needed {
            break;
        }
    }
    schema["$defs"] = Value::Object(
        all.into_iter()
            .filter(|(name, _)| needed.contains(name))
            .collect(),
    );
    Ok(schema)
}

impl Default for InlineUiPlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn prepare_and_update_return_live_revision_fields() {
        let snapshot = InlineSnapshot {
            reference: "ui_7_0123456789abcdef0123456789abcdef".into(),
            revision: 3,
            phase: InlinePhase::Working,
            updated_at_ms: 1,
            last_call_id: 7,
            document: InlineDocument::from_value(
                json!({"version": 1, "blocks": [{"type": "paragraph", "id": "p", "text": "Hello"}]}),
            )
            .unwrap(),
        };
        let prepared = PreparedInlineUi {
            reference: snapshot.reference.clone(),
            document: snapshot.document.clone(),
        };
        let marker = prepared.marker();
        let output = prepare_receipt(prepared.clone(), &snapshot);
        assert!(output.output_text.contains(&marker));
        assert_eq!(
            output.payload.unwrap(),
            json!({
                "reference": snapshot.reference,
                "embed": marker,
                "revision": 3,
                "phase": "working",
                "inline_ui_prepared": prepared,
            })
        );
        assert_eq!(
            update_receipt(&snapshot).payload.unwrap(),
            json!({"reference": snapshot.reference, "revision": 3, "phase": "working"})
        );
    }
}
