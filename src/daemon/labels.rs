use crate::state::Run;

#[cfg(test)]
mod tests;

/// The most characters of a run's name shown in its Herdr tab label.
const TAB_NAME_CHARS: usize = 48;

/// A character a tab label must not carry: a control character or a Unicode
/// format character (category Cf) that reorders or hides text. The set is
/// spelled out so no Unicode table crate is needed: the soft hyphen, the Arabic
/// number signs and letter mark, the Syriac abbreviation mark, the Arabic
/// extended marks, the Mongolian vowel separator, zero-width characters and
/// directional marks, bidi embeddings, overrides and isolates, the invisible
/// operators and deprecated formatting characters, the byte order mark, the
/// interlinear annotation marks, the Kaithi and Egyptian hieroglyph format
/// controls, the shorthand format controls, the musical symbol formatting
/// characters and the tag characters.
pub(crate) fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{206A}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// The most characters scanned for the terminator of a string escape (OSC,
/// DCS, SOS, PM, APC). Beyond it the sequence is not one the terminal would act
/// on, and removing more could eat the rest of the name. CSI and intermediate
/// sequences have no such bound: they end at their final byte or at the first
/// character that cannot belong to them.
const MAX_ESCAPE_CHARS: usize = 32;

/// The text without terminal escape sequences, so none of their parameters or
/// payload is left behind as visible text: CSI (`ESC [` or the C1 `U+009B`,
/// parameter and intermediate bytes, then a final byte), the string escapes
/// OSC, DCS, SOS, PM and APC (`ESC ]`, `P`, `X`, `^`, `_` or their C1 forms, up
/// to BEL or ST), escapes with intermediates such as `ESC ( B`, and bare
/// two-byte escapes such as `ESC c`, `ESC 7`, `ESC =` and `ESC M`.
///
/// What is not a complete escape is cut off, never swallowed whole:
/// - A truncated or unterminated sequence costs only its introducer and what
///   was valid of it; the text after it stays.
/// - A CSI or intermediate sequence is consumed whole, however many parameter
///   characters it has. A string escape with no terminator within
///   [`MAX_ESCAPE_CHARS`] loses only its introducer, and its payload stays as
///   text.
fn without_terminal_escapes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // The introducer and what kind of sequence it opens.
        let (kind, mut j) = match c {
            '\u{9b}' => ('[', i + 1),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => (']', i + 1),
            '\u{1b}' => match chars.get(i + 1) {
                Some('[') => ('[', i + 2),
                Some(']' | 'P' | 'X' | '^' | '_') => (']', i + 2),
                Some('\u{20}'..='\u{2f}') => ('(', i + 1),
                // A bare two-byte escape (`ESC c`, `ESC 7`, `ESC =`, `ESC M`).
                Some('\u{30}'..='\u{7e}') => ('\u{1b}', i + 2),
                // A lone ESC, or one before a control or ordinary character.
                _ => ('\u{1b}', i + 1),
            },
            _ => {
                out.push(c);
                i += 1;
                continue;
            }
        };
        let limit = (j + MAX_ESCAPE_CHARS).min(chars.len());
        match kind {
            '[' => {
                while j < chars.len() && ('\u{20}'..='\u{3f}').contains(&chars[j]) {
                    j += 1;
                }
                if j < chars.len() && ('\u{40}'..='\u{7e}').contains(&chars[j]) {
                    j += 1;
                }
            }
            ']' => {
                let end = (j..limit).find_map(|k| match chars[k] {
                    '\u{7}' | '\u{9c}' => Some(k + 1),
                    '\u{1b}' if chars.get(k + 1) == Some(&'\\') => Some(k + 2),
                    _ => None,
                });
                // Without a terminator in range only the introducer goes.
                if let Some(end) = end {
                    j = end;
                }
            }
            '(' => {
                while j < chars.len() && ('\u{20}'..='\u{2f}').contains(&chars[j]) {
                    j += 1;
                }
                if j < chars.len() && ('\u{30}'..='\u{7e}').contains(&chars[j]) {
                    j += 1;
                }
            }
            _ => {}
        }
        i = j;
    }
    out
}

/// The run's name as it is shown in the Drover UI, made safe for a tab label:
/// terminal escape sequences, control and invisible format characters dropped,
/// whitespace collapsed, then at most [`TAB_NAME_CHARS`] characters (cut on a
/// character boundary, marked with an ellipsis). The cut comes last, so what is
/// removed never counts toward the limit.
fn tab_name(run: &Run) -> String {
    let name = without_terminal_escapes(&run.display_name());
    let mut words = name
        .split_whitespace()
        .map(|w| w.chars().filter(|c| !invisible(*c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if words.chars().count() > TAB_NAME_CHARS {
        words = words.chars().take(TAB_NAME_CHARS - 1).collect::<String>() + "\u{2026}";
    }
    if words.is_empty() {
        cli_label(&run.cli).to_string()
    } else {
        words
    }
}

/// The label a new run's launch tab is created with: the friendly name the
/// Drover UI shows, then the immutable run ID in brackets. The ID keeps the
/// label unique (two runs may share a name) so an unconfirmed create can still
/// be found by label; it is recorded in `Run::tab_label` because the name can
/// change afterwards. Renaming a run renames its live tab to this label
/// (`Hub::rename_live_tab`) and moves the recorded label only once Herdr confirmed it.
pub(super) fn launch_tab_label(run: &Run) -> String {
    format!("{} [{}]", tab_name(run), run.id)
}

/// The label an unconfirmed launch create is looked up by.
pub(super) fn recorded_launch_tab_label(run: &Run) -> String {
    run.tab_label
        .clone()
        .unwrap_or_else(|| format!("{} {}", run.cli, run.id))
}

pub(super) fn cli_label(cli: &str) -> &str {
    match cli {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        other => other,
    }
}
