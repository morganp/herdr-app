//! A click places the program's cursor: agent prompts (Claude Code,
//! Codex) and shells don't ask for the mouse, so the click becomes arrow keys.

use crate::vt::Cell;

/// What agent prompts draw before the first line of their input.
const PROMPTS: [&str; 3] = [">", "\u{276f}", "\u{203a}"];

/// The arrow presses from `cursor` to `target`, both (column, row) in the
/// viewport: rows first (negative is up), then columns (negative is left).
/// None when the target isn't somewhere arrows can safely reach.
pub fn arrows(row: impl Fn(u16) -> Option<Vec<Cell>>, cursor: (u16, u16), target: (u16, u16)) -> Option<(isize, isize)> {
    let cells = row(target.1)?;
    let end = text_end(&cells);
    let vertical = target.1 as isize - cursor.1 as isize;
    let (from, to) = if vertical == 0 {
        // Right past the end of the text would run on into the next line.
        (cursor.0, target.0.min(end.max(cursor.0)))
    } else {
        // Up and Down recall history outside a prompt, so every row on the way
        // has to look like part of one: a marker on the top row, then indented.
        let (top, bottom) = (cursor.1.min(target.1), cursor.1.max(target.1));
        for y in top..=bottom {
            if !prompt_row(&row(y)?, y == top) {
                return None;
            }
        }
        // The text starts after the two columns of marker or indent. Programs
        // keep the column going up or down, cut to the line's end.
        (cursor.0.min(end), target.0.clamp(2, end.max(2)))
    };
    let (left, right) = (from.min(to), from.max(to));
    // One press crosses a wide character's two cells.
    let wide = (left..right).filter(|&x| cells.get(x as usize).is_some_and(|c| c.wide)).count() as isize;
    let presses = (right - left) as isize - wide;
    Some((vertical, if to < from { -presses } else { presses }))
}

/// The column after the row's last visible character.
fn text_end(cells: &[Cell]) -> u16 {
    cells.iter().rposition(|c| !c.text.trim().is_empty()).map_or(0, |i| (i + if cells[i].wide { 2 } else { 1 }) as u16)
}

fn prompt_row(cells: &[Cell], top: bool) -> bool {
    let blank = |i: usize| cells.get(i).is_none_or(|c| c.text.trim().is_empty());
    let marked = top && cells.first().is_some_and(|c| PROMPTS.contains(&c.text.as_str()));
    text_end(cells) > 0 && blank(1) && (blank(0) || marked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(lines: &'static [&'static str]) -> impl Fn(u16) -> Option<Vec<Cell>> {
        move |y| {
            let mut cells = Vec::new();
            for c in lines.get(y as usize)?.chars() {
                let wide = ('\u{4e00}'..='\u{9fff}').contains(&c);
                cells.push(Cell { text: c.to_string(), wide, ..Default::default() });
                if wide {
                    cells.push(Cell::default());
                }
            }
            cells.resize(30, Cell::default());
            Some(cells)
        }
    }

    #[test]
    fn moves_along_the_cursor_row() {
        let s = screen(&["$ echo hello"]);
        assert_eq!(arrows(&s, (12, 0), (2, 0)), Some((0, -10)));
        assert_eq!(arrows(&s, (2, 0), (7, 0)), Some((0, 5)));
        assert_eq!(arrows(&s, (2, 0), (25, 0)), Some((0, 10)), "stops at the end of the text");
        assert_eq!(arrows(&s, (13, 0), (25, 0)), Some((0, 0)), "a cursor after a typed space stays");
    }

    #[test]
    fn a_wide_character_takes_one_press() {
        let s = screen(&["> \u{4f60}\u{597d}ab"]);
        assert_eq!(arrows(&s, (8, 0), (2, 0)), Some((0, -4)));
    }

    #[test]
    fn moves_between_the_lines_of_a_prompt() {
        let s = screen(&["\u{203a} first line", "  second", "  a much longer third line"]);
        assert_eq!(arrows(&s, (20, 2), (5, 0)), Some((-2, -7)), "from the cut column 12 to 5");
        assert_eq!(arrows(&s, (4, 1), (9, 2)), Some((1, 5)));
        assert_eq!(arrows(&s, (20, 2), (0, 1)), Some((-1, -6)), "a click on the indent means the line's start");
    }

    #[test]
    fn stays_out_of_output_and_shell_history() {
        let s = screen(&["some output", "$ ls", "", "\u{2500}\u{2500}\u{2500}", "\u{276f} typed", "  more"]);
        assert_eq!(arrows(&s, (4, 1), (3, 0)), None);
        assert_eq!(arrows(&s, (4, 5), (3, 1)), None);
        assert_eq!(arrows(&s, (4, 5), (3, 3)), None);
        assert_eq!(arrows(&s, (4, 5), (3, 4)), Some((-1, -1)));
    }
}
