//! Presentation vocabulary for the usage dashboard.
//!
//! Fetching usage data and navigating to a session remain application effects.
//! This module owns only the display tabs, sortable metrics, semantic controls,
//! and their stable labels.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::i18n::I18n;
use crate::performance::{PerformanceSummary, format_duration_ms, format_token_rate};
use agena_domain::format_usage_count;
use agena_tui_components::text::{
    display_width, format_display_column, truncate_display_text_with_suffix,
};
use unicode_width::UnicodeWidthStr;

/// Usage-dashboard data view selected by the terminal user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageDashboardView {
    #[default]
    Overview,
    Daily,
    Providers,
    Models,
    Sessions,
}

impl UsageDashboardView {
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Daily,
        Self::Providers,
        Self::Models,
        Self::Sessions,
    ];

    /// Cycles to another `UsageDashboardView` offset by `delta` with wrap-around.
    pub fn cycle(self, delta: isize) -> Self {
        let index = Self::ALL
            .iter()
            .position(|view| *view == self)
            .unwrap_or_default();
        let next = (index as isize + delta).rem_euclid(Self::ALL.len() as isize) as usize;
        Self::ALL[next]
    }
}

/// Metric used to order usage-dashboard rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageDashboardSort {
    #[default]
    Cost,
    Tokens,
    Requests,
}

impl UsageDashboardSort {
    /// Advances to the next `UsageDashboardSort` criterion.
    pub fn next(self) -> Self {
        match self {
            Self::Cost => Self::Tokens,
            Self::Tokens => Self::Requests,
            Self::Requests => Self::Cost,
        }
    }
}

/// Semantic terminal control for the usage-dashboard reducer/effect adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageDashboardControl {
    Period,
    View,
    Provider,
    Model,
    Subagents,
    Sort,
    Refresh,
}

/// Pure usage-dashboard presentation state. Runtime query results and
/// application navigation effects intentionally stay outside this type.
#[derive(Debug, Clone, Default)]
pub struct UsageDashboardPresentation {
    pub view: UsageDashboardView,
    pub sort: UsageDashboardSort,
    pub include_subagents: bool,
    pub provider_filter: Option<String>,
    pub model_filter: Option<String>,
    pub selected: usize,
    pub scroll: usize,
}

/// Intent returned by the presentation reducer for an application adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageDashboardEffect {
    None,
    CyclePeriod,
    Reload,
}

/// Display-only usage totals. The application projects its Runtime query
/// result into this type before it reaches the terminal presentation layer.
#[derive(Debug, Clone, Default)]
pub struct UsageDashboardTotals {
    pub requests: u64,
    pub sessions: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub cache_read_tokens: u64,
    pub tool_use_tokens: u64,
    pub other_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_rate: f64,
    pub total_cost_usd: f64,
    pub recorded_cost_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
    pub billable_unit_kinds: u64,
    pub unpriced_billable_units: f64,
    pub performance: PerformanceSummary,
}

/// An optional application navigation target carried by an otherwise
/// display-only usage row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageDashboardSessionLink {
    pub session_id: i64,
    pub title: String,
}

/// A single usage breakdown row rendered by the dashboard.
#[derive(Debug, Clone)]
pub struct UsageDashboardRow {
    pub label: String,
    pub totals: UsageDashboardTotals,
    pub session: Option<UsageDashboardSessionLink>,
}

/// The complete display projection consumed by the usage-dashboard renderer.
/// It deliberately contains no Runtime, storage, or domain query types.
#[derive(Debug, Clone, Default)]
pub struct UsageDashboardData {
    pub totals: UsageDashboardTotals,
    pub active_days: u64,
    pub average_cost_per_request_usd: f64,
    pub average_cost_per_active_day_usd: f64,
    pub peak_cost_usd: f64,
    pub peak_cost_date: Option<String>,
    pub daily: Vec<UsageDashboardRow>,
    pub providers: Vec<UsageDashboardRow>,
    pub models: Vec<UsageDashboardRow>,
    pub sessions: Vec<UsageDashboardRow>,
}

impl UsageDashboardData {
    /// Returns the number of breakdown rows available for `view`.
    pub fn row_count(&self, view: UsageDashboardView) -> usize {
        self.rows_for_view(view).len()
    }

    /// Returns the rows for `view` sorted according to `sort`.
    pub fn sorted_rows(
        &self,
        view: UsageDashboardView,
        sort: UsageDashboardSort,
    ) -> Vec<&UsageDashboardRow> {
        let mut rows = self.rows_for_view(view).iter().collect::<Vec<_>>();
        rows.sort_by(|left, right| usage_dashboard_sort_order(sort, &left.totals, &right.totals));
        rows
    }

