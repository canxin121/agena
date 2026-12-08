//! Cursor grapheme layout, Unicode Vim word classification, word motion, and search matching.

use super::*;

pub(super) fn transcript_rendered_line_is_focusable(
    rendered: &RenderedTranscript,
    line: usize,
) -> bool {
    let rendered_line = rendered.lines.get(line);
    rendered
        .line_nodes
        .get(line)
        .and_then(|index| *index)
        .and_then(|index| rendered.nodes.get(index))
        .is_some_and(|node| node.atomic)
        || rendered_line
            .is_some_and(|line| line.navigation_unit.is_some() || !line.copy_text.is_empty())
}

/// Return the display-cell span for every cursorable grapheme in a rendered
/// row. Zero-width marks remain part of their grapheme cluster and do not
/// produce a second cursor stop of their own.
pub(super) fn transcript_cursor_grapheme_ranges(line: &RenderedLine) -> Vec<Range<usize>> {
    transcript_cursor_graphemes(line)
        .into_iter()
        .map(|(range, _)| range)
        .collect()
}

pub(super) fn transcript_cursor_graphemes(line: &RenderedLine) -> Vec<(Range<usize>, String)> {
    let mut output = Vec::new();
    if line.copy_segments.is_empty() {
        push_transcript_cursor_graphemes(&mut output, line.copy_text.as_str(), line.copy_column);
    } else {
        for segment in &line.copy_segments {
            push_transcript_cursor_graphemes(
                &mut output,
                segment.text.as_str(),
                segment.display_column,
            );
        }
    }
    output
}

