//! `agena.fs` plugin: filesystem read/write/search tools.

mod document;

use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use agena_macros::ToolInput;
use agena_plugin_host::PluginError;
use agena_plugin_host::sdk::{
    Result as SdkResult, ToolInvokeContext, ToolInvokeOutput, ToolStreamSink,
};
use agena_runtime_contracts::part::{
    ApplyPatchToolInput, GlobToolInput, GrepToolInput, ReadMediaInput, ReadToolInput,
};
use agena_runtime_tools::tool::router;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FS_PLUGIN_ID: &str = "agena.fs";
const MAX_MUTATING_TEXT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STAT_HASH_BYTES: u64 = 64 * 1024 * 1024;

pub struct FsPlugin {
    permissions: agena_plugin_support::permissions::PluginPermissions,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("path", "expected_sha256"),
    non_empty("path"),
    non_empty_if_present("expected_sha256"),
    max_chars("content", 16777216)
)]
#[serde(deny_unknown_fields)]
struct WriteFileInput {
    /// File to create or replace.
    path: String,
    /// Base folder for a relative path. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// Complete UTF-8 contents to write.
    content: String,
    /// Create any missing parent directories.
    #[serde(default)]
    create_parents: bool,
    /// Required when replacing an existing file. Use the hash returned by
    /// `fs.stat` or a prior mutating result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("path", "expected_sha256"),
    non_empty("path"),
    min_chars("old", 1),
    non_empty_if_present("expected_sha256"),
    minimum("expected_occurrences", 1),
    max_chars("old", 16777216),
    max_chars("new", 16777216)
)]
#[serde(deny_unknown_fields)]
struct ReplaceFileInput {
    /// Existing UTF-8 file to edit.
    path: String,
    /// Base folder for a relative path. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// Exact text to match, including whitespace and line breaks.
    old: String,
    /// Replacement text. An empty value deletes the matched text.
    new: String,
    /// Number of matches expected in the current file. A mismatch stops the edit.
    #[serde(default = "default_expected_occurrences")]
    expected_occurrences: u32,
    /// Replace every match. Otherwise replace the first match after checking the count.
    #[serde(default)]
    replace_all: bool,
    /// Optional SHA-256 of the current file from fs.stat or an earlier result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<String>,
}

const fn default_expected_occurrences() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(
    trim("paths[]"),
    non_empty("paths[]"),
    min_items("paths", 1),
    max_items("paths", 64),
    minimum("max_total_bytes", 1),
    maximum("max_total_bytes", 1048576)
)]
#[serde(deny_unknown_fields)]
struct ReadManyInput {
    /// Files to read in order, using the same base folder.
    paths: Vec<String>,
    /// Base folder for a relative path. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// Combined byte budget for the file contents returned by this call.
    #[serde(default = "default_read_many_budget")]
    max_total_bytes: u32,
}

const fn default_read_many_budget() -> u32 {
    131_072
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema, ToolInput)]
#[input(trim("path"), non_empty("path"))]
#[serde(deny_unknown_fields)]
struct StatInput {
    /// File or directory whose metadata to inspect.
    path: String,
    /// Base folder for a relative path. Only global (Bot) sessions use it;
    /// a project session keeps resolving against its project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    /// Include a SHA-256 for regular files within the 64 MiB hash limit.
    #[serde(default = "default_true")]
    hash: bool,
}

const fn default_true() -> bool {
    true
}

pub fn new_plugin() -> FsPlugin {
    FsPlugin {
        permissions: Default::default(),
    }
}