    /// Returns the `UsageDashboardSessionLink` for the currently selected row, if applicable.
    pub fn selected_session(
        &self,
        presentation: &UsageDashboardPresentation,
    ) -> Option<&UsageDashboardSessionLink> {
        self.sorted_rows(UsageDashboardView::Sessions, presentation.sort)
            .get(presentation.selected)
            .and_then(|row| row.session.as_ref())
    }

    fn rows_for_view(&self, view: UsageDashboardView) -> &[UsageDashboardRow] {
        match view {
            UsageDashboardView::Overview => &[],
            UsageDashboardView::Daily => &self.daily,
            UsageDashboardView::Providers => &self.providers,
            UsageDashboardView::Models => &self.models,
            UsageDashboardView::Sessions => &self.sessions,
        }
    }
}

/// Compares two `UsageDashboardTotals` records according to `sort`.
pub fn usage_dashboard_sort_order(
    sort: UsageDashboardSort,
    left: &UsageDashboardTotals,
    right: &UsageDashboardTotals,
) -> std::cmp::Ordering {
    match sort {
        UsageDashboardSort::Cost => right
            .total_cost_usd
            .partial_cmp(&left.total_cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal),
        UsageDashboardSort::Tokens => right.total_tokens.cmp(&left.total_tokens),
        UsageDashboardSort::Requests => right.requests.cmp(&left.requests),
    }
    .then(right.requests.cmp(&left.requests))
}

impl UsageDashboardPresentation {
    /// Creates a `UsageDashboardPresentation` with subagent usage included by default.
    pub fn new() -> Self {
        Self {
            include_subagents: true,
            ..Self::default()
        }
    }

    /// Reduces a semantic control into local presentation state and a query
    /// intent. `available_models` is `(provider_id, model_id)` so model
    /// filtering remains consistent with the active provider filter.
    pub fn activate(
        &mut self,
        control: UsageDashboardControl,
        available_providers: &[String],
        available_models: &[(String, String)],
    ) -> UsageDashboardEffect {
        let effect = match control {
            UsageDashboardControl::Period => UsageDashboardEffect::CyclePeriod,
            UsageDashboardControl::View => {
                self.view = self.view.cycle(1);
                UsageDashboardEffect::None
            }
            UsageDashboardControl::Provider => {
                cycle_provider_filter(self, available_providers, 1);
                UsageDashboardEffect::Reload
            }
            UsageDashboardControl::Model => {
                cycle_model_filter(self, available_models, 1);
                UsageDashboardEffect::Reload
            }
            UsageDashboardControl::Subagents => {
                self.include_subagents = !self.include_subagents;
                UsageDashboardEffect::Reload
            }
            UsageDashboardControl::Sort => {
                self.sort = self.sort.next();
                UsageDashboardEffect::None
            }
            UsageDashboardControl::Refresh => UsageDashboardEffect::Reload,
        };
        self.reset_selection();
        effect
    }

    /// Moves the selected row index by `delta` within `row_count`.
    pub fn move_selection(&mut self, row_count: usize, delta: isize) {
        if row_count == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, row_count as isize - 1) as usize;
    }

    /// Clamps the selected row index to remain within `row_count`.
    pub fn clamp_selection(&mut self, row_count: usize) {
        self.selected = self.selected.min(row_count.saturating_sub(1));
    }

    /// Resets row selection and scroll offset back to zero.
    pub fn reset_selection(&mut self) {
        self.selected = 0;
        self.scroll = 0;
    }
}

fn cycle_provider_filter(
    presentation: &mut UsageDashboardPresentation,
    available_providers: &[String],
    delta: isize,
) {
    let mut choices = Vec::with_capacity(available_providers.len() + 1);
    choices.push(None);
    choices.extend(available_providers.iter().cloned().map(Some));
    let index = choices
        .iter()
        .position(|choice| choice == &presentation.provider_filter)
        .unwrap_or_default();
    let next = (index as isize + delta).rem_euclid(choices.len() as isize) as usize;
    presentation.provider_filter = choices[next].clone();
    presentation.model_filter = None;
}

fn cycle_model_filter(
    presentation: &mut UsageDashboardPresentation,
    available_models: &[(String, String)],
    delta: isize,
) {
    let mut choices = Vec::with_capacity(available_models.len() + 1);
    choices.push(None);
    for (provider, model) in available_models {
        if presentation
            .provider_filter
            .as_ref()
            .is_some_and(|selected| selected != provider)
        {
            continue;
        }
        let model = Some(model.clone());
        if !choices.contains(&model) {
            choices.push(model);
        }
    }
    let index = choices
        .iter()
        .position(|choice| choice == &presentation.model_filter)
        .unwrap_or_default();
    let next = (index as isize + delta).rem_euclid(choices.len() as isize) as usize;
    presentation.model_filter = choices[next].clone();
}

