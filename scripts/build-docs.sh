#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
DOC_DIR="${TARGET_DIR}/doc"

cd "${REPO_ROOT}"

cargo doc --workspace --no-deps "$@"

mkdir -p "${DOC_DIR}"
touch "${DOC_DIR}/.nojekyll"

cat > "${DOC_DIR}/index.html" <<'EOF'
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta http-equiv="refresh" content="0; url=agena_docs/index.html">
  <title>Agena Documentation Portal</title>
  <style>
    :root {
      color-scheme: light dark;
      --bg: #ffffff;
      --fg: #1f2328;
      --muted: #59636e;
      --card: #f6f8fa;
      --border: #d0d7de;
      --accent: #0969da;
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --bg: #0d1117;
        --fg: #e6edf3;
        --muted: #8b949e;
        --card: #161b22;
        --border: #30363d;
        --accent: #58a6ff;
      }
    }
    body {
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif;
      background: var(--bg);
      color: var(--fg);
      max-width: 760px;
      margin: 48px auto;
      padding: 0 24px;
      line-height: 1.6;
    }
    h1 { margin-bottom: 8px; }
    p { color: var(--muted); }
    a { color: var(--accent); text-decoration: none; }
    a:hover { text-decoration: underline; }
    .primary {
      display: inline-block;
      margin: 12px 0 24px;
      padding: 10px 16px;
      border: 1px solid var(--accent);
      border-radius: 6px;
      font-weight: 600;
    }
    .grid {
      display: grid;
      grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
      gap: 12px;
      margin-top: 16px;
    }
    .card {
      background: var(--card);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 12px 14px;
    }
    .card strong { display: block; margin-bottom: 4px; }
    .card span { font-size: 0.9em; color: var(--muted); }
  </style>
</head>
<body>
  <h1>Agena Documentation Portal</h1>
  <p>Redirecting to the unified architecture portal. If your browser does not redirect automatically, use the link below.</p>
  <a class="primary" href="agena_docs/index.html">Open Agena Docs Portal (agena_docs)</a>

  <h2>Core Crate Entrypoints</h2>
  <div class="grid">
    <div class="card">
      <strong><a href="agena_docs/guides/index.html">agena_docs::guides</a></strong>
      <span>Architecture, plugin, API, and developer guides</span>
    </div>
    <div class="card">
      <strong><a href="agena_runtime_session/index.html">agena_runtime_session</a></strong>
      <span>Session model, history, prompt assembly, and execution</span>
    </div>
    <div class="card">
      <strong><a href="agena_runtime/index.html">agena_runtime</a></strong>
      <span>Runtime primitives and application composition</span>
    </div>
    <div class="card">
      <strong><a href="agena_application/index.html">agena_application</a></strong>
      <span>Product use cases and application runtime handle</span>
    </div>
    <div class="card">
      <strong><a href="agena_api/index.html">agena_api</a></strong>
      <span>Shared HTTP/JSON Query &amp; Command API contracts</span>
    </div>
    <div class="card">
      <strong><a href="agena_api_server/index.html">agena_api_server</a></strong>
      <span>HTTP/WS/SSE/ACP server routes and composition</span>
    </div>
    <div class="card">
      <strong><a href="agena_plugin_sdk/index.html">agena_plugin_sdk</a></strong>
      <span>Async plugin SDK (in-process / cdylib / stdio / HTTP)</span>
    </div>
    <div class="card">
      <strong><a href="agena_bundled_plugins/index.html">agena_bundled_plugins</a></strong>
      <span>Bundled plugin registry and generated tools_docs</span>
    </div>
    <div class="card">
      <strong><a href="agena_tui_app/index.html">agena_tui_app</a></strong>
      <span>Terminal UI application and state machine</span>
    </div>
    <div class="card">
      <strong><a href="agena_storage_sqlite/index.html">agena_storage_sqlite</a></strong>
      <span>SQLite persistence and schema migrations</span>
    </div>
    <div class="card">
      <strong><a href="agena_domain/index.html">agena_domain</a></strong>
      <span>Stable, dependency-light domain values</span>
    </div>
    <div class="card">
      <strong><a href="agena_failure/index.html">agena_failure</a></strong>
      <span>Audience-aware failure semantics</span>
    </div>
  </div>
</body>
</html>
EOF

echo "Agena documentation portal generated at: ${DOC_DIR}/index.html"
