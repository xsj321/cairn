//! A small Markdown renderer for assistant replies.
//!
//! Assistant output is Markdown in practice. Rendering it as plain lines lost
//! headings, lists, tables and inline emphasis. This module covers the subset
//! that matters for an operator transcript, with GPUI's `StyledText` so inline
//! spans still wrap naturally: headings, paragraphs, bullet/numbered lists,
//! blockquotes, fenced code, tables, bold/italic, inline code and links.

use std::ops::Range;

use cairn_ui::theme::{FONT_MONO, FONT_UI, Palette};
use cairn_ui::widget::icon;
use gpui_kit::assets::IconName;
use gpui_kit::base::{SelectableText, TextSelectionHandle};
use gpui_kit::{
    AnyElement, ClipboardItem, FontStyle, FontWeight, HighlightStyle, SharedString,
    TextStyleRefinement, Window, div, prelude::*, px,
};

pub fn render(
    text: &str,
    p: Palette,
    window: &Window,
    streaming: bool,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            index += 1;
            continue;
        }

        if trimmed.starts_with("```") {
            let language = trimmed.trim_start_matches('`').trim().to_string();
            index += 1;
            let start = index;
            while index < lines.len() && !lines[index].trim_start().starts_with("```") {
                index += 1;
            }
            let body = lines[start..index].join("\n");
            index += 1;
            blocks.push(code_block(&language, &body, p, selection, order));
            continue;
        }

        if let Some((level, heading)) = heading(trimmed) {
            blocks.push(heading_block(level, heading, p, window, selection, order));
            index += 1;
            continue;
        }

        if is_rule(trimmed) {
            blocks.push(
                div()
                    .w_full()
                    .h(px(1.0))
                    .my(px(4.0))
                    .bg(p.border_soft)
                    .into_any_element(),
            );
            index += 1;
            continue;
        }

        if trimmed.starts_with('|') && index + 1 < lines.len() && is_table_separator(lines[index + 1])
        {
            let header = parse_row(trimmed);
            index += 2;
            let mut rows = Vec::new();
            while index < lines.len() && lines[index].trim().starts_with('|') {
                rows.push(parse_row(lines[index].trim()));
                index += 1;
            }
            blocks.push(table(header, rows, p, selection, order));
            continue;
        }

        if trimmed.starts_with('>') {
            let mut quote = Vec::new();
            while index < lines.len() && lines[index].trim().starts_with('>') {
                quote.push(lines[index].trim().trim_start_matches('>').trim());
                index += 1;
            }
            blocks.push(quote_block(&quote.join(" "), p, window, selection, order));
            continue;
        }

        if is_list_item(trimmed) {
            let ordered = trimmed
                .split_once('.')
                .map(|(number, _)| number.chars().all(|ch| ch.is_ascii_digit()))
                .unwrap_or(false);
            let mut items = Vec::new();
            while index < lines.len() && is_list_item(lines[index].trim()) {
                let raw = lines[index];
                let indent = raw.len() - raw.trim_start().len();
                let content = if ordered {
                    raw.trim()
                        .split_once('.')
                        .map(|(_, rest)| rest.trim())
                        .unwrap_or(raw.trim())
                } else {
                    raw.trim().trim_start_matches(['-', '*', '+']).trim()
                };
                items.push((indent / 2, format!("{content}")));
                index += 1;
            }
            blocks.push(list_block(items, ordered, p, window, selection, order));
            continue;
        }

        // Paragraph: consecutive plain lines are one wrapping text run.
        let mut paragraph = Vec::new();
        while index < lines.len() {
            let current = lines[index].trim();
            if current.is_empty()
                || current.starts_with("```")
                || current.starts_with('>')
                || current.starts_with('|')
                || heading(current).is_some()
                || is_rule(current)
                || is_list_item(current)
            {
                break;
            }
            paragraph.push(current);
            index += 1;
        }
        if !paragraph.is_empty() {
            blocks.push(paragraph_block(
                &paragraph.join(" "),
                12.0,
                false,
                p,
                window,
                selection,
                order,
            ));
        }
    }

    if streaming {
        blocks.push(
            div()
                .text_size(px(12.0))
                .text_color(p.accent)
                .child("▍")
                .into_any_element(),
        );
    }

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(blocks)
        .into_any_element()
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|ch| *ch == '#').count();
    if hashes == 0 || hashes > 6 || !line[hashes..].starts_with(' ') {
        return None;
    }
    Some((hashes, line[hashes..].trim()))
}

fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 3
        && (trimmed.chars().all(|ch| ch == '-')
            || trimmed.chars().all(|ch| ch == '*')
            || trimmed.chars().all(|ch| ch == '_'))
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix(['-', '*', '+']) {
        return rest.starts_with(' ');
    }
    let digits = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).count();
    digits > 0 && trimmed[digits..].starts_with(". ")
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('|')
        && trimmed
            .trim_matches('|')
            .split('|')
            .all(|cell| {
                let cell = cell.trim();
                !cell.is_empty()
                    && cell
                        .chars()
                        .all(|ch| ch == '-' || ch == ':' || ch == ' ')
            })
}