/// Returns the localized label for a `UsageDashboardView`.
pub fn usage_dashboard_view_label(i18n: &I18n, view: UsageDashboardView) -> String {
    i18n.text(match view {
        UsageDashboardView::Overview => "usage-view-overview",
        UsageDashboardView::Daily => "usage-view-daily",
        UsageDashboardView::Providers => "usage-view-providers",
        UsageDashboardView::Models => "usage-view-models",
        UsageDashboardView::Sessions => "usage-view-sessions",
    })
}

/// Returns the localized label for a `UsageDashboardSort`.
pub fn usage_dashboard_sort_label(i18n: &I18n, sort: UsageDashboardSort) -> String {
    i18n.text(match sort {
        UsageDashboardSort::Cost => "usage-sort-cost",
        UsageDashboardSort::Tokens => "usage-sort-tokens",
        UsageDashboardSort::Requests => "usage-sort-requests",
    })
}

/// Renders the complete usage-dashboard presentation from the display-only
/// projection supplied by the application adapter.
#[allow(clippy::too_many_arguments)]
pub fn render_usage_dashboard(
    frame: &mut Frame<'_>,
    area: Rect,
    period_label: &str,
    loading: bool,
    error: Option<&str>,
    presentation: &UsageDashboardPresentation,
    data: Option<&UsageDashboardData>,
    i18n: &I18n,
) {
    let title = i18n.text(if loading {
        "usage-title-refreshing"
    } else {
        "usage-title"
    });
    let inner = agena_tui_components::render_framed_surface(
        frame,
        area,
        agena_tui_components::SurfaceMode::Route,
        &agena_tui_components::FramedSurfaceSpec {
            title: title.into(),
            target_width: area.width,
            target_height: area.height,
        },
    )
    .inner;
    if inner.width < 30 || inner.height < 10 {
        frame.render_widget(
            Paragraph::new(i18n.text("usage-to-small")).alignment(Alignment::Center),
            inner,
        );
        return;
    }
    let metric_height = if inner.width >= 96 { 5 } else { 4 };
    let performance_lines = data
        .map(|data| {
            performance_lines(
                &data.totals.performance,
                inner.width.saturating_sub(2),
                i18n,
            )
        })
        .unwrap_or_default();
    let performance_height = if data.is_some() && presentation.view == UsageDashboardView::Overview
    {
        (performance_lines.len() as u16 + 2).min(inner.height.saturating_sub(14))
    } else {
        0
    };
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Length(metric_height),
            Constraint::Length(performance_height),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(inner);
    render_usage_header(frame, sections[0], period_label, presentation, i18n);
    render_usage_metrics(frame, sections[1], data, i18n);
    if performance_height > 0 {
        frame.render_widget(
            Paragraph::new(performance_lines).block(
                Block::default()
                    .title(format!(" {} ", i18n.text("usage-performance-title")))
                    .borders(Borders::ALL),
            ),
            sections[2],
        );
    }
    render_usage_content(frame, sections[3], presentation, data, error, i18n);
    render_usage_footer(frame, sections[4], presentation, data, i18n);
}

fn performance_lines(
    performance: &PerformanceSummary,
    width: u16,
    i18n: &I18n,
) -> Vec<Line<'static>> {
    let metrics = [
        (
            "usage-performance-tps",
            format_token_rate(performance.tokens_per_second),
        ),
        (
            "usage-performance-ttft",
            format_duration_ms(performance.average_ttft_ms),
        ),
        (
            "usage-performance-latency",
            format_duration_ms(performance.average_duration_ms),
        ),
        (
            "usage-performance-generation",
            format_duration_ms(performance.average_generation_ms),
        ),
        (
            "usage-performance-e2e",
            format_token_rate(performance.end_to_end_tokens_per_second),
        ),
        (
            "usage-performance-p95-latency",
            format_duration_ms(performance.p95_duration_ms),
        ),
        (
            "usage-performance-p95-ttft",
            format_duration_ms(performance.p95_ttft_ms),
        ),
    ];
    let mut lines = Vec::new();
    let mut line = String::new();
    for (key, value) in metrics {
        let metric = format!("{} {value}", i18n.text(key));
        if !line.is_empty() && line.width() + 3 + metric.width() > usize::from(width) {
            lines.push(Line::from(std::mem::take(&mut line)));
        }
        if !line.is_empty() {
            line.push_str(" · ");
        }
        line.push_str(&metric);
    }
    if !line.is_empty() {
        lines.push(Line::from(line));
    }
    let coverage = i18n.text_args(
        "usage-performance-coverage",
        &crate::fl_args!(
            "count" => format_usage_count(performance.request_count),
            "ttft" => format_usage_count(performance.ttft_count),
            "speed" => format_usage_count(performance.generation_count),
            "throughput" => format_usage_count(performance.throughput_count),
        ),
    );
    lines.push(Line::from(Span::styled(
        truncate_display_text_with_suffix(&coverage, usize::from(width), "…"),
        Style::default().fg(agena_tui_components::theme::muted_color()),
    )));
    lines
}