#[agena_plugin_host::sdk::agena_plugin(
    namespace = "agena",
    name = "fs",
    version = env!("CARGO_PKG_VERSION"),
    mcp_exposure = exposed,
    display_name = "Files",
    icon = agena_plugin_support::icons::fs(),
    authors = ["canxin121"],
    help = "Use when reading, searching (glob/grep), or making explicit revision-checked edits to workspace files, extracting text from local PDF/Office documents (fs.document), or inspecting local images, audio, and video (fs.read_media). Prefer agena.fs over agena.shell for normal file I/O; use agena.lsp for semantic symbol navigation and type diagnostics. File access follows host filesystem permissions.",
    tags(agena_plugin_host::sdk::ToolTag::Filesystem, agena_plugin_host::sdk::ToolTag::Discovery),
    summary = "Read, search (glob/grep), and revision-checked edit workspace files; also extract PDF/Office text and inspect local images, audio, or video.",
    translations(
        locale("zh-CN", summary = "读写、搜索（glob/grep）并带版本校验地修改工作区文件，同时支持提取 PDF/Office 文本和查看本地图片、音频、视频。", help = "用于读取、搜索或带版本校验地修改工作区文件，提取本地 PDF/Office 文档文本（fs.document），以及查看本地图片、音频或视频（fs.read_media）。常规文件读写优先于 agena.shell；语义跳转和类型诊断请用 agena.lsp。文件访问遵循宿主权限策略。"),
        locale("zh-TW", summary = "檔案系統工具：讀取、搜尋並依需求修改工作區檔案。"),
        locale("ja-JP", summary = "ワークスペース内のファイルを読み取り、検索し、必要に応じて編集するためのツールです。"),
        locale("ko-KR", summary = "작업 공간 파일을 읽고 검색하고 필요에 따라 편집하는 파일 시스템 도구입니다."),
        locale("fr-FR", summary = "Outils de fichiers pour lire, rechercher et modifier les fichiers de l’espace de travail."),
        locale("de-DE", summary = "Dateisystemwerkzeuge zum Lesen, Durchsuchen und gezielten Bearbeiten von Dateien im Arbeitsbereich."),
        locale("es-ES", summary = "Herramientas de archivos para leer, buscar y editar los archivos del espacio de trabajo."),
        locale("hi-IN", summary = "वर्कस्पेस की फ़ाइलें पढ़ने, खोजने और ज़रूरत के अनुसार संपादित करने के फ़ाइल सिस्टम टूल।"),
        locale("ar-SA", summary = "أدوات لنظام الملفات تتيح قراءة ملفات مساحة العمل والبحث فيها وتعديلها عند الحاجة."),
        locale("pt-BR", summary = "Ferramentas de arquivos para ler, pesquisar e editar os arquivos do espaço de trabalho.")
    ),
)]
impl FsPlugin {
    #[hook(
        init,
        summary = "Initialize filesystem permissions",
        help = "Binds the permission-aware host for filesystem reads, writes and inspection.",
        translations(
            locale(
                "zh-CN",
                summary = "初始化文件系统权限",
                help = "准备文件系统权限功能并连接所需的 Host 服务。"
            ),
            locale(
                "zh-TW",
                summary = "初始化檔案系統權限",
                help = "準備檔案系統權限功能並連接所需的 Host 服務。"
            ),
            locale(
                "fr-FR",
                summary = "Initialiser les autorisations du système de fichiers",
                help = "Prépare les autorisations du système de fichiers et connecte les services hôtes nécessaires."
            ),
            locale(
                "es-ES",
                summary = "Inicializar los permisos del sistema de archivos",
                help = "Prepara los permisos del sistema de archivos y conecta los servicios del host necesarios."
            ),
            locale(
                "pt-BR",
                summary = "Inicializar as permissões do sistema de arquivos",
                help = "Prepara as permissões do sistema de arquivos e conecta os serviços necessários do host."
            ),
            locale(
                "de-DE",
                summary = "Die Dateisystemberechtigungen initialisieren",
                help = "Bereitet die Dateisystemberechtigungen vor und verbindet die erforderlichen Host-Dienste."
            ),
            locale(
                "ja-JP",
                summary = "ファイルシステムの権限制御を初期化",
                help = "必要なホストサービスに接続し、ファイルシステムの権限制御を利用できるようにします。"
            ),
            locale(
                "ko-KR",
                summary = "파일 시스템 권한 초기화",
                help = "필요한 호스트 서비스에 연결하고 파일 시스템 권한 기능을 준비합니다."
            ),
            locale(
                "hi-IN",
                summary = "फ़ाइल सिस्टम अनुमतियाँ प्रारंभ करें",
                help = "“फ़ाइल सिस्टम अनुमतियाँ” के लिए ज़रूरी होस्ट सेवाओं से जुड़कर संबंधित कार्यक्षमता तैयार करता है।"
            ),
            locale(
                "ar-SA",
                summary = "تهيئة أذونات نظام الملفات",
                help = "يُعِدّ أذونات نظام الملفات ويربط خدمات المضيف اللازمة."
            )
        )
    )]
    async fn init(
        &self,
        _ctx: agena_plugin_host::sdk::InitContext,
        host: std::sync::Arc<dyn agena_plugin_host::sdk::host_api::HostClient>,
    ) -> SdkResult<agena_plugin_host::sdk::InitOutcome> {
        self.permissions.initialize(host)?;
        Ok(agena_plugin_host::sdk::InitOutcome::ack(
            agena_plugin_host::sdk::Plugin::manifest(self),
        ))
    }

    #[tool(
        stream = invoke_document_stream,
        tags(query, filesystem, read_only),
        summary = "Extract or search text in one local PDF/Office document.",
        translations(
            locale("zh-CN", summary = "提取或搜索本地 PDF、Office 文档中的文本。"),
            locale("zh-TW", summary = "從本機 PDF 或 Office 文件擷取或搜尋文字。"),
            locale("ja-JP", summary = "ローカルの PDF／Office 文書からテキストを抽出または検索します。"),
            locale("ko-KR", summary = "로컬 PDF/Office 문서에서 텍스트를 추출하거나 검색합니다."),
            locale("fr-FR", summary = "Extraire ou rechercher du texte dans un document PDF ou Office local."),
            locale("de-DE", summary = "Text aus einem lokalen PDF- oder Office-Dokument auslesen oder darin suchen."),
            locale("es-ES", summary = "Extrae o busca texto en un documento PDF u Office local."),
            locale("hi-IN", summary = "किसी स्थानीय PDF/Office दस्तावेज़ से पाठ निकालें या उसमें खोजें।"),
            locale("ar-SA", summary = "استخرج النص من مستند PDF أو Office محلي أو ابحث فيه."),
            locale("pt-BR", summary = "Extraia ou pesquise texto em um documento PDF ou Office local.")
        ),
        help = "Supported formats: pdf, docx, pptx, xlsx. backend=auto prefers pdftotext for PDFs and otherwise uses selected local MarkItDown converters. MarkItDown needs a Python environment with its format extras; set AGENA_DOCUMENT_PYTHON to that interpreter, or install in the host python3 environment. No dependency installation, plugins, audio/image transcription or remote document service is enabled. Supply pattern to search extracted lines (fixed_strings defaults true); start_line is 1-based, max_lines 1–500. Pass next_position.start_line and next_position.start_byte as start_line and start_byte to resume, including on long lines. Outputs include source_sha256, extraction warnings, line counts and explicit truncation. Source limit 32 MiB; queue, staging and conversion share a 30-second deadline; 2 MiB per output stream; displayed records 128 KiB. Empty text can indicate a scanned PDF needing OCR. Extracted lines are not source page numbers."
    )]
    async fn invoke_document(
        &self,
        context: &ToolInvokeContext<'_>,
        input: document::DocumentInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let root = operation_root(context, &input.path, input.folder.as_deref())?;
        let authorized_path = resolve_path(&root, &input.path);
        self.authorize_target(&authorized_path, false).await?;
        document::invoke(&root, input, authorized_path).await
    }

    /// Streaming variant: extraction shells out to a local converter, so a
    /// reader sees the work before the extracted text arrives.
    async fn invoke_document_stream(
        &self,
        sink: ToolStreamSink,
        context: &ToolInvokeContext<'_>,
        input: document::DocumentInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let root = operation_root(context, &input.path, input.folder.as_deref())?;
        let authorized_path = resolve_path(&root, &input.path);
        self.authorize_target(&authorized_path, false).await?;
        sink.text("Extracting document text…\n").await;
        document::invoke(&root, input, authorized_path).await
    }

    #[tool(
        tags(query, filesystem, read_only),
        summary = "Read workspace text files (with line ranges and revisions), list directories, extract PDF/Office text, or inspect local images, audio, and video.",
        translations(
            locale("zh-CN", summary = "读取工作区文件。"),
            locale("zh-TW", summary = "讀取工作區檔案。"),
            locale("ja-JP", summary = "ワークスペースのファイルを読み取ります。"),
            locale("ko-KR", summary = "작업 공간의 파일을 읽습니다."),
            locale("fr-FR", summary = "Lire les fichiers de l’espace de travail."),
            locale("de-DE", summary = "Dateien im Arbeitsbereich lesen."),
            locale("es-ES", summary = "Lee archivos del espacio de trabajo."),
            locale("hi-IN", summary = "वर्कस्पेस की फ़ाइलें पढ़ें।"),
            locale("ar-SA", summary = "اقرأ ملفات مساحة العمل."),
            locale("pt-BR", summary = "Leia arquivos do espaço de trabalho.")
        ),
        help = "Use read for text previews and directory listings. offset/limit page 1-based lines or entries. For very long single lines, use byte_offset (zero-based) and byte_limit (4–16384, default 8192) to seek directly to a small UTF-8 text range; continue with read_info.next_byte_offset. Byte ranges cannot combine with line offsets/limits, directories or attachment mode. Binary files return local references, not model-visible bytes. Call fs.read_media to see a local image, PDF, audio or video with the current conversation model; use fs.document when you only need extracted PDF/Office text."
    )]
    async fn invoke_read(
        &self,
        context: &ToolInvokeContext<'_>,
        args: ReadToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        invoke_internal(context, "read", args).await
    }

    #[tool(
        tags(query, filesystem, read_only),
        summary = "Read a local image, PDF, audio or video into the current model's context.",
        translations(
            locale(
                "zh-CN",
                summary = "将本地图片、PDF、音频或视频读入当前模型的上下文。",
                help = "当需要查看本地图片或截图、检查 PDF 页面画面、收听音频，或查看本地视频时，调用 fs.read_media。它会像用户附件一样，把实际且不可变的文件内容提供给当前对话模型；无需额外配置云端分析服务或凭据。先用 tools_help 获取当前工具架构，再通过 tools_call 调用 tool=fs.read_media、input={path:...}；路径以当前工作区为基准。图片和 PDF 能否处理取决于当前模型。音频需要支持 OpenAI Chat 音频的模型或 Gemini；视频需要 Gemini。协议、模型、MIME 类型或文件大小不受支持时会明确报错；文件名或引用本身并不代表模型已经理解了媒体内容。支持准备 PNG/JPEG/GIF/WebP、PDF、常见音视频及 UTF-8 文本；每个文件最多 20 MiB，部分协议的编码后请求上限更低。可用 expected_sha256 校验文件版本。普通文本用 fs.read，提取 PDF/Office 文本用 fs.document；不要反复用 fs.read 读取二进制文件并期待模型看到内容。"
            ),
            locale(
                "zh-TW",
                summary = "將本機圖片、PDF、音訊或影片讀入目前模型的內容脈絡。"
            ),
            locale(
                "ja-JP",
                summary = "ローカルの画像、PDF、音声、動画を現在のモデルのコンテキストに読み込みます。"
            ),
            locale(
                "ko-KR",
                summary = "로컬 이미지, PDF, 오디오 또는 비디오를 현재 모델의 컨텍스트로 읽어옵니다."
            ),
            locale(
                "fr-FR",
                summary = "Charger une image, un PDF, un fichier audio ou une vidéo locale dans le contexte du modèle actuel."
            ),
            locale(
                "de-DE",
                summary = "Ein lokales Bild, PDF, Audio- oder Videomedium in den Kontext des aktuellen Modells laden."
            ),
            locale(
                "es-ES",
                summary = "Carga una imagen, PDF, audio o vídeo local en el contexto del modelo actual."
            ),
            locale(
                "hi-IN",
                summary = "स्थानीय छवि, PDF, ऑडियो या वीडियो को मौजूदा मॉडल के संदर्भ में पढ़ें।"
            ),
            locale(
                "ar-SA",
                summary = "أدخل صورة أو ملف PDF أو صوتًا أو فيديو محليًا إلى سياق النموذج الحالي."
            ),
            locale(
                "pt-BR",
                summary = "Carregue uma imagem, PDF, áudio ou vídeo local no contexto do modelo atual."
            )
        ),
        help = "Call fs.read_media whenever you need to see an image/screenshot, inspect PDF page visuals, listen to audio, or inspect a video stored locally. This returns actual immutable file bytes to the current conversation model, like a user attachment; no separate cloud-analysis provider or credential configuration is needed. Use tools_help for the live schema, then tools_call with tool=fs.read_media and input={path:...}; paths resolve from the active workspace. Image and PDF support depends on the current model. Audio requires a supported OpenAI Chat audio model or Gemini; video requires Gemini. Unsupported protocols, models, MIME types or sizes return an explicit error; a filename/reference is not media understanding. Supported preparation includes PNG/JPEG/GIF/WebP, PDF, common audio/video and UTF-8 text; maximum 20 MiB/file, with lower encoded-request limits on some protocols. expected_sha256 optionally guards the revision. Use fs.read for ordinary text, fs.document for extracted PDF/Office text; do not repeatedly read binary data with fs.read expecting to see it."
    )]
    async fn invoke_read_media(
        &self,
        context: &ToolInvokeContext<'_>,
        input: ReadMediaInput,
    ) -> SdkResult<ToolInvokeOutput> {
        invoke_internal(context, "read_media", input).await
    }

    #[tool(
        tags(query, filesystem, discovery, read_only),
        summary = "Find workspace file and directory paths matching glob patterns (respecting ignore rules).",
        translations(
            locale("zh-CN", summary = "使用 glob 模式查找文件和目录路径。"),
            locale("zh-TW", summary = "使用 glob 模式尋找檔案與目錄路徑。"),
            locale(
                "ja-JP",
                summary = "glob パターンでファイルやディレクトリのパスを検索します。"
            ),
            locale("ko-KR", summary = "glob 패턴으로 파일과 디렉터리 경로를 찾습니다."),
            locale(
                "fr-FR",
                summary = "Rechercher des chemins de fichiers et de dossiers avec des motifs glob."
            ),
            locale(
                "de-DE",
                summary = "Datei- und Verzeichnispfade mit Glob-Mustern suchen."
            ),
            locale(
                "es-ES",
                summary = "Busca rutas de archivos y directorios con patrones glob."
            ),
            locale("hi-IN", summary = "glob पैटर्न से फ़ाइल और निर्देशिका पथ खोजें।"),
            locale(
                "ar-SA",
                summary = "اعثر على مسارات الملفات والمجلدات باستخدام أنماط glob."
            ),
            locale(
                "pt-BR",
                summary = "Encontre caminhos de arquivos e diretórios usando padrões glob."
            )
        ),
        help = "Use `glob` for focused path discovery before reading or editing files. Use kind=file/directory/all and exclude globs to narrow results. Results are paginated (default 200, maximum 1000); scans are cancellable, bounded to 100,000 entries / 10 seconds between I/O, and 256 KiB of paths. Pagination is deterministic for an unchanged directory tree. Ripgrep-compatible hidden/ignore rules are applied unless `include_ignored` is true or the base path explicitly names an ignored directory."
    )]
    async fn invoke_glob(
        &self,
        context: &ToolInvokeContext<'_>,
        args: GlobToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        invoke_internal(context, "glob", args).await
    }

    #[tool(
        tags(query, filesystem, discovery, read_only),
        summary = "Search text with ripgrep, returning lines, paths, or counts.",
        translations(
            locale("zh-CN", summary = "用 ripgrep 搜索文本，并返回匹配行、路径或计数。"),
            locale("zh-TW", summary = "使用 ripgrep 搜尋文字，並傳回相符行、路徑或計數。"),
            locale(
                "ja-JP",
                summary = "ripgrep でテキストを検索し、一致した行、パス、件数を返します。"
            ),
            locale(
                "ko-KR",
                summary = "ripgrep으로 텍스트를 검색하고 일치하는 줄, 경로 또는 개수를 반환합니다."
            ),
            locale(
                "fr-FR",
                summary = "Rechercher du texte avec ripgrep et renvoyer les lignes, chemins ou nombres de résultats."
            ),
            locale(
                "de-DE",
                summary = "Text mit ripgrep durchsuchen und Trefferzeilen, Pfade oder Anzahlen zurückgeben."
            ),
            locale(
                "es-ES",
                summary = "Busca texto con ripgrep y devuelve líneas, rutas o recuentos."
            ),
            locale(
                "hi-IN",
                summary = "ripgrep से पाठ खोजें और मिलान वाली पंक्तियाँ, पथ या संख्या लौटाएँ।"
            ),
            locale(
                "ar-SA",
                summary = "ابحث في النص باستخدام ripgrep وأعد الأسطر أو المسارات أو أعداد النتائج."
            ),
            locale(
                "pt-BR",
                summary = "Pesquise texto com ripgrep e retorne linhas, caminhos ou contagens."
            )
        ),
        help = "Use regex or fixed_strings with case=sensitive/insensitive/smart. Pattern whitespace is significant. mode=content returns structured lines with optional before_context/after_context (0–20); files returns each matching path once; count returns matching-line counts per file, omitting zeroes. max_results is global (1–500): lines for content, files otherwise, never a per-file count cap. include and includes are ORed relative-path globs; exclude wins. Hidden/ignored paths follow ripgrep rules unless explicitly targeted or include_ignored=true. Search is bounded to 32 MiB/file, 256 MiB total, 25,000 files, 100,000 entries, 20 seconds between I/O/callbacks, and 256 KiB of records. Lines over 4 KiB are visibly shortened; lines beyond the 2 MiB search buffer may be skipped. scan_complete distinguishes an incomplete scan from clipped display text; partial counts are lower bounds. Files mode stops at its first match. Binary data detected while scanning is excluded. Narrow path or filters if truncated; use fs.read for nearby lines. Blocking filesystem I/O itself has no hard deadline."
    )]
    async fn invoke_grep(
        &self,
        context: &ToolInvokeContext<'_>,
        args: GrepToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        invoke_internal(context, "grep", args).await
    }

    #[tool(
        tags(mutate, filesystem),
        summary = "Apply a unified/multi-file text patch to workspace files; prefer fs.replace for single-file exact edits.",
        translations(
            locale("zh-CN", summary = "将文本补丁应用到工作区文件。"),
            locale("zh-TW", summary = "將文字修補程式套用至工作區檔案。"),
            locale(
                "ja-JP",
                summary = "テキストパッチをワークスペースのファイルに適用します。"
            ),
            locale("ko-KR", summary = "텍스트 패치를 작업 공간 파일에 적용합니다."),
            locale(
                "fr-FR",
                summary = "Appliquer un correctif textuel aux fichiers de l’espace de travail."
            ),
            locale(
                "de-DE",
                summary = "Einen Text-Patch auf Dateien im Arbeitsbereich anwenden."
            ),
            locale(
                "es-ES",
                summary = "Aplica un parche de texto a los archivos del espacio de trabajo."
            ),
            locale("hi-IN", summary = "वर्कस्पेस की फ़ाइलों पर टेक्स्ट पैच लागू करें।"),
            locale("ar-SA", summary = "طبّق تصحيحًا نصيًا على ملفات مساحة العمل."),
            locale(
                "pt-BR",
                summary = "Aplique um patch de texto aos arquivos do espaço de trabalho."
            )
        ),
        help = "Use `apply_patch` for explicit text patch operations against workspace files. The `patch` argument is a plain-text patch that MUST start with the exact marker line `*** Begin Patch` and end with the exact marker line `*** End Patch`. Inside, use only these directives: `*** Update File: <path>` followed by `@@`-separated hunks (context lines start with a space, removed lines with `-`, added lines with `+`), `*** Add File: <path>` with every content line prefixed by `+`, or `*** Delete File: <path>`. A patch that does not start with `*** Begin Patch` is rejected. Relative paths resolve against the current Agena workspace, not a previous shell command's working directory. When intentionally editing another worktree, use explicit absolute paths permitted by the runtime; a shell cd does not change subsequent file-tool path resolution."
    )]
    async fn invoke_apply_patch(
        &self,
        context: &ToolInvokeContext<'_>,
        args: ApplyPatchToolInput,
    ) -> SdkResult<ToolInvokeOutput> {
        invoke_internal(context, "apply_patch", args).await
    }

    #[tool(
        tags(mutate, filesystem),
        summary = "Create a UTF-8 text file or replace one at an expected revision.",
        translations(
            locale("zh-CN", summary = "创建 UTF-8 文本文件，或按预期版本替换现有文件。"),
            locale("zh-TW", summary = "建立 UTF-8 文字檔，或依預期版本取代現有檔案。"),
            locale(
                "ja-JP",
                summary = "UTF-8 テキストファイルを作成するか、指定したリビジョンの既存ファイルを置き換えます。"
            ),
            locale(
                "ko-KR",
                summary = "UTF-8 텍스트 파일을 만들거나 지정한 리비전의 기존 파일을 교체합니다."
            ),
            locale(
                "fr-FR",
                summary = "Créer un fichier texte UTF-8 ou en remplacer un si sa révision correspond à celle attendue."
            ),
            locale(
                "de-DE",
                summary = "Eine UTF-8-Textdatei erstellen oder eine vorhandene Datei bei passender Revision ersetzen."
            ),
            locale(
                "es-ES",
                summary = "Crea un archivo de texto UTF-8 o reemplaza uno si coincide con la revisión esperada."
            ),
            locale(
                "hi-IN",
                summary = "UTF-8 टेक्स्ट फ़ाइल बनाएँ या अपेक्षित रिविज़न मिलने पर उसे बदलें।"
            ),
            locale(
                "ar-SA",
                summary = "أنشئ ملفًا نصيًا بترميز UTF-8 أو استبدله عند تطابق المراجعة المتوقعة."
            ),
            locale(
                "pt-BR",
                summary = "Crie um arquivo de texto UTF-8 ou substitua um existente se a revisão corresponder à esperada."
            )
        ),
        help = "Creating a new file needs no hash. Replacing an existing file requires expected_sha256 from fs.stat, preventing stale or parallel overwrites."
    )]
    async fn invoke_write(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &WriteFileInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let root = operation_root(context, &input.path, input.folder.as_deref())?;
        let target = resolve_path(&root, &input.path);
        self.authorize_target(&target, true).await?;
        let input = input.clone();
        run_fs_blocking(move || execute_write(target, input)).await
    }

    #[tool(
        tags(mutate, filesystem),
        summary = "Replace exact UTF-8 text with occurrence and revision checks.",
        translations(
            locale(
                "zh-CN",
                summary = "按匹配次数和文件版本校验，替换完全一致的 UTF-8 文本。"
            ),
            locale(
                "zh-TW",
                summary = "依相符次數與檔案版本檢查，取代完全一致的 UTF-8 文字。"
            ),
            locale(
                "ja-JP",
                summary = "一致件数とリビジョンを確認して、完全一致する UTF-8 テキストを置き換えます。"
            ),
            locale(
                "ko-KR",
                summary = "일치 횟수와 리비전을 확인한 뒤 정확히 일치하는 UTF-8 텍스트를 바꿉니다."
            ),
            locale(
                "fr-FR",
                summary = "Remplacer un texte UTF-8 exact après vérification du nombre d’occurrences et de la révision."
            ),
            locale(
                "de-DE",
                summary = "Exakten UTF-8-Text nach Prüfung von Trefferzahl und Revision ersetzen."
            ),
            locale(
                "es-ES",
                summary = "Reemplaza texto UTF-8 exacto tras comprobar las coincidencias y la revisión."
            ),
            locale(
                "hi-IN",
                summary = "मिलान की संख्या और रिविज़न जाँचकर बिल्कुल मेल खाने वाला UTF-8 पाठ बदलें।"
            ),
            locale(
                "ar-SA",
                summary = "استبدل نص UTF-8 المطابق تمامًا بعد التحقق من عدد مرات التطابق والمراجعة."
            ),
            locale(
                "pt-BR",
                summary = "Substitua texto UTF-8 exato após conferir as ocorrências e a revisão do arquivo."
            )
        )
    )]
    async fn invoke_replace(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &ReplaceFileInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let root = operation_root(context, &input.path, input.folder.as_deref())?;
        let target = resolve_path(&root, &input.path);
        self.authorize_target(&target, true).await?;
        let input = input.clone();
        run_fs_blocking(move || execute_replace(target, input)).await
    }

    #[tool(
        tags(query, filesystem, read_only),
        summary = "Read multiple UTF-8 files within one bounded byte budget.",
        translations(
            locale("zh-CN", summary = "在限定的字节预算内读取多个 UTF-8 文件。"),
            locale("zh-TW", summary = "在限定的位元組預算內讀取多個 UTF-8 檔案。"),
            locale(
                "ja-JP",
                summary = "上限付きのバイト数で複数の UTF-8 ファイルを読み取ります。"
            ),
            locale(
                "ko-KR",
                summary = "제한된 바이트 예산 안에서 여러 UTF-8 파일을 읽습니다."
            ),
            locale(
                "fr-FR",
                summary = "Lire plusieurs fichiers UTF-8 dans un budget d’octets limité."
            ),
            locale(
                "de-DE",
                summary = "Mehrere UTF-8-Dateien innerhalb eines begrenzten Bytebudgets lesen."
            ),
            locale(
                "es-ES",
                summary = "Lee varios archivos UTF-8 dentro de un límite de bytes."
            ),
            locale("hi-IN", summary = "सीमित बाइट बजट के भीतर कई UTF-8 फ़ाइलें पढ़ें।"),
            locale("ar-SA", summary = "اقرأ عدة ملفات UTF-8 ضمن حدّ محدد لعدد البايتات."),
            locale(
                "pt-BR",
                summary = "Leia vários arquivos UTF-8 dentro de um limite de bytes."
            )
        )
    )]
    async fn invoke_read_many(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &ReadManyInput,
    ) -> SdkResult<ToolInvokeOutput> {
        for path in &input.paths {
            require_global_absolute_path_or_folder(context, path, input.folder.as_deref())?;
        }
        let targets = resolve_read_many(&effective_root(context, input.folder.as_deref()), input);
        for target in &targets {
            self.authorize_target(target, false).await?;
        }
        let input = input.clone();
        run_fs_blocking(move || execute_read_many(targets, input)).await
    }

    #[tool(
        tags(query, filesystem, read_only),
        summary = "Inspect file metadata and an optional SHA-256 revision.",
        translations(
            locale("zh-CN", summary = "查看文件元数据，并可选读取其 SHA-256 版本标识。"),
            locale(
                "zh-TW",
                summary = "檢視檔案中繼資料，並可選擇讀取 SHA-256 版本識別碼。"
            ),
            locale(
                "ja-JP",
                summary = "ファイルのメタデータと、必要に応じて SHA-256 リビジョンを確認します。"
            ),
            locale(
                "ko-KR",
                summary = "파일 메타데이터와 선택적 SHA-256 리비전을 확인합니다."
            ),
            locale(
                "fr-FR",
                summary = "Consulter les métadonnées du fichier et, si besoin, sa révision SHA-256."
            ),
            locale(
                "de-DE",
                summary = "Dateimetadaten und optional die SHA-256-Revision prüfen."
            ),
            locale(
                "es-ES",
                summary = "Consulta los metadatos del archivo y, opcionalmente, su revisión SHA-256."
            ),
            locale("hi-IN", summary = "फ़ाइल मेटाडेटा और वैकल्पिक SHA-256 रिविज़न देखें।"),
            locale(
                "ar-SA",
                summary = "افحص بيانات الملف الوصفية، ويمكنك أيضًا قراءة مراجعة SHA-256."
            ),
            locale(
                "pt-BR",
                summary = "Consulte os metadados do arquivo e, opcionalmente, sua revisão SHA-256."
            )
        )
    )]
    async fn invoke_stat(
        &self,
        context: &ToolInvokeContext<'_>,
        input: &StatInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let root = operation_root(context, &input.path, input.folder.as_deref())?;
        let target = resolve_stat_path(&root, &input.path);
        self.authorize_target(&target, false).await?;
        let input = input.clone();
        run_fs_blocking(move || execute_stat(target, input)).await
    }

    async fn authorize_target(&self, target: &Path, write: bool) -> SdkResult<()> {
        let path = target.to_str().ok_or_else(|| {
            PluginError::invalid_params("resolved filesystem path must be valid UTF-8")
        })?;
        self.permissions
            .path(agena_domain::PathKind::Read, path)
            .await?;
        if write {
            self.permissions
                .path(agena_domain::PathKind::Write, path)
                .await?;
        }
        Ok(())
    }
}

