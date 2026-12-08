use super::super::{
    ConfigDiagnostic, ConfigGroupLayout, ConfigGroupView, ConfigOverviewCard, ConfigRowCell,
    ConfigRowView, ConfigSectionBody, ConfigSectionView, DiagnosticSeverity, Line, Modifier,
    PathSegment, PluginConfigFocus, PluginWorkbenchOverlay, PluginWorkbenchPlugin, Span, Style,
    Text, clean, fixed_columns, group_has_action_column, pad_to_width, path_display,
    plugin_uses_compact_config_layout, plugin_workbench_selection_highlight_style, row_visible,
    section_selected_row_cell,
};
pub(crate) fn config_editor_content(
    dialog: &PluginWorkbenchOverlay,
    plugin: &PluginWorkbenchPlugin,
    width: u16,
) -> (Text<'static>, Vec<(usize, usize)>) {
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    if let Some(section) = dialog.selected_section() {
        let highlight_selection = !plugin_uses_compact_config_layout(plugin)
            || dialog.config_focus == PluginConfigFocus::Editor;
        append_section_lines(
            &mut lines,
            &mut rows,
            dialog,
            section,
            width,
            highlight_selection,
        );
    } else {
        lines.push(Line::from(
            dialog.i18n.text("plugin-workbench-no-config-section"),
        ));
    }
    (Text::from(lines), rows)
}

pub(crate) fn append_section_lines(
    lines: &mut Vec<Line<'static>>,
    rows: &mut Vec<(usize, usize)>,
    dialog: &PluginWorkbenchOverlay,
    section: &ConfigSectionView,
    width: u16,
    highlight_selection: bool,
) {
    match &section.body {
        ConfigSectionBody::Overview {
            cards,
            lines: summary,
        } => {
            append_overview_section_lines(
                lines,
                dialog,
                cards.as_slice(),
                summary.as_slice(),
                width,
            );
        }
        ConfigSectionBody::Form { notice, groups } => {
            lines.push(Line::from(Span::styled(
                section.title.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            )));
            if let Some(notice) = notice.as_deref() {
                lines.push(Line::from(""));
                lines.push(Line::from(clean(notice)));
            }
            for group in groups {
                if !group
                    .rows
                    .iter()
                    .any(|row| row_visible(row, dialog.config_view))
                {
                    continue;
                }
                lines.push(Line::from(""));
                append_group_lines(
                    lines,
                    rows,
                    dialog,
                    section,
                    group,
                    width,
                    highlight_selection,
                );
            }
        }
    }
}