fn parse_row(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn heading_block(
    level: usize,
    text: &str,
    p: Palette,
    window: &Window,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let size = match level {
        1 => 16.0,
        2 => 14.5,
        3 => 13.5,
        _ => 12.5,
    };
    div()
        .w_full()
        .min_w_0()
        .when(level <= 2, |el| el.mt(px(2.0)))
        .child(paragraph_block(
            text, size, true, p, window, selection, order,
        ))
        .into_any_element()
}

fn paragraph_block(
    text: &str,
    size: f32,
    heading: bool,
    p: Palette,
    _window: &Window,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let inline = inline(text, p);
    let style = TextStyleRefinement {
        color: Some(p.text.into()),
        font_family: Some(FONT_UI.into()),
        font_size: Some(px(size).into()),
        font_weight: if heading {
            Some(FontWeight::SEMIBOLD)
        } else {
            None
        },
        ..Default::default()
    };
    let id = format!("ai-md-{}", *order);
    *order += 1;
    div()
        .w_full()
        .min_w_0()
        .child(
            SelectableText::with_handle(id, selection.clone(), inline.text)
                .document_order(*order)
                .text_style(style)
                .selection_color(p.accent.opacity(0.35).into())
                .highlights(inline.highlights),
        )
        .into_any_element()
}

fn list_block(
    items: Vec<(usize, String)>,
    ordered: bool,
    p: Palette,
    window: &Window,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let mut rows = Vec::new();
    for (number, (indent, item)) in items.into_iter().enumerate() {
        let marker = if ordered {
            format!("{}.", number + 1)
        } else {
            "•".to_string()
        };
        rows.push(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_start()
                .gap(px(6.0))
                .pl(px(indent as f32 * 12.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(18.0))
                        .text_size(px(12.0))
                        .text_color(p.text_faint)
                        .child(marker),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(paragraph_block(
                            &item, 12.0, false, p, window, selection, order,
                        )),
                )
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(rows)
        .into_any_element()
}

fn quote_block(
    text: &str,
    p: Palette,
    _window: &Window,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let inline = inline(text, p);
    let style = TextStyleRefinement {
        color: Some(p.text_muted.into()),
        font_family: Some(FONT_UI.into()),
        font_size: Some(px(12.0).into()),
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let id = format!("ai-md-{}", *order);
    *order += 1;
    div()
        .w_full()
        .min_w_0()
        .pl(px(8.0))
        .border_l_2()
        .border_color(p.accent.opacity(0.5))
        .child(
            SelectableText::with_handle(id, selection.clone(), inline.text)
                .document_order(*order)
                .text_style(style)
                .selection_color(p.accent.opacity(0.35).into())
                .highlights(inline.highlights),
        )
        .into_any_element()
}

fn code_block(
    language: &str,
    body: &str,
    p: Palette,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let copy_id = code_copy_id(body, *order);
    let label = if language.is_empty() {
        "CODE"
    } else {
        language
    };
    let mut lines: Vec<AnyElement> = Vec::new();
    for line in body.lines() {
        let style = TextStyleRefinement {
            color: Some(p.text.into()),
            font_family: Some(FONT_MONO.into()),
            font_size: Some(px(11.0).into()),
            ..Default::default()
        };
        let id = format!("ai-md-{}", *order);
        *order += 1;
        lines.push(
            div()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .child(
                    SelectableText::with_handle(
                        id,
                        selection.clone(),
                        if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        },
                    )
                    .document_order(*order)
                    .text_style(style)
                    .selection_color(p.accent.opacity(0.35).into()),
                )
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .rounded(px(5.0))
        .bg(p.bg)
        .border_1()
        .border_color(p.border_soft)
        .p(px(8.0))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.0))
                .mb(px(2.0))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child(label.to_uppercase()),
                )
                .child(code_copy_button(copy_id, body, p)),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .overflow_hidden()
                .children(lines),
        )
        .into_any_element()
}

fn code_copy_button(id: String, body: &str, p: Palette) -> AnyElement {
    let value = body.to_string();
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .gap(px(3.0))
        .px(px(5.0))
        .py(px(2.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(p.border_soft)
        .cursor_pointer()
        .opacity(0.7)
        .hover(|el| el.opacity(1.0).bg(p.hover))
        .child(icon(IconName::Copy, 10.0, p.text_muted))
        .child(div().text_size(px(9.0)).text_color(p.text_muted).child("Copy"))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        })
        .into_any_element()
}

fn code_copy_id(body: &str, order: u64) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    order.hash(&mut hasher);
    format!("ai-code-copy-{:016x}", hasher.finish())
}