/// Execute one filesystem operation inside an already confined worker.
/// The parent authorizes concrete paths before starting this process.
pub fn execute_sandbox_tool(
    operation: &str,
    input: serde_json::Value,
    workspace_root: &Path,
) -> SdkResult<ToolInvokeOutput> {
    match operation {
        "fs.write" => {
            let input = WriteFileInput::parse_input(input)?;
            execute_write(resolve_path(workspace_root, &input.path), input)
        }
        "fs.replace" => {
            let input = ReplaceFileInput::parse_input(input)?;
            execute_replace(resolve_path(workspace_root, &input.path), input)
        }
        "fs.read_many" => {
            let input = ReadManyInput::parse_input(input)?;
            execute_read_many(resolve_read_many(workspace_root, &input), input)
        }
        "fs.stat" => {
            let input = StatInput::parse_input(input)?;
            execute_stat(resolve_stat_path(workspace_root, &input.path), input)
        }
        _ => Err(PluginError::invalid_params(format!(
            "unsupported filesystem worker operation: {operation}"
        ))),
    }
}

fn execute_write(target: PathBuf, input: WriteFileInput) -> SdkResult<ToolInvokeOutput> {
    if input.content.len() as u64 > MAX_MUTATING_TEXT_BYTES {
        return Err(PluginError::invalid_params(format!(
            "fs.write supports content up to {} MiB",
            MAX_MUTATING_TEXT_BYTES / 1024 / 1024
        )));
    }
    let (existed, original) =
        agena_runtime_tools::with_file_mutation_locks(std::slice::from_ref(&target), || {
            let existed = target.exists();
            let original = if existed {
                if !target.is_file() {
                    return Err(PluginError::invalid_params(format!(
                        "write target is not a file: {}",
                        input.path
                    )));
                }
                let expected = input.expected_sha256.as_deref().ok_or_else(|| {
                    PluginError::invalid_params(
                        "expected_sha256 is required when fs.write replaces an existing file",
                    )
                })?;
                let (actual, preview) = revision_snapshot(&target, MAX_MUTATING_TEXT_BYTES)?;
                verify_expected_hash(&target, expected, &actual)?;
                preview
            } else {
                if input.expected_sha256.is_some() {
                    return Err(PluginError::invalid_params(
                        "expected_sha256 was supplied but the target does not exist",
                    ));
                }
                None
            };
            if let Some(parent) = target.parent()
                && !parent.exists()
            {
                if input.create_parents {
                    std::fs::create_dir_all(parent).map_err(fs_error)?;
                } else {
                    return Err(PluginError::invalid_params(format!(
                        "parent directory does not exist: {}",
                        parent.display()
                    )));
                }
            }
            if let Some(expected) = input.expected_sha256.as_deref() {
                agena_runtime_tools::atomic_replace_file_with_check(
                    &target,
                    input.content.as_bytes(),
                    || {
                        let check = || {
                            let (actual, _) = revision_snapshot(&target, 0)?;
                            verify_expected_hash(&target, expected, &actual)
                        };
                        check().map_err(|error| {
                            std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string())
                        })
                    },
                )
                .map_err(fs_error)?;
            } else {
                agena_runtime_tools::atomic_create_file(&target, input.content.as_bytes(), None)
                    .map_err(fs_error)?;
            }
            Ok((existed, original))
        })
        .map_err(fs_error)??;

    let (original, diff_unavailable_reason) = match original.map(String::from_utf8) {
        Some(Ok(text)) if !text.contains('\0') => (Some(text), None),
        Some(_) => (
            None,
            Some("Previous file is binary; text comparison is unavailable."),
        ),
        None if existed => (None, Some("Previous file exceeds the text preview limit.")),
        None => (None, None),
    };
    let preview = diff_unavailable_reason.is_none().then(|| {
        agena_runtime_tools::file_diff_preview(
            &input.path,
            original.as_deref(),
            Some(&input.content),
        )
    });
    let hash = sha256_bytes(input.content.as_bytes());
    Ok(ToolInvokeOutput::from_parts(
        format!(
            "{} {}",
            if existed { "updated" } else { "created" },
            input.path
        ),
        format!(
            "{} · {} bytes",
            if existed { "Updated" } else { "Created" },
            input.content.len()
        ),
        format!(
            "{} '{}' ({} bytes, sha256={hash}).",
            if existed { "Updated" } else { "Created" },
            input.path,
            input.content.len()
        ),
        Some(serde_json::json!({
            "path": input.path,
            "kind": if existed { "updated" } else { "created" },
            "bytes": input.content.len(),
            "sha256": hash,
            "diff": preview.as_ref().map(|view| &view.diff),
            "diff_truncated": preview.as_ref().is_some_and(|view| view.diff_truncated),
            "additions": preview.as_ref().map(|view| view.additions),
            "deletions": preview.as_ref().map(|view| view.deletions),
            "diff_unavailable_reason": diff_unavailable_reason,
        })),
        std::collections::BTreeMap::from([
            ("agena.effect".to_string(), "file_changes".to_string()),
            ("path".to_string(), input.path),
            ("sha256".to_string(), hash),
        ]),
        Vec::new(),
    ))
}

