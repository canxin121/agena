# Single-Port HTML Preview Architecture

## 1. Overview and Motivation

Agena's existing [Web Preview](web-preview.md) (L0) isolates running development servers on random capability hostnames (`http://p-<random>.localhost:<port>/` locally, or `https://p-<random>.<AGENA_PREVIEW_ORIGIN>/` remotely). While host-level isolation is ideal for full-origin web applications that rely on root-relative paths, cookies, and storage, it has two practical gaps:

1. **Static HTML artifacts have no dev server**: Users frequently inspect standalone or multi-file HTML outputs (reports, diagrams, prototypes, exported bundles) directly from the **Files** workbench or inline inside **Chat** messages. Spinning up a process and requiring subdomain routing for a static directory adds unnecessary latency and operational complexity.
2. **Remote deployments without wildcard DNS**: In self-hosted, tunneled, or reverse-proxied environments where wildcard DNS and wildcard TLS (`*.preview.example.com`) are not configured, remote preview sessions previously failed with a configuration error whenever `AGENA_PREVIEW_ORIGIN` was unset.

This document specifies Agena's **single-port `/_preview/{token}/{*path}` architecture**, introducing two complementary tiers on top of the existing L0 isolated-origin gateway:

- **L1 (`static-path`)**: Short-lived, token-bound static directory leases served directly from Agena's single HTTP port for Files and Chat inline HTML previews.
- **L2 (`proxy-path`)**: Single-port HTTP + WebSocket reverse proxy for remote preview sessions (when `AGENA_PREVIEW_ORIGIN` is not configured) and ad-hoc running web service previews (`http://<ip>:<port>[/path]`) embedded inline in Chat via `agena-preview`.

Both tiers preserve Agena's core security boundary: **preview documents never share an origin with the workbench and never receive control API credentials**.

---

## 2. Tiered Preview Architecture

| Tier | Mode | URL Shape | Isolation Mechanism | Primary Use Cases |
| --- | --- | --- | --- | --- |
| **L0** | `origin` | `http://p-<rand>.localhost:<port>/` or `https://p-<rand>.<preview-origin>/` | Separate browser origin via random subdomain | Local dev servers; remote deployments with `AGENA_PREVIEW_ORIGIN` + wildcard DNS/TLS |
| **L1** | `static-path` | `/_preview/{token}/{encodedEntryPath}` | Opaque `null` origin via response CSP `sandbox` (without `allow-same-origin`) | Files panel HTML preview; Chat inline HTML artifact preview |
| **L2** | `proxy-path` | `/_preview/{token}/` | Opaque `null` origin via response CSP `sandbox` (without `allow-same-origin`) | Remote dev-server preview fallback when `AGENA_PREVIEW_ORIGIN` is unset; ad-hoc Chat inline previews (`agena-preview` `url:`) of running `http://<ip>:<port>[/path]` services |

### Request Dispatch Order

All preview traffic is intercepted by the gateway middleware **before** control API authentication, API routing, and the workbench SPA static fallback:

```text
Incoming HTTP / WS Request
  │
  ├─ 1. Host matches preview subdomain (p-<rand>.*) ──► L0 Isolated-Origin Proxy
  │       └─ Invalid / expired / revoked host ────────► 403 Forbidden (no fallthrough)
  │
  ├─ 2. Path starts with /_preview/{token}/...
  │       ├─ Token matches L1 StaticDir lease ────────► L1 Static File Server
  │       ├─ Token matches L2 ProxyUpstream grant ────► L2 Single-Port HTTP/WS Proxy
  │       └─ Unknown / expired / revoked token ───────► 403 Forbidden (no fallthrough)
  │
  ├─ 3. Origin header check on control routes
  │       └─ Origin is a preview origin OR "null"
  │          (excluding MCP OAuth consent form) ──────► 403 Forbidden
  │
  └─ 4. Normal Control API (Bearer auth) / Workbench SPA
```