fn render_usage_header(
    frame: &mut Frame<'_>,
    area: Rect,
    period_label: &str,
    presentation: &UsageDashboardPresentation,
    i18n: &I18n,
) {
    let palette = agena_tui_components::theme::active_palette();
    let all = i18n.text("usage-filter-all");
    let provider = presentation
        .provider_filter
        .clone()
        .unwrap_or_else(|| all.clone());
    let model = presentation.model_filter.clone().unwrap_or(all);
    let agents = i18n.text(if presentation.include_subagents {
        "usage-filter-subagents-included"
    } else {
        "usage-filter-subagents-excluded"
    });
    let shortcut = Style::default()
        .fg(palette.accent)
        .add_modifier(Modifier::BOLD);
    let value = Style::default().fg(palette.muted);
    let controls = vec![
        Span::styled("Ctrl+P", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args(
                    "usage-filter-period",
                    &crate::fl_args!("period" => period_label)
                )
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+B", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args(
                    "usage-filter-view",
                    &crate::fl_args!("view" => usage_dashboard_view_label(i18n, presentation.view))
                )
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+O", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args(
                    "usage-filter-provider",
                    &crate::fl_args!("provider" => provider)
                )
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+L", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args("usage-filter-model", &crate::fl_args!("model" => model))
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+A", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args(
                    "usage-filter-subagents",
                    &crate::fl_args!("state" => agents)
                )
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+S", shortcut),
        Span::styled(
            format!(
                " {}",
                i18n.text_args(
                    "usage-filter-sort",
                    &crate::fl_args!("sort" => usage_dashboard_sort_label(i18n, presentation.sort))
                )
            ),
            value,
        ),
        Span::raw("  ·  "),
        Span::styled("Ctrl+R", shortcut),
        Span::styled(format!(" {}", i18n.text("usage-filter-refresh")), value),
    ];
    let controls = agena_tui_components::line_plain_text(&Line::from(controls));
    agena_tui_components::render_shortcut_footer(
        frame,
        area,
        &format!("{controls} · {}", i18n.text("usage-footer")),
    );
}

fn render_usage_metrics(
    frame: &mut Frame<'_>,
    area: Rect,
    data: Option<&UsageDashboardData>,
    i18n: &I18n,
) {
    let Some(data) = data else {
        frame.render_widget(
            Paragraph::new(i18n.text("usage-loading"))
                .alignment(Alignment::Center)
                .block(Block::default().borders(Borders::ALL)),
            area,
        );
        return;
    };
    let totals = &data.totals;
    let values = [
        (
            i18n.text("usage-total-cost"),
            format_cost(totals.total_cost_usd),
            i18n.text_args(
                "usage-cost-line",
                &crate::fl_args!(
                    "recorded" => format_cost(totals.recorded_cost_usd),
                    "estimated" => format_cost(totals.estimated_cost_usd)
                ),
            ),
            agena_tui_components::theme::warning_color(),
        ),
        (
            i18n.text("usage-tokens"),
            format_usage_count(totals.total_tokens),
            i18n.text_args(
                "usage-tokens-line",
                &crate::fl_args!(
                    "input" => format_usage_count(totals.input_tokens),
                    "output" => format_usage_count(totals.output_tokens),
                    "reasoning" => format_usage_count(totals.reasoning_tokens)
                ),
            ),
            agena_tui_components::theme::accent_color(),
        ),
        (
            i18n.text("usage-requests"),
            format_usage_count(totals.requests),
            i18n.text_args(
                "usage-average-cost",
                &crate::fl_args!("cost" => format_cost(data.average_cost_per_request_usd)),
            ),
            agena_tui_components::theme::info_color(),
        ),
        (
            i18n.text("usage-sessions"),
            format_usage_count(totals.sessions),
            i18n.text_args(
                "usage-active-days",
                &crate::fl_args!("count" => format_usage_count(data.active_days)),
            ),
            agena_tui_components::theme::special_color(),
        ),
        (
            i18n.text("usage-cache-hit"),
            format_percent(totals.cache_hit_rate),
            i18n.text_args(
                "usage-cache-line",
                &crate::fl_args!(
                    "read" => format_usage_count(totals.cache_read_tokens),
                    "write" => format_usage_count(totals.cache_write_tokens),
                    "write_5m" => format_usage_count(totals.cache_write_5m_tokens),
                    "write_1h" => format_usage_count(totals.cache_write_1h_tokens)
                ),
            ),
            agena_tui_components::theme::success_color(),
        ),
    ];
    if area.width < 96 {
        let spans = values
            .iter()
            .enumerate()
            .flat_map(|(index, (label, value, _, color))| {
                (index > 0)
                    .then(|| Span::raw("  │  "))
                    .into_iter()
                    .chain([
                        Span::styled(
                            format!("{label} "),
                            Style::default().fg(agena_tui_components::theme::muted_color()),
                        ),
                        Span::styled(
                            value.clone(),
                            Style::default().fg(*color).add_modifier(Modifier::BOLD),
                        ),
                    ])
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(Line::from(spans))
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(Block::default().borders(Borders::ALL)),
            area,
        );
        return;
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Ratio(1, 5); 5])
        .split(area);
    for ((label, value, detail, color), column) in values.iter().zip(columns.iter()) {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    label.clone(),
                    Style::default().fg(agena_tui_components::theme::muted_color()),
                )),
                Line::from(Span::styled(
                    value.clone(),
                    Style::default().fg(*color).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    detail.clone(),
                    Style::default().fg(agena_tui_components::theme::muted_color()),
                )),
            ])
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL)),
            *column,
        );
    }
}

