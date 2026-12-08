//! Transcript block, operation, and request rendering helpers.

mod message_render;
mod operation_render;

/// Renders a structured `ContentDocument` into `RenderedLine` rows.
pub fn render_content_document(
    document: &agena_domain::ContentDocument,
    out: &mut Vec<crate::RenderedLine>,
    width: u16,
    i18n: &agena_tui::i18n::I18n,
) {
    operation_render::render_operation_blocks(&document.blocks, out, width, i18n);
}
mod request_render;

pub use self::message_render::*;