fn table(
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    p: Palette,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let columns = header.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut body = Vec::new();
    body.push(table_row(header, columns, true, p, selection, order));
    for row in rows {
        body.push(table_row(row, columns, false, p, selection, order));
    }
    div()
        .w_full()
        .min_w_0()
        .rounded(px(4.0))
        .border_1()
        .border_color(p.border_soft)
        .overflow_hidden()
        .children(body)
        .into_any_element()
}

fn table_row(
    cells: Vec<String>,
    columns: usize,
    header: bool,
    p: Palette,
    selection: &TextSelectionHandle,
    order: &mut u64,
) -> AnyElement {
    let mut row = Vec::new();
    for index in 0..columns {
        let cell = cells.get(index).cloned().unwrap_or_default();
        let style = TextStyleRefinement {
            color: Some(if header { p.text } else { p.text_muted }.into()),
            font_family: Some(FONT_UI.into()),
            font_size: Some(px(10.5).into()),
            font_weight: Some(if header {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            }),
            ..Default::default()
        };
        let id = format!("ai-md-{}", *order);
        *order += 1;
        row.push(
            div()
                .flex_1()
                .min_w_0()
                .px(px(6.0))
                .py(px(4.0))
                .child(
                    SelectableText::with_handle(id, selection.clone(), cell)
                        .document_order(*order)
                        .text_style(style)
                        .selection_color(p.accent.opacity(0.35).into()),
                )
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .min_w_0()
        .flex()
        .when(header, |el| el.bg(p.elevated))
        .border_b_1()
        .border_color(p.border_soft)
        .children(row)
        .into_any_element()
}

struct Inline {
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    monospace: Vec<(Range<usize>, SharedString)>,
}

fn inline(text: &str, p: Palette) -> Inline {
    let mut result = Inline {
        text: String::new(),
        highlights: Vec::new(),
        monospace: Vec::new(),
    };
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];

        if rest.starts_with("**") {
            if let Some(end) = rest[2..].find("**") {
                let content = &rest[2..2 + end];
                push_styled(
                    &mut result,
                    content,
                    HighlightStyle {
                        font_weight: Some(FontWeight::SEMIBOLD),
                        color: Some(p.text.into()),
                        ..Default::default()
                    },
                    false,
                );
                index += 2 + end + 2;
                continue;
            }
        }

        if rest.starts_with('`') {
            if let Some(end) = rest[1..].find('`') {
                let content = &rest[1..1 + end];
                push_styled(
                    &mut result,
                    content,
                    HighlightStyle {
                        background_color: Some(p.elevated.into()),
                        color: Some(p.orange.into()),
                        ..Default::default()
                    },
                    true,
                );
                index += 1 + end + 1;
                continue;
            }
        }

        if rest.starts_with('[') {
            if let Some(close) = rest.find("](") {
                if let Some(end) = rest[close + 2..].find(')') {
                    let label = &rest[1..close];
                    push_styled(
                        &mut result,
                        label,
                        HighlightStyle {
                            color: Some(p.accent.into()),
                            ..Default::default()
                        },
                        false,
                    );
                    index += close + 2 + end + 1;
                    continue;
                }
            }
        }

        if rest.starts_with('*') || rest.starts_with('_') {
            let marker = rest.chars().next().unwrap_or('*');
            if let Some(end) = rest[1..].find(marker) {
                let content = &rest[1..1 + end];
                push_styled(
                    &mut result,
                    content,
                    HighlightStyle {
                        font_style: Some(FontStyle::Italic),
                        ..Default::default()
                    },
                    false,
                );
                index += 1 + end + 1;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap_or(' ');
        result.text.push(ch);
        index += ch.len_utf8();
    }
    result
}

fn push_styled(inline: &mut Inline, content: &str, style: HighlightStyle, mono: bool) {
    let start = inline.text.len();
    inline.text.push_str(content);
    let end = inline.text.len();
    inline.highlights.push((start..end, style));
    if mono {
        inline.monospace.push((start..end, FONT_MONO.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_require_a_space_and_at_most_six_hashes() {
        assert_eq!(heading("## Result"), Some((2, "Result")));
        assert_eq!(heading("#Title"), None);
        assert_eq!(heading("####### x"), None);
    }

    #[test]
    fn lists_cover_bullets_and_numbers() {
        assert!(is_list_item("- one"));
        assert!(is_list_item("  * two"));
        assert!(is_list_item("12. twelve"));
        assert!(!is_list_item("2.0 release"));
        assert!(!is_list_item("-not a list"));
    }

    #[test]
    fn table_separators_need_dashes_and_pipes() {
        assert!(is_table_separator("| --- | :---: |"));
        assert!(!is_table_separator("| a | b |"));
        assert_eq!(parse_row("| a | b |"), vec!["a", "b"]);
    }

    #[test]
    fn rules_are_three_or_more_markers() {
        assert!(is_rule("---"));
        assert!(is_rule("* * *".replace(' ', "").as_str()));
        assert!(!is_rule("--"));
    }
}