fn render_usage_content(
    frame: &mut Frame<'_>,
    area: Rect,
    presentation: &UsageDashboardPresentation,
    data: Option<&UsageDashboardData>,
    error: Option<&str>,
    i18n: &I18n,
) {
    if let Some(error) = error {
        frame.render_widget(
            Paragraph::new(format!(
                "{}\n\n{error}\n\n{}",
                i18n.text("usage-error-body"),
                i18n.text("usage-error-hint")
            ))
            .alignment(Alignment::Center)
            .style(Style::default().fg(agena_tui_components::theme::danger_color()))
            .block(
                Block::default()
                    .title(format!(" {} ", i18n.text("usage-error-badge")))
                    .borders(Borders::ALL),
            ),
            area,
        );
        return;
    }
    let Some(data) = data else {
        frame.render_widget(
            Paragraph::new(i18n.text("usage-collecting"))
                .alignment(Alignment::Center)
                .block(Block::default().borders(Borders::ALL)),
            area,
        );
        return;
    };
    if presentation.view == UsageDashboardView::Overview {
        render_usage_overview(frame, area, data, i18n);
    } else {
        let title = match presentation.view {
            UsageDashboardView::Daily => i18n.text("usage-breakdown-daily"),
            UsageDashboardView::Providers => i18n.text("usage-breakdown-provider"),
            UsageDashboardView::Models => i18n.text("usage-breakdown-model"),
            UsageDashboardView::Sessions => i18n.text("usage-breakdown-session"),
            UsageDashboardView::Overview => unreachable!(),
        };
        render_usage_table(
            frame,
            area,
            &format!(" {title} "),
            data.sorted_rows(presentation.view, presentation.sort)
                .as_slice(),
            presentation,
            i18n,
        );
    }
}

fn render_usage_overview(
    frame: &mut Frame<'_>,
    area: Rect,
    data: &UsageDashboardData,
    i18n: &I18n,
) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);
    render_overview_rows(
        frame,
        columns[0],
        &format!(" {} ", i18n.text("usage-daily-activity")),
        &data.daily,
        true,
        i18n,
    );
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(columns[1]);
    render_overview_rows(
        frame,
        right[0],
        &format!(" {} ", i18n.text("usage-by-provider")),
        &data.providers,
        false,
        i18n,
    );
    render_overview_rows(
        frame,
        right[1],
        &format!(" {} ", i18n.text("usage-by-model")),
        &data.models,
        false,
        i18n,
    );
}