fn execute_replace(target: PathBuf, input: ReplaceFileInput) -> SdkResult<ToolInvokeOutput> {
    agena_runtime_tools::with_file_mutation_locks(std::slice::from_ref(&target), || {
        if !target.is_file() {
            return Err(PluginError::invalid_params(format!(
                "replace target is not a file: {}",
                input.path
            )));
        }
        if input.old.is_empty() {
            return Err(PluginError::invalid_params(
                "old text must contain at least one byte",
            ));
        }
        let original = String::from_utf8(read_file_bounded(
            &target,
            MAX_MUTATING_TEXT_BYTES,
            "fs.replace",
        )?)
        .map_err(|_| {
            PluginError::invalid_params(format!("replace target is not UTF-8 text: {}", input.path))
        })?;
        let before_sha256 = sha256_bytes(original.as_bytes());
        if let Some(expected) = input.expected_sha256.as_deref()
            && !before_sha256.eq_ignore_ascii_case(expected)
        {
            return Err(PluginError::invalid_params(format!(
                "stale file revision for '{}': expected sha256 {}, actual {}",
                input.path, expected, before_sha256
            )));
        }
        let occurrences = original.match_indices(input.old.as_str()).count();
        let fallback_span = if occurrences == 0
            && !input.replace_all
            && input.expected_occurrences == 1
        {
            find_tolerant_single_replacement(&original, input.old.as_str(), input.new.as_str())
        } else {
            None
        };
        if occurrences != input.expected_occurrences as usize && fallback_span.is_none() {
            return Err(PluginError::invalid_params(format!(
                "expected {} occurrence(s) of old text in '{}', found {occurrences}",
                input.expected_occurrences, input.path
            )));
        }
        let updated = if let Some((start, end, replacement)) = fallback_span {
            let result_bytes = original
                .len()
                .checked_sub(end - start)
                .and_then(|size| size.checked_add(replacement.len()))
                .filter(|size| *size as u64 <= MAX_MUTATING_TEXT_BYTES)
                .ok_or_else(|| {
                    PluginError::invalid_params("fs.replace result exceeds the 16 MiB limit")
                })?;
            let mut out = String::with_capacity(result_bytes);
            out.push_str(&original[..start]);
            out.push_str(&replacement);
            out.push_str(&original[end..]);
            out
        } else {
            let replacements = if input.replace_all { occurrences } else { 1 };
            let result_bytes = original
                .len()
                .checked_sub(
                    input
                        .old
                        .len()
                        .checked_mul(replacements)
                        .ok_or_else(|| PluginError::invalid_params("replacement size overflow"))?,
                )
                .and_then(|size| {
                    input
                        .new
                        .len()
                        .checked_mul(replacements)
                        .and_then(|added| size.checked_add(added))
                })
                .filter(|size| *size as u64 <= MAX_MUTATING_TEXT_BYTES)
                .ok_or_else(|| {
                    PluginError::invalid_params("fs.replace result exceeds the 16 MiB limit")
                })?;
            let updated = if input.replace_all {
                original.replace(input.old.as_str(), input.new.as_str())
            } else {
                original.replacen(input.old.as_str(), input.new.as_str(), 1)
            };
            debug_assert_eq!(updated.len(), result_bytes);
            updated
        };
        if updated.len() as u64 > MAX_MUTATING_TEXT_BYTES {
            return Err(PluginError::invalid_params(format!(
                "fs.replace result exceeds the {} MiB limit",
                MAX_MUTATING_TEXT_BYTES / 1024 / 1024
            )));
        }
        agena_runtime_tools::atomic_replace_file_with_check(&target, updated.as_bytes(), || {
            agena_runtime_tools::verify_file_contents(&target, original.as_bytes())
        })
        .map_err(fs_error)?;
        let after_sha256 = sha256_bytes(updated.as_bytes());
        let preview =
            agena_runtime_tools::file_diff_preview(&input.path, Some(&original), Some(&updated));
        Ok(ToolInvokeOutput::from_parts(
            format!("replaced text in {}", input.path),
            format!(
                "{} replacements",
                if input.replace_all { occurrences } else { 1 }
            ),
            format!(
                "Replaced {} occurrence(s) in '{}' (sha256 {before_sha256} -> {after_sha256}).",
                if input.replace_all { occurrences } else { 1 },
                input.path
            ),
            Some(serde_json::json!({
                "path": input.path,
                "replacements": if input.replace_all { occurrences } else { 1 },
                "before_sha256": before_sha256,
                "after_sha256": after_sha256,
                "diff": preview.diff,
                "diff_truncated": preview.diff_truncated,
                "additions": preview.additions,
                "deletions": preview.deletions,
            })),
            std::collections::BTreeMap::from([
                ("agena.effect".to_string(), "file_changes".to_string()),
                ("path".to_string(), input.path.clone()),
                ("before_sha256".to_string(), before_sha256),
                ("after_sha256".to_string(), after_sha256),
            ]),
            Vec::new(),
        ))
    })
    .map_err(fs_error)?
}

