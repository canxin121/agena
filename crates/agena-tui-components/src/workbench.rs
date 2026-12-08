//! Workbench widget: content area with overlays.

use std::{borrow::Cow, cmp::max};

use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    text::Text,
};

use crate::{
    Editor, EditorDialogSpec, EditorDialogState, InputDialogState, WorkbenchFrameSpec,
    bordered_text_height,
    layout::{
        SurfaceMode, VerticalSectionSize, adaptive_detail_split, estimated_horizontal_panel_widths,
        should_stack_detail_layout, split_vertical_sections, top_aligned_panel_rect,
        top_aligned_vertical_areas,
    },
    panels::{
        BoundedListPanelHeight, ListPanelState, TextPanelSpec, render_list_panel_state,
        render_text_panel,
    },
    render_editor_dialog, render_workbench_frame,
};

#[derive(Clone)]
/// A text section of the workbench.
pub struct WorkbenchTextSection<'a> {
    pub title: Cow<'a, str>,
    pub body: Text<'a>,
    pub min_body_height: u16,
    pub max_body_height: u16,
    pub wrap: bool,
}

impl<'a> WorkbenchTextSection<'a> {
    /// Creates a `WorkbenchTextSection` with title and body `Text`.
    pub fn new(
        title: Cow<'a, str>,
        body: Text<'a>,
        min_body_height: u16,
        max_body_height: u16,
    ) -> Self {
        Self {
            title,
            body,
            min_body_height,
            max_body_height,
            wrap: true,
        }
    }

    /// Configures whether text inside this workbench section wraps at panel edges.
    pub fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    fn resolve_height(&self, width: u16) -> u16 {
        if self.wrap {
            bordered_text_height(
                &self.body,
                width,
                self.min_body_height,
                self.max_body_height,
            )
        } else {
            u16::try_from(self.body.lines.len())
                .unwrap_or(u16::MAX)
                .max(1)
                .clamp(self.min_body_height, self.max_body_height)
                .saturating_add(2)
        }
    }
}

struct TwoPaneWorkbenchSpec<'a> {
    pub title: Cow<'a, str>,
    pub summary: Option<Cow<'a, str>>,
    pub footer: Cow<'a, str>,
    pub footer_max_height: u16,
    pub target_width: u16,
    pub left_panel_width: u16,
    pub left_min_width: Option<u16>,
    pub right_min_width: Option<u16>,
    pub left_panel_state: ListWorkbenchPanelState<'a>,
    pub right_sections: Vec<WorkbenchTextSection<'a>>,
}

/// Spec of a workbench overlay dialog.
pub struct WorkbenchOverlayDialogSpec<'a> {
    pub(crate) dialog: EditorDialogSpec<'a>,
    pub(crate) input: &'a Editor,
}

/// Source of workbench overlays.
pub trait WorkbenchOverlaySource {
    fn to_workbench_overlay_dialog_spec<'a>(&'a self) -> WorkbenchOverlayDialogSpec<'a>;
}

/// Spec of the list workbench dialog.
pub struct ListWorkbenchDialogSpec<'a> {
    pub title: Cow<'a, str>,
    pub summary: Option<Cow<'a, str>>,
    pub footer: Cow<'a, str>,
    pub footer_max_height: u16,
    pub target_width: u16,
    pub left_panel_width: u16,
    pub left_min_width: Option<u16>,
    pub right_min_width: Option<u16>,
    pub left_panel_state: ListWorkbenchPanelState<'a>,
    pub right_sections: Vec<WorkbenchTextSection<'a>>,
    pub overlay: Option<WorkbenchOverlayDialogSpec<'a>>,
}

/// `ListPanelState` specialized with `BoundedListPanelHeight` for list workbenches.
pub type ListWorkbenchPanelState<'a> = ListPanelState<'a, BoundedListPanelHeight>;

const MIN_TWO_PANE_DETAIL_WIDTH: u16 = 28;
const MIN_SECTIONED_CONTENT_WIDTH: u16 = 32;

impl<'a> ListWorkbenchDialogSpec<'a> {
    /// Creates a `ListWorkbenchDialogSpec` with title, footer, list panel, and detail sections.
    pub fn new(
        title: Cow<'a, str>,
        footer: Cow<'a, str>,
        left_panel_state: ListWorkbenchPanelState<'a>,
        right_sections: Vec<WorkbenchTextSection<'a>>,
    ) -> Self {
        Self {
            title,
            summary: None,
            footer,
            footer_max_height: 2,
            target_width: 140,
            left_panel_width: 36,
            left_min_width: None,
            right_min_width: None,
            left_panel_state,
            right_sections,
            overlay: None,
        }
    }

