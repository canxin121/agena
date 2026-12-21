//! Built-in user-interaction plugin (`agena.interaction`) for structured
//! questions and explicit user notifications.

use std::sync::{Arc, OnceLock};

use crate::workflow::invoke_ask_user;
use agena_plugin_host::sdk::host_api::HostClient;
use agena_plugin_host::sdk::{
    InitContext, InitOutcome, PluginError, Result as SdkResult, ToolInvokeOutput,
};
use agena_runtime_contracts::part::{AskUserToolInput, InteractionNotifyToolInput};

/// Canonical plugin ID for the bundled user-interaction plugin (`agena.interaction`).
pub const INTERACTION_PLUGIN_ID: &str = "agena.interaction";

/// Built-in plugin exposing structured user-input and notification tools.
pub struct InteractionPlugin {
    host: OnceLock<Arc<dyn HostClient>>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "interaction",
    version = env!("CARGO_PKG_VERSION"),
    display_name = "User Input",
    icon = agena_plugin_support::icons::interaction(),
    authors = ["canxin121"],
    help = "Use when work cannot safely proceed without an explicit user decision, clarification, or structured form input (single/multi-choice questions or confirmation). Responses return directly to this session so execution continues. Prefer normal prose for non-blocking follow-ups, and agena.inline_ui for rich interactive displays inside an answer.",
    tags(agena_plugin_host::sdk::ToolTag::Interactive),
    summary = "Pause and ask the user structured questions, choices, or confirmations through the active client UI.",
    translations(
        locale("zh-CN", summary = "通过当前客户端界面向用户发起结构化提问、选项选择或确认。", help = "适用于缺少关键决策、存在歧义或需明确确认而无法安全继续时，向用户收集结构化选择或输入，回答会直接返回当前会话以继续执行。非阻塞建议直接用文本说明，富交互展示组件请用 agena.inline_ui。"),
        locale("zh-TW", summary = "與使用者互動的工具。"),
        locale("ja-JP", summary = "ユーザーとのやり取りに使うツールです。"),
        locale("ko-KR", summary = "사용자와 상호작용하는 도구입니다."),
        locale("fr-FR", summary = "Outils d’interaction avec l’utilisateur."),
        locale("de-DE", summary = "Werkzeuge für die Interaktion mit Nutzenden."),
        locale("es-ES", summary = "Herramientas para interactuar con el usuario."),
        locale("hi-IN", summary = "उपयोगकर्ता से बातचीत करने के टूल।"),
        locale("ar-SA", summary = "أدوات للتفاعل مع المستخدم."),
        locale("pt-BR", summary = "Ferramentas de interação com a pessoa usuária.")
    ),
)]
impl InteractionPlugin {
    /// Creates a new `InteractionPlugin` instance.
    pub fn new() -> Self {
        Self {
            host: OnceLock::new(),
        }
    }