fn execute_read_many(targets: Vec<PathBuf>, input: ReadManyInput) -> SdkResult<ToolInvokeOutput> {
    let mut remaining = input.max_total_bytes as usize;
    let mut sections = Vec::new();
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut succeeded = 0;
    let mut failed = 0;
    let mut omitted = 0;
    for (path, target) in input.paths.iter().zip(targets) {
        if remaining == 0 {
            truncated = true;
            omitted += 1;
            sections.push(format!(
                "===== {path} =====\n[Not read: byte budget exhausted]"
            ));
            entries.push(
                serde_json::json!({"path":path,"status":"not_read_budget","returned_bytes":0}),
            );
            continue;
        }
        let read = (|| {
            let metadata = std::fs::metadata(&target).map_err(fs_error)?;
            if !metadata.is_file() {
                return Err(PluginError::invalid_params("not a regular file"));
            }
            // Reserve source bytes even if UTF-8 validation or a
            // concurrent-change check fails after reading them.
            let reserved = remaining.min(usize::try_from(metadata.len()).unwrap_or(usize::MAX));
            remaining -= reserved;
            let (preview, returned_bytes, file_truncated) =
                read_utf8_prefix(&target, reserved, path)?;
            Ok((metadata.len(), preview, returned_bytes, file_truncated))
        })();
        match read {
            Ok((bytes, preview, returned_bytes, file_truncated)) => {
                let mut section = format!("===== {path} =====\n{preview}");
                if file_truncated {
                    let _ = write!(
                        section,
                        "\n[Truncated: {returned_bytes} of {bytes} bytes returned]"
                    );
                }
                sections.push(section);
                let hash = (!file_truncated).then(|| sha256_bytes(preview.as_bytes()));
                entries.push(serde_json::json!({"path":path,"status":"read","bytes":bytes,
                    "returned_bytes":returned_bytes,"truncated":file_truncated,"sha256":hash,"content":preview}));
                truncated |= file_truncated;
                succeeded += 1;
            }
            Err(error) => {
                failed += 1;
                sections.push(format!("===== {path} =====\nRead failed: {error}"));
                entries.push(
                    serde_json::json!({"path":path,"status":"error","error":error.to_string()}),
                );
            }
        }
    }
    Ok(ToolInvokeOutput::from_parts(
        if omitted == 0 {
            format!("read {succeeded} files · {failed} failed")
        } else {
            format!("read {succeeded} files · {failed} failed · {omitted} omitted")
        },
        if truncated {
            format!("{} files · truncated", entries.len())
        } else {
            format!("{} files", entries.len())
        },
        sections.join("\n\n"),
        Some(serde_json::json!({
            "files": entries,
            "success_count": succeeded,
            "error_count": failed,
            "omitted_count": omitted,
            "max_total_bytes": input.max_total_bytes,
            "remaining_bytes": remaining,
            "truncated": truncated,
        })),
        std::collections::BTreeMap::from([
            ("file_count".to_string(), entries.len().to_string()),
            ("truncated".to_string(), truncated.to_string()),
        ]),
        Vec::new(),
    ))
}