fn render_overview_rows(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    rows: &[UsageDashboardRow],
    daily: bool,
    i18n: &I18n,
) {
    let visible = if daily {
        rows.iter()
            .rev()
            .take(area.height.saturating_sub(2) as usize)
            .collect::<Vec<_>>()
    } else {
        rows.iter()
            .take(area.height.saturating_sub(2) as usize)
            .collect::<Vec<_>>()
    };
    let max_cost = visible
        .iter()
        .map(|row| row.totals.total_cost_usd)
        .fold(0.0_f64, f64::max);
    let bar_width = if daily {
        area.width.saturating_sub(35).clamp(4, 24) as usize
    } else {
        6
    };
    let name_width = area.width.saturating_sub(23).max(8) as usize;
    let rows = if daily {
        visible.into_iter().rev().collect::<Vec<_>>()
    } else {
        visible
    };
    let lines = rows
        .into_iter()
        .map(|row| {
            Line::from(vec![
                Span::styled(
                    if daily {
                        format!("{} ", compact_date(&row.label))
                    } else {
                        format_display_column(&row.label, name_width, "…")
                    },
                    Style::default().fg(agena_tui_components::theme::info_color()),
                ),
                Span::styled(
                    bar(row.totals.total_cost_usd, max_cost, bar_width),
                    Style::default().fg(agena_tui_components::theme::accent_color()),
                ),
                Span::styled(
                    format!(" {:>9}", format_cost(row.totals.total_cost_usd)),
                    Style::default().fg(agena_tui_components::theme::warning_color()),
                ),
                Span::raw(if daily {
                    format!(" {:>8}", format_usage_count(row.totals.total_tokens))
                } else {
                    String::new()
                }),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(if lines.is_empty() {
            vec![Line::from(i18n.text("usage-empty"))]
        } else {
            lines
        })
        .block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
}

fn render_usage_table(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    rows: &[&UsageDashboardRow],
    presentation: &UsageDashboardPresentation,
    i18n: &I18n,
) {
    let detail_lines = rows
        .get(presentation.selected)
        .map(|row| performance_lines(&row.totals.performance, area.width.saturating_sub(2), i18n))
        .unwrap_or_default();
    let detail_height = (detail_lines.len() as u16).min(area.height.saturating_sub(4));
    let visible = area.height.saturating_sub(3 + detail_height) as usize;
    let start = presentation
        .selected
        .saturating_sub(visible.saturating_sub(1) / 2)
        .min(rows.len().saturating_sub(visible));
    let wide = area.width >= 112;
    let compact = area.width < 78;
    let extra_width = if wide { 31 } else { 0 };
    let name_width = if compact {
        area.width.saturating_sub(21).max(4) as usize
    } else {
        area.width.saturating_sub(59 + extra_width).max(10) as usize
    };
    let bar_width = area
        .width
        .saturating_sub((name_width + 43) as u16 + extra_width)
        .clamp(4, 18) as usize;
    let max_metric = rows
        .iter()
        .map(|row| metric_value(presentation.sort, &row.totals))
        .fold(0.0_f64, f64::max);
    let right_aligned_header = |key: &str, width: usize| {
        let label = truncate_display_text_with_suffix(&i18n.text(key), width, "…");
        format!(
            "{}{label}",
            " ".repeat(width.saturating_sub(display_width(&label)))
        )
    };
    let name = i18n.text("usage-column-name");
    let mut header = vec![format_display_column(&name, name_width, "…")];
    if !compact {
        header.push(" ".repeat(bar_width));
    }
    header.push(right_aligned_header("usage-column-cost", 10));
    if compact {
        header.push(right_aligned_header("usage-column-tps", 7));
    } else {
        header.extend([
            right_aligned_header("usage-column-tokens", 10),
            right_aligned_header("usage-column-requests", 7),
            right_aligned_header("usage-column-cache", 7),
        ]);
        if wide {
            header.extend([
                right_aligned_header("usage-column-tps", 9),
                right_aligned_header("usage-column-ttft", 9),
                right_aligned_header("usage-column-latency", 10),
            ]);
        }
    }
    let mut lines = vec![Line::from(Span::styled(
        header.join(" "),
        Style::default().fg(agena_tui_components::theme::muted_color()),
    ))];
    for (index, row) in rows.iter().enumerate().skip(start).take(visible) {
        agena_tui_components::pointer::register(
            Rect::new(
                area.x.saturating_add(1),
                area.y.saturating_add(2 + (index - start) as u16),
                area.width.saturating_sub(2),
                1,
            ),
            Some(agena_tui_components::pointer::PointerAction::List {
                panel: 0,
                index,
                selected: presentation.selected,
            }),
            None,
        );
        let selected = index == presentation.selected;
        let style = if selected {
            let palette = agena_tui_components::theme::active_palette();
            Style::default()
                .fg(palette.selection_fg)
                .bg(palette.selection_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let label_width = name_width.saturating_sub(2);
        let name = format_display_column(&row.label, label_width, "…");
        let text = if compact {
            format!(
                "{} {name} {:>10} {:>7}",
                if selected { "›" } else { " " },
                format_cost(row.totals.total_cost_usd),
                format_token_rate(row.totals.performance.tokens_per_second),
            )
        } else {
            let mut text = format!(
                "{} {name} {} {:>10} {:>10} {:>7} {:>7}",
                if selected { "›" } else { " " },
                bar(
                    metric_value(presentation.sort, &row.totals),
                    max_metric,
                    bar_width
                ),
                format_cost(row.totals.total_cost_usd),
                format_usage_count(row.totals.total_tokens),
                format_usage_count(row.totals.requests),
                format_percent(row.totals.cache_hit_rate),
            );
            if wide {
                text.push_str(&format!(
                    " {:>9} {:>9} {:>10}",
                    format_token_rate(row.totals.performance.tokens_per_second),
                    format_duration_ms(row.totals.performance.average_ttft_ms),
                    format_duration_ms(row.totals.performance.average_duration_ms),
                ));
            }
            text
        };
        lines.push(Line::from(Span::styled(text, style)));
    }
    if rows.is_empty() {
        lines.push(Line::from(i18n.text("usage-empty-filtered")));
    }
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
    if detail_height > 0 {
        frame.render_widget(
            Paragraph::new(detail_lines)
                .style(Style::default().fg(agena_tui_components::theme::muted_color())),
            Rect::new(
                area.x.saturating_add(1),
                area.bottom().saturating_sub(1 + detail_height),
                area.width.saturating_sub(2),
                detail_height,
            ),
        );
    }
}

fn render_usage_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    presentation: &UsageDashboardPresentation,
    data: Option<&UsageDashboardData>,
    i18n: &I18n,
) {
    let mut hints = i18n.text("usage-footer-rows");
    if presentation.view == UsageDashboardView::Sessions {
        hints.push_str(&format!("  {}", i18n.text("usage-footer-open-session")));
    }
    let range = data
        .map(|data| {
            let mut summary = i18n.text_args(
                "usage-days-summary",
                &crate::fl_args!(
                    "days" => data.active_days,
                    "average" => format_cost(data.average_cost_per_active_day_usd),
                    "peak" => format_cost(data.peak_cost_usd),
                    "date" => data.peak_cost_date.as_deref().unwrap_or("—")
                ),
            );
            if data.totals.unpriced_requests > 0 {
                summary.push_str(&format!(
                    " · {}",
                    i18n.text_args(
                        "usage-unpriced-requests",
                        &crate::fl_args!("count" => format_usage_count(data.totals.unpriced_requests))
                    )
                ));
            }
            summary
        })
        .unwrap_or_default();
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(
                hints,
                Style::default().fg(agena_tui_components::theme::muted_color()),
            )),
            Line::from(Span::styled(
                range,
                Style::default().fg(agena_tui_components::theme::muted_color()),
            )),
        ]),
        area,
    );
}

fn metric_value(sort: UsageDashboardSort, totals: &UsageDashboardTotals) -> f64 {
    match sort {
        UsageDashboardSort::Cost => totals.total_cost_usd,
        UsageDashboardSort::Tokens => totals.total_tokens as f64,
        UsageDashboardSort::Requests => totals.requests as f64,
    }
}

fn bar(value: f64, max: f64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let filled = if max <= 0.0 {
        0
    } else {
        ((value / max) * width as f64)
            .round()
            .clamp(0.0, width as f64) as usize
    };
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

fn format_cost(value: f64) -> String {
    if value >= 1_000.0 {
        format!("${value:.0}")
    } else if value >= 10.0 {
        format!("${value:.2}")
    } else {
        format!("${value:.4}")
    }
}
fn format_percent(ratio: f64) -> String {
    format!("{:.1}%", ratio * 100.0)
}
fn compact_date(value: &str) -> &str {
    value.get(5..).unwrap_or(value)
}

#[cfg(test)]
mod usage_width_tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn measured_performance_remains_visible_in_narrow_and_wide_tables() {
        let row = UsageDashboardRow {
            label: "模型 👩‍💻".repeat(12),
            totals: UsageDashboardTotals {
                total_tokens: 2_500_000_123,
                performance: PerformanceSummary {
                    request_count: 4_000,
                    ttft_count: 2,
                    generation_count: 1,
                    throughput_count: 3,
                    average_duration_ms: Some(2_500.0),
                    average_ttft_ms: Some(450.0),
                    average_generation_ms: Some(2_000.0),
                    tokens_per_second: Some(45.6),
                    end_to_end_tokens_per_second: Some(36.4),
                    p95_duration_ms: Some(3_000.0),
                    p95_ttft_ms: Some(600.0),
                },
                ..Default::default()
            },
            session: None,
        };
        for width in [32_u16, 80, 120] {
            for locale in ["en-US", "zh-CN", "zh-TW"] {
                let i18n = I18n::resolve(Some(locale), None);
                let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
                terminal
                    .draw(|frame| {
                        render_usage_table(
                            frame,
                            frame.area(),
                            "",
                            &[&row],
                            &UsageDashboardPresentation::default(),
                            &i18n,
                        );
                    })
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let text = (0..14)
                    .map(|y| {
                        (0..width)
                            .map(|x| buffer[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                for value in [
                    "45.6", "450 ms", "2.50 s", "2.00 s", "36.4", "3.00 s", "600 ms",
                ] {
                    assert!(
                        text.contains(value),
                        "{locale} width {width}: missing {value}\n{text}"
                    );
                }
                assert!(!text.contains("Unknown localization key"));
                if width >= 80 {
                    assert!(text.contains("2.5b"), "{locale} width {width}: {text}");
                }
                if locale == "en-US" && width >= 80 {
                    let without_isolates = text.replace(['\u{2068}', '\u{2069}'], "");
                    for sample in ["4k timed", "2 TTFT", "1 TPS", "3 E2E"] {
                        assert!(without_isolates.contains(sample), "{sample}: {text}");
                    }
                }
                for y in 1..13 {
                    assert_eq!(
                        buffer[(width - 1, y)].symbol(),
                        "│",
                        "{locale} width {width}"
                    );
                }
            }
        }
    }

    #[test]
    fn missing_performance_has_placeholders_in_every_locale() {
        for &(locale, _) in crate::i18n::SUPPORTED_LOCALES {
            let i18n = I18n::resolve(Some(locale), None);
            let lines = performance_lines(&PerformanceSummary::default(), 78, &i18n);
            let text = lines
                .iter()
                .map(agena_tui_components::line_plain_text)
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(text.matches('—').count(), 7, "{locale}: {text}");
            assert!(!text.contains("Unknown localization key"), "{locale}");
            assert!(lines.iter().all(|line| line.width() <= 78), "{locale}");
        }
    }

    #[test]
    fn localized_usage_headers_align_with_metric_columns_and_clip_long_titles() {
        let row = UsageDashboardRow {
            label: "界面 👩‍💻".to_owned(),
            totals: UsageDashboardTotals {
                total_cost_usd: 1.0,
                total_tokens: 123,
                requests: 7,
                cache_hit_rate: 0.5,
                ..Default::default()
            },
            session: None,
        };
        for &(locale, _) in crate::i18n::SUPPORTED_LOCALES {
            let i18n = I18n::resolve(Some(locale), None);
            let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render_usage_table(
                        frame,
                        area,
                        "",
                        &[&row],
                        &UsageDashboardPresentation::default(),
                        &i18n,
                    );
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert!(
                i18n.text("usage-column-name")
                    .starts_with(buffer[(1, 1)].symbol()),
                "{locale}"
            );
            assert!(
                (22..=39).all(|x| buffer[(x, 1)].symbol() == " "),
                "{locale}"
            );
            for (key, start, end) in [
                ("usage-column-cost", 40_u16, 49_u16),
                ("usage-column-tokens", 51, 60),
                ("usage-column-requests", 62, 68),
                ("usage-column-cache", 70, 76),
            ] {
                // A CJK glyph occupies two cells, with its text stored only in
                // the first. Compare occupied display columns, not char indexes.
                for y in [1, 2] {
                    let right_edge = (start..=end)
                        .filter_map(|x| {
                            let symbol = buffer[(x, y)].symbol();
                            if symbol.trim().is_empty() {
                                None
                            } else {
                                Some(x + symbol.width() as u16 - 1)
                            }
                        })
                        .max();
                    assert_eq!(right_edge, Some(end), "{locale} {key} row {y}");
                    assert_eq!(buffer[(end + 1, y)].symbol(), " ", "{locale} {key} row {y}");
                }
                if i18n.text(key).width() > usize::from(end - start + 1) {
                    assert_eq!(buffer[(end, 1)].symbol(), "…", "{locale} {key}");
                }
            }
        }
    }

    #[test]
    fn narrow_usage_table_uses_the_same_single_cell_ellipsis_for_names() {
        let i18n = I18n::resolve(Some("es-ES"), None);
        let row = UsageDashboardRow {
            label: "abcdef".into(),
            totals: UsageDashboardTotals::default(),
            session: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(25, 5)).unwrap();
        terminal
            .draw(|frame| {
                render_usage_table(
                    frame,
                    frame.area(),
                    "",
                    &[&row],
                    &UsageDashboardPresentation::default(),
                    &i18n,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 1)].symbol(), "n");
        assert_eq!(buffer[(4, 1)].symbol(), "…");
        assert_eq!(buffer[(3, 2)].symbol(), "a");
        assert_eq!(buffer[(4, 2)].symbol(), "…");
    }

    #[test]
    fn usage_rows_align_metrics_for_ascii_cjk_and_joined_emoji() {
        let i18n = I18n::english();
        for label in ["a".repeat(30), "界".repeat(30), "👩‍💻".repeat(30)] {
            let row = UsageDashboardRow {
                label,
                totals: UsageDashboardTotals {
                    total_cost_usd: 1.0,
                    ..Default::default()
                },
                session: None,
            };
            for table in [false, true] {
                let width = if table { 80 } else { 40 };
                let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
                terminal
                    .draw(|frame| {
                        let area = frame.area();
                        if table {
                            render_usage_table(
                                frame,
                                area,
                                "",
                                &[&row],
                                &UsageDashboardPresentation::default(),
                                &i18n,
                            );
                        } else {
                            render_overview_rows(
                                frame,
                                area,
                                "",
                                std::slice::from_ref(&row),
                                false,
                                &i18n,
                            );
                        }
                    })
                    .unwrap();
                let y = if table { 2 } else { 1 };
                let buffer = terminal.backend().buffer();
                let first_bar = (1..width - 1)
                    .find(|x| buffer[(*x, y)].symbol() == "█")
                    .unwrap();
                assert_eq!(first_bar, if table { 23 } else { 18 }, "{}", row.label);
                assert!((1..first_bar).all(|x| !buffer[(x, y)].symbol().ends_with('\u{200d}')));
            }
        }
    }
}