    /// Sets an optional header summary string on this list workbench dialog.
    pub fn summary(mut self, summary: Option<Cow<'a, str>>) -> Self {
        self.summary = summary;
        self
    }

    /// Sets the preferred target width of this list workbench dialog.
    pub fn target_width(mut self, target_width: u16) -> Self {
        self.target_width = target_width;
        self
    }

    /// Sets the maximum row height allocated to the dialog footer.
    pub fn footer_max_height(mut self, height: u16) -> Self {
        self.footer_max_height = height.max(1);
        self
    }

    /// Sets a fixed column width for the left list panel.
    pub fn left_panel_width(mut self, left_panel_width: u16) -> Self {
        self.left_panel_width = left_panel_width;
        self
    }

    /// Configures minimum left and right widths for adaptive two-pane splitting.
    pub fn adaptive_panel_widths(mut self, left_min_width: u16, right_min_width: u16) -> Self {
        self.left_min_width = Some(left_min_width);
        self.right_min_width = Some(right_min_width);
        self
    }

    /// Attaches an optional modal overlay dialog to render above the workbench.
    pub fn overlay(mut self, overlay: Option<WorkbenchOverlayDialogSpec<'a>>) -> Self {
        self.overlay = overlay;
        self
    }
}

impl<'a> WorkbenchOverlayDialogSpec<'a> {
    /// Creates a `WorkbenchOverlayDialogSpec` backed by a workbench editor dialog.
    pub fn workbench_editor(
        title: Cow<'a, str>,
        prompt: Cow<'a, str>,
        footer: Cow<'a, str>,
        multiline: bool,
        input: &'a Editor,
    ) -> Self {
        Self {
            dialog: EditorDialogSpec {
                title,
                prompt,
                footer,
                target_width: if multiline { 96 } else { 78 },
                multiline,
                prompt_height_bounds: (1, 3),
                footer_height_bounds: (1, 2),
            },
            input,
        }
    }

    /// Creates a `WorkbenchOverlayDialogSpec` backed by a single-line input dialog.
    pub fn line_input(title: Cow<'a, str>, prompt: Cow<'a, str>, input: &'a Editor) -> Self {
        Self {
            dialog: EditorDialogSpec {
                title,
                prompt,
                footer: Cow::Borrowed(""),
                target_width: 76,
                multiline: false,
                prompt_height_bounds: (1, 2),
                footer_height_bounds: (0, 0),
            },
            input,
        }
    }

    /// Creates a `WorkbenchOverlayDialogSpec` from any `WorkbenchOverlaySource`.
    pub fn from_source<TSource>(source: &'a TSource) -> Self
    where
        TSource: WorkbenchOverlaySource + ?Sized,
    {
        source.to_workbench_overlay_dialog_spec()
    }

    /// Creates a `WorkbenchOverlayDialogSpec` from an `EditorDialogState`.
    pub fn from_editor_state<TAction>(editor: &'a EditorDialogState<TAction>) -> Self {
        Self::from_source(editor)
    }

    /// Creates a `WorkbenchOverlayDialogSpec` from an `InputDialogState`.
    pub fn from_input_state<TAction>(dialog: &'a InputDialogState<TAction>) -> Self {
        Self::from_source(dialog)
    }
}

impl<TAction> WorkbenchOverlaySource for EditorDialogState<TAction> {
    fn to_workbench_overlay_dialog_spec<'a>(&'a self) -> WorkbenchOverlayDialogSpec<'a> {
        WorkbenchOverlayDialogSpec::workbench_editor(
            Cow::Owned(self.title.clone()),
            Cow::Owned(self.prompt.clone()),
            Cow::Owned(self.footer.clone()),
            self.multiline,
            &self.input,
        )
    }
}

impl<TAction> WorkbenchOverlaySource for InputDialogState<TAction> {
    fn to_workbench_overlay_dialog_spec<'a>(&'a self) -> WorkbenchOverlayDialogSpec<'a> {
        WorkbenchOverlayDialogSpec::line_input(
            Cow::Owned(self.title.clone()),
            Cow::Owned(self.prompt.clone()),
            &self.input,
        )
    }
}