fn execute_stat(target: PathBuf, input: StatInput) -> SdkResult<ToolInvokeOutput> {
    let mut metadata = std::fs::symlink_metadata(&target).map_err(fs_error)?;
    let mut hash_skipped = false;
    let hash = if input.hash && metadata.is_file() {
        let file = agena_tool::file_io::open_regular_file(&target).map_err(fs_error)?;
        metadata = file.metadata().map_err(fs_error)?;
        if !metadata.is_file() {
            return Err(PluginError::invalid_params(
                "stat target changed while opening it",
            ));
        }
        if metadata.len() > MAX_STAT_HASH_BYTES {
            hash_skipped = true;
            None
        } else {
            let mut digest = Sha256::new();
            let mut reader = (&file).take(MAX_STAT_HASH_BYTES + 1);
            let mut bytes = 0_u64;
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let count = reader.read(&mut buffer).map_err(fs_error)?;
                if count == 0 {
                    break;
                }
                bytes += count as u64;
                if bytes > MAX_STAT_HASH_BYTES {
                    return Err(PluginError::invalid_params(
                        "stat file grew beyond its hash budget",
                    ));
                }
                digest.update(&buffer[..count]);
            }
            let after = file.metadata().map_err(fs_error)?;
            if bytes != metadata.len()
                || after.len() != metadata.len()
                || after.modified().map_err(fs_error)? != metadata.modified().map_err(fs_error)?
            {
                return Err(PluginError::invalid_params(
                    "stat file changed while hashing; retry the read",
                ));
            }
            Some(hex::encode(digest.finalize()))
        }
    } else {
        None
    };
    let file_type = if metadata.file_type().is_symlink() {
        "symlink"
    } else if metadata.is_dir() {
        "directory"
    } else if metadata.is_file() {
        "file"
    } else {
        "other"
    };
    let modified_at_ms = metadata
        .modified()
        .map_err(fs_error)?
        .duration_since(UNIX_EPOCH)
        .map_err(|error| PluginError::internal_error(&error))?
        .as_millis();
    let modified_at_ms =
        i64::try_from(modified_at_ms).map_err(|error| PluginError::internal_error(&error))?;
    let symlink_target = if metadata.file_type().is_symlink() {
        Some(
            std::fs::read_link(&target)
                .map_err(fs_error)?
                .display()
                .to_string(),
        )
    } else {
        None
    };
    let access = if metadata.permissions().readonly() {
        " · read-only"
    } else {
        ""
    };
    let mut body = format!(
        "{} · {file_type} · {} bytes{access}",
        input.path,
        metadata.len()
    );
    if let Some(modified) = chrono::DateTime::from_timestamp_millis(modified_at_ms) {
        let _ = write!(body, "\nModified {}", modified.to_rfc3339());
    }
    if let Some(link) = &symlink_target {
        let _ = write!(body, "\nLink target {link}");
    }
    if let Some(hash) = &hash {
        let _ = write!(body, "\nSHA-256 {hash}");
    } else if hash_skipped {
        body.push_str("\nSHA-256 skipped (file exceeds 64 MiB)");
    }
    let payload = serde_json::json!({
        "path": input.path,
        "kind": file_type,
        "size": metadata.len(),
        "modified_at_ms": modified_at_ms,
        "readonly": metadata.permissions().readonly(),
        "sha256": hash,
        "hash_skipped": hash_skipped,
        "symlink_target": symlink_target,
    });
    Ok(ToolInvokeOutput::from_parts(
        format!("stat {}", input.path),
        format!("{file_type} · {} bytes", metadata.len()),
        body,
        Some(payload),
        std::collections::BTreeMap::new(),
        Vec::new(),
    ))
}

async fn invoke_internal<T: Serialize + Send + 'static>(
    context: &ToolInvokeContext<'_>,
    tool: &'static str,
    input: T,
) -> SdkResult<ToolInvokeOutput> {
    let input = json_input(input)?;
    let session_id = context.session_id;
    let call_id = context.call_id;
    run_fs_blocking(move || router::invoke_tool(tool, input, session_id, call_id)).await
}

async fn run_fs_blocking<T, F>(operation: F) -> SdkResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> SdkResult<T> + Send + 'static,
{
    let worker_permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
        .acquire()
        .await
        .map_err(|error| {
            PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
                "acquire a filesystem plugin worker",
                &error,
            ))
        })?;
    let worker = tokio::task::spawn_blocking(move || {
        let _worker_permit = worker_permit;
        operation()
    });
    let _abort = agena_async::AbortOnDrop::new(&worker);
    worker.await.map_err(|error| {
        PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
            "filesystem plugin worker failed",
            &error,
        ))
    })?
}

fn json_input<T: Serialize>(input: T) -> SdkResult<serde_json::Value> {
    serde_json::to_value(input).map_err(|err| PluginError::invalid_params_error(&err))
}

#[cfg(test)]
pub(super) fn require_global_absolute_path(
    context: &ToolInvokeContext<'_>,
    path: &str,
) -> SdkResult<()> {
    require_global_absolute_path_or_folder(context, path, None)
}

/// A global (Bot) session has no project root, so a relative path needs an
/// absolute base folder in the same call. A project session keeps resolving
/// against its project root and ignores the folder entirely.
pub(super) fn require_global_absolute_path_or_folder(
    context: &ToolInvokeContext<'_>,
    path: &str,
    folder: Option<&str>,
) -> SdkResult<()> {
    if context.is_global() && !Path::new(path).is_absolute() && !usable_folder(folder) {
        return Err(PluginError::invalid_params(
            "global sessions require an explicit absolute path or folder",
        ));
    }
    Ok(())
}

fn usable_folder(folder: Option<&str>) -> bool {
    folder.is_some_and(|value| {
        let value = value.trim();
        !value.is_empty() && Path::new(value).is_absolute()
    })
}

/// The root a call's relative path resolves against: its own absolute folder
/// in a global session, otherwise the session workspace root.
pub(super) fn effective_root(context: &ToolInvokeContext<'_>, folder: Option<&str>) -> PathBuf {
    match folder.map(str::trim) {
        Some(value)
            if context.is_global() && !value.is_empty() && Path::new(value).is_absolute() =>
        {
            PathBuf::from(value)
        }
        _ => PathBuf::from(context.workspace_root),
    }
}

fn operation_root(
    context: &ToolInvokeContext<'_>,
    path: &str,
    folder: Option<&str>,
) -> SdkResult<PathBuf> {
    require_global_absolute_path_or_folder(context, path, folder)?;
    Ok(effective_root(context, folder))
}

fn resolve_path(root: &Path, path: &str) -> PathBuf {
    agena_runtime_tools::canonicalize_mutation_path(&root.join(path))
}

fn resolve_read_many(root: &Path, input: &ReadManyInput) -> Vec<PathBuf> {
    input
        .paths
        .iter()
        .map(|path| resolve_path(root, path))
        .collect()
}

