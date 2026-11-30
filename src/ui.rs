//! Terminal output helpers: colour, tables and relative times.
use chrono::{DateTime, Utc};
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};

static COLOR: AtomicBool = AtomicBool::new(false);

pub fn init_color(disabled_by_flag: bool) {
    let on = !disabled_by_flag && std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal();
    COLOR.store(on, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
pub enum Style {
    Plain,
    Bold,
    Dim,
    Green,
    Yellow,
    Red,
    Cyan,
}

pub fn paint(text: &str, style: Style) -> String {
    let code = match style {
        Style::Plain => return text.to_string(),
        Style::Bold => "1",
        Style::Dim => "2",
        Style::Green => "32",
        Style::Yellow => "33",
        Style::Red => "31",
        Style::Cyan => "36",
    };
    if COLOR.load(Ordering::Relaxed) {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub struct Cell {
    pub text: String,
    pub style: Style,
}

pub fn cell(text: impl Into<String>, style: Style) -> Cell {
    Cell {
        text: text.into(),
        style,
    }
}

/// Render an aligned table. Widths come from the plain text, so colour never skews columns.
pub fn table(headers: &[&str], rows: &[Vec<Cell>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            widths[i] = widths[i].max(c.text.chars().count());
        }
    }
    let mut out = String::new();
    let line = |cells: Vec<(String, Style)>| -> String {
        let mut text = String::new();
        let last = cells.len() - 1;
        for (i, (value, style)) in cells.into_iter().enumerate() {
            let pad = widths[i].saturating_sub(value.chars().count());
            text.push_str(&paint(&value, style));
            if i != last {
                text.push_str(&" ".repeat(pad + 2));
            }
        }
        text.trim_end().to_string()
    };
    out.push_str(&line(headers.iter().map(|h| (h.to_string(), Style::Dim)).collect()));
    out.push('\n');
    for row in rows {
        out.push_str(&line(row.iter().map(|c| (c.text.clone(), c.style)).collect()));
        out.push('\n');
    }
    out
}

/// Colour for a remaining-quota percentage.
pub fn percent_style(percent: u8) -> Style {
    match percent {
        0..=10 => Style::Red,
        11..=40 => Style::Yellow,
        _ => Style::Green,
    }
}

/// "in 2h 14m" style description of a future instant.
pub fn until(at: DateTime<Utc>) -> String {
    let secs = (at - Utc::now()).num_seconds();
    if secs <= 0 {
        return "now".into();
    }
    let (days, hours, mins) = (secs / 86_400, (secs % 86_400) / 3_600, (secs % 3_600) / 60);
    if days > 0 {
        format!("in {days}d {hours}h")
    } else if hours > 0 {
        format!("in {hours}h {mins}m")
    } else {
        format!("in {}m", mins.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_aligns_columns() {
        let rows = vec![
            vec![
                cell("1", Style::Plain),
                cell("a@example.com", Style::Plain),
                cell("Pro", Style::Plain),
            ],
            vec![
                cell("2", Style::Plain),
                cell("b@x.io", Style::Plain),
                cell("", Style::Plain),
            ],
        ];
        let text = table(&["#", "ACCOUNT", "PLAN"], &rows);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "#  ACCOUNT        PLAN");
        assert_eq!(lines[1], "1  a@example.com  Pro");
        assert_eq!(lines[2], "2  b@x.io");
    }

    #[test]
    fn until_formats_ranges() {
        let now = Utc::now();
        assert_eq!(until(now - chrono::Duration::seconds(5)), "now");
        assert_eq!(
            until(now + chrono::Duration::seconds(2 * 3600 + 14 * 60 + 30)),
            "in 2h 14m"
        );
        assert_eq!(
            until(now + chrono::Duration::seconds(3 * 86_400 + 3600 + 30)),
            "in 3d 1h"
        );
    }
}
