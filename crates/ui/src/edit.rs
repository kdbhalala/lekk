//! Key handling for the plain text fields. Pure, no GUI code.

#[derive(Debug, PartialEq, Eq)]
pub enum Edit {
    Changed,
    /// Enter without Shift.
    Submit,
    Ignored,
}

/// Apply one key to `text`. Shift+Enter adds a newline only when `multiline`.
pub fn edit(
    text: &mut String,
    key: &str,
    key_char: Option<&str>,
    shift: bool,
    command: bool,
    multiline: bool,
) -> Edit {
    match key {
        "enter" if shift && multiline => text.push('\n'),
        "enter" => return Edit::Submit,
        "backspace" if text.pop().is_none() => return Edit::Ignored,
        "backspace" => {}
        _ if command => return Edit::Ignored,
        // option+space types U+00A0 on macOS; store a plain space.
        _ => match key_char {
            Some(ch) if !ch.chars().any(char::is_control) => {
                text.push_str(&ch.replace('\u{a0}', " "))
            }
            _ => return Edit::Ignored,
        },
    }
    Edit::Changed
}

#[test]
fn shift_enter_is_a_newline_and_enter_submits() {
    let mut t = String::from("a");
    assert_eq!(
        edit(&mut t, "enter", None, true, false, true),
        Edit::Changed
    );
    assert_eq!(
        edit(&mut t, "b", Some("b"), false, false, true),
        Edit::Changed
    );
    assert_eq!(
        edit(&mut t, "space", Some("\u{a0}"), false, false, true),
        Edit::Changed
    );
    assert_eq!(t, "a\nb ");
    assert_eq!(
        edit(&mut t, "enter", None, true, false, false),
        Edit::Submit
    );
    assert_eq!(
        edit(&mut t, "enter", None, false, false, true),
        Edit::Submit
    );
    assert_eq!(
        edit(&mut t, "n", Some("n"), false, true, true),
        Edit::Ignored
    );
    assert_eq!(
        edit(&mut t, "tab", Some("\t"), false, false, true),
        Edit::Ignored
    );
    assert_eq!(
        edit(&mut t, "backspace", None, false, false, true),
        Edit::Changed
    );
    assert_eq!(t, "a\nb");
    assert_eq!(
        edit(&mut String::new(), "backspace", None, false, false, true),
        Edit::Ignored
    );
}