fn resolve_stat_path(root: &Path, path: &str) -> PathBuf {
    let path = root.join(path);
    // Resolve the parent but retain the directory entry inspected by lstat.
    match path.parent().zip(path.file_name()) {
        Some((parent, name)) => agena_runtime_tools::canonicalize_mutation_path(parent).join(name),
        None => agena_runtime_tools::canonicalize_mutation_path(&path),
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn revision_snapshot(path: &Path, preview_limit: u64) -> SdkResult<(String, Option<Vec<u8>>)> {
    let file = agena_tool::file_io::open_regular_file(path).map_err(fs_error)?;
    let before = file.metadata().map_err(fs_error)?;
    if before.len() > MAX_STAT_HASH_BYTES {
        return Err(PluginError::invalid_params(
            "revision hashing supports files up to 64 MiB",
        ));
    }
    let mut preview = (preview_limit > 0 && before.len() <= preview_limit)
        .then(|| Vec::with_capacity(before.len() as usize));
    let mut reader = (&file).take(MAX_STAT_HASH_BYTES + 1);
    let mut bytes = 0;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).map_err(fs_error)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        if bytes > MAX_STAT_HASH_BYTES {
            return Err(PluginError::invalid_params(
                "file grew beyond the 64 MiB revision hash budget",
            ));
        }
        digest.update(&buffer[..read]);
        if bytes <= preview_limit {
            if let Some(preview) = preview.as_mut() {
                preview.extend_from_slice(&buffer[..read]);
            }
        } else {
            preview = None;
        }
    }
    let after = file.metadata().map_err(fs_error)?;
    if before.len() != bytes
        || after.len() != bytes
        || before.modified().ok() != after.modified().ok()
    {
        return Err(PluginError::invalid_params(
            "file changed while computing its revision; retry",
        ));
    }
    Ok((hex::encode(digest.finalize()), preview))
}

fn read_file_bounded(path: &Path, max_bytes: u64, operation: &str) -> SdkResult<Vec<u8>> {
    let mut file = agena_tool::file_io::open_regular_file(path).map_err(fs_error)?;
    let before = file.metadata().map_err(fs_error)?;
    if before.len() > max_bytes {
        return Err(PluginError::invalid_params(format!(
            "{operation} source exceeds its {} MiB limit",
            max_bytes / 1024 / 1024
        )));
    }
    let capacity = usize::try_from(before.len()).unwrap_or_default();
    let mut bytes = Vec::with_capacity(capacity);
    (&mut file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(fs_error)?;
    if bytes.len() as u64 > max_bytes {
        return Err(PluginError::invalid_params(format!(
            "{operation} supports files up to {} MiB: {}",
            max_bytes / 1024 / 1024,
            path.display()
        )));
    }
    let after = file.metadata().map_err(fs_error)?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(PluginError::invalid_params(format!(
            "{operation} source changed while reading; retry"
        )));
    }
    Ok(bytes)
}

fn read_utf8_prefix(
    path: &Path,
    max_bytes: usize,
    display_path: &str,
) -> SdkResult<(String, usize, bool)> {
    let mut file = agena_tool::file_io::open_regular_file(path).map_err(fs_error)?;
    let metadata = file.metadata().map_err(fs_error)?;
    let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
    file.by_ref()
        .take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(fs_error)?;
    let after = file.metadata().map_err(fs_error)?;
    if metadata.len() != after.len()
        || metadata.modified().ok() != after.modified().ok()
        || bytes.len() as u64 != metadata.len().min(max_bytes.saturating_add(1) as u64)
    {
        return Err(PluginError::invalid_params(
            "read_many source changed while reading; retry",
        ));
    }
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    let valid_bytes = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.as_slice(),
        Err(error) if truncated && error.error_len().is_none() => &bytes[..error.valid_up_to()],
        Err(error) => {
            return Err(PluginError::invalid_params_with_public_detail(
                agena_failure::diagnostic::format_error_chain_with_context(
                    format!("read_many target is not UTF-8 text: {display_path}"),
                    &error,
                ),
                format!("The requested file is not UTF-8 text: {display_path}"),
            ));
        }
    };
    let text = std::str::from_utf8(valid_bytes)
        .expect("valid UTF-8 prefix was checked above")
        .to_string();
    Ok((text, valid_bytes.len(), truncated))
}

fn verify_expected_hash(path: &Path, expected: &str, actual: &str) -> SdkResult<()> {
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(PluginError::invalid_params(format!(
            "stale file revision for '{}': expected sha256 {}, actual {}",
            path.display(),
            expected.trim(),
            actual
        )))
    }
}

fn fs_error(error: std::io::Error) -> PluginError {
    PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
        "filesystem operation failed",
        &error,
    ))
}

#[cfg(test)]
mod global_path_tests {
    use super::*;

    #[test]
    fn global_paths_are_validated_before_permission_queries() {
        let global = ToolInvokeContext {
            caller: None,
            tool_name: "test",
            session_id: 1,
            call_id: 1,
            workspace_root: "",
            cancellation: Default::default(),
        };
        for path in ["relative", "./file", "~", "~/file"] {
            assert!(require_global_absolute_path(&global, path).is_err());
            assert!(
                require_global_absolute_path_or_folder(&global, path, Some("/tmp/base")).is_ok()
            );
            assert!(require_global_absolute_path_or_folder(&global, path, Some("base")).is_err());
            assert!(require_global_absolute_path_or_folder(&global, path, Some("  ")).is_err());
        }
        assert!(require_global_absolute_path(&global, "").is_err());
        assert!(require_global_absolute_path(&global, "/tmp/file").is_ok());
        let project = ToolInvokeContext {
            workspace_root: "/tmp/project",
            cancellation: global.cancellation.clone(),
            ..global.clone()
        };
        assert!(require_global_absolute_path(&project, "relative").is_ok());
        // A project session always resolves against its own root, so a folder
        // is not a way to redirect it.
        assert_eq!(
            effective_root(&project, Some("/tmp/other")),
            PathBuf::from("/tmp/project")
        );
        assert_eq!(
            effective_root(&global, Some("/tmp/other")),
            PathBuf::from("/tmp/other")
        );
    }

