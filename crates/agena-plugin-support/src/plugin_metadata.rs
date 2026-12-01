//! Presentation helpers shared by the bundled plugin declarations.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// Embed a plugin's declared SVG in its manifest, so every client receives the
/// same artwork without a dependency on a Web-specific plugin-ID table.
pub fn icon(svg: &str) -> String {
    format!("data:image/svg+xml;base64,{}", STANDARD.encode(svg))
}