A request targeting `/_preview/...` can **never** fall through to `/api/v1/*`, `/auth/*`, or the workbench `index.html` fallback.

---

## 3. API Contracts

All lease management endpoints live under the authenticated control API (`/api/v1/workbench/preview/...`) and require the normal control bearer token when authentication is enabled. Serving requests under `/_preview/{token}/{*path}` do **not** require or accept the control bearer token; the high-entropy `{token}` is the sole bearer capability.

### 3.1 L1 Static Lease Endpoints

#### Create Static Lease

`POST /api/v1/workbench/preview/static/access`

**Request Body:**

```json
{
  "rootDir": "/abs/path/to/workspace",
  "entryPath": "reports/index.html",
  "workbenchOrigin": "https://agena.example.com"
}
```

- `rootDir`: Canonical directory root that bounds all file reads for this lease.
- `entryPath`: Relative path (POSIX-style) to the entry HTML document inside `rootDir`. Must not escape `rootDir` or target blocked sensitive paths.
- `workbenchOrigin`: Origin of the embedding workbench (used for `frame-ancestors`).

**Response (`200 OK`):**

```json
{
  "url": "/_preview/{token}/{encodedEntryPath}",
  "baseUrl": "/_preview/{token}/{encodedEntryDir}/",
  "token": "<high-entropy-token>",
  "expiresAt": 1735689600000,
  "mode": "static-path"
}
```

- `url`: Relative single-port path to the entry document with each path segment percent-encoded.
- `baseUrl`: Relative single-port directory base path ending with `/`, enabling relative resolution of sibling CSS, JS, images, and data assets.
- `token`: Opaque random capability token bound to the lease.
- `expiresAt`: Expiration timestamp in Unix milliseconds.
- `mode`: Always `"static-path"`.

#### Renew Static Lease

`POST /api/v1/workbench/preview/static/{token}/renew`

Extends the lease TTL without changing `token`, `url`, or `baseUrl`, preventing iframe reloads during active viewing.

**Response (`200 OK`):**

```json
{
  "expiresAt": 1735691400000
}
```

Returns `404` or `403` if the token is unknown, expired, or already revoked.

#### Revoke Static Lease

`DELETE /api/v1/workbench/preview/static/{token}`

Immediately invalidates the lease. Subsequent requests to `/_preview/{token}/...` return `403 Forbidden`.

**Response (`200 OK`):**

```json
{
  "ok": true
}
```

### 3.2 L2 Remote Single-Port Fallback Endpoint

`POST /api/v1/workbench/preview/sessions/{id}/access`

**Request Body (unchanged):**

```json
{
  "backendOrigin": "https://remote.example.com",
  "workbenchOrigin": "https://remote.example.com"
}
```

**Fallback Selection Rule:**

1. If `AGENA_PREVIEW_ORIGIN` is configured: issue an L0 isolated-origin grant (`https://p-<rand>.<preview-origin>/`, `mode: "origin"`).
2. Else if the resolved backend authority is loopback (`localhost`, `127.0.0.1`, `::1`): issue an L0 local isolated-origin grant (`http://p-<rand>.localhost:<port>/`, `mode: "origin"`).
3. Else (remote `backendOrigin` without `AGENA_PREVIEW_ORIGIN`): issue an L2 single-port path grant (`mode: "proxy-path"`):

```json
{
  "url": "/_preview/{token}/",
  "expiresAt": 1735689600000,
  "generation": "<sha256-run-generation>",
  "mode": "proxy-path"
}
```

The L2 grant remains bound to the preview session's `generation` and `instance_id`. Stopping, restarting, updating, renaming, or deleting the session immediately revokes the `/_preview/{token}/` grant.

### 3.3 L2 Ad-Hoc Target Proxy Lease Endpoint

`POST /api/v1/workbench/preview/target/access`

Creates a short-lived single-port L2 (`proxy-path`) lease for a running HTTP/HTTPS web service (`http://<ip>:<port>[/path]` on localhost or a reachable remote network host) without requiring a managed preview session first. This endpoint powers inline `agena-preview` `url:` cards in Chat so remote clients can view local or internal services through Agena's single port rather than receiving unreachable `127.0.0.1:<port>` links.