    #[cfg(unix)]
    #[test]
    fn folder_relative_operations_keep_the_path_resolved_for_approval() {
        use serde_json::json;
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let first = root.join("first");
        let other = root.join("other");
        let folder = root.join("folder");
        for (directory, bytes) in [(&first, "original"), (&other, "private")] {
            std::fs::create_dir(directory).unwrap();
            std::fs::write(directory.join("note.txt"), bytes).unwrap();
        }
        symlink(&first, &folder).unwrap();
        symlink("note.txt", first.join("link.txt")).unwrap();
        let context = ToolInvokeContext {
            caller: None,
            tool_name: "test",
            session_id: 1,
            call_id: 1,
            workspace_root: "",
            cancellation: Default::default(),
        };
        let read = ReadManyInput::parse_input(json!({
            "paths":["note.txt"],
            "folder":folder,
        }))
        .unwrap();
        let base = operation_root(&context, "note.txt", read.folder.as_deref()).unwrap();
        let target = resolve_path(&base, "note.txt");
        let reads = resolve_read_many(&base, &read);
        let stat = resolve_stat_path(&base, "link.txt");
        assert_eq!(target, first.join("note.txt"));
        assert_eq!(reads, std::slice::from_ref(&target));
        assert_eq!(stat, first.join("link.txt"));

        // A folder alias can change while a permission decision is pending.
        // The approved paths handed to execution must still address the first directory.
        std::fs::remove_file(&folder).unwrap();
        symlink(&other, &folder).unwrap();
        let wrote = execute_write(
            target.clone(),
            WriteFileInput::parse_input(json!({
                "path":"note.txt", "folder":folder, "expected_sha256":sha256_bytes(b"original"),
                "content":"replacement",
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(
            wrote.payload.unwrap()["diff"]
                .as_str()
                .unwrap()
                .contains("-original")
        );
        execute_replace(
            target,
            ReplaceFileInput::parse_input(json!({
                "path":"note.txt", "folder":folder, "old":"replacement", "new":"updated",
            }))
            .unwrap(),
        )
        .unwrap();
        let result = execute_read_many(reads, read).unwrap().payload.unwrap();
        assert_eq!(result["files"][0]["content"], "updated");
        let result = execute_stat(
            stat,
            StatInput::parse_input(json!({
                "path":"link.txt", "folder":folder,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result.payload.as_ref().unwrap()["kind"], "symlink");
        assert_eq!(
            result.payload.as_ref().unwrap()["symlink_target"],
            "note.txt"
        );
        assert!(result.output_text.contains("Link target note.txt"));
        assert_eq!(
            std::fs::read_to_string(other.join("note.txt")).unwrap(),
            "private"
        );
    }

    #[test]
    fn read_many_text_reports_truncation_and_omitted_files() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("first.txt"), "界界界").unwrap();
        std::fs::write(directory.path().join("second.txt"), "other").unwrap();
        let input = ReadManyInput::parse_input(serde_json::json!({
            "paths":["first.txt","second.txt"], "max_total_bytes":4,
        }))
        .unwrap();
        let output = execute_read_many(resolve_read_many(directory.path(), &input), input).unwrap();
        assert!(
            output
                .output_text
                .contains("[Truncated: 3 of 9 bytes returned]")
        );
        assert!(
            output
                .output_text
                .contains("[Not read: byte budget exhausted]")
        );
        let payload = output.payload.unwrap();
        assert_eq!(payload["files"][0]["content"], "界");
        assert_eq!(payload["files"][1]["status"], "not_read_budget");
    }
}


struct LineSpan<'a> {
    start: usize,
    content_end: usize,
    end: usize,
    text: &'a str,
}

fn split_line_spans(s: &str) -> Vec<LineSpan<'_>> {
    let mut spans = Vec::new();
    let bytes = s.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            pos += 1;
        }
        let mut content_end = pos;
        if content_end > start && bytes[content_end - 1] == b'\r' {
            content_end -= 1;
        }
        if pos < bytes.len() && bytes[pos] == b'\n' {
            pos += 1;
        }
        spans.push(LineSpan {
            start,
            content_end,
            end: pos,
            text: &s[start..content_end],
        });
    }
    spans
}

fn adapt_line_endings(text: &str, use_crlf: bool) -> String {
    let normalized = text.replace("\r\n", "\n");
    if use_crlf {
        normalized.replace('\n', "\r\n")
    } else {
        normalized
    }
}

fn leading_ws(s: &str) -> &str {
    let end = s
        .bytes()
        .take_while(|b| *b == b' ' || *b == b'\t')
        .count();
    &s[..end]
}

fn split_normalized_lines(s: &str) -> (Vec<&str>, bool) {
    let has_trailing_nl = s.ends_with('\n');
    let stripped = s.strip_suffix('\n').unwrap_or(s);
    let stripped = stripped.strip_suffix('\r').unwrap_or(stripped);
    let lines = stripped
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    (lines, has_trailing_nl)
}

/// Safe fallback matcher for `fs.replace` when exact matching finds 0 hits and
/// the caller requested a single unambiguous replacement (`expected_occurrences == 1`,
/// `replace_all == false`).
///
/// Only succeeds when a strategy finds **exact 1** unambiguous span:
/// 1. Line-ending normalization (`\r\n` vs `\n`)
/// 2. Trailing horizontal whitespace tolerance per line
/// 3. Uniform indentation shift across multi-line blocks (>= 2 non-empty lines)
fn find_tolerant_single_replacement(
    original: &str,
    old: &str,
    new: &str,
) -> Option<(usize, usize, String)> {
    let use_crlf = original.contains("\r\n");
    let orig_spans = split_line_spans(original);
    let (old_lines, old_trailing_nl) = split_normalized_lines(old);
    if old_lines.is_empty() || orig_spans.len() < old_lines.len() {
        return None;
    }

    let make_replacement = |window_end_has_nl: bool, body: &str| -> String {
        let mut adapted = adapt_line_endings(body, use_crlf);
        if window_end_has_nl && !old_trailing_nl && !adapted.ends_with('\n') {
            // Preserve the file's line ending when the matched span stopped before EOL.
            return adapted;
        }
        if old_trailing_nl && !adapted.ends_with('\n') && !body.is_empty() {
            adapted.push_str(if use_crlf { "\r\n" } else { "\n" });
        }
        adapted
    };

    let span_bounds = |idx: usize| -> (usize, usize, bool) {
        let first = &orig_spans[idx];
        let last = &orig_spans[idx + old_lines.len() - 1];
        let end = if old_trailing_nl {
            last.end
        } else {
            last.content_end
        };
        (first.start, end, last.end > last.content_end)
    };

    // Strategy 1: Exact line content under CRLF/LF normalization.
    let mut eol_hits = Vec::new();
    for i in 0..=orig_spans.len() - old_lines.len() {
        if orig_spans[i..i + old_lines.len()]
            .iter()
            .zip(old_lines.iter())
            .all(|(orig, cand)| orig.text == *cand)
        {
            eol_hits.push(i);
            if eol_hits.len() > 1 {
                break;
            }
        }
    }
    if eol_hits.len() == 1 {
        let (start, end, has_nl) = span_bounds(eol_hits[0]);
        return Some((start, end, make_replacement(has_nl, new)));
    }

    // Strategy 2: Trailing horizontal whitespace tolerance.
    let mut ws_hits = Vec::new();
    for i in 0..=orig_spans.len() - old_lines.len() {
        if orig_spans[i..i + old_lines.len()]
            .iter()
            .zip(old_lines.iter())
            .all(|(orig, cand)| {
                orig.text.trim_end_matches([' ', '\t']) == cand.trim_end_matches([' ', '\t'])
            })
        {
            ws_hits.push(i);
            if ws_hits.len() > 1 {
                break;
            }
        }
    }
    if ws_hits.len() == 1 {
        let (start, end, has_nl) = span_bounds(ws_hits[0]);
        return Some((start, end, make_replacement(has_nl, new)));
    }

    // Strategy 3: Uniform indentation shift on multi-line blocks (>= 2 non-empty lines).
    let non_empty_count = old_lines.iter().filter(|l| !l.trim().is_empty()).count();
    if non_empty_count >= 2 {
        #[derive(Clone, PartialEq, Eq)]
        enum IndentDelta<'a> {
            AddPrefix(&'a str),
            StripPrefix(&'a str),
        }

        let mut indent_hits: Vec<(usize, IndentDelta<'_>)> = Vec::new();
        for i in 0..=orig_spans.len() - old_lines.len() {
            let mut delta: Option<IndentDelta<'_>> = None;
            let mut matched = true;
            for (orig, cand) in orig_spans[i..i + old_lines.len()].iter().zip(old_lines.iter()) {
                let o_trim = orig.text.trim_matches([' ', '\t']);
                let c_trim = cand.trim_matches([' ', '\t']);
                if o_trim != c_trim {
                    matched = false;
                    break;
                }
                if o_trim.is_empty() {
                    continue;
                }
                let o_ws = leading_ws(orig.text);
                let c_ws = leading_ws(cand);
                let line_delta = if let Some(extra) = o_ws.strip_prefix(c_ws) {
                    IndentDelta::AddPrefix(extra)
                } else if let Some(extra) = c_ws.strip_prefix(o_ws) {
                    IndentDelta::StripPrefix(extra)
                } else {
                    matched = false;
                    break;
                };
                match &delta {
                    None => delta = Some(line_delta),
                    Some(prev) if *prev == line_delta => {}
                    Some(_) => {
                        matched = false;
                        break;
                    }
                }
            }
            if matched && let Some(d) = delta {
                indent_hits.push((i, d));
                if indent_hits.len() > 1 {
                    break;
                }
            }
        }
        if indent_hits.len() == 1 {
            let (idx, delta) = indent_hits.pop().unwrap();
            let (start, end, has_nl) = span_bounds(idx);
            let (new_lines, new_trailing_nl) = split_normalized_lines(new);
            let shifted_lines: Vec<String> = new_lines
                .into_iter()
                .map(|line| {
                    if line.trim().is_empty() {
                        line.to_owned()
                    } else {
                        match delta {
                            IndentDelta::AddPrefix(prefix) => format!("{prefix}{line}"),
                            IndentDelta::StripPrefix(prefix) => {
                                line.strip_prefix(prefix).unwrap_or(line).to_owned()
                            }
                        }
                    }
                })
                .collect();
            let mut joined = shifted_lines.join("\n");
            if new_trailing_nl {
                joined.push('\n');
            }
            return Some((start, end, make_replacement(has_nl, &joined)));
        }
    }

    None
}

#[cfg(test)]
mod tolerant_replace_tests {
    use super::find_tolerant_single_replacement;

    #[test]
    fn normalizes_crlf_and_preserves_file_line_endings() {
        let original = "fn a() {\r\n    let x = 1;\r\n}\r\n";
        let (start, end, rep) = find_tolerant_single_replacement(
            original,
            "fn a() {\n    let x = 1;\n}",
            "fn a() {\n    let x = 2;\n}",
        )
        .unwrap();
        let mut updated = String::new();
        updated.push_str(&original[..start]);
        updated.push_str(&rep);
        updated.push_str(&original[end..]);
        assert_eq!(updated, "fn a() {\r\n    let x = 2;\r\n}\r\n");
    }

    #[test]
    fn tolerates_trailing_whitespace_on_unique_match() {
        let original = "let a = 1;   \nlet b = 2;\n";
        let (start, end, rep) =
            find_tolerant_single_replacement(original, "let a = 1;\nlet b = 2;", "let a = 9;\nlet b = 2;")
                .unwrap();
        let updated = format!("{}{}{}", &original[..start], rep, &original[end..]);
        assert_eq!(updated, "let a = 9;\nlet b = 2;\n");
    }

    #[test]
    fn shifts_uniform_indentation_on_unique_multiline_block() {
        let original = "mod m {\n    fn hi() {\n        println!(\"hi\");\n    }\n}\n";
        let (start, end, rep) = find_tolerant_single_replacement(
            original,
            "fn hi() {\n    println!(\"hi\");\n}",
            "fn hi() {\n    println!(\"bye\");\n}",
        )
        .unwrap();
        let updated = format!("{}{}{}", &original[..start], rep, &original[end..]);
        assert_eq!(
            updated,
            "mod m {\n    fn hi() {\n        println!(\"bye\");\n    }\n}\n"
        );
    }

    #[test]
    fn rejects_ambiguous_multiple_matches() {
        let original = "let a = 1;  \nlet a = 1;\t\n";
        assert!(find_tolerant_single_replacement(original, "let a = 1;", "let a = 2;").is_none());
    }
}