struct SectionedWorkbenchSpec<'a> {
    pub title: Cow<'a, str>,
    pub summary: Option<Cow<'a, str>>,
    pub footer: Cow<'a, str>,
    pub target_width: u16,
    pub nav_panel_width: u16,
    pub nav_panel_state: ListWorkbenchPanelState<'a>,
    pub section_panel: Option<WorkbenchTextSection<'a>>,
    pub items_panel_state: ListWorkbenchPanelState<'a>,
    pub detail_panel: WorkbenchTextSection<'a>,
}

/// Spec of the sectioned workbench dialog.
pub struct SectionedWorkbenchDialogSpec<'a> {
    pub title: Cow<'a, str>,
    pub summary: Option<Cow<'a, str>>,
    pub footer: Cow<'a, str>,
    pub target_width: u16,
    pub nav_panel_width: u16,
    pub nav_panel_state: ListWorkbenchPanelState<'a>,
    /// Optional overview above the items list. Screens whose navigation
    /// already names the selected section pass `None` and keep the height
    /// for the items and detail panels instead of repeating the heading.
    pub section_panel: Option<WorkbenchTextSection<'a>>,
    pub items_panel_state: ListWorkbenchPanelState<'a>,
    pub detail_panel: WorkbenchTextSection<'a>,
}

impl<'a> SectionedWorkbenchDialogSpec<'a> {
    /// Creates a `SectionedWorkbenchDialogSpec` with title, footer, navigation panel, and content.
    pub fn new(
        title: Cow<'a, str>,
        footer: Cow<'a, str>,
        nav_panel_state: ListWorkbenchPanelState<'a>,
        section_panel: WorkbenchTextSection<'a>,
        items_panel_state: ListWorkbenchPanelState<'a>,
        detail_panel: WorkbenchTextSection<'a>,
    ) -> Self {
        Self {
            title,
            summary: None,
            footer,
            target_width: 140,
            nav_panel_width: 24,
            nav_panel_state,
            section_panel: Some(section_panel),
            items_panel_state,
            detail_panel,
        }
    }

    /// Sets an optional header summary string on this sectioned workbench dialog.
    pub fn summary(mut self, summary: Option<Cow<'a, str>>) -> Self {
        self.summary = summary;
        self
    }

    /// Drop the overview text section so the items list starts directly under
    /// the workbench title. Use this when the navigation panel already names
    /// the selected section.
    pub fn without_section_panel(mut self) -> Self {
        self.section_panel = None;
        self
    }

    /// Sets the preferred target width of this sectioned workbench dialog.
    pub fn target_width(mut self, target_width: u16) -> Self {
        self.target_width = target_width;
        self
    }

    /// Sets the column width of the left navigation panel.
    pub fn navigation_width(mut self, nav_panel_width: u16) -> Self {
        self.nav_panel_width = nav_panel_width;
        self
    }
}