pub(super) fn push_transcript_cursor_graphemes(
    output: &mut Vec<(Range<usize>, String)>,
    text: &str,
    mut column: usize,
) {
    for grapheme in text.graphemes(true) {
        let width = grapheme_display_width(grapheme);
        let start = column;
        column = column.saturating_add(width);
        if width > 0 {
            output.push((start..column, grapheme.to_owned()));
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct TranscriptGraphemePosition {
    pub(super) position: TranscriptTextPosition,
    pub(super) grapheme: String,
    pub(super) cursorable: bool,
    pub(super) end_of_line: bool,
    pub(super) empty_line: bool,
}

pub(super) fn transcript_word_grapheme_positions(
    line: usize,
    rendered: &RenderedLine,
) -> Vec<TranscriptGraphemePosition> {
    let actual = |range: Range<usize>, grapheme: String| TranscriptGraphemePosition {
        position: TranscriptTextPosition {
            line,
            column: range.start,
        },
        grapheme,
        cursorable: true,
        end_of_line: false,
        empty_line: false,
    };
    if rendered.copy_segments.is_empty() {
        return transcript_cursor_graphemes(rendered)
            .into_iter()
            .map(|(range, grapheme)| actual(range, grapheme))
            .collect();
    }

    let mut output = Vec::new();
    for segment in &rendered.copy_segments {
        if !segment.separator_before.is_empty() {
            // Tables expose their clean row as cell text separated by tabs.
            // The separator participates in Vim word classification but is
            // layout-only, so it must never become a visible cursor stop.
            output.push(TranscriptGraphemePosition {
                position: TranscriptTextPosition {
                    line,
                    column: segment.display_column,
                },
                grapheme: segment.separator_before.clone(),
                cursorable: false,
                end_of_line: false,
                empty_line: false,
            });
        }
        let mut graphemes = Vec::new();
        push_transcript_cursor_graphemes(
            &mut graphemes,
            segment.text.as_str(),
            segment.display_column,
        );
        output.extend(
            graphemes
                .into_iter()
                .map(|(range, grapheme)| actual(range, grapheme)),
        );
    }
    output
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TranscriptWordClass(u32);

impl TranscriptWordClass {
    pub(super) const WHITESPACE: Self = Self(0);
    const PUNCTUATION: Self = Self(1);
    const KEYWORD: Self = Self(2);
    const EMOJI: Self = Self(3);
}

// Vim src/mbyte.c:utf_class_buf(). Classes above punctuation intentionally
// retain their distinct numeric values: cls() treats transitions between
// Latin, Hiragana, Katakana, CJK, Hangul, Braille, superscript, and subscript
// text as word boundaries.
pub(super) const VIM_UNICODE_CLASS_INTERVALS: &[(u32, u32, u32)] = &[
    (0x037e, 0x037e, 1),
    (0x0387, 0x0387, 1),
    (0x055a, 0x055f, 1),
    (0x0589, 0x0589, 1),
    (0x05be, 0x05be, 1),
    (0x05c0, 0x05c0, 1),
    (0x05c3, 0x05c3, 1),
    (0x05f3, 0x05f4, 1),
    (0x060c, 0x060c, 1),
    (0x061b, 0x061b, 1),
    (0x061f, 0x061f, 1),
    (0x066a, 0x066d, 1),
    (0x06d4, 0x06d4, 1),
    (0x0700, 0x070d, 1),
    (0x0964, 0x0965, 1),
    (0x0970, 0x0970, 1),
    (0x0df4, 0x0df4, 1),
    (0x0e4f, 0x0e4f, 1),
    (0x0e5a, 0x0e5b, 1),
    (0x0f04, 0x0f12, 1),
    (0x0f3a, 0x0f3d, 1),
    (0x0f85, 0x0f85, 1),
    (0x104a, 0x104f, 1),
    (0x10fb, 0x10fb, 1),
    (0x1361, 0x1368, 1),
    (0x166d, 0x166e, 1),
    (0x1680, 0x1680, 0),
    (0x169b, 0x169c, 1),
    (0x16eb, 0x16ed, 1),
    (0x1735, 0x1736, 1),
    (0x17d4, 0x17dc, 1),
    (0x1800, 0x180a, 1),
    (0x2000, 0x200b, 0),
    (0x200c, 0x2027, 1),
    (0x2028, 0x2029, 0),
    (0x202a, 0x202e, 1),
    (0x202f, 0x202f, 0),
    (0x2030, 0x205e, 1),
    (0x205f, 0x205f, 0),
    (0x2060, 0x206f, 1),
    (0x2070, 0x207f, 0x2070),
    (0x2080, 0x2094, 0x2080),
    (0x20a0, 0x27ff, 1),
    (0x2800, 0x28ff, 0x2800),
    (0x2900, 0x2998, 1),
    (0x29d8, 0x29db, 1),
    (0x29fc, 0x29fd, 1),
    (0x2e00, 0x2e7f, 1),
    (0x3000, 0x3000, 0),
    (0x3001, 0x3020, 1),
    (0x3030, 0x3030, 1),
    (0x303d, 0x303d, 1),
    (0x3040, 0x309f, 0x3040),
    (0x30a0, 0x30ff, 0x30a0),
    (0x3300, 0x9fff, 0x4e00),
    (0xac00, 0xd7a3, 0xac00),
    (0xf900, 0xfaff, 0x4e00),
    (0xfd3e, 0xfd3f, 1),
    (0xfe30, 0xfe6b, 1),
    (0xff00, 0xff0f, 1),
    (0xff1a, 0xff20, 1),
    (0xff3b, 0xff40, 1),
    (0xff5b, 0xff65, 1),
    (0x1d000, 0x1d24f, 1),
    (0x1d400, 0x1d7ff, 1),
    (0x1f000, 0x1f2ff, 1),
    (0x1f300, 0x1f9ff, 1),
    (0x20000, 0x2a6df, 0x4e00),
    (0x2a700, 0x2b73f, 0x4e00),
    (0x2b740, 0x2b81f, 0x4e00),
    (0x2f800, 0x2fa1f, 0x4e00),
];

pub(super) fn vim_unicode_word_class(codepoint: u32) -> TranscriptWordClass {
    let index = VIM_UNICODE_CLASS_INTERVALS.partition_point(|(_, last, _)| *last < codepoint);
    VIM_UNICODE_CLASS_INTERVALS
        .get(index)
        .filter(|(first, _, _)| codepoint >= *first)
        .map(|(_, _, class)| TranscriptWordClass(*class))
        .unwrap_or(TranscriptWordClass::KEYWORD)
}

pub(super) fn transcript_word_class(grapheme: &str, big_word: bool) -> TranscriptWordClass {
    let Some(character) = grapheme.chars().next() else {
        return TranscriptWordClass::WHITESPACE;
    };
    let codepoint = u32::from(character);
    let class = if codepoint < 0x100 {
        if matches!(character, '\0' | ' ' | '\t') || codepoint == 0xa0 {
            TranscriptWordClass::WHITESPACE
        } else if character == '_'
            || character.is_ascii_digit()
            || character.is_ascii_alphabetic()
            || codepoint == 0xb5
            || codepoint >= 0xc0
        {
            // Vim's default 'iskeyword' is @,48-57,_,192-255.
            TranscriptWordClass::KEYWORD
        } else {
            TranscriptWordClass::PUNCTUATION
        }
    } else if character.is_emoji_char() {
        TranscriptWordClass::EMOJI
    } else {
        vim_unicode_word_class(codepoint)
    };
    if big_word && class != TranscriptWordClass::WHITESPACE {
        TranscriptWordClass::PUNCTUATION
    } else {
        class
    }
}

pub(super) fn adjust_vim_forward_target(
    positions: &[TranscriptGraphemePosition],
    index: usize,
) -> usize {
    let Some(position) = positions.get(index) else {
        return index;
    };
    if position.cursorable {
        return index;
    }
    positions[..index]
        .iter()
        .rposition(|candidate| candidate.cursorable)
        .unwrap_or(index)
}

pub(super) fn transcript_word_motion_target(
    positions: &[TranscriptGraphemePosition],
    current: usize,
    forward: bool,
    to_end: bool,
    big_word: bool,
) -> Option<usize> {
    let class_at = |index: usize| {
        if positions[index].end_of_line {
            TranscriptWordClass::WHITESPACE
        } else {
            transcript_word_class(positions[index].grapheme.as_str(), big_word)
        }
    };
    let len = positions.len();
    (current < len).then_some(())?;

    if forward && !to_end {
        // Vim fwd_word(): explicit end-of-line positions model cls() == 0 at
        // NUL, while a genuinely empty line remains a motion destination.
        let current_class = class_at(current);
        let mut index = current.checked_add(1).filter(|index| *index < len)?;
        if current_class != TranscriptWordClass::WHITESPACE {
            while class_at(index) == current_class {
                let Some(next) = index.checked_add(1).filter(|next| *next < len) else {
                    return Some(adjust_vim_forward_target(positions, index));
                };
                index = next;
            }
        }
        while class_at(index) == TranscriptWordClass::WHITESPACE {
            if positions[index].end_of_line && positions[index].empty_line {
                break;
            }
            let Some(next) = index.checked_add(1).filter(|next| *next < len) else {
                return Some(adjust_vim_forward_target(positions, index));
            };
            index = next;
        }
        return Some(adjust_vim_forward_target(positions, index));
    }

    if forward {
        // Normal-mode end_word(..., stop = FALSE, empty = FALSE): unlike w,
        // e/E crosses empty lines to the next word end.
        let current_class = class_at(current);
        let mut index = current.checked_add(1).filter(|index| *index < len)?;
        if current_class != TranscriptWordClass::WHITESPACE && class_at(index) == current_class {
            while class_at(index) == current_class {
                let Some(next) = index.checked_add(1).filter(|next| *next < len) else {
                    return Some(adjust_vim_forward_target(positions, index));
                };
                index = next;
            }
        } else {
            while class_at(index) == TranscriptWordClass::WHITESPACE {
                let Some(next) = index.checked_add(1).filter(|next| *next < len) else {
                    return Some(adjust_vim_forward_target(positions, index));
                };
                index = next;
            }
            let target_class = class_at(index);
            while class_at(index) == target_class {
                let Some(next) = index.checked_add(1).filter(|next| *next < len) else {
                    return Some(adjust_vim_forward_target(positions, index));
                };
                index = next;
            }
        }
        return index.checked_sub(1);
    }

    if !to_end {
        // Vim bck_word(..., stop = FALSE). Empty lines, but not lines that
        // merely contain spaces, are individual stops.
        let mut index = current.checked_sub(1)?;
        while class_at(index) == TranscriptWordClass::WHITESPACE {
            if positions[index].end_of_line && positions[index].empty_line {
                return Some(index);
            }
            let Some(previous) = index.checked_sub(1) else {
                return Some(index);
            };
            index = previous;
        }
        let target_class = class_at(index);
        while class_at(index) == target_class {
            let Some(previous) = index.checked_sub(1) else {
                return Some(index);
            };
            index = previous;
        }
        return index.checked_add(1).filter(|target| *target < len);
    }

    // Vim bckend_word(): leave the current run, cross NUL/whitespace, and
    // stop on the preceding word end (or on an empty line).
    let current_class = class_at(current);
    let mut index = current.checked_sub(1)?;
    if current_class != TranscriptWordClass::WHITESPACE {
        while class_at(index) == current_class {
            let Some(previous) = index.checked_sub(1) else {
                return Some(index);
            };
            index = previous;
        }
    }
    while class_at(index) == TranscriptWordClass::WHITESPACE {
        if positions[index].end_of_line && positions[index].empty_line {
            return Some(index);
        }
        let Some(previous) = index.checked_sub(1) else {
            return Some(index);
        };
        index = previous;
    }
    Some(index)
}

pub(super) fn transcript_cursor_grapheme_index(
    graphemes: &[Range<usize>],
    column: usize,
) -> Option<usize> {
    graphemes
        .iter()
        .position(|range| range.contains(&column))
        .or_else(|| graphemes.iter().rposition(|range| range.start <= column))
        .or_else(|| (!graphemes.is_empty()).then_some(0))
}

pub(super) fn transcript_cursor_column_for_line(
    line: &RenderedLine,
    requested_column: usize,
) -> usize {
    let graphemes = transcript_cursor_grapheme_ranges(line);
    transcript_cursor_grapheme_index(graphemes.as_slice(), requested_column)
        .map(|index| graphemes[index].start)
        .unwrap_or(line.copy_column)
}

pub(super) fn transcript_cursor_cell_range(line: &RenderedLine, column: usize) -> Range<usize> {
    let graphemes = transcript_cursor_grapheme_ranges(line);
    transcript_cursor_grapheme_index(graphemes.as_slice(), column)
        .map(|index| graphemes[index].clone())
        // An empty rendered row still has a visible Vim-style cursor cell.
        .unwrap_or(line.copy_column..line.copy_column.saturating_add(1))
}

pub(super) fn transcript_search_matches(
    lines: &[std::sync::Arc<RenderedLine>],
    query: &str,
) -> Vec<usize> {
    let search = agena_tui_session::session_helpers::PreparedSearch::new(query);
    if search.is_empty() {
        return Vec::new();
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| search.contains(&line.text).then_some(index))
        .collect()
}