**Request Body:**

```json
{
  "targetUrl": "http://127.0.0.1:8080/dashboard",
  "workbenchOrigin": "https://agena.example.com"
}
```

- `targetUrl`: Absolute `http://` or `https://` URL pointing to the running service (including optional initial path and query string). Rejects non-HTTP(S) schemes, embedded userinfo credentials (`user:pass@host`), and Agena's own control listening port (preventing self-proxying loops to `/api/v1/*`).
- `workbenchOrigin`: Origin of the embedding workbench (used for `frame-ancestors`).

**Response (`200 OK`):**

```json
{
  "url": "/_preview/{token}/dashboard",
  "token": "<high-entropy-token>",
  "expiresAt": 1735689600000,
  "mode": "proxy-path"
}
```

- `url`: Relative single-port path under `/_preview/{token}/...` preserving the target's initial path and query string.
- `token`: Opaque random capability token bound to the ad-hoc proxy lease.
- `expiresAt`: Expiration timestamp in Unix milliseconds.
- `mode`: Always `"proxy-path"`.

Ad-hoc target leases follow the same bounded TTL, visibility-aware renewal, and explicit revocation semantics as L1 static leases; revoking or expiring the token immediately returns `403 Forbidden` on `/_preview/{token}/...`.

---

## 4. Gateway Serving & Proxy Behavior (`/_preview/{token}/{*path}`)

### 4.1 L1 `StaticDir` Serving

- **Relative Asset Resolution**: Serves HTML entry documents alongside sibling CSS, JS, ES modules, fonts, images, SVG, JSON, and media files located under `rootDir`.
- **HTTP Range Requests (`206 Partial Content`)**: Supports byte-range requests (`Range: bytes=start-end`) with `Accept-Ranges: bytes`, `Content-Range`, and `Content-Length` so audio, video, and large assets stream properly.
- **MIME Typing**: Determines `Content-Type` from file extension with strict `X-Content-Type-Options: nosniff` so browsers never MIME-sniff untrusted files into executable HTML/JS.
- **Filesystem Containment**:
  - Rejects `..` path segments (both raw and percent-encoded `%2e%2e`) and NUL bytes.
  - Canonicalizes the resolved target path and verifies `canonical_target.starts_with(&canonical_root)` so symlinks cannot escape `rootDir`.
  - Denies sensitive path components anywhere in the requested path, including `.git` and `.env` (and `.env.*` variants).
  - Rejects non-regular files (such as FIFOs or device nodes).

### 4.2 L2 `ProxyUpstream` Serving

