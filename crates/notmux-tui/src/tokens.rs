//! Sidebar rows from token lists (herdr's `[ui.sidebar.agents]` and
//! `[ui.sidebar.spaces]`): values joined by ` · `, a single space after
//! `state_icon`; missing values and their separators disappear, and so does
//! a row without any value. Tokens can carry styles and rules.

use crate::config::TokenSpec;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// A token's value in context.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// The state icon (fixed styles only, no rules).
    Icon(String, Style),
    Text(String, Style),
    /// Ahead / behind counts (fixed styles only).
    Git { ahead: u32, behind: u32, ahead_color: Color, behind_color: Color },
}

fn styled(mut style: Style, fg: Option<Color>, bold: Option<bool>, dim: Option<bool>) -> Style {
    if let Some(fg) = fg {
        style = style.fg(fg);
    }
    match bold {
        Some(true) => style = style.add_modifier(Modifier::BOLD),
        Some(false) => style = style.remove_modifier(Modifier::BOLD),
        None => {}
    }
    match dim {
        Some(true) => style = style.add_modifier(Modifier::DIM),
        Some(false) => style = style.remove_modifier(Modifier::DIM),
        None => {}
    }
    style
}

/// The spans of one row, or `None` when no token has a value.
pub fn row(specs: &[TokenSpec], resolve: &dyn Fn(&str) -> Option<Value>, separator: Style) -> Option<Vec<Span<'static>>> {
    let mut items: Vec<(bool, Vec<Span<'static>>)> = Vec::new();
    for spec in specs {
        let Some(value) = resolve(&spec.token) else {
            continue;
        };
        match value {
            Value::Icon(text, _) if text.is_empty() => {}
            Value::Icon(text, style) => {
                items.push((true, vec![Span::styled(text, styled(style, spec.fg, spec.bold, spec.dim))]));
            }
            Value::Git { ahead, behind, ahead_color, behind_color } => {
                let mut spans = Vec::new();
                if ahead > 0 {
                    let style = styled(Style::new().fg(ahead_color), spec.fg, spec.bold, spec.dim);
                    spans.push(Span::styled(format!("↑{ahead}"), style));
                }
                if behind > 0 {
                    if !spans.is_empty() {
                        spans.push(Span::raw(" "));
                    }
                    let style = styled(Style::new().fg(behind_color), spec.fg, spec.bold, spec.dim);
                    spans.push(Span::styled(format!("↓{behind}"), style));
                }
                if !spans.is_empty() {
                    items.push((false, spans));
                }
            }
            Value::Text(text, style) => {
                if text.is_empty() {
                    continue;
                }
                let mut style = styled(style, spec.fg, spec.bold, spec.dim);
                if let Some(rule) = spec.rules.iter().find(|r| r.matches(&text)) {
                    if rule.hide {
                        continue;
                    }
                    style = styled(style, rule.fg, rule.bold, rule.dim);
                }
                items.push((false, vec![Span::styled(text, style)]));
            }
        }
    }
    if items.is_empty() {
        return None;
    }
    let mut spans = Vec::new();
    let mut previous_icon = false;
    for (index, (icon, item)) in items.into_iter().enumerate() {
        if index > 0 {
            spans.push(if previous_icon {
                Span::raw(" ")
            } else {
                Span::styled(" · ", separator)
            });
        }
        previous_icon = icon;
        spans.extend(item);
    }
    Some(spans)
}

/// Cut a row to `width` cells, marking the cut.
pub fn fit(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let mut used = 0usize;
    let mut out = Vec::new();
    for span in spans {
        let len = span.content.chars().count();
        if used + len <= width {
            used += len;
            out.push(span);
            continue;
        }
        let room = width.saturating_sub(used);
        if room > 0 {
            let mut text: String = span.content.chars().take(room.saturating_sub(1)).collect();
            text.push('…');
            out.push(Span::styled(text, span.style));
        }
        break;
    }
    Line::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Condition, Rule};

    fn text(t: &str) -> Option<Value> {
        Some(Value::Text(t.into(), Style::new()))
    }

    fn joined(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn missing_values_and_their_separators_disappear() -> Result<(), String> {
        let specs: Vec<TokenSpec> = ["state_icon", "machine", "workspace", "tab"]
            .iter()
            .map(|t| TokenSpec::plain(t))
            .collect();
        let resolve = |t: &str| match t {
            "state_icon" => Some(Value::Icon("●".into(), Style::new())),
            "workspace" => text("app"),
            "tab" => text("build"),
            _ => None,
        };
        let spans = row(&specs, &resolve, Style::new()).ok_or("row vanished")?;
        assert_eq!(joined(&spans), "● app · build");
        assert!(row(&specs, &|_| None, Style::new()).is_none());
        Ok(())
    }

    #[test]
    fn rules_style_or_hide_a_token() -> Result<(), String> {
        let mut machine = TokenSpec::plain("machine");
        machine.rules = vec![Rule {
            condition: Condition::Equals("local".into()),
            ignore_case: true,
            fg: None,
            bold: None,
            dim: None,
            hide: true,
        }];
        let mut load = TokenSpec::plain("$load");
        load.rules = vec![Rule {
            condition: Condition::Gt(80.0),
            ignore_case: false,
            fg: Some(Color::Red),
            bold: Some(true),
            dim: None,
            hide: false,
        }];
        let specs = vec![machine, load];
        let resolve = |t: &str| match t {
            "machine" => text("Local"),
            "$load" => text("90"),
            _ => None,
        };
        let spans = row(&specs, &resolve, Style::new()).ok_or("row vanished")?;
        assert_eq!(joined(&spans), "90");
        assert_eq!(spans[0].style.fg, Some(Color::Red));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        Ok(())
    }

    #[test]
    fn git_status_shows_nonzero_counts() -> Result<(), String> {
        let specs = vec![TokenSpec::plain("branch"), TokenSpec::plain("git_status")];
        let resolve = |t: &str| match t {
            "branch" => text("main"),
            "git_status" => Some(Value::Git { ahead: 2, behind: 0, ahead_color: Color::Green, behind_color: Color::Red }),
            _ => None,
        };
        let spans = row(&specs, &resolve, Style::new()).ok_or("row vanished")?;
        assert_eq!(joined(&spans), "main · ↑2");
        assert_eq!(joined(&fit(spans, 6).spans), "main …");
        Ok(())
    }
}
