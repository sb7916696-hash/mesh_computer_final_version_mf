//! Tiny fixed-width table renderer for the human (`non --json`) output.

/// Render a header row plus data rows, padding each column to its widest cell.
pub fn render(headers: &[&str], rows: &[Vec<String>]) -> String {
    let headers: Vec<String> = headers.iter().map(|header| header.to_string()).collect();
    let mut widths: Vec<usize> = headers.iter().map(|header| width(header)).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if let Some(slot) = widths.get_mut(index) {
                *slot = (*slot).max(width(cell));
            }
        }
    }

    let mut out = String::new();
    write_row(&mut out, &headers, &widths);
    for row in rows {
        write_row(&mut out, row, &widths);
    }
    out
}

/// Render `label  value` pairs with the labels aligned.
pub fn render_pairs(pairs: &[(String, String)]) -> String {
    let label_width = pairs
        .iter()
        .map(|(label, _)| width(label))
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (label, value) in pairs {
        out.push_str(label);
        let padding = label_width.saturating_sub(width(label)) + 2;
        out.push_str(&" ".repeat(padding));
        out.push_str(value.trim_end());
        out.push('\n');
    }
    out
}

fn write_row(out: &mut String, cells: &[String], widths: &[usize]) {
    let mut line = String::new();
    for (index, slot) in widths.iter().enumerate() {
        let cell = cells.get(index).map(String::as_str).unwrap_or("");
        line.push_str(cell);
        if index + 1 < widths.len() {
            line.push_str(&" ".repeat(slot.saturating_sub(width(cell)) + 2));
        }
    }
    out.push_str(line.trim_end());
    out.push('\n');
}

fn width(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_aligned_and_trailing_space_is_trimmed() {
        let table = render(
            &["TASK", "STATE"],
            &[
                vec!["task-1".to_string(), "running".to_string()],
                vec!["t2".to_string(), "done".to_string()],
            ],
        );
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "TASK    STATE");
        assert_eq!(lines[1], "task-1  running");
        assert_eq!(lines[2], "t2      done");
        assert!(!lines[1].ends_with(' '));
    }

    #[test]
    fn pairs_align_values() {
        let rendered = render_pairs(&[
            ("node".to_string(), "node-1".to_string()),
            ("registered".to_string(), "yes".to_string()),
        ]);
        assert_eq!(rendered, "node        node-1\nregistered  yes\n");
    }
}
