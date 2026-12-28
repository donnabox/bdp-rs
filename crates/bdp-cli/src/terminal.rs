//! Layout for human-readable collection tables only. Caller has already
//! escaped controls, leaving tabs between columns and LF between rows.
#[cfg(any(unix, test))]
use unicode_width::UnicodeWidthChar;

pub(crate) fn wrap(text: String) -> String {
    #[cfg(unix)]
    if let Ok(size) = rustix::termios::tcgetwinsize(std::io::stdout()) {
        if size.ws_col > 0 {
            return layout(&text, usize::from(size.ws_col));
        }
    }
    text
}

#[cfg(any(unix, test))]
fn layout(text: &str, width: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        match ch {
            '\n' => column = 0,
            '\t' => {
                // A column that would start beyond the margin starts on
                // the next line instead. Never discard a field or shorten an ID.
                let stop = column + 8 - column % 8;
                if stop >= width {
                    out.push('\n');
                    column = 0;
                    continue;
                }
                column = stop;
            }
            _ => {
                let cells = ch.width().unwrap_or(0);
                if column > 0 && column + cells > width {
                    out.push('\n');
                    column = 0;
                }
                column += cells;
            }
        }
        out.push(ch);
    }
    out
}

#[test]
fn collection_cells_keep_ids_destinations_and_combining_marks() {
    assert_eq!(layout("No results.\n", 6), "No res\nults.\n");
    assert_eq!(layout("界e\\u\n", 3), "界e\n\\u\n");
    assert_eq!(layout("abce\u{301}d", 4), "abce\u{301}\nd");
    assert_eq!(layout("abc\txyz\n", 8), "abc\nxyz\n");
    assert_eq!(layout("abc\txyz\n", 11), "abc\txyz\n");
    let destination = "https://example.invalid/some/long/resource@rev";
    assert_eq!(layout(destination, 9).replace('\n', ""), destination);
}
