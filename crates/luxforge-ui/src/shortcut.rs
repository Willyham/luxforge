//! Shortcuts as the platform writes them. Models and sentences spell a shortcut with the Mac's
//! modifier glyphs, `⇧⌘Z`; everywhere else the widgets that draw text spell them in words,
//! `Ctrl+Shift+Z`, so no caller carries two versions of a sentence.

/// `text` as this platform writes the shortcuts in it.
pub fn platform_shortcuts(text: String) -> String {
    if cfg!(target_os = "macos") || text.is_ascii() {
        text
    } else {
        in_words(&text)
    }
}

/// Every run of modifier glyphs in `text`, with the key after it, in words.
fn in_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut letters = text.chars().peekable();
    while let Some(letter) = letters.next() {
        if let Some(key) = key_name(letter) {
            out.push_str(key);
            continue;
        }
        if !modifier(letter) {
            out.push(letter);
            continue;
        }
        let mut held = vec![letter];
        while let Some(next) = letters.next_if(|next| modifier(*next)) {
            held.push(next);
        }
        // Control, then Shift, then Alt, whatever order the glyphs came in.
        let names: Vec<&str> = [
            ("Ctrl", ['\u{2318}', '\u{2303}']),
            ("Shift", ['\u{21e7}', '\u{21e7}']),
            ("Alt", ['\u{2325}', '\u{2325}']),
        ]
        .into_iter()
        .filter(|(_, glyphs)| held.iter().any(|glyph| glyphs.contains(glyph)))
        .map(|(name, _)| name)
        .collect();
        out.push_str(&names.join("+"));
        // `⌥-click` and a modifier on its own name no key.
        if letters
            .peek()
            .is_some_and(|next| !next.is_whitespace() && !matches!(next, '-' | ')' | '\u{b7}'))
        {
            out.push('+');
        }
    }
    out
}

fn modifier(letter: char) -> bool {
    matches!(letter, '\u{2318}' | '\u{2303}' | '\u{21e7}' | '\u{2325}')
}

fn key_name(letter: char) -> Option<&'static str> {
    match letter {
        // Short, so a Delete button beside its key does not read "Delete Delete".
        '\u{232b}' => Some("Del"),
        '\u{21a9}' | '\u{21b5}' => Some("Enter"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_shortcuts_read_in_words() {
        for (glyphs, words) in [
            ("Undo \u{2318}Z", "Undo Ctrl+Z"),
            ("Redo \u{21e7}\u{2318}Z", "Redo Ctrl+Shift+Z"),
            ("(\u{2318}\u{21a9})", "(Ctrl+Enter)"),
            ("Settings (\u{2318},)", "Settings (Ctrl+,)"),
            ("\u{2325}-click sets one", "Alt-click sets one"),
            ("hold \u{2325}", "hold Alt"),
            ("\u{2325}\u{2191}", "Alt+\u{2191}"),
            (
                "Drag to reorder \u{b7} \u{232b} removes",
                "Drag to reorder \u{b7} Del removes",
            ),
            ("Temp 5,300 K", "Temp 5,300 K"),
        ] {
            assert_eq!(in_words(glyphs), words);
        }
    }

    #[test]
    fn the_mac_keeps_its_glyphs() {
        let shown = platform_shortcuts("\u{2318}Z".into());
        assert_eq!(
            shown,
            if cfg!(target_os = "macos") {
                "\u{2318}Z"
            } else {
                "Ctrl+Z"
            }
        );
    }
}
