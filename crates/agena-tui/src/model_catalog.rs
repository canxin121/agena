//! Display state and reducer for the model-catalog workbench.
//!
//! The application supplies catalog rows and performs the concrete query and
//! refresh effects. This module owns display-only selection, query/page state,
//! and the keyboard-to-effect policy.

use crossterm::event::KeyEvent;

use agena_tui_components::{
    DetailTextLine, DetailTextSpec, SelectableListState, build_detail_text,
};
use ratatui::text::Text;

use crate::keymap::{KeyAction, KeyContext, resolve};

/// An opaque model-catalog row prepared by the application boundary.
///
/// The TUI intentionally stores only display data and an opaque stable key.
/// API catalog resources remain on the application side of that boundary.
#[derive(Debug, Clone)]
pub struct ModelCatalogItem {
    pub key: String,
    pub label: String,
    pub subtitle: String,
    pub detail: ModelCatalogDetail,
}

/// Read-only, localized detail content for a selected catalog row.
#[derive(Debug, Clone, Default)]
pub struct ModelCatalogDetail {
    pub lines: Vec<DetailTextLine<'static>>,
}

impl ModelCatalogDetail {
    /// Builds formatted ratatui `Text` for this model catalog detail block.
    pub fn text(&self) -> Text<'static> {
        build_detail_text(self.lines.iter().cloned(), &DetailTextSpec::label_width(14))
    }
}

#[derive(Debug, Clone)]
/// Presentation state of the model catalog.
pub struct ModelCatalogPresentation {
    pub title: String,
    pub footer: String,
    query: String,
    total: usize,
    offset: usize,
    limit: usize,
    loading: bool,
    list: SelectableListState<ModelCatalogItem>,
}

impl ModelCatalogPresentation {
    /// Creates a new `ModelCatalogPresentation` with title, footer, and page size `limit`.
    pub fn new(title: impl Into<String>, footer: impl Into<String>, limit: usize) -> Self {
        Self {
            title: title.into(),
            footer: footer.into(),
            query: String::new(),
            total: 0,
            offset: 0,
            limit: limit.max(1),
            loading: true,
            list: SelectableListState::new(Vec::new(), 0),
        }
    }

    /// Returns the active model catalog search query string.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Returns the total number of matching models reported by the backend.
    pub fn total(&self) -> usize {
        self.total
    }

    /// Returns the current pagination offset into the catalog.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Returns the number of items requested per catalog page.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Returns `true` while a catalog page or refresh request is in flight.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Returns the underlying `SelectableListState` of loaded catalog items.
    pub fn list(&self) -> &SelectableListState<ModelCatalogItem> {
        &self.list
    }

    /// Returns the currently selected `ModelCatalogItem`, if any.
    pub fn selected_item(&self) -> Option<&ModelCatalogItem> {
        self.list.selected_item()
    }

    /// Starts a new search query from offset 0 and returns the load effect.
    pub fn begin_query(&mut self, query: impl Into<String>) -> ModelCatalogEffect {
        self.query = query.into();
        self.offset = 0;
        self.list.selected = 0;
        self.loading = true;
        ModelCatalogEffect::LoadPage {
            query: self.query.clone(),
            offset: 0,
        }
    }

    /// Marks the catalog as loading and returns a refresh effect.
    pub fn begin_refresh(&mut self) -> ModelCatalogEffect {
        self.loading = true;
        ModelCatalogEffect::Refresh
    }

    /// Applies a fetched page of catalog items and updates total/offset state.
    pub fn apply_page(
        &mut self,
        items: Vec<ModelCatalogItem>,
        total: usize,
        offset: usize,
        limit: usize,
    ) {
        self.list.items = items;
        self.total = total;
        self.offset = offset;
        self.limit = limit.max(1);
        self.loading = false;
        self.list.clamp_selection();
    }

    /// Clears the loading flag when a page fetch fails or is discarded.
    pub fn reject_page(&mut self) {
        self.loading = false;
    }

    /// Resets pagination to the first page after a catalog refresh and returns the load effect.
    pub fn request_first_page_after_refresh(&mut self) -> ModelCatalogEffect {
        self.offset = 0;
        self.list.selected = 0;
        self.loading = true;
        ModelCatalogEffect::LoadPage {
            query: self.query.clone(),
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Effect produced by the model catalog.
pub enum ModelCatalogEffect {
    KeepOpen,
    Close,
    OpenSearch,
    Refresh,
    LoadPage { query: String, offset: usize },
}

/// Handles a key event on the model catalog browser and returns the resulting effect.
pub fn handle_key(
    presentation: &mut ModelCatalogPresentation,
    key: KeyEvent,
) -> ModelCatalogEffect {
    match resolve(KeyContext::ModelCatalog, key) {
        Some(KeyAction::Close) => ModelCatalogEffect::Close,
        Some(KeyAction::ModelCatalogSearch) => ModelCatalogEffect::OpenSearch,
        Some(KeyAction::Refresh) => presentation.begin_refresh(),
        Some(KeyAction::PageUp) if presentation.offset > 0 => {
            let offset = presentation.offset.saturating_sub(presentation.limit);
            presentation.offset = offset;
            presentation.list.selected = 0;
            presentation.loading = true;
            ModelCatalogEffect::LoadPage {
                query: presentation.query.clone(),
                offset,
            }
        }
        Some(KeyAction::PageDown)
            if presentation.offset + presentation.list.items.len() < presentation.total =>
        {
            let offset = presentation.offset.saturating_add(presentation.limit);
            presentation.offset = offset;
            presentation.list.selected = 0;
            presentation.loading = true;
            ModelCatalogEffect::LoadPage {
                query: presentation.query.clone(),
                offset,
            }
        }
        Some(KeyAction::MoveUp) => {
            presentation.list.move_selection(-1);
            ModelCatalogEffect::KeepOpen
        }
        Some(KeyAction::MoveDown) => {
            presentation.list.move_selection(1);
            ModelCatalogEffect::KeepOpen
        }
        _ => ModelCatalogEffect::KeepOpen,
    }
}
