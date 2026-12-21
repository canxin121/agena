//! Thin tool adapter for Agena's native built-in Agent Teams.
//!
//! Team state, shared task board persistence, dependency tracking, mailbox
//! delivery, and teammate supervision belong to `SessionManager`.
use agena_plugin_host::sdk::host_api::{
    AgentTeamAssignRequest, AgentTeamBroadcastRequest, AgentTeamCreateRequest,
    AgentTeamMessageRequest, AgentTeamOperation, AgentTeamShutdownRequest, AgentTeamSpawnRequest,
    AgentTeamStatusRequest, AgentTeamTaskClaimRequest, AgentTeamTaskCreateRequest,
    AgentTeamTaskUpdateRequest, AgentTeamWorktreeDiffRequest, AgentTeamWorktreeDiscardRequest,
    AgentTeamWorktreeIntegrateRequest, AgentWaitRequest, HostClient,
};
use agena_plugin_host::sdk::{InitContext, InitOutcome, PluginError, Result, ToolInvokeOutput};
use std::sync::{Arc, OnceLock};

/// Canonical plugin ID for the bundled Agent Teams plugin (`agena.team`).
pub const TEAM_PLUGIN_ID: &str = "agena.team";

/// Built-in plugin exposing multi-agent team coordination, shared task board,
/// and teammate mailbox tools.
pub struct TeamPlugin {
    host: OnceLock<Arc<dyn HostClient>>,
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "team",
    version = env!("CARGO_PKG_VERSION"),
    display_name = "Agent Teams",
    icon = agena_plugin_support::icons::team(),
    authors = ["canxin121"],
    help = "Use for large multi-workstream tasks requiring multiple specialized teammates collaborating on a durable shared task board with task dependencies, teammate spawning, direct/broadcast messaging, and controlled shutdown. Prefer agena.agent for lightweight single-subagent delegation, or agena.plan for a single-agent phased plan.",
    tags(agena_plugin_host::sdk::ToolTag::Agent, agena_plugin_host::sdk::ToolTag::Interactive),
    summary = "Coordinate multi-agent teams with a shared task board, task dependencies, teammate spawning, and team messaging.",
    translations(
        locale(
            "zh-CN",
            summary = "协调多智能体团队协作，提供共享任务看板、任务依赖跟踪、队友拉起与团队消息通信。",
            help = "适用于需要多名分工队友围绕持久化共享任务看板协作的大型并行任务，支持依赖管理、拉起队友、点对点/广播消息与受控关闭。轻量单子代理委派请用 agena.agent，单代理分阶段计划请用 agena.plan。"
        ),
        locale("zh-TW", summary = "內建多智能體團隊協作與共享任務看板。"),
        locale("ja-JP", summary = "組み込みマルチエージェントチーム協調と共有タスクボード。"),
        locale("ko-KR", summary = "내장 멀티 에이전트 팀 협업 및 공유 작업 보드."),
        locale("fr-FR", summary = "Coordination native d'équipes d'agents et tableau de tâches partagé."),
        locale("de-DE", summary = "Native Multi-Agenten-Teamkoordination und gemeinsames Aufgabenboard."),
        locale("es-ES", summary = "Coordinación nativa de equipos de agentes y tablero de tareas compartido."),
        locale("hi-IN", summary = "अंतर्निहित मल्टी-एजेंट टीम समन्वय और साझा कार्य बोर्ड।"),
        locale("ar-SA", summary = "تنسيق فرق الوكلاء المدمج ولوحة المهام المشتركة."),
        locale("pt-BR", summary = "Coordenação nativa de equipes de agentes e quadro de tarefas compartilhado.")
    )
)]
impl TeamPlugin {
    /// Creates a new `TeamPlugin` instance.
    pub fn new() -> Self {
        Self {
            host: OnceLock::new(),
        }
    }

    fn host(&self) -> Result<&Arc<dyn HostClient>> {
        self.host
            .get()
            .ok_or_else(|| PluginError::internal("team plugin is not initialized"))
    }