fn render_two_pane_workbench(
    frame: &mut Frame,
    area: Rect,
    surface: SurfaceMode,
    spec: &TwoPaneWorkbenchSpec<'_>,
) {
    let content_width = surface.content_width(area, spec.target_width);
    let stacked = spec.right_sections.is_empty()
        || match (spec.left_min_width, spec.right_min_width) {
            (Some(left_min), Some(right_min)) => {
                should_stack_detail_layout(content_width, left_min, right_min)
            }
            _ => should_stack_detail_layout(
                content_width,
                spec.left_panel_width,
                MIN_TWO_PANE_DETAIL_WIDTH,
            ),
        };
    let right_width = match (stacked, spec.left_min_width, spec.right_min_width) {
        (true, _, _) => content_width.saturating_sub(2).max(1),
        (false, Some(left_min), Some(right_min)) => {
            estimated_horizontal_panel_widths(content_width, left_min, right_min)
                .1
                .saturating_sub(2)
                .max(1)
        }
        _ => content_width.saturating_sub(spec.left_panel_width).max(1),
    };
    let left_panel_height = spec.left_panel_state.resolve_height();
    let right_section_heights = spec
        .right_sections
        .iter()
        .map(|section| section.resolve_height(right_width))
        .collect::<Vec<_>>();
    let right_total_height = right_section_heights.iter().copied().sum::<u16>();
    let content_height = if stacked {
        left_panel_height.saturating_add(right_total_height)
    } else {
        max(left_panel_height, right_total_height)
    };
    let workbench = render_workbench_frame(
        frame,
        area,
        surface,
        &WorkbenchFrameSpec::new(
            spec.title.clone(),
            spec.footer.clone(),
            spec.target_width,
            content_height,
        )
        .summary(spec.summary.clone())
        .footer_max_height(spec.footer_max_height),
    );
    let (list_area, section_areas) = if stacked {
        let mut heights = Vec::with_capacity(1 + right_section_heights.len());
        heights.push(left_panel_height);
        heights.extend(right_section_heights.iter().copied());
        let areas = match surface {
            SurfaceMode::Overlay => top_aligned_vertical_areas(workbench.body, &heights),
            SurfaceMode::Route => split_vertical_sections(
                workbench.body,
                &heights
                    .iter()
                    .enumerate()
                    .map(|(index, height)| {
                        if index == 0 {
                            VerticalSectionSize::Flexible(*height)
                        } else {
                            VerticalSectionSize::Fixed(*height)
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        };
        (areas[0], areas[1..].to_vec())
    } else {
        let content = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(match (spec.left_min_width, spec.right_min_width) {
                (Some(left_min), Some(right_min)) => {
                    adaptive_detail_split(workbench.body.width, left_min, right_min).to_vec()
                }
                _ => vec![
                    Constraint::Length(spec.left_panel_width),
                    Constraint::Min(1),
                ],
            })
            .split(workbench.body);
        let list_area = match surface {
            SurfaceMode::Overlay => top_aligned_panel_rect(content[0], left_panel_height),
            SurfaceMode::Route => content[0],
        };
        let section_areas = match surface {
            SurfaceMode::Overlay => top_aligned_vertical_areas(content[1], &right_section_heights),
            SurfaceMode::Route => split_vertical_sections(
                content[1],
                &right_section_heights
                    .iter()
                    .enumerate()
                    .map(|(index, height)| {
                        if index + 1 == right_section_heights.len() {
                            VerticalSectionSize::Flexible(*height)
                        } else {
                            VerticalSectionSize::Fixed(*height)
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        };
        (list_area, section_areas)
    };
    render_list_panel_state(frame, list_area, &spec.left_panel_state);

    for (section, section_area) in spec.right_sections.iter().zip(section_areas) {
        render_text_panel(
            frame,
            section_area,
            &TextPanelSpec {
                title: Some(section.title.clone()),
                body: &section.body,
                wrap: section.wrap,
                scroll: None,
                alignment: None,
            },
        );
    }
}

fn render_two_pane_workbench_dialog(
    frame: &mut Frame,
    area: Rect,
    surface: SurfaceMode,
    spec: &TwoPaneWorkbenchSpec<'_>,
    overlay: Option<WorkbenchOverlayDialogSpec<'_>>,
) {
    render_two_pane_workbench(frame, area, surface, spec);

    if let Some(overlay) = overlay {
        render_editor_dialog(
            frame,
            area,
            SurfaceMode::Overlay,
            &overlay.dialog,
            overlay.input,
        );
    }
}

/// Renders a list-and-detail workbench modal dialog into `area`.
pub fn render_list_workbench_dialog(
    frame: &mut Frame,
    area: Rect,
    surface: SurfaceMode,
    spec: &ListWorkbenchDialogSpec<'_>,
) {
    render_two_pane_workbench_dialog(
        frame,
        area,
        surface,
        &TwoPaneWorkbenchSpec {
            title: spec.title.clone(),
            summary: spec.summary.clone(),
            footer: spec.footer.clone(),
            footer_max_height: spec.footer_max_height,
            target_width: spec.target_width,
            left_panel_width: spec.left_panel_width,
            left_min_width: spec.left_min_width,
            right_min_width: spec.right_min_width,
            left_panel_state: spec.left_panel_state.clone(),
            right_sections: spec.right_sections.clone(),
        },
        spec.overlay
            .as_ref()
            .map(|overlay| WorkbenchOverlayDialogSpec {
                dialog: EditorDialogSpec {
                    title: overlay.dialog.title.clone(),
                    prompt: overlay.dialog.prompt.clone(),
                    footer: overlay.dialog.footer.clone(),
                    target_width: overlay.dialog.target_width,
                    multiline: overlay.dialog.multiline,
                    prompt_height_bounds: overlay.dialog.prompt_height_bounds,
                    footer_height_bounds: overlay.dialog.footer_height_bounds,
                },
                input: overlay.input,
            }),
    );
}

/// Renders a sectioned navigation workbench modal dialog into `area`.
pub fn render_sectioned_workbench_dialog(
    frame: &mut Frame,
    area: Rect,
    surface: SurfaceMode,
    spec: &SectionedWorkbenchDialogSpec<'_>,
) {
    render_sectioned_workbench(
        frame,
        area,
        surface,
        &SectionedWorkbenchSpec {
            title: spec.title.clone(),
            summary: spec.summary.clone(),
            footer: spec.footer.clone(),
            target_width: spec.target_width,
            nav_panel_width: spec.nav_panel_width,
            nav_panel_state: spec.nav_panel_state.clone(),
            section_panel: spec.section_panel.clone(),
            items_panel_state: spec.items_panel_state.clone(),
            detail_panel: spec.detail_panel.clone(),
        },
    );
}

fn render_sectioned_workbench(
    frame: &mut Frame,
    area: Rect,
    surface: SurfaceMode,
    spec: &SectionedWorkbenchSpec<'_>,
) {
    let content_width = surface.content_width(area, spec.target_width);
    let stacked = should_stack_detail_layout(
        content_width,
        spec.nav_panel_width,
        MIN_SECTIONED_CONTENT_WIDTH,
    );
    let right_width = if stacked {
        content_width
    } else {
        content_width.saturating_sub(spec.nav_panel_width)
    }
    .max(1);
    let nav_height = spec.nav_panel_state.resolve_height();
    let section_height = spec
        .section_panel
        .as_ref()
        .map_or(0, |section| section.resolve_height(right_width));
    let items_height = spec.items_panel_state.resolve_height();
    let detail_height = spec.detail_panel.resolve_height(right_width);
    let right_height = section_height
        .saturating_add(items_height)
        .saturating_add(detail_height);
    let content_height = if stacked {
        nav_height.saturating_add(right_height)
    } else {
        max(nav_height, right_height)
    };
    let workbench = render_workbench_frame(
        frame,
        area,
        surface,
        &WorkbenchFrameSpec::new(
            spec.title.clone(),
            spec.footer.clone(),
            spec.target_width,
            content_height,
        )
        .summary(spec.summary.clone()),
    );
    let (nav_area, right_area) = if stacked {
        let content = match surface {
            SurfaceMode::Overlay => {
                top_aligned_vertical_areas(workbench.body, &[nav_height, right_height])
            }
            SurfaceMode::Route => split_vertical_sections(
                workbench.body,
                &[
                    VerticalSectionSize::Fixed(nav_height),
                    VerticalSectionSize::Flexible(right_height),
                ],
            ),
        };
        (content[0], content[1])
    } else {
        let content = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(spec.nav_panel_width), Constraint::Min(1)])
            .split(workbench.body);
        let nav_area = match surface {
            SurfaceMode::Overlay => top_aligned_panel_rect(content[0], nav_height),
            SurfaceMode::Route => content[0],
        };
        (nav_area, content[1])
    };
    render_list_panel_state(frame, nav_area, &spec.nav_panel_state);

    let show_section_panel = spec.section_panel.is_some();
    let section_heights: Vec<u16> = if show_section_panel {
        vec![section_height, items_height, detail_height]
    } else {
        vec![items_height, detail_height]
    };
    let right_areas = match surface {
        SurfaceMode::Overlay => top_aligned_vertical_areas(right_area, &section_heights),
        SurfaceMode::Route => split_vertical_sections(
            right_area,
            &section_heights
                .iter()
                .enumerate()
                .map(|(index, height)| {
                    if index + 1 == section_heights.len() {
                        VerticalSectionSize::Flexible(*height)
                    } else {
                        VerticalSectionSize::Fixed(*height)
                    }
                })
                .collect::<Vec<_>>(),
        ),
    };
    let items_index = usize::from(show_section_panel);
    if let Some(section_panel) = spec.section_panel.as_ref() {
        render_text_panel(
            frame,
            right_areas[0],
            &TextPanelSpec {
                title: Some(section_panel.title.clone()),
                body: &section_panel.body,
                wrap: section_panel.wrap,
                scroll: None,
                alignment: None,
            },
        );
    }

    render_list_panel_state(frame, right_areas[items_index], &spec.items_panel_state);

    render_text_panel(
        frame,
        right_areas[items_index + 1],
        &TextPanelSpec {
            title: Some(spec.detail_panel.title.clone()),
            body: &spec.detail_panel.body,
            wrap: spec.detail_panel.wrap,
            scroll: None,
            alignment: None,
        },
    );
}