    #[hook(
        init,
        summary = "Initialize interaction tools",
        help = "Prepares interactive questions and workflow services for agent requests.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化交互工具",
                help = "准备交互工具功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化互動工具",
                help = "準備互動工具功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les outils interactifs",
                help = "Prépare les outils interactifs et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar las herramientas interactivas",
                help = "Prepara las herramientas interactivas y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar as ferramentas interativas",
                help = "Prepara as ferramentas interativas e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die Interaktionswerkzeuge initialisieren",
                help = "Bereitet die Interaktionswerkzeuge vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "対話ツールを初期化",
                help = "必要なホストサービスに接続し、対話ツールを利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "대화형 도구 초기화",
                help = "필요한 호스트 서비스에 연결하고 대화형 도구 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "इंटरैक्टिव टूल प्रारंभ करें",
                help = "“इंटरैक्टिव टूल” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة الأدوات التفاعلية",
                help = "يُعِدّ الأدوات التفاعلية ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(&self, _ctx: InitContext, host: Arc<dyn HostClient>) -> SdkResult<InitOutcome> {
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("interaction plugin host already initialized"))?;
        Ok(InitOutcome::ack(agena_plugin_host::sdk::Plugin::manifest(
            self,
        )))
    }

    #[tool(
        tags(interactive),
        summary = "Ask the user for short structured input.",
        help = "Use for a decision that belongs to the user: a preference, an ambiguous requirement, authorization for a specific dangerous action, or whether to squash a concrete commit range before an authorized push. Show the target, consequences, and distinct options including a safe decline/defer choice. For a written answer, include an option with custom: true; that option may be the only choice. Reuse authorization already given for the same action and scope. If a sensible default exists within that authorization or you can verify the answer yourself, proceed. Ask all necessary questions together through this tool, never by ending the turn with a plain-text question. A timeout, cancellation, or empty answer is not approval; continue only independent, already-authorized work. Do not ask a generic 'should I proceed?' or seek plan approval here; use plan.review for plan approval.",
        translations(
            locale(
                "zh-CN",
                summary = "向用户询问简短、结构化的问题。",
                help = "仅在决定确实属于用户时提问，例如偏好、含糊需求、某项具体高风险操作的授权，或在已获准推送前是否压缩明确的提交范围。说明目标和后果，列出清楚不同的选项，并提供安全的拒绝或暂缓选项。需要用户填写内容时，在 options 中提供 custom: true 的选项；它可以是唯一选项，不需要占位的固定选项。同一操作和范围已获授权时沿用该授权。若授权范围内有合理默认值，或你能自行核实答案，就直接继续。需要询问的内容应一次通过此工具提出，不要在普通回复结尾只留一个问题。超时、取消或空回答都不代表批准；只能继续处理独立且已获授权的工作。不要泛泛询问“要继续吗”，也不要在此征求计划批准；计划批准请使用 plan.review。"
            ),
            locale(
                "zh-TW",
                summary = "向使用者提出簡短、結構化的問題。",
                help = "只有決定確實屬於使用者時才提問，例如偏好、模糊需求、特定高風險操作的授權，或在已獲准推送前是否壓縮明確的提交範圍。說清楚目標與後果，列出彼此明確不同的選項，並提供安全的拒絕或暫緩選項。同一操作與範圍已獲授權時沿用該授權。若授權範圍內有合理預設值，或你能自行核實答案，就直接繼續。所有必要問題一次透過此工具提出，不要只在一般回覆結尾留下問題。逾時、取消或空白回答都不代表同意；只能繼續處理獨立且已獲授權的工作。不要籠統詢問「要繼續嗎」，也不要在此徵求計畫核准；計畫核准請使用 plan.review。"
            ),
            locale(
                "ja-JP",
                summary = "ユーザーに短く構造化された質問をします。",
                help = "ユーザー自身が決めるべきこと（好み、曖昧な要件、特定の危険な操作の許可、許可済みの push 前に明確なコミット範囲を squash するかどうか）に使います。対象と結果を示し、安全に断る・保留する選択肢を含む、意味の異なる選択肢を提示してください。同じ操作と範囲について得た許可は再利用します。その許可の範囲内で妥当な既定値がある場合や、自分で答えを確認できる場合は進めてください。必要な質問はまとめてこのツールで行い、通常の返信を質問だけで終えないでください。タイムアウト、キャンセル、空の回答は許可ではありません。独立していて既に許可された作業だけ続けてください。漠然と「進めてもよいですか」と聞いたり、ここで計画の承認を求めたりしないでください。計画の承認には plan.review を使います。"
            ),
            locale(
                "ko-KR",
                summary = "사용자에게 짧고 구조화된 질문을 합니다.",
                help = "선호, 모호한 요구사항, 특정 위험 작업의 승인, 승인된 푸시 전에 명확한 커밋 범위를 스쿼시할지처럼 사용자가 결정해야 하는 일에 사용하세요. 대상과 결과를 설명하고, 서로 구분되는 선택지와 안전한 거절·보류 선택지를 제시하세요. 같은 작업과 범위에 이미 받은 승인은 그대로 활용하세요. 승인 범위 안에 합리적인 기본값이 있거나 직접 답을 확인할 수 있으면 진행하세요. 필요한 질문은 한 번에 이 도구로 묻고, 일반 답변을 질문만 남긴 채 끝내지 마세요. 시간 초과, 취소, 빈 답변은 승인이 아닙니다. 독립적이며 이미 승인된 작업만 계속하세요. 막연히 “진행할까요?”라고 묻거나 여기서 계획 승인을 요청하지 마세요. 계획 승인은 plan.review를 사용하세요."
            ),
            locale(
                "fr-FR",
                summary = "Poser à l’utilisateur une question courte et structurée.",
                help = "À utiliser pour une décision qui revient à l’utilisateur : préférence, exigence ambiguë, autorisation d’une action risquée précise ou choix de squash d’une plage de commits définie avant un push déjà autorisé. Présentez la cible, les conséquences et des options réellement distinctes, dont un refus ou un report sans risque. Réutilisez l’autorisation déjà donnée pour la même action et le même périmètre. Si une valeur par défaut raisonnable respecte cette autorisation, ou si vous pouvez vérifier la réponse vous-même, poursuivez. Regroupez toutes les questions nécessaires dans cet outil ; ne terminez jamais un tour par une simple question en texte. Un délai dépassé, une annulation ou une réponse vide ne vaut pas autorisation ; ne poursuivez que les travaux indépendants déjà autorisés. Ne demandez pas vaguement « dois-je continuer ? » et ne sollicitez pas ici l’approbation d’un plan : utilisez plan.review pour cela."
            ),
            locale(
                "de-DE",
                summary = "Dem Nutzer eine kurze, strukturierte Frage stellen.",
                help = "Verwenden Sie das Tool für Entscheidungen, die dem Nutzer zustehen: Präferenzen, unklare Anforderungen, die Freigabe einer konkreten riskanten Aktion oder die Frage, ob ein klar abgegrenzter Commit-Bereich vor einem bereits freigegebenen Push zusammengeführt werden soll. Nennen Sie Ziel und Folgen und bieten Sie klar unterschiedliche Optionen einschließlich sicherer Ablehnung oder Zurückstellung an. Eine Freigabe für dieselbe Aktion und denselben Umfang gilt weiterhin. Gibt es innerhalb dieser Freigabe einen sinnvollen Standardwert oder können Sie die Antwort selbst prüfen, fahren Sie fort. Stellen Sie alle nötigen Fragen gemeinsam mit diesem Tool; beenden Sie die Antwort nicht mit einer unstrukturierten Textfrage. Zeitüberschreitung, Abbruch oder eine leere Antwort sind keine Zustimmung. Setzen Sie nur unabhängige, bereits freigegebene Arbeiten fort. Fragen Sie nicht pauschal „Soll ich fortfahren?“ und holen Sie hier keine Planfreigabe ein; dafür ist plan.review vorgesehen."
            ),
            locale(
                "es-ES",
                summary = "Haz al usuario una pregunta breve y estructurada.",
                help = "Úsalo para decisiones que corresponden al usuario: una preferencia, un requisito ambiguo, la autorización de una acción peligrosa concreta o si se debe agrupar un intervalo de commits definido antes de un push ya autorizado. Expón el objetivo y las consecuencias, con opciones claramente distintas e incluyendo rechazar o aplazar de forma segura. Reutiliza la autorización existente para la misma acción y el mismo alcance. Si hay un valor predeterminado razonable dentro de esa autorización o puedes comprobar la respuesta, continúa. Reúne todas las preguntas necesarias en esta herramienta; no termines el turno con una pregunta en texto libre. Un tiempo agotado, una cancelación o una respuesta vacía no son aprobación; continúa solo con trabajo independiente ya autorizado. No preguntes de forma genérica «¿sigo?» ni solicites aquí la aprobación de un plan; para eso usa plan.review."
            ),
            locale(
                "hi-IN",
                summary = "उपयोगकर्ता से छोटा, संरचित प्रश्न पूछें।",
                help = "इसका उपयोग उन्हीं फैसलों के लिए करें जो उपयोगकर्ता के हैं—जैसे पसंद, अस्पष्ट आवश्यकता, किसी खास जोखिमपूर्ण कार्रवाई की अनुमति, या पहले से स्वीकृत पुश से पहले निश्चित commit सीमा को squash करना है या नहीं। लक्ष्य और परिणाम बताएँ; अलग-अलग विकल्प दें, जिनमें सुरक्षित रूप से मना करने या टालने का विकल्प भी हो। उसी कार्रवाई और दायरे के लिए पहले मिली अनुमति का फिर उपयोग करें। उस अनुमति के भीतर उचित डिफ़ॉल्ट हो या आप उत्तर खुद जाँच सकें तो आगे बढ़ें। सभी ज़रूरी प्रश्न एक साथ इसी टूल से पूछें; सामान्य उत्तर के अंत में केवल सवाल न छोड़ें। समय-सीमा समाप्त होना, रद्द होना या खाली जवाब मिलना अनुमति नहीं है; केवल स्वतंत्र और पहले से स्वीकृत काम जारी रखें। सामान्य रूप से “क्या मैं आगे बढ़ूँ?” न पूछें और यहाँ योजना की मंज़ूरी न लें; उसके लिए plan.review का उपयोग करें।"
            ),
            locale(
                "ar-SA",
                summary = "اطرح على المستخدم سؤالًا موجزًا ومنظمًا.",
                help = "استخدمها لقرار يخص المستخدم: تفضيل، أو متطلب ملتبس، أو إذن بإجراء خطر محدد، أو اختيار دمج نطاق واضح من الالتزامات قبل دفع سبق أن أُذن به. وضّح الهدف والنتائج وقدّم خيارات مختلفة، بينها الرفض أو التأجيل بأمان. أعد استخدام الإذن الممنوح للإجراء والنطاق نفسيهما. إذا وُجد خيار افتراضي معقول ضمن ذلك الإذن أو أمكنك التحقق من الإجابة بنفسك، فتابع. اجمع كل الأسئلة اللازمة في هذه الأداة، ولا تنه الرد بسؤال نصي عادي. انتهاء المهلة أو الإلغاء أو الإجابة الفارغة لا تعني الموافقة؛ تابع فقط العمل المستقل المأذون به مسبقًا. لا تسأل سؤالًا عامًا مثل «هل أتابع؟» ولا تطلب اعتماد الخطة هنا؛ استخدم plan.review لاعتماد الخطط."
            ),
            locale(
                "pt-BR",
                summary = "Faça ao usuário uma pergunta curta e estruturada.",
                help = "Use para decisões que cabem ao usuário: uma preferência, um requisito ambíguo, autorização para uma ação perigosa específica ou se um intervalo definido de commits deve ser consolidado antes de um push já autorizado. Explique o alvo e as consequências e ofereça opções distintas, incluindo recusar ou adiar com segurança. Reaproveite a autorização dada para a mesma ação e o mesmo escopo. Se houver um padrão razoável dentro dessa autorização ou você puder verificar a resposta, prossiga. Reúna todas as perguntas necessárias nesta ferramenta; não encerre o turno com uma pergunta em texto livre. Tempo esgotado, cancelamento ou resposta vazia não são aprovação; continue apenas o trabalho independente já autorizado. Não pergunte genericamente “devo continuar?” nem peça aprovação de plano aqui; para isso, use plan.review."
            )
        )
    )]
    async fn ask(&self, input: &AskUserToolInput) -> SdkResult<ToolInvokeOutput> {
        let host = self
            .host
            .get()
            .ok_or_else(|| PluginError::internal("interaction plugin invoked before init"))?;
        invoke_ask_user(host.as_ref(), input).await
    }

    #[tool(
        tags(interactive),
        summary = "Show a non-blocking Markdown notification to the user.",
        translations(
            locale("zh-CN", summary = "向用户显示一条不会阻塞操作的 Markdown 通知。"),
            locale("zh-TW", summary = "向使用者顯示一則不會阻塞操作的 Markdown 通知。"),
            locale(
                "ja-JP",
                summary = "処理を止めずに Markdown 通知をユーザーへ表示します。"
            ),
            locale(
                "ko-KR",
                summary = "작업을 막지 않는 Markdown 알림을 사용자에게 표시합니다."
            ),
            locale(
                "fr-FR",
                summary = "Afficher une notification Markdown sans bloquer l’utilisateur."
            ),
            locale(
                "de-DE",
                summary = "Dem Nutzer eine nicht blockierende Markdown-Benachrichtigung anzeigen."
            ),
            locale(
                "es-ES",
                summary = "Muestra al usuario una notificación Markdown sin bloquear el trabajo."
            ),
            locale(
                "hi-IN",
                summary = "उपयोगकर्ता को ऐसी Markdown सूचना दिखाएँ जो काम न रोके।"
            ),
            locale("ar-SA", summary = "اعرض للمستخدم إشعار Markdown دون إيقاف العمل."),
            locale(
                "pt-BR",
                summary = "Mostre uma notificação Markdown sem bloquear o trabalho do usuário."
            )
        )
    )]
    fn notify(&self, input: &InteractionNotifyToolInput) -> SdkResult<ToolInvokeOutput> {
        let input = InteractionNotifyToolInput::parse_input(
            serde_json::to_value(input)
                .map_err(|err| agena_plugin_host::sdk::PluginError::invalid_params_error(&err))?,
        )?;
        let level = input.level.as_str();
        let title = if input.title.is_empty() {
            match input.level {
                agena_domain::InteractionNotificationLevel::Info => "Notice",
                agena_domain::InteractionNotificationLevel::Success => "Completed",
                agena_domain::InteractionNotificationLevel::Warning => "Attention",
                agena_domain::InteractionNotificationLevel::Error => "Error",
            }
            .to_string()
        } else {
            input.title
        };
        Ok(ToolInvokeOutput::from_parts(
            title.clone(),
            format!("{level} notification"),
            input.body_markdown.clone(),
            Some(serde_json::json!({
                "title": title,
                "body_markdown": input.body_markdown,
                "level": level,
            })),
            std::collections::BTreeMap::from([
                ("agena.effect".to_string(), "notification".to_string()),
                ("agena.notification.level".to_string(), level.to_string()),
            ]),
            Vec::new(),
        ))
    }
}

impl Default for InteractionPlugin {
    fn default() -> Self {
        Self::new()
    }
}