    async fn run_op(&self, op: AgentTeamOperation) -> Result<ToolInvokeOutput> {
        let value = self.host()?.team_operation(op).await?;
        Ok(crate::reply::value_reply(value))
    }

    #[hook(
        init,
        summary = "Initialize agent teams",
        help = "Binds the host APIs used for native agent team coordination and the shared task board.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化智能体团队",
                help = "连接原生智能体团队协作与共享任务看板所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化智能體團隊",
                help = "連接原生智能體團隊協作與共享任務看板所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les équipes d'agents",
                help = "Connecte les services hôtes nécessaires à la coordination d'équipe et au tableau de tâches partagé."
            ),
            locale(
                "es-ES",
                summary = "Inicializar equipos de agentes",
                help = "Conecta los servicios del host necesarios para la coordinación de equipos y el tablero de tareas compartido."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar equipes de agentes",
                help = "Conecta os serviços do host necessários para a coordenação de equipes e o quadro de tarefas compartilhado."
            ),
            locale(
                "de-DE",
                summary = "Agententeams initialisieren",
                help = "Verbindet die Host-Dienste für die Teamkoordination und das gemeinsame Aufgabenboard."
            ),
            locale(
                "ja-JP",
                summary = "エージェントチームを初期化",
                help = "ネイティブチーム協調と共有タスクボードに必要なホストサービスへ接続します。"
            ),
            locale(
                "ko-KR",
                summary = "에이전트 팀 초기화",
                help = "네이티브 팀 협업 및 공유 작업 보드에 필요한 호스트 서비스에 연결합니다."
            ),
            locale(
                "hi-IN",
                summary = "एजेंट टीम प्रारंभ करें",
                help = "टीम समन्वय और साझा कार्य बोर्ड के लिए आवश्यक होस्ट सेवाओं से जुड़ता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة فرق الوكلاء",
                help = "يربط خدمات المضيف اللازمة لتنسيق الفرق ولوحة المهام المشتركة."
            )
        )
    )]
    async fn init(&self, _ctx: InitContext, host: Arc<dyn HostClient>) -> Result<InitOutcome> {
        self.host
            .set(host)
            .map_err(|_| PluginError::internal("team plugin already initialized"))?;
        Ok(InitOutcome::ack(agena_plugin_host::sdk::Plugin::manifest(
            self,
        )))
    }

    #[tool(
        tags(agent),
        summary = "Create or reconfigure an Agent Team in this lead session with a shared mission goal and optional initial tasks.",
        translations(
            locale(
                "zh-CN",
                summary = "在当前主会话创建或更新智能体团队，可设置团队目标与初始共享任务。"
            ),
            locale("zh-TW", summary = "在目前主會話建立或更新智能體團隊與初始任務。"),
            locale(
                "ja-JP",
                summary = "このリードセッションでエージェントチームと初期タスクを作成・更新します。"
            ),
            locale(
                "ko-KR",
                summary = "현재 리드 세션에서 에이전트 팀과 초기 작업을 생성하거나 업데이트합니다."
            ),
            locale(
                "fr-FR",
                summary = "Créer ou reconfigurer une équipe d'agents et ses tâches initiales."
            ),
            locale(
                "de-DE",
                summary = "Ein Agententeam mit Ziel und optionalen Startaufgaben erstellen."
            ),
            locale(
                "es-ES",
                summary = "Crea o reconfigura un equipo de agentes y sus tareas iniciales."
            ),
            locale(
                "hi-IN",
                summary = "इस लीड सत्र में एजेंट टीम और प्रारंभिक कार्य बनाएँ या अपडेट करें।"
            ),
            locale("ar-SA", summary = "أنشئ أو أعد تهيئة فريق وكلاء مع هدف ومهام أولية."),
            locale(
                "pt-BR",
                summary = "Crie ou reconfigure uma equipe de agentes e suas tarefas iniciais."
            )
        )
    )]
    async fn create(&self, input: &AgentTeamCreateRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Create(input.clone())).await
    }

    #[tool(
        tags(agent, read_only),
        summary = "Inspect the current Agent Team snapshot: active members, live execution states, task counts, and the shared task board with dependency readiness.",
        translations(
            locale(
                "zh-CN",
                summary = "查看当前团队快照：成员列表、实时运行状态、任务统计及共享任务看板。"
            ),
            locale("zh-TW", summary = "檢視目前團隊快照、成員狀態與共享任務看板。"),
            locale(
                "ja-JP",
                summary = "チームのメンバー状態、タスク数、共有タスクボードを確認します。"
            ),
            locale(
                "ko-KR",
                summary = "팀 멤버 상태, 작업 집계 및 공유 작업 보드를 조회합니다."
            ),
            locale(
                "fr-FR",
                summary = "Consulter l'état de l'équipe, des membres et du tableau de tâches."
            ),
            locale(
                "de-DE",
                summary = "Teamstatus, Mitglieder und gemeinsames Aufgabenboard abrufen."
            ),
            locale(
                "es-ES",
                summary = "Consulta el estado del equipo, sus miembros y el tablero de tareas."
            ),
            locale(
                "hi-IN",
                summary = "वर्तमान टीम के सदस्यों, स्थिति और साझा कार्य बोर्ड का अवलोकन करें।"
            ),
            locale(
                "ar-SA",
                summary = "اعرض حالة الفريق الحالية والأعضاء ولوحة المهام المشتركة."
            ),
            locale(
                "pt-BR",
                summary = "Consulte o estado da equipe, dos membros e do quadro de tarefas."
            )
        )
    )]
    async fn status(&self, input: &AgentTeamStatusRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Status(input.clone())).await
    }

    #[tool(
        tags(agent),
        summary = "Spawn a named teammate in the active Agent Team using a role profile, optional specialty, auto-claim, or Git worktree isolation.",
        help = "Spawn a named teammate in the active Agent Team using a subagent role profile (explore, worker, reviewer, or custom). Optionally specify a specialty, auto-claim a ready task on launch, or set isolation to \"worktree\" for an isolated Git worktree.",
        translations(
            locale(
                "zh-CN",
                summary = "在当前团队中拉起命名队友（可选 explore/worker/reviewer 等角色与专长），支持自动认领就绪任务与 isolation=\"worktree\" 独立工作副本隔离。"
            ),
            locale(
                "zh-TW",
                summary = "在團隊中拉起命名隊友，可指定角色、專長與自動認領任務。"
            ),
            locale(
                "ja-JP",
                summary = "チームに名前付きメンバーを起動し、ロール・専門領域・担当タスクを指定します。"
            ),
            locale(
                "ko-KR",
                summary = "역할 프로필과 전문 분야로 팀원을 시작하고 준비된 작업을 자동 할당합니다."
            ),
            locale(
                "fr-FR",
                summary = "Lancer un coéquipier nommé avec son profil, sa spécialité et une tâche optionnelle."
            ),
            locale(
                "de-DE",
                summary = "Einen benannten Teamkollegen mit Profil, Spezialisierung und optionaler Aufgabe starten."
            ),
            locale(
                "es-ES",
                summary = "Inicia un compañero con nombre, perfil, especialidad y tarea opcional."
            ),
            locale(
                "hi-IN",
                summary = "रोल प्रोफ़ाइल, विशेषज्ञता और वैकल्पिक कार्य के साथ नामित टीम सदस्य शुरू करें।"
            ),
            locale(
                "ar-SA",
                summary = "شغّل زميلاً باسم وملف دور وتخصص ومهمة اختيارية داخل الفريق."
            ),
            locale(
                "pt-BR",
                summary = "Inicie um colega nomeado com perfil, especialidade e tarefa opcional."
            )
        )
    )]
    async fn spawn(&self, input: &AgentTeamSpawnRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Spawn(input.clone())).await
    }

    #[tool(
        tags(agent),
        summary = "Assign or reassign a shared team task to a teammate (or lead) and optionally wake an idle teammate with the task details.",
        translations(
            locale(
                "zh-CN",
                summary = "将共享任务指派或转派给指定队友（或 lead），默认可自动唤醒空闲队友。"
            ),
            locale("zh-TW", summary = "將共享任務指派給指定隊友並可自動喚醒。"),
            locale(
                "ja-JP",
                summary = "共有タスクをメンバーへ割り当て、待機中なら再開します。"
            ),
            locale(
                "ko-KR",
                summary = "공유 작업을 팀원에게 배정하고 유휴 상태이면 깨웁니다."
            ),
            locale(
                "fr-FR",
                summary = "Assigner une tâche partagée à un coéquipier et le réveiller si nécessaire."
            ),
            locale(
                "de-DE",
                summary = "Eine Aufgabe einem Teamkollegen zuweisen und ihn bei Bedarf wecken."
            ),
            locale(
                "es-ES",
                summary = "Asigna una tarea compartida a un compañero y lo despierta si está inactivo."
            ),
            locale(
                "hi-IN",
                summary = "साझा कार्य किसी टीम सदस्य को सौंपें और आवश्यकता होने पर उसे जगाएँ।"
            ),
            locale("ar-SA", summary = "عيّن مهمة مشتركة لزميل وأيقظه عند الحاجة."),
            locale(
                "pt-BR",
                summary = "Atribua uma tarefa compartilhada a um colega e acorde-o se estiver ocioso."
            )
        )
    )]
    async fn assign(&self, input: &AgentTeamAssignRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Assign(input.clone())).await
    }

    #[tool(
        tags(agent),
        summary = "Add one task or a batch of tasks with optional `blocked_by` dependencies to the shared team task board.",
        translations(
            locale(
                "zh-CN",
                summary = "向共享任务看板添加单个或批量任务，支持声明前置依赖关系。"
            ),
            locale("zh-TW", summary = "向共享任務看板新增單個或批次任務與依賴。"),
            locale(
                "ja-JP",
                summary = "共有タスクボードに単一または複数のタスクと依存関係を追加します。"
            ),
            locale(
                "ko-KR",
                summary = "공유 작업 보드에 의존성을 포함한 단일 또는 일괄 작업을 추가합니다."
            ),
            locale(
                "fr-FR",
                summary = "Ajouter une ou plusieurs tâches avec dépendances au tableau partagé."
            ),
            locale(
                "de-DE",
                summary = "Eine oder mehrere Aufgaben mit Abhängigkeiten zum Aufgabenboard hinzufügen."
            ),
            locale(
                "es-ES",
                summary = "Añade una o varias tareas con dependencias al tablero compartido."
            ),
            locale(
                "hi-IN",
                summary = "साझा कार्य बोर्ड में निर्भरताओं के साथ एक या अधिक कार्य जोड़ें।"
            ),
            locale(
                "ar-SA",
                summary = "أضف مهمة واحدة أو دفعة مهام مع تبعياتها إلى اللوحة المشتركة."
            ),
            locale(
                "pt-BR",
                summary = "Adicione uma ou mais tarefas com dependências ao quadro compartilhado."
            )
        )
    )]
    async fn task_create(&self, input: &AgentTeamTaskCreateRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::TaskCreate(input.clone()))
            .await
    }

    #[tool(
        tags(agent),
        summary = "Atomically claim a ready shared task (by `task_id`, or omit `task_id` to claim the next ready unassigned task) and mark it `in_progress`.",
        translations(
            locale(
                "zh-CN",
                summary = "原子认领一个就绪任务（可指定 task_id，省略时自动认领下一个就绪任务）并标记为进行中。"
            ),
            locale("zh-TW", summary = "原子認領一個就緒任務並標記為進行中。"),
            locale(
                "ja-JP",
                summary = "準備完了の共有タスクを排他的に取得して進行中にします。"
            ),
            locale(
                "ko-KR",
                summary = "준비된 공유 작업을 원자적으로 수락하여 진행 중으로 표시합니다."
            ),
            locale(
                "fr-FR",
                summary = "Revendiquer atomiquement une tâche prête et la passer en cours."
            ),
            locale(
                "de-DE",
                summary = "Eine bereite Aufgabe atomar übernehmen und als laufend markieren."
            ),
            locale(
                "es-ES",
                summary = "Reclama atómicamente una tarea lista y la marca en progreso."
            ),
            locale(
                "hi-IN",
                summary = "तैयार साझा कार्य को परमाण्विक रूप से लें और प्रगति पर चिह्नित करें।"
            ),
            locale("ar-SA", summary = "احجز مهمة جاهزة ذرياً وعيّن حالتها قيد التنفيذ."),
            locale(
                "pt-BR",
                summary = "Assuma atomicamente uma tarefa pronta e marque-a como em andamento."
            )
        )
    )]
    async fn task_claim(&self, input: &AgentTeamTaskClaimRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::TaskClaim(input.clone()))
            .await
    }

    #[tool(
        tags(agent),
        summary = "Update a shared team task's status, owner, dependencies, or result_summary; auto-reports newly unblocked tasks and notifies the lead.",
        help = "Update a shared team task's status (`pending`, `in_progress`, `completed`, `blocked`, `cancelled`), owner, dependencies, or `result_summary`. Automatically reports newly unblocked tasks and notifies the team lead on completion or block.",
        translations(
            locale(
                "zh-CN",
                summary = "更新共享任务的状态、负责人、依赖或结果摘要；完成/阻塞时自动汇报新解锁任务并通知团队负责人。"
            ),
            locale(
                "zh-TW",
                summary = "更新共享任務狀態、負責人、依賴或摘要，完成時通知負責人。"
            ),
            locale(
                "ja-JP",
                summary = "共有タスクの状態・担当者・依存関係・結果要約を更新し、解除されたタスクを返します。"
            ),
            locale(
                "ko-KR",
                summary = "공유 작업의 상태, 담당자, 의존성, 결과 요약을 업데이트하고 해제된 작업을 알립니다."
            ),
            locale(
                "fr-FR",
                summary = "Mettre à jour le statut, le responsable, les dépendances ou le résumé d'une tâche."
            ),
            locale(
                "de-DE",
                summary = "Status, Zuständigkeit, Abhängigkeiten oder Zusammenfassung einer Aufgabe aktualisieren."
            ),
            locale(
                "es-ES",
                summary = "Actualiza el estado, propietario, dependencias o resumen de una tarea."
            ),
            locale(
                "hi-IN",
                summary = "साझा कार्य की स्थिति, स्वामी, निर्भरता या परिणाम सारांश अपडेट करें।"
            ),
            locale(
                "ar-SA",
                summary = "حدّث حالة المهمة أو مالكها أو تبعياتها أو ملخص نتيجتها."
            ),
            locale(
                "pt-BR",
                summary = "Atualize status, responsável, dependências ou resumo de uma tarefa."
            )
        )
    )]
    async fn task_update(&self, input: &AgentTeamTaskUpdateRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::TaskUpdate(input.clone()))
            .await
    }

    #[tool(
        tags(agent),
        summary = "Send a direct message to a teammate or to `lead`. When called by the lead with `wake: true`, wakes an idle teammate immediately.",
        translations(
            locale(
                "zh-CN",
                summary = "向指定队友或 lead 发送私信；团队负责人设置 wake=true 时可立即唤醒空闲队友。"
            ),
            locale("zh-TW", summary = "向指定隊友或 lead 發送私訊，可選擇立即喚醒。"),
            locale(
                "ja-JP",
                summary = "メンバーまたは lead に直接メッセージを送信します。"
            ),
            locale("ko-KR", summary = "특정 팀원이나 lead에게 직접 메시지를 보냅니다."),
            locale(
                "fr-FR",
                summary = "Envoyer un message direct à un coéquipier ou au responsable (`lead`)."
            ),
            locale(
                "de-DE",
                summary = "Eine Direktnachricht an einen Teamkollegen oder `lead` senden."
            ),
            locale(
                "es-ES",
                summary = "Envía un mensaje directo a un compañero o al líder (`lead`)."
            ),
            locale("hi-IN", summary = "किसी टीम सदस्य या `lead` को सीधा संदेश भेजें।"),
            locale(
                "ar-SA",
                summary = "أرسل رسالة مباشرة إلى زميل أو إلى القائد (`lead`)."
            ),
            locale(
                "pt-BR",
                summary = "Envie uma mensagem direta a um colega ou ao líder (`lead`)."
            )
        )
    )]
    async fn message(&self, input: &AgentTeamMessageRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Message(input.clone()))
            .await
    }

    #[tool(
        tags(agent),
        summary = "Broadcast a message to all other teammates in the current team (and optionally the lead). Use sparingly for team-wide announcements or blockers.",
        translations(
            locale(
                "zh-CN",
                summary = "向团队内所有其他成员广播消息（队友广播默认同时抄送 lead），适用于全局同步或阻塞通告。"
            ),
            locale("zh-TW", summary = "向團隊內所有其他成員廣播訊息。"),
            locale(
                "ja-JP",
                summary = "チーム内の他の全メンバーへメッセージをブロードキャストします。"
            ),
            locale(
                "ko-KR",
                summary = "팀의 다른 모든 구성원에게 메시지를 브로드캐스트합니다."
            ),
            locale(
                "fr-FR",
                summary = "Diffuser un message à tous les autres membres de l'équipe."
            ),
            locale(
                "de-DE",
                summary = "Eine Nachricht an alle anderen Teammitglieder senden."
            ),
            locale(
                "es-ES",
                summary = "Difunde un mensaje a todos los demás miembros del equipo."
            ),
            locale("hi-IN", summary = "टीम के अन्य सभी सदस्यों को संदेश प्रसारित करें।"),
            locale("ar-SA", summary = "بثّ رسالة إلى جميع أعضاء الفريق الآخرين."),
            locale(
                "pt-BR",
                summary = "Envie uma mensagem em broadcast para todos os outros membros da equipe."
            )
        )
    )]
    async fn broadcast(&self, input: &AgentTeamBroadcastRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Broadcast(input.clone()))
            .await
    }

    #[tool(
        tags(agent),
        summary = "Wait on your mailbox for incoming team messages, task completion notices, new user input, or timeout without polling.",
        translations(
            locale(
                "zh-CN",
                summary = "在当前邮箱等待队友消息、任务完成通知、用户输入或超时，避免轮询。"
            ),
            locale("zh-TW", summary = "等待隊友訊息、任務通知、新輸入或逾時，避免輪詢。"),
            locale(
                "ja-JP",
                summary = "ポーリングせずにチームメッセージ、通知、入力、タイムアウトを待機します。"
            ),
            locale(
                "ko-KR",
                summary = "폴링 없이 팀 메시지, 작업 알림, 새 입력 또는 시간 초과를 기다립니다."
            ),
            locale(
                "fr-FR",
                summary = "Attendre des messages d'équipe, une saisie utilisateur ou le délai sans sondage."
            ),
            locale(
                "de-DE",
                summary = "Ohne Polling auf Teamnachrichten, Eingaben oder das Zeitlimit warten."
            ),
            locale(
                "es-ES",
                summary = "Espera mensajes del equipo, entrada del usuario o el tiempo límite sin sondear."
            ),
            locale(
                "hi-IN",
                summary = "बिना पोलिंग के टीम संदेश, सूचना, नए इनपुट या समय-सीमा की प्रतीक्षा करें।"
            ),
            locale(
                "ar-SA",
                summary = "انتظر رسائل الفريق أو الإشعارات أو إدخال المستخدم أو انتهاء المهلة دون استطلاع."
            ),
            locale(
                "pt-BR",
                summary = "Aguarde mensagens da equipe, nova entrada ou tempo limite sem polling."
            )
        )
    )]
    async fn wait(&self, input: &AgentWaitRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Wait(input.clone())).await
    }

    #[tool(
        tags(agent),
        summary = "Stop one teammate or all active teammates, and optionally disband the Agent Team while preserving completed task history.",
        translations(
            locale(
                "zh-CN",
                summary = "停止单个或全部活跃队友，可选解散团队并保留已完成任务记录。"
            ),
            locale("zh-TW", summary = "停止單個或全部隊友，並可選擇解散團隊。"),
            locale(
                "ja-JP",
                summary = "特定のメンバーまたは全メンバーを停止し、必要に応じてチームを解散します。"
            ),
            locale(
                "ko-KR",
                summary = "특정 또는 모든 활성 팀원을 중지하고 필요 시 팀을 해산합니다."
            ),
            locale(
                "fr-FR",
                summary = "Arrêter un ou tous les coéquipiers actifs et éventuellement dissoudre l'équipe."
            ),
            locale(
                "de-DE",
                summary = "Einen oder alle aktiven Teamkollegen stoppen und das Team optional auflösen."
            ),
            locale(
                "es-ES",
                summary = "Detiene a uno o todos los compañeros activos y opcionalmente disuelve el equipo."
            ),
            locale(
                "hi-IN",
                summary = "एक या सभी सक्रिय टीम सदस्यों को रोकें और वैकल्पिक रूप से टीम भंग करें।"
            ),
            locale(
                "ar-SA",
                summary = "أوقف زميلاً أو جميع الزملاء النشطين وحلّ الفريق اختيارياً."
            ),
            locale(
                "pt-BR",
                summary = "Pare um ou todos os colegas ativos e, opcionalmente, encerre a equipe."
            )
        )
    )]
    async fn shutdown(&self, input: &AgentTeamShutdownRequest) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::Shutdown(input.clone()))
            .await
    }

    #[tool(
        tags(agent, read_only),
        summary = "Inspect the unified Git diff and untracked files produced inside a teammate's isolated worktree before integrating or discarding it.",
        translations(
            locale(
                "zh-CN",
                summary = "查看队友独立 Git worktree 中的变更列表与统一 Diff，便于合并前审查。"
            ),
            locale("zh-TW", summary = "檢視隊友獨立 worktree 的變更清單與統一 Diff。"),
            locale(
                "ja-JP",
                summary = "メンバーの独立 worktree の差分と新規ファイルを確認します。"
            ),
            locale(
                "ko-KR",
                summary = "팀원의 격리된 worktree 변경 사항과 Diff를 검토합니다."
            ),
            locale(
                "fr-FR",
                summary = "Inspecter le diff Git et les nouveaux fichiers du worktree d'un coéquipier."
            ),
            locale(
                "de-DE",
                summary = "Git-Diff und neue Dateien im isolierten Worktree eines Teamkollegen prüfen."
            ),
            locale(
                "es-ES",
                summary = "Inspecciona el diff de Git y los archivos nuevos del worktree de un compañero."
            ),
            locale("hi-IN", summary = "टीम सदस्य के अलग वर्कट्री का Git diff और नई फ़ाइलें देखें।"),
            locale(
                "ar-SA",
                summary = "اعرض الفروقات والملفات الجديدة في نسخة العمل المعزولة للزميل."
            ),
            locale(
                "pt-BR",
                summary = "Inspecione o diff Git e os arquivos novos do worktree de um colega."
            )
        )
    )]
    async fn worktree_diff(
        &self,
        input: &AgentTeamWorktreeDiffRequest,
    ) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::WorktreeDiff(input.clone()))
            .await
    }

    #[tool(
        tags(agent, mutate),
        summary = "Check for conflicts (`check_only: true`) or safely integrate a teammate's isolated Git worktree changes into the lead workspace, optionally cleaning up the worktree afterward.",
        translations(
            locale(
                "zh-CN",
                summary = "预检冲突（check_only=true）或将队友独立 worktree 中的修改安全合并回主工作区，可选合并后自动清理。"
            ),
            locale(
                "zh-TW",
                summary = "預檢衝突或將隊友獨立 worktree 的修改合併回主工作區。"
            ),
            locale(
                "ja-JP",
                summary = "メンバーの worktree 変更の競合チェックまたはメインワークスペースへの統合を行います。"
            ),
            locale(
                "ko-KR",
                summary = "팀원 worktree 변경 사항의 충돌을 검사하거나 메인 작업 공간에 통합합니다."
            ),
            locale(
                "fr-FR",
                summary = "Vérifier les conflits ou intégrer les modifications du worktree d'un coéquipier."
            ),
            locale(
                "de-DE",
                summary = "Konflikte prüfen oder Änderungen aus dem Worktree eines Teamkollegen integrieren."
            ),
            locale(
                "es-ES",
                summary = "Comprueba conflictos o integra los cambios del worktree de un compañero."
            ),
            locale(
                "hi-IN",
                summary = "संघर्ष जांचें या टीम सदस्य के वर्कट्री बदलाव मुख्य कार्यक्षेत्र में मिलाएँ।"
            ),
            locale(
                "ar-SA",
                summary = "تحقق من التعارضات أو ادمج تغييرات نسخة العمل المعزولة للزميل في مساحة العمل."
            ),
            locale(
                "pt-BR",
                summary = "Verifique conflitos ou integre as alterações do worktree de um colega."
            )
        )
    )]
    async fn worktree_integrate(
        &self,
        input: &AgentTeamWorktreeIntegrateRequest,
    ) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::WorktreeIntegrate(input.clone()))
            .await
    }

    #[tool(
        tags(agent, mutate),
        summary = "Discard and clean up a teammate's retained Git worktree checkout without integrating its changes.",
        translations(
            locale(
                "zh-CN",
                summary = "丢弃并清理队友保留的独立 Git worktree，不合并其修改。"
            ),
            locale("zh-TW", summary = "丟棄並清理隊友保留的獨立 Git worktree。"),
            locale(
                "ja-JP",
                summary = "統合せずにメンバーの worktree を破棄・削除します。"
            ),
            locale(
                "ko-KR",
                summary = "변경 사항을 통합하지 않고 팀원의 worktree를 폐기 및 정리합니다."
            ),
            locale(
                "fr-FR",
                summary = "Supprimer le worktree Git conservé d'un coéquipier sans intégrer ses modifications."
            ),
            locale(
                "de-DE",
                summary = "Das isolierte Worktree eines Teamkollegen ohne Integration verwerfen und entfernen."
            ),
            locale(
                "es-ES",
                summary = "Descarta y limpia el worktree Git de un compañero sin integrar cambios."
            ),
            locale(
                "hi-IN",
                summary = "बदलाव मिलाए बिना टीम सदस्य का वर्कट्री त्यागें और साफ करें।"
            ),
            locale(
                "ar-SA",
                summary = "تجاهل ونظّف نسخة العمل المعزولة للزميل دون دمج تغييراتها."
            ),
            locale(
                "pt-BR",
                summary = "Descarte e limpe o worktree Git de um colega sem integrar alterações."
            )
        )
    )]
    async fn worktree_discard(
        &self,
        input: &AgentTeamWorktreeDiscardRequest,
    ) -> Result<ToolInvokeOutput> {
        self.run_op(AgentTeamOperation::WorktreeDiscard(input.clone()))
            .await
    }
}

impl Default for TeamPlugin {
    fn default() -> Self {
        Self::new()
    }
}