pub(crate) fn append_overview_section_lines(
    lines: &mut Vec<Line<'static>>,
    dialog: &PluginWorkbenchOverlay,
    cards: &[ConfigOverviewCard],
    summary: &[String],
    width: u16,
) {
    lines.push(Line::from(Span::styled(
        dialog.i18n.text("plugin-workbench-overview"),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        fixed_columns(
            &[
                (
                    dialog.i18n.text("plugin-workbench-column-section").as_str(),
                    12,
                ),
                (
                    dialog.i18n.text("plugin-workbench-column-summary").as_str(),
                    68,
                ),
                (
                    dialog.i18n.text("plugin-workbench-config-state").as_str(),
                    12,
                ),
            ],
            width,
        ),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    for card in cards {
        lines.push(Line::from(fixed_columns(
            &[
                (card.title.as_str(), 12),
                (card.summary.as_str(), 68),
                (card.issue_label.as_deref().unwrap_or(""), 12),
            ],
            width,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        dialog.i18n.text("plugin-workbench-config"),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    for line in summary {
        lines.push(Line::from(clean(line)));
    }
}

pub(crate) fn standard_config_row_line(
    setting: &str,
    type_display: &str,
    value: &str,
    default: &str,
    state: &str,
    width: u16,
) -> String {
    fixed_columns(
        &[
            (setting, 22),
            (type_display, 16),
            (value, 22),
            (default, 18),
            (state, 10),
        ],
        width,
    )
}

pub(crate) fn standard_config_row_line_with_action(
    setting: &str,
    type_display: &str,
    value: &str,
    default: &str,
    action: &str,
    state: &str,
    width: u16,
) -> String {
    fixed_columns(
        &[
            (setting, 18),
            (type_display, 14),
            (value, 18),
            (default, 14),
            (action, 14),
            (state, 8),
        ],
        width,
    )
}

pub(crate) fn pair_config_row_line_with_action(
    setting: &str,
    value: &str,
    secondary_value: &str,
    action: &str,
    state: &str,
    width: u16,
) -> String {
    fixed_columns(
        &[
            (setting, 20),
            (value, 18),
            (secondary_value, 18),
            (action, 14),
            (state, 8),
        ],
        width,
    )
}

pub(crate) fn styled_fixed_columns(
    columns: &[(String, usize, Style)],
    width: u16,
) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0usize;
    let sizes = super::super::fit_column_widths(
        &columns.iter().map(|(_, size, _)| *size).collect::<Vec<_>>(),
        width,
    );
    for (index, ((text, _, style), size)) in columns.iter().zip(sizes).enumerate() {
        if index > 0 {
            if used >= width as usize {
                break;
            }
            spans.push(Span::raw("  "));
            used += 2;
        }
        let remaining = width.saturating_sub(used as u16) as usize;
        if remaining == 0 {
            break;
        }
        let size = size.min(remaining);
        let cell = pad_to_width(clean(text).as_str(), size);
        spans.push(Span::styled(cell, *style));
        used += size;
    }
    Line::from(spans)
}

pub(crate) fn config_row_title_style(selected_cell: Option<ConfigRowCell>) -> Style {
    if selected_cell.is_some() {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

pub(crate) fn config_row_cell_style(
    selected_cell: Option<ConfigRowCell>,
    cell: ConfigRowCell,
) -> Style {
    if selected_cell == Some(cell) {
        plugin_workbench_selection_highlight_style()
    } else {
        Style::default()
    }
}

pub(crate) fn standard_config_row_line_with_focus(
    dialog: &PluginWorkbenchOverlay,
    row: &ConfigRowView,
    width: u16,
    selected_cell: Option<ConfigRowCell>,
    include_action: bool,
) -> Line<'static> {
    let mut columns = if include_action {
        vec![
            (row.title.clone(), 18, config_row_title_style(selected_cell)),
            (
                row.type_display.clone(),
                14,
                config_row_cell_style(selected_cell, ConfigRowCell::Type),
            ),
            (
                row.value_display.clone(),
                18,
                config_row_cell_style(selected_cell, ConfigRowCell::Value),
            ),
            (
                row.default_display.clone(),
                14,
                config_row_cell_style(selected_cell, ConfigRowCell::Default),
            ),
            (
                row.action_display.clone().unwrap_or_default(),
                14,
                config_row_cell_style(selected_cell, ConfigRowCell::Action),
            ),
            (
                row.state.label(&dialog.i18n),
                8,
                config_row_cell_style(selected_cell, ConfigRowCell::State),
            ),
        ]
    } else {
        vec![
            (row.title.clone(), 22, config_row_title_style(selected_cell)),
            (
                row.type_display.clone(),
                16,
                config_row_cell_style(selected_cell, ConfigRowCell::Type),
            ),
            (
                row.value_display.clone(),
                22,
                config_row_cell_style(selected_cell, ConfigRowCell::Value),
            ),
            (
                row.default_display.clone(),
                18,
                config_row_cell_style(selected_cell, ConfigRowCell::Default),
            ),
            (
                row.state.label(&dialog.i18n),
                10,
                config_row_cell_style(selected_cell, ConfigRowCell::State),
            ),
        ]
    };
    styled_fixed_columns(columns.as_mut_slice(), width)
}

pub(crate) fn pair_config_row_line_with_focus(
    dialog: &PluginWorkbenchOverlay,
    row: &ConfigRowView,
    width: u16,
    selected_cell: Option<ConfigRowCell>,
    include_action: bool,
) -> Line<'static> {
    let mut columns = if include_action {
        vec![
            (row.title.clone(), 20, config_row_title_style(selected_cell)),
            (
                row.value_display.clone(),
                18,
                config_row_cell_style(selected_cell, ConfigRowCell::Value),
            ),
            (
                row.secondary_value_display.clone().unwrap_or_default(),
                18,
                config_row_cell_style(selected_cell, ConfigRowCell::SecondaryValue),
            ),
            (
                row.action_display.clone().unwrap_or_default(),
                14,
                config_row_cell_style(selected_cell, ConfigRowCell::Action),
            ),
            (
                row.state.label(&dialog.i18n),
                8,
                config_row_cell_style(selected_cell, ConfigRowCell::State),
            ),
        ]
    } else {
        vec![
            (row.title.clone(), 24, config_row_title_style(selected_cell)),
            (
                row.value_display.clone(),
                20,
                config_row_cell_style(selected_cell, ConfigRowCell::Value),
            ),
            (
                row.secondary_value_display.clone().unwrap_or_default(),
                20,
                config_row_cell_style(selected_cell, ConfigRowCell::SecondaryValue),
            ),
            (
                row.state.label(&dialog.i18n),
                10,
                config_row_cell_style(selected_cell, ConfigRowCell::State),
            ),
        ]
    };
    styled_fixed_columns(columns.as_mut_slice(), width)
}

pub(crate) fn append_group_lines(
    lines: &mut Vec<Line<'static>>,
    rows: &mut Vec<(usize, usize)>,
    dialog: &PluginWorkbenchOverlay,
    section: &ConfigSectionView,
    group: &ConfigGroupView,
    width: u16,
    highlight_selection: bool,
) {
    lines.push(Line::from(Span::styled(
        group.title.clone(),
        Style::default().add_modifier(Modifier::BOLD),
    )));
    let include_action = group_has_action_column(group, dialog.config_view);
    match group.layout {
        ConfigGroupLayout::Standard => {
            lines.push(Line::from(Span::styled(
                if include_action {
                    standard_config_row_line_with_action(
                        dialog.i18n.text("plugin-workbench-config-setting").as_str(),
                        dialog.i18n.text("plugin-workbench-config-type").as_str(),
                        dialog.i18n.text("plugin-workbench-config-value").as_str(),
                        dialog.i18n.text("plugin-workbench-config-default").as_str(),
                        dialog.i18n.text("plugin-workbench-config-action").as_str(),
                        dialog.i18n.text("plugin-workbench-config-state").as_str(),
                        width,
                    )
                } else {
                    standard_config_row_line(
                        dialog.i18n.text("plugin-workbench-config-setting").as_str(),
                        dialog.i18n.text("plugin-workbench-config-type").as_str(),
                        dialog.i18n.text("plugin-workbench-config-value").as_str(),
                        dialog.i18n.text("plugin-workbench-config-default").as_str(),
                        dialog.i18n.text("plugin-workbench-config-state").as_str(),
                        width,
                    )
                },
                Style::default().add_modifier(Modifier::BOLD),
            )));
        }
        ConfigGroupLayout::Pair {
            left_label,
            right_label,
        } => {
            lines.push(Line::from(Span::styled(
                if include_action {
                    pair_config_row_line_with_action(
                        dialog.i18n.text("plugin-workbench-config-setting").as_str(),
                        left_label,
                        right_label,
                        dialog.i18n.text("plugin-workbench-config-action").as_str(),
                        dialog.i18n.text("plugin-workbench-config-state").as_str(),
                        width,
                    )
                } else {
                    fixed_columns(
                        &[
                            (
                                dialog.i18n.text("plugin-workbench-config-setting").as_str(),
                                24,
                            ),
                            (left_label, 20),
                            (right_label, 20),
                            (
                                dialog.i18n.text("plugin-workbench-config-state").as_str(),
                                10,
                            ),
                        ],
                        width,
                    )
                },
                Style::default().add_modifier(Modifier::BOLD),
            )));
        }
    }
    let mut visible_row_index = 0usize;
    for group_cursor in section_form_groups(section) {
        for row in &group_cursor.rows {
            if !row_visible(row, dialog.config_view) {
                continue;
            }
            let is_selected = dialog.selected_section == section_index_for_row(dialog, section)
                && dialog.selected_node == visible_row_index;
            if std::ptr::eq(group_cursor, group) {
                let focused_cell = if is_selected && highlight_selection {
                    Some(section_selected_row_cell(
                        section,
                        dialog.config_view,
                        visible_row_index,
                        dialog.selected_cell,
                    ))
                } else {
                    None
                };
                let line = match group.layout {
                    ConfigGroupLayout::Standard => standard_config_row_line_with_focus(
                        dialog,
                        row,
                        width,
                        focused_cell,
                        include_action,
                    ),
                    ConfigGroupLayout::Pair { .. } => pair_config_row_line_with_focus(
                        dialog,
                        row,
                        width,
                        focused_cell,
                        include_action,
                    ),
                };
                rows.push((lines.len(), visible_row_index));
                lines.push(line);
            }
            visible_row_index += 1;
        }
    }
}

pub(crate) fn section_form_groups(section: &ConfigSectionView) -> &[ConfigGroupView] {
    match &section.body {
        ConfigSectionBody::Form { groups, .. } => groups.as_slice(),
        ConfigSectionBody::Overview { .. } => &[],
    }
}

pub(crate) fn section_index_for_row(
    dialog: &PluginWorkbenchOverlay,
    section: &ConfigSectionView,
) -> usize {
    dialog
        .selected_plugin()
        .and_then(|plugin| {
            plugin
                .sections
                .iter()
                .position(|candidate| candidate.key == section.key)
        })
        .unwrap_or_default()
}

/// Derives display labels for a paired-field editor from its left and right config paths.
pub fn pair_editor_labels(
    left_path: &[PathSegment],
    right_path: &[PathSegment],
) -> (&'static str, &'static str) {
    let left_last = left_path.last().and_then(path_segment_key_name);
    let right_last = right_path.last().and_then(path_segment_key_name);
    let left_has_defaults = left_path
        .iter()
        .filter_map(path_segment_key_name)
        .any(|segment| segment == "defaults");
    let right_has_limits = right_path
        .iter()
        .filter_map(path_segment_key_name)
        .any(|segment| segment == "limits");
    if left_has_defaults && right_has_limits {
        return ("Value", "Limit");
    }
    if left_last.is_some_and(|name| name.starts_with("default"))
        && right_last.is_some_and(|name| name.starts_with("max"))
    {
        return ("Value", "Max");
    }
    ("Value 1", "Value 2")
}

pub(crate) fn path_segment_key_name(segment: &PathSegment) -> Option<&str> {
    match segment {
        PathSegment::Key(key) => Some(key.as_str()),
        PathSegment::Index(_) => None,
    }
}

/// Combines schema configuration diagnostics and runtime diagnostics for `plugin`.
pub fn plugin_all_diagnostics(plugin: &PluginWorkbenchPlugin) -> Vec<ConfigDiagnostic> {
    let mut diagnostics = plugin.diagnostics.clone();
    diagnostics.extend(plugin.runtime_diagnostics.clone());
    diagnostics
}

pub(crate) fn diagnostics_text(
    dialog: &PluginWorkbenchOverlay,
    diagnostics: &[ConfigDiagnostic],
    highlight_selection: bool,
    selected_row: usize,
) -> Text<'static> {
    let table_width = 112;
    let mut lines = Vec::new();
    if diagnostics.is_empty() {
        lines.push(Line::from(dialog.i18n.text("plugin-workbench-no-issues")));
    } else {
        lines.push(Line::from(Span::styled(
            fixed_columns(
                &[
                    (
                        dialog
                            .i18n
                            .text("plugin-workbench-column-severity")
                            .as_str(),
                        10,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-source").as_str(),
                        10,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-field").as_str(),
                        22,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-message").as_str(),
                        80,
                    ),
                ],
                table_width,
            ),
            Style::default().add_modifier(Modifier::BOLD),
        )));
        for (index, diagnostic) in diagnostics.iter().enumerate() {
            let severity = match diagnostic.severity {
                DiagnosticSeverity::Error => dialog.i18n.text("plugin-workbench-severity-error"),
                DiagnosticSeverity::Warning => {
                    dialog.i18n.text("plugin-workbench-severity-warning")
                }
            };
            let line = fixed_columns(
                &[
                    (severity.as_str(), 10),
                    (diagnostic.source.as_str(), 10),
                    (diagnostic.field.as_str(), 22),
                    (diagnostic.message.as_str(), 80),
                ],
                table_width,
            );
            let style = if highlight_selection && index == selected_row {
                plugin_workbench_selection_highlight_style()
            } else {
                Style::default()
            };
            lines.push(Line::from(Span::styled(clean(line), style)));
        }
    }
    Text::from(lines)
}

pub(crate) fn config_diff_text(
    dialog: &PluginWorkbenchOverlay,
    plugin: &PluginWorkbenchPlugin,
) -> Text<'static> {
    let table_width = 116;
    let mut lines = Vec::new();
    if plugin.diff.is_empty() {
        lines.push(Line::from(dialog.i18n.text("plugin-workbench-no-changes")));
    } else {
        lines.push(Line::from(Span::styled(
            fixed_columns(
                &[
                    (
                        dialog.i18n.text("plugin-workbench-column-field").as_str(),
                        28,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-before").as_str(),
                        28,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-after").as_str(),
                        28,
                    ),
                    (
                        dialog.i18n.text("plugin-workbench-column-change").as_str(),
                        28,
                    ),
                ],
                table_width,
            ),
            Style::default().add_modifier(Modifier::BOLD),
        )));
        for (index, row) in plugin.diff.iter().enumerate() {
            let line = fixed_columns(
                &[
                    (path_display(&row.path).as_str(), 28),
                    (row.before.as_str(), 28),
                    (row.after.as_str(), 28),
                    (row.summary.as_str(), 28),
                ],
                table_width,
            );
            let style = if dialog.config_focus == PluginConfigFocus::Diagnostics
                && dialog.show_diff
                && index == dialog.selected_diff_row
            {
                plugin_workbench_selection_highlight_style()
            } else {
                Style::default()
            };
            lines.push(Line::from(Span::styled(clean(line), style)));
        }
    }
    Text::from(lines)
}