- **HTTP Proxying**: Strips the `/_preview/{token}` prefix and forwards the remaining path and query string to the validated upstream URL — either a loopback upstream for managed preview sessions (`127.0.0.1` / `localhost` / `::1`) or an approved `http`/`https` target created via `POST /api/v1/workbench/preview/target/access` (loopback or remote network host, never Agena's own control listening port, never containing userinfo credentials).
- **WebSocket Proxying**: Supports `Upgrade: websocket` over `/_preview/{token}/...` (e.g., HMR, live reload, interactive apps), forwarding subprotocols and monitoring grant validity/revocation while connected.
- **Revocation Guard**: Streams HTTP responses and WebSocket frames under the same revocation watch used by L0; deleting or stopping the preview session (or revoking an ad-hoc target lease) aborts in-flight streams and rejects new requests with `403 Forbidden`.

---

## 5. Security Model and Isolation Invariants

Because L1 and L2 serve preview content on the same host and port as the Agena workbench, **origin isolation is enforced cryptographically by capability tokens and at the browser level by CSP sandboxing**:

| Surface | Required Headers / Enforcement | Rationale |
| --- | --- | --- |
| **HTML & SVG responses** (`text/html`, `application/xhtml+xml`, `image/svg+xml`) | `Content-Security-Policy` containing `sandbox` **without** `allow-same-origin`, plus `frame-ancestors <workbenchOrigin> 'self'`<br>`X-Content-Type-Options: nosniff`<br>`Referrer-Policy: no-referrer` | Forces the document into a unique opaque (`null`) origin even when opened directly in a new tab. Prevents reading workbench `localStorage`, `IndexedDB`, cookies, or parent DOM. |
| **Non-HTML subresources** (CSS, JS, images, fonts, binary/Range assets) | `Access-Control-Allow-Origin: *`<br>`Cross-Origin-Resource-Policy: cross-origin`<br>`X-Content-Type-Options: nosniff`<br>`Referrer-Policy: no-referrer` | A sandboxed opaque-origin document treats same-port subresources (ES modules, `fetch()`, fonts, canvas images) as cross-origin; CORS/CORP headers allow legitimate subresource loads while the unguessable `{token}` prevents unauthorized discovery. |
| **Invalid / expired / revoked `/_preview/{token}/...`** | `403 Forbidden` (short-circuit in gateway middleware) | Guarantees zero fallthrough to control APIs or workbench SPA routes. |
| **Control API requests with `Origin: null`** | `403 Forbidden` (except the narrow MCP OAuth consent form POST) | Prevents sandboxed opaque-origin preview scripts from making authenticated or unauthenticated (password-disabled) state-changing requests to the control API. |

### Defense in Depth for Embedded Iframes

The workbench iframe rendering L1/L2 URLs additionally sets the HTML `sandbox` attribute without `allow-same-origin` (e.g., `sandbox="allow-scripts allow-forms allow-downloads allow-popups"`). Even if a user opens the preview URL directly in a top-level browser tab (where the iframe attribute does not apply), the server's `Content-Security-Policy: sandbox ...` header still enforces the opaque origin.

---

## 6. Lease Lifecycle and Resource Bounds

- **Token Generation**: Cryptographically random URL-safe token per lease (128+ bits of entropy).
- **Default TTL**: 30 minutes from creation or last renewal, matching L0 grant semantics.
- **Renewal**: Active workbench viewers renew periodically (e.g., every 10 minutes while the tab/panel is visible) via `POST /api/v1/workbench/preview/static/{token}/renew` (L1) or `POST /api/v1/workbench/preview/sessions/{id}/access` (L2).
- **Revocation**: Closing a preview panel, switching files, unmounting a chat preview card, or stopping/deleting a preview session calls `DELETE /api/v1/workbench/preview/static/{token}` (L1) or revokes session grants (L2).
- **Capacity & Restart Semantics**: Leases are stored in memory with a bounded maximum capacity (evicting expired entries first). Server restarts clear all in-memory leases cleanly.

---

## 7. Frontend Integration (Files, Chat, and Workspace Preview)

### 7.1 Files Workbench HTML Preview

- Selecting an `.html` or `.htm` file in the Files workbench offers a **Preview** toggle alongside source editing.
- Opening preview requests a static lease via `POST /api/v1/workbench/preview/static/access` with `rootDir` set to the active workspace root, `entryPath` set to the file's workspace-relative path, and `workbenchOrigin` set to `window.location.origin`.
- The viewer mounts an `<iframe :src="lease.url" sandbox="allow-scripts allow-forms allow-downloads allow-popups">`, starts a visibility-aware renewal timer, and revokes the lease via `DELETE /api/v1/workbench/preview/static/{token}` on file switch, close, or unmount.
- Editing and saving the file triggers a targeted iframe reload without needing to mint a new token.

### 7.2 Chat Inline HTML Preview

Assistant replies can display webpages inline inside Chat using three complementary fenced-block forms:

1. **Inline HTML snippets** (```` ```html ```` / ```` ```htm ````): Small self-contained HTML documents rendered directly inside a sandboxed `srcdoc` iframe (without `allow-same-origin`).
2. **Workspace HTML files** (```` ```agena-preview ```` with `path:`): Multi-file reports, demos, or prototypes backed by the L1 static lease API (`POST /api/v1/workbench/preview/static/access`). Supports `path` (relative to the active workspace or absolute), optional `rootDir`, `title`, and `height`:

   ```text
   ```agena-preview
   path: reports/index.html
   title: Benchmark Report
   height: 520
   ```
   ```

3. **Running web services** (```` ```agena-preview ```` with `url:`): Live `http://<ip>:<port>[/path]` (or `https://`) services on localhost or a remote network host, backed by the L2 ad-hoc target proxy lease API (`POST /api/v1/workbench/preview/target/access`). Proxies traffic over Agena's single port so remote clients can interact with local or internal services without broken `127.0.0.1:<port>` links. Supports `url`, optional `title`, and `height`:

   ```text
   ```agena-preview
   url: http://127.0.0.1:8080/dashboard
   title: Local Dashboard
   height: 600
   ```
   ```

Each card manages its own lease lifecycle: acquires on expand/mount, renews while visible, supports "Open in new tab" (safe because the server enforces CSP `sandbox` on HTML/SVG), and revokes on collapse/unmount.

### 7.3 Workspace Preview Panel (L2 Fallback)

- `packages/agena-web/src/features/workspacePreview` inspects `mode` in the access response (`"origin"` vs `"proxy-path"`).
- When `mode === "proxy-path"`, the iframe loads the returned `/_preview/{token}/` path with `sandbox` without `allow-same-origin` and displays a subtle indicator that single-port fallback mode is active (recommending `AGENA_PREVIEW_ORIGIN` if the app requires full-origin cookies or storage).

---

## 8. Known Trade-offs and Limitations

- **Opaque Origin Restrictions (L1 & L2)**: Because `allow-same-origin` is intentionally omitted, `localStorage`, `sessionStorage`, `IndexedDB`, and same-origin cookies are unavailable inside L1/L2 sandboxed documents. Apps needing full browser storage should use L0 (`localhost` or `AGENA_PREVIEW_ORIGIN`).
- **Root-Relative Asset Paths in L2 (`proxy-path`)**: Applications that hardcode root-relative URLs like `/assets/main.js` rather than relative paths (`./assets/main.js`) or configurable base paths will resolve against `/` instead of `/_preview/{token}/` unless configured with a base path or served via L0 (`AGENA_PREVIEW_ORIGIN`).

---

## 9. Verification

Real-process integration coverage lives in `apps/agena/tests/scenarios/html_preview.rs` (using `TestAgena` against the compiled `agena` server binary):

1. **L1 StaticDir happy path & lifecycle**: Lease creation (`mode: "static-path"`, `url`, `baseUrl`, `token`, `expiresAt`), anonymous serving of HTML, SVG, CSS, JS, and `Range: bytes=...` (`206 Partial Content`), CSP `sandbox` without `allow-same-origin` + `nosniff` + `no-referrer` on HTML/SVG, `Access-Control-Allow-Origin: *` + `Cross-Origin-Resource-Policy: cross-origin` on subresources, renewal (`POST .../renew`), and revocation (`DELETE ...` -> `403`).
2. **L1 Security & isolation boundaries**: Rejection of raw `..` and encoded `%2e%2e` path traversal, symlink escape outside `rootDir`, sensitive paths (`.git/config`, `.env`), invalid/unknown tokens returning `403` without control/SPA fallthrough, and `Origin: null` requests to control APIs returning `403`.
3. **L2 Remote single-port proxy fallback**: Remote `backendOrigin` (`https://remote.example.com`) without `AGENA_PREVIEW_ORIGIN` returning `mode: "proxy-path"` with `/_preview/{token}/`, proxying HTTP responses and WebSocket echo traffic to a local loopback upstream, enforcing sandbox CSP on HTML, and revoking with `403` after session deletion.

Run the targeted system test suite from the repository root:

```bash
cargo test --locked -p agena --test system scenarios::html_preview
```
