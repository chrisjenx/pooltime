//! Markdown tables, drawn with their columns under each other.

use unicode_width::UnicodeWidthStr;

use super::todo::plain;
use crate::fleet::view::model::pad;

/// The cells of `line`, a table's row, as written.
pub(super) fn cells(line: &str) -> Option<Vec<String>> {
    let row = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    let row = row.replace("\\|", "\u{0}");
    let cell = |c: &str| c.trim().replace('\u{0}', "|");
    Some(row.split('|').map(cell).collect())
}

/// Whether `line` is only what stands under a table's head.
pub(super) fn is_rule(line: &str) -> bool {
    let rule = |c: &String| c.contains('-') && c.chars().all(|c| "-: ".contains(c));
    cells(line).is_some_and(|c| c.iter().all(rule))
}

/// The rows that `lines` begin with, read, and how many lines they are.
pub(super) fn rows(lines: &[&str]) -> (Vec<Vec<String>>, usize) {
    let all = lines.iter().map_while(|l| Some((cells(l)?, is_rule(l))));
    let all: Vec<(Vec<String>, bool)> = all.collect();
    let n = all.len();
    let rows = all.into_iter().filter(|(_, rule)| !rule);
    let read = |c: &String| plain(c);
    (rows.map(|(r, _)| r.iter().map(read).collect()).collect(), n)
}

/// How wide each column of `rows` but the last is; none where they have no room beside it.
pub(super) fn columns(rows: &[Vec<String>], text_w: usize) -> Option<Vec<usize>> {
    let n = rows.first()?.len();
    let wide = |c: usize| {
        rows.iter()
            .filter_map(|r| r.get(c))
            .map(|t| t.width())
            .max()
    };
    let of: Vec<usize> = (0..n.saturating_sub(1)).filter_map(wide).collect();
    let fits = of.iter().map(|w| w + 2).sum::<usize>() * 2 <= text_w;
    (n > 1 && fits && rows.iter().all(|r| r.len() == n)).then_some(of)
}

/// The cells of `row` but the last, in their columns; and the last.
pub(super) fn lined(row: &[String], columns: &[usize]) -> (String, String) {
    let first = row.iter().zip(columns);
    let first = first.map(|(t, w)| pad(t, t.width().max(*w) + 2));
    (first.collect(), row.last().cloned().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_read_by_its_cells() {
        let lines = [
            "| Path | Use |",
            "|:--|--:|",
            "| `a\\|b` | **on** |",
            "After.",
        ];
        let (all, n) = rows(&lines);
        assert_eq!(n, 3);
        assert_eq!(all, [["Path", "Use"], ["a|b", "on"]]);
        assert_eq!(columns(&all, 40), Some(vec![4]));
        assert_eq!(columns(&all, 8), None);
        assert_eq!(lined(&all[1], &[4]), ("a|b   ".into(), "on".into()));
        assert!(!is_rule("| | |") && !is_rule("---"));
    }
}
